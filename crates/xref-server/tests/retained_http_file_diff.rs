//! Retained opt-in fixed-pair single-file text diff HTTP tests (#240 / #34).
//!
//! Explicit 25-route retained constructor over operator-configured ordered
//! old/new resident generations (#238 pair ownership foundation). Uses real
//! clean Git A/B/C snapshots, raw Git `cat-file` blobs, independent fixed
//! `git diff` invocation/parser oracle, same-pair standalone #223 HTTP exact
//! JSON/bytes parity, strict query/precedence/config validation, error
//! mappings, shallow/line/byte partials, real TCP queue/body-gate ownership
//! (both endpoints held until body drain/drop/RST/HEAD), old 42 constructors
//! 404 and new 25-route set, and read-only index/CURRENT/Git fingerprints.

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
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;
use tower::ServiceExt;

use xref_index::history::{
    pinned_file_diff_for_snapshots, DiffIncompleteReason, FileDiffLineKind, FileDiffOptions,
};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::SearcherPool;
use xref_index::{PoolRegistryError, RetainedPoolRegistryOptions};
use xref_server::{
    retained_file_xref_history_refs_blame_router,
    retained_file_xref_history_refs_blame_search_router,
    retained_file_xref_history_refs_blame_search_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_router,
    retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_router,
    retained_file_xref_history_refs_blame_search_symbols_router_with_deadline,
    retained_file_xref_history_refs_router, retained_file_xref_history_router,
    retained_file_xref_router, FileHistoryPagesOptions, RequestGenerationSelector, RetainedService,
    RetainedServiceError, RetainedServiceOptions,
};

const ENDPOINT: &str = "/api/v1/file/diff";
const TARGET: &str = "src/中文 空格 file.c";
const STABLE: &str = "src/stable.txt";
const NO_LF: &str = "src/no_lf.txt";
const EMPTY: &str = "src/empty.txt";
const LIT_PLUS: &str = "src/a +.txt";
const LIT_PCT: &str = "src/a%2B.txt";
const LIT_MIX: &str = "src/中文 空格 +%2B.txt";
const ADDED: &str = "src/added.txt";
const DELETED: &str = "src/deleted.txt";
const BIN: &str = "src/bin.dat";
const MODE: &str = "src/mode.sh";
const SYMLINK: &str = "src/link.txt";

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

fn git_bytes(root: &Path, args: &[&str]) -> Vec<u8> {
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
    output.stdout
}

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "retained-diff@example.com"]);
    git(root, &["config", "user.name", "Retained Diff Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    git(root, &["config", "core.precomposeunicode", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn write_bytes(root: &Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn write_text(root: &Path, rel: &str, content: &str) {
    write_bytes(root, rel, content.as_bytes());
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn build_generation(repo: &Path, index: &Path) -> String {
    let report = build_index(&IndexOptions::new(repo, index)).unwrap();
    assert!(!report.noop, "test fixture expects a published generation");
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn read_manifest(index: &Path, gen: &str) -> Value {
    serde_json::from_slice(
        &fs::read(index.join("generations").join(gen).join("manifest.json")).unwrap(),
    )
    .unwrap()
}

fn query_encode(raw: &str) -> String {
    raw.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

fn diff_uri(old_pin: &str, new_pin: &str, path: &str) -> String {
    format!(
        "{ENDPOINT}?old_snapshot_id={}&new_snapshot_id={}&path={}",
        query_encode(old_pin),
        query_encode(new_pin),
        query_encode(path)
    )
}

fn service_options(
    max_resident: usize,
    workers_per_generation: usize,
    workers: usize,
    max_queued: usize,
    queue_timeout: Duration,
) -> RetainedServiceOptions {
    RetainedServiceOptions {
        registry: RetainedPoolRegistryOptions {
            max_resident_generations: max_resident,
            workers_per_generation,
        },
        workers,
        max_queued_requests: max_queued,
        queue_timeout,
        history: FileHistoryPagesOptions::default(),
    }
}

fn new_diff_router(
    service: Arc<RetainedService>,
    old_generation: &str,
    new_generation: &str,
) -> Result<axum::Router, RetainedServiceError> {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_router(
        service,
        old_generation,
        new_generation,
    )
}

fn new_diff_router_with_deadline(
    service: Arc<RetainedService>,
    old_generation: &str,
    new_generation: &str,
    deadline: Duration,
) -> Result<axum::Router, RetainedServiceError> {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_router_with_deadline(
        service,
        old_generation,
        new_generation,
        deadline,
    )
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

async fn assert_typed_error(
    port: u16,
    method: &str,
    target: &str,
    expected_status: u16,
    expected_code: &str,
) -> Value {
    let (status, _headers, body, _raw) = http_json(port, method, target).await;
    assert_error_envelope(status, &body, expected_status, expected_code);
    body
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

fn lease_count(index: &Path, generation: &str) -> usize {
    let dir = index.join(".reader-leases").join(generation);
    match fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "lease"))
            .count(),
        Err(_) => 0,
    }
}

fn sorted_generation_dirs(index: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(index.join("generations"))
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn fixture_content_a() -> String {
    (1..=30)
        .map(|line| format!("line{line:02} alpha\n"))
        .collect()
}

fn fixture_content_b() -> String {
    let mut lines = Vec::new();
    for line in 1..=30 {
        match line {
            3 => lines.push("line03 bravo B".to_string()),
            4 => lines.push("line04 bravo B".to_string()),
            14 => {}
            20 => lines.push("line20 bravo B".to_string()),
            26 => {
                lines.push("line26 bravo B".to_string());
                lines.push("inserted after 26".to_string());
            }
            _ => lines.push(format!("line{line:02} alpha")),
        }
    }
    format!("{}\n", lines.join("\n"))
}

struct FileDiffFixture {
    _tmp: TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    gen_c: String,
    commit_a: String,
    commit_b: String,
    commit_c: String,
    live_head: String,
    manifest_a: Value,
    manifest_b: Value,
    manifest_c: Value,
    current_before: Vec<u8>,
    index_baseline: BTreeMap<String, String>,
    repo_baseline: BTreeMap<String, String>,
    generations_before: Vec<String>,
}

impl FileDiffFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        init_repo(&repo);
        write_text(&repo, TARGET, &fixture_content_a());
        write_text(&repo, STABLE, "same in both\nsecond line\n");
        write_bytes(&repo, NO_LF, b"one\nold");
        write_bytes(&repo, EMPTY, b"");
        write_text(&repo, LIT_PLUS, "alpha plus\n");
        write_text(&repo, LIT_PCT, "pct old\n");
        write_text(&repo, LIT_MIX, "mix 中文 old\n");
        write_text(&repo, DELETED, "gone\n");
        write_bytes(&repo, BIN, b"raw\0old\n");
        write_text(&repo, MODE, "echo old\n");
        write_text(&repo, "src/other.txt", "other file\n");
        let commit_a = commit_all(&repo, "A: retained diff fixture");
        let gen_a = build_generation(&repo, &index);
        let manifest_a = read_manifest(&index, &gen_a);
        assert_eq!(manifest_a["source_revision"]["commit"], commit_a.as_str());

        write_text(&repo, TARGET, &fixture_content_b());
        write_bytes(&repo, NO_LF, b"one\nnew");
        write_text(&repo, EMPTY, "now nonempty\n");
        write_text(&repo, LIT_PLUS, "bravo plus\n");
        write_text(&repo, LIT_PCT, "pct new\n");
        write_text(&repo, LIT_MIX, "mix 中文 new\n");
        write_text(&repo, ADDED, "added in B\n");
        fs::remove_file(repo.join(DELETED)).unwrap();
        write_bytes(&repo, BIN, b"raw\0new\n");
        let commit_b = commit_all(&repo, "B: modify retained diff fixture");
        let gen_b = build_generation(&repo, &index);
        let manifest_b = read_manifest(&index, &gen_b);
        assert_eq!(manifest_b["source_revision"]["commit"], commit_b.as_str());
        assert_ne!(gen_a, gen_b);

        write_text(&repo, TARGET, "C DIRTY UNPINNED MUST NOT APPEAR\n");
        write_text(&repo, "src/c_only.txt", "only in C\n");
        let commit_c = commit_all(&repo, "C: newer unpinned generation");
        let gen_c = build_generation(&repo, &index);
        let manifest_c = read_manifest(&index, &gen_c);
        assert_eq!(manifest_c["source_revision"]["commit"], commit_c.as_str());
        assert_ne!(gen_b, gen_c);

        // Live commit after C snapshot plus dirty worktree/untracked content.
        write_text(&repo, TARGET, "LIVE HEAD MUST NOT APPEAR\n");
        let live_head = commit_all(&repo, "E: live head after C snapshot");
        write_text(&repo, TARGET, "DIRTY WORKTREE MUST NOT APPEAR\n");
        write_text(&repo, "untracked-dirty.txt", "untracked\n");
        assert_ne!(git(&repo, &["status", "--porcelain"]), "");
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&current_before).trim(),
            gen_c.as_str()
        );
        let index_baseline = fingerprint_tree(&index);
        let repo_baseline = tree_snapshot(&repo);
        let generations_before = sorted_generation_dirs(&index);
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
            live_head,
            manifest_a,
            manifest_b,
            manifest_c,
            current_before,
            index_baseline,
            repo_baseline,
            generations_before,
        }
    }

    fn assert_readonly_unchanged(&self) {
        assert_eq!(
            fs::read(self.index.join("CURRENT")).unwrap(),
            self.current_before
        );
        assert_eq!(fingerprint_tree(&self.index), self.index_baseline);
        assert_eq!(tree_snapshot(&self.repo), self.repo_baseline);
        assert!(!self.repo.join(".git").join("index.lock").exists());
        assert_eq!(sorted_generation_dirs(&self.index), self.generations_before);
        assert_eq!(git(&self.repo, &["rev-parse", "HEAD"]), self.live_head);
    }
}

fn parse_diff_range_oracle(text: &str) -> (u64, u64) {
    if let Some((start, count)) = text.split_once(',') {
        (start.parse::<u64>().unwrap(), count.parse::<u64>().unwrap())
    } else {
        (text.parse::<u64>().unwrap(), 1)
    }
}

struct OracleHunkState {
    old_start: u64,
    old_lines: u64,
    new_start: u64,
    new_lines: u64,
    header: String,
    lines: Vec<Value>,
    old_cursor: u64,
    new_cursor: u64,
    old_seen: u64,
    new_seen: u64,
}

impl OracleHunkState {
    fn finish(self) -> Value {
        json!({
            "old_start": self.old_start,
            "old_lines": self.old_lines,
            "new_start": self.new_start,
            "new_lines": self.new_lines,
            "header": self.header,
            "lines": self.lines,
        })
    }
}

/// Independent unified-diff oracle via direct Git invocation + independent
/// parser using the exact fixed arguments required for #240 parity.
fn git_diff_oracle(
    repo: &Path,
    old_commit: &str,
    new_commit: &str,
    path: &str,
) -> (Value, Vec<u8>) {
    let output = Command::new("git")
        .current_dir(repo)
        .env("GIT_ATTR_SOURCE", new_commit)
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .args([
            "--literal-pathspecs",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-U3",
            "--diff-algorithm=myers",
            old_commit,
            new_commit,
            "--",
            path,
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "oracle git diff failed for {path:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = output.stdout;
    let mut hunks: Vec<Value> = Vec::new();
    let mut current: Option<OracleHunkState> = None;
    let text = String::from_utf8(stdout.clone()).unwrap();
    let raw_lines: Vec<&str> = text.split('\n').collect();
    for line in raw_lines.iter().take(raw_lines.len().saturating_sub(1)) {
        if line.starts_with("@@") {
            if let Some(state) = current.take() {
                hunks.push(state.finish());
            }
            let rest = line.strip_prefix("@@ -").unwrap();
            let (old_range, after_old) = rest.split_once(" +").unwrap();
            let (new_range, _) = after_old.split_once(" @@").unwrap();
            let (old_start, old_lines) = parse_diff_range_oracle(old_range);
            let (new_start, new_lines) = parse_diff_range_oracle(new_range);
            current = Some(OracleHunkState {
                old_start,
                old_lines,
                new_start,
                new_lines,
                header: (*line).to_string(),
                lines: Vec::new(),
                old_cursor: if old_lines == 0 { 0 } else { old_start },
                new_cursor: if new_lines == 0 { 0 } else { new_start },
                old_seen: 0,
                new_seen: 0,
            });
            continue;
        }
        let Some(state) = current.as_mut() else {
            continue;
        };
        match line.as_bytes().first() {
            Some(b' ') => {
                state.lines.push(json!({
                    "kind": "context",
                    "old_line": state.old_cursor,
                    "new_line": state.new_cursor,
                    "text": &line[1..],
                }));
                state.old_cursor += 1;
                state.new_cursor += 1;
                state.old_seen += 1;
                state.new_seen += 1;
            }
            Some(b'-') => {
                state.lines.push(json!({
                    "kind": "deletion",
                    "old_line": state.old_cursor,
                    "new_line": Value::Null,
                    "text": &line[1..],
                }));
                state.old_cursor += 1;
                state.old_seen += 1;
            }
            Some(b'+') => {
                state.lines.push(json!({
                    "kind": "addition",
                    "old_line": Value::Null,
                    "new_line": state.new_cursor,
                    "text": &line[1..],
                }));
                state.new_cursor += 1;
                state.new_seen += 1;
            }
            Some(b'\\') => {
                state.lines.push(json!({
                    "kind": "no_newline",
                    "old_line": Value::Null,
                    "new_line": Value::Null,
                    "text": &line[2..],
                }));
            }
            _ => {}
        }
    }
    if let Some(state) = current.take() {
        hunks.push(state.finish());
    }
    let line_count: u64 = hunks
        .iter()
        .map(|hunk| hunk["lines"].as_array().unwrap().len() as u64)
        .sum();
    (
        json!({
            "hunks": hunks,
            "line_count": line_count,
            "output_bytes": stdout.len() as u64,
        }),
        stdout,
    )
}

fn line_kind_str(kind: FileDiffLineKind) -> &'static str {
    match kind {
        FileDiffLineKind::Context => "context",
        FileDiffLineKind::Deletion => "deletion",
        FileDiffLineKind::Addition => "addition",
        FileDiffLineKind::NoNewline => "no_newline",
    }
}

fn assert_matches_library_diff(
    body: &Value,
    old_pin: &str,
    new_pin: &str,
    repo: &Path,
    old_manifest: &Value,
    new_manifest: &Value,
    path: &str,
) {
    let library = pinned_file_diff_for_snapshots(
        repo,
        old_manifest,
        new_manifest,
        path,
        FileDiffOptions::default(),
    )
    .unwrap_or_else(|error| panic!("library diff failed for {path:?}: {error:?}"));
    let mut keys = body
        .as_object()
        .expect("diff response object")
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    keys.sort();
    let mut expected_keys = vec![
        "old_snapshot_id",
        "new_snapshot_id",
        "path",
        "old_commit",
        "new_commit",
        "old_blob",
        "new_blob",
        "same_blob",
        "context_lines",
        "max_output_bytes",
        "max_lines",
        "timeout_ms",
        "hunks",
        "output_bytes",
        "line_count",
        "complete",
        "truncated",
        "shallow",
        "diff_note",
        "incomplete_reasons",
    ];
    expected_keys.sort();
    assert_eq!(
        keys, expected_keys,
        "unexpected/missing diff fields: {body}"
    );
    assert_eq!(body["old_snapshot_id"], old_pin);
    assert_eq!(body["new_snapshot_id"], new_pin);
    assert_eq!(body["path"], library.path);
    assert_eq!(body["old_commit"], library.old_commit);
    assert_eq!(body["new_commit"], library.new_commit);
    assert_eq!(body["old_blob"], library.old_blob);
    assert_eq!(body["new_blob"], library.new_blob);
    assert_eq!(body["same_blob"], library.same_blob);
    assert_eq!(body["context_lines"], library.context_lines as u64);
    assert_eq!(body["max_output_bytes"], library.max_output_bytes as u64);
    assert_eq!(body["max_lines"], library.max_lines as u64);
    assert_eq!(body["timeout_ms"], library.timeout_ms);
    assert_eq!(body["output_bytes"], library.output_bytes as u64);
    assert_eq!(body["line_count"], library.line_count as u64);
    assert_eq!(body["complete"], library.complete);
    assert_eq!(body["truncated"], library.truncated);
    assert_eq!(body["shallow"], library.shallow);
    assert_eq!(body["diff_note"], library.diff_note);
    assert_eq!(
        body["incomplete_reasons"],
        json!(library
            .incomplete_reasons
            .iter()
            .map(DiffIncompleteReason::as_str)
            .collect::<Vec<_>>())
    );
    let http_hunks = body["hunks"].as_array().expect("hunks array");
    assert_eq!(http_hunks.len(), library.hunks.len());
    for (http_hunk, lib_hunk) in http_hunks.iter().zip(&library.hunks) {
        assert_eq!(http_hunk["old_start"], lib_hunk.old_start as u64);
        assert_eq!(http_hunk["old_lines"], lib_hunk.old_lines as u64);
        assert_eq!(http_hunk["new_start"], lib_hunk.new_start as u64);
        assert_eq!(http_hunk["new_lines"], lib_hunk.new_lines as u64);
        assert_eq!(http_hunk["header"], lib_hunk.header);
        let http_lines = http_hunk["lines"].as_array().unwrap();
        assert_eq!(http_lines.len(), lib_hunk.lines.len());
        for (http_line, lib_line) in http_lines.iter().zip(&lib_hunk.lines) {
            assert_eq!(http_line["kind"], line_kind_str(lib_line.kind));
            assert_eq!(
                http_line["old_line"],
                lib_line
                    .old_line
                    .map(|n| json!(n as u64))
                    .unwrap_or(Value::Null)
            );
            assert_eq!(
                http_line["new_line"],
                lib_line
                    .new_line
                    .map(|n| json!(n as u64))
                    .unwrap_or(Value::Null)
            );
            assert_eq!(http_line["text"], lib_line.text);
        }
    }
}

fn assert_matches_git_oracle(
    body: &Value,
    repo: &Path,
    old_commit: &str,
    new_commit: &str,
    path: &str,
) {
    assert_eq!(body["old_commit"], old_commit);
    assert_eq!(body["new_commit"], new_commit);
    let old_blob = git(repo, &["rev-parse", &format!("{old_commit}:{path}")]);
    let new_blob = git(repo, &["rev-parse", &format!("{new_commit}:{path}")]);
    assert_eq!(body["old_blob"], old_blob);
    assert_eq!(body["new_blob"], new_blob);
    let (oracle, raw_diff) = git_diff_oracle(repo, old_commit, new_commit, path);
    assert_eq!(
        body["hunks"], oracle["hunks"],
        "hunks vs Git oracle for {path:?}"
    );
    assert_eq!(body["line_count"], oracle["line_count"]);
    assert_eq!(body["output_bytes"], oracle["output_bytes"]);
    assert_eq!(body["same_blob"], old_blob == new_blob);
    assert_eq!(body["shallow"], false);
    assert_eq!(body["complete"], true);
    assert_eq!(body["truncated"], false);
    assert_eq!(body["incomplete_reasons"], json!([]));
    let _ = raw_diff;
}

async fn start_standalone_file_diff_http(
    index: &Path,
    gen_old: &str,
    gen_new: &str,
    repo: &Path,
) -> (u16, tokio::task::JoinHandle<()>) {
    let new_pool = SearcherPool::open_generation(index, gen_new, 2).unwrap();
    let old_pool = SearcherPool::open_generation(index, gen_old, 2).unwrap();
    let app = xref_server::router_with_workers_and_file_diff_pair(
        new_pool,
        Some(old_pool),
        None,
        2,
        Vec::new(),
        Some(repo.to_path_buf()),
    );
    start_router(app).await
}

fn old_constructor_apps(service: &Arc<RetainedService>) -> Vec<(&'static str, axum::Router)> {
    vec![
        ("old_00", retained_file_xref_router(Arc::clone(service))),
        ("old_01", retained_file_xref_history_router(Arc::clone(service))),
        ("old_02", retained_file_xref_history_refs_router(Arc::clone(service))),
        ("old_03", retained_file_xref_history_refs_blame_router(Arc::clone(service))),
        ("old_04", retained_file_xref_history_refs_blame_search_router(Arc::clone(service))),
        ("old_05", retained_file_xref_history_refs_blame_search_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_06", retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(service))),
        ("old_07", retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_08", retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(service))),
        ("old_09", retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_10", retained_file_xref_history_refs_blame_search_symbols_files_tree_router(Arc::clone(service))),
        ("old_11", retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_12", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(Arc::clone(service))),
        ("old_13", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_14", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router(Arc::clone(service))),
        ("old_15", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_16", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router(Arc::clone(service))),
        ("old_17", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_18", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router(Arc::clone(service))),
        ("old_19", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_20", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router(Arc::clone(service))),
        ("old_21", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_22", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router(Arc::clone(service))),
        ("old_23", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_24", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router(Arc::clone(service))),
        ("old_25", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_26", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router(Arc::clone(service))),
        ("old_27", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_28", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router(Arc::clone(service))),
        ("old_29", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_30", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router(Arc::clone(service))),
        ("old_31", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_32", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_router(Arc::clone(service))),
        ("old_33", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_34", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_router(Arc::clone(service))),
        ("old_35", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_36", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_router(Arc::clone(service))),
        ("old_37", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_38", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_router(Arc::clone(service))),
        ("old_39", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_40", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_router(Arc::clone(service))),
        ("old_41", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_file_diff_real_git_oracles_standalone_parity_b_b_literals_routes_and_readonly() {
    let fx = FileDiffFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    drop(service.switch_default(&fx.gen_a, &fx.gen_b).unwrap());
    // Pair A->B remains explicit even though default is now B.
    let app = new_diff_router(Arc::clone(&service), &fx.gen_a, &fx.gen_b).unwrap();
    let zero_app =
        new_diff_router_with_deadline(Arc::clone(&service), &fx.gen_a, &fx.gen_b, Duration::ZERO)
            .unwrap();
    let (port, server) = start_router(app).await;
    let (zero_port, zero_server) = start_router(zero_app).await;
    let (standalone_port, standalone_server) =
        start_standalone_file_diff_http(&fx.index, &fx.gen_a, &fx.gen_b, &fx.repo).await;

    let paths = [TARGET, STABLE, NO_LF, EMPTY, LIT_PLUS, LIT_PCT, LIT_MIX];
    for path in paths {
        let url = diff_uri(&fx.gen_a, &fx.gen_b, path);
        let (status, headers, payload, raw_body) = http_json(port, "GET", &url).await;
        assert_eq!(status, 200, "{path}: {payload}");
        assert_eq!(
            header_value(&headers, "content-type"),
            Some("application/json")
        );
        assert_eq!(
            header_value(&headers, "content-length"),
            Some(raw_body.len().to_string().as_str()),
            "{path}"
        );
        if [TARGET, STABLE, NO_LF, EMPTY].contains(&path) {
            assert_matches_library_diff(
                &payload,
                &fx.gen_a,
                &fx.gen_b,
                &fx.repo,
                &fx.manifest_a,
                &fx.manifest_b,
                path,
            );
        }
        assert_matches_git_oracle(&payload, &fx.repo, &fx.commit_a, &fx.commit_b, path);
        assert_eq!(payload["old_snapshot_id"], fx.gen_a);
        assert_eq!(payload["new_snapshot_id"], fx.gen_b);
        assert_eq!(
            fx.manifest_c["source_revision"]["commit"],
            fx.commit_c.as_str()
        );
        assert_ne!(payload["old_commit"], fx.commit_c);
        assert_ne!(payload["new_commit"], fx.commit_c);
        assert_eq!(payload["context_lines"], 3);
        assert_eq!(payload["max_output_bytes"], 262_144);
        assert_eq!(payload["max_lines"], 2_000);
        assert_eq!(payload["timeout_ms"], 5_000);
        assert!(payload.get("next_cursor").is_none());
        assert!(payload.get("total").is_none());

        if [TARGET, STABLE, NO_LF, LIT_PLUS].contains(&path) {
            let (standalone_status, standalone_headers, standalone_body) =
                http_raw(standalone_port, "GET", &url).await;
            assert_eq!(standalone_status, 200, "{path}");
            assert_eq!(
                header_value(&standalone_headers, "content-type"),
                header_value(&headers, "content-type")
            );
            assert_eq!(
                header_value(&standalone_headers, "content-length"),
                header_value(&headers, "content-length")
            );
            assert_eq!(
                standalone_body, raw_body,
                "{path}: standalone exact bytes parity"
            );
        }

        if path == TARGET {
            // Zero search deadline must not trigger/alter fixed diff behavior.
            let (zero_status, _zero_headers, zero_payload, zero_body) =
                http_json(zero_port, "GET", &url).await;
            assert_eq!(zero_status, 200, "{path}: {zero_payload}");
            assert_eq!(zero_body, raw_body, "{path}: zero deadline parity");
        }
    }
    // Explicit raw Git cat-file blob checks for representative bytes.
    let (_, _, target_body, _) =
        http_json(port, "GET", &diff_uri(&fx.gen_a, &fx.gen_b, TARGET)).await;
    assert!(target_body["hunks"].as_array().unwrap().len() >= 2);
    assert_eq!(
        git_bytes(
            &fx.repo,
            &["cat-file", "blob", &format!("{}:{}", fx.commit_a, TARGET)]
        ),
        fixture_content_a().as_bytes()
    );
    assert_eq!(
        git_bytes(
            &fx.repo,
            &["cat-file", "blob", &format!("{}:{}", fx.commit_b, TARGET)]
        ),
        fixture_content_b().as_bytes()
    );
    let (_, _, no_lf, _) = http_json(port, "GET", &diff_uri(&fx.gen_a, &fx.gen_b, NO_LF)).await;
    assert_eq!(
        no_lf["hunks"][0]["lines"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|line| line["kind"] == "no_newline")
            .count(),
        2
    );
    let (_, _, stable, _) = http_json(port, "GET", &diff_uri(&fx.gen_a, &fx.gen_b, STABLE)).await;
    assert_eq!(stable["same_blob"], true);
    assert_eq!(stable["hunks"], json!([]));
    assert_eq!(stable["output_bytes"], 0);
    let (_, _, empty_diff, _) =
        http_json(port, "GET", &diff_uri(&fx.gen_a, &fx.gen_b, EMPTY)).await;
    assert_eq!(
        empty_diff["old_blob"],
        "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"
    );
    assert_eq!(empty_diff["same_blob"], false);
    assert_eq!(empty_diff["complete"], true);
    assert!(!empty_diff["hunks"].as_array().unwrap().is_empty());

    // Explicit literal paths with once-decoding and adjacent +/%2B names.
    for (raw_path, decoded_path) in [
        ("src%2Fa%20%2B.txt", LIT_PLUS),
        ("src%2Fa%252B.txt", LIT_PCT),
        (
            "src%2F%E4%B8%AD%E6%96%87%20%E7%A9%BA%E6%A0%BC%20%2B%252B.txt",
            LIT_MIX,
        ),
    ] {
        let raw_url = format!(
            "{ENDPOINT}?old_snapshot_id={}&new_snapshot_id={}&path={raw_path}",
            query_encode(&fx.gen_a),
            query_encode(&fx.gen_b)
        );
        let (status, _headers, payload, _raw) = http_json(port, "GET", &raw_url).await;
        assert_eq!(status, 200, "{decoded_path}: {payload}");
        assert_eq!(payload["path"], decoded_path);
        assert_eq!(payload["old_snapshot_id"], fx.gen_a);
        assert_eq!(payload["new_snapshot_id"], fx.gen_b);
    }

    // Dirty/untracked/live/CURRENT C must not leak into the fixed A->B diff.
    let text = serde_json::to_string(&target_body).unwrap();
    for forbidden in [
        "C DIRTY UNPINNED MUST NOT APPEAR",
        "LIVE HEAD MUST NOT APPEAR",
        "DIRTY WORKTREE MUST NOT APPEAR",
    ] {
        assert!(!text.contains(forbidden), "leaked {forbidden}: {text}");
    }

    // Independent reverse pair B->A configured only via constructor; request
    // cannot swap/change it, and original A->B router keeps working.
    let reverse_app = new_diff_router(Arc::clone(&service), &fx.gen_b, &fx.gen_a).unwrap();
    let (reverse_port, reverse_server) = start_router(reverse_app).await;
    let (reverse_status, reverse_payload, _) = {
        let (s, _h, p, b) =
            http_json(reverse_port, "GET", &diff_uri(&fx.gen_b, &fx.gen_a, TARGET)).await;
        (s, p, b)
    };
    assert_eq!(reverse_status, 200, "{reverse_payload}");
    assert_eq!(reverse_payload["old_snapshot_id"], fx.gen_b);
    assert_eq!(reverse_payload["new_snapshot_id"], fx.gen_a);
    assert_eq!(reverse_payload["old_commit"], fx.commit_b);
    assert_eq!(reverse_payload["new_commit"], fx.commit_a);
    assert_matches_library_diff(
        &reverse_payload,
        &fx.gen_b,
        &fx.gen_a,
        &fx.repo,
        &fx.manifest_b,
        &fx.manifest_a,
        TARGET,
    );
    let (reverse_oracle, _) = git_diff_oracle(&fx.repo, &fx.commit_b, &fx.commit_a, TARGET);
    assert_eq!(reverse_payload["hunks"], reverse_oracle["hunks"]);
    let swap_err = assert_typed_error(
        reverse_port,
        "GET",
        &diff_uri(&fx.gen_a, &fx.gen_b, TARGET),
        409,
        "snapshot_mismatch",
    )
    .await;
    assert!(swap_err["error"].as_str().unwrap().contains("swapped"));
    let (original_again, _headers, original_payload, _) =
        http_json(port, "GET", &diff_uri(&fx.gen_a, &fx.gen_b, TARGET)).await;
    assert_eq!(original_again, 200, "{original_payload}");
    assert_eq!(original_payload, target_body);
    stop_router(reverse_server).await;

    // B/B cap=1 single worker: one backing pool/lease/checkout, no deadlock.
    let cap1_fx = FileDiffFixture::new();
    let cap1_service = RetainedService::new(
        &cap1_fx.index,
        &cap1_fx.repo,
        service_options(1, 1, 1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(cap1_service.initialize_default(&cap1_fx.gen_b).unwrap());
    assert_eq!(lease_count(&cap1_fx.index, &cap1_fx.gen_b), 1);
    let cap1_app =
        new_diff_router(Arc::clone(&cap1_service), &cap1_fx.gen_b, &cap1_fx.gen_b).unwrap();
    let (cap1_port, cap1_server) = start_router(cap1_app).await;
    let bb_url = diff_uri(&cap1_fx.gen_b, &cap1_fx.gen_b, STABLE);
    let (bb_status, _headers, bb_payload, _) = tokio::time::timeout(
        Duration::from_secs(10),
        http_json(cap1_port, "GET", &bb_url),
    )
    .await
    .expect("B/B cap1 diff must not double-checkout deadlock");
    assert_eq!(bb_status, 200, "{bb_payload}");
    assert_eq!(bb_payload["old_snapshot_id"], cap1_fx.gen_b);
    assert_eq!(bb_payload["new_snapshot_id"], cap1_fx.gen_b);
    assert_eq!(bb_payload["same_blob"], true);
    assert_eq!(bb_payload["hunks"], json!([]));
    assert_eq!(bb_payload["complete"], true);
    assert_matches_library_diff(
        &bb_payload,
        &cap1_fx.gen_b,
        &cap1_fx.gen_b,
        &cap1_fx.repo,
        &cap1_fx.manifest_b,
        &cap1_fx.manifest_b,
        STABLE,
    );
    assert_eq!(lease_count(&cap1_fx.index, &cap1_fx.gen_b), 1);
    assert!(matches!(
        cap1_service.release_resident(&cap1_fx.gen_b),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::CannotReleaseDefault { .. }
        ))
    ));
    assert!(matches!(
        cap1_service.pin_generation(&cap1_fx.gen_c),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::CapacityExceeded { .. }
        ))
    ));
    stop_router(cap1_server).await;
    drop(cap1_service);
    cap1_fx.assert_readonly_unchanged();

    // New 25-route exact set (previous 24 + file/diff); old 42 constructors
    // keep /api/v1/file/diff absent (404); unmounted routes stay 404.
    let pin = query_encode(&fx.gen_a);
    let route_urls = vec![
        (
            "file",
            format!("/api/v1/file?path=src%2Fother.txt&snapshot_id={pin}"),
        ),
        (
            "xref",
            format!("/api/v1/xref?path=src%2Fother.txt&line=1&character=1&snapshot_id={pin}"),
        ),
        (
            "file_history",
            format!("/api/v1/file/history?snapshot_id={pin}&path=src%2Fother.txt"),
        ),
        (
            "directory_history",
            format!("/api/v1/directory/history?snapshot_id={pin}&path=src"),
        ),
        (
            "file_history_pages",
            format!("/api/v1/file/history/pages?snapshot_id={pin}&path=src%2Fother.txt"),
        ),
        (
            "refs",
            format!("/api/v1/refs?path=src%2Fother.txt&line=1&character=1&snapshot_id={pin}"),
        ),
        (
            "file_blame",
            format!(
                "/api/v1/file/blame?snapshot_id={pin}&path=src%2Fother.txt&start_line=1&end_line=1"
            ),
        ),
        (
            "search",
            format!("/api/v1/search?q=other&snapshot_id={pin}"),
        ),
        (
            "symbols",
            format!("/api/v1/symbols?name=other&snapshot_id={pin}"),
        ),
        ("files", format!("/api/v1/files?path=src&snapshot_id={pin}")),
        (
            "tree",
            format!("/api/v1/tree?path=src&depth=1&snapshot_id={pin}"),
        ),
        (
            "include",
            format!("/api/v1/include?path=src%2Fother.txt&snapshot_id={pin}"),
        ),
        (
            "file_symbols",
            format!("/api/v1/file/symbols?path=src%2Fother.txt&snapshot_id={pin}"),
        ),
        (
            "xref_spans",
            format!("/api/v1/xref/spans?path=src%2Fother.txt&snapshot_id={pin}"),
        ),
        (
            "relationships",
            format!("/api/v1/relationships?symbol_id=1&snapshot_id={pin}"),
        ),
        (
            "tree_descendants",
            format!("/api/v1/tree/descendants?directory=src&snapshot_id={pin}"),
        ),
        (
            "file_find",
            format!("/api/v1/file/find?path=src%2Fother.txt&query=other&snapshot_id={pin}"),
        ),
        (
            "files_prefix",
            format!("/api/v1/files/prefix?prefix=src%2F&snapshot_id={pin}"),
        ),
        (
            "files_basename",
            format!("/api/v1/files/basename?snapshot_id={pin}&basename=other.txt"),
        ),
        (
            "files_basename_prefix",
            format!("/api/v1/files/basename-prefix?snapshot_id={pin}&prefix=other."),
        ),
        (
            "symbols_name_prefix",
            format!("/api/v1/symbols/name-prefix?snapshot_id={pin}&prefix=other"),
        ),
        (
            "symbols_location",
            format!("/api/v1/symbols/location?snapshot_id={pin}&symbol_id=1"),
        ),
        (
            "symbols_name_substring",
            format!("/api/v1/symbols/name-substring?snapshot_id={pin}&substring=other"),
        ),
        (
            "symbols_name_qualified",
            format!("/api/v1/symbols/name-qualified?snapshot_id={pin}&container=src&name=other"),
        ),
        ("file_diff", diff_uri(&fx.gen_a, &fx.gen_b, TARGET)),
    ];
    assert_eq!(route_urls.len(), 25);
    for (label, uri) in &route_urls {
        let status = oneshot_status(
            new_diff_router(Arc::clone(&service), &fx.gen_a, &fx.gen_b).unwrap(),
            "GET",
            uri,
        )
        .await;
        assert_ne!(
            status,
            StatusCode::NOT_FOUND,
            "new route {label} not mounted"
        );
        assert!(
            !status.is_server_error(),
            "new route {label} unexpected 5xx {status}"
        );
    }
    let old_apps = old_constructor_apps(&service);
    assert_eq!(old_apps.len(), 42);
    for (label, old_app) in old_apps {
        assert_eq!(
            oneshot_status(old_app, "GET", &diff_uri(&fx.gen_a, &fx.gen_b, TARGET)).await,
            StatusCode::NOT_FOUND,
            "old constructor {label} must keep file/diff absent"
        );
    }
    for unmounted in [
        "/api/v1/health",
        "/api/v1/stats",
        "/api/v1/capabilities",
        "/api/v1/workspace",
        "/api/v1/context",
        "/api/v1/directory/history/pages",
        "/api/v1/file/diff/extra",
        "/api/v1/snapshots",
    ] {
        assert_eq!(
            oneshot_status(
                new_diff_router(Arc::clone(&service), &fx.gen_a, &fx.gen_b).unwrap(),
                "GET",
                unmounted
            )
            .await,
            StatusCode::NOT_FOUND,
            "{unmounted}"
        );
    }

    stop_router(server).await;
    stop_router(zero_server).await;
    stop_router(standalone_server).await;
    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_file_diff_config_strict_query_precedence_nonresident_head_and_parity() {
    let fx = FileDiffFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) =
        start_router(new_diff_router(Arc::clone(&service), &fx.gen_a, &fx.gen_b).unwrap()).await;
    let (zero_port, zero_server) = start_router(
        new_diff_router_with_deadline(Arc::clone(&service), &fx.gen_a, &fx.gen_b, Duration::ZERO)
            .unwrap(),
    )
    .await;
    let (standalone_port, standalone_server) =
        start_standalone_file_diff_http(&fx.index, &fx.gen_a, &fx.gen_b, &fx.repo).await;

    // Invalid constructor pair syntax fails closed before any router exists,
    // with clear role-specific errors and zero service/pool/admission effects.
    let stats_before = service.admission_stats();
    let registry_before = service.registry_status();
    let invalid_generations = [
        String::new(),
        " ".to_string(),
        "   ".to_string(),
        "\t".to_string(),
        "\u{00a0}".to_string(),
        "CURRENT".to_string(),
        ".".to_string(),
        "..".to_string(),
        "a/b".to_string(),
        "a\\b".to_string(),
        "a:b".to_string(),
        "a\0b".to_string(),
        "x\ny".to_string(),
        format!(" {}", fx.gen_a),
        format!("{} ", fx.gen_a),
    ];
    for invalid in &invalid_generations {
        for role in ["old", "new"] {
            let result = if role == "old" {
                new_diff_router(Arc::clone(&service), invalid, &fx.gen_b)
            } else {
                new_diff_router(Arc::clone(&service), &fx.gen_a, invalid)
            };
            let error = result.expect_err("invalid configured pair must fail closed");
            match error {
                RetainedServiceError::Registry(PoolRegistryError::InvalidGeneration {
                    generation,
                    reason,
                }) => {
                    assert_eq!(&generation, invalid);
                    let expected_role = if role == "old" {
                        "old_snapshot_id"
                    } else {
                        "new_snapshot_id"
                    };
                    assert!(
                        reason.contains(expected_role),
                        "constructor error must identify {expected_role}: {reason}"
                    );
                    assert!(reason.contains("configured file diff"), "{reason}");
                }
                other => panic!("unexpected invalid config error: {other:?}"),
            }
            let with_deadline = if role == "old" {
                new_diff_router_with_deadline(
                    Arc::clone(&service),
                    invalid,
                    &fx.gen_b,
                    Duration::ZERO,
                )
            } else {
                new_diff_router_with_deadline(
                    Arc::clone(&service),
                    &fx.gen_a,
                    invalid,
                    Duration::ZERO,
                )
            };
            assert!(
                with_deadline.is_err(),
                "with_deadline invalid {role} {invalid:?}"
            );
        }
    }
    assert_eq!(service.admission_stats(), stats_before);
    assert_eq!(service.registry_status(), registry_before);

    // Syntactically valid but nonresident configured IDs are accepted at
    // construction (IDs only; no capture/cold-load), then 409 on request.
    let nonresident_loads_before = service.registry_status().load_attempts_total;
    let nonresident_router =
        new_diff_router(Arc::clone(&service), "gen-never-old", &fx.gen_b).unwrap();
    assert_eq!(
        service.registry_status().load_attempts_total,
        nonresident_loads_before
    );
    let (nr_port, nr_server) = start_router(nonresident_router).await;
    let nr_err = assert_typed_error(
        nr_port,
        "GET",
        &diff_uri("gen-never-old", &fx.gen_b, TARGET),
        409,
        "snapshot_mismatch",
    )
    .await;
    assert!(
        nr_err["error"].as_str().unwrap().contains("not resident"),
        "{nr_err}"
    );
    assert_eq!(
        service.registry_status().load_attempts_total,
        nonresident_loads_before
    );
    stop_router(nr_server).await;

    // Strict three-parameter whitelist validation precedes pin/order/service.
    let pin_a = query_encode(&fx.gen_a);
    let pin_b = query_encode(&fx.gen_b);
    let valid_url = diff_uri(&fx.gen_a, &fx.gen_b, TARGET);
    let strict_invalid = [
        format!("{ENDPOINT}?new_snapshot_id={pin_b}&path={}", query_encode(TARGET)),
        format!("{ENDPOINT}?old_snapshot_id={pin_a}&path={}", query_encode(TARGET)),
        format!("{ENDPOINT}?old_snapshot_id={pin_a}&new_snapshot_id={pin_b}"),
        format!("{ENDPOINT}?old_snapshot_id=&new_snapshot_id={pin_b}&path={}", query_encode(TARGET)),
        format!("{ENDPOINT}?old_snapshot_id={pin_a}&new_snapshot_id=&path={}", query_encode(TARGET)),
        format!("{ENDPOINT}?old_snapshot_id={pin_a}&new_snapshot_id={pin_b}&path="),
        format!("{ENDPOINT}?old_snapshot_id={pin_a}&new_snapshot_id={pin_b}&path={}&max_lines=1", query_encode(TARGET)),
        format!("{ENDPOINT}?old_snapshot_id={pin_a}&new_snapshot_id={pin_b}&path={}&max_output_bytes=1", query_encode(TARGET)),
        format!("{ENDPOINT}?old_snapshot_id={pin_a}&new_snapshot_id={pin_b}&path={}&timeout_ms=1", query_encode(TARGET)),
        format!("{ENDPOINT}?old_snapshot_id={pin_a}&new_snapshot_id={pin_b}&path={}&root=/elsewhere", query_encode(TARGET)),
        format!("{ENDPOINT}?old_snapshot_id={pin_a}&new_snapshot_id={pin_b}&path={}&commit=HEAD", query_encode(TARGET)),
        format!("{ENDPOINT}?old_snapshot_id={pin_a}&new_snapshot_id={pin_b}&path={}&future=1", query_encode(TARGET)),
        format!("{ENDPOINT}?old_snapshot_id={pin_a}&new_snapshot_id={pin_b}&path={}&path={}", query_encode(TARGET), query_encode(TARGET)),
        format!("{ENDPOINT}?old_snapshot_id={pin_a}&old_snapshot_id={pin_a}&new_snapshot_id={pin_b}&path={}", query_encode(TARGET)),
        format!("{ENDPOINT}?old_snapshot_id={pin_a}&new_snapshot_id={pin_b}&new_snapshot_id={pin_b}&path={}", query_encode(TARGET)),
        format!("{ENDPOINT}?old_snapshot_id={pin_a}&new_snapshot_id={pin_b}&path={}&max%5Flines=1", query_encode(TARGET)),
        format!("{ENDPOINT}?old_snapshot_id={pin_a}&%6Eew_snapshot_id={pin_b}&new_snapshot_id={pin_b}&path={}", query_encode(TARGET)),
        format!("{ENDPOINT}?old_snapshot_id={pin_a}&new_snapshot_id={pin_b}&path=src/%ZZ.c"),
        format!("{ENDPOINT}?old_snapshot_id={pin_a}&new_snapshot_id={pin_b}&path=src/%FF.c"),
        format!("{ENDPOINT}?old_snapshot_id=%FF&new_snapshot_id={pin_b}&path={}", query_encode(TARGET)),
        format!("{ENDPOINT}?old_snapshot_id={pin_a}&new_snapshot_id={pin_b}&path=src%2"),
        format!("{ENDPOINT}?old_snapshot_id={pin_a}&new_snapshot_id={pin_b}&path={}&%ZZ=1", query_encode(TARGET)),
        format!("{ENDPOINT}?old_snapshot_id={pin_a}&%63ommit=x&new_snapshot_id={pin_b}&path={}", query_encode(TARGET)),
    ];
    let before_strict = service.admission_stats();
    for uri in &strict_invalid {
        assert_typed_error(port, "GET", uri, 400, "bad_request").await;
    }
    assert_eq!(service.admission_stats(), before_strict);

    // Encoded known keys decode once and succeed (exact parity with plain GET).
    let encoded_ok = format!(
        "{ENDPOINT}?%6Fld_snapshot_id={pin_a}&%6Eew_snapshot_id={pin_b}&%70ath={}",
        query_encode(TARGET)
    );
    let (normal_status, _normal_headers, normal_payload, normal_body) =
        http_json(port, "GET", &valid_url).await;
    assert_eq!(normal_status, 200, "{normal_payload}");
    let (encoded_status, _encoded_headers, encoded_payload, encoded_body) =
        http_json(port, "GET", &encoded_ok).await;
    assert_eq!(encoded_status, 200, "{encoded_payload}");
    assert_eq!(encoded_payload, normal_payload);
    assert_eq!(encoded_body, normal_body);
    let before_pair_errors = service.admission_stats();

    // Required blank pins trim only for blankness (400); non-blank raw pins
    // are byte-literal (padded/wrapped 409 before capture/admission/Git).
    for blank in [" ", "   ", "\t", "\u{00a0}"] {
        for (old_pin, new_pin) in [
            (blank, fx.gen_b.as_str()),
            (fx.gen_a.as_str(), blank),
            (blank, blank),
        ] {
            let uri = diff_uri(old_pin, new_pin, TARGET);
            let retained = http_raw(port, "GET", &uri).await;
            let standalone = http_raw(standalone_port, "GET", &uri).await;
            assert_eq!(retained.0, 400, "{uri}");
            let value: Value = serde_json::from_slice(&retained.2).unwrap();
            assert_error_envelope(retained.0, &value, 400, "bad_request");
            assert_eq!(retained.2, standalone.2, "blank pin parity {uri}");
        }
    }
    for (old_pin, new_pin, fragment) in [
        (
            fx.gen_b.clone(),
            fx.gen_a.clone(),
            "swapped relative to the configured fixed diff pair",
        ),
        (
            "gen-missing".to_string(),
            fx.gen_b.clone(),
            "must exactly match the configured fixed diff pair",
        ),
        (
            fx.gen_a.clone(),
            "gen-missing".to_string(),
            "must exactly match the configured fixed diff pair",
        ),
        (
            fx.gen_a.clone(),
            fx.gen_a.clone(),
            "must exactly match the configured fixed diff pair",
        ),
        (
            fx.gen_b.clone(),
            fx.gen_b.clone(),
            "must exactly match the configured fixed diff pair",
        ),
        (
            format!(" {} ", fx.gen_a),
            fx.gen_b.clone(),
            "must exactly match the configured fixed diff pair",
        ),
        (
            fx.gen_a.clone(),
            format!("\t{}\t", fx.gen_b),
            "must exactly match the configured fixed diff pair",
        ),
        (
            "CURRENT".to_string(),
            fx.gen_b.clone(),
            "must exactly match the configured fixed diff pair",
        ),
    ] {
        let uri = diff_uri(&old_pin, &new_pin, TARGET);
        let retained = http_raw(port, "GET", &uri).await;
        let standalone = http_raw(standalone_port, "GET", &uri).await;
        assert_eq!(retained.0, 409, "{old_pin:?}->{new_pin:?}");
        let value: Value = serde_json::from_slice(&retained.2).unwrap();
        assert_error_envelope(retained.0, &value, 409, "snapshot_mismatch");
        assert!(
            value["error"].as_str().unwrap().contains(fragment),
            "unexpected error for {old_pin:?}->{new_pin:?}: {value}"
        );
        assert_eq!(
            retained.2, standalone.2,
            "pair error parity {old_pin:?}->{new_pin:?}"
        );
        assert_eq!(service.admission_stats(), before_pair_errors);
    }

    // Exact requested precedence/negative controls:
    // swapped + missing/empty path -> 400 before pair mismatch;
    // swapped + nonempty ../x -> 409 before path normalization;
    // correct pair + ../x -> 400 after capture/admission/library validation.
    for (uri, status, code) in [
        (
            format!("{ENDPOINT}?old_snapshot_id={pin_b}&new_snapshot_id={pin_a}"),
            400,
            "bad_request",
        ),
        (
            format!("{ENDPOINT}?old_snapshot_id={pin_b}&new_snapshot_id={pin_a}&path="),
            400,
            "bad_request",
        ),
        (
            diff_uri(&fx.gen_b, &fx.gen_a, "../escape.c"),
            409,
            "snapshot_mismatch",
        ),
        (
            diff_uri(&fx.gen_b, &fx.gen_a, "/abs.c"),
            409,
            "snapshot_mismatch",
        ),
        (
            diff_uri(&fx.gen_a, &fx.gen_b, "../escape.c"),
            400,
            "bad_request",
        ),
        (diff_uri(&fx.gen_a, &fx.gen_b, "/abs.c"), 400, "bad_request"),
        (diff_uri(&fx.gen_a, &fx.gen_b, "a//b.c"), 400, "bad_request"),
        (diff_uri(&fx.gen_a, &fx.gen_b, "a\\b.c"), 400, "bad_request"),
        (
            diff_uri(&fx.gen_a, &fx.gen_b, " "),
            409,
            "file_diff_unsupported_change",
        ),
    ] {
        let retained = http_raw(port, "GET", &uri).await;
        let standalone = http_raw(standalone_port, "GET", &uri).await;
        assert_eq!(
            retained.0,
            status,
            "{uri}: {}",
            String::from_utf8_lossy(&retained.2)
        );
        let value: Value = serde_json::from_slice(&retained.2).unwrap();
        assert_error_envelope(retained.0, &value, status, code);
        assert_eq!(retained.2, standalone.2, "precedence/error parity {uri}");
        assert_eq!(
            header_value(&retained.1, "content-type"),
            header_value(&standalone.1, "content-type")
        );
        assert_eq!(
            header_value(&retained.1, "content-length"),
            header_value(&standalone.1, "content-length")
        );
    }
    // Literal UTF-8 path limit: 4096 bytes is within the library path
    // validation bound (here a nonexistent literal path -> typed unsupported
    // change), while 4097 bytes is rejected as bad_request before root/Git,
    // with byte-identical standalone errors.
    for (path, status, code) in [
        ("a".repeat(4096), 409, "file_diff_unsupported_change"),
        ("a".repeat(4097), 400, "bad_request"),
    ] {
        let uri = diff_uri(&fx.gen_a, &fx.gen_b, &path);
        let retained = http_raw(port, "GET", &uri).await;
        let standalone = http_raw(standalone_port, "GET", &uri).await;
        assert_eq!(
            retained.0,
            status,
            "path-len {}: {}",
            path.len(),
            String::from_utf8_lossy(&retained.2)
        );
        let value: Value = serde_json::from_slice(&retained.2).unwrap();
        assert_error_envelope(retained.0, &value, status, code);
        assert_eq!(retained.2, standalone.2, "path-len {} parity", path.len());
    }

    // Explicit default CAS A<->B after config never changes the configured
    // pair nor the fixed pair captured by a request.
    drop(service.switch_default(&fx.gen_a, &fx.gen_b).unwrap());
    let (status, _headers, payload, body) = http_json(port, "GET", &valid_url).await;
    assert_eq!(status, 200, "{payload}");
    assert_eq!(payload, normal_payload);
    assert_eq!(body, normal_body);
    drop(service.switch_default(&fx.gen_b, &fx.gen_a).unwrap());
    let (status, _headers, _, body) = http_json(port, "GET", &valid_url).await;
    assert_eq!(status, 200);
    assert_eq!(body, normal_body);
    let (zero_status, _headers, zero_payload, zero_body) =
        http_json(zero_port, "GET", &valid_url).await;
    assert_eq!(zero_status, 200, "{zero_payload}");
    assert_eq!(zero_body, normal_body);

    // Nonresident endpoints: either side released after config/selection =>
    // typed 409 snapshot_mismatch before admission, no cold-load/fallback.
    assert!(service.release_resident(&fx.gen_b).unwrap());
    let load_attempts = service.registry_status().load_attempts_total;
    let admission_before = service.admission_stats();
    let err = assert_typed_error(port, "GET", &valid_url, 409, "snapshot_mismatch").await;
    assert!(
        err["error"].as_str().unwrap().contains("not resident"),
        "{err}"
    );
    assert_eq!(service.registry_status().load_attempts_total, load_attempts);
    assert!(service
        .registry_status()
        .resident_pools
        .iter()
        .all(|pool| pool.generation != fx.gen_b));
    assert_eq!(service.admission_stats(), admission_before);
    drop(service.pin_generation(&fx.gen_b).unwrap());
    // Fresh fixture/service with first endpoint nonresident (old released, new
    // default resident): typed 409 and old slot can still load C; no leak.
    let first_fx = FileDiffFixture::new();
    let service_first = RetainedService::new(
        &first_fx.index,
        &first_fx.repo,
        service_options(2, 1, 1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service_first.initialize_default(&first_fx.gen_b).unwrap());
    drop(service_first.pin_generation(&first_fx.gen_a).unwrap());
    assert!(service_first.release_resident(&first_fx.gen_a).unwrap());
    let (first_port, first_server) = start_router(
        new_diff_router(Arc::clone(&service_first), &first_fx.gen_a, &first_fx.gen_b).unwrap(),
    )
    .await;
    let first_err = assert_typed_error(
        first_port,
        "GET",
        &diff_uri(&first_fx.gen_a, &first_fx.gen_b, TARGET),
        409,
        "snapshot_mismatch",
    )
    .await;
    assert!(
        first_err["error"]
            .as_str()
            .unwrap()
            .contains("not resident"),
        "{first_err}"
    );
    assert_eq!(lease_count(&first_fx.index, &first_fx.gen_a), 0);
    drop(service_first.pin_generation(&first_fx.gen_c).unwrap());
    stop_router(first_server).await;
    drop(service_first);
    first_fx.assert_readonly_unchanged();

    // HEAD preserves existing GET fallback (same status/content-type/length,
    // empty body, real handler execution, not explicit 405); other methods 405.
    let executions_before = service.admission_stats().executions_started_total;
    let get_valid = http_raw(port, "GET", &valid_url).await;
    let head_valid = http_raw(port, "HEAD", &valid_url).await;
    assert_eq!(head_valid.0, 200);
    assert_eq!(
        header_value(&head_valid.1, "content-type"),
        header_value(&get_valid.1, "content-type")
    );
    assert_eq!(
        header_value(&head_valid.1, "content-length"),
        header_value(&get_valid.1, "content-length")
    );
    assert!(head_valid.2.is_empty());
    assert_eq!(
        service.admission_stats().executions_started_total,
        executions_before + 2,
        "HEAD must execute the real GET handler"
    );
    let standalone_head = http_raw(standalone_port, "HEAD", &valid_url).await;
    assert_eq!(standalone_head.0, head_valid.0);
    assert_eq!(
        header_value(&standalone_head.1, "content-type"),
        header_value(&head_valid.1, "content-type")
    );
    assert_eq!(
        header_value(&standalone_head.1, "content-length"),
        header_value(&head_valid.1, "content-length")
    );
    assert!(standalone_head.2.is_empty());
    // HEAD error fallback matches GET status/headers with empty body.
    for (uri, expected_status, expected_code) in [
        (
            format!("{ENDPOINT}?old_snapshot_id={pin_b}&new_snapshot_id={pin_a}"),
            400,
            "bad_request",
        ),
        (
            diff_uri(&fx.gen_b, &fx.gen_a, "../escape.c"),
            409,
            "snapshot_mismatch",
        ),
        (
            diff_uri(&fx.gen_a, &fx.gen_b, "../escape.c"),
            400,
            "bad_request",
        ),
    ] {
        let get_resp = http_raw(port, "GET", &uri).await;
        let head_resp = http_raw(port, "HEAD", &uri).await;
        assert_eq!(get_resp.0, expected_status, "{uri}");
        let value: Value = serde_json::from_slice(&get_resp.2).unwrap();
        assert_error_envelope(get_resp.0, &value, expected_status, expected_code);
        assert_eq!(head_resp.0, get_resp.0, "HEAD status {uri}");
        assert_eq!(
            header_value(&head_resp.1, "content-type"),
            header_value(&get_resp.1, "content-type"),
            "HEAD content-type {uri}"
        );
        assert_eq!(
            header_value(&head_resp.1, "content-length"),
            header_value(&get_resp.1, "content-length"),
            "HEAD content-length {uri}"
        );
        assert!(head_resp.2.is_empty(), "HEAD body {uri}");
    }
    let standalone_other = http_raw(standalone_port, "POST", &valid_url).await;
    for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
        let retained_other = http_raw(port, method, &valid_url).await;
        assert_eq!(retained_other.0, 405, "{method}");
        assert!(retained_other.2.is_empty(), "{method}");
        assert_eq!(
            header_value(&retained_other.1, "allow"),
            header_value(&standalone_other.1, "allow"),
            "{method}"
        );
        assert_eq!(
            header_value(&retained_other.1, "allow"),
            Some("GET,HEAD"),
            "{method}"
        );
    }
    let after = http_raw(port, "GET", &valid_url).await;
    assert_eq!(after.0, get_valid.0);
    assert_eq!(
        header_value(&after.1, "content-type"),
        header_value(&get_valid.1, "content-type")
    );
    assert_eq!(
        header_value(&after.1, "content-length"),
        header_value(&get_valid.1, "content-length")
    );
    assert_eq!(after.2, get_valid.2);

    // Stop the standalone comparison server first: its own independent B pool
    // holds a reader lease on disk until dropped. The retained service's last
    // HEAD/error/get response body must release its B ownership on its own;
    // only then is non-default resident B releasable and its lease gone.
    stop_router(standalone_server).await;
    wait_until(
        Duration::from_secs(10),
        || matches!(service.release_resident(&fx.gen_b), Ok(true)),
        "B release after HEAD/error cleanup",
    )
    .await;
    wait_until(
        Duration::from_secs(10),
        || lease_count(&fx.index, &fx.gen_b) == 0,
        "B lease release after HEAD/error cleanup",
    )
    .await;
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 0);
    assert!(service
        .registry_status()
        .resident_pools
        .iter()
        .all(|pool| pool.generation != fx.gen_b));
    drop(service.pin_generation(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    assert!(service.release_resident(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);

    stop_router(server).await;
    stop_router(zero_server).await;
    fx.assert_readonly_unchanged();
}

async fn start_pair_service(
    _repo: &Path,
    index: &Path,
    gen_old: &str,
    gen_new: &str,
    repo_root: &Path,
) -> (Arc<RetainedService>, u16, tokio::task::JoinHandle<()>) {
    let service = RetainedService::new(
        index,
        repo_root,
        service_options(2, 1, 1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(gen_old).unwrap());
    drop(service.pin_generation(gen_new).unwrap());
    let app = new_diff_router(Arc::clone(&service), gen_old, gen_new).unwrap();
    let (port, handle) = start_router(app).await;
    (service, port, handle)
}

fn build_two_versions(
    repo: &Path,
    index: &Path,
    path: &str,
    old: &[u8],
    new: &[u8],
) -> (String, String, String, String) {
    init_repo(repo);
    write_bytes(repo, path, old);
    let commit_a = commit_all(repo, "A clean");
    let gen_a = build_generation(repo, index);
    write_bytes(repo, path, new);
    let commit_b = commit_all(repo, "B clean");
    let gen_b = build_generation(repo, index);
    assert_ne!(gen_a, gen_b);
    (gen_a, gen_b, commit_a, commit_b)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_file_diff_error_mappings_shallow_line_byte_caps_and_mode_symlink() {
    let fx = FileDiffFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) =
        start_router(new_diff_router(Arc::clone(&service), &fx.gen_a, &fx.gen_b).unwrap()).await;
    let (standalone_port, standalone_server) =
        start_standalone_file_diff_http(&fx.index, &fx.gen_a, &fx.gen_b, &fx.repo).await;

    // Add/delete/missing-both unsupported changes and binary non-text blob.
    for (path, code, needle) in [
        (ADDED, "file_diff_unsupported_change", "added"),
        (DELETED, "file_diff_unsupported_change", "deleted"),
        ("src/never.txt", "file_diff_unsupported_change", "never.txt"),
        (BIN, "file_diff_non_text_blob", "NUL"),
    ] {
        let uri = diff_uri(&fx.gen_a, &fx.gen_b, path);
        let retained = http_raw(port, "GET", &uri).await;
        let standalone = http_raw(standalone_port, "GET", &uri).await;
        assert_eq!(
            retained.0,
            409,
            "{path}: {}",
            String::from_utf8_lossy(&retained.2)
        );
        let value: Value = serde_json::from_slice(&retained.2).unwrap();
        assert_error_envelope(retained.0, &value, 409, code);
        assert!(
            value["error"].as_str().unwrap().contains(needle),
            "{path}: {value}"
        );
        assert!(value.get("hunks").is_none());
        assert_eq!(retained.2, standalone.2, "{path}: standalone error parity");
    }
    // Identity mismatch with another fixed service root.
    let other_root = tempfile::tempdir().unwrap();
    let (identity_service, identity_port, identity_server) = {
        let service = RetainedService::new(
            &fx.index,
            other_root.path(),
            service_options(2, 1, 1, 2, Duration::from_secs(2)),
        )
        .unwrap();
        drop(service.initialize_default(&fx.gen_a).unwrap());
        drop(service.pin_generation(&fx.gen_b).unwrap());
        let (port, handle) =
            start_router(new_diff_router(Arc::clone(&service), &fx.gen_a, &fx.gen_b).unwrap())
                .await;
        (service, port, handle)
    };
    let identity_err = assert_typed_error(
        identity_port,
        "GET",
        &diff_uri(&fx.gen_a, &fx.gen_b, TARGET),
        409,
        "file_diff_repository_identity_mismatch",
    )
    .await;
    assert!(identity_err["error"]
        .as_str()
        .unwrap()
        .contains("identity mismatch"));
    stop_router(identity_server).await;
    drop(identity_service);
    stop_router(server).await;
    stop_router(standalone_server).await;
    drop(service);

    let tmp = tempfile::tempdir().unwrap();

    // Mode-only change and symlink type change are typed unsupported changes.
    let mode_repo = tmp.path().join("mode-repo");
    let mode_index = tmp.path().join("mode-index");
    init_repo(&mode_repo);
    // Keep the worktree executable bit out of Git status on POSIX so the
    // index-only mode change can be committed directly with a clean worktree.
    git(&mode_repo, &["config", "core.filemode", "false"]);
    write_text(&mode_repo, MODE, "echo mode\n");
    let _mode_a = commit_all(&mode_repo, "A mode");
    let mode_gen_a = build_generation(&mode_repo, &mode_index);
    git(&mode_repo, &["update-index", "--chmod=+x", MODE]);
    git(&mode_repo, &["commit", "-q", "-m", "B mode executable"]);
    let _mode_b = git(&mode_repo, &["rev-parse", "HEAD"]);
    let mode_gen_b = build_generation(&mode_repo, &mode_index);
    let (mode_service, mode_port, mode_server) = start_pair_service(
        &mode_repo,
        &mode_index,
        &mode_gen_a,
        &mode_gen_b,
        &mode_repo,
    )
    .await;
    let mode_err = assert_typed_error(
        mode_port,
        "GET",
        &diff_uri(&mode_gen_a, &mode_gen_b, MODE),
        409,
        "file_diff_unsupported_change",
    )
    .await;
    assert!(
        mode_err["error"]
            .as_str()
            .unwrap()
            .to_ascii_lowercase()
            .contains("mode")
            || mode_err["error"].as_str().unwrap().contains("change"),
        "{mode_err}"
    );
    stop_router(mode_server).await;
    drop(mode_service);

    #[cfg(unix)]
    {
        let sym_repo = tmp.path().join("sym-repo");
        let sym_index = tmp.path().join("sym-index");
        init_repo(&sym_repo);
        write_text(&sym_repo, SYMLINK, "plain old file\n");
        let _sym_a = commit_all(&sym_repo, "A regular file");
        let sym_gen_a = build_generation(&sym_repo, &sym_index);
        fs::remove_file(sym_repo.join(SYMLINK)).unwrap();
        std::os::unix::fs::symlink("symtarget.txt", sym_repo.join(SYMLINK)).unwrap();
        write_text(&sym_repo, "symtarget.txt", "link target\n");
        let _sym_b = commit_all(&sym_repo, "B symlink");
        let sym_gen_b = build_generation(&sym_repo, &sym_index);
        let (sym_service, sym_port, sym_server) =
            start_pair_service(&sym_repo, &sym_index, &sym_gen_a, &sym_gen_b, &sym_repo).await;
        assert_typed_error(
            sym_port,
            "GET",
            &diff_uri(&sym_gen_a, &sym_gen_b, SYMLINK),
            409,
            "file_diff_unsupported_change",
        )
        .await;
        stop_router(sym_server).await;
        drop(sym_service);
    }
    #[cfg(not(unix))]
    {
        // Windows local filesystem cannot create POSIX symlinks without
        // privileges; real symlink unsupported-change coverage runs on Linux
        // CI (reviewer Linux suite). Mode/add/delete/binary remain local.
        let _ = SYMLINK;
    }

    // Dirty generation, legacy manifest (missing source_revision), non-Git
    // directory snapshot and missing blob object mappings.
    let dirty_repo = tmp.path().join("dirty-repo");
    let dirty_index = tmp.path().join("dirty-index");
    init_repo(&dirty_repo);
    write_text(&dirty_repo, "src/p.c", "one\ntwo\n");
    let _dirty_a = commit_all(&dirty_repo, "clean A");
    let dirty_gen_a = build_generation(&dirty_repo, &dirty_index);
    write_text(&dirty_repo, "src/p.c", "dirty worktree\n");
    let dirty_gen_b = build_generation(&dirty_repo, &dirty_index);
    let manifest_b = read_manifest(&dirty_index, &dirty_gen_b);
    assert_eq!(manifest_b["source_revision"]["status"], "dirty");
    let (dirty_service, dirty_port, dirty_server) = start_pair_service(
        &dirty_repo,
        &dirty_index,
        &dirty_gen_a,
        &dirty_gen_b,
        &dirty_repo,
    )
    .await;
    assert_typed_error(
        dirty_port,
        "GET",
        &diff_uri(&dirty_gen_a, &dirty_gen_b, "src/p.c"),
        409,
        "snapshot_revision_unavailable",
    )
    .await;
    stop_router(dirty_server).await;
    drop(dirty_service);

    let legacy_repo = tmp.path().join("legacy-repo");
    let legacy_index = tmp.path().join("legacy-index");
    init_repo(&legacy_repo);
    write_text(&legacy_repo, "src/p.c", "one\ntwo\n");
    let _legacy_commit = commit_all(&legacy_repo, "legacy");
    let legacy_gen = build_generation(&legacy_repo, &legacy_index);
    let manifest_path = legacy_index
        .join("generations")
        .join(&legacy_gen)
        .join("manifest.json");
    let mut legacy_manifest: Value =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    legacy_manifest
        .as_object_mut()
        .unwrap()
        .remove("source_revision");
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&legacy_manifest).unwrap(),
    )
    .unwrap();
    let (legacy_service, legacy_port, legacy_server) = start_pair_service(
        &legacy_repo,
        &legacy_index,
        &legacy_gen,
        &legacy_gen,
        &legacy_repo,
    )
    .await;
    assert_typed_error(
        legacy_port,
        "GET",
        &diff_uri(&legacy_gen, &legacy_gen, "src/p.c"),
        409,
        "snapshot_revision_unavailable",
    )
    .await;
    stop_router(legacy_server).await;
    drop(legacy_service);

    let plain = tmp.path().join("plain");
    let plain_index = tmp.path().join("plain-index");
    write_text(&plain, "src/p.c", "one\ntwo\n");
    let plain_gen = build_generation(&plain, &plain_index);
    let plain_manifest = read_manifest(&plain_index, &plain_gen);
    assert_eq!(plain_manifest["source_revision"]["kind"], "directory");
    let (plain_service, plain_port, plain_server) =
        start_pair_service(&plain, &plain_index, &plain_gen, &plain_gen, &plain).await;
    assert_typed_error(
        plain_port,
        "GET",
        &diff_uri(&plain_gen, &plain_gen, "src/p.c"),
        409,
        "snapshot_revision_unavailable",
    )
    .await;
    stop_router(plain_server).await;
    drop(plain_service);

    let missing_repo = tmp.path().join("missing-repo");
    let missing_index = tmp.path().join("missing-index");
    init_repo(&missing_repo);
    write_text(&missing_repo, "src/m.c", "one\n");
    let missing_a = commit_all(&missing_repo, "A");
    let missing_gen_a = build_generation(&missing_repo, &missing_index);
    write_text(&missing_repo, "src/m.c", "two\n");
    let _missing_b = commit_all(&missing_repo, "B");
    let missing_gen_b = build_generation(&missing_repo, &missing_index);
    let blob_oid = git(
        &missing_repo,
        &["rev-parse", &format!("{missing_a}:src/m.c")],
    );
    let object_path = missing_repo
        .join(".git")
        .join("objects")
        .join(&blob_oid[..2])
        .join(&blob_oid[2..]);
    fs::remove_file(&object_path).unwrap();
    let (missing_service, missing_port, missing_server) = start_pair_service(
        &missing_repo,
        &missing_index,
        &missing_gen_a,
        &missing_gen_b,
        &missing_repo,
    )
    .await;
    let before_missing = tree_snapshot(&missing_repo);
    assert_typed_error(
        missing_port,
        "GET",
        &diff_uri(&missing_gen_a, &missing_gen_b, "src/m.c"),
        409,
        "history_object_missing",
    )
    .await;
    assert_eq!(tree_snapshot(&missing_repo), before_missing);
    stop_router(missing_server).await;
    drop(missing_service);

    // Effective-diff configuration rejected typed and restored cleanly.
    let cfg_repo = tmp.path().join("cfg-repo");
    let cfg_index = tmp.path().join("cfg-index");
    let (cfg_gen_a, cfg_gen_b, _, _) = build_two_versions(
        &cfg_repo,
        &cfg_index,
        "src/a.c",
        b"one\ntwo\n",
        b"one\ntwo B\n",
    );
    let (cfg_service, cfg_port, cfg_server) =
        start_pair_service(&cfg_repo, &cfg_index, &cfg_gen_a, &cfg_gen_b, &cfg_repo).await;
    git(&cfg_repo, &["config", "diff.context", "0"]);
    let err = assert_typed_error(
        cfg_port,
        "GET",
        &diff_uri(&cfg_gen_a, &cfg_gen_b, "src/a.c"),
        409,
        "history_repository_unsupported",
    )
    .await;
    assert!(err["error"].as_str().unwrap().contains("diff.context"));
    git(&cfg_repo, &["config", "--unset", "diff.context"]);
    git(&cfg_repo, &["config", "core.autocrlf", "true"]);
    let err = assert_typed_error(
        cfg_port,
        "GET",
        &diff_uri(&cfg_gen_a, &cfg_gen_b, "src/a.c"),
        409,
        "history_repository_unsupported",
    )
    .await;
    assert!(err["error"].as_str().unwrap().contains("core.autocrlf"));
    git(&cfg_repo, &["config", "core.autocrlf", "false"]);
    let fixed_url = diff_uri(&cfg_gen_a, &cfg_gen_b, "src/a.c");
    let (ok_status, _ok_headers, ok_payload, ok_body) =
        http_json(cfg_port, "GET", &fixed_url).await;
    assert_eq!(ok_status, 200, "{ok_payload}");
    assert_eq!(ok_payload["complete"], true);
    // Move CURRENT/live HEAD to C and dirty the worktree after a fixed-pair
    // request: the configured A->B response remains byte-identical.
    write_text(&cfg_repo, "src/a.c", "one\ntwo C\n");
    write_text(&cfg_repo, "src/c_only.c", "C only\n");
    let _cfg_commit_c = commit_all(&cfg_repo, "C moved CURRENT");
    let _cfg_gen_c = build_generation(&cfg_repo, &cfg_index);
    write_text(&cfg_repo, "src/a.c", "DIRTY AFTER C MUST NOT APPEAR\n");
    write_text(&cfg_repo, "untracked.txt", "dirty\n");
    let (after_status, _after_headers, after_payload, after_body) =
        http_json(cfg_port, "GET", &fixed_url).await;
    assert_eq!(after_status, 200, "{after_payload}");
    assert_eq!(after_payload, ok_payload);
    assert_eq!(after_body, ok_body);
    stop_router(cfg_server).await;
    drop(cfg_service);

    // Shallow repository: both differing-blob and same_blob diffs are real
    // partial 200s with shallow_repository reason (never fake complete).
    let shallow_repo = tmp.path().join("shallow-repo");
    let shallow_index = tmp.path().join("shallow-index");
    init_repo(&shallow_repo);
    write_text(&shallow_repo, "src/s.c", "one\ntwo\nthree\n");
    write_text(&shallow_repo, "src/same.txt", "same across shallow\n");
    let _shallow_a = commit_all(&shallow_repo, "A shallow");
    let shallow_gen_a = build_generation(&shallow_repo, &shallow_index);
    write_text(&shallow_repo, "src/s.c", "one\ntwo B\nthree\n");
    let _shallow_b = commit_all(&shallow_repo, "B shallow");
    write_text(&shallow_repo, "src/other.c", "other\n");
    let shallow_head = commit_all(&shallow_repo, "C shallow head");
    let shallow_gen_b = build_generation(&shallow_repo, &shallow_index);
    assert_eq!(
        read_manifest(&shallow_index, &shallow_gen_b)["source_revision"]["commit"],
        shallow_head.as_str()
    );
    fs::write(
        shallow_repo.join(".git").join("shallow"),
        format!("{shallow_head}\n"),
    )
    .unwrap();
    assert_eq!(
        git(&shallow_repo, &["rev-parse", "--is-shallow-repository"]),
        "true"
    );
    let shallow_manifest_a = read_manifest(&shallow_index, &shallow_gen_a);
    let shallow_manifest_b = read_manifest(&shallow_index, &shallow_gen_b);
    let (shallow_service, shallow_port, shallow_server) = start_pair_service(
        &shallow_repo,
        &shallow_index,
        &shallow_gen_a,
        &shallow_gen_b,
        &shallow_repo,
    )
    .await;
    let (status, _headers, diff_body, _) = http_json(
        shallow_port,
        "GET",
        &diff_uri(&shallow_gen_a, &shallow_gen_b, "src/s.c"),
    )
    .await;
    assert_eq!(status, 200, "{diff_body}");
    assert_matches_library_diff(
        &diff_body,
        &shallow_gen_a,
        &shallow_gen_b,
        &shallow_repo,
        &shallow_manifest_a,
        &shallow_manifest_b,
        "src/s.c",
    );
    assert_eq!(diff_body["shallow"], true);
    assert_eq!(diff_body["complete"], false);
    assert_eq!(diff_body["truncated"], false);
    assert_eq!(
        diff_body["incomplete_reasons"],
        json!(["shallow_repository"])
    );
    assert!(!diff_body["hunks"].as_array().unwrap().is_empty());
    let (status, _headers, same_body, _) = http_json(
        shallow_port,
        "GET",
        &diff_uri(&shallow_gen_a, &shallow_gen_b, "src/same.txt"),
    )
    .await;
    assert_eq!(status, 200, "{same_body}");
    assert_eq!(same_body["same_blob"], true);
    assert_eq!(same_body["shallow"], true);
    assert_eq!(same_body["complete"], false);
    assert_eq!(same_body["truncated"], false);
    assert_eq!(same_body["hunks"], json!([]));
    assert_eq!(
        same_body["incomplete_reasons"],
        json!(["shallow_repository"])
    );
    stop_router(shallow_server).await;
    drop(shallow_service);

    // Fixed line cap (2000) and output byte cap (262144) partials.
    let line_repo = tmp.path().join("line-repo");
    let line_index = tmp.path().join("line-index");
    init_repo(&line_repo);
    let mut line_a = String::new();
    for group in 0..1100 {
        for ctx in 0..7 {
            line_a.push_str(&format!("ctx {group} {ctx}\n"));
        }
        line_a.push_str(&format!("old {group}\n"));
    }
    write_text(&line_repo, "src/lines.txt", &line_a);
    let _line_a_commit = commit_all(&line_repo, "A lines");
    let line_gen_a = build_generation(&line_repo, &line_index);
    let mut line_b = String::new();
    for group in 0..1100 {
        for ctx in 0..7 {
            line_b.push_str(&format!("ctx {group} {ctx}\n"));
        }
        line_b.push_str(&format!("new {group}\n"));
    }
    write_text(&line_repo, "src/lines.txt", &line_b);
    let _line_b_commit = commit_all(&line_repo, "B lines");
    let line_gen_b = build_generation(&line_repo, &line_index);
    let line_manifest_a = read_manifest(&line_index, &line_gen_a);
    let line_manifest_b = read_manifest(&line_index, &line_gen_b);
    let (line_service, line_port, line_server) = start_pair_service(
        &line_repo,
        &line_index,
        &line_gen_a,
        &line_gen_b,
        &line_repo,
    )
    .await;
    let (line_standalone_port, line_standalone_server) =
        start_standalone_file_diff_http(&line_index, &line_gen_a, &line_gen_b, &line_repo).await;
    let line_uri = diff_uri(&line_gen_a, &line_gen_b, "src/lines.txt");
    let (status, line_headers, line_body, line_raw) = http_json(line_port, "GET", &line_uri).await;
    assert_eq!(status, 200, "{line_body}");
    assert_matches_library_diff(
        &line_body,
        &line_gen_a,
        &line_gen_b,
        &line_repo,
        &line_manifest_a,
        &line_manifest_b,
        "src/lines.txt",
    );
    assert_eq!(line_body["complete"], false);
    assert_eq!(line_body["truncated"], true);
    assert_eq!(line_body["shallow"], false);
    assert_eq!(
        line_body["incomplete_reasons"],
        json!(["line_limit_reached"])
    );
    assert_eq!(line_body["max_lines"], 2_000);
    assert!(line_body["line_count"].as_u64().unwrap() <= 2_000);
    assert!(!line_body["hunks"].as_array().unwrap().is_empty());
    assert!(line_body.get("next_cursor").is_none());
    let (line_standalone_status, line_standalone_headers, line_standalone_body) =
        http_raw(line_standalone_port, "GET", &line_uri).await;
    assert_eq!(line_standalone_status, 200);
    assert_eq!(line_standalone_body, line_raw, "line cap standalone bytes");
    assert_eq!(
        header_value(&line_standalone_headers, "content-type"),
        header_value(&line_headers, "content-type")
    );
    assert_eq!(
        header_value(&line_standalone_headers, "content-length"),
        header_value(&line_headers, "content-length")
    );
    stop_router(line_server).await;
    stop_router(line_standalone_server).await;
    drop(line_service);

    let byte_repo = tmp.path().join("byte-repo");
    let byte_index = tmp.path().join("byte-index");
    init_repo(&byte_repo);
    let long_old = "o".repeat(700);
    let long_new = "n".repeat(700);
    let mut byte_a = String::new();
    for group in 0..200 {
        for ctx in 0..7 {
            byte_a.push_str(&format!("ctx {group} {ctx}\n"));
        }
        byte_a.push_str(&format!("old {group} {long_old}\n"));
    }
    write_text(&byte_repo, "src/bytes.txt", &byte_a);
    let _byte_a_commit = commit_all(&byte_repo, "A bytes");
    let byte_gen_a = build_generation(&byte_repo, &byte_index);
    let mut byte_b = String::new();
    for group in 0..200 {
        for ctx in 0..7 {
            byte_b.push_str(&format!("ctx {group} {ctx}\n"));
        }
        byte_b.push_str(&format!("new {group} {long_new}\n"));
    }
    write_text(&byte_repo, "src/bytes.txt", &byte_b);
    let _byte_b_commit = commit_all(&byte_repo, "B bytes");
    let byte_gen_b = build_generation(&byte_repo, &byte_index);
    let byte_manifest_a = read_manifest(&byte_index, &byte_gen_a);
    let byte_manifest_b = read_manifest(&byte_index, &byte_gen_b);
    let (byte_service, byte_port, byte_server) = start_pair_service(
        &byte_repo,
        &byte_index,
        &byte_gen_a,
        &byte_gen_b,
        &byte_repo,
    )
    .await;
    let (byte_standalone_port, byte_standalone_server) =
        start_standalone_file_diff_http(&byte_index, &byte_gen_a, &byte_gen_b, &byte_repo).await;
    let byte_uri = diff_uri(&byte_gen_a, &byte_gen_b, "src/bytes.txt");
    let (status, byte_headers, byte_body, byte_raw) = http_json(byte_port, "GET", &byte_uri).await;
    assert_eq!(status, 200, "{byte_body}");
    assert_matches_library_diff(
        &byte_body,
        &byte_gen_a,
        &byte_gen_b,
        &byte_repo,
        &byte_manifest_a,
        &byte_manifest_b,
        "src/bytes.txt",
    );
    assert_eq!(byte_body["complete"], false);
    assert_eq!(byte_body["truncated"], true);
    assert_eq!(byte_body["shallow"], false);
    assert_eq!(
        byte_body["incomplete_reasons"],
        json!(["output_byte_limit_reached"])
    );
    assert_eq!(byte_body["max_output_bytes"], 262_144);
    assert!(byte_body["output_bytes"].as_u64().unwrap() <= 262_144);
    assert!(byte_body["line_count"].as_u64().unwrap() <= 2_000);
    let (byte_standalone_status, byte_standalone_headers, byte_standalone_body) =
        http_raw(byte_standalone_port, "GET", &byte_uri).await;
    assert_eq!(byte_standalone_status, 200);
    assert_eq!(byte_standalone_body, byte_raw, "byte cap standalone bytes");
    assert_eq!(
        header_value(&byte_standalone_headers, "content-type"),
        header_value(&byte_headers, "content-type")
    );
    assert_eq!(
        header_value(&byte_standalone_headers, "content-length"),
        header_value(&byte_headers, "content-length")
    );
    stop_router(byte_server).await;
    stop_router(byte_standalone_server).await;
    drop(byte_service);

    fx.assert_readonly_unchanged();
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

async fn gate_diff_body_first_frame(
    AxumState(gate): AxumState<BodyGate>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let gate_this = request.method() == axum::http::Method::GET
        && request.uri().path() == ENDPOINT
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_file_diff_queue_rst_no_idle_old_busy_default_switch_and_cleanup() {
    let fx = FileDiffFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, 1, Duration::from_millis(500)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_b).unwrap());
    drop(service.pin_generation(&fx.gen_a).unwrap());
    let (port, server) =
        start_router(new_diff_router(Arc::clone(&service), &fx.gen_a, &fx.gen_b).unwrap()).await;
    let url = diff_uri(&fx.gen_a, &fx.gen_b, TARGET);
    let (status, _headers, expected_payload, expected_body) = {
        let (_holder, release) = start_blocking_holder(Arc::clone(&service)).await;
        // Pre-admission errors under a held worker do not queue/execute.
        let before = service.admission_stats();
        for (uri, status, code) in [
            (
                format!("{ENDPOINT}?old_snapshot_id={}", query_encode(&fx.gen_a)),
                400,
                "bad_request",
            ),
            (
                diff_uri(&fx.gen_b, &fx.gen_a, "../escape.c"),
                409,
                "snapshot_mismatch",
            ),
            (
                diff_uri(&fx.gen_b, &fx.gen_a, TARGET),
                409,
                "snapshot_mismatch",
            ),
        ] {
            assert_typed_error(port, "GET", &uri, status, code).await;
            let stats = service.admission_stats();
            assert_eq!(
                stats.queue_entries_total, before.queue_entries_total,
                "{uri}"
            );
            assert_eq!(
                stats.executions_started_total, before.executions_started_total,
                "{uri}"
            );
        }
        release.send(()).unwrap();
        // Holder defaults B; wait idle using task via short retry.
        wait_until(
            Duration::from_secs(5),
            || {
                let s = service.admission_stats();
                s.in_flight_now == 0 && s.waiting_now == 0 && s.executing_now == 0
            },
            "holder release",
        )
        .await;
        let (s, h, p, b) = http_json(port, "GET", &url).await;
        assert_eq!(s, 200, "{p}");
        (s, h, p, b)
    };
    assert_eq!(status, 200);
    assert_matches_git_oracle(
        &expected_payload,
        &fx.repo,
        &fx.commit_a,
        &fx.commit_b,
        TARGET,
    );
    assert_matches_library_diff(
        &expected_payload,
        &fx.gen_a,
        &fx.gen_b,
        &fx.repo,
        &fx.manifest_a,
        &fx.manifest_b,
        TARGET,
    );
    wait_admission_idle(&service).await;

    // Old resident checkout occupied by another operation: diff needs only
    // the new checkout and still succeeds.
    let old_prepared = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let old_checkout = old_prepared.acquire_checkout().unwrap();
    assert_eq!(old_prepared.available_connections(), 0);
    let (old_busy_status, _headers, old_busy_payload, old_busy_body) =
        tokio::time::timeout(Duration::from_secs(10), http_json(port, "GET", &url))
            .await
            .expect("old checkout must not block new-only diff execution");
    assert_eq!(old_busy_status, 200, "{old_busy_payload}");
    assert_eq!(old_busy_payload, expected_payload);
    assert_eq!(old_busy_body, expected_body);
    drop(old_checkout);
    drop(old_prepared);
    wait_admission_idle(&service).await;

    // Held new checkout -> typed 503 busy no-idle with Retry-After and zero
    // closure execution; recovery after checkout release.
    let new_prepared = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_b.clone()))
        .unwrap();
    let new_checkout = new_prepared.acquire_checkout().unwrap();
    let never_started_before = service.admission_stats().executions_never_started_total;
    let (no_idle_status, no_idle_headers, no_idle_error, _) = http_json(port, "GET", &url).await;
    assert_error_envelope(no_idle_status, &no_idle_error, 503, "busy");
    assert_eq!(header_value(&no_idle_headers, "retry-after"), Some("1"));
    assert_eq!(
        service.admission_stats().executions_never_started_total,
        never_started_before + 1
    );
    wait_admission_idle(&service).await;
    drop(new_checkout);
    drop(new_prepared);
    let (recovered_status, _h, recovered_payload, recovered_body) =
        http_json(port, "GET", &url).await;
    assert_eq!(recovered_status, 200, "{recovered_payload}");
    assert_eq!(recovered_payload, expected_payload);
    assert_eq!(recovered_body, expected_body);
    wait_admission_idle(&service).await;

    // Queue saturation/timeout with fixed pair: one queued diff waiter, next
    // request 503 busy saturated, first times out 503 busy Retry-After 1.
    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let holder_stats = service.admission_stats();
    let queued_task = {
        let url = url.clone();
        tokio::spawn(async move { http_json(port, "GET", &url).await })
    };
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "diff request queued",
    )
    .await;
    let (sat_status, sat_headers, sat_error, _) = http_json(port, "GET", &url).await;
    assert_error_envelope(sat_status, &sat_error, 503, "busy");
    assert_eq!(header_value(&sat_headers, "retry-after"), Some("1"));
    assert!(sat_error["error"].as_str().unwrap().contains("saturated"));
    let (timeout_status, timeout_headers, timeout_error, _) =
        tokio::time::timeout(Duration::from_secs(5), queued_task)
            .await
            .expect("queued diff must time out boundedly")
            .unwrap();
    assert_error_envelope(timeout_status, &timeout_error, 503, "busy");
    assert_eq!(header_value(&timeout_headers, "retry-after"), Some("1"));
    assert!(timeout_error["error"].as_str().unwrap().contains("500"));
    assert_eq!(
        service.admission_stats().executions_started_total,
        holder_stats.executions_started_total
    );
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    wait_admission_idle(&service).await;

    // Queued request captured pair A/B before default B->A switch still
    // executes captured A/B after release.
    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let queued_task = {
        let url = url.clone();
        tokio::spawn(async move { http_json(port, "GET", &url).await })
    };
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "diff request queued before default switch",
    )
    .await;
    drop(service.switch_default(&fx.gen_b, &fx.gen_a).unwrap());
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    let (switch_status, _headers, switch_payload, switch_body) =
        tokio::time::timeout(Duration::from_secs(10), queued_task)
            .await
            .expect("queued diff finishes after default switch")
            .unwrap();
    assert_eq!(switch_status, 200, "{switch_payload}");
    assert_eq!(switch_payload, expected_payload);
    assert_eq!(switch_body, expected_body);
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_a.as_str())
    );
    wait_admission_idle(&service).await;
    drop(service.switch_default(&fx.gen_a, &fx.gen_b).unwrap());

    // Queued zero-linger RST drops the waiting future and both captured
    // endpoint owners; no worker executes; non-default A becomes releasable.
    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let stats_holder = service.admission_stats();
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_zero_linger().unwrap();
    let mut client = socket
        .connect(format!("127.0.0.1:{port}").parse().unwrap())
        .await
        .unwrap();
    let request = format!(
        "GET {url} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    client.write_all(request.as_bytes()).await.unwrap();
    client.flush().await.unwrap();
    wait_until(
        Duration::from_secs(5),
        || {
            let s = service.admission_stats();
            s.waiting_now >= 1 || s.queue_cancelled_total > stats_holder.queue_cancelled_total
        },
        "queued diff RST waiting",
    )
    .await;
    drop(client);
    wait_until(
        Duration::from_secs(5),
        || {
            let s = service.admission_stats();
            s.waiting_now == 0 && s.queue_cancelled_total > stats_holder.queue_cancelled_total
        },
        "queued diff RST cancellation cleanup",
    )
    .await;
    assert_eq!(
        service.admission_stats().executions_started_total,
        stats_holder.executions_started_total
    );
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    wait_admission_idle(&service).await;
    assert!(service.release_resident(&fx.gen_a).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    drop(service.pin_generation(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    assert!(service.release_resident(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);

    stop_router(server).await;
    drop(service);
    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_file_diff_body_gate_holds_both_owners_head_flip_and_cleanup() {
    let fx = FileDiffFixture::new();
    let url = diff_uri(&fx.gen_a, &fx.gen_b, TARGET);
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let gate = BodyGate::new();
    let app = new_diff_router(Arc::clone(&service), &fx.gen_a, &fx.gen_b)
        .unwrap()
        .layer(axum::middleware::from_fn_with_state(
            gate.clone(),
            gate_diff_body_first_frame,
        ));
    let (port, server) = start_router(app).await;
    let (normal_status, normal_headers, normal_payload, normal_body) =
        http_json(port, "GET", &url).await;
    assert_eq!(normal_status, 200, "{normal_payload}");
    assert_eq!(
        header_value(&normal_headers, "content-type"),
        Some("application/json")
    );

    let mut held_client = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let held_request = format!(
        "GET {url} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nx-test-body-gate: 1\r\nConnection: close\r\n\r\n"
    );
    held_client
        .write_all(held_request.as_bytes())
        .await
        .unwrap();
    held_client.flush().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
        .await
        .expect("gated diff response must produce first body frame");
    let stats = service.admission_stats();
    assert_eq!(stats.in_flight_now, 0);
    assert_eq!(stats.executing_now, 0);
    assert_eq!(stats.available_permits, service.max_concurrent_requests());

    // Both #238 endpoint owners stay in the response body after worker exit
    // and JSON serialization; flip default and prove each non-default side is
    // still referenced.
    drop(service.switch_default(&fx.gen_a, &fx.gen_b).unwrap());
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(service.switch_default(&fx.gen_b, &fx.gen_a).unwrap());
    assert!(matches!(
        service.release_resident(&fx.gen_b).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    assert!(matches!(
        service.pin_generation(&fx.gen_c).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));
    // Single-generation B read still works while response holds both owners.
    let (b_file_status, _b_headers, b_file_payload, _) = http_json(
        port,
        "GET",
        &format!(
            "/api/v1/file?snapshot_id={}&path=src%2Fother.txt",
            query_encode(&fx.gen_b)
        ),
    )
    .await;
    assert_eq!(b_file_status, 200, "{b_file_payload}");
    assert_eq!(b_file_payload["snapshot_id"], fx.gen_b);

    // HEAD GET-fallback executes real handler and returns empty body with
    // same content-type/length.
    let exec_before_head = service.admission_stats().executions_started_total;
    let (head_status, head_headers, head_body) = http_raw(port, "HEAD", &url).await;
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
        exec_before_head + 1
    );
    assert!(matches!(
        service.release_resident(&fx.gen_b).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));

    gate.resume.notify_one();
    let mut held_raw = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(15),
        held_client.read_to_end(&mut held_raw),
    )
    .await
    .expect("draining gated diff response must complete")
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
        || matches!(service.release_resident(&fx.gen_b), Ok(true)),
        "B release after gated diff body drain",
    )
    .await;
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 0);
    drop(service.pin_generation(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    assert!(service.release_resident(&fx.gen_c).unwrap());
    wait_admission_idle(&service).await;
    stop_router(server).await;
    drop(service);

    // Direct Router unpolled Response drop keeps both owners until drop.
    let direct_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(direct_service.initialize_default(&fx.gen_a).unwrap());
    drop(direct_service.pin_generation(&fx.gen_b).unwrap());
    drop(direct_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap());
    let direct_app = new_diff_router_with_deadline(
        Arc::clone(&direct_service),
        &fx.gen_a,
        &fx.gen_b,
        Duration::from_secs(5),
    )
    .unwrap();
    let held_direct = direct_app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(&url)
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
        "A release after dropping direct unpolled diff Response",
    )
    .await;
    drop(direct_app);
    drop(direct_service.pin_generation(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    assert!(direct_service.release_resident(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    drop(direct_service);

    // Zero-linger client RST at body gate releases both owners only after RST.
    let rst_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(rst_service.initialize_default(&fx.gen_a).unwrap());
    drop(rst_service.pin_generation(&fx.gen_b).unwrap());
    let rst_gate = BodyGate::new();
    let rst_app = new_diff_router(Arc::clone(&rst_service), &fx.gen_a, &fx.gen_b)
        .unwrap()
        .layer(axum::middleware::from_fn_with_state(
            rst_gate.clone(),
            gate_diff_body_first_frame,
        ));
    let (rst_port, rst_server) = start_router(rst_app).await;
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_zero_linger().unwrap();
    let mut rst_client = socket
        .connect(format!("127.0.0.1:{rst_port}").parse().unwrap())
        .await
        .unwrap();
    let rst_request = format!(
        "GET {url} HTTP/1.1\r\nHost: 127.0.0.1:{rst_port}\r\nAccept: application/json\r\nx-test-body-gate: 1\r\nConnection: close\r\n\r\n"
    );
    rst_client.write_all(rst_request.as_bytes()).await.unwrap();
    rst_client.flush().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), rst_gate.entered.notified())
        .await
        .expect("RST gated diff response must produce first frame");
    drop(rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap());
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after RST at diff body gate",
    )
    .await;
    drop(rst_service.pin_generation(&fx.gen_c).unwrap());
    assert!(rst_service.release_resident(&fx.gen_c).unwrap());
    wait_admission_idle(&rst_service).await;
    stop_router(rst_server).await;
    drop(rst_service);

    // Error cleanup: library path/change errors release both endpoint owners
    // and admission, so non-default resident becomes releasable and C loads.
    let error_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(error_service.initialize_default(&fx.gen_a).unwrap());
    drop(error_service.pin_generation(&fx.gen_b).unwrap());
    let (error_port, error_server) =
        start_router(new_diff_router(Arc::clone(&error_service), &fx.gen_a, &fx.gen_b).unwrap())
            .await;
    assert_typed_error(
        error_port,
        "GET",
        &diff_uri(&fx.gen_a, &fx.gen_b, "../escape.c"),
        400,
        "bad_request",
    )
    .await;
    assert_typed_error(
        error_port,
        "GET",
        &diff_uri(&fx.gen_a, &fx.gen_b, ADDED),
        409,
        "file_diff_unsupported_change",
    )
    .await;
    wait_admission_idle(&error_service).await;
    assert!(error_service.release_resident(&fx.gen_b).unwrap());
    drop(error_service.pin_generation(&fx.gen_c).unwrap());
    assert!(error_service.release_resident(&fx.gen_c).unwrap());
    stop_router(error_server).await;
    drop(error_service);

    fx.assert_readonly_unchanged();
}
