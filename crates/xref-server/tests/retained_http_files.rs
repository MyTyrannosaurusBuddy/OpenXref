//! #203: opt-in retained fixed-generation GET /api/v1/files HTTP adapter
//! over real Git A/B/C fixtures, independent SQLite rows + Git blob oracle,
//! single-generation default HTTP byte parity, path→file/xref chain,
//! deterministic ownership/admission barriers and read-only fingerprints.

use std::collections::BTreeMap;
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
    retained_file_xref_history_refs_blame_search_symbols_files_router,
    retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_router,
    retained_file_xref_history_refs_blame_search_symbols_router_with_deadline,
    retained_file_xref_history_refs_router, retained_file_xref_history_router,
    retained_file_xref_router, FileHistoryPagesOptions, RequestGenerationSelector, RetainedService,
    RetainedServiceError, RetainedServiceOptions,
};

const FILES_ROUTE: &str = "/api/v1/files";
const FILE_ROUTE: &str = "/api/v1/file";
const XREF_ROUTE: &str = "/api/v1/xref";
const SHARED_C: &str = "src/shared.c";
const SHARED_TXT: &str = "src/shared.txt";
const A_ONLY: &str = "src/a_only.txt";
const B_ONLY: &str = "src/b_only.txt";
const C_ONLY: &str = "src/c_only.txt";
const DIR_A: &str = "src/dir a/中文 空格+100%.txt";
const DIR_B: &str = "src/dir b/中文 空格+100%.txt";
const LITERAL_PERCENT: &str = "src/lit%one.txt";
const LITERAL_ADJACENT: &str = "src/litXone.txt";
const UNDERSCORE: &str = "src/under_score.txt";
const UNDERSCORE_ADJACENT: &str = "src/underXscore.txt";
const CASE_MIX: &str = "src/CaseMix.txt";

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
        &["config", "user.email", "retained-files@example.com"],
    );
    git(root, &["config", "user.name", "Retained Files Test"]);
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

fn files_url(
    snapshot_id: Option<&str>,
    path: Option<&str>,
    limit: Option<usize>,
    offset: Option<usize>,
    extra: &str,
) -> String {
    let mut url = FILES_ROUTE.to_string();
    let mut separator = '?';
    if let Some(path) = path {
        url.push_str(&format!("{separator}path={}", query_encode(path)));
        separator = '&';
    }
    if let Some(snapshot_id) = snapshot_id {
        url.push_str(&format!(
            "{separator}snapshot_id={}",
            query_encode(snapshot_id)
        ));
        separator = '&';
    }
    if let Some(limit) = limit {
        url.push_str(&format!("{separator}limit={limit}"));
        separator = '&';
    }
    if let Some(offset) = offset {
        url.push_str(&format!("{separator}offset={offset}"));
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

#[derive(Debug, Clone)]
struct FileRow {
    path: String,
    lang: String,
    size: i64,
    mtime: i64,
}

struct FilesFixture {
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

impl FilesFixture {
    fn write_common_a(repo: &Path) {
        write(repo, "README.md", "A readme\n");
        write(repo, A_ONLY, "only in A\n");
        write(repo, SHARED_C, "int shared_fn(void) { return 1; }\n");
        write(repo, SHARED_TXT, "shared A content\n");
        write(repo, DIR_A, "unicode A one\n");
        write(repo, DIR_B, "unicode A two\n");
        write(repo, "src/dup/target.c", "int dup_a(void) { return 1; }\n");
        write(
            repo,
            "src/other/target.c",
            "int target_b(void) { return 2; }\n",
        );
        write(repo, LITERAL_PERCENT, "percent literal\n");
        write(repo, LITERAL_ADJACENT, "X adjacent\n");
        write(repo, UNDERSCORE, "underscore literal\n");
        write(repo, UNDERSCORE_ADJACENT, "X underscore adjacent\n");
        write(repo, CASE_MIX, "case mix\n");
        write(repo, "src/empty.txt", "");
        for index in 0..5 {
            write(
                repo,
                &format!("src/many/file_{index}.txt"),
                &format!("many {index}\n"),
            );
        }
    }

    fn write_common_b(repo: &Path) {
        // Remove files absent from B before committing its indexed tree.
        fs::remove_file(repo.join(A_ONLY)).unwrap();
        for index in [1, 4] {
            fs::remove_file(repo.join(format!("src/many/file_{index}.txt"))).unwrap();
        }
        write(repo, "README.md", "B readme changed\n");
        write(repo, B_ONLY, "only in B\n");
        write(repo, SHARED_C, "int shared_fn(void) { return 1000; }\n");
        write(repo, SHARED_TXT, "shared B content changed\n");
        write(repo, DIR_A, "unicode B one changed\n");
        write(repo, DIR_B, "unicode B two\n");
        write(repo, "src/dup/target.c", "int dup_b(void) { return 10; }\n");
        write(
            repo,
            "src/other/target.c",
            "int target_b(void) { return 20; }\n",
        );
        write(repo, LITERAL_PERCENT, "percent B literal\n");
        write(repo, LITERAL_ADJACENT, "X B adjacent\n");
        write(repo, UNDERSCORE, "underscore B literal\n");
        write(repo, UNDERSCORE_ADJACENT, "X B underscore adjacent\n");
        write(repo, CASE_MIX, "case B mix\n");
        write(repo, "src/empty.txt", "");
        write(repo, "src/many/file_2.txt", "many B 2\n");
        write(repo, "src/many/file_3.txt", "many B 3\n");
        write(repo, "src/many/file_5.txt", "many B 5\n");
    }

    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        init_repo(&repo);
        Self::write_common_a(&repo);
        let commit_a = commit_all(&repo, "A file set");
        let (gen_a, manifest_a) = build_generation(&repo, &index);
        assert_eq!(manifest_a["source_revision"]["commit"], commit_a.as_str());
        std::thread::sleep(Duration::from_millis(15));

        Self::write_common_b(&repo);
        let commit_b = commit_all(&repo, "B changed file set");
        let (gen_b, manifest_b) = build_generation(&repo, &index);
        assert_eq!(manifest_b["source_revision"]["commit"], commit_b.as_str());
        assert_ne!(gen_a, gen_b);
        std::thread::sleep(Duration::from_millis(15));

        write(&repo, C_ONLY, "only in C\n");
        write(&repo, SHARED_TXT, "shared C content\n");
        let commit_c = commit_all(&repo, "C add file");
        let (gen_c, manifest_c) = build_generation(&repo, &index);
        assert_eq!(manifest_c["source_revision"]["commit"], commit_c.as_str());
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_a, gen_c);
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), commit_c);

        // Dirty/untracked file modifications must never appear in A/B/C.
        write(&repo, SHARED_TXT, "dirty worktree must not appear\n");
        write(&repo, "src/dirty_only.txt", "dirty untracked\n");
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

    fn raw_blob(&self, gen: &str, path: &str) -> Vec<u8> {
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
        output.stdout
    }

    fn sqlite_file_rows(&self, gen: &str, pattern: &str) -> Vec<FileRow> {
        let db = self
            .index
            .join("generations")
            .join(gen)
            .join("index.sqlite");
        let con =
            rusqlite::Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let like = format!("%{}%", escape_like(pattern));
        let mut stmt = con
            .prepare(
                "SELECT path, lang, size, mtime FROM files
                 WHERE path LIKE ?1 ESCAPE '\\'
                 ORDER BY path",
            )
            .unwrap();
        let rows = stmt
            .query_map(rusqlite::params![like], |row| {
                Ok(FileRow {
                    path: row.get(0)?,
                    lang: row.get(1)?,
                    size: row.get(2)?,
                    mtime: row.get(3)?,
                })
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        rows
    }

    fn oracle_files(
        &self,
        gen: &str,
        path: Option<&str>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> Value {
        let limit = limit.unwrap_or(100).clamp(1, 500);
        let offset = offset.unwrap_or(0);
        let rows = self.sqlite_file_rows(gen, path.unwrap_or(""));
        let files: Vec<Value> = rows
            .iter()
            .skip(offset)
            .take(limit)
            .map(|row| {
                json!({
                    "path": row.path,
                    "lang": row.lang,
                    "size": row.size,
                    "mtime": row.mtime,
                })
            })
            .collect();
        let returned = files.len();
        let has_more = rows.len() > offset + returned;
        let next_offset = if has_more && returned > 0 && offset + returned <= 10_000 {
            json!(offset + returned)
        } else {
            Value::Null
        };
        json!({
            "snapshot_id": gen,
            "files": files,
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

fn assert_files_shape(body: &Value) {
    let object = body
        .as_object()
        .unwrap_or_else(|| panic!("not object: {body}"));
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["complete", "files", "next_offset", "snapshot_id"],
        "{body}"
    );
    for file in body["files"].as_array().unwrap() {
        let file = file
            .as_object()
            .unwrap_or_else(|| panic!("not file object: {file}"));
        let mut keys: Vec<&str> = file.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["lang", "mtime", "path", "size"], "{file:?}");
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

async fn gate_files_body_first_frame(
    AxumState(gate): AxumState<BodyGate>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let gate_this = request.method() == axum::http::Method::GET
        && request.uri().path() == FILES_ROUTE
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
async fn retained_http_files_fixed_generations_oracle_pages_routes_and_chain() {
    let fx = FilesFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());

    // All eight previous constructors keep their exact path sets: files is
    // not mounted on any of them.
    for (label, app) in [
        ("file_xref", retained_file_xref_router(Arc::clone(&service))),
        (
            "file_xref_history",
            retained_file_xref_history_router(Arc::clone(&service)),
        ),
        (
            "file_xref_history_refs",
            retained_file_xref_history_refs_router(Arc::clone(&service)),
        ),
        (
            "file_xref_history_refs_blame",
            retained_file_xref_history_refs_blame_router(Arc::clone(&service)),
        ),
        (
            "search_default",
            retained_file_xref_history_refs_blame_search_router(Arc::clone(&service)),
        ),
        (
            "search_with_deadline",
            retained_file_xref_history_refs_blame_search_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "search_symbols_default",
            retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&service)),
        ),
        (
            "search_symbols_with_deadline",
            retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
    ] {
        assert_eq!(
            oneshot_status(
                app,
                "GET",
                &files_url(Some(&fx.gen_a), Some("shared"), Some(5), None, ""),
            )
            .await,
            StatusCode::NOT_FOUND,
            "{label}"
        );
    }

    // New constructor keeps the seven existing retained routes and adds GET
    // /api/v1/files; unmounted paths stay 404.
    for (label, uri, expected) in [
        (
            "file mounted",
            format!("/api/v1/file?path={SHARED_C}&snapshot_id={}", fx.gen_a),
            StatusCode::OK,
        ),
        (
            "refs mounted",
            "/api/v1/refs?symbol_id=abc".to_string(),
            StatusCode::BAD_REQUEST,
        ),
        (
            "blame mounted",
            "/api/v1/file/blame?path=src/shared.c".to_string(),
            StatusCode::BAD_REQUEST,
        ),
        (
            "history mounted",
            "/api/v1/file/history/pages".to_string(),
            StatusCode::BAD_REQUEST,
        ),
        (
            "search mounted",
            "/api/v1/search?q=shared_fn&snapshot_id=not-resident".to_string(),
            StatusCode::CONFLICT,
        ),
        (
            "symbols mounted",
            "/api/v1/symbols?name=shared_fn&snapshot_id=not-resident".to_string(),
            StatusCode::CONFLICT,
        ),
        (
            "files mounted",
            "/api/v1/files?path=shared&snapshot_id=not-resident".to_string(),
            StatusCode::CONFLICT,
        ),
    ] {
        assert_eq!(
            oneshot_status(
                retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(
                    &service
                )),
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
            retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(&service)),
            "GET",
            "/api/v1/health",
        )
        .await,
        StatusCode::NOT_FOUND
    );

    let (port, server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(&service)),
    )
    .await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let (default_b_port, default_b) = start_default_http(&fx.index, &fx.gen_b).await;

    let tombstone = b"gen-current-tombstone-must-never-be-read\n";
    fs::write(fx.index.join("CURRENT"), tombstone).unwrap();

    for (gen, default_port) in [
        (fx.gen_a.as_str(), default_a_port),
        (fx.gen_b.as_str(), default_b_port),
    ] {
        // SQLite rows path/lang/size/mtime independently cross-checked against
        // raw Git blobs (size) and captured stored mtime (not current stat).
        let all_rows = fx.sqlite_file_rows(gen, "");
        assert!(!all_rows.is_empty());
        for row in &all_rows {
            let raw = fx.raw_blob(gen, &row.path);
            assert_eq!(
                row.size,
                raw.len() as i64,
                "{gen}: Git blob size mismatch for {}",
                row.path
            );
        }

        for (path, limit, offset) in [
            (Some(""), None, None),
            (Some(""), Some(100), None),
            (Some("target"), None, None),
            (Some("shared"), None, None),
            (Some("中文 空格+100%"), None, None),
            (Some("casemix"), None, None),
            (Some("lit%one"), None, None),
            (Some("litXone"), None, None),
            (Some("under_score"), None, None),
            (Some("underXscore"), None, None),
            (Some("%"), None, None),
            (Some("\\"), None, None),
            (Some("many/file_"), None, None),
            (Some("many/file_"), Some(2), Some(0)),
            (Some("many/file_"), Some(2), Some(2)),
            (Some("many/file_"), Some(2), Some(4)),
            (Some("many/file_"), Some(2), Some(6)),
            (Some("many/file_"), Some(2), Some(8)),
            (Some("many/file_"), Some(100), Some(10_000)),
            (Some("zzz_no_such_9f3a"), None, None),
        ] {
            let url = files_url(Some(gen), path, limit, offset, "");
            let (status, payload, _) = parity_get(port, default_port, &url).await;
            assert_eq!(status, 200, "{url}: {payload}");
            assert_files_shape(&payload);
            assert_eq!(payload["snapshot_id"], gen);
            let expected = fx.oracle_files(gen, path, limit, offset);
            assert_eq!(payload, expected, "{url}");
        }

        let (_, target_payload, _) = parity_get(
            port,
            default_port,
            &files_url(Some(gen), Some("target"), None, None, ""),
        )
        .await;
        assert_eq!(
            target_payload["files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["path"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["src/dup/target.c", "src/other/target.c"]
        );
        let (_, unicode_payload, _) = parity_get(
            port,
            default_port,
            &files_url(Some(gen), Some("中文 空格+100%"), None, None, ""),
        )
        .await;
        assert_eq!(
            unicode_payload["files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["path"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec![DIR_A, DIR_B]
        );
        let (_, case_payload, _) = parity_get(
            port,
            default_port,
            &files_url(Some(gen), Some("casemix"), None, None, ""),
        )
        .await;
        assert_eq!(case_payload["files"][0]["path"], CASE_MIX);
        let (_, percent_payload, _) = parity_get(
            port,
            default_port,
            &files_url(Some(gen), Some("lit%one"), None, None, ""),
        )
        .await;
        assert_eq!(
            percent_payload["files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["path"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec![LITERAL_PERCENT]
        );
        let (_, underscore_payload, _) = parity_get(
            port,
            default_port,
            &files_url(Some(gen), Some("under_score"), None, None, ""),
        )
        .await;
        assert_eq!(
            underscore_payload["files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["path"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec![UNDERSCORE]
        );
        let (_, percent_any, _) = parity_get(
            port,
            default_port,
            &files_url(Some(gen), Some("%"), None, None, ""),
        )
        .await;
        assert!(percent_any["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["path"].as_str().unwrap().contains('%')));
        assert!(percent_any["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["path"] == DIR_A));
        assert_eq!(
            percent_any["files"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row["path"] == LITERAL_ADJACENT)
                .count(),
            0
        );

        let (_, many_full, _) = parity_get(
            port,
            default_port,
            &files_url(Some(gen), Some("many/file_"), None, None, ""),
        )
        .await;
        let many_paths: Vec<&str> = many_full["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["path"].as_str().unwrap())
            .collect();
        if gen == fx.gen_a.as_str() {
            assert_eq!(
                many_paths,
                vec![
                    "src/many/file_0.txt",
                    "src/many/file_1.txt",
                    "src/many/file_2.txt",
                    "src/many/file_3.txt",
                    "src/many/file_4.txt"
                ]
            );
        } else {
            assert_eq!(
                many_paths,
                vec![
                    "src/many/file_0.txt",
                    "src/many/file_2.txt",
                    "src/many/file_3.txt",
                    "src/many/file_5.txt"
                ]
            );
        }

        // Empty query matches all indexed files (existing behavior).
        let (_, empty_name, _) = parity_get(
            port,
            default_port,
            &files_url(Some(gen), Some(""), Some(100), None, ""),
        )
        .await;
        assert_eq!(
            empty_name["files"].as_array().unwrap().len(),
            fx.sqlite_file_rows(gen, "").len()
        );
        assert_eq!(empty_name["complete"], true);
        let (_, no_hit, _) = parity_get(
            port,
            default_port,
            &files_url(Some(gen), Some("zzz_no_such_9f3a"), None, None, ""),
        )
        .await;
        assert_eq!(no_hit["files"], json!([]));
        assert_eq!(no_hit["complete"], true);
        assert_eq!(no_hit["next_offset"], Value::Null);

        // limit default 100 / clamp 0->1 / offset=10000 empty tail.
        let (_, clamp_zero, _) = parity_get(
            port,
            default_port,
            &files_url(Some(gen), Some("many/file_"), Some(0), None, ""),
        )
        .await;
        assert_eq!(clamp_zero["files"].as_array().unwrap().len(), 1);
        assert_eq!(clamp_zero["next_offset"], 1);
        assert_eq!(clamp_zero["complete"], false);
        let (_, tail, _) = parity_get(
            port,
            default_port,
            &files_url(Some(gen), Some("many/file_"), Some(10), Some(10_000), ""),
        )
        .await;
        assert_eq!(tail["files"], json!([]));
        assert_eq!(tail["complete"], true);
        assert_eq!(tail["next_offset"], Value::Null);

        // Unknown extra parameters / malicious path-looking params are ignored.
        let base_url = files_url(Some(gen), Some("shared"), Some(20), None, "");
        let (_, base_payload, base_body) = parity_get(port, default_port, &base_url).await;
        for extra in [
            "&future=1",
            "&future=1&future=2",
            "&root=/etc/passwd",
            "&repo=/elsewhere",
            "&commit=deadbeef",
            "&deadline_ms=0",
            "&max%5Fbytes=1",
        ] {
            let url = format!("{base_url}{extra}");
            let (status, payload, body) = parity_get(port, default_port, &url).await;
            assert_eq!(status, 200, "{url}: {payload}");
            assert_files_shape(&payload);
            assert_eq!(body, base_body, "{url}");
            assert_eq!(payload, base_payload, "{url}");
        }

        // Query validation errors and strict pin/query parity.
        for url in [
            format!("/api/v1/files?snapshot_id={gen}"),
            format!("/api/v1/files?path=shared&snapshot_id={gen}&limit=-1"),
            format!("/api/v1/files?path=shared&snapshot_id={gen}&limit=abc"),
            format!("/api/v1/files?path=shared&snapshot_id={gen}&limit=1&limit=2"),
            format!("/api/v1/files?path=shared&snapshot_id={gen}&offset=10001"),
            format!("/api/v1/files?path=shared&snapshot_id={gen}&path=other"),
            format!("/api/v1/files?path=shared&snapshot_id={gen}&offset=18446744073709551616"),
        ] {
            let (status, error, _) = parity_get(port, default_port, &url).await;
            assert_error_envelope(status, &error, 400, "bad_request");
        }
    }

    // Bad pins: empty/invalid/padded/non-resident/traversal are typed 409,
    // zero admission and zero cold-load; CURRENT is a tombstone.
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
        let url = files_url(Some(bad_pin), Some("shared"), Some(5), None, "");
        let (status, headers, error, _) = http_json(port, "GET", &url).await;
        assert_error_envelope(status, &error, 409, "snapshot_mismatch");
        assert_eq!(header_value(&headers, "retry-after"), None);
        let (default_status, _, default_body) = http_raw(default_a_port, "GET", &url).await;
        assert_eq!(default_status, 409, "{bad_pin}: {:?}", default_body);
        let default_json: Value = serde_json::from_slice(&default_body).unwrap();
        assert_eq!(default_json["code"], "snapshot_mismatch");
        assert_eq!(default_json["retryable"], false);
        // Pin precedence wins over valid-parsed query bounds errors.
        let precedence_url = files_url(Some(bad_pin), Some("shared"), None, Some(10_001), "");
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

    // Fixed A path discovery -> fixed A file/xref content, then default A->B
    // switch keeps pinned A continuation/content isolated from B/missing files.
    let a_shared_files = files_url(Some(&fx.gen_a), Some("shared.c"), Some(10), None, "");
    let (status, a_meta, _) = parity_get(port, default_a_port, &a_shared_files).await;
    assert_eq!(status, 200, "{a_meta}");
    assert_eq!(a_meta["files"][0]["path"], SHARED_C);
    let file_a_url = format!(
        "{FILE_ROUTE}?path={}&snapshot_id={}",
        query_encode(SHARED_C),
        query_encode(&fx.gen_a)
    );
    let (status, file_a, _) = parity_get(port, default_a_port, &file_a_url).await;
    assert_eq!(status, 200, "{file_a}");
    assert_eq!(file_a["snapshot_id"], fx.gen_a);
    let expected_a_text = String::from_utf8(fx.raw_blob(&fx.gen_a, SHARED_C)).unwrap();
    assert_eq!(
        file_a["lines"].as_array().unwrap()[0],
        expected_a_text.lines().next().unwrap()
    );
    let xref_a_url = format!(
        "{XREF_ROUTE}?path={}&line=0&character=4&snapshot_id={}",
        query_encode(SHARED_C),
        query_encode(&fx.gen_a)
    );
    let (status, xref_a, _) = parity_get(port, default_a_port, &xref_a_url).await;
    assert_eq!(status, 200, "{xref_a}");
    assert_eq!(xref_a["snapshot_id"], fx.gen_a);

    let a_page_url = files_url(Some(&fx.gen_a), Some("many/file_"), Some(2), Some(2), "");
    let (status, a_page2, _) = parity_get(port, default_a_port, &a_page_url).await;
    assert_eq!(status, 200, "{a_page2}");
    assert_eq!(
        a_page2,
        fx.oracle_files(&fx.gen_a, Some("many/file_"), Some(2), Some(2))
    );
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();

    let b_page_url = files_url(None, Some("many/file_"), Some(2), Some(2), "");
    let (status, b_no_pin_page2, _) = parity_get(port, default_b_port, &b_page_url).await;
    assert_eq!(status, 200, "{b_no_pin_page2}");
    assert_eq!(b_no_pin_page2["snapshot_id"], fx.gen_b);
    assert_eq!(
        b_no_pin_page2,
        fx.oracle_files(&fx.gen_b, Some("many/file_"), Some(2), Some(2))
    );
    let (status, a_page2_still, _) = parity_get(port, default_a_port, &a_page_url).await;
    assert_eq!(status, 200, "{a_page2_still}");
    assert_eq!(a_page2_still, a_page2);
    assert_ne!(a_page2_still, b_no_pin_page2);

    let file_b_url = format!(
        "{FILE_ROUTE}?path={}&snapshot_id={}",
        query_encode(SHARED_C),
        query_encode(&fx.gen_b)
    );
    let (status, file_b, _) = parity_get(port, default_b_port, &file_b_url).await;
    assert_eq!(status, 200, "{file_b}");
    assert_eq!(file_b["snapshot_id"], fx.gen_b);
    assert_ne!(file_b["lines"], file_a["lines"]);
    let expected_b_text = String::from_utf8(fx.raw_blob(&fx.gen_b, SHARED_C)).unwrap();
    assert_eq!(
        file_b["lines"].as_array().unwrap()[0],
        expected_b_text.lines().next().unwrap()
    );
    let (status, file_a_after_switch, _) = parity_get(port, default_a_port, &file_a_url).await;
    assert_eq!(status, 200, "{file_a_after_switch}");
    assert_eq!(file_a_after_switch, file_a);

    // A-only path exists in A but is missing in B: pinned B file is 404, no
    // implicit fallback to A; pinned A still reads real A content.
    let a_only_a_file = format!(
        "{FILE_ROUTE}?path={}&snapshot_id={}",
        query_encode(A_ONLY),
        query_encode(&fx.gen_a)
    );
    let a_only_b_file = format!(
        "{FILE_ROUTE}?path={}&snapshot_id={}",
        query_encode(A_ONLY),
        query_encode(&fx.gen_b)
    );
    let (status, a_only_payload, _) = parity_get(port, default_a_port, &a_only_a_file).await;
    assert_eq!(status, 200, "{a_only_payload}");
    let (status, b_file_error, _) = parity_get(port, default_b_port, &a_only_b_file).await;
    assert_error_envelope(status, &b_file_error, 404, "not_found");

    // Dirty/untracked and C-only files never leak into A/B results.
    for gen in [&fx.gen_a, &fx.gen_b] {
        for query in ["dirty", "b_only", "a_only", "c_only"] {
            let url = files_url(Some(gen), Some(query), Some(20), None, "");
            let (status, _, payload, _) = http_json(port, "GET", &url).await;
            assert_eq!(status, 200, "{query}: {payload}");
            let expected = fx.oracle_files(gen, Some(query), Some(20), None);
            assert_eq!(payload, expected, "{query}");
            if query == "dirty" || query == "c_only" {
                assert_eq!(payload["files"], json!([]), "{query}");
            }
        }
    }

    // HEAD follows axum GET-only default fallback (success and error), not 405.
    for url in [
        files_url(Some(&fx.gen_a), Some("shared"), Some(10), None, ""),
        "/api/v1/files".to_string(),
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
            &files_url(None, Some("shared"), None, None, ""),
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
async fn retained_http_files_deadline_constructor_compatibility_and_no_default() {
    let fx = FilesFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());

    let (normal_port, normal_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(&service)),
    )
    .await;
    let (zero_port, zero_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(
            Arc::clone(&service),
            Duration::ZERO,
        ),
    )
    .await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;

    let files_url_a = files_url(Some(&fx.gen_a), Some("shared"), Some(20), None, "");
    let (status, normal_files, _) = parity_get(normal_port, default_a_port, &files_url_a).await;
    assert_eq!(status, 200, "{normal_files}");
    assert_eq!(
        normal_files,
        fx.oracle_files(&fx.gen_a, Some("shared"), Some(20), None)
    );
    let search_url = format!(
        "/api/v1/search?q={}&snapshot_id={}",
        query_encode("shared_fn"),
        query_encode(&fx.gen_a)
    );
    let (status, normal_search, _) = parity_get(normal_port, default_a_port, &search_url).await;
    assert_eq!(status, 200, "{normal_search}");

    // Explicit zero search deadline only affects the search route; files and
    // symbols remain normal; slot/pool/lease recovered afterwards.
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
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);

    let (status, zero_files, _) = parity_get(zero_port, default_a_port, &files_url_a).await;
    assert_eq!(status, 200, "{zero_files}");
    assert_eq!(zero_files, normal_files);
    let symbols_url_a = format!(
        "/api/v1/symbols?name=shared_fn&snapshot_id={}",
        query_encode(&fx.gen_a)
    );
    let (status, zero_symbols, _) = parity_get(zero_port, default_a_port, &symbols_url_a).await;
    assert_eq!(status, 200, "{zero_symbols}");
    let (status, recovered_search, _) = parity_get(normal_port, default_a_port, &search_url).await;
    assert_eq!(status, 200, "{recovered_search}");

    // Previous constructors keep exact path sets (files 404); previous search
    // default/zero deadline and search_symbols symbols routes remain compatible.
    for (label, app) in [
        (
            "old_search_default",
            retained_file_xref_history_refs_blame_search_router(Arc::clone(&service)),
        ),
        (
            "old_search_deadline",
            retained_file_xref_history_refs_blame_search_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
        ),
        (
            "old_search_symbols_default",
            retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&service)),
        ),
        (
            "old_search_symbols_deadline",
            retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
        ),
    ] {
        assert_eq!(
            oneshot_status(app, "GET", &files_url_a).await,
            StatusCode::NOT_FOUND,
            "{label}"
        );
    }
    assert_eq!(
        oneshot_status(
            retained_file_xref_history_refs_blame_search_router(Arc::clone(&service)),
            "GET",
            &symbols_url_a,
        )
        .await,
        StatusCode::NOT_FOUND
    );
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

    // Files errors parity / pin precedence / zero admission for bad pins.
    for url in [
        "/api/v1/files".to_string(),
        "/api/v1/files?path=shared&limit=abc".to_string(),
        "/api/v1/files?path=shared&limit=1&limit=2".to_string(),
        "/api/v1/files?path=shared&offset=10001".to_string(),
    ] {
        let (status, error, _) = parity_get(zero_port, default_a_port, &url).await;
        assert_error_envelope(status, &error, 400, "bad_request");
    }
    let before_bad_pin = service.admission_stats();
    let bad_pin_url = files_url(Some("wrong-pin"), Some("shared"), None, Some(10_001), "");
    let (status, headers, error, _) = http_json(zero_port, "GET", &bad_pin_url).await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    assert_eq!(header_value(&headers, "retry-after"), None);
    let after_bad_pin = service.admission_stats();
    assert_eq!(
        after_bad_pin.executions_started_total,
        before_bad_pin.executions_started_total
    );
    assert_eq!(
        after_bad_pin.queue_entries_total,
        before_bad_pin.queue_entries_total
    );
    let (status, recovered_files, _) = parity_get(normal_port, default_a_port, &files_url_a).await;
    assert_eq!(status, 200, "{recovered_files}");

    // No initialized default: no-pin 503 busy Retry-After: 1, zero admission
    // and zero cold-load/CURRENT read; explicit pin still works.
    let no_default = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(no_default.pin_generation(&fx.gen_a).unwrap());
    let (no_default_port, no_default_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(&no_default)),
    )
    .await;
    let load_attempts_before = no_default.registry_status().load_attempts_total;
    let (status, headers, error, _) = http_json(
        no_default_port,
        "GET",
        &files_url(None, Some("shared"), Some(5), None, ""),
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
        &files_url(Some(&fx.gen_a), Some("shared"), Some(5), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{pinned_a}");
    assert_files_shape(&pinned_a);
    assert_eq!(pinned_a["snapshot_id"], fx.gen_a);
    let (status, _, error, _) = http_json(
        no_default_port,
        "GET",
        &files_url(Some("gen_c_or_unknown"), Some("shared"), None, None, ""),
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_files_queue_saturation_timeout_queued_rst_and_recovery_over_real_tcp() {
    let fx = FilesFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 1, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(&service)),
    )
    .await;

    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let holder_started = service.admission_stats().executions_started_total;
    let queued_url = files_url(None, Some("shared"), Some(10), None, "");
    let queued_task = {
        let queued_url = queued_url.clone();
        tokio::spawn(async move { http_json(port, "GET", &queued_url).await })
    };
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "HTTP files request queued",
    )
    .await;

    let (sat_status, sat_headers, sat_error, _) = http_json(
        port,
        "GET",
        &files_url(None, Some("shared"), Some(1), None, ""),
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
    assert_files_shape(&queued_payload);
    assert_eq!(queued_payload["snapshot_id"], fx.gen_a);
    assert_eq!(
        queued_payload,
        fx.oracle_files(&fx.gen_a, Some("shared"), Some(10), None)
    );
    assert_eq!(service.status().waiting_queued_requests, 0);
    assert_eq!(
        service.admission_stats().executions_started_total,
        holder_started + 1
    );

    let (status, _, unpinned_b, _) = http_json(
        port,
        "GET",
        &files_url(None, Some("shared"), Some(10), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{unpinned_b}");
    assert_eq!(unpinned_b["snapshot_id"], fx.gen_b);
    assert_eq!(
        unpinned_b,
        fx.oracle_files(&fx.gen_b, Some("shared"), Some(10), None)
    );
    let (status, _, explicit_a, _) = http_json(
        port,
        "GET",
        &files_url(Some(&fx.gen_a), Some("shared"), Some(10), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{explicit_a}");
    assert_eq!(explicit_a["snapshot_id"], fx.gen_a);
    assert_eq!(
        explicit_a,
        fx.oracle_files(&fx.gen_a, Some("shared"), Some(10), None)
    );

    // External checkout holds A's only SQLite connection: pinned A files is
    // typed 503 busy; B remains readable; A recovers after drop.
    let prepared_a = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let checkout = prepared_a.acquire_checkout().unwrap();
    let admission_before_no_idle = service.admission_stats();
    let (status, headers, error, _) = http_json(
        port,
        "GET",
        &files_url(Some(&fx.gen_a), Some("shared"), Some(10), None, ""),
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
        &files_url(Some(&fx.gen_b), Some("shared"), Some(10), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{still_b}");
    assert_eq!(still_b["snapshot_id"], fx.gen_b);
    drop(checkout);
    drop(prepared_a);
    let (status, _, recovered_a, _) = http_json(
        port,
        "GET",
        &files_url(Some(&fx.gen_a), Some("shared"), Some(10), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{recovered_a}");
    assert_eq!(recovered_a["snapshot_id"], fx.gen_a);

    // Real TCP zero-linger queued RST: cleanup with zero extra execution.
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
        files_url(Some(&fx.gen_a), Some("shared"), Some(10), None, "")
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
        "queued RST must never execute blocking file work"
    );
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    wait_admission_idle(&service).await;
    let (status, _, after_rst_b, _) = http_json(
        port,
        "GET",
        &files_url(Some(&fx.gen_b), Some("shared"), Some(10), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{after_rst_b}");
    assert_eq!(after_rst_b["snapshot_id"], fx.gen_b);

    // Short queue timeout: typed 503 busy Retry-After 1, zero extra execution.
    let timeout_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_millis(150)),
    )
    .unwrap();
    drop(timeout_service.initialize_default(&fx.gen_a).unwrap());
    drop(timeout_service.pin_generation(&fx.gen_b).unwrap());
    let (timeout_port, timeout_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(
            &timeout_service,
        )),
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
            &files_url(Some(&fx.gen_a), Some("shared"), Some(10), None, ""),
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
        &files_url(Some(&fx.gen_b), Some("shared"), Some(10), None, ""),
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
async fn retained_http_files_body_gate_head_direct_drop_and_rst_ownership_release() {
    let fx = FilesFixture::new();
    let held_url = files_url(Some(&fx.gen_a), Some("shared"), Some(20), None, "");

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
        retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(&service))
            .layer(axum::middleware::from_fn_with_state(
                gate.clone(),
                gate_files_body_first_frame,
            ));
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
        fx.oracle_files(&fx.gen_a, Some("shared"), Some(20), None)
    );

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
        .expect("gated files response must produce its first real body frame");
    let stats = service.admission_stats();
    assert_eq!(stats.in_flight_now, 0);
    assert_eq!(stats.executing_now, 0);
    assert_eq!(stats.available_permits, 1);
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();

    let (status, _, b_payload, _) = http_json(
        port,
        "GET",
        &files_url(None, Some("shared"), Some(20), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(b_payload["snapshot_id"], fx.gen_b);
    assert_eq!(
        b_payload,
        fx.oracle_files(&fx.gen_b, Some("shared"), Some(20), None)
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
    .expect("draining gated files response must complete")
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
        "A release after gated files body drain",
    )
    .await;
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, c_payload, _) = http_json(
        port,
        "GET",
        &files_url(Some(&fx.gen_c), Some("c_only"), Some(10), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{c_payload}");
    assert_eq!(c_payload["snapshot_id"], fx.gen_c);
    assert_eq!(
        c_payload,
        fx.oracle_files(&fx.gen_c, Some("c_only"), Some(10), None)
    );
    assert_eq!(service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;

    // Direct Router unpolled Response holds A until dropped.
    let direct_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(direct_service.initialize_default(&fx.gen_a).unwrap());
    drop(direct_service.pin_generation(&fx.gen_b).unwrap());
    direct_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let direct_app = retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(
        &direct_service,
    ));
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
        &files_url(Some(&fx.gen_c), Some("c_only"), Some(10), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{direct_c}");
    assert_eq!(direct_c["snapshot_id"], fx.gen_c);
    assert_eq!(
        direct_c,
        fx.oracle_files(&fx.gen_c, Some("c_only"), Some(10), None)
    );
    assert_eq!(direct_service.history_stats().active_sessions, 0);
    stop_router(direct_server).await;

    // Zero-linger RST at body gate releases A and allows C load/read.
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
        retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(&rst_service))
            .layer(axum::middleware::from_fn_with_state(
                rst_gate.clone(),
                gate_files_body_first_frame,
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
        .expect("round2 gated files response must produce first body frame");
    rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after zero-linger client RST at files body gate",
    )
    .await;
    drop(rst_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, rst_c, _) = http_json(
        rst_port,
        "GET",
        &files_url(Some(&fx.gen_c), Some("c_only"), Some(10), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{rst_c}");
    assert_eq!(rst_c["snapshot_id"], fx.gen_c);
    assert_eq!(rst_service.history_stats().active_sessions, 0);
    assert_eq!(rst_service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(rst_server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_files_real_10002_file_hard_cap_order_and_pages() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, "src/seed.txt", "seed\n");
    for number in 0..10002 {
        write(&repo, &format!("src/many/f_{number:05}.txt"), "x\n");
    }
    let commit = commit_all(&repo, "10002 files");
    let (gen, manifest) = build_generation(&repo, &index);
    assert_eq!(manifest["source_revision"]["commit"], commit.as_str());
    // Independent SQLite rows + raw Git blob oracle for the big fixture.
    fn rows(index: &Path, gen: &str, pattern: &str) -> Vec<FileRow> {
        let db = index.join("generations").join(gen).join("index.sqlite");
        let con =
            rusqlite::Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let like = format!("%{}%", escape_like(pattern));
        let mut stmt = con
            .prepare(
                "SELECT path, lang, size, mtime FROM files WHERE path LIKE ?1 ESCAPE '\\' ORDER BY path",
            )
            .unwrap();
        let out = stmt
            .query_map(rusqlite::params![like], |row| {
                Ok(FileRow {
                    path: row.get(0)?,
                    lang: row.get(1)?,
                    size: row.get(2)?,
                    mtime: row.get(3)?,
                })
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        out
    }
    fn oracle(rows: &[FileRow], gen: &str, limit: Option<usize>, offset: Option<usize>) -> Value {
        let limit = limit.unwrap_or(100).clamp(1, 500);
        let offset = offset.unwrap_or(0);
        let files: Vec<Value> = rows
            .iter()
            .skip(offset)
            .take(limit)
            .map(|row| {
                json!({
                    "path": row.path,
                    "lang": row.lang,
                    "size": row.size,
                    "mtime": row.mtime,
                })
            })
            .collect();
        let returned = files.len();
        let has_more = rows.len() > offset + returned;
        let next_offset = if has_more && returned > 0 && offset + returned <= 10_000 {
            json!(offset + returned)
        } else {
            Value::Null
        };
        json!({
            "snapshot_id": gen,
            "files": files,
            "next_offset": next_offset,
            "complete": !has_more,
        })
    }
    let all_rows = rows(&index, &gen, "src/many/f_");
    assert_eq!(all_rows.len(), 10002);
    assert!(all_rows.iter().all(|row| row.size == 2));
    let raw_first = Command::new("git")
        .current_dir(&repo)
        .args([
            "-c",
            "core.quotepath=false",
            "show",
            &format!("{commit}:src/many/f_00000.txt"),
        ])
        .output()
        .unwrap();
    assert_eq!(raw_first.stdout, b"x\n");
    assert_eq!(raw_first.stdout.len() as i64, all_rows[0].size);

    let service =
        RetainedService::new(&index, &repo, service_options(1, 2, Duration::from_secs(2))).unwrap();
    drop(service.initialize_default(&gen).unwrap());
    let (port, server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(&service)),
    )
    .await;

    let default_first = {
        let (status, headers, payload, _) = http_json(
            port,
            "GET",
            &files_url(Some(&gen), Some("src/many/f_"), None, None, ""),
        )
        .await;
        assert_eq!(status, 200, "{payload}");
        assert_eq!(
            header_value(&headers, "content-type"),
            Some("application/json")
        );
        assert_files_shape(&payload);
        assert_eq!(payload, oracle(&all_rows, &gen, None, None));
        payload
    };
    assert_eq!(default_first["files"].as_array().unwrap().len(), 100);
    assert_eq!(default_first["files"][0]["path"], "src/many/f_00000.txt");
    assert_eq!(default_first["files"][99]["path"], "src/many/f_00099.txt");
    assert_eq!(default_first["next_offset"], 100);
    assert_eq!(default_first["complete"], false);

    let clamp_500 = {
        let (status, _, payload, _) = http_json(
            port,
            "GET",
            &files_url(Some(&gen), Some("src/many/f_"), Some(999), None, ""),
        )
        .await;
        assert_eq!(status, 200, "{payload}");
        assert_files_shape(&payload);
        assert_eq!(payload, oracle(&all_rows, &gen, Some(999), None));
        payload
    };
    assert_eq!(clamp_500["files"].as_array().unwrap().len(), 500);
    assert_eq!(clamp_500["next_offset"], 500);
    assert_eq!(clamp_500["complete"], false);

    for offset in [0usize, 2, 4] {
        let (status, _, payload, _) = http_json(
            port,
            "GET",
            &files_url(Some(&gen), Some("src/many/f_"), Some(2), Some(offset), ""),
        )
        .await;
        assert_eq!(status, 200, "offset={offset}: {payload}");
        assert_eq!(payload, oracle(&all_rows, &gen, Some(2), Some(offset)));
    }
    let before_cap = {
        let (status, _, payload, _) = http_json(
            port,
            "GET",
            &files_url(Some(&gen), Some("src/many/f_"), Some(2), Some(9998), ""),
        )
        .await;
        assert_eq!(status, 200, "{payload}");
        assert_eq!(
            [
                payload["files"][0]["path"].as_str().unwrap(),
                payload["files"][1]["path"].as_str().unwrap()
            ],
            ["src/many/f_09998.txt", "src/many/f_09999.txt"]
        );
        assert_eq!(payload["next_offset"], 10_000);
        assert_eq!(payload["complete"], false);
        payload
    };
    let _ = before_cap;

    let at_cap = {
        let (status, _, payload, _) = http_json(
            port,
            "GET",
            &files_url(Some(&gen), Some("src/many/f_"), Some(1), Some(10_000), ""),
        )
        .await;
        assert_eq!(status, 200, "{payload}");
        assert_eq!(payload["files"][0]["path"], "src/many/f_10000.txt");
        assert_eq!(payload["files"].as_array().unwrap().len(), 1);
        assert_eq!(payload["next_offset"], Value::Null);
        assert_eq!(payload["complete"], false);
        assert_eq!(payload, oracle(&all_rows, &gen, Some(1), Some(10_000)));
        payload
    };
    assert_eq!(at_cap["complete"], false);
    assert_eq!(at_cap["next_offset"], Value::Null);

    let combined = {
        let (status, _, payload, _) = http_json(
            port,
            "GET",
            &files_url(Some(&gen), Some("src/many/f_"), Some(4), Some(9998), ""),
        )
        .await;
        assert_eq!(status, 200, "{payload}");
        let paths: Vec<&str> = payload["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["path"].as_str().unwrap())
            .collect();
        assert_eq!(
            paths,
            vec![
                "src/many/f_09998.txt",
                "src/many/f_09999.txt",
                "src/many/f_10000.txt",
                "src/many/f_10001.txt"
            ]
        );
        assert_eq!(payload["complete"], true);
        assert_eq!(payload["next_offset"], Value::Null);
        assert_eq!(payload, oracle(&all_rows, &gen, Some(4), Some(9998)));
        payload
    };
    assert_eq!(combined["complete"], true);

    let (status, _, error, _) = http_json(
        port,
        "GET",
        &files_url(Some(&gen), Some("src/many/f_"), Some(1), Some(10_001), ""),
    )
    .await;
    assert_error_envelope(status, &error, 400, "bad_request");

    assert_eq!(service.history_stats().active_sessions, 0);
    stop_router(server).await;
    drop(service);
    drop(tmp);
}
