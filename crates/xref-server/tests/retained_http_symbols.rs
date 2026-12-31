//! #201: opt-in retained fixed-generation GET /api/v1/symbols HTTP adapter
//! over real Git A/B/C fixtures, independent Git blob + SQLite oracle,
//! single-generation default HTTP byte parity, symbols→refs/xref chain,
//! deterministic ownership/admission barriers and read-only fingerprints.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Request as AxumRequest, State as AxumState};
use axum::http::{Request, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use futures_util::StreamExt;
use rusqlite::OpenFlags;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;
use tower::ServiceExt;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::SearcherPool;
use xref_index::{PoolRegistryError, RetainedPoolRegistryOptions};
use xref_server::{
    retained_file_xref_history_refs_blame_router,
    retained_file_xref_history_refs_blame_search_router,
    retained_file_xref_history_refs_blame_search_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_router,
    retained_file_xref_history_refs_blame_search_symbols_router_with_deadline,
    retained_file_xref_history_refs_router, retained_file_xref_history_router,
    retained_file_xref_router, FileHistoryPagesOptions, RequestGenerationSelector, RetainedService,
    RetainedServiceError, RetainedServiceOptions,
};

const SYMBOLS_ROUTE: &str = "/api/v1/symbols";
const REFS_ROUTE: &str = "/api/v1/refs";
const XREF_ROUTE: &str = "/api/v1/xref";
const ALPHA_C: &str = "src/a.c";
const ALPHA_H: &str = "src/a.h";
const B_C: &str = "src/b.c";
const UNICODE_C: &str = "src/unicode_中文_😀.c";
const PAGE_C: &str = "src/page.c";
const ORDER_C: &str = "src/order.c";
const MANY_C: &str = "src/many_symbols.c";
const C_MARKER_C: &str = "src/c_marker.c";

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} failed to start: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(
        root,
        &["config", "user.email", "retained-symbols@example.com"],
    );
    git(root, &["config", "user.name", "Retained Symbols Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn build_generation(repo: &Path, index: &Path) -> (String, Value) {
    let report = build_index(&IndexOptions::new(repo, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    let generation = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let manifest = serde_json::from_slice(
        &fs::read(
            index
                .join("generations")
                .join(&generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    (generation, manifest)
}

fn fingerprint_tree(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => panic!("read_dir {}: {error}", dir.display()),
        };
        for entry in entries {
            let entry = entry.unwrap();
            let name = entry.file_name();
            if name == ".reader-leases" {
                continue;
            }
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
                continue;
            }
            let name_string = name.to_string_lossy();
            if name_string.ends_with("-wal") || name_string.ends_with("-shm") {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let bytes = fs::read(&path).unwrap();
            out.insert(rel, blake3::hash(&bytes).to_hex().to_string());
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn tree_snapshot(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let file_type = entry.file_type().unwrap();
            assert!(!file_type.is_symlink(), "unexpected symlink: {path:?}");
            let rel = path.strip_prefix(root).unwrap().to_string_lossy();
            let rel = rel.replace('\\', "/");
            if file_type.is_dir() {
                out.insert(format!("{rel}/"), "dir".to_string());
                walk(root, &path, out);
            } else {
                let digest = blake3::hash(&fs::read(&path).unwrap()).to_hex().to_string();
                out.insert(rel, digest);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn query_encode(raw: &str) -> String {
    raw.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.~/".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

fn symbols_url(
    snapshot_id: Option<&str>,
    name: &str,
    role: Option<&str>,
    limit: Option<usize>,
    offset: Option<usize>,
    extra: &str,
) -> String {
    let mut url = format!("{SYMBOLS_ROUTE}?name={}", query_encode(name));
    if let Some(snapshot_id) = snapshot_id {
        url.push_str(&format!("&snapshot_id={}", query_encode(snapshot_id)));
    }
    if let Some(role) = role {
        url.push_str(&format!("&role={}", query_encode(role)));
    }
    if let Some(limit) = limit {
        url.push_str(&format!("&limit={limit}"));
    }
    if let Some(offset) = offset {
        url.push_str(&format!("&offset={offset}"));
    }
    url.push_str(extra);
    url
}

fn escape_like(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn utf16_position(raw: &str, byte: usize) -> (u64, u64) {
    let line = raw[..byte].bytes().filter(|b| *b == b'\n').count() as u64;
    let line_start = raw[..byte].rfind('\n').map(|index| index + 1).unwrap_or(0);
    let character = raw[line_start..byte].encode_utf16().count() as u64;
    (line, character)
}

#[derive(Debug, Clone)]
struct SymbolRow {
    id: i64,
    name: String,
    kind: String,
    path: String,
    role: String,
    start_byte: u32,
    end_byte: u32,
}

struct SymbolsFixture {
    _tmp: TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    gen_c: String,
    commit_a: String,
    commit_b: String,
    commit_c: String,
    current_before: Vec<u8>,
    index_baseline: BTreeMap<String, String>,
    repo_baseline: BTreeMap<String, String>,
}

impl SymbolsFixture {
    fn many_symbols() -> String {
        (0..505)
            .map(|index| format!("int many_sym_{index:03}(void) {{ return 0; }}\n"))
            .collect()
    }

    fn files_a() -> Vec<(String, String)> {
        vec![
            (
                ALPHA_H.into(),
                "int shared(void);\nint only_decl(void);\n".into(),
            ),
            (
                ALPHA_C.into(),
                "#include \"a.h\"\nint shared(void) { return 1; }\nint only_def(void) { return 2; }\nint caller(void) { return shared() + only_decl(); }\n".into(),
            ),
            (
                B_C.into(),
                "int shared;\nstruct widget { int field; };\nint duplicate_name(void) { return 3; }\n".into(),
            ),
            ("src/duplicate.c".into(), "int duplicate_name(void) { return 4; }\n".into()),
            (MANY_C.into(), Self::many_symbols()),
            (
                PAGE_C.into(),
                (0..5)
                    .map(|index| format!("int page_target_{index}(void) {{ return {index}; }}\n"))
                    .collect(),
            ),
            (
                ORDER_C.into(),
                "int foo(void) { return 0; }\nint afoo(void) { return 1; }\nint zfoo(void) { return 2; }\nint aafoo(void) { return 3; }\n".into(),
            ),
            (
                UNICODE_C.into(),
                "/* 😀 */ int unicode_needle(void) { return 0; }\r\nint shared(void) { return shared() + unicode_needle(); }\r\n".into(),
            ),
        ]
    }

    fn files_b() -> Vec<(String, String)> {
        vec![
            (
                "src/0_b_shift.c".into(),
                "int b_extra_0(void) { return 0; }\nint b_extra_1(void) { return 1; }\nint b_extra_2(void) { return 2; }\nint shared_b_marker(void) { return 3; }\n".into(),
            ),
            (
                ALPHA_H.into(),
                "int shared(void);\nint only_decl(void);\n".into(),
            ),
            (
                ALPHA_C.into(),
                "#include \"a.h\"\nint shared(void) { return 10; }\nint only_def(void) { return 2; }\nint caller(void) { return shared() + only_decl(); }\n".into(),
            ),
            (
                B_C.into(),
                "int shared;\nstruct widget { int field; };\nint duplicate_name(void) { return 30; }\nint b_only_target(void) { return 5; }\n".into(),
            ),
            ("src/duplicate.c".into(), "int duplicate_name(void) { return 40; }\n".into()),
            (MANY_C.into(), Self::many_symbols()),
            (
                PAGE_C.into(),
                [0, 2, 3, 4, 5]
                    .into_iter()
                    .map(|index| format!("int page_target_{index}(void) {{ return {index}; }}\n"))
                    .collect(),
            ),
            (
                ORDER_C.into(),
                "int foo(void) { return 0; }\nint afoo(void) { return 1; }\nint zfoo(void) { return 2; }\nint aafoo(void) { return 3; }\n".into(),
            ),
            (
                UNICODE_C.into(),
                "/* 😀 */ int unicode_needle(void) { return 1; }\r\nint shared(void) { return shared() + unicode_needle(); }\r\n".into(),
            ),
        ]
    }

    fn files_c() -> Vec<(String, String)> {
        let mut files = Self::files_b();
        files.push((
            C_MARKER_C.into(),
            "int c_marker_target(void) { return 7; }\n".into(),
        ));
        files
    }

    fn write_files(repo: &Path, files: &[(String, String)]) {
        for (path, content) in files {
            write(repo, path, content);
        }
    }

    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        init_repo(&repo);

        Self::write_files(&repo, &Self::files_a());
        let commit_a = commit_all(&repo, "A base symbol fixture");
        let (gen_a, manifest_a) = build_generation(&repo, &index);
        assert_eq!(manifest_a["source_revision"]["commit"], commit_a.as_str());
        std::thread::sleep(Duration::from_millis(15));

        Self::write_files(&repo, &Self::files_b());
        let commit_b = commit_all(&repo, "B shift symbol ids and page targets");
        let (gen_b, manifest_b) = build_generation(&repo, &index);
        assert_eq!(manifest_b["source_revision"]["commit"], commit_b.as_str());
        assert_ne!(gen_a, gen_b);
        std::thread::sleep(Duration::from_millis(15));

        Self::write_files(&repo, &Self::files_c());
        let commit_c = commit_all(&repo, "C add marker symbol");
        let (gen_c, manifest_c) = build_generation(&repo, &index);
        assert_eq!(manifest_c["source_revision"]["commit"], commit_c.as_str());
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_a, gen_c);
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), commit_c);

        // Dirty/untracked worktree symbols must never appear in indexed snapshots.
        write(
            &repo,
            ALPHA_C,
            "#include \"a.h\"\nint shared(void) { return 99; }\nint dirty_symbol_name(void) { return 0; }\n",
        );
        write(
            &repo,
            "src/dirty_untracked.c",
            "int dirty_untracked_symbol(void) { return 1; }\n",
        );
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&current_before).trim(),
            gen_c.as_str()
        );
        let index_baseline = fingerprint_tree(&index);
        let repo_baseline = tree_snapshot(&repo);
        Self {
            _tmp: tmp,
            repo,
            index,
            gen_a,
            gen_b,
            gen_c,
            commit_a,
            commit_b,
            commit_c,
            current_before,
            index_baseline,
            repo_baseline,
        }
    }

    fn commit_for(&self, gen: &str) -> &str {
        if gen == self.gen_a {
            &self.commit_a
        } else if gen == self.gen_b {
            &self.commit_b
        } else {
            assert_eq!(gen, self.gen_c);
            &self.commit_c
        }
    }

    fn raw_blob(&self, gen: &str, path: &str) -> String {
        let commit = self.commit_for(gen);
        let output = Command::new("git")
            .current_dir(&self.repo)
            .args([
                "-c",
                "core.quotepath=false",
                "show",
                &format!("{commit}:{path}"),
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git show {commit}:{path} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    fn query_symbol_rows(&self, gen: &str, name: &str, role: Option<&str>) -> Vec<SymbolRow> {
        let db = self
            .index
            .join("generations")
            .join(gen)
            .join("index.sqlite");
        let con =
            rusqlite::Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let like = format!("%{}%", escape_like(name));
        let mut stmt = con
            .prepare(
                "SELECT s.id, s.name, s.kind, f.path, l.role, l.start_byte, l.end_byte
                 FROM symbols s
                 JOIN symbol_locations l ON l.id = (
                     SELECT l2.id FROM symbol_locations l2 WHERE l2.symbol_id = s.id
                       AND (?1 IS NULL OR l2.role = ?1)
                     ORDER BY CASE l2.role WHEN 'definition' THEN 0 ELSE 1 END, l2.id
                     LIMIT 1
                 )
                 JOIN files f ON f.id = l.file_id
                 WHERE s.name LIKE ?2 ESCAPE '\\'
                 ORDER BY (s.name = ?3) DESC, length(s.name), s.name, s.id",
            )
            .unwrap();
        let rows = stmt
            .query_map(rusqlite::params![role, like, name], |row| {
                Ok(SymbolRow {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    kind: row.get(2)?,
                    path: row.get(3)?,
                    role: row.get(4)?,
                    start_byte: row.get(5)?,
                    end_byte: row.get(6)?,
                })
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        rows
    }

    fn sqlite_locations_for_id(&self, gen: &str, id: i64) -> Vec<(String, String, String, String)> {
        let db = self
            .index
            .join("generations")
            .join(gen)
            .join("index.sqlite");
        let con =
            rusqlite::Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let mut stmt = con
            .prepare(
                "SELECT s.name, s.kind, f.path, l.role
                 FROM symbols s
                 JOIN symbol_locations l ON l.symbol_id = s.id
                 JOIN files f ON f.id = l.file_id
                 WHERE s.id = ?1
                 ORDER BY l.id",
            )
            .unwrap();
        let rows = stmt
            .query_map(rusqlite::params![id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        rows
    }

    fn oracle_symbols(
        &self,
        gen: &str,
        name: &str,
        role: Option<&str>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> Value {
        let limit = limit.unwrap_or(50).clamp(1, 500);
        let offset = offset.unwrap_or(0);
        let rows = self.query_symbol_rows(gen, name, role);
        let mut blobs: HashMap<String, String> = HashMap::new();
        let mut symbols = Vec::new();
        let total = rows.len();
        for row in rows.iter().skip(offset).take(limit) {
            let blob = blobs
                .entry(row.path.clone())
                .or_insert_with(|| self.raw_blob(gen, &row.path));
            let start = row.start_byte as usize;
            let end = row.end_byte as usize;
            let (start_line, start_character) = utf16_position(blob, start);
            let (end_line, end_character) = utf16_position(blob, end);
            symbols.push(json!({
                "symbol_id": row.id,
                "name": row.name,
                "kind": row.kind,
                "path": row.path,
                "role": row.role,
                "start_byte": row.start_byte,
                "end_byte": row.end_byte,
                "start_line": start_line,
                "start_character": start_character,
                "end_line": end_line,
                "end_character": end_character,
            }));
        }
        let returned = symbols.len();
        let has_more = total > offset + returned;
        let next_offset = if has_more && returned > 0 && offset + returned <= 10_000 {
            json!(offset + returned)
        } else {
            Value::Null
        };
        json!({
            "snapshot_id": gen,
            "symbols": symbols,
            "next_offset": next_offset,
            "complete": !has_more,
        })
    }

    fn assert_readonly_unchanged(&self) {
        assert_eq!(
            fs::read(self.index.join("CURRENT")).unwrap(),
            self.current_before
        );
        assert_eq!(fingerprint_tree(&self.index), self.index_baseline);
        assert_eq!(tree_snapshot(&self.repo), self.repo_baseline);
        assert!(!self.repo.join(".git").join("index.lock").exists());
    }
}

fn service_options(
    workers: usize,
    max_queued: usize,
    queue_timeout: Duration,
) -> RetainedServiceOptions {
    RetainedServiceOptions {
        registry: RetainedPoolRegistryOptions {
            max_resident_generations: 2,
            workers_per_generation: 1,
        },
        workers,
        max_queued_requests: max_queued,
        queue_timeout,
        history: FileHistoryPagesOptions::default(),
    }
}

async fn start_router(app: axum::Router) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (port, handle)
}

async fn stop_router(handle: tokio::task::JoinHandle<()>) {
    handle.abort();
    let _ = handle.await;
}

async fn start_default_http(index: &Path, generation: &str) -> (u16, tokio::task::JoinHandle<()>) {
    let pool = SearcherPool::open_generation(index, generation, 2).unwrap();
    let app = xref_server::router_with_workers_and_limits(pool, None, 2, Vec::new(), None, None);
    start_router(app).await
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn decode_chunked(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(line_end) = find_subsequence(data, b"\r\n") else {
            return out;
        };
        let line = std::str::from_utf8(&data[..line_end]).unwrap_or("");
        let Ok(size) = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)
        else {
            return out;
        };
        data = &data[line_end + 2..];
        if size == 0 || data.len() < size + 2 {
            return out;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

fn parse_http_response(method: &str, raw: &[u8]) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let header_end = find_subsequence(raw, b"\r\n\r\n").expect("HTTP headers");
    let headers_text = std::str::from_utf8(&raw[..header_end]).unwrap();
    let status = headers_text
        .split("\r\n")
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .expect("HTTP status");
    let mut headers = Vec::new();
    let mut chunked = false;
    let mut content_length = None;
    for line in headers_text.split("\r\n").skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim().to_string();
            if name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
            if name == "content-length" {
                content_length = value.parse::<usize>().ok();
            }
            headers.push((name, value));
        }
    }
    let mut body = raw[header_end + 4..].to_vec();
    if method != "HEAD" {
        if chunked {
            body = decode_chunked(&body);
        } else if let Some(length) = content_length {
            body.truncate(length.min(body.len()));
        }
    }
    (status, headers, body)
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

async fn http_raw(port: u16, method: &str, target: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
    tokio::time::timeout(Duration::from_secs(20), async move {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let request = format!(
            "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        let parsed = parse_http_response(method, &raw);
        if method == "HEAD" {
            assert!(parsed.2.is_empty(), "HEAD body must be empty: {raw:?}");
        }
        parsed
    })
    .await
    .expect("HTTP request timed out")
}

async fn http_json(
    port: u16,
    method: &str,
    target: &str,
) -> (u16, Vec<(String, String)>, Value, Vec<u8>) {
    let (status, headers, body) = http_raw(port, method, target).await;
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap_or_else(|error| {
            panic!(
                "invalid JSON ({error}) for {target}: {}",
                String::from_utf8_lossy(&body)
            )
        })
    };
    (status, headers, value, body)
}

fn assert_error_envelope(status: u16, body: &Value, expected_status: u16, expected_code: &str) {
    assert_eq!(status, expected_status, "{body}");
    let object = body
        .as_object()
        .unwrap_or_else(|| panic!("not object: {body}"));
    assert_eq!(object.len(), 3, "{body}");
    for key in ["error", "code", "retryable"] {
        assert!(object.contains_key(key), "{body}");
    }
    assert!(
        body["error"].as_str().is_some_and(|text| !text.is_empty()),
        "{body}"
    );
    assert_eq!(body["code"], expected_code, "{body}");
    assert_eq!(body["retryable"], expected_code == "busy", "{body}");
}

async fn parity_get(port: u16, default_port: u16, target: &str) -> (u16, Value, Vec<u8>) {
    let (status, headers, body) = http_raw(port, "GET", target).await;
    let (default_status, default_headers, default_body) =
        http_raw(default_port, "GET", target).await;
    assert_eq!(
        status,
        default_status,
        "{target}: status mismatch retained_body={} default_body={}",
        String::from_utf8_lossy(&body),
        String::from_utf8_lossy(&default_body)
    );
    assert_eq!(
        header_value(&headers, "content-type"),
        header_value(&default_headers, "content-type"),
        "{target}: content-type mismatch"
    );
    assert_eq!(
        header_value(&headers, "content-length"),
        header_value(&default_headers, "content-length"),
        "{target}: content-length mismatch"
    );
    assert_eq!(
        body,
        default_body,
        "{target}: retained/default bytes differ\nretained={}\ndefault={}",
        String::from_utf8_lossy(&body),
        String::from_utf8_lossy(&default_body)
    );
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    };
    (status, value, body)
}

fn assert_symbols_shape(body: &Value) {
    let object = body
        .as_object()
        .unwrap_or_else(|| panic!("not object: {body}"));
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["complete", "next_offset", "snapshot_id", "symbols"],
        "{body}"
    );
    for symbol in body["symbols"].as_array().unwrap() {
        let symbol = symbol
            .as_object()
            .unwrap_or_else(|| panic!("not symbol object: {symbol}"));
        let mut keys: Vec<&str> = symbol.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "end_byte",
                "end_character",
                "end_line",
                "kind",
                "name",
                "path",
                "role",
                "start_byte",
                "start_character",
                "start_line",
                "symbol_id"
            ],
            "{symbol:?}"
        );
    }
}

async fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool, label: &str) {
    let deadline = Instant::now() + timeout;
    loop {
        if predicate() {
            return;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for {label}");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_admission_idle(service: &RetainedService) {
    wait_until(
        Duration::from_secs(10),
        || {
            let stats = service.admission_stats();
            stats.executing_now == 0
                && stats.in_flight_now == 0
                && stats.waiting_now == 0
                && stats.available_permits == service.max_concurrent_requests()
        },
        "retained admission idle",
    )
    .await;
}

async fn start_blocking_holder(
    service: Arc<RetainedService>,
) -> (tokio::task::JoinHandle<()>, std::sync::mpsc::Sender<()>) {
    let prepared = service
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder = tokio::spawn(async move {
        service
            .execute_prepared(prepared, move |_searcher| {
                let _ = entered_tx.send(());
                release_rx.recv().expect("holder release");
                Ok(json!({"holder": true}))
            })
            .await
            .unwrap();
    });
    entered_rx.await.expect("blocking holder must enter worker");
    (holder, release_tx)
}

#[derive(Clone)]
struct BodyGate {
    entered: Arc<Notify>,
    resume: Arc<Notify>,
}

impl BodyGate {
    fn new() -> Self {
        Self {
            entered: Arc::new(Notify::new()),
            resume: Arc::new(Notify::new()),
        }
    }
}

async fn gate_symbols_body_first_frame(
    AxumState(gate): AxumState<BodyGate>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let gate_this = request.method() == axum::http::Method::GET
        && request.uri().path() == SYMBOLS_ROUTE
        && request.headers().contains_key("x-test-body-gate");
    let response = next.run(request).await;
    if !gate_this {
        return response;
    }
    let (parts, body) = response.into_parts();
    let gate = gate.clone();
    let stream = futures_util::stream::unfold(
        (body.into_data_stream(), true),
        move |(mut original, first)| {
            let gate = gate.clone();
            async move {
                let frame = original.next().await?;
                if first {
                    gate.entered.notify_one();
                    gate.resume.notified().await;
                }
                Some((frame, (original, false)))
            }
        },
    );
    Response::from_parts(parts, Body::from_stream(stream))
}

async fn oneshot_status(app: axum::Router, method: &str, uri: &str) -> StatusCode {
    app.oneshot(
        Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .unwrap()
    .status()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_symbols_fixed_generations_oracle_pages_routes_and_parity() {
    let fx = SymbolsFixture::new();
    let oracle_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(oracle_service.initialize_default(&fx.gen_a).unwrap());
    drop(oracle_service.pin_generation(&fx.gen_b).unwrap());

    // The six previous retained constructors keep their exact path sets:
    // symbols is not mounted on any of them.
    for (label, app) in [
        (
            "file_xref",
            retained_file_xref_router(Arc::clone(&oracle_service)),
        ),
        (
            "file_xref_history",
            retained_file_xref_history_router(Arc::clone(&oracle_service)),
        ),
        (
            "file_xref_history_refs",
            retained_file_xref_history_refs_router(Arc::clone(&oracle_service)),
        ),
        (
            "file_xref_history_refs_blame",
            retained_file_xref_history_refs_blame_router(Arc::clone(&oracle_service)),
        ),
        (
            "search_default",
            retained_file_xref_history_refs_blame_search_router(Arc::clone(&oracle_service)),
        ),
        (
            "search_with_deadline",
            retained_file_xref_history_refs_blame_search_router_with_deadline(
                Arc::clone(&oracle_service),
                Duration::from_secs(5),
            ),
        ),
    ] {
        assert_eq!(
            oneshot_status(
                app,
                "GET",
                &symbols_url(Some(&fx.gen_a), "shared", None, Some(5), None, ""),
            )
            .await,
            StatusCode::NOT_FOUND,
            "{label}"
        );
    }

    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());

    // New constructor keeps the six existing retained routes and adds GET
    // /api/v1/symbols; unmounted paths stay 404.
    for (label, uri, expected) in [
        (
            "file mounted",
            format!("/api/v1/file?path={ALPHA_C}&snapshot_id={}", fx.gen_a),
            StatusCode::OK,
        ),
        (
            "refs mounted",
            "/api/v1/refs?symbol_id=abc".to_string(),
            StatusCode::BAD_REQUEST,
        ),
        (
            "blame mounted",
            "/api/v1/file/blame?path=src/a.c".to_string(),
            StatusCode::BAD_REQUEST,
        ),
        (
            "history mounted",
            "/api/v1/file/history/pages".to_string(),
            StatusCode::BAD_REQUEST,
        ),
        (
            "search mounted",
            "/api/v1/search?q=shared&snapshot_id=not-resident".to_string(),
            StatusCode::CONFLICT,
        ),
        (
            "symbols mounted",
            "/api/v1/symbols?name=shared&snapshot_id=not-resident".to_string(),
            StatusCode::CONFLICT,
        ),
    ] {
        assert_eq!(
            oneshot_status(
                retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&service)),
                "GET",
                &uri,
            )
            .await,
            expected,
            "{label}"
        );
    }
    assert_eq!(
        oneshot_status(
            retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&service)),
            "GET",
            "/api/v1/health",
        )
        .await,
        StatusCode::NOT_FOUND
    );

    let (port, server) = start_router(retained_file_xref_history_refs_blame_search_symbols_router(
        Arc::clone(&service),
    ))
    .await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let (default_b_port, default_b) = start_default_http(&fx.index, &fx.gen_b).await;

    // CURRENT is a tombstone during all request paths: no retained read may
    // touch CURRENT or cold-load C.
    let tombstone = b"gen-current-tombstone-must-never-be-read\n";
    fs::write(fx.index.join("CURRENT"), tombstone).unwrap();

    for (gen, default_port) in [
        (fx.gen_a.as_str(), default_a_port),
        (fx.gen_b.as_str(), default_b_port),
    ] {
        for (name, role, limit, offset) in [
            ("shared", None, None, None),
            ("shared", Some("definition"), Some(10), None),
            ("shared", Some("declaration"), Some(10), None),
            ("only_decl", Some("definition"), Some(10), None),
            ("only_decl", Some("declaration"), Some(10), None),
            ("only_def", Some("definition"), Some(10), None),
            ("only_def", Some("declaration"), Some(10), None),
            ("duplicate_name", None, None, None),
            ("unicode_needle", None, None, None),
            ("page_target_", None, Some(100), None),
            ("page_target_", None, Some(2), Some(0)),
            ("page_target_", None, Some(2), Some(2)),
            ("page_target_", None, Some(2), Some(4)),
            ("page_target_", None, Some(100), Some(10_000)),
            ("foo", None, Some(2), Some(0)),
            ("foo", None, Some(2), Some(2)),
            ("many_sym_", None, None, None),
            ("many_sym_", None, Some(999), None),
            ("many_sym_", None, Some(999), Some(500)),
            ("many_sym_", None, Some(0), None),
            ("zzz_no_such_symbol_9f3a", None, None, None),
            ("", None, Some(5), None),
        ] {
            let url = symbols_url(Some(gen), name, role, limit, offset, "");
            let (status, payload, _) = parity_get(port, default_port, &url).await;
            assert_eq!(status, 200, "{url}: {payload}");
            assert_symbols_shape(&payload);
            assert_eq!(payload["snapshot_id"], gen);
            let expected = fx.oracle_symbols(gen, name, role, limit, offset);
            assert_eq!(payload, expected, "{url}");
        }

        // Explicit structural/semantic assertions beyond byte parity.
        let (_, shared_any, _) = parity_get(
            port,
            default_port,
            &symbols_url(Some(gen), "shared", None, Some(20), None, ""),
        )
        .await;
        let rows = shared_any["symbols"].as_array().unwrap();
        assert!(rows.len() >= 3, "{shared_any}");
        let function_rows: Vec<&Value> = rows
            .iter()
            .filter(|row| row["name"] == "shared" && row["kind"] == "function")
            .collect();
        assert!(function_rows.len() >= 2);
        assert!(rows.iter().any(|row| row["kind"] == "variable"));
        let shared_def = function_rows
            .iter()
            .find(|row| row["path"] == ALPHA_C)
            .expect("shared definition");
        assert_eq!(shared_def["role"], "definition");
        let shared_decl = parity_get(
            port,
            default_port,
            &symbols_url(Some(gen), "shared", Some("declaration"), Some(20), None, ""),
        )
        .await
        .1;
        assert_eq!(shared_decl["symbols"][0]["name"], "shared");
        assert_eq!(shared_decl["symbols"][0]["role"], "declaration");
        assert_eq!(shared_decl["symbols"][0]["path"], ALPHA_H);

        let (_, dup, _) = parity_get(
            port,
            default_port,
            &symbols_url(Some(gen), "duplicate_name", None, Some(20), None, ""),
        )
        .await;
        let dup_rows = dup["symbols"].as_array().unwrap();
        assert_eq!(dup_rows.len(), 2, "{dup}");
        assert_eq!(dup_rows[0]["name"], "duplicate_name");
        assert_eq!(dup_rows[1]["name"], "duplicate_name");
        assert_eq!(dup_rows[0]["kind"], "function");
        assert_eq!(dup_rows[1]["kind"], "function");
        assert_ne!(dup_rows[0]["symbol_id"], dup_rows[1]["symbol_id"]);
        assert!(
            dup_rows[0]["symbol_id"].as_i64().unwrap() < dup_rows[1]["symbol_id"].as_i64().unwrap()
        );
        assert_ne!(dup_rows[0]["path"], dup_rows[1]["path"]);

        let (_, unicode_payload, _) = parity_get(
            port,
            default_port,
            &symbols_url(Some(gen), "unicode_needle", None, Some(10), None, ""),
        )
        .await;
        let unicode_symbol = &unicode_payload["symbols"][0];
        assert_eq!(unicode_symbol["path"], UNICODE_C);
        assert_eq!(unicode_symbol["start_line"], 0);
        assert_eq!(unicode_symbol["start_character"], 13);
        assert_eq!(unicode_symbol["start_byte"], 15);
        assert_eq!(unicode_symbol["end_line"], 0);
        assert_eq!(unicode_symbol["end_character"], 27);
        let raw_unicode = fx.raw_blob(gen, UNICODE_C);
        assert!(raw_unicode.contains("\r\n"));
        assert_eq!(
            &raw_unicode[unicode_symbol["start_byte"].as_u64().unwrap() as usize
                ..unicode_symbol["end_byte"].as_u64().unwrap() as usize],
            "unicode_needle"
        );

        let (status, page0, _) = parity_get(
            port,
            default_port,
            &symbols_url(Some(gen), "page_target_", None, Some(2), Some(0), ""),
        )
        .await;
        assert_eq!(status, 200, "{page0}");
        assert_eq!(page0["symbols"].as_array().unwrap().len(), 2);
        assert_eq!(page0["next_offset"], 2);
        assert_eq!(page0["complete"], false);
        let (_, page2, _) = parity_get(
            port,
            default_port,
            &symbols_url(Some(gen), "page_target_", None, Some(2), Some(2), ""),
        )
        .await;
        assert_eq!(page2["symbols"].as_array().unwrap().len(), 2);
        assert_eq!(page2["next_offset"], 4);
        assert_eq!(page2["complete"], false);
        let (_, page4, _) = parity_get(
            port,
            default_port,
            &symbols_url(Some(gen), "page_target_", None, Some(2), Some(4), ""),
        )
        .await;
        assert_eq!(page4["symbols"].as_array().unwrap().len(), 1);
        assert_eq!(page4["next_offset"], Value::Null);
        assert_eq!(page4["complete"], true);

        let (_, default_limit, _) = parity_get(
            port,
            default_port,
            &symbols_url(Some(gen), "many_sym_", None, None, None, ""),
        )
        .await;
        assert_eq!(default_limit["symbols"].as_array().unwrap().len(), 50);
        assert_eq!(default_limit["next_offset"], 50);
        assert_eq!(default_limit["complete"], false);
        let (_, foo_page0, _) = parity_get(
            port,
            default_port,
            &symbols_url(Some(gen), "foo", None, Some(2), Some(0), ""),
        )
        .await;
        let foo_names: Vec<&str> = foo_page0["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["name"].as_str().unwrap())
            .collect();
        assert_eq!(foo_names, vec!["foo", "afoo"], "{foo_page0}");
        assert_eq!(foo_page0["next_offset"], 2);
        assert_eq!(foo_page0["complete"], false);
        let (_, foo_page2, _) = parity_get(
            port,
            default_port,
            &symbols_url(Some(gen), "foo", None, Some(2), Some(2), ""),
        )
        .await;
        let foo_names2: Vec<&str> = foo_page2["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["name"].as_str().unwrap())
            .collect();
        assert_eq!(foo_names2, vec!["zfoo", "aafoo"], "{foo_page2}");
        assert_eq!(foo_page2["next_offset"], Value::Null);
        assert_eq!(foo_page2["complete"], true);

        let (_, many, _) = parity_get(
            port,
            default_port,
            &symbols_url(Some(gen), "many_sym_", None, Some(999), None, ""),
        )
        .await;
        assert_eq!(many["symbols"].as_array().unwrap().len(), 500);
        assert_eq!(many["next_offset"], 500);
        assert_eq!(many["complete"], false);
        let (_, many_tail, _) = parity_get(
            port,
            default_port,
            &symbols_url(Some(gen), "many_sym_", None, Some(999), Some(500), ""),
        )
        .await;
        assert_eq!(many_tail["symbols"].as_array().unwrap().len(), 5);
        assert_eq!(many_tail["next_offset"], Value::Null);
        assert_eq!(many_tail["complete"], true);
        let (_, clamp_zero, _) = parity_get(
            port,
            default_port,
            &symbols_url(Some(gen), "many_sym_", None, Some(0), None, ""),
        )
        .await;
        assert_eq!(clamp_zero["symbols"].as_array().unwrap().len(), 1);
        assert_eq!(clamp_zero["next_offset"], 1);
        assert_eq!(clamp_zero["complete"], false);

        let (_, no_hit, _) = parity_get(
            port,
            default_port,
            &symbols_url(Some(gen), "zzz_no_such_symbol_9f3a", None, None, None, ""),
        )
        .await;
        assert_eq!(no_hit["symbols"], json!([]));
        assert_eq!(no_hit["next_offset"], Value::Null);
        assert_eq!(no_hit["complete"], true);

        // Unknown/malicious extra parameters are ignored exactly like default.
        let base_url = symbols_url(Some(gen), "shared", Some("definition"), Some(20), None, "");
        let (_, base_payload, base_body) = parity_get(port, default_port, &base_url).await;
        for extra in [
            "&future=1",
            "&future=1&future=2",
            "&path=../../etc/passwd",
            "&root=/etc/passwd",
            "&repo=/elsewhere",
            "&commit=deadbeef",
            "&limit_shadow=1",
            "&deadline_ms=0",
        ] {
            let url = format!("{base_url}{extra}");
            let (status, payload, body) = parity_get(port, default_port, &url).await;
            assert_eq!(status, 200, "{url}: {payload}");
            assert_symbols_shape(&payload);
            assert_eq!(body, base_body, "{url}");
            assert_eq!(payload, base_payload, "{url}");
        }

        // Query validation errors and origin presence (including empty) match
        // default HTTP status/code/message/bytes.
        for url in [
            format!("/api/v1/symbols?snapshot_id={gen}"),
            format!("/api/v1/symbols?name=&snapshot_id={gen}"),
            format!("/api/v1/symbols?name=shared&origin=&snapshot_id={gen}"),
            format!("/api/v1/symbols?name=shared&origin=scip-a&snapshot_id={gen}"),
            format!("/api/v1/symbols?name=shared&role=bogus&snapshot_id={gen}"),
            format!("/api/v1/symbols?name=shared&limit=abc&snapshot_id={gen}"),
            format!("/api/v1/symbols?name=shared&limit=-1&snapshot_id={gen}"),
            format!("/api/v1/symbols?name=shared&offset=18446744073709551616&snapshot_id={gen}"),
            format!("/api/v1/symbols?name=shared&offset=10001&snapshot_id={gen}"),
            format!("/api/v1/symbols?name=shared&name=other&snapshot_id={gen}"),
            format!("/api/v1/symbols?name=shared&limit=1&limit=2&snapshot_id={gen}"),
            format!("/api/v1/symbols?name=shared&offset=1&offset=2&snapshot_id={gen}"),
            format!(
                "/api/v1/symbols?name=shared&role=definition&role=declaration&snapshot_id={gen}"
            ),
        ] {
            if url.contains("name=&") {
                // Empty name is a valid LIKE '%%' query, not a validation
                // error; its success parity is covered by the oracle loop above.
                continue;
            }
            let (status, error, _) = parity_get(port, default_port, &url).await;
            assert_error_envelope(status, &error, 400, "bad_request");
        }
    }

    // Pin errors: empty/invalid/non-resident pins are typed 409 with zero
    // admission/cold-load/CURRENT read; default same-gen HTTP also 409.
    let load_attempts_before = service.registry_status().load_attempts_total;
    for bad_pin in [
        "",
        "   ",
        &format!(" {} ", fx.gen_a),
        &fx.gen_c,
        "../gen",
        "/etc/passwd",
    ] {
        let stats_before = service.admission_stats();
        let url = symbols_url(Some(bad_pin), "shared", None, Some(5), None, "");
        let (status, headers, error, _) = http_json(port, "GET", &url).await;
        assert_error_envelope(status, &error, 409, "snapshot_mismatch");
        assert_eq!(header_value(&headers, "retry-after"), None);
        let (default_status, _, default_body) = http_raw(default_a_port, "GET", &url).await;
        assert_eq!(default_status, 409, "{bad_pin}: {:?}", default_body);
        let default_json: Value = serde_json::from_slice(&default_body).unwrap();
        assert_eq!(default_json["code"], "snapshot_mismatch");
        assert_eq!(default_json["retryable"], false);
        // Pin precedence wins even when accompanying query parameters are bad.
        let precedence_url = symbols_url(
            Some(bad_pin),
            "shared",
            Some("bogus"),
            None,
            Some(10_001),
            "&origin=",
        );
        let (pstatus, _, perror, _) = http_json(port, "GET", &precedence_url).await;
        assert_error_envelope(pstatus, &perror, 409, "snapshot_mismatch");
        let stats_after = service.admission_stats();
        assert_eq!(
            stats_after.executions_started_total, stats_before.executions_started_total,
            "{bad_pin}"
        );
        assert_eq!(
            stats_after.queue_entries_total, stats_before.queue_entries_total,
            "{bad_pin}"
        );
    }
    assert_eq!(
        service.registry_status().load_attempts_total,
        load_attempts_before
    );
    assert!(matches!(
        service
            .prepare_request(RequestGenerationSelector::Pinned(fx.gen_c.clone()))
            .unwrap_err(),
        RetainedServiceError::PinNotResident { .. }
    ));
    assert!(matches!(
        service.pin_generation(&fx.gen_c).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));

    // Default capture, explicit pin, cross-generation identity and stateless
    // pagination: default A -> B switch leaves pinned A pages/identities A.
    let a_shared = parity_get(
        port,
        default_a_port,
        &symbols_url(
            Some(&fx.gen_a),
            "shared",
            Some("definition"),
            Some(10),
            None,
            "",
        ),
    )
    .await
    .1;
    let b_shared = parity_get(
        port,
        default_b_port,
        &symbols_url(
            Some(&fx.gen_b),
            "shared",
            Some("definition"),
            Some(10),
            None,
            "",
        ),
    )
    .await
    .1;
    assert_ne!(a_shared, b_shared, "A/B symbol sets must differ");
    let a_shared_c = a_shared["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["path"] == ALPHA_C)
        .expect("A shared function definition");
    let a_id = a_shared_c["symbol_id"].as_i64().unwrap();
    let a_locations = fx.sqlite_locations_for_id(&fx.gen_a, a_id);
    let b_locations = fx.sqlite_locations_for_id(&fx.gen_b, a_id);
    assert!(
        a_locations.iter().any(|row| row.0 == "shared"
            && row.1 == "function"
            && row.2 == ALPHA_C
            && row.3 == "definition"),
        "{a_locations:?}"
    );
    assert_ne!(
        a_locations, b_locations,
        "same integer id must not imply same identity across generations"
    );

    let page_url = symbols_url(Some(&fx.gen_a), "page_target_", None, Some(2), Some(2), "");
    let (status, a_page2, _) = parity_get(port, default_a_port, &page_url).await;
    assert_eq!(status, 200, "{a_page2}");
    assert_eq!(
        a_page2,
        fx.oracle_symbols(&fx.gen_a, "page_target_", None, Some(2), Some(2))
    );

    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();

    let (status, no_pin_b, _) = parity_get(
        port,
        default_b_port,
        &symbols_url(None, "page_target_", None, Some(2), Some(2), ""),
    )
    .await;
    assert_eq!(status, 200, "{no_pin_b}");
    assert_eq!(no_pin_b["snapshot_id"], fx.gen_b);
    assert_eq!(
        no_pin_b,
        fx.oracle_symbols(&fx.gen_b, "page_target_", None, Some(2), Some(2))
    );
    let (status, pinned_a_still, _) = parity_get(port, default_a_port, &page_url).await;
    assert_eq!(status, 200, "{pinned_a_still}");
    assert_eq!(pinned_a_still, a_page2);
    assert_ne!(pinned_a_still, no_pin_b);

    let pinned_a_shared = parity_get(
        port,
        default_a_port,
        &symbols_url(
            Some(&fx.gen_a),
            "shared",
            Some("definition"),
            Some(10),
            None,
            "",
        ),
    )
    .await
    .1;
    assert_eq!(pinned_a_shared, a_shared);
    let no_pin_b_shared = parity_get(
        port,
        default_b_port,
        &symbols_url(None, "shared", Some("definition"), Some(10), None, ""),
    )
    .await
    .1;
    assert_eq!(no_pin_b_shared, b_shared);

    // Symbols -> refs/xref pinned chain: A symbol_id + A pin yields real A
    // refs/xref evidence; same integer id under B pin yields B-scoped evidence
    // (not A evidence), and explicit A pin remains A after default switched B.
    let refs_a_url = format!(
        "{REFS_ROUTE}?symbol_id={a_id}&snapshot_id={}&limit=100",
        query_encode(&fx.gen_a)
    );
    let (status, refs_a, refs_a_body) = parity_get(port, default_a_port, &refs_a_url).await;
    assert_eq!(status, 200, "{refs_a}");
    assert_eq!(refs_a["snapshot_id"], fx.gen_a);
    assert_eq!(refs_a["requested_symbol_id"], a_id);
    assert!(
        !refs_a["references"].as_array().unwrap().is_empty(),
        "A shared function must have real indexed references: {refs_a}"
    );
    let refs_b_same_id_url = format!(
        "{REFS_ROUTE}?symbol_id={a_id}&snapshot_id={}&limit=100",
        query_encode(&fx.gen_b)
    );
    let (status, refs_b, refs_b_body) = parity_get(port, default_b_port, &refs_b_same_id_url).await;
    assert_eq!(status, 200, "{refs_b}");
    assert_eq!(refs_b["snapshot_id"], fx.gen_b);
    assert_ne!(refs_a_body, refs_b_body);
    let (status, refs_a_after_switch, refs_after_body) =
        parity_get(port, default_a_port, &refs_a_url).await;
    assert_eq!(status, 200, "{refs_a_after_switch}");
    assert_eq!(refs_after_body, refs_a_body);
    let refs_no_pin_b_url = format!("{REFS_ROUTE}?symbol_id={a_id}&limit=100");
    let (status, refs_no_pin_b, _) = parity_get(port, default_b_port, &refs_no_pin_b_url).await;
    assert_eq!(status, 200, "{refs_no_pin_b}");
    assert_eq!(refs_no_pin_b["snapshot_id"], fx.gen_b);

    // GPT clarification example: exact name first, then length/name/id; select
    // foo from A symbols and read refs with the same A pin.
    let a_foo = parity_get(
        port,
        default_a_port,
        &symbols_url(Some(&fx.gen_a), "foo", None, Some(2), Some(0), ""),
    )
    .await
    .1;
    let foo_names: Vec<&str> = a_foo["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["name"].as_str().unwrap())
        .collect();
    assert_eq!(foo_names, vec!["foo", "afoo"]);
    let foo_id = a_foo["symbols"][0]["symbol_id"].as_i64().unwrap();
    let foo_refs_url = format!(
        "{REFS_ROUTE}?symbol_id={foo_id}&snapshot_id={}&limit=100",
        query_encode(&fx.gen_a)
    );
    let (status, foo_refs, _) = parity_get(port, default_a_port, &foo_refs_url).await;
    assert_eq!(status, 200, "{foo_refs}");
    assert_eq!(foo_refs["snapshot_id"], fx.gen_a);
    assert_eq!(foo_refs["requested_symbol_id"], foo_id);

    let xref_url = format!(
        "{XREF_ROUTE}?path={}&line={}&character={}&snapshot_id={}",
        query_encode(ALPHA_C),
        a_shared_c["start_line"],
        a_shared_c["start_character"],
        query_encode(&fx.gen_a)
    );
    let (status, xref_a, _) = parity_get(port, default_a_port, &xref_url).await;
    assert_eq!(status, 200, "{xref_a}");
    assert_eq!(xref_a["snapshot_id"], fx.gen_a);

    // Dirty/untracked worktree symbols and non-resident C symbols never appear.
    for gen in [&fx.gen_a, &fx.gen_b] {
        let (status, _, dirty, _) = http_json(
            port,
            "GET",
            &symbols_url(Some(gen), "dirty_", None, Some(50), None, ""),
        )
        .await;
        assert_eq!(status, 200, "{dirty}");
        assert_eq!(dirty["symbols"], json!([]));
        let (status, _, c_marker, _) = http_json(
            port,
            "GET",
            &symbols_url(Some(gen), "c_marker_target", None, Some(50), None, ""),
        )
        .await;
        assert_eq!(status, 200, "{c_marker}");
        assert_eq!(c_marker["symbols"], json!([]));
    }

    // HEAD follows axum GET-only default fallback (success and error), not 405.
    for url in [
        symbols_url(
            Some(&fx.gen_a),
            "shared",
            Some("definition"),
            Some(10),
            None,
            "",
        ),
        "/api/v1/symbols".to_string(),
    ] {
        let (get_status, get_headers, get_body) = http_raw(port, "GET", &url).await;
        let (head_status, head_headers, head_body) = http_raw(port, "HEAD", &url).await;
        let (default_get_status, default_headers, _) = http_raw(default_a_port, "GET", &url).await;
        assert_eq!(head_status, get_status, "{url}");
        assert_eq!(head_status, default_get_status, "{url}");
        assert_eq!(head_body, b"", "{url}");
        assert_ne!(head_status, 405, "{url}");
        assert_eq!(
            header_value(&head_headers, "content-type"),
            Some("application/json")
        );
        assert_eq!(
            header_value(&head_headers, "content-type"),
            header_value(&get_headers, "content-type"),
            "{url}"
        );
        assert_eq!(
            header_value(&head_headers, "content-type"),
            header_value(&default_headers, "content-type"),
            "{url}"
        );
        if let Some(length) = header_value(&get_headers, "content-length") {
            assert_eq!(
                header_value(&head_headers, "content-length"),
                Some(length),
                "{url}"
            );
        }
        if get_status == 200 {
            assert_eq!(
                header_value(&get_headers, "content-length"),
                Some(get_body.len().to_string().as_str()),
                "{url}"
            );
        }
    }
    for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
        let (status, _headers, _body) = http_raw(
            port,
            method,
            &symbols_url(None, "shared", None, None, None, ""),
        )
        .await;
        assert_eq!(status, 405, "{method}");
    }
    let (not_found, _, _) = http_raw(port, "GET", "/api/v1/health").await;
    assert_eq!(not_found, 404);

    fs::write(fx.index.join("CURRENT"), &fx.current_before).unwrap();
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(default_a).await;
    stop_router(default_b).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_symbols_deadline_constructor_compatibility_and_no_default() {
    let fx = SymbolsFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());

    let (normal_port, normal_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&service)),
    )
    .await;
    let (zero_port, zero_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(
            Arc::clone(&service),
            Duration::ZERO,
        ),
    )
    .await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;

    // Default symbols constructor uses existing 5s search deadline for search
    // while symbols has no search deadline and is byte-identical to default.
    let symbols_url_a = symbols_url(Some(&fx.gen_a), "shared", None, Some(20), None, "");
    let (status, normal_symbols, _) = parity_get(normal_port, default_a_port, &symbols_url_a).await;
    assert_eq!(status, 200, "{normal_symbols}");
    assert_eq!(
        normal_symbols,
        fx.oracle_symbols(&fx.gen_a, "shared", None, Some(20), None)
    );
    let search_url = format!(
        "/api/v1/search?q={}&snapshot_id={}",
        query_encode("shared"),
        query_encode(&fx.gen_a)
    );
    let (status, normal_search, _) = parity_get(normal_port, default_a_port, &search_url).await;
    assert_eq!(status, 200, "{normal_search}");

    // Explicit zero-deadline constructor: search returns typed 504 and recovers;
    // symbols remains 200 (deadline only applies to the existing search route).
    let before = service.admission_stats();
    let (status, headers, error, _) = http_json(zero_port, "GET", &search_url).await;
    assert_eq!(status, 504, "{error}");
    assert_error_envelope(status, &error, 504, "search_deadline_exceeded");
    assert_eq!(header_value(&headers, "retry-after"), None);
    let after = service.admission_stats();
    assert_eq!(
        after.executions_started_total,
        before.executions_started_total + 1
    );
    assert_eq!(
        after.executions_finished_total,
        before.executions_finished_total + 1
    );
    assert_eq!(
        after.executions_errored_total,
        before.executions_errored_total + 1
    );
    assert_eq!(after.search_cancelled_executions_total, 0);
    assert_eq!(after.search_cancelled_before_start_total, 0);
    assert_eq!(after.executing_now, 0);
    assert_eq!(after.in_flight_now, 0);
    assert_eq!(after.available_permits, 1);
    assert_eq!(
        service
            .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
            .unwrap()
            .available_connections(),
        1
    );
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);

    let (status, zero_symbols, _) = parity_get(zero_port, default_a_port, &symbols_url_a).await;
    assert_eq!(status, 200, "{zero_symbols}");
    assert_eq!(zero_symbols, normal_symbols);
    let (status, recovered_search, _) = parity_get(normal_port, default_a_port, &search_url).await;
    assert_eq!(status, 200, "{recovered_search}");

    // Modern constructors mount symbols but preserve old search constructor
    // path sets (old search default / explicit deadline still have symbols 404).
    for (label, app, expected_search) in [
        (
            "old_search_default",
            retained_file_xref_history_refs_blame_search_router(Arc::clone(&service)),
            StatusCode::OK,
        ),
        (
            "old_search_deadline",
            retained_file_xref_history_refs_blame_search_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
            StatusCode::GATEWAY_TIMEOUT,
        ),
    ] {
        assert_eq!(
            oneshot_status(app.clone(), "GET", &symbols_url_a).await,
            StatusCode::NOT_FOUND,
            "{label}"
        );
        let search_status = oneshot_status(app, "GET", &search_url).await;
        assert_eq!(search_status, expected_search, "{label}");
    }
    assert_eq!(
        oneshot_status(
            retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
            "GET",
            &symbols_url_a,
        )
        .await,
        StatusCode::OK
    );
    assert_eq!(
        oneshot_status(
            retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
            "GET",
            &search_url,
        )
        .await,
        StatusCode::GATEWAY_TIMEOUT
    );

    // Symbols errors have default parity and pin precedence; bad pins consume
    // zero admission; zero-deadline does not alter symbols error behavior.
    for url in [
        "/api/v1/symbols".to_string(),
        symbol_error_url("shared", "&origin="),
        symbol_error_url("shared", "&role=bogus"),
        symbol_error_url("shared", "&offset=10001"),
    ] {
        let (status, error, _) = parity_get(zero_port, default_a_port, &url).await;
        assert_error_envelope(status, &error, 400, "bad_request");
    }
    let before_bad_pin = service.admission_stats();
    let bad_pin_url = symbols_url(
        Some("wrong-pin"),
        "shared",
        None,
        None,
        Some(10_001),
        "&origin=",
    );
    let (status, headers, error, _) = http_json(zero_port, "GET", &bad_pin_url).await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    assert_eq!(header_value(&headers, "retry-after"), None);
    let (default_status, _, default_body) = http_raw(default_a_port, "GET", &bad_pin_url).await;
    assert_eq!(default_status, 409);
    let default_json: Value = serde_json::from_slice(&default_body).unwrap();
    assert_eq!(default_json["code"], "snapshot_mismatch");
    assert_eq!(default_json["retryable"], false);
    let after_bad_pin = service.admission_stats();
    assert_eq!(
        after_bad_pin.executions_started_total,
        before_bad_pin.executions_started_total
    );
    assert_eq!(
        after_bad_pin.queue_entries_total,
        before_bad_pin.queue_entries_total
    );
    let (status, recovered_a, _) = parity_get(
        normal_port,
        default_a_port,
        &symbols_url(None, "shared", Some("declaration"), Some(10), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{recovered_a}");

    // No initialized default: no-pin symbols -> typed retryable 503 busy with
    // Retry-After: 1 and zero admission/cold-load/CURRENT read; explicit pin
    // still works.
    let no_default = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(no_default.pin_generation(&fx.gen_a).unwrap());
    let (no_default_port, no_default_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&no_default)),
    )
    .await;
    let load_attempts_before = no_default.registry_status().load_attempts_total;
    let (status, headers, error, _) = http_json(
        no_default_port,
        "GET",
        &symbols_url(None, "shared", None, Some(5), None, ""),
    )
    .await;
    assert_error_envelope(status, &error, 503, "busy");
    assert_eq!(header_value(&headers, "retry-after"), Some("1"));
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("no default generation"),
        "{error}"
    );
    let nd_stats = no_default.admission_stats();
    assert_eq!(nd_stats.executions_started_total, 0);
    assert_eq!(nd_stats.queue_entries_total, 0);
    assert_eq!(
        no_default.registry_status().load_attempts_total,
        load_attempts_before
    );
    let (status, _, pinned_a, _) = http_json(
        no_default_port,
        "GET",
        &symbols_url(Some(&fx.gen_a), "shared", None, Some(5), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{pinned_a}");
    assert_symbols_shape(&pinned_a);
    assert_eq!(pinned_a["snapshot_id"], fx.gen_a);
    let (status, _, error, _) = http_json(
        no_default_port,
        "GET",
        &symbols_url(Some("gen_c_or_unknown"), "shared", None, None, None, ""),
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    assert_eq!(
        no_default.registry_status().load_attempts_total,
        load_attempts_before
    );

    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(no_default.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(zero_server).await;
    stop_router(normal_server).await;
    stop_router(no_default_server).await;
    stop_router(default_a).await;
}

fn symbol_error_url(name: &str, extra: &str) -> String {
    format!("{SYMBOLS_ROUTE}?name={}{extra}", query_encode(name))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_symbols_queue_saturation_timeout_queued_rst_and_recovery_over_real_tcp() {
    let fx = SymbolsFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 1, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) = start_router(retained_file_xref_history_refs_blame_search_symbols_router(
        Arc::clone(&service),
    ))
    .await;

    // Hold the sole admitted worker. A real TCP no-pin request captures the
    // in-memory default A before admission and queues; switching default A->B
    // while queued must not change that already-captured A generation.
    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let holder_started = service.admission_stats().executions_started_total;
    let queued_url = symbols_url(None, "shared", None, Some(10), None, "");
    let queued_task = {
        let queued_url = queued_url.clone();
        tokio::spawn(async move { http_json(port, "GET", &queued_url).await })
    };
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "HTTP symbols request queued",
    )
    .await;

    let (sat_status, sat_headers, sat_error, _) = http_json(
        port,
        "GET",
        &symbols_url(None, "shared", None, Some(1), None, ""),
    )
    .await;
    assert_error_envelope(sat_status, &sat_error, 503, "busy");
    assert_eq!(header_value(&sat_headers, "retry-after"), Some("1"));
    assert!(
        sat_error["error"].as_str().unwrap().contains("saturated"),
        "{sat_error}"
    );
    assert_eq!(
        service.admission_stats().executions_started_total,
        holder_started
    );

    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    let (queued_status, _, queued_payload, _) = queued_task.await.unwrap();
    assert_eq!(queued_status, 200, "{queued_payload}");
    assert_symbols_shape(&queued_payload);
    assert_eq!(queued_payload["snapshot_id"], fx.gen_a);
    assert_eq!(
        queued_payload,
        fx.oracle_symbols(&fx.gen_a, "shared", None, Some(10), None)
    );
    assert_eq!(service.status().waiting_queued_requests, 0);
    assert_eq!(
        service.admission_stats().executions_started_total,
        holder_started + 1
    );

    // New no-pin request reads default B; explicit pin A still reads A.
    let (status, _, unpinned_b, _) = http_json(
        port,
        "GET",
        &symbols_url(None, "shared", None, Some(10), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{unpinned_b}");
    assert_eq!(unpinned_b["snapshot_id"], fx.gen_b);
    assert_eq!(
        unpinned_b,
        fx.oracle_symbols(&fx.gen_b, "shared", None, Some(10), None)
    );
    let (status, _, explicit_a, _) = http_json(
        port,
        "GET",
        &symbols_url(Some(&fx.gen_a), "shared", None, Some(10), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{explicit_a}");
    assert_eq!(explicit_a["snapshot_id"], fx.gen_a);
    assert_eq!(
        explicit_a,
        fx.oracle_symbols(&fx.gen_a, "shared", None, Some(10), None)
    );

    // External checkout holds A's only SQLite connection: pinned A symbols is
    // typed 503 busy without preemption/fallback; B remains readable and A
    // recovers after drop.
    let prepared_a = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let checkout = prepared_a.acquire_checkout().unwrap();
    let admission_before_no_idle = service.admission_stats();
    let (status, headers, error, _) = http_json(
        port,
        "GET",
        &symbols_url(Some(&fx.gen_a), "shared", None, Some(10), None, ""),
    )
    .await;
    assert_error_envelope(status, &error, 503, "busy");
    assert_eq!(header_value(&headers, "retry-after"), Some("1"));
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("idle SQLite connection"),
        "{error}"
    );
    assert_eq!(
        service.admission_stats().executions_started_total,
        admission_before_no_idle.executions_started_total
    );
    assert!(
        service.admission_stats().executions_never_started_total
            > admission_before_no_idle.executions_never_started_total
    );
    let (status, _, still_b, _) = http_json(
        port,
        "GET",
        &symbols_url(Some(&fx.gen_b), "shared", None, Some(10), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{still_b}");
    assert_eq!(still_b["snapshot_id"], fx.gen_b);
    drop(checkout);
    drop(prepared_a);
    let (status, _, recovered_a, _) = http_json(
        port,
        "GET",
        &symbols_url(Some(&fx.gen_a), "shared", None, Some(10), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{recovered_a}");
    assert_eq!(recovered_a["snapshot_id"], fx.gen_a);

    // Real TCP zero-linger queued RST: client disconnects while waiting for
    // admission; queue cancellation cleans the waiter with zero extra
    // execution; holder release leaves the service readable for B.
    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let stats_holder_rst = service.admission_stats();
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_zero_linger().unwrap();
    let mut client = socket
        .connect(format!("127.0.0.1:{port}").parse().unwrap())
        .await
        .unwrap();
    let rst_request = format!(
        "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n",
        symbols_url(Some(&fx.gen_a), "shared", None, Some(10), None, "")
    );
    client.write_all(rst_request.as_bytes()).await.unwrap();
    client.flush().await.unwrap();
    wait_until(
        Duration::from_secs(5),
        || {
            let stats = service.admission_stats();
            stats.waiting_now >= 1
                || stats.queue_cancelled_total > stats_holder_rst.queue_cancelled_total
        },
        "queued RST request waiting",
    )
    .await;
    if service.admission_stats().waiting_now >= 1 {
        drop(client);
    }
    wait_until(
        Duration::from_secs(5),
        || {
            let stats = service.admission_stats();
            stats.waiting_now == 0
                && stats.queue_cancelled_total > stats_holder_rst.queue_cancelled_total
        },
        "queued RST cancellation cleanup",
    )
    .await;
    let after_rst_cancel = service.admission_stats();
    assert_eq!(
        after_rst_cancel.executions_started_total, stats_holder_rst.executions_started_total,
        "queued RST must never execute blocking symbol work"
    );
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    wait_admission_idle(&service).await;
    let (status, _, after_rst_b, _) = http_json(
        port,
        "GET",
        &symbols_url(Some(&fx.gen_b), "shared", None, Some(10), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{after_rst_b}");
    assert_eq!(after_rst_b["snapshot_id"], fx.gen_b);

    // Queue timeout with real TCP on a short-timeout worker: typed 503 busy
    // Retry-After: 1, queue_timeouts increments, zero extra execution; after
    // holder release B succeeds.
    let timeout_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_millis(150)),
    )
    .unwrap();
    drop(timeout_service.initialize_default(&fx.gen_a).unwrap());
    drop(timeout_service.pin_generation(&fx.gen_b).unwrap());
    let (timeout_port, timeout_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&timeout_service)),
    )
    .await;
    let (timeout_holder, release_timeout_holder) =
        start_blocking_holder(Arc::clone(&timeout_service)).await;
    let timeout_started = timeout_service.admission_stats().executions_started_total;
    let timeout_result = tokio::time::timeout(
        Duration::from_secs(5),
        http_json(
            timeout_port,
            "GET",
            &symbols_url(Some(&fx.gen_a), "shared", None, Some(10), None, ""),
        ),
    )
    .await
    .expect("queue timeout response must arrive");
    assert_error_envelope(timeout_result.0, &timeout_result.2, 503, "busy");
    assert_eq!(header_value(&timeout_result.1, "retry-after"), Some("1"));
    assert!(
        timeout_result.2["error"]
            .as_str()
            .unwrap()
            .contains("queue exceeded"),
        "{}",
        timeout_result.2
    );
    let timeout_stats = timeout_service.admission_stats();
    assert_eq!(timeout_stats.executions_started_total, timeout_started);
    assert_eq!(timeout_stats.queue_timeouts_total, 1);
    assert_eq!(timeout_stats.waiting_now, 0);
    release_timeout_holder.send(()).unwrap();
    timeout_holder.await.unwrap();
    wait_admission_idle(&timeout_service).await;
    let (status, _, timeout_b, _) = http_json(
        timeout_port,
        "GET",
        &symbols_url(Some(&fx.gen_b), "shared", None, Some(10), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{timeout_b}");
    assert_eq!(timeout_b["snapshot_id"], fx.gen_b);

    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    assert_eq!(timeout_service.history_stats().active_sessions, 0);
    assert_eq!(timeout_service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(timeout_server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_symbols_body_gate_head_direct_drop_and_rst_ownership_release() {
    let fx = SymbolsFixture::new();
    let held_url = symbols_url(Some(&fx.gen_a), "shared", None, Some(20), None, "");

    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let gate = BodyGate::new();
    let app =
        retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&service)).layer(
            axum::middleware::from_fn_with_state(gate.clone(), gate_symbols_body_first_frame),
        );
    let (port, server) = start_router(app).await;

    let (normal_status, normal_headers, normal_payload, normal_body) =
        http_json(port, "GET", &held_url).await;
    assert_eq!(normal_status, 200, "{normal_payload}");
    assert_eq!(
        header_value(&normal_headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(
        normal_payload,
        fx.oracle_symbols(&fx.gen_a, "shared", None, Some(20), None)
    );

    // Deterministic first-frame body gate: response ownership is held after
    // the worker returned; default can switch A->B, B remains readable, A
    // cannot release and C cannot load; HEAD uses GET fallback 200/empty body
    // and releases its own guard (the gated GET continues holding A).
    let mut held_client = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let held_request = format!(
        "GET {held_url} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nx-test-body-gate: 1\r\nConnection: close\r\n\r\n"
    );
    held_client
        .write_all(held_request.as_bytes())
        .await
        .unwrap();
    held_client.flush().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
        .await
        .expect("gated symbols response must produce its first real body frame");
    let stats = service.admission_stats();
    assert_eq!(stats.in_flight_now, 0);
    assert_eq!(stats.executing_now, 0);
    assert_eq!(stats.available_permits, 1);
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();

    let (status, _, b_payload, _) = http_json(
        port,
        "GET",
        &symbols_url(None, "shared", None, Some(20), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(b_payload["snapshot_id"], fx.gen_b);
    assert_eq!(
        b_payload,
        fx.oracle_symbols(&fx.gen_b, "shared", None, Some(20), None)
    );
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    assert!(matches!(
        service.pin_generation(&fx.gen_c).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);

    let admission_before_head = service.admission_stats();
    let (head_status, head_headers, head_body) = http_raw(port, "HEAD", &held_url).await;
    assert_eq!(head_status, 200);
    assert_eq!(
        header_value(&head_headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(
        header_value(&head_headers, "content-length"),
        Some(normal_body.len().to_string().as_str())
    );
    assert!(head_body.is_empty());
    assert_eq!(
        service.admission_stats().executions_started_total,
        admission_before_head.executions_started_total + 1
    );
    // Still held by the gated GET (HEAD's own guard must have been released).
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));

    gate.resume.notify_one();
    let mut held_raw = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(15),
        held_client.read_to_end(&mut held_raw),
    )
    .await
    .expect("draining gated symbols response must complete")
    .unwrap();
    let (held_status, held_headers, held_body) = parse_http_response("GET", &held_raw);
    assert_eq!(held_status, 200);
    assert_eq!(
        header_value(&held_headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(held_body, normal_body);
    wait_until(
        Duration::from_secs(10),
        || matches!(service.release_resident(&fx.gen_a), Ok(true)),
        "A release after gated symbols body drain",
    )
    .await;
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, c_payload, _) = http_json(
        port,
        "GET",
        &symbols_url(Some(&fx.gen_c), "c_marker_target", None, Some(10), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{c_payload}");
    assert_eq!(c_payload["snapshot_id"], fx.gen_c);
    assert_eq!(
        c_payload,
        fx.oracle_symbols(&fx.gen_c, "c_marker_target", None, Some(10), None)
    );
    assert_eq!(service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;

    // Direct Router unpolled Response also holds A ownership until dropped;
    // dropping it releases A and permits C load/read.
    let direct_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(direct_service.initialize_default(&fx.gen_a).unwrap());
    drop(direct_service.pin_generation(&fx.gen_b).unwrap());
    direct_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let direct_app =
        retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&direct_service));
    let (direct_port, direct_server) = start_router(direct_app.clone()).await;
    let held_direct = direct_app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(&held_url)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(held_direct.status(), StatusCode::OK);
    assert!(matches!(
        direct_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(held_direct);
    wait_until(
        Duration::from_secs(10),
        || matches!(direct_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after dropping direct unpolled Response",
    )
    .await;
    drop(direct_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, direct_c, _) = http_json(
        direct_port,
        "GET",
        &symbols_url(Some(&fx.gen_c), "c_marker_target", None, Some(10), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{direct_c}");
    assert_eq!(direct_c["snapshot_id"], fx.gen_c);
    assert_eq!(
        direct_c,
        fx.oracle_symbols(&fx.gen_c, "c_marker_target", None, Some(10), None)
    );
    assert_eq!(direct_service.history_stats().active_sessions, 0);
    stop_router(direct_server).await;

    // Round 2: zero-linger client RST while the deterministic body gate holds
    // the first frame drops the response ownership and lets C load/read.
    let rst_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(rst_service.initialize_default(&fx.gen_a).unwrap());
    drop(rst_service.pin_generation(&fx.gen_b).unwrap());
    let rst_gate = BodyGate::new();
    let rst_app =
        retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&rst_service))
            .layer(axum::middleware::from_fn_with_state(
                rst_gate.clone(),
                gate_symbols_body_first_frame,
            ));
    let (rst_port, rst_server) = start_router(rst_app).await;
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_zero_linger().unwrap();
    let mut rst_client = socket
        .connect(format!("127.0.0.1:{rst_port}").parse().unwrap())
        .await
        .unwrap();
    let rst_request = format!(
        "GET {held_url} HTTP/1.1\r\nHost: 127.0.0.1:{rst_port}\r\nAccept: application/json\r\nx-test-body-gate: 1\r\nConnection: close\r\n\r\n"
    );
    rst_client.write_all(rst_request.as_bytes()).await.unwrap();
    rst_client.flush().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), rst_gate.entered.notified())
        .await
        .expect("round2 gated symbols response must produce first body frame");
    rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after zero-linger client RST at symbols body gate",
    )
    .await;
    drop(rst_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, rst_c, _) = http_json(
        rst_port,
        "GET",
        &symbols_url(Some(&fx.gen_c), "c_marker_target", None, Some(10), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{rst_c}");
    assert_eq!(rst_c["snapshot_id"], fx.gen_c);
    assert_eq!(rst_service.history_stats().active_sessions, 0);
    assert_eq!(rst_service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(rst_server).await;
}
