//! #246: opt-in retained fixed-generation `GET /api/v1/search/ast` HTTP
//! adapter tests over real Git A/B/C fixtures, raw `git cat-file` UTF-8/UTF-16
//! oracles, default HTTP parity, route/pin/deadline/budget/ownership gates and
//! read-only fingerprint checks.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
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
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;
use tower::ServiceExt;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{AstPlannerBudget, SearcherPool};
use xref_index::{PoolRegistryError, RetainedPoolRegistryOptions};
use xref_server::{
    FileHistoryPagesOptions, RequestGenerationSelector, RetainedService, RetainedServiceError,
    RetainedServiceOptions,
};

const AST_ROUTE: &str = "/api/v1/search/ast";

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
        &["config", "user.email", "retained-search-ast@example.test"],
    );
    git(root, &["config", "user.name", "Retained Search AST Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    git(root, &["config", "core.precomposeunicode", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn write(root: &Path, rel: &str, content: &[u8]) {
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

fn build_generation(repo: &Path, index: &Path) -> String {
    let report = build_index(&IndexOptions::new(repo, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn raw_git_blobs(repo: &Path, commit: &str) -> BTreeMap<String, Vec<u8>> {
    let raw = Command::new("git")
        .current_dir(repo)
        .args(["ls-tree", "-r", "-z", commit])
        .output()
        .unwrap();
    assert!(
        raw.status.success(),
        "{}",
        String::from_utf8_lossy(&raw.stderr)
    );
    let mut blobs = BTreeMap::new();
    for entry in raw.stdout.split(|byte| *byte == 0) {
        if entry.is_empty() {
            continue;
        }
        let tab = entry.iter().position(|byte| *byte == b'\t').unwrap();
        let meta = std::str::from_utf8(&entry[..tab]).unwrap();
        let parts: Vec<&str> = meta.split_whitespace().collect();
        if parts.len() < 3 || parts[1] != "blob" {
            continue;
        }
        let oid = parts[2];
        let path = std::str::from_utf8(&entry[tab + 1..]).unwrap().to_string();
        let blob = Command::new("git")
            .current_dir(repo)
            .args(["cat-file", "blob", oid])
            .output()
            .unwrap();
        assert!(
            blob.status.success(),
            "{}",
            String::from_utf8_lossy(&blob.stderr)
        );
        blobs.insert(path, blob.stdout);
    }
    blobs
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

fn tree_snapshot_excluding(root: &Path, excluded: &[&str]) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, excluded: &[&str], out: &mut BTreeMap<String, Vec<u8>>) {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .unwrap_or_else(|error| panic!("read_dir {}: {error}", dir.display()))
            .map(|entry| entry.unwrap())
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name();
            let name_text = name.to_string_lossy();
            if excluded
                .iter()
                .any(|ex| name_text == *ex || name_text.ends_with(ex))
            {
                continue;
            }
            let path = entry.path();
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let ty = entry.file_type().unwrap();
            if ty.is_dir() {
                out.insert(format!("{rel}/"), Vec::new());
                walk(root, &path, excluded, out);
            } else {
                out.insert(rel, fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, excluded, &mut out);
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

fn ast_url(
    snapshot_id: Option<&str>,
    q: &str,
    limit: Option<usize>,
    cursor: Option<&str>,
    extra: &str,
) -> String {
    let mut url = format!("{AST_ROUTE}?q={}", query_encode(q));
    if let Some(snapshot_id) = snapshot_id {
        url.push_str(&format!("&snapshot_id={}", query_encode(snapshot_id)));
    }
    if let Some(limit) = limit {
        url.push_str(&format!("&limit={limit}"));
    }
    if let Some(cursor) = cursor {
        url.push_str(&format!("&cursor={}", query_encode(cursor)));
    }
    url.push_str(extra);
    url
}

fn utf16_positions(text: &str) -> BTreeMap<usize, (u32, u32)> {
    let mut out = BTreeMap::new();
    out.insert(0, (0, 0));
    let mut line = 0u32;
    let mut character = 0u32;
    for (index, ch) in text.char_indices() {
        let next = index + ch.len_utf8();
        if ch == '\n' {
            line += 1;
            character = 0;
        } else {
            character += ch.len_utf16() as u32;
        }
        out.insert(next, (line, character));
    }
    out
}

fn literal_hits(text: &str, needle: &str) -> Vec<Value> {
    let positions = utf16_positions(text);
    text.match_indices(needle)
        .map(|(start, matched)| {
            let end = start + matched.len();
            let (start_line, start_character) = positions[&start];
            let (end_line, end_character) = positions[&end];
            json!({
                "start_byte": start,
                "end_byte": end,
                "start_line": start_line,
                "start_character": start_character,
                "end_line": end_line,
                "end_character": end_character,
            })
        })
        .collect()
}

fn sort_dedup_hits(mut hits: Vec<Value>) -> Vec<Value> {
    hits.sort_by_key(|hit| {
        (
            hit["start_byte"].as_u64().unwrap(),
            hit["end_byte"].as_u64().unwrap(),
        )
    });
    hits.dedup();
    hits
}

enum OracleExpr<'a> {
    Text(&'a str),
    File(&'a str),
    Not(Box<OracleExpr<'a>>),
    And(Box<OracleExpr<'a>>, Box<OracleExpr<'a>>),
    Or(Box<OracleExpr<'a>>, Box<OracleExpr<'a>>),
}

impl OracleExpr<'_> {
    fn evaluate(&self, path: &str, text: &str) -> (bool, Vec<Value>) {
        match self {
            Self::Text(needle) => {
                let hits = literal_hits(text, needle);
                (!hits.is_empty(), hits)
            }
            Self::File(pattern) => (
                path.to_ascii_lowercase()
                    .contains(&pattern.to_ascii_lowercase()),
                Vec::new(),
            ),
            Self::Not(inner) => (!inner.evaluate(path, text).0, Vec::new()),
            Self::And(left, right) => {
                let (left_match, left_hits) = left.evaluate(path, text);
                let (right_match, right_hits) = right.evaluate(path, text);
                if left_match && right_match {
                    let mut hits = left_hits;
                    hits.extend(right_hits);
                    (true, sort_dedup_hits(hits))
                } else {
                    (false, Vec::new())
                }
            }
            Self::Or(left, right) => {
                let (left_match, left_hits) = left.evaluate(path, text);
                let (right_match, right_hits) = right.evaluate(path, text);
                if left_match || right_match {
                    let mut hits = if left_match { left_hits } else { Vec::new() };
                    if right_match {
                        hits.extend(right_hits);
                    }
                    (true, sort_dedup_hits(hits))
                } else {
                    (false, Vec::new())
                }
            }
        }
    }
}

fn oracle_files(raw: &BTreeMap<String, Vec<u8>>, expr: &OracleExpr<'_>) -> Vec<Value> {
    let mut files = Vec::new();
    for (path, bytes) in raw {
        let text = String::from_utf8(bytes.clone()).unwrap();
        let (matched, hits) = expr.evaluate(path, &text);
        if matched {
            files.push(json!({"path": path, "hits": hits}));
        }
    }
    files
}

fn hex_decode(raw: &str) -> Vec<u8> {
    assert!(raw.len().is_multiple_of(2));
    (0..raw.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&raw[index..index + 2], 16).unwrap())
        .collect()
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn flatten_hit_items(files: &Value) -> Vec<(String, Value)> {
    let mut items = Vec::new();
    for row in files.as_array().unwrap() {
        let path = row["path"].as_str().unwrap().to_string();
        let hits = row["hits"].as_array().unwrap();
        if hits.is_empty() {
            items.push((path, Value::Null));
        } else {
            for hit in hits {
                items.push((path.clone(), hit.clone()));
            }
        }
    }
    items
}

struct AstFixture {
    _tmp: TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    gen_c: String,
    raw_a: BTreeMap<String, Vec<u8>>,
    raw_b: BTreeMap<String, Vec<u8>>,
    raw_c: BTreeMap<String, Vec<u8>>,
    current_before: Vec<u8>,
    index_baseline: BTreeMap<String, String>,
    git_baseline: BTreeMap<String, Vec<u8>>,
    repo_baseline: BTreeMap<String, Vec<u8>>,
}

impl AstFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        init_repo(&repo);
        write(&repo, "src/overlap.c", b"aaaaaaaaaaaa\n");
        write(
            &repo,
            "src/unicode.c",
            "// 😀 猫é target\r\nsecond target".as_bytes(),
        );
        write(&repo, "src/crlf_emoji.c", "😀\r\naaaaaa".as_bytes());
        write(&repo, "docs/no_eol.md", "no-eol 猫".as_bytes());
        write(&repo, "src/multi.c", b"alpha\nbeta alpha\nbeta\n");
        write(&repo, "src/neg.txt", b"forbidden alpha\n");
        write(
            &repo,
            "src/plus+percent%2B.txt",
            b"plus+token space token\nplus+token\nA+%2BB\n",
        );
        write(&repo, "src/bulk.c", "bulk ".repeat(620).as_bytes());
        write(&repo, "src/plain.c", b"nothing here\n");
        write(&repo, "src/b.c", b"beta only\talpha\r\n");
        write(
            &repo,
            "docs/中文 空格+%2B.md",
            "猫 猫\nno-eol 猫".as_bytes(),
        );
        let commit_a = commit_all(&repo, "generation A AST corpus");
        let gen_a = build_generation(&repo, &index);

        write(&repo, "src/multi.c", b"beta only B\n");
        write(&repo, "src/b_only.txt", b"alpha betabonus BONLY\n");
        fs::remove_file(repo.join("src/neg.txt")).unwrap();
        let commit_b = commit_all(&repo, "generation B differing fixed snapshot");
        let gen_b = build_generation(&repo, &index);

        write(&repo, "src/b.c", b"CE only alpha\r\n");
        let commit_c = commit_all(&repo, "generation C later snapshot");
        let gen_c = build_generation(&repo, &index);
        assert_ne!(gen_a, gen_b);
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_a, gen_c);

        // Live HEAD D and dirty/untracked worktree after A/B/C builds: fixed
        // snapshots and the in-memory default B must never see these.
        write(&repo, "src/b.c", b"LIVE D HEAD alpha beta\n");
        let _commit_d = commit_all(&repo, "live HEAD D after pinned generations");
        write(&repo, "src/multi.c", b"DIRTY alpha beta\n");
        write(&repo, "src/untracked.txt", b"untracked alpha\n");

        let raw_a = raw_git_blobs(&repo, &commit_a);
        let raw_b = raw_git_blobs(&repo, &commit_b);
        let raw_c = raw_git_blobs(&repo, &commit_c);
        assert_ne!(raw_a, raw_b);
        assert!(!raw_b.contains_key("src/neg.txt"));
        assert!(raw_b.contains_key("src/b_only.txt"));
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&current_before).trim(),
            gen_c.as_str()
        );
        let index_baseline = fingerprint_tree(&index);
        let git_baseline = tree_snapshot_excluding(&repo.join(".git"), &[]);
        let repo_baseline = tree_snapshot_excluding(&repo, &[".git"]);
        Self {
            _tmp: tmp,
            repo,
            index,
            gen_a,
            gen_b,
            gen_c,
            raw_a,
            raw_b,
            raw_c,
            current_before,
            index_baseline,
            git_baseline,
            repo_baseline,
        }
    }

    fn assert_readonly_unchanged(&self) {
        assert_eq!(
            fs::read(self.index.join("CURRENT")).unwrap(),
            self.current_before
        );
        assert_eq!(fingerprint_tree(&self.index), self.index_baseline);
        assert_eq!(
            tree_snapshot_excluding(&self.repo.join(".git"), &[]),
            self.git_baseline
        );
        assert_eq!(
            tree_snapshot_excluding(&self.repo, &[".git"]),
            self.repo_baseline
        );
    }
}

fn service_options(
    max_resident: usize,
    workers: usize,
    max_queued: usize,
    queue_timeout: Duration,
) -> RetainedServiceOptions {
    RetainedServiceOptions {
        registry: RetainedPoolRegistryOptions {
            max_resident_generations: max_resident,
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

async fn start_default_ast_http(
    index: &Path,
    generation: &str,
    budget: Option<AstPlannerBudget>,
) -> (u16, tokio::task::JoinHandle<()>) {
    let pool = SearcherPool::open_generation(index, generation, 2).unwrap();
    let app = match budget {
        Some(budget) => {
            xref_server::router_with_workers_and_ast_budget(pool, None, 2, Vec::new(), budget)
        }
        None => xref_server::router_with_workers(pool, None, 2, Vec::new()),
    };
    start_router(app).await
}

fn start_ast_router(service: &Arc<RetainedService>, old: &str, new: &str) -> axum::Router {
    xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_router(
        Arc::clone(service),
        old,
        new,
    )
    .unwrap()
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

fn assert_ast_shape(body: &Value) {
    let object = body
        .as_object()
        .unwrap_or_else(|| panic!("not object: {body}"));
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "candidate_files",
            "complete",
            "exhausted",
            "files",
            "full_scan",
            "next_cursor",
            "partial",
            "partial_reason",
            "scanned_files",
            "snapshot_id",
            "truncated"
        ],
        "{body}"
    );
    for file in body["files"].as_array().unwrap() {
        let file_object = file.as_object().unwrap();
        assert_eq!(file_object.len(), 2, "{file}");
        assert!(file_object.contains_key("path"));
        assert!(file_object.contains_key("hits"));
        for hit in file["hits"].as_array().unwrap() {
            let hit_object = hit.as_object().unwrap();
            assert_eq!(hit_object.len(), 6, "hit must be closed six fields: {hit}");
            for key in [
                "start_byte",
                "end_byte",
                "start_line",
                "start_character",
                "end_line",
                "end_character",
            ] {
                assert!(hit_object.get(key).is_some_and(Value::is_u64), "{hit}");
            }
        }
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

async fn gate_ast_body_first_frame(
    AxumState(gate): AxumState<BodyGate>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let gate_this = request.method() == axum::http::Method::GET
        && request.uri().path() == AST_ROUTE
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

fn old_constructor_apps_46(service: &Arc<RetainedService>) -> Vec<(&'static str, axum::Router)> {
    vec![
        ("old_00", xref_server::retained_file_xref_history_refs_blame_router(Arc::clone(service))),
        ("old_01", xref_server::retained_file_xref_history_refs_blame_search_router(Arc::clone(service))),
        ("old_02", xref_server::retained_file_xref_history_refs_blame_search_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_03", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(service))),
        ("old_04", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_05", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router(Arc::clone(service))),
        ("old_06", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_07", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router(Arc::clone(service))),
        ("old_08", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_09", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router(Arc::clone(service))),
        ("old_10", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_11", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router(Arc::clone(service))),
        ("old_12", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_13", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_router(Arc::clone(service))),
        ("old_14", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_15", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_router(Arc::clone(service))),
        ("old_16", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_17", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_router(Arc::clone(service), "gen-old", "gen-new").unwrap()),
        ("old_18", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_router_with_deadline(Arc::clone(service), "gen-old", "gen-new", Duration::from_secs(5)).unwrap()),
        ("old_19", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_router(Arc::clone(service), "gen-old", "gen-new").unwrap()),
        ("old_20", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_router_with_deadline(Arc::clone(service), "gen-old", "gen-new", Duration::from_secs(5)).unwrap()),
        ("old_21", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_router(Arc::clone(service))),
        ("old_22", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_23", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_router(Arc::clone(service))),
        ("old_24", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_25", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_router(Arc::clone(service))),
        ("old_26", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_27", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router(Arc::clone(service))),
        ("old_28", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_29", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router(Arc::clone(service))),
        ("old_30", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_31", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router(Arc::clone(service))),
        ("old_32", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_33", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router(Arc::clone(service))),
        ("old_34", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_35", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router(Arc::clone(service))),
        ("old_36", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_37", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(Arc::clone(service))),
        ("old_38", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_39", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_router(Arc::clone(service))),
        ("old_40", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_41", xref_server::retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(service))),
        ("old_42", xref_server::retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_43", xref_server::retained_file_xref_history_refs_router(Arc::clone(service))),
        ("old_44", xref_server::retained_file_xref_history_router(Arc::clone(service))),
        ("old_45", xref_server::retained_file_xref_router(Arc::clone(service))),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_search_ast_real_git_oracle_parity_routes_pins_and_readonly() {
    let fx = AstFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 2, 8, Duration::from_secs(2)),
    )
    .unwrap();
    // Default B while CURRENT on disk is C; pinned A; C non-resident.
    drop(service.initialize_default(&fx.gen_b).unwrap());
    drop(service.pin_generation(&fx.gen_a).unwrap());
    assert!(matches!(
        service
            .prepare_request(RequestGenerationSelector::Pinned(fx.gen_c.clone()))
            .unwrap_err(),
        RetainedServiceError::PinNotResident { .. }
    ));

    // New constructor validates fixed pair syntax exactly like #240/#244.
    let err = xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_router(
        Arc::clone(&service),
        "bad/pin",
        &fx.gen_b,
    )
    .unwrap_err();
    match err {
        RetainedServiceError::Registry(PoolRegistryError::InvalidGeneration { reason, .. }) => {
            assert!(reason.contains("old_snapshot_id"), "{reason}")
        }
        other => panic!("unexpected constructor error: {other:?}"),
    }
    let err = xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_router_with_deadline(
        Arc::clone(&service),
        &fx.gen_a,
        "..",
        Duration::from_secs(3),
    )
    .unwrap_err();
    match err {
        RetainedServiceError::Registry(PoolRegistryError::InvalidGeneration { reason, .. }) => {
            assert!(reason.contains("new_snapshot_id"), "{reason}")
        }
        other => panic!("unexpected deadline constructor error: {other:?}"),
    }
    let app = start_ast_router(&service, &fx.gen_a, &fx.gen_b);
    let deadline_app = xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_router_with_deadline(
        Arc::clone(&service),
        &fx.gen_a,
        &fx.gen_b,
        Duration::from_secs(3),
    )
    .unwrap();
    assert_ne!(
        oneshot_status(
            deadline_app,
            "GET",
            &ast_url(Some(&fx.gen_a), "alpha", Some(1), None, "")
        )
        .await,
        StatusCode::NOT_FOUND
    );

    // All 27 routes mounted; unknown path 404; all 46 previous constructors keep
    // the AST path absent (404).
    let new_paths = [
        "/api/v1/file",
        "/api/v1/xref",
        "/api/v1/file/diff",
        "/api/v1/file/history",
        "/api/v1/directory/history",
        "/api/v1/file/history/pages",
        "/api/v1/directory/history/pages",
        AST_ROUTE,
        "/api/v1/refs",
        "/api/v1/file/blame",
        "/api/v1/search",
        "/api/v1/symbols",
        "/api/v1/files",
        "/api/v1/tree",
        "/api/v1/include",
        "/api/v1/file/symbols",
        "/api/v1/xref/spans",
        "/api/v1/relationships",
        "/api/v1/tree/descendants",
        "/api/v1/file/find",
        "/api/v1/files/prefix",
        "/api/v1/files/basename",
        "/api/v1/files/basename-prefix",
        "/api/v1/symbols/name-prefix",
        "/api/v1/symbols/location",
        "/api/v1/symbols/name-substring",
        "/api/v1/symbols/name-qualified",
    ];
    for path in new_paths {
        let status = oneshot_status(app.clone(), "GET", path).await;
        assert_ne!(
            status,
            StatusCode::NOT_FOUND,
            "new 27-route set missing {path}"
        );
    }
    assert_eq!(
        oneshot_status(app.clone(), "GET", "/api/v1/not-mounted").await,
        StatusCode::NOT_FOUND
    );
    let ast_probe = ast_url(Some(&fx.gen_a), "alpha", Some(1), None, "");
    for (label, old_app) in old_constructor_apps_46(&service) {
        assert_eq!(
            oneshot_status(old_app, "GET", &ast_probe).await,
            StatusCode::NOT_FOUND,
            "old constructor {label} must keep /api/v1/search/ast absent"
        );
    }

    let (port, server) = start_router(app.clone()).await;
    let (default_a_port, default_a) = start_default_ast_http(&fx.index, &fx.gen_a, None).await;
    let (default_b_port, default_b) = start_default_ast_http(&fx.index, &fx.gen_b, None).await;
    let (default_c_port, default_c) = start_default_ast_http(&fx.index, &fx.gen_c, None).await;
    let (file_status, _h, file_payload, _) = http_json(
        port,
        "GET",
        &format!(
            "/api/v1/file?snapshot_id={}&path=src/plain.c",
            query_encode(&fx.gen_b)
        ),
    )
    .await;
    assert_eq!(file_status, 200, "{file_payload}");
    assert_eq!(file_payload["snapshot_id"], fx.gen_b);

    type OracleCase<'a> = (&'a str, OracleExpr<'a>, &'a BTreeMap<String, Vec<u8>>);
    let oracle_cases: Vec<OracleCase<'_>> = vec![
        ("target", OracleExpr::Text("target"), &fx.raw_a),
        ("猫", OracleExpr::Text("猫"), &fx.raw_a),
        (
            "alpha AND beta",
            OracleExpr::And(
                Box::new(OracleExpr::Text("alpha")),
                Box::new(OracleExpr::Text("beta")),
            ),
            &fx.raw_a,
        ),
        (
            "alpha OR 猫",
            OracleExpr::Or(
                Box::new(OracleExpr::Text("alpha")),
                Box::new(OracleExpr::Text("猫")),
            ),
            &fx.raw_a,
        ),
        (
            "alpha AND NOT forbidden",
            OracleExpr::And(
                Box::new(OracleExpr::Text("alpha")),
                Box::new(OracleExpr::Not(Box::new(OracleExpr::Text("forbidden")))),
            ),
            &fx.raw_a,
        ),
        (
            "NOT forbidden",
            OracleExpr::Not(Box::new(OracleExpr::Text("forbidden"))),
            &fx.raw_b,
        ),
        ("file:src/", OracleExpr::File("src/"), &fx.raw_a),
        ("file:plus", OracleExpr::File("plus"), &fx.raw_a),
        (
            "NOT file:docs/",
            OracleExpr::Not(Box::new(OracleExpr::File("docs/"))),
            &fx.raw_a,
        ),
        (
            "file:src/ AND 猫",
            OracleExpr::And(
                Box::new(OracleExpr::File("src/")),
                Box::new(OracleExpr::Text("猫")),
            ),
            &fx.raw_a,
        ),
        ("plus+token", OracleExpr::Text("plus+token"), &fx.raw_a),
        ("A+%2BB", OracleExpr::Text("A+%2BB"), &fx.raw_a),
        (
            "aa OR aaa",
            OracleExpr::Or(
                Box::new(OracleExpr::Text("aa")),
                Box::new(OracleExpr::Text("aaa")),
            ),
            &fx.raw_a,
        ),
    ];
    for (query, expr, raw) in &oracle_cases {
        let is_b = std::ptr::eq(*raw, &fx.raw_b);
        let is_c = std::ptr::eq(*raw, &fx.raw_c);
        let (port_a, default_port, pin) = if is_b {
            (port, default_b_port, fx.gen_b.as_str())
        } else if is_c {
            (port, default_c_port, fx.gen_c.as_str())
        } else {
            (port, default_a_port, fx.gen_a.as_str())
        };
        let url = ast_url(Some(pin), query, Some(500), None, "");
        let (status, response, _) = parity_get(port_a, default_port, &url).await;
        assert_eq!(status, 200, "{query}: {response}");
        assert_ast_shape(&response);
        assert_eq!(response["snapshot_id"], pin, "{query}");
        assert_eq!(
            response["files"],
            json!(oracle_files(raw, expr)),
            "{query}: {response}"
        );
        assert_eq!(response["complete"], true, "{query}: {response}");
        assert_eq!(response["truncated"], false, "{query}: {response}");
        assert_eq!(response["partial"], false, "{query}: {response}");
        assert_eq!(response["exhausted"], false, "{query}: {response}");
        assert_eq!(
            response["partial_reason"],
            Value::Null,
            "{query}: {response}"
        );
        assert_eq!(response["next_cursor"], Value::Null, "{query}: {response}");
    }

    // Targeted Unicode/emoji/CRLF/no-EOL/multiline/overlap oracle checks.
    let overlap = oracle_files(
        &fx.raw_a,
        &OracleExpr::Or(
            Box::new(OracleExpr::Text("aa")),
            Box::new(OracleExpr::Text("aaa")),
        ),
    );
    let overlap_hits: Vec<Value> = overlap
        .iter()
        .find(|row| row["path"] == "src/overlap.c")
        .unwrap()["hits"]
        .as_array()
        .unwrap()
        .clone();
    let ranges: Vec<(u64, u64)> = overlap_hits
        .iter()
        .map(|hit| {
            (
                hit["start_byte"].as_u64().unwrap(),
                hit["end_byte"].as_u64().unwrap(),
            )
        })
        .collect();
    for required in [(6, 8), (6, 9), (8, 10), (9, 12), (10, 12)] {
        assert!(
            ranges.contains(&required),
            "missing overlap range {required:?}: {overlap_hits:?}"
        );
    }
    let unicode_row = oracle_files(&fx.raw_a, &OracleExpr::Text("target"))
        .into_iter()
        .find(|row| row["path"] == "src/unicode.c")
        .unwrap();
    assert_eq!(
        unicode_row["hits"],
        json!([
            {"start_byte": 14, "end_byte": 20, "start_line": 0, "start_character": 9, "end_line": 0, "end_character": 15},
            {"start_byte": 29, "end_byte": 35, "start_line": 1, "start_character": 7, "end_line": 1, "end_character": 13}
        ])
    );
    let no_eol = oracle_files(&fx.raw_a, &OracleExpr::Text("猫"))
        .into_iter()
        .find(|row| row["path"] == "docs/no_eol.md")
        .unwrap();
    assert_eq!(
        no_eol["hits"],
        json!([{"start_byte": 7, "end_byte": 10, "start_line": 0, "start_character": 7, "end_line": 0, "end_character": 8}])
    );
    let multi_row = oracle_files(
        &fx.raw_a,
        &OracleExpr::And(
            Box::new(OracleExpr::Text("alpha")),
            Box::new(OracleExpr::Text("beta")),
        ),
    )
    .into_iter()
    .find(|row| row["path"] == "src/multi.c")
    .unwrap();
    assert_eq!(
        multi_row["hits"],
        json!([
            {"start_byte": 0, "end_byte": 5, "start_line": 0, "start_character": 0, "end_line": 0, "end_character": 5},
            {"start_byte": 6, "end_byte": 10, "start_line": 1, "start_character": 0, "end_line": 1, "end_character": 4},
            {"start_byte": 11, "end_byte": 16, "start_line": 1, "start_character": 5, "end_line": 1, "end_character": 10},
            {"start_byte": 17, "end_byte": 21, "start_line": 2, "start_character": 0, "end_line": 2, "end_character": 4}
        ])
    );

    // Equivalent whitespace query yields identical payload.
    let q_a = ast_url(Some(&fx.gen_a), "alpha AND beta", Some(500), None, "");
    let q_b = ast_url(
        Some(&fx.gen_a),
        "  alpha   AND   beta  ",
        Some(500),
        None,
        "",
    );
    let (s1, p1, b1) = parity_get(port, default_a_port, &q_a).await;
    let (s2, p2, b2) = parity_get(port, default_a_port, &q_b).await;
    assert_eq!((s1, s2), (200, 200));
    assert_eq!(b1, b2, "{p1} != {p2}");

    // >500 hits across pages with explicit cursors and changed limits.
    let expected_bulk = oracle_files(&fx.raw_a, &OracleExpr::Text("bulk"));
    assert_eq!(expected_bulk.len(), 1);
    assert_eq!(expected_bulk[0]["hits"].as_array().unwrap().len(), 620);
    let mut collected = Vec::new();
    let mut cursor: Option<String> = None;
    for limit in [1usize, 2, 500, 500] {
        let url = ast_url(Some(&fx.gen_a), "bulk", Some(limit), cursor.as_deref(), "");
        let (status, page, _) = parity_get(port, default_a_port, &url).await;
        assert_eq!(status, 200, "{page}");
        assert_ast_shape(&page);
        let items = flatten_hit_items(&page["files"]);
        assert!(items.len() <= limit, "{limit}: {page}");
        collected.extend(items);
        cursor = page["next_cursor"].as_str().map(str::to_string);
        if cursor.is_none() {
            assert_eq!(page["complete"], true);
            break;
        }
    }
    assert!(cursor.is_none(), "bulk paging did not terminate");
    let expected_items = flatten_hit_items(&json!(expected_bulk));
    assert_eq!(collected.len(), expected_items.len());
    assert_eq!(collected, expected_items);

    // Cursor bindings: wrong query, malformed, unsupported version, wrong pin.
    let first_bulk = ast_url(Some(&fx.gen_a), "bulk", Some(1), None, "");
    let (status, page1, _) = parity_get(port, default_a_port, &first_bulk).await;
    assert_eq!(status, 200);
    let bulk_cursor = page1["next_cursor"].as_str().unwrap().to_string();
    let wrong_query = ast_url(Some(&fx.gen_a), "alpha", Some(1), Some(&bulk_cursor), "");
    let (status, error, _) = parity_get(port, default_a_port, &wrong_query).await;
    assert_error_envelope(status, &error, 409, "cursor_query_mismatch");
    let malformed = ast_url(Some(&fx.gen_a), "bulk", Some(1), Some("zz"), "");
    let (status, error, _) = parity_get(port, default_a_port, &malformed).await;
    assert_error_envelope(status, &error, 400, "invalid_cursor");
    let cursor_json = String::from_utf8(hex_decode(&bulk_cursor)).unwrap();
    assert!(cursor_json.contains("\"v\":1"), "{cursor_json}");
    let unsupported_cursor = hex_encode(cursor_json.replace("\"v\":1", "\"v\":2").as_bytes());
    let unsupported = ast_url(
        Some(&fx.gen_a),
        "bulk",
        Some(1),
        Some(&unsupported_cursor),
        "",
    );
    let (status, error, _) = parity_get(port, default_a_port, &unsupported).await;
    assert_error_envelope(status, &error, 400, "unsupported_cursor_version");
    let cursor_wrong_pin = ast_url(Some(&fx.gen_b), "bulk", Some(1), Some(&bulk_cursor), "");
    let (status, error, _) = parity_get(port, default_b_port, &cursor_wrong_pin).await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    // Cursor from A on A still works when limit changes.
    let continued = ast_url(Some(&fx.gen_a), "bulk", Some(5), Some(&bulk_cursor), "");
    let (status, page2, _) = parity_get(port, default_a_port, &continued).await;
    assert_eq!(status, 200);
    assert_eq!(page2["files"][0]["hits"].as_array().unwrap().len(), 5);

    // Parser's quoted-literal exact 4096/4097 byte boundary.
    let quoted_4096 = format!("\"{}\"", "a".repeat(4094));
    assert_eq!(quoted_4096.len(), 4096);
    let (status, payload, _) = parity_get(
        port,
        default_a_port,
        &ast_url(Some(&fx.gen_a), &quoted_4096, None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{payload}");
    assert_ast_shape(&payload);
    let quoted_4097 = format!("\"{}\"", "a".repeat(4095));
    assert_eq!(quoted_4097.len(), 4097);
    let (status, error, _) = parity_get(
        port,
        default_a_port,
        &ast_url(Some(&fx.gen_a), &quoted_4097, None, None, ""),
    )
    .await;
    assert_error_envelope(status, &error, 400, "bad_request");

    // Wrong/padded/non-resident pins: typed 409, no fallback/cold load/admission.
    let load_attempts_before = service.registry_status().load_attempts_total;
    for bad_pin in [
        "".to_string(),
        "   ".to_string(),
        format!(" {} ", fx.gen_a),
        fx.gen_c.clone(),
        "../gen".to_string(),
        "/etc/passwd".to_string(),
    ] {
        let stats_before = service.admission_stats();
        let url = ast_url(Some(&bad_pin), "alpha", Some(2), None, "");
        let (status, headers, error, _) = http_json(port, "GET", &url).await;
        assert_error_envelope(status, &error, 409, "snapshot_mismatch");
        assert_eq!(header_value(&headers, "retry-after"), None);
        let (default_status, _, default_body) = http_raw(default_a_port, "GET", &url).await;
        assert_eq!(default_status, 409, "{bad_pin}: {:?}", default_body);
        let default_json: Value = serde_json::from_slice(&default_body).unwrap();
        assert_eq!(default_json["code"], "snapshot_mismatch");
        assert_eq!(default_json["retryable"], false);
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
        service.pin_generation(&fx.gen_c).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));

    // Query validation/error parity and unknown parameter behavior.
    for url in [
        AST_ROUTE.to_string(),
        format!("{AST_ROUTE}?q="),
        ast_url(Some(&fx.gen_a), "alpha", Some(0), None, ""),
        ast_url(Some(&fx.gen_a), "alpha", Some(501), None, ""),
        format!(
            "{AST_ROUTE}?q=alpha&snapshot_id={}",
            query_encode(&fx.gen_a)
        )
        .replace("q=alpha", "q=alpha&limit=abc"),
        format!(
            "{AST_ROUTE}?q=alpha&limit=-1&snapshot_id={}",
            query_encode(&fx.gen_a)
        ),
        format!(
            "{AST_ROUTE}?q=alpha&q=beta&snapshot_id={}",
            query_encode(&fx.gen_a)
        ),
        format!(
            "{AST_ROUTE}?q=alpha&limit=1&limit=2&snapshot_id={}",
            query_encode(&fx.gen_a)
        ),
        format!(
            "{AST_ROUTE}?q=%22unterminated&snapshot_id={}",
            query_encode(&fx.gen_a)
        ),
    ] {
        let (status, error, _) = parity_get(port, default_a_port, &url).await;
        assert_error_envelope(status, &error, 400, "bad_request");
    }
    let base_url = ast_url(Some(&fx.gen_a), "alpha", Some(2), None, "");
    let (_, base_payload, base_body) = parity_get(port, default_a_port, &base_url).await;
    for extra in [
        "&future=1",
        "&future=1&future=2",
        "&path=../../etc/passwd",
        "&root=/etc/passwd",
        "&commit=deadbeef",
        "&budget=1&timeout=1",
    ] {
        let url = format!("{base_url}{extra}");
        let (status, payload, body) = parity_get(port, default_a_port, &url).await;
        assert_eq!(status, 200, "{url}: {payload}");
        assert_eq!(body, base_body, "{url}");
        assert_eq!(payload, base_payload, "{url}");
    }

    // Fixed A/B isolation and live dirty/CURRENT C non-leak; B default stays B.
    for (client_port, default_port, pin, raw) in [
        (port, default_a_port, fx.gen_a.as_str(), &fx.raw_a),
        (port, default_b_port, fx.gen_b.as_str(), &fx.raw_b),
    ] {
        let beta = ast_url(Some(pin), "beta", Some(500), None, "");
        let (status, payload, _) = parity_get(client_port, default_port, &beta).await;
        assert_eq!(status, 200, "{payload}");
        assert_eq!(payload["snapshot_id"], pin);
        assert_eq!(
            payload["files"],
            json!(oracle_files(raw, &OracleExpr::Text("beta")))
        );
        for dirty in ["LIVE", "DIRTY", "untracked", "CE only"] {
            let (status, payload, _) = parity_get(
                client_port,
                default_port,
                &ast_url(Some(pin), dirty, None, None, ""),
            )
            .await;
            assert_eq!(status, 200, "{dirty}: {payload}");
            assert_eq!(payload["files"], json!([]), "{dirty}: {payload}");
            assert_eq!(payload["complete"], true);
        }
    }
    let (status, no_pin_b, _) =
        parity_get(port, default_b_port, &ast_url(None, "beta", None, None, "")).await;
    assert_eq!(status, 200, "{no_pin_b}");
    assert_eq!(no_pin_b["snapshot_id"], fx.gen_b);

    // HEAD follows the existing GET-only fallback (same status/content-type/
    // content-length, empty body); other methods are 405.
    for url in [
        ast_url(Some(&fx.gen_a), "alpha", Some(2), None, ""),
        AST_ROUTE.to_string(),
    ] {
        let (get_status, get_headers, get_body) = http_raw(port, "GET", &url).await;
        let (head_status, head_headers, head_body) = http_raw(port, "HEAD", &url).await;
        let (default_get_status, default_headers, _) = http_raw(default_a_port, "GET", &url).await;
        assert_eq!(head_status, get_status, "{url}");
        assert_eq!(head_status, default_get_status, "{url}");
        assert!(head_body.is_empty(), "{url}");
        assert_ne!(head_status, 405, "{url}");
        assert_eq!(
            header_value(&head_headers, "content-type"),
            Some("application/json")
        );
        assert_eq!(
            header_value(&head_headers, "content-type"),
            header_value(&get_headers, "content-type")
        );
        assert_eq!(
            header_value(&head_headers, "content-type"),
            header_value(&default_headers, "content-type")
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
                Some(get_body.len().to_string().as_str())
            );
        }
    }
    for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
        let (status, _, _) = http_raw(port, method, &base_url).await;
        assert_eq!(status, 405, "{method}");
    }
    assert_eq!(http_raw(port, "GET", "/api/v1/health").await.0, 404);
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(default_a).await;
    stop_router(default_b).await;
    stop_router(default_c).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_search_ast_zero_deadline_low_budget_and_query_errors() {
    let fx = AstFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());

    let normal_app = start_ast_router(&service, &fx.gen_a, &fx.gen_b);
    let zero_app = xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_router_with_deadline(
        Arc::clone(&service),
        &fx.gen_a,
        &fx.gen_b,
        Duration::ZERO,
    )
    .unwrap();
    let low_budget = AstPlannerBudget {
        max_universe_files: 1,
        ..AstPlannerBudget::default()
    };
    let low_app = xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_router_with_deadline_and_budget(
        Arc::clone(&service),
        &fx.gen_a,
        &fx.gen_b,
        Duration::from_secs(5),
        low_budget,
    )
    .unwrap();
    let (normal_port, normal_server) = start_router(normal_app).await;
    let (zero_port, zero_server) = start_router(zero_app).await;
    let (low_port, low_server) = start_router(low_app).await;
    let (default_a_port, default_a) = start_default_ast_http(&fx.index, &fx.gen_a, None).await;
    let (default_low_port, default_low) =
        start_default_ast_http(&fx.index, &fx.gen_a, Some(low_budget)).await;
    let (default_b_port, default_b) = start_default_ast_http(&fx.index, &fx.gen_b, None).await;

    // Normal constructor default 5000ms matches default single-generation HTTP.
    let normal_url = ast_url(Some(&fx.gen_a), "alpha", Some(500), None, "");
    let (status, payload, _) = parity_get(normal_port, default_a_port, &normal_url).await;
    assert_eq!(status, 200, "{payload}");
    assert_ast_shape(&payload);
    assert_eq!(payload["snapshot_id"], fx.gen_a);
    let (status, no_pin, _) = parity_get(
        normal_port,
        default_a_port,
        &ast_url(None, "alpha", None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{no_pin}");
    assert_eq!(no_pin["snapshot_id"], fx.gen_a);

    // Low-budget constructor matches default HTTP with same budget and exposes
    // planner degradation flags without capacity/session leaks.
    let low_query = ast_url(Some(&fx.gen_a), "alpha", Some(2), None, "");
    let (status, low_payload, low_body) = parity_get(low_port, default_low_port, &low_query).await;
    assert_eq!(status, 200, "{low_payload}");
    assert_ast_shape(&low_payload);
    assert_eq!(low_payload["full_scan"], true, "{low_payload}");
    assert_eq!(low_payload["complete"], false, "{low_payload}");
    assert_eq!(low_payload["truncated"], true, "{low_payload}");
    assert_eq!(low_payload["partial"], true, "{low_payload}");
    assert_eq!(
        low_payload["partial_reason"], "candidate_planner_budget_exhausted",
        "{low_payload}"
    );
    assert!(low_payload["next_cursor"].as_str().is_some());
    assert!(!low_body.is_empty());
    // Low-budget terminal page (no item cursor) is incomplete, not complete.
    let terminal_low = ast_url(Some(&fx.gen_a), "alpha", Some(500), None, "");
    let (status, terminal_low_payload, _) =
        parity_get(low_port, default_low_port, &terminal_low).await;
    assert_eq!(status, 200, "{terminal_low_payload}");
    assert_eq!(
        terminal_low_payload["partial"], false,
        "{terminal_low_payload}"
    );
    assert_eq!(
        terminal_low_payload["next_cursor"],
        Value::Null,
        "{terminal_low_payload}"
    );
    assert_eq!(
        terminal_low_payload["exhausted"], true,
        "{terminal_low_payload}"
    );
    assert_eq!(
        terminal_low_payload["truncated"], true,
        "{terminal_low_payload}"
    );
    assert_eq!(
        terminal_low_payload["complete"], false,
        "{terminal_low_payload}"
    );
    assert_eq!(
        terminal_low_payload["partial_reason"], "candidate_planner_budget_exhausted",
        "{terminal_low_payload}"
    );

    // Cursor emitted under exact-candidate planner is rejected with
    // cursor_plan_mismatch under degraded low-budget planner, matching direct
    // low-budget HTTP exactly.
    let (status, first, _) = parity_get(
        normal_port,
        default_a_port,
        &ast_url(Some(&fx.gen_a), "alpha", Some(1), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{first}");
    let exact_cursor = first["next_cursor"].as_str().unwrap().to_string();
    let mismatch_url = ast_url(Some(&fx.gen_a), "alpha", Some(1), Some(&exact_cursor), "");
    let (status, mismatch, mismatch_body) =
        parity_get(low_port, default_low_port, &mismatch_url).await;
    assert_error_envelope(status, &mismatch, 409, "cursor_plan_mismatch");
    assert!(!mismatch_body.is_empty());

    // Zero-deadline pinned request: deterministic typed 504 from started worker,
    // no Retry-After, stats counts and slot/checkout/lease cleanly recovered.
    let before_zero = service.admission_stats();
    let (status, headers, error, raw) = http_json(
        zero_port,
        "GET",
        &ast_url(Some(&fx.gen_a), "alpha", Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 504, "{error}");
    assert_error_envelope(status, &error, 504, "search_deadline_exceeded");
    assert_eq!(header_value(&headers, "retry-after"), None);
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json")
    );
    assert!(!raw.is_empty());
    let after_zero = service.admission_stats();
    assert_eq!(
        after_zero.executions_started_total,
        before_zero.executions_started_total + 1
    );
    assert_eq!(
        after_zero.executions_finished_total,
        before_zero.executions_finished_total + 1
    );
    assert_eq!(
        after_zero.executions_errored_total,
        before_zero.executions_errored_total + 1
    );
    assert_eq!(after_zero.executing_now, 0);
    assert_eq!(after_zero.in_flight_now, 0);
    assert_eq!(after_zero.available_permits, 1);
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);

    // AST precedence: wrong pin stays 409 before deadline/query parsing,
    // including oversized q; valid pin + zero deadline is 504 even for oversized
    // q (deadline precedes limit/cursor/q parse), while default 5s returns 400.
    let oversized_q = "a".repeat(4097);
    for (q, pin, expected_status, expected_code) in [
        ("alpha", "wrong-pin", 409, "snapshot_mismatch"),
        (oversized_q.as_str(), "wrong-pin", 409, "snapshot_mismatch"),
        (
            oversized_q.as_str(),
            fx.gen_a.as_str(),
            504,
            "search_deadline_exceeded",
        ),
    ] {
        let (status, headers, error, _) =
            http_json(zero_port, "GET", &ast_url(Some(pin), q, None, None, "")).await;
        assert_error_envelope(status, &error, expected_status, expected_code);
        assert_eq!(header_value(&headers, "retry-after"), None);
    }
    let (status, _, error, _) = http_json(
        normal_port,
        "GET",
        &ast_url(Some(&fx.gen_a), &oversized_q, None, None, ""),
    )
    .await;
    assert_error_envelope(status, &error, 400, "bad_request");
    let (status, _, wrong_pin_oversized, _) = http_json(
        normal_port,
        "GET",
        &ast_url(Some("wrong-pin"), &oversized_q, None, None, ""),
    )
    .await;
    assert_error_envelope(status, &wrong_pin_oversized, 409, "snapshot_mismatch");

    // Query validation error parity with default single-generation HTTP.
    for (url, expected_code) in [
        (AST_ROUTE.to_string(), "bad_request"),
        (format!("{AST_ROUTE}?q="), "bad_request"),
        (
            ast_url(Some(&fx.gen_a), "alpha", Some(0), None, ""),
            "bad_request",
        ),
        (
            ast_url(Some(&fx.gen_a), "alpha", Some(501), None, ""),
            "bad_request",
        ),
        (
            ast_url(Some(&fx.gen_a), "alpha", Some(2), Some("bad"), ""),
            "invalid_cursor",
        ),
        (
            format!(
                "{AST_ROUTE}?q=alpha&limit=abc&snapshot_id={}",
                query_encode(&fx.gen_a)
            ),
            "bad_request",
        ),
        (
            format!(
                "{AST_ROUTE}?q=alpha&q=beta&snapshot_id={}",
                query_encode(&fx.gen_a)
            ),
            "bad_request",
        ),
        (
            format!(
                "{AST_ROUTE}?q=alpha&limit=1&limit=2&snapshot_id={}",
                query_encode(&fx.gen_a)
            ),
            "bad_request",
        ),
    ] {
        let (status, error, _) = parity_get(normal_port, default_a_port, &url).await;
        assert_error_envelope(status, &error, 400, expected_code);
    }

    // No-default service: un-pinned request is typed 503 busy with Retry-After:1
    // and zero admission; pinned A still works and never cold-loads.
    let no_default_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(no_default_service.pin_generation(&fx.gen_a).unwrap());
    let no_default_app = start_ast_router(&no_default_service, &fx.gen_a, &fx.gen_b);
    let (no_default_port, no_default_server) = start_router(no_default_app).await;
    let before = no_default_service.admission_stats();
    let (status, headers, error, _) = http_json(
        no_default_port,
        "GET",
        &ast_url(None, "alpha", Some(2), None, ""),
    )
    .await;
    assert_error_envelope(status, &error, 503, "busy");
    assert_eq!(header_value(&headers, "retry-after"), Some("1"));
    assert_eq!(
        no_default_service
            .admission_stats()
            .executions_started_total,
        before.executions_started_total
    );
    let (status, pinned, _) = parity_get(
        no_default_port,
        default_a_port,
        &ast_url(Some(&fx.gen_a), "alpha", Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{pinned}");
    assert_eq!(pinned["snapshot_id"], fx.gen_a);

    // Async stats/permits recovered; normal B still readable after zero-deadline.
    let (status, b_payload, _) = parity_get(
        normal_port,
        default_b_port,
        &ast_url(Some(&fx.gen_b), "beta", Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(b_payload["snapshot_id"], fx.gen_b);
    wait_admission_idle(&service).await;
    fx.assert_readonly_unchanged();
    stop_router(normal_server).await;
    stop_router(zero_server).await;
    stop_router(low_server).await;
    stop_router(default_a).await;
    stop_router(default_low).await;
    stop_router(default_b).await;
    stop_router(no_default_server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_search_ast_queue_saturation_timeout_queued_rst_and_no_idle() {
    let fx = AstFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, Duration::from_secs(3)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let app = start_ast_router(&service, &fx.gen_a, &fx.gen_b);
    let (port, server) = start_router(app).await;

    // Hold sole admitted worker; real TCP no-pin request captures default A
    // before admission and queues. Switch default A->B while queued: captured
    // request must read A; new no-pin reads B; queued saturation is 503 busy.
    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let holder_started = service.admission_stats().executions_started_total;
    let queued_url = ast_url(None, "alpha", Some(2), None, "");
    let queued_task = {
        let queued_url = queued_url.clone();
        tokio::spawn(async move { http_json(port, "GET", &queued_url).await })
    };
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "AST HTTP request queued",
    )
    .await;
    let (sat_status, sat_headers, sat_error, _) =
        http_json(port, "GET", &ast_url(None, "alpha", Some(1), None, "")).await;
    assert_error_envelope(sat_status, &sat_error, 503, "busy");
    assert_eq!(header_value(&sat_headers, "retry-after"), Some("1"));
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
    assert_ast_shape(&queued_payload);
    assert_eq!(queued_payload["snapshot_id"], fx.gen_a);
    let queued_items = flatten_hit_items(&queued_payload["files"]);
    let expected_items =
        flatten_hit_items(&json!(oracle_files(&fx.raw_a, &OracleExpr::Text("alpha"))));
    assert_eq!(queued_items, expected_items[..2]);
    assert_eq!(service.status().waiting_queued_requests, 0);
    assert_eq!(
        service.admission_stats().executions_started_total,
        holder_started + 1
    );
    let (status, _, unpinned_b, _) =
        http_json(port, "GET", &ast_url(None, "beta", Some(2), None, "")).await;
    assert_eq!(status, 200, "{unpinned_b}");
    assert_eq!(unpinned_b["snapshot_id"], fx.gen_b);
    let (status, _, explicit_a, _) = http_json(
        port,
        "GET",
        &ast_url(Some(&fx.gen_a), "alpha", Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{explicit_a}");
    assert_eq!(explicit_a["snapshot_id"], fx.gen_a);
    // A cursor bound to captured A cannot be continued implicitly on the new
    // default B; explicit pin A is required to continue A.
    let queued_cursor = queued_payload["next_cursor"]
        .as_str()
        .expect("queued A page must carry a cursor for its second hit")
        .to_string();
    let (status, _, cursor_on_new_default, _) = http_json(
        port,
        "GET",
        &ast_url(None, "alpha", Some(2), Some(&queued_cursor), ""),
    )
    .await;
    assert_error_envelope(status, &cursor_on_new_default, 409, "snapshot_mismatch");
    let (status, _, continued_a, _) = http_json(
        port,
        "GET",
        &ast_url(Some(&fx.gen_a), "alpha", Some(2), Some(&queued_cursor), ""),
    )
    .await;
    assert_eq!(status, 200, "{continued_a}");
    assert_eq!(continued_a["snapshot_id"], fx.gen_a);
    assert_eq!(
        flatten_hit_items(&continued_a["files"]).len(),
        2,
        "{continued_a}"
    );
    assert_eq!(continued_a["complete"], true, "{continued_a}");

    // External checkout holds A's only connection: pinned A -> 503 busy with
    // Retry-After:1, B still readable, A recovers after checkout drop.
    let prepared_a = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let checkout = prepared_a.acquire_checkout().unwrap();
    let before_no_idle = service.admission_stats();
    let (status, headers, error, _) = http_json(
        port,
        "GET",
        &ast_url(Some(&fx.gen_a), "alpha", Some(2), None, ""),
    )
    .await;
    assert_error_envelope(status, &error, 503, "busy");
    assert_eq!(header_value(&headers, "retry-after"), Some("1"));
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_no_idle.executions_started_total
    );
    let (status, _, still_b, _) = http_json(
        port,
        "GET",
        &ast_url(Some(&fx.gen_b), "beta", Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{still_b}");
    assert_eq!(still_b["snapshot_id"], fx.gen_b);
    drop(checkout);
    drop(prepared_a);
    let (status, _, recovered_a, _) = http_json(
        port,
        "GET",
        &ast_url(Some(&fx.gen_a), "alpha", Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{recovered_a}");
    assert_eq!(recovered_a["snapshot_id"], fx.gen_a);

    // Real TCP queued zero-linger RST cleans waiter without executing AST work.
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
        ast_url(Some(&fx.gen_a), "alpha", Some(2), None, "")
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
        "queued AST RST request waiting",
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
        "queued AST RST cancellation cleanup",
    )
    .await;
    let after_rst_cancel = service.admission_stats();
    assert_eq!(
        after_rst_cancel.executions_started_total,
        stats_holder_rst.executions_started_total
    );
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    wait_admission_idle(&service).await;
    let (status, _, after_rst_b, _) = http_json(
        port,
        "GET",
        &ast_url(Some(&fx.gen_b), "beta", Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{after_rst_b}");
    assert_eq!(after_rst_b["snapshot_id"], fx.gen_b);

    // Queue timeout service: 503 busy Retry-After:1, queue_timeouts=1, zero
    // extra execution, recovery after holder release.
    let timeout_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, Duration::from_millis(150)),
    )
    .unwrap();
    drop(timeout_service.initialize_default(&fx.gen_a).unwrap());
    drop(timeout_service.pin_generation(&fx.gen_b).unwrap());
    let timeout_app = start_ast_router(&timeout_service, &fx.gen_a, &fx.gen_b);
    let (timeout_port, timeout_server) = start_router(timeout_app).await;
    let (timeout_holder, release_timeout_holder) =
        start_blocking_holder(Arc::clone(&timeout_service)).await;
    let timeout_started = timeout_service.admission_stats().executions_started_total;
    let timeout_result = tokio::time::timeout(
        Duration::from_secs(5),
        http_json(
            timeout_port,
            "GET",
            &ast_url(Some(&fx.gen_a), "alpha", Some(2), None, ""),
        ),
    )
    .await
    .expect("queue timeout response must arrive");
    assert_error_envelope(timeout_result.0, &timeout_result.2, 503, "busy");
    assert_eq!(header_value(&timeout_result.1, "retry-after"), Some("1"));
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
        &ast_url(Some(&fx.gen_b), "beta", Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{timeout_b}");
    assert_eq!(timeout_b["snapshot_id"], fx.gen_b);
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(timeout_server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_search_ast_body_gate_head_direct_drop_and_rst_ownership_release() {
    let fx = AstFixture::new();
    let held_url = ast_url(Some(&fx.gen_a), "alpha", Some(2), None, "");
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let gate = BodyGate::new();
    let app = start_ast_router(&service, &fx.gen_a, &fx.gen_b).layer(
        axum::middleware::from_fn_with_state(gate.clone(), gate_ast_body_first_frame),
    );
    let (port, server) = start_router(app).await;
    let (normal_status, _, normal_payload, normal_body) = http_json(port, "GET", &held_url).await;
    assert_eq!(normal_status, 200, "{normal_payload}");
    assert_ast_shape(&normal_payload);
    assert_eq!(normal_payload["snapshot_id"], fx.gen_a);

    // First body frame gate holds A ownership after worker exit; default switch
    // A->B allowed, B readable, A cannot release, C cannot load; HEAD fallback
    // releases its own guard while gated GET still holds A.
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
        .expect("gated AST response must produce first body frame");
    let stats = service.admission_stats();
    assert_eq!(stats.in_flight_now, 0);
    assert_eq!(stats.executing_now, 0);
    assert_eq!(stats.available_permits, 1);
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let (status, _, b_payload, _) =
        http_json(port, "GET", &ast_url(None, "beta", Some(2), None, "")).await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(b_payload["snapshot_id"], fx.gen_b);
    let b_items = flatten_hit_items(&b_payload["files"]);
    let expected_b_items =
        flatten_hit_items(&json!(oracle_files(&fx.raw_b, &OracleExpr::Text("beta"))));
    assert_eq!(b_items, expected_b_items[..2]);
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
    .expect("draining gated AST response must complete")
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
        "A release after gated AST body drain",
    )
    .await;
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, c_payload, _) = http_json(
        port,
        "GET",
        &ast_url(Some(&fx.gen_c), "CE only", Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{c_payload}");
    assert_eq!(c_payload["snapshot_id"], fx.gen_c);
    assert_eq!(service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;

    // Direct Router unpolled response drop holds A until dropped, then C loads.
    let direct_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(direct_service.initialize_default(&fx.gen_a).unwrap());
    drop(direct_service.pin_generation(&fx.gen_b).unwrap());
    direct_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let direct_app = start_ast_router(&direct_service, &fx.gen_a, &fx.gen_b);
    let held_direct = direct_app
        .clone()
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
        "A release after dropping direct unpolled AST response",
    )
    .await;
    drop(direct_service.pin_generation(&fx.gen_c).unwrap());
    let (direct_port, direct_server) = start_router(direct_app).await;
    let (status, _, direct_c, _) = http_json(
        direct_port,
        "GET",
        &ast_url(Some(&fx.gen_c), "CE only", Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{direct_c}");
    assert_eq!(direct_c["snapshot_id"], fx.gen_c);
    stop_router(direct_server).await;

    // Zero-linger RST at first body frame drops ownership and releases A.
    let rst_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(rst_service.initialize_default(&fx.gen_a).unwrap());
    drop(rst_service.pin_generation(&fx.gen_b).unwrap());
    let rst_gate = BodyGate::new();
    let rst_app = start_ast_router(&rst_service, &fx.gen_a, &fx.gen_b).layer(
        axum::middleware::from_fn_with_state(rst_gate.clone(), gate_ast_body_first_frame),
    );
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
        .expect("RST gated AST response must produce first body frame");
    rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after zero-linger RST at AST body gate",
    )
    .await;
    drop(rst_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, rst_c, _) = http_json(
        rst_port,
        "GET",
        &ast_url(Some(&fx.gen_c), "CE only", Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{rst_c}");
    assert_eq!(rst_c["snapshot_id"], fx.gen_c);
    assert_eq!(rst_service.history_stats().active_sessions, 0);
    assert_eq!(rst_service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(rst_server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_search_ast_real_10001_file_scan_cap_empty_partial_and_continuation() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    for i in 0..10_000 {
        write(&repo, &format!("d{i:05}/f.txt"), b"int x;\n");
    }
    write(&repo, "zzzz.txt", b"int z;\n");
    // Use git fast-import for the 10,001-file commit to avoid slow per-file
    // `git add` index scanning on Windows; the worktree already has exact blobs.
    let branch = git(&repo, &["symbolic-ref", "--short", "HEAD"]);
    let message = "10001 file AST scan cap fixture";
    let mut stream = format!(
        "commit refs/heads/{branch}\nauthor Fixture <fixture@example.test> 1700000000 +0000\ncommitter Fixture <fixture@example.test> 1700000000 +0000\ndata {}\n{message}\ndeleteall\n",
        message.len()
    );
    for i in 0..10_000 {
        stream.push_str(&format!("M 100644 inline d{i:05}/f.txt\ndata 7\nint x;\n"));
    }
    stream.push_str("M 100644 inline zzzz.txt\ndata 7\nint z;\n");
    stream.push_str("done\n");
    let mut fast_import = Command::new("git")
        .current_dir(&repo)
        .args(["fast-import", "--quiet"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    fast_import
        .stdin
        .take()
        .unwrap()
        .write_all(stream.as_bytes())
        .unwrap();
    let import_output = fast_import.wait_with_output().unwrap();
    assert!(
        import_output.status.success(),
        "git fast-import failed: {}",
        String::from_utf8_lossy(&import_output.stderr)
    );
    git(&repo, &["reset", "--hard", "-q", &branch]);
    let _commit = git(&repo, &["rev-parse", "HEAD"]);
    let generation = build_generation(&repo, &index);
    assert_eq!(fs::read(repo.join("zzzz.txt")).unwrap(), b"int z;\n");
    let before_current = fs::read(index.join("CURRENT")).unwrap();
    let before_index = fingerprint_tree(&index);

    let service = RetainedService::new(
        &index,
        &repo,
        service_options(2, 1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&generation).unwrap());
    let app = start_ast_router(&service, &generation, &generation);
    let (port, server) = start_router(app).await;
    let (default_port, default_server) = start_default_ast_http(&index, &generation, None).await;

    let first_url = ast_url(Some(&generation), "z", Some(500), None, "");
    let (status, first, _) = parity_get(port, default_port, &first_url).await;
    assert_eq!(status, 200, "{first}");
    assert_ast_shape(&first);
    assert_eq!(first["snapshot_id"], generation);
    assert_eq!(first["files"], json!([]), "{first}");
    assert_eq!(first["partial"], true, "{first}");
    assert_eq!(first["exhausted"], false, "{first}");
    assert_eq!(first["complete"], false, "{first}");
    assert_eq!(first["truncated"], true, "{first}");
    assert_eq!(
        first["partial_reason"], "ast_scan_file_limit_reached",
        "{first}"
    );
    assert_eq!(first["candidate_files"], 10_001, "{first}");
    assert_eq!(first["scanned_files"], 10_000, "{first}");
    assert_eq!(first["full_scan"], true, "{first}");
    let cursor = first["next_cursor"]
        .as_str()
        .expect("empty partial scan-cap page must still carry explicit cursor")
        .to_string();

    let continuation_url = ast_url(Some(&generation), "z", Some(500), Some(&cursor), "");
    let (status, continued, _) = parity_get(port, default_port, &continuation_url).await;
    assert_eq!(status, 200, "{continued}");
    assert_ast_shape(&continued);
    assert_eq!(continued["snapshot_id"], generation);
    assert_eq!(
        continued["files"],
        json!([{
            "path": "zzzz.txt",
            "hits": [{
                "start_byte": 4,
                "end_byte": 5,
                "start_line": 0,
                "start_character": 4,
                "end_line": 0,
                "end_character": 5
            }]
        }]),
        "{continued}"
    );
    assert_eq!(continued["partial"], false, "{continued}");
    assert_eq!(continued["exhausted"], false, "{continued}");
    assert_eq!(continued["complete"], true, "{continued}");
    assert_eq!(continued["truncated"], false, "{continued}");
    assert_eq!(continued["partial_reason"], Value::Null, "{continued}");
    assert_eq!(continued["scanned_files"], 1, "{continued}");
    assert_eq!(continued["next_cursor"], Value::Null, "{continued}");
    assert_eq!(fs::read(index.join("CURRENT")).unwrap(), before_current);
    assert_eq!(fingerprint_tree(&index), before_index);
    stop_router(server).await;
    stop_router(default_server).await;
}
