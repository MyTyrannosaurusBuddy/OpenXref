//! Retained opt-in fixed-generation HTTP tests for `GET /api/v1/symbols/name-qualified` (#232).
//!
//! Explicit 22-route retained constructor over real clean Git A/B/C fixed
//! generations (real C/C++/Java/Python tree-sitter symbols plus a real imported
//! SCIP document) and explicitly distinguished injected SQLite metadata;
//! independent raw SQLite qualified exact-name/4096-budget/K+1 oracle; same-
//! generation enabled standalone HTTP byte parity including repeatable work;
//! all four outcomes complete/truncated/budget_exhausted/missing_qualification_
//! metadata and 4095/4096/4097 same-name cursor boundary plus unrelated names;
//! strict four-parameter query and raw-pin semantics; old 36 constructor route
//! sets and new 22-route exact set; disabled default serve/capabilities
//! unchanged; real TCP queue/timeout/queued RST/no-idle; deterministic body-
//! gate/HEAD/direct-drop/RST ownership release and sanitized storage 500.

use std::collections::{BTreeMap, BTreeSet};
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
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;
use tower::ServiceExt;

use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};
use xref_index::search::{
    Searcher, SearcherPool, SymbolQualifiedOutcome, SymbolQualifiedTopKPage,
    DEFAULT_SYMBOL_QUALIFIED_LIMIT, MAX_SYMBOL_QUALIFIED_BYTES, MAX_SYMBOL_QUALIFIED_LIMIT,
    MAX_SYMBOL_QUALIFIED_SCAN_ROWS,
};
use xref_index::store::Store;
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

const ENDPOINT: &str = "/api/v1/symbols/name-qualified";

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
        &["config", "user.email", "retained-qualified@example.com"],
    );
    git(root, &["config", "user.name", "Retained Basename Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    // Keep NFC/NFD literal path fixtures byte-faithful on macOS runners too.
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

fn build_generation(root: &Path, index: &Path, expected_commit: &str) -> String {
    assert!(
        git(root, &["status", "--porcelain"]).is_empty(),
        "fixture generation must be built from a clean commit"
    );
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    let generation = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let manifest: Value = serde_json::from_slice(
        &fs::read(
            index
                .join("generations")
                .join(&generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(manifest["source_revision"]["commit"], expected_commit);
    generation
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
            if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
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

fn new_qualified_router(service: Arc<RetainedService>) -> axum::Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_router(service)
}

fn new_qualified_router_with_deadline(
    service: Arc<RetainedService>,
    deadline: Duration,
) -> axum::Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_router_with_deadline(service, deadline)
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

async fn start_default_http(
    index: &Path,
    generation: &str,
    enabled: bool,
) -> (u16, tokio::task::JoinHandle<()>) {
    let pool = SearcherPool::open_generation(index, generation, 2).unwrap();
    let app = xref_server::router_with_workers_and_symbol_name_qualified(
        pool,
        None,
        2,
        Vec::new(),
        None,
        enabled,
    );
    start_router(app).await
}

async fn start_default_http_substring(
    index: &Path,
    generation: &str,
    enabled: bool,
) -> (u16, tokio::task::JoinHandle<()>) {
    let pool = SearcherPool::open_generation(index, generation, 2).unwrap();
    let app = xref_server::router_with_workers_and_symbol_name_substring(
        pool,
        None,
        2,
        Vec::new(),
        None,
        enabled,
    );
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
async fn parity_raw(
    port: u16,
    default_port: u16,
    method: &str,
    target: &str,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let (status, headers, body) = http_raw(port, method, target).await;
    let (default_status, default_headers, default_body) =
        http_raw(default_port, method, target).await;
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
    (status, headers, body)
}

async fn parity_get(port: u16, default_port: u16, target: &str) -> (u16, Value, Vec<u8>) {
    let (status, _headers, body) = parity_raw(port, default_port, "GET", target).await;
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    };
    (status, value, body)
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

/// Same-generation typed-error parity: retained and default must agree on
/// status code and typed envelope (`error`/`code`/`retryable`), while the
/// pre-admission retained selector's human-readable `error` wording may
/// differ from the default handler's mismatch wording.
async fn parity_typed_error(
    port: u16,
    default_port: u16,
    target: &str,
    expected_status: u16,
    expected_code: &str,
) -> Value {
    let (status, _headers, body, _raw) = http_json(port, "GET", target).await;
    assert_error_envelope(status, &body, expected_status, expected_code);
    let (default_status, _default_headers, default_body, _raw) =
        http_json(default_port, "GET", target).await;
    assert_error_envelope(
        default_status,
        &default_body,
        expected_status,
        expected_code,
    );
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

async fn gate_qualified_body_first_frame(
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

fn long_q_ascii(byte: u8) -> String {
    (byte as char)
        .to_string()
        .repeat(MAX_SYMBOL_QUALIFIED_BYTES)
}
fn long_q_cjk_4096() -> String {
    format!("{}\u{0061}", "\u{4e2d}".repeat(1365))
}
fn long_q_cjk_4098() -> String {
    "\u{4e2d}".repeat(1366)
}

fn qualified_url(
    snapshot_id: Option<&str>,
    container: Option<&str>,
    name: Option<&str>,
    limit: Option<&str>,
    extra: &str,
) -> String {
    let mut params: Vec<String> = Vec::new();
    if let Some(snapshot_id) = snapshot_id {
        params.push(format!("snapshot_id={}", query_encode(snapshot_id)));
    }
    if let Some(container) = container {
        params.push(format!("container={}", query_encode(container)));
    }
    if let Some(name) = name {
        params.push(format!("name={}", query_encode(name)));
    }
    if let Some(limit) = limit {
        params.push(format!("limit={limit}"));
    }
    let mut url = if params.is_empty() {
        ENDPOINT.to_string()
    } else {
        format!("{ENDPOINT}?{}", params.join("&"))
    };
    url.push_str(extra);
    url
}

fn relationships_url(snapshot_id: &str, symbol_id: i64) -> String {
    format!(
        "/api/v1/relationships?snapshot_id={}&symbol_id={symbol_id}&direction=outgoing",
        query_encode(snapshot_id)
    )
}

fn no_deadline_route_urls(
    generation: &str,
    symbol_id: i64,
    name_qualified_url: &str,
    name_substring_url: &str,
    name_prefix_url: &str,
    location_url: &str,
) -> Vec<(&'static str, String)> {
    let pin = query_encode(generation);
    vec![
        ("files", format!("/api/v1/files?path=src&snapshot_id={pin}")),
        (
            "symbols",
            format!("/api/v1/symbols?name=shared_qualified&snapshot_id={pin}"),
        ),
        (
            "tree",
            format!("/api/v1/tree?path=src&depth=1&snapshot_id={pin}"),
        ),
        (
            "include",
            format!(
                "/api/v1/include?path={}&line=0&target=decl.h&quoted=true&snapshot_id={pin}",
                query_encode("src/c_scope.c")
            ),
        ),
        (
            "file_symbols",
            format!(
                "/api/v1/file/symbols?path={}&snapshot_id={pin}",
                query_encode("src/c_scope.c")
            ),
        ),
        (
            "xref_spans",
            format!(
                "/api/v1/xref/spans?path={}&snapshot_id={pin}",
                query_encode("src/c_scope.c")
            ),
        ),
        ("relationships", relationships_url(generation, symbol_id)),
        (
            "tree_descendants",
            format!("/api/v1/tree/descendants?snapshot_id={pin}&directory=src"),
        ),
        (
            "file_find",
            format!(
                "/api/v1/file/find?snapshot_id={pin}&path={}&needle=return",
                query_encode("src/c_scope.c")
            ),
        ),
        (
            "files_prefix",
            format!("/api/v1/files/prefix?snapshot_id={pin}&prefix=src/"),
        ),
        (
            "files_basename",
            format!("/api/v1/files/basename?snapshot_id={pin}&basename=c_scope.c"),
        ),
        (
            "files_basename_prefix",
            format!("/api/v1/files/basename-prefix?snapshot_id={pin}&prefix=c_sc"),
        ),
        ("symbols_name_prefix", name_prefix_url.to_string()),
        ("symbols_location", location_url.to_string()),
        ("symbols_name_substring", name_substring_url.to_string()),
        ("symbols_name_qualified", name_qualified_url.to_string()),
    ]
}

async fn expect_queued_rst(service: &Arc<RetainedService>, port: u16, a_url: &str, b_url: &str) {
    let (holder, release_holder) = start_blocking_holder(Arc::clone(service)).await;
    let stats_holder = service.admission_stats();
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_zero_linger().unwrap();
    let mut client = socket
        .connect(format!("127.0.0.1:{port}").parse().unwrap())
        .await
        .unwrap();
    let rst_request = format!(
        "GET {a_url} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    client.write_all(rst_request.as_bytes()).await.unwrap();
    client.flush().await.unwrap();
    wait_until(
        Duration::from_secs(5),
        || {
            let stats = service.admission_stats();
            stats.waiting_now >= 1
                || stats.queue_cancelled_total > stats_holder.queue_cancelled_total
        },
        "queued name-qualified RST request waiting",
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
                && stats.queue_cancelled_total > stats_holder.queue_cancelled_total
        },
        "queued name-qualified RST cancellation cleanup",
    )
    .await;
    assert_eq!(
        service.admission_stats().executions_started_total,
        stats_holder.executions_started_total
    );
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    wait_admission_idle(service).await;
    let (status, _headers, b_payload, _) = http_json(port, "GET", b_url).await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(
        b_payload["snapshot_id"],
        service.registry_status().default_generation.unwrap()
    );
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OracleEntry {
    symbol_id: i64,
    name: String,
    scheme: String,
    kind: String,
    lang: String,
    container: Option<String>,
}

struct OraclePage {
    snapshot_id: String,
    container: String,
    name: String,
    limit: usize,
    entries: Vec<OracleEntry>,
    outcome: &'static str,
    scanned_rows: usize,
    matches_seen: usize,
    unqualified_container_rows: usize,
    truncated: bool,
    budget_exhausted: bool,
    missing_metadata: bool,
}

impl OraclePage {
    fn body_with_vm_steps(&self, vm_steps: usize) -> Value {
        let entries_json: Vec<Value> = self
            .entries
            .iter()
            .map(|entry| {
                json!({
                    "symbol_id": entry.symbol_id,
                    "name": &entry.name,
                    "scheme": &entry.scheme,
                    "kind": &entry.kind,
                    "lang": &entry.lang,
                    "container": &entry.container,
                })
            })
            .collect();
        json!({
            "snapshot_id": &self.snapshot_id,
            "container": &self.container,
            "name": &self.name,
            "limit": self.limit,
            "entries": entries_json,
            "outcome": self.outcome,
            "work": {
                "algorithm": "sqlite_symbols_name_index_qualified_cursor",
                "scan_budget": MAX_SYMBOL_QUALIFIED_SCAN_ROWS,
                "scanned_rows": self.scanned_rows,
                "matches_seen": self.matches_seen,
                "unqualified_container_rows": self.unqualified_container_rows,
                "entries_returned": self.entries.len(),
                "cursor_probes": 1,
                "sqlite_vm_steps": vm_steps,
            },
        })
    }
}

fn db_path(index: &Path, gen: &str) -> PathBuf {
    index.join("generations").join(gen).join("index.sqlite")
}

fn raw_sqlite_symbols(index: &Path, gen: &str) -> Vec<OracleEntry> {
    let conn =
        Connection::open_with_flags(db_path(index, gen), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut stmt = conn
        .prepare("SELECT id,name,scheme,kind,lang,container FROM symbols")
        .unwrap();
    stmt.query_map([], |row| {
        Ok(OracleEntry {
            symbol_id: row.get(0)?,
            name: row.get(1)?,
            scheme: row.get(2)?,
            kind: row.get(3)?,
            lang: row.get(4)?,
            container: row.get(5)?,
        })
    })
    .unwrap()
    .map(|row| row.unwrap())
    .collect()
}

fn oracle_page(index: &Path, gen: &str, container: &str, name: &str, limit: usize) -> OraclePage {
    let mut rows = raw_sqlite_symbols(index, gen);
    rows.retain(|row| row.name == name);
    rows.sort_by(|a, b| {
        a.name
            .as_bytes()
            .cmp(b.name.as_bytes())
            .then_with(|| a.symbol_id.cmp(&b.symbol_id))
    });
    let same_name_total = rows.len();
    let mut entries: Vec<OracleEntry> = Vec::new();
    let mut scanned_rows = 0usize;
    let mut matches_seen = 0usize;
    let mut unqualified_container_rows = 0usize;
    let mut truncated = false;
    let mut broke = false;
    for row in rows.iter().take(MAX_SYMBOL_QUALIFIED_SCAN_ROWS) {
        scanned_rows += 1;
        let stored_container = row.container.clone().unwrap_or_default();
        if stored_container == container {
            matches_seen += 1;
            if entries.len() == limit {
                truncated = true;
                broke = true;
                break;
            }
            entries.push(row.clone());
        } else if stored_container.is_empty() {
            unqualified_container_rows += 1;
        }
    }
    let budget_exhausted = !broke && same_name_total >= MAX_SYMBOL_QUALIFIED_SCAN_ROWS;
    let missing_metadata =
        !truncated && !budget_exhausted && entries.is_empty() && unqualified_container_rows > 0;
    let outcome = if truncated {
        "truncated"
    } else if budget_exhausted {
        "budget_exhausted"
    } else if missing_metadata {
        "missing_qualification_metadata"
    } else {
        "complete"
    };
    OraclePage {
        snapshot_id: gen.to_string(),
        container: container.to_string(),
        name: name.to_string(),
        limit,
        entries,
        outcome,
        scanned_rows,
        matches_seen,
        unqualified_container_rows,
        truncated,
        budget_exhausted,
        missing_metadata,
    }
}

fn outcome_str(outcome: SymbolQualifiedOutcome) -> &'static str {
    match outcome {
        SymbolQualifiedOutcome::Complete => "complete",
        SymbolQualifiedOutcome::Truncated => "truncated",
        SymbolQualifiedOutcome::BudgetExhausted => "budget_exhausted",
        SymbolQualifiedOutcome::MissingQualificationMetadata => "missing_qualification_metadata",
    }
}

fn library_page_body(page: &SymbolQualifiedTopKPage) -> Value {
    let entries: Vec<Value> = page
        .entries
        .iter()
        .map(|entry| {
            json!({
                "symbol_id": entry.symbol_id,
                "name": &entry.name,
                "scheme": &entry.scheme,
                "kind": &entry.kind,
                "lang": &entry.lang,
                "container": &entry.container,
            })
        })
        .collect();
    json!({
        "snapshot_id": &page.snapshot_id,
        "container": &page.container,
        "name": &page.name,
        "limit": page.limit,
        "entries": entries,
        "outcome": outcome_str(page.outcome),
        "work": {
            "algorithm": page.work.algorithm,
            "scan_budget": page.work.scan_budget,
            "scanned_rows": page.work.scanned_rows,
            "matches_seen": page.work.matches_seen,
            "unqualified_container_rows": page.work.unqualified_container_rows,
            "entries_returned": page.work.entries_returned,
            "cursor_probes": page.work.cursor_probes,
            "sqlite_vm_steps": page.work.sqlite_vm_steps,
        },
    })
}

fn assert_qualified_shape(
    payload: &Value,
    expected_container: &str,
    expected_name: &str,
    limit: usize,
) {
    let obj = payload
        .as_object()
        .unwrap_or_else(|| panic!("payload must be object: {payload}"));
    let expected_top: BTreeSet<&str> = [
        "snapshot_id",
        "container",
        "name",
        "limit",
        "entries",
        "outcome",
        "work",
    ]
    .into_iter()
    .collect();
    assert_eq!(
        obj.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        expected_top,
        "{payload}"
    );
    assert!(obj["snapshot_id"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(obj["container"], expected_container, "{payload}");
    assert_eq!(obj["name"], expected_name, "{payload}");
    assert_eq!(obj["limit"], limit, "{payload}");
    let outcome = obj["outcome"].as_str().unwrap();
    assert!(matches!(
        outcome,
        "complete" | "truncated" | "budget_exhausted" | "missing_qualification_metadata"
    ));
    for forbidden in [
        "truncated",
        "complete",
        "total",
        "cursor",
        "next_cursor",
        "location",
        "locations",
        "entries_count",
        "substring",
        "prefix",
        "file_id",
    ] {
        assert!(
            obj.get(forbidden).is_none(),
            "forbidden top field {forbidden} in {payload}"
        );
    }
    let entries = obj["entries"].as_array().unwrap();
    assert!(entries.len() <= limit, "{payload}");
    let entry_fields: BTreeSet<&str> = ["symbol_id", "name", "scheme", "kind", "lang", "container"]
        .into_iter()
        .collect();
    let mut previous_id: Option<i64> = None;
    for entry in entries {
        let record = entry.as_object().unwrap();
        assert_eq!(
            record.keys().map(String::as_str).collect::<BTreeSet<_>>(),
            entry_fields,
            "{entry}"
        );
        let symbol_id = entry["symbol_id"].as_i64().unwrap();
        assert_eq!(entry["name"], expected_name, "{entry}");
        assert_eq!(entry["container"], expected_container, "{entry}");
        assert!(entry["scheme"].is_string(), "{entry}");
        assert!(entry["kind"].is_string(), "{entry}");
        assert!(entry["lang"].is_string(), "{entry}");
        for forbidden in ["location", "path", "role"] {
            assert!(record.get(forbidden).is_none(), "{entry}");
        }
        if let Some(previous_id) = previous_id {
            assert!(
                previous_id < symbol_id,
                "entries not strictly symbol_id ascending: {previous_id} then {symbol_id}"
            );
        }
        previous_id = Some(symbol_id);
    }
    let work = obj["work"]
        .as_object()
        .unwrap_or_else(|| panic!("work must be object: {payload}"));
    let expected_work: BTreeSet<&str> = [
        "algorithm",
        "scan_budget",
        "scanned_rows",
        "matches_seen",
        "unqualified_container_rows",
        "entries_returned",
        "cursor_probes",
        "sqlite_vm_steps",
    ]
    .into_iter()
    .collect();
    assert_eq!(
        work.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        expected_work,
        "{payload}"
    );
    assert_eq!(
        work["algorithm"], "sqlite_symbols_name_index_qualified_cursor",
        "{payload}"
    );
    let scanned = work["scanned_rows"].as_u64().unwrap() as usize;
    let matches = work["matches_seen"].as_u64().unwrap() as usize;
    let unqualified = work["unqualified_container_rows"].as_u64().unwrap() as usize;
    let returned = work["entries_returned"].as_u64().unwrap() as usize;
    let probes = work["cursor_probes"].as_u64().unwrap();
    let vm_steps = work["sqlite_vm_steps"].as_u64().unwrap();
    assert_eq!(
        work["scan_budget"], MAX_SYMBOL_QUALIFIED_SCAN_ROWS,
        "{payload}"
    );
    assert_eq!(probes, 1, "{payload}");
    assert_eq!(returned, entries.len(), "{payload}");
    assert!(scanned <= MAX_SYMBOL_QUALIFIED_SCAN_ROWS, "{payload}");
    assert!(matches <= scanned, "{payload}");
    assert!(unqualified <= scanned, "{payload}");
    assert!(entries.len() <= matches, "{payload}");
    assert!(vm_steps >= 1, "{payload}");
    if outcome == "truncated" {
        assert_eq!(entries.len(), limit, "{payload}");
        assert!(!entries.is_empty(), "{payload}");
        assert_eq!(matches, entries.len() + 1, "{payload}");
    }
    if outcome == "missing_qualification_metadata" {
        assert!(entries.is_empty(), "{payload}");
        assert!(unqualified > 0, "{payload}");
    }
    if outcome == "complete" {
        assert!(!entries.is_empty() || unqualified == 0, "{payload}");
    }
}

fn assert_qualified_payload_matches_oracle(
    payload: &Value,
    index: &Path,
    gen: &str,
    container: &str,
    name: &str,
    limit: usize,
) -> OraclePage {
    assert_qualified_shape(payload, container, name, limit);
    let oracle = oracle_page(index, gen, container, name, limit);
    let vm_steps = payload["work"]["sqlite_vm_steps"].as_u64().unwrap() as usize;
    assert_eq!(
        payload,
        &oracle.body_with_vm_steps(vm_steps),
        "payload must match independent SQLite oracle except echo-only repeatable vm steps"
    );
    if oracle.truncated {
        assert_eq!(payload["outcome"], "truncated");
    }
    if oracle.budget_exhausted {
        assert_eq!(payload["outcome"], "budget_exhausted");
    }
    if oracle.missing_metadata {
        assert_eq!(payload["outcome"], "missing_qualification_metadata");
    }
    oracle
}

#[allow(clippy::too_many_arguments)]
async fn assert_qualified_payload_from_url(
    port: u16,
    default_port: u16,
    index: &Path,
    gen: &str,
    url: &str,
    expected_container: &str,
    expected_name: &str,
    limit: usize,
    library: Option<&Searcher>,
) -> (Value, Vec<u8>, OraclePage) {
    let (status, headers, body) = parity_raw(port, default_port, "GET", url).await;
    assert_eq!(status, 200, "{url}: {}", String::from_utf8_lossy(&body));
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json"),
        "{url}"
    );
    assert_eq!(
        header_value(&headers, "content-length").map(str::to_string),
        Some(body.len().to_string()),
        "{url}"
    );
    let payload: Value = serde_json::from_slice(&body).unwrap();
    let oracle = assert_qualified_payload_matches_oracle(
        &payload,
        index,
        gen,
        expected_container,
        expected_name,
        limit,
    );
    if let Some(searcher) = library {
        let page = searcher
            .symbol_name_qualified_top_k(gen, expected_container, expected_name, Some(limit))
            .unwrap_or_else(|error| {
                panic!("{url}: library oracle container={expected_container:?} name={expected_name:?}: {error}")
            });
        assert_eq!(
            payload,
            library_page_body(&page),
            "{url}: HTTP payload vs #118 library page (including actual work)"
        );
    }
    (payload, body, oracle)
}

#[allow(clippy::too_many_arguments)]
async fn assert_qualified_page(
    port: u16,
    default_port: u16,
    index: &Path,
    gen: &str,
    container: &str,
    name: &str,
    limit: usize,
    library: Option<&Searcher>,
) -> (Value, Vec<u8>, OraclePage) {
    let url = qualified_url(
        Some(gen),
        Some(container),
        Some(name),
        Some(&limit.to_string()),
        "",
    );
    assert_qualified_payload_from_url(
        port,
        default_port,
        index,
        gen,
        &url,
        container,
        name,
        limit,
        library,
    )
    .await
}

fn git_show_optional(root: &Path, spec: &str) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .current_dir(root)
        .args(["show", spec])
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

fn valid_ident(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn scan_c_rows(text: &str) -> BTreeSet<(String, String, Option<String>)> {
    let mut rows = BTreeSet::new();
    let mut func: Option<String> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("int ") {
            if let Some(paren) = rest.find('(') {
                let name = &rest[..paren];
                if valid_ident(name) && line.contains('{') {
                    rows.insert((name.to_string(), "function".to_string(), None));
                    if let Some(close) = rest[paren + 1..].find(')') {
                        let params = &rest[paren + 1..paren + 1 + close];
                        for param in params.split(',') {
                            let param = param.trim();
                            let param = param.strip_prefix("int ").unwrap_or(param).trim();
                            if valid_ident(param) {
                                rows.insert((
                                    param.to_string(),
                                    "variable".to_string(),
                                    Some(name.to_string()),
                                ));
                            }
                        }
                    }
                    func = Some(name.to_string());
                    continue;
                }
            }
        }
        if let Some(current) = &func {
            if let Some(rest) = line.strip_prefix("int ") {
                if let Some(eq) = rest.find('=') {
                    let name = rest[..eq].trim();
                    if valid_ident(name) {
                        rows.insert((
                            name.to_string(),
                            "variable".to_string(),
                            Some(current.clone()),
                        ));
                    }
                }
            }
            if line == "}" {
                func = None;
            }
        }
    }
    rows
}

#[allow(clippy::too_many_lines)]
fn scan_cpp_rows(text: &str) -> BTreeSet<(String, String, Option<String>)> {
    let mut rows = BTreeSet::new();
    let mut class: Option<String> = None;
    let mut namespace: Option<String> = None;
    let mut method: Option<String> = None;
    for raw in text.lines() {
        let indent = raw.len() - raw.trim_start().len();
        let line = raw.trim();
        if indent == 0 {
            method = None;
            if let Some(rest) = line.strip_prefix("class ") {
                if let Some(name) = rest.strip_suffix(" {") {
                    if valid_ident(name) {
                        rows.insert((name.to_string(), "class".to_string(), None));
                        class = Some(name.to_string());
                    }
                }
                continue;
            }
            if let Some(rest) = line.strip_prefix("namespace ") {
                if let Some(name) = rest.strip_suffix(" {") {
                    if valid_ident(name) {
                        rows.insert((name.to_string(), "namespace".to_string(), None));
                        namespace = Some(name.to_string());
                    }
                }
                continue;
            }
            if line == "};" {
                class = None;
                continue;
            }
            if line == "}" {
                if class.is_some() {
                    class = None;
                } else {
                    namespace = None;
                }
                continue;
            }
            if let Some(rest) = line.strip_prefix("int ") {
                if let Some(paren) = rest.find('(') {
                    let name = &rest[..paren];
                    if valid_ident(name) {
                        rows.insert((name.to_string(), "function".to_string(), namespace.clone()));
                        if let Some(close) = rest[paren + 1..].find(')') {
                            let params = &rest[paren + 1..paren + 1 + close];
                            for param in params.split(',') {
                                let param = param.trim();
                                let param = param.strip_prefix("int ").unwrap_or(param).trim();
                                if valid_ident(param) {
                                    rows.insert((
                                        param.to_string(),
                                        "variable".to_string(),
                                        Some(name.to_string()),
                                    ));
                                }
                            }
                        }
                    }
                }
            }
            continue;
        }
        if indent == 4 && class.is_some() {
            if line == "}" {
                method = None;
                continue;
            }
            if let Some(rest) = line.strip_prefix("int ") {
                if let Some(paren) = rest.find('(') {
                    let name = &rest[..paren];
                    if valid_ident(name) {
                        rows.insert((name.to_string(), "function".to_string(), class.clone()));
                        if let Some(close) = rest[paren + 1..].find(')') {
                            let params = &rest[paren + 1..paren + 1 + close];
                            for param in params.split(',') {
                                let param = param.trim();
                                let param = param.strip_prefix("int ").unwrap_or(param).trim();
                                if valid_ident(param) {
                                    rows.insert((
                                        param.to_string(),
                                        "variable".to_string(),
                                        Some(name.to_string()),
                                    ));
                                }
                            }
                        }
                        method = Some(name.to_string());
                    }
                }
            }
            continue;
        }
        if indent == 8 && method.is_some() {
            if let Some(rest) = line.strip_prefix("int ") {
                if let Some(eq) = rest.find('=') {
                    let name = rest[..eq].trim();
                    if valid_ident(name) {
                        rows.insert((name.to_string(), "variable".to_string(), method.clone()));
                    }
                }
            }
        }
    }
    rows
}

fn scan_java_rows(text: &str) -> BTreeSet<(String, String, Option<String>)> {
    let mut rows = BTreeSet::new();
    let mut class: Option<String> = None;
    let mut method: Option<String> = None;
    for raw in text.lines() {
        let indent = raw.len() - raw.trim_start().len();
        let line = raw.trim();
        if indent == 0 {
            method = None;
            if let Some(rest) = line.strip_prefix("class ") {
                if let Some(name) = rest.strip_suffix(" {") {
                    if valid_ident(name) {
                        rows.insert((name.to_string(), "class".to_string(), None));
                        class = Some(name.to_string());
                    }
                }
                continue;
            }
            if line == "}" {
                class = None;
                continue;
            }
            continue;
        }
        if indent == 4 {
            if line == "}" {
                method = None;
                continue;
            }
            if let Some(current_class) = &class {
                if line == format!("{current_class}() {{}}") {
                    rows.insert((
                        current_class.clone(),
                        "constructor".to_string(),
                        Some(current_class.clone()),
                    ));
                    continue;
                }
                if let Some(rest) = line.strip_prefix("int ") {
                    if let Some(semi) = rest.find(';') {
                        if !rest.contains('(') {
                            let name = rest[..semi].trim();
                            if valid_ident(name) {
                                rows.insert((
                                    name.to_string(),
                                    "field".to_string(),
                                    Some(current_class.clone()),
                                ));
                            }
                            continue;
                        }
                    }
                    if let Some(paren) = rest.find('(') {
                        let name = &rest[..paren];
                        if valid_ident(name) {
                            rows.insert((
                                name.to_string(),
                                "method".to_string(),
                                Some(current_class.clone()),
                            ));
                            if let Some(close) = rest[paren + 1..].find(')') {
                                let params = &rest[paren + 1..paren + 1 + close];
                                for param in params.split(',') {
                                    let param = param.trim();
                                    let param = param.strip_prefix("int ").unwrap_or(param).trim();
                                    if valid_ident(param) {
                                        rows.insert((
                                            param.to_string(),
                                            "variable".to_string(),
                                            Some(name.to_string()),
                                        ));
                                    }
                                }
                            }
                            method = Some(name.to_string());
                        }
                    }
                }
            }
            continue;
        }
        if indent == 8 && method.is_some() {
            if let Some(rest) = line.strip_prefix("int ") {
                if let Some(eq) = rest.find('=') {
                    let name = rest[..eq].trim();
                    if valid_ident(name) {
                        rows.insert((name.to_string(), "variable".to_string(), method.clone()));
                    }
                }
            }
        }
    }
    rows
}

fn scan_python_rows(text: &str) -> BTreeSet<(String, String, Option<String>)> {
    let mut rows = BTreeSet::new();
    let mut func: Option<String> = None;
    for raw in text.lines() {
        let indent = raw.len() - raw.trim_start().len();
        let line = raw.trim();
        if indent == 0 {
            func = None;
            if let Some(rest) = line.strip_prefix("def ") {
                if let Some(paren) = rest.find('(') {
                    let name = &rest[..paren];
                    if valid_ident(name) {
                        rows.insert((name.to_string(), "function".to_string(), None));
                        if let Some(close) = rest[paren + 1..].find(')') {
                            let params = &rest[paren + 1..paren + 1 + close];
                            for param in params.split(',') {
                                let param = param.trim();
                                if valid_ident(param) {
                                    rows.insert((
                                        param.to_string(),
                                        "variable".to_string(),
                                        Some(name.to_string()),
                                    ));
                                }
                            }
                        }
                        func = Some(name.to_string());
                    }
                }
                continue;
            }
            if let Some(eq) = line.find('=') {
                let name = line[..eq].trim();
                if valid_ident(name) {
                    rows.insert((name.to_string(), "variable".to_string(), None));
                }
            }
            continue;
        }
        if let Some(current) = &func {
            if let Some(eq) = line.find('=') {
                let name = line[..eq].trim();
                if valid_ident(name) {
                    rows.insert((
                        name.to_string(),
                        "variable".to_string(),
                        Some(current.clone()),
                    ));
                }
            }
        }
    }
    rows
}

fn raw_git_expected_rows(
    repo: &Path,
    commit: &str,
) -> BTreeSet<(String, String, String, Option<String>)> {
    let mut rows = BTreeSet::new();
    if let Some(blob) = git_show_optional(repo, &format!("{commit}:src/c_scope.c")) {
        let text = String::from_utf8_lossy(&blob);
        for (name, kind, container) in scan_c_rows(&text) {
            rows.insert(("c".to_string(), name, kind, container));
        }
    }
    if let Some(blob) = git_show_optional(repo, &format!("{commit}:src/qual_widget.cpp")) {
        let text = String::from_utf8_lossy(&blob);
        for (name, kind, container) in scan_cpp_rows(&text) {
            rows.insert(("c++".to_string(), name, kind, container));
        }
    }
    if let Some(blob) = git_show_optional(repo, &format!("{commit}:src/QualSample.java")) {
        let text = String::from_utf8_lossy(&blob);
        for (name, kind, container) in scan_java_rows(&text) {
            rows.insert(("java".to_string(), name, kind, container));
        }
    }
    if let Some(blob) = git_show_optional(repo, &format!("{commit}:src/qual_py.py")) {
        let text = String::from_utf8_lossy(&blob);
        for (name, kind, container) in scan_python_rows(&text) {
            rows.insert(("python".to_string(), name, kind, container));
        }
    }
    rows
}

fn sqlite_tree_rows(index: &Path, gen: &str) -> BTreeSet<(String, String, String, Option<String>)> {
    let conn =
        Connection::open_with_flags(db_path(index, gen), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut stmt = conn
        .prepare("SELECT lang,name,kind,container FROM symbols WHERE origin='tree-sitter'")
        .unwrap();
    stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<String>>(3)?,
        ))
    })
    .unwrap()
    .map(|row| row.unwrap())
    .collect()
}

fn build_generation_with_scip(
    tmp_root: &Path,
    repo: &Path,
    index: &Path,
    expected_commit: &str,
    tag: &str,
) -> String {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};

    assert!(
        git(repo, &["status", "--porcelain"]).is_empty(),
        "fixture generation must be built from a clean commit"
    );
    let report = build_index(&IndexOptions::new(repo, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    let gen0 = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let manifest0: Value = serde_json::from_slice(
        &fs::read(index.join("generations").join(&gen0).join("manifest.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(manifest0["source_revision"]["commit"], expected_commit);
    assert_eq!(manifest0["source_revision"]["status"], "clean");

    let doc = Document {
        relative_path: "src/c_scope.c".into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![Occurrence {
            range: vec![0, 0, 0, 12],
            symbol: "cxx . . . ScipOuter#scip_sampled().".into(),
            symbol_roles: 1,
            ..Default::default()
        }],
        ..Default::default()
    };
    let scip_index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", repo.display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    let scip_dir = tmp_root.join("scip");
    fs::create_dir_all(&scip_dir).unwrap();
    let scip_path = scip_dir.join(format!("qualified-{tag}.scip"));
    fs::write(&scip_path, scip_index.write_to_bytes().unwrap()).unwrap();
    import_scip(&ScipImportOptions {
        index_dir: index.to_path_buf(),
        scip_path,
        origin: "qual-scip".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();
    let gen = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(gen, gen0, "SCIP import publishes a staged generation");
    let manifest: Value = serde_json::from_slice(
        &fs::read(index.join("generations").join(&gen).join("manifest.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(manifest["source_revision"]["commit"], expected_commit);
    assert_eq!(manifest["source_revision"]["status"], "clean");
    gen
}

#[allow(clippy::too_many_arguments)]
fn add_symbol(
    store: &mut Store,
    scheme: &str,
    key: &str,
    lang: &str,
    name: &str,
    kind: &str,
    container: Option<&str>,
) -> i64 {
    store
        .upsert_symbol(
            scheme, key, None, lang, name, kind, container, None, None, None, false, "l1",
        )
        .unwrap()
}

fn inject_qualified_symbols(index: &Path, gen: &str, variant: &str) {
    let mut store = Store::open_rw(&db_path(index, gen)).unwrap();
    // Same name as real C/C++/Java/Python tree-sitter rows: synthetic rows in
    // different containers plus NULL/empty unqualified metadata.
    let shared_rows = [
        ("scip", "c", "external", Some("SynOuter")),
        ("l1", "cpp", "method", Some("SynOuter")),
        ("l1", "java", "method", Some("SynOuter")),
        ("l1", "c", "function", Some("SynOther")),
        ("l1", "cpp", "function", Some("SynOther")),
        ("l1", "python", "function", Some("synouter")),
        ("l1", "c", "function", None),
        ("l1", "c", "function", Some("")),
    ];
    for (row_index, (scheme, lang, kind, container)) in shared_rows.into_iter().enumerate() {
        add_symbol(
            &mut store,
            scheme,
            &format!("qsyn_shared_{variant}_{row_index:02}"),
            lang,
            "shared_qualified",
            kind,
            container,
        );
    }
    // dupq: 10 exact DupOuter identities (different scheme/kind/lang),
    // 5 DupOther, 2 NULL and 1 empty container same-name rows.
    for row_index in 0..10 {
        let (scheme, lang, kind) = match row_index {
            0 => ("scip", "c", "external"),
            1 => ("l1", "cpp", "method"),
            2 => ("l1", "java", "method"),
            3 => ("l1", "python", "function"),
            _ => ("l1", "c", "function"),
        };
        add_symbol(
            &mut store,
            scheme,
            &format!("qsyn_dup_outer_{variant}_{row_index:02}"),
            lang,
            "dupq",
            kind,
            Some("DupOuter"),
        );
    }
    for row_index in 0..5 {
        add_symbol(
            &mut store,
            if row_index == 0 { "scip" } else { "l1" },
            &format!("qsyn_dup_other_{variant}_{row_index:02}"),
            if row_index == 0 { "c" } else { "cpp" },
            "dupq",
            if row_index == 0 { "external" } else { "method" },
            Some("DupOther"),
        );
    }
    for row_index in 0..2 {
        add_symbol(
            &mut store,
            "l1",
            &format!("qsyn_dup_unqualified_none_{variant}_{row_index}"),
            "c",
            "dupq",
            "function",
            None,
        );
    }
    add_symbol(
        &mut store,
        "l1",
        &format!("qsyn_dup_unqualified_empty_{variant}"),
        "c",
        "dupq",
        "function",
        Some(""),
    );
    // rankq: K1/20/99/100 and complete-empty/metadata-separation.
    for row_index in 0..100 {
        add_symbol(
            &mut store,
            "l1",
            &format!("qsyn_rank_{variant}_{row_index:03}"),
            match row_index % 3 {
                0 => "c",
                1 => "cpp",
                _ => "java",
            },
            "rankq",
            if row_index % 4 == 0 {
                "method"
            } else {
                "function"
            },
            Some("RankC"),
        );
    }
    for row_index in 0..2 {
        add_symbol(
            &mut store,
            "l1",
            &format!("qsyn_rank_other_{variant}_{row_index}"),
            "c",
            "rankq",
            "function",
            Some("OtherRank"),
        );
    }
    add_symbol(
        &mut store,
        "l1",
        &format!("qsyn_rank_unqualified_{variant}"),
        "c",
        "rankq",
        "function",
        None,
    );
    for row_index in 0..7 {
        add_symbol(
            &mut store,
            "l1",
            &format!("qsyn_seven_{variant}_{row_index}"),
            "c",
            "sevenq",
            "function",
            Some("SevenC"),
        );
    }
    add_symbol(
        &mut store,
        "l1",
        &format!("qsyn_seven_other_{variant}"),
        "c",
        "sevenq",
        "function",
        Some("OtherSevenC"),
    );
    for row_index in 0..8 {
        add_symbol(
            &mut store,
            "l1",
            &format!("qsyn_eight_{variant}_{row_index}"),
            "c",
            "eightq",
            "function",
            Some("EightC"),
        );
    }
    add_symbol(
        &mut store,
        "l1",
        &format!("qsyn_eight_unqualified_{variant}"),
        "c",
        "eightq",
        "function",
        None,
    );
    // missingq: same-name rows exist but all have NULL/empty containers.
    add_symbol(
        &mut store,
        "l1",
        &format!("qsyn_missing_none_{variant}"),
        "c",
        "missingq",
        "function",
        None,
    );
    add_symbol(
        &mut store,
        "l1",
        &format!("qsyn_missing_empty_{variant}"),
        "c",
        "missingq",
        "function",
        Some(""),
    );
    // External/orphan identity with no location.
    store.upsert_external_symbol("scip", "ext_orphan").unwrap();
    add_symbol(
        &mut store,
        "scip",
        &format!("qsyn_ext_qualified_{variant}"),
        "c",
        "ext_qualified_external",
        "external",
        Some("ExtC"),
    );
    let extras: &[(&str, &str, &str, &str)] = &[
        ("Caf\u{e9}", "m\u{e9}todo", "function", "c"),
        ("caf\u{e9}", "m\u{e9}todo", "method", "python"),
        ("Cafe\u{0301}", "m\u{e9}todo", "function", "c"),
        ("Caf\u{e9}", "me\u{0301}todo", "function", "c"),
        ("space name", "  spaces  ", "variable", "c"),
        ("space name", "name+%_", "function", "c"),
        ("space name", "double%", "function", "c"),
        ("space name", "double%25", "function", "c"),
        ("space+plus", "foo+bar", "function", "cpp"),
        ("space+plus", "foo+bar2", "function", "cpp"),
        ("space+plus", "plain", "function", "c"),
        ("ns\\space", "operator++", "function", "cpp"),
        ("Outer::Inner", "dot.method", "function", "cpp"),
        ("Outer.Inner", "qualified::name", "function", "cpp"),
        ("scope", "::method", "function", "cpp"),
        ("scope", ".method", "function", "cpp"),
        ("a::b::c", "d.e.f", "function", "cpp"),
        (
            " \u{4e2d}\u{6587} ",
            "\u{4e2d}\u{6587}_\u{540d}\u{5b57}",
            "function",
            "c",
        ),
        (
            "\u{6a21}\u{5757}",
            "\u{4e2d}\u{6587}\u{540d}\u{5b57}",
            "function",
            "c",
        ),
        ("starC", "star*name", "function", "c"),
        ("starC", "starXname", "function", "c"),
        ("underC", "%_literal", "function", "c"),
        ("underC", "%_next", "function", "c"),
        ("underC", "a_b", "function", "c"),
        ("underC", "a%b", "function", "c"),
        ("underC", "axb", "function", "c"),
        (" \u{a0} ", "\t\u{a0}", "function", "c"),
    ];
    for (row_index, (container, name, kind, lang)) in extras.iter().enumerate() {
        add_symbol(
            &mut store,
            "l1",
            &format!("qsyn_extra_{variant}_{row_index:02}"),
            lang,
            name,
            kind,
            Some(container),
        );
    }
    let long_ascii_container = long_q_ascii(b'c');
    let long_ascii_name = long_q_ascii(b'n');
    add_symbol(
        &mut store,
        "l1",
        &format!("qsyn_long_ascii_{variant}"),
        "c",
        &long_ascii_name,
        "function",
        Some(&long_ascii_container),
    );
    let long_cjk_container = long_q_cjk_4096();
    let long_cjk_name = long_q_cjk_4096();
    add_symbol(
        &mut store,
        "l1",
        &format!("qsyn_long_cjk_{variant}"),
        "c",
        &long_cjk_name,
        "function",
        Some(&long_cjk_container),
    );
    let cross_name = format!("cross_qualified_{variant}");
    let cross_container = format!("CrossC_{variant}");
    store
        .conn()
        .execute(
            "INSERT INTO symbols(id,scheme,key,raw_symbol,lang,name,kind,container,origin,confidence) \
             VALUES(700001,'l1',?1,NULL,'c',?2,'function',?3,'l1','heuristic')",
            rusqlite::params![
                format!("qsyn_cross_{variant}"),
                cross_name,
                cross_container
            ],
        )
        .unwrap();
}

fn fixture_write_a(repo: &Path) {
    write_text(
        repo,
        "src/c_scope.c",
        "int c_scope_func(int qual_c_param) {\n    int shared_qualified = qual_c_param;\n    return shared_qualified;\n}\n",
    );
    write_text(
        repo,
        "src/qual_widget.cpp",
        "class WidgetA {\npublic:\n    int old_qual_name(int old_cpp_arg) {\n        int old_cpp_local = old_cpp_arg;\n        return old_cpp_local;\n    }\n    int shared_qualified(int shared_arg) {\n        int shared_local = shared_arg;\n        return shared_local;\n    }\n};\nnamespace qual_ns {\nint ns_qualified() { return 1; }\n}\n",
    );
    write_text(
        repo,
        "src/QualSample.java",
        "package qualpkg;\nclass QualSample {\n    int qual_field;\n    QualSample() {}\n    int shared_qualified(int shared_arg) {\n        int shared_local = shared_arg;\n        return shared_local;\n    }\n}\n",
    );
    write_text(
        repo,
        "src/qual_py.py",
        "shared_qualified = 1\ndef py_outer(py_arg):\n    shared_qualified = py_arg\n    return shared_qualified\n",
    );
}

struct QualifiedFixture {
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

impl QualifiedFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let repo = root.join("repo");
        let index = root.join("index");
        init_repo(&repo);
        fixture_write_a(&repo);
        let commit_a = commit_all(&repo, "qualified A");
        let gen_a = build_generation_with_scip(root, &repo, &index, &commit_a, "A");
        inject_qualified_symbols(&index, &gen_a, "a");
        std::thread::sleep(Duration::from_millis(15));

        fixture_write_a(&repo);
        write_text(
            &repo,
            "src/qual_widget.cpp",
            "class WidgetB {\npublic:\n    int new_qual_name(int new_cpp_arg) {\n        int new_cpp_local = new_cpp_arg;\n        return new_cpp_local;\n    }\n    int shared_qualified(int shared_arg) {\n        int shared_local = shared_arg;\n        return shared_local;\n    }\n};\nnamespace qual_ns {\nint ns_qualified() { return 1; }\n}\n",
        );
        let commit_b = commit_all(&repo, "qualified B");
        let gen_b = build_generation_with_scip(root, &repo, &index, &commit_b, "B");
        inject_qualified_symbols(&index, &gen_b, "b");
        std::thread::sleep(Duration::from_millis(15));

        fixture_write_a(&repo);
        write_text(
            &repo,
            "src/qual_widget.cpp",
            "class WidgetB {\npublic:\n    int newer_qual_name(int newer_cpp_arg) {\n        int newer_cpp_local = newer_cpp_arg;\n        return newer_cpp_local;\n    }\n    int shared_qualified_c(int shared_c_arg) {\n        int shared_c_local = shared_c_arg;\n        return shared_c_local;\n    }\n};\nnamespace qual_ns {\nint ns_qualified() { return 1; }\n}\n",
        );
        let commit_c = commit_all(&repo, "qualified C");
        let gen_c = build_generation_with_scip(root, &repo, &index, &commit_c, "C");
        inject_qualified_symbols(&index, &gen_c, "c");
        assert_ne!(gen_a, gen_b);
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_a, gen_c);

        // Dirty live worktree after clean C snapshot: never leaks into any
        // pinned fixed-generation server.
        write_text(
            &repo,
            "src/c_scope.c",
            "int dirty_qualified_live(void) { return 99; }\n",
        );
        write_text(
            &repo,
            "src/dirty_untracked.cpp",
            "class DirtyUntracked { public: int dirty_qualified_untracked() { return 1; } };\n",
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

    fn variant_for(&self, gen: &str) -> &'static str {
        if gen == self.gen_a {
            "a"
        } else if gen == self.gen_b {
            "b"
        } else {
            assert_eq!(gen, self.gen_c);
            "c"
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
    }
}

fn sqlite_symbol_id_by_name_and_container(
    index: &Path,
    gen: &str,
    container: &str,
    name: &str,
) -> i64 {
    let conn =
        Connection::open_with_flags(db_path(index, gen), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    conn.query_row(
        "SELECT id FROM symbols WHERE name=?1 AND container=?2 ORDER BY id LIMIT 1",
        rusqlite::params![name, container],
        |row| row.get(0),
    )
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_symbols_name_qualified_real_git_abc_scip_oracle_parity_outcomes_and_dirty() {
    let fx = QualifiedFixture::new();

    // Independent raw Git source scan (C/C++/Java/Python) vs SQLite
    // tree-sitter rows, real SCIP import rows, and explicitly separate
    // synthetic qsyn_* metadata (origin l1) per fixed generation.
    for (gen, commit, expected_cpp_class) in [
        (&fx.gen_a, &fx.commit_a, "WidgetA"),
        (&fx.gen_b, &fx.commit_b, "WidgetB"),
        (&fx.gen_c, &fx.commit_c, "WidgetB"),
    ] {
        let raw_rows = raw_git_expected_rows(&fx.repo, commit);
        let tree_rows = sqlite_tree_rows(&fx.index, gen);
        assert_eq!(tree_rows, raw_rows, "{gen}: raw Git tree-sitter rows");
        assert!(raw_rows.contains(&(
            "c++".to_string(),
            expected_cpp_class.to_string(),
            "class".to_string(),
            None,
        )));
        let raw_names: BTreeSet<String> = raw_rows
            .iter()
            .map(|(_, name, _, _)| name.clone())
            .collect();
        assert!(raw_names.contains("shared_qualified"), "{gen}");
        assert!(raw_names.contains("QualSample"), "{gen}");
        assert!(raw_names.contains("qual_c_param"), "{gen}");
        assert!(raw_names.contains("py_outer"), "{gen}");

        let rows = raw_sqlite_symbols(&fx.index, gen);
        let scip_rows: Vec<&OracleEntry> = rows
            .iter()
            .filter(|row| row.scheme == "scip" && row.name == "scip_sampled")
            .collect();
        assert_eq!(scip_rows.len(), 1, "{gen}: real imported SCIP symbol");
        assert_eq!(scip_rows[0].kind, "method", "{gen}");
        assert_eq!(
            scip_rows[0].container.as_deref(),
            Some("ScipOuter"),
            "{gen}"
        );
        assert_eq!(scip_rows[0].lang, "c", "{gen}");
        let conn =
            Connection::open_with_flags(db_path(&fx.index, gen), OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
        let scip_locations: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM symbol_locations WHERE symbol_id=?1",
                rusqlite::params![scip_rows[0].symbol_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(scip_locations, 1, "{gen}: real SCIP definition location");

        let synthetic_names: BTreeSet<String> = {
            let mut stmt = conn
                .prepare(
                    "SELECT DISTINCT name FROM symbols WHERE origin='l1' AND key LIKE 'qsyn_%'",
                )
                .unwrap();
            stmt.query_map([], |row| row.get::<_, String>(0))
                .unwrap()
                .map(|row| row.unwrap())
                .collect()
        };
        assert!(synthetic_names.contains("dupq"), "{gen}");
        assert!(synthetic_names.contains("rankq"), "{gen}");
        assert!(synthetic_names.contains("missingq"), "{gen}");
        assert!(
            synthetic_names.contains(&format!("cross_qualified_{}", fx.variant_for(gen))),
            "{gen}"
        );
        for synthetic in &synthetic_names {
            if synthetic != "shared_qualified" {
                assert!(
                    !raw_names.contains(synthetic),
                    "{gen}: synthetic metadata name {synthetic} must not be a raw Git source name"
                );
            }
        }
        // Synthetic container labels are never real Git source rows.
        assert!(rows
            .iter()
            .any(|row| row.container.as_deref() == Some("SynOuter")));
        assert!(!raw_rows.iter().any(|(_, _, _, container)| {
            container.as_deref() == Some("SynOuter")
                || container.as_deref() == Some("DupOuter")
                || container.as_deref() == Some("RankC")
        }));

        // SQLite BINARY ORDER BY name ASC,id ASC must equal independent manual
        // UTF-8 byte sort with id tie break.
        let sql_order: Vec<(i64, String)> = {
            let mut stmt = conn
                .prepare("SELECT id,name FROM symbols ORDER BY name ASC,id ASC")
                .unwrap();
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .map(|row| row.unwrap())
                .collect()
        };
        let mut manual = raw_sqlite_symbols(&fx.index, gen);
        manual.sort_by(|a, b| {
            a.name
                .as_bytes()
                .cmp(b.name.as_bytes())
                .then_with(|| a.symbol_id.cmp(&b.symbol_id))
        });
        let manual_order: Vec<(i64, String)> = manual
            .iter()
            .map(|entry| (entry.symbol_id, entry.name.clone()))
            .collect();
        assert_eq!(sql_order, manual_order, "{gen}: ORDER BY name,id");

        let cross = rows
            .iter()
            .find(|row| row.symbol_id == 700_001)
            .expect("controlled cross-generation id");
        assert_eq!(
            cross.name,
            format!("cross_qualified_{}", fx.variant_for(gen)),
            "{gen}"
        );
        assert_eq!(
            cross.container.as_deref(),
            Some(format!("CrossC_{}", fx.variant_for(gen)).as_str()),
            "{gen}"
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
    let c_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(c_service.pin_generation(&fx.gen_c).unwrap());
    let (port, server) = start_router(new_qualified_router(Arc::clone(&service))).await;
    let (c_port, c_server) = start_router(new_qualified_router(Arc::clone(&c_service))).await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a, true).await;
    let (default_b_port, default_b) = start_default_http(&fx.index, &fx.gen_b, true).await;
    let (default_c_port, default_c) = start_default_http(&fx.index, &fx.gen_c, true).await;
    let searcher_a = Searcher::open_generation(Path::new(""), &fx.index, &fx.gen_a).unwrap();
    let searcher_b = Searcher::open_generation(Path::new(""), &fx.index, &fx.gen_b).unwrap();
    let searcher_c = Searcher::open_generation(Path::new(""), &fx.index, &fx.gen_c).unwrap();
    fs::write(fx.index.join("CURRENT"), b"gen-current-tombstone\n").unwrap();
    let port_for = |gen: &str| if gen == fx.gen_c { c_port } else { port };
    let default_for = |gen: &str| {
        if gen == fx.gen_a {
            default_a_port
        } else if gen == fx.gen_b {
            default_b_port
        } else {
            default_c_port
        }
    };

    for gen in [fx.gen_a.clone(), fx.gen_b.clone(), fx.gen_c.clone()] {
        let retained_port = port_for(&gen);
        let default_port = default_for(&gen);
        let variant = fx.variant_for(&gen);
        let library = if gen == fx.gen_a {
            &searcher_a
        } else if gen == fx.gen_b {
            &searcher_b
        } else {
            &searcher_c
        };

        // Real Git qualified identities: rename and container changes across
        // generations, real C/C++/Java/Python containers, constructor/class
        // same-name separation, multi-language same name+container identities.
        let widget = if gen == fx.gen_a {
            "WidgetA"
        } else {
            "WidgetB"
        };
        let real_shared_method = if gen == fx.gen_c {
            "shared_qualified_c"
        } else {
            "shared_qualified"
        };
        let (real_shared, _, real_shared_oracle) = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            widget,
            real_shared_method,
            10,
            Some(library),
        )
        .await;
        assert_eq!(real_shared["entries"].as_array().unwrap().len(), 1);
        assert_eq!(real_shared["entries"][0]["lang"], "c++");
        assert_eq!(real_shared["entries"][0]["kind"], "function");
        assert_eq!(real_shared["entries"][0]["container"], widget);
        assert_eq!(real_shared["outcome"], "complete");
        assert_eq!(
            real_shared_oracle.unqualified_container_rows,
            if gen == fx.gen_c { 0 } else { 3 }
        );
        if gen == fx.gen_a {
            let old = assert_qualified_page(
                retained_port,
                default_port,
                &fx.index,
                &gen,
                "WidgetA",
                "old_qual_name",
                10,
                Some(library),
            )
            .await
            .0;
            assert_eq!(old["entries"].as_array().unwrap().len(), 1);
            for absent in [
                ("WidgetA", "new_qual_name"),
                ("WidgetB", "shared_qualified"),
            ] {
                let payload = assert_qualified_page(
                    retained_port,
                    default_port,
                    &fx.index,
                    &gen,
                    absent.0,
                    absent.1,
                    10,
                    Some(library),
                )
                .await
                .0;
                assert_eq!(payload["entries"], json!([]), "{absent:?}");
            }
        } else if gen == fx.gen_b {
            let new_name = assert_qualified_page(
                retained_port,
                default_port,
                &fx.index,
                &gen,
                "WidgetB",
                "new_qual_name",
                10,
                Some(library),
            )
            .await
            .0;
            assert_eq!(new_name["entries"].as_array().unwrap().len(), 1);
            let changed_container = assert_qualified_page(
                retained_port,
                default_port,
                &fx.index,
                &gen,
                "WidgetA",
                "shared_qualified",
                10,
                Some(library),
            )
            .await
            .0;
            assert_eq!(changed_container["entries"], json!([]));
            assert_eq!(
                changed_container["outcome"], "missing_qualification_metadata",
                "container changed A->B: no exact match, unqualified same-name rows are not complete no-match"
            );
            let old_gone = assert_qualified_page(
                retained_port,
                default_port,
                &fx.index,
                &gen,
                "WidgetB",
                "old_qual_name",
                10,
                Some(library),
            )
            .await
            .0;
            assert_eq!(old_gone["entries"], json!([]));
            assert_eq!(old_gone["outcome"], "complete");
        } else {
            let c_method = assert_qualified_page(
                retained_port,
                default_port,
                &fx.index,
                &gen,
                "WidgetB",
                "shared_qualified_c",
                10,
                Some(library),
            )
            .await
            .0;
            assert_eq!(c_method["entries"].as_array().unwrap().len(), 1);
            let newer = assert_qualified_page(
                retained_port,
                default_port,
                &fx.index,
                &gen,
                "WidgetB",
                "newer_qual_name",
                10,
                Some(library),
            )
            .await
            .0;
            assert_eq!(newer["entries"].as_array().unwrap().len(), 1);
            let shared_gone = assert_qualified_page(
                retained_port,
                default_port,
                &fx.index,
                &gen,
                "WidgetB",
                "shared_qualified",
                10,
                Some(library),
            )
            .await
            .0;
            assert_eq!(shared_gone["entries"], json!([]));
            assert_eq!(shared_gone["outcome"], "missing_qualification_metadata");
        }
        // C++ namespace real container.
        let ns_payload = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "qual_ns",
            "ns_qualified",
            10,
            Some(library),
        )
        .await
        .0;
        assert_eq!(ns_payload["entries"].as_array().unwrap().len(), 1);
        // Real Java class/constructor/field/method and local variables.
        let ctor = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "QualSample",
            "QualSample",
            10,
            Some(library),
        )
        .await
        .0;
        assert_eq!(ctor["entries"].as_array().unwrap().len(), 1);
        assert_eq!(ctor["entries"][0]["kind"], "constructor");
        assert_eq!(ctor["entries"][0]["lang"], "java");
        assert_eq!(ctor["entries"][0]["container"], "QualSample");
        let field = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "QualSample",
            "qual_field",
            10,
            Some(library),
        )
        .await
        .0;
        assert_eq!(field["entries"][0]["kind"], "field");
        let java_method = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "QualSample",
            "shared_qualified",
            10,
            Some(library),
        )
        .await
        .0;
        assert_eq!(java_method["entries"].as_array().unwrap().len(), 1);
        assert_eq!(java_method["entries"][0]["kind"], "method");
        assert_eq!(java_method["entries"][0]["lang"], "java");
        // Same name + same container across C++ and Java identities: A/B have
        // two rows (c++ and java), C only Java (C++ renamed).
        let multi_container = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "shared_qualified",
            "shared_arg",
            10,
            Some(library),
        )
        .await
        .0;
        let multi_entries = multi_container["entries"].as_array().unwrap();
        if gen == fx.gen_c {
            assert_eq!(multi_entries.len(), 1);
            assert_eq!(multi_entries[0]["lang"], "java");
        } else {
            assert_eq!(multi_entries.len(), 2);
            let langs: BTreeSet<&str> = multi_entries
                .iter()
                .map(|entry| entry["lang"].as_str().unwrap())
                .collect();
            assert_eq!(langs, ["c++", "java"].into_iter().collect());
            assert!(multi_entries
                .iter()
                .all(|entry| entry["name"] == "shared_arg"
                    && entry["container"] == "shared_qualified"
                    && entry["kind"] == "variable"));
        }
        // Real C function local variable and Python function local.
        let c_local = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "c_scope_func",
            "shared_qualified",
            10,
            Some(library),
        )
        .await
        .0;
        assert_eq!(c_local["entries"].as_array().unwrap().len(), 1);
        assert_eq!(c_local["entries"][0]["lang"], "c");
        assert_eq!(c_local["entries"][0]["kind"], "variable");
        let py_local = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "py_outer",
            "shared_qualified",
            10,
            Some(library),
        )
        .await
        .0;
        assert_eq!(py_local["entries"].as_array().unwrap().len(), 1);
        assert_eq!(py_local["entries"][0]["lang"], "python");
        let py_arg = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "py_outer",
            "py_arg",
            10,
            Some(library),
        )
        .await
        .0;
        assert_eq!(py_arg["entries"].as_array().unwrap().len(), 1);
        // Real Python top-level variable has NULL container -> unqualified
        // row counted in work; exact miss yields missing metadata not complete.
        let miss_payload = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "NoSuchQualifiedContainer",
            "shared_qualified",
            10,
            Some(library),
        )
        .await
        .0;
        assert_eq!(miss_payload["entries"], json!([]));
        assert_eq!(miss_payload["outcome"], "missing_qualification_metadata");
        assert_eq!(miss_payload["work"]["unqualified_container_rows"], 3);
        // Real SCIP imported symbol with exact container ScipOuter.
        let scip_payload = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "ScipOuter",
            "scip_sampled",
            10,
            Some(library),
        )
        .await
        .0;
        assert_eq!(scip_payload["entries"].as_array().unwrap().len(), 1);
        assert_eq!(scip_payload["entries"][0]["scheme"], "scip");
        assert_eq!(scip_payload["entries"][0]["kind"], "method");
        assert_eq!(scip_payload["entries"][0]["lang"], "c");
        assert_eq!(scip_payload["entries"][0]["container"], "ScipOuter");
        let scip_miss = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "OtherScipContainer",
            "scip_sampled",
            10,
            Some(library),
        )
        .await
        .0;
        assert_eq!(scip_miss["entries"], json!([]));
        assert_eq!(scip_miss["outcome"], "complete");

        // Synthetic qualified groups with same-name cross-container negatives.
        let shared_syn = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "SynOuter",
            "shared_qualified",
            3,
            Some(library),
        )
        .await
        .0;
        assert_eq!(shared_syn["entries"].as_array().unwrap().len(), 3);
        assert_eq!(shared_syn["outcome"], "complete");
        assert_eq!(shared_syn["work"]["matches_seen"], 3);
        assert_eq!(shared_syn["work"]["unqualified_container_rows"], 3);
        assert_eq!(shared_syn["entries"][0]["scheme"], "scip");
        assert_eq!(shared_syn["entries"][0]["kind"], "external");
        let shared_syn_k1 = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "SynOuter",
            "shared_qualified",
            1,
            Some(library),
        )
        .await
        .0;
        assert_eq!(shared_syn_k1["outcome"], "truncated");
        assert_eq!(shared_syn_k1["entries"].as_array().unwrap().len(), 1);
        assert_eq!(shared_syn_k1["work"]["matches_seen"], 2);
        let shared_syn_other = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "SynOther",
            "shared_qualified",
            10,
            Some(library),
        )
        .await
        .0;
        assert_eq!(shared_syn_other["entries"].as_array().unwrap().len(), 2);
        assert!(shared_syn_other["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["container"] == "SynOther"));
        let shared_syn_lower = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "synouter",
            "shared_qualified",
            10,
            Some(library),
        )
        .await
        .0;
        assert_eq!(shared_syn_lower["entries"].as_array().unwrap().len(), 1);

        // dupq: same name, different containers and unqualified metadata.
        let dup_outer = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "DupOuter",
            "dupq",
            100,
            Some(library),
        )
        .await
        .0;
        assert_eq!(dup_outer["entries"].as_array().unwrap().len(), 10);
        assert_eq!(dup_outer["outcome"], "complete");
        assert_eq!(dup_outer["work"]["matches_seen"], 10);
        assert_eq!(dup_outer["work"]["scanned_rows"], 18);
        assert_eq!(dup_outer["work"]["unqualified_container_rows"], 3);
        let dup_ids: BTreeSet<i64> = dup_outer["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["symbol_id"].as_i64().unwrap())
            .collect();
        assert_eq!(dup_ids.len(), 10);
        let dup_outer_k9 = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "DupOuter",
            "dupq",
            9,
            Some(library),
        )
        .await
        .0;
        assert_eq!(dup_outer_k9["outcome"], "truncated");
        assert_eq!(dup_outer_k9["work"]["matches_seen"], 10);
        let dup_other = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "DupOther",
            "dupq",
            100,
            Some(library),
        )
        .await
        .0;
        assert_eq!(dup_other["entries"].as_array().unwrap().len(), 5);
        assert_eq!(dup_other["work"]["scanned_rows"], 18);
        for wrong_container in ["Nope", "dupouter", "DupOuter::x"] {
            let missing = assert_qualified_page(
                retained_port,
                default_port,
                &fx.index,
                &gen,
                wrong_container,
                "dupq",
                10,
                Some(library),
            )
            .await
            .0;
            assert_eq!(missing["entries"], json!([]));
            assert_eq!(missing["outcome"], "missing_qualification_metadata");
            assert_eq!(missing["work"]["unqualified_container_rows"], 3);
        }

        // rankq K1/20/99/100 exact K and metadata separation.
        for (limit, expected_len, expected_outcome, expected_scanned, expected_matches) in [
            (1, 1, "truncated", 2, 2),
            (20, 20, "truncated", 21, 21),
            (99, 99, "truncated", 100, 100),
            (100, 100, "complete", 103, 100),
        ] {
            let rank = assert_qualified_page(
                retained_port,
                default_port,
                &fx.index,
                &gen,
                "RankC",
                "rankq",
                limit,
                Some(library),
            )
            .await
            .0;
            assert_eq!(rank["entries"].as_array().unwrap().len(), expected_len);
            assert_eq!(rank["outcome"], expected_outcome);
            assert_eq!(rank["work"]["scanned_rows"], expected_scanned);
            assert_eq!(rank["work"]["matches_seen"], expected_matches);
            assert_eq!(
                rank["work"]["unqualified_container_rows"],
                if expected_outcome == "complete" { 1 } else { 0 }
            );
        }
        let rank_other = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "OtherRank",
            "rankq",
            10,
            Some(library),
        )
        .await
        .0;
        assert_eq!(rank_other["entries"].as_array().unwrap().len(), 2);
        assert_eq!(rank_other["outcome"], "complete");
        let rank_missing = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "NoRankContainer",
            "rankq",
            10,
            Some(library),
        )
        .await
        .0;
        assert_eq!(rank_missing["outcome"], "missing_qualification_metadata");
        assert_eq!(rank_missing["entries"], json!([]));

        for (container, name, limit, expected_len, expected_outcome) in [
            ("SevenC", "sevenq", 7, 7, "complete"),
            ("SevenC", "sevenq", 6, 6, "truncated"),
            ("EightC", "eightq", 8, 8, "complete"),
            ("EightC", "eightq", 7, 7, "truncated"),
        ] {
            let payload = assert_qualified_page(
                retained_port,
                default_port,
                &fx.index,
                &gen,
                container,
                name,
                limit,
                Some(library),
            )
            .await
            .0;
            assert_eq!(payload["entries"].as_array().unwrap().len(), expected_len);
            assert_eq!(payload["outcome"], expected_outcome);
        }
        // missingq: same name only NULL/empty containers -> explicit missing
        // qualification metadata, never complete/no-match.
        let missingq = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "AnyContainer",
            "missingq",
            10,
            Some(library),
        )
        .await
        .0;
        assert_eq!(missingq["entries"], json!([]));
        assert_eq!(missingq["outcome"], "missing_qualification_metadata");
        assert_eq!(missingq["work"]["scanned_rows"], 2);
        assert_eq!(missingq["work"]["matches_seen"], 0);
        assert_eq!(missingq["work"]["unqualified_container_rows"], 2);
        // External placeholder / exact external identity without location.
        let orphan = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "Any",
            "ext_orphan",
            10,
            Some(library),
        )
        .await
        .0;
        assert_eq!(orphan["entries"], json!([]));
        assert_eq!(orphan["outcome"], "missing_qualification_metadata");
        assert_eq!(orphan["work"]["unqualified_container_rows"], 1);
        let external = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "ExtC",
            "ext_qualified_external",
            10,
            Some(library),
        )
        .await
        .0;
        assert_eq!(external["entries"].as_array().unwrap().len(), 1);
        assert_eq!(external["entries"][0]["scheme"], "scip");
        assert_eq!(external["entries"][0]["kind"], "external");
        assert!(external["entries"][0].get("location").is_none());

        // Cross-generation same bare id 700001 maps to generation-specific
        // identity; other generations must not return it.
        let cross_name = format!("cross_qualified_{variant}");
        let cross_container = format!("CrossC_{variant}");
        let cross = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            &cross_container,
            &cross_name,
            10,
            Some(library),
        )
        .await
        .0;
        assert_eq!(cross["entries"].as_array().unwrap().len(), 1);
        assert_eq!(cross["entries"][0]["symbol_id"], 700_001);
        for other_variant in ["a", "b", "c"] {
            if other_variant == variant {
                continue;
            }
            let other_name = format!("cross_qualified_{other_variant}");
            let payload = assert_qualified_page(
                retained_port,
                default_port,
                &fx.index,
                &gen,
                &format!("CrossC_{other_variant}"),
                &other_name,
                10,
                Some(library),
            )
            .await
            .0;
            assert_eq!(payload["entries"], json!([]));
            assert_eq!(payload["outcome"], "complete");
        }

        // Literal Unicode/whitespace/punctuation/::/. qualified pairs.
        let literal_pairs: &[(&str, &str)] = &[
            ("Caf\u{e9}", "m\u{e9}todo"),
            ("caf\u{e9}", "m\u{e9}todo"),
            ("Cafe\u{0301}", "m\u{e9}todo"),
            ("Caf\u{e9}", "me\u{0301}todo"),
            ("space name", "  spaces  "),
            ("space name", "name+%_"),
            ("space name", "double%"),
            ("space name", "double%25"),
            ("space+plus", "foo+bar"),
            ("space+plus", "foo+bar2"),
            ("space+plus", "plain"),
            ("ns\\space", "operator++"),
            ("Outer::Inner", "dot.method"),
            ("Outer.Inner", "qualified::name"),
            ("scope", "::method"),
            ("scope", ".method"),
            ("a::b::c", "d.e.f"),
            (" \u{4e2d}\u{6587} ", "\u{4e2d}\u{6587}_\u{540d}\u{5b57}"),
            ("\u{6a21}\u{5757}", "\u{4e2d}\u{6587}\u{540d}\u{5b57}"),
            ("starC", "star*name"),
            ("starC", "starXname"),
            ("underC", "%_literal"),
            ("underC", "%_next"),
            ("underC", "a_b"),
            ("underC", "a%b"),
            ("underC", "axb"),
            (" \u{a0} ", "\t\u{a0}"),
        ];
        for (container, name) in literal_pairs {
            let payload = assert_qualified_page(
                retained_port,
                default_port,
                &fx.index,
                &gen,
                container,
                name,
                10,
                Some(library),
            )
            .await
            .0;
            assert_eq!(
                payload["entries"].as_array().unwrap().len(),
                1,
                "{container:?}/{name:?}"
            );
            assert_eq!(payload["outcome"], "complete");
        }
        let literal_misses: &[(&str, &str)] = &[
            ("Caf\u{e9}", "metodo"),
            ("Cafe\u{0301}", "me\u{0301}todo"),
            ("Caf\u{e9}", "M\u{e9}todo"),
            ("Outer::Inner", "method"),
            ("Outer", "Inner::dot.method"),
            ("Outer", "dot.method"),
            ("scope", "method"),
            ("space name", "foo+bar"),
            ("space+plus", "name+%_"),
            ("starC", "star?name"),
            ("underC", "star*name"),
            (" \u{a0}", "\t\u{a0}"),
        ];
        for (container, name) in literal_misses {
            let payload = assert_qualified_page(
                retained_port,
                default_port,
                &fx.index,
                &gen,
                container,
                name,
                10,
                Some(library),
            )
            .await
            .0;
            assert_eq!(
                payload["entries"],
                json!([]),
                "literal miss {container:?}/{name:?}"
            );
        }
        // 4096-byte container and name fields each match; valid boundaries.
        let long_ascii = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            &long_q_ascii(b'c'),
            &long_q_ascii(b'n'),
            10,
            Some(library),
        )
        .await
        .0;
        assert_eq!(long_ascii["entries"].as_array().unwrap().len(), 1);
        assert_eq!(long_ascii["outcome"], "complete");
        let long_cjk = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            &long_q_cjk_4096(),
            &long_q_cjk_4096(),
            10,
            Some(library),
        )
        .await
        .0;
        assert_eq!(long_cjk["entries"].as_array().unwrap().len(), 1);
        let long_miss = assert_qualified_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            &long_q_ascii(b'c'),
            &long_q_cjk_4096(),
            10,
            Some(library),
        )
        .await
        .0;
        assert_eq!(long_miss["entries"], json!([]));

        // Raw once-decoding URL cases (form + -> space, %2B literal +, %25,
        // %2525 no double decoding, UTF-8 NFC/NFD, encoded known keys).
        let pin = query_encode(&gen);
        let real_container = widget;
        let real_old_or_new = if gen == fx.gen_a {
            "old_qual_name"
        } else if gen == fx.gen_b {
            "new_qual_name"
        } else {
            "newer_qual_name"
        };
        for (raw_query, expected_container, expected_name, expected_len) in [
            (
                "container=space+name&name=name%2B%25_",
                "space name",
                "name+%_",
                1,
            ),
            (
                "container=space%20name&name=name%2B%25_",
                "space name",
                "name+%_",
                1,
            ),
            ("container=space+plus&name=plain", "space plus", "plain", 0),
            (
                "container=space%2Bplus&name=plain",
                "space+plus",
                "plain",
                1,
            ),
            (
                "container=space+name&name=double%25",
                "space name",
                "double%",
                1,
            ),
            (
                "container=space+name&name=double%2525",
                "space name",
                "double%25",
                1,
            ),
            (
                "container=Caf%C3%A9&name=m%C3%A9todo",
                "Caf\u{e9}",
                "m\u{e9}todo",
                1,
            ),
            (
                "container=Cafe%CC%81&name=m%C3%A9todo",
                "Cafe\u{0301}",
                "m\u{e9}todo",
                1,
            ),
            (
                "container=Caf%C3%A9&name=me%CC%81todo",
                "Caf\u{e9}",
                "me\u{0301}todo",
                1,
            ),
            (
                "container=Outer%3A%3AInner&name=dot.method",
                "Outer::Inner",
                "dot.method",
                1,
            ),
            (
                "container=ns%5Cspace&name=operator%2B%2B",
                "ns\\space",
                "operator++",
                1,
            ),
        ] {
            let url = format!("{ENDPOINT}?snapshot_id={pin}&{raw_query}");
            let (payload, _, _) = assert_qualified_payload_from_url(
                retained_port,
                default_port,
                &fx.index,
                &gen,
                &url,
                expected_container,
                expected_name,
                20,
                Some(library),
            )
            .await;
            assert_eq!(payload["container"], expected_container, "{url}");
            assert_eq!(payload["name"], expected_name, "{url}");
            assert_eq!(
                payload["entries"].as_array().unwrap().len(),
                expected_len,
                "{url}"
            );
        }
        let encoded_keys_url = format!(
            "{ENDPOINT}?%73napshot_id={pin}&%63ontainer={}&%6Eame={}&%6Cimit=10",
            query_encode(real_container),
            query_encode(real_old_or_new)
        );
        let encoded = assert_qualified_payload_from_url(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            &encoded_keys_url,
            real_container,
            real_old_or_new,
            10,
            Some(library),
        )
        .await
        .0;
        assert_eq!(encoded["entries"].as_array().unwrap().len(), 1);

        // Default limit is 20 (never implicit 100/clamp).
        let rank_default_url = qualified_url(Some(&gen), Some("RankC"), Some("rankq"), None, "");
        let (rank_default, _, _) = assert_qualified_payload_from_url(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            &rank_default_url,
            "RankC",
            "rankq",
            DEFAULT_SYMBOL_QUALIFIED_LIMIT,
            Some(library),
        )
        .await;
        assert_eq!(rank_default["limit"], DEFAULT_SYMBOL_QUALIFIED_LIMIT);
        assert_eq!(rank_default["outcome"], "truncated");
        assert_eq!(
            rank_default["entries"].as_array().unwrap().len(),
            DEFAULT_SYMBOL_QUALIFIED_LIMIT
        );
    }

    fs::write(fx.index.join("CURRENT"), &fx.current_before).unwrap();
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    assert_eq!(c_service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(c_server).await;
    stop_router(default_a).await;
    stop_router(default_b).await;
    stop_router(default_c).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_symbols_name_qualified_budget_4095_4096_4097_kplus_noise_and_missing_partial(
) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let repo = root.join("repo");
    let index = root.join("index");
    init_repo(&repo);
    write_text(
        &repo,
        "src/seed.c",
        "int zz_budget_seed(void) { return 0; }\n",
    );
    let commit = commit_all(&repo, "qualified boundary seed");
    let gen = build_generation(&repo, &index, &commit);
    // Explicitly synthetic SQLite metadata (not real Git source rows) for
    // 4095/4096/4097 same-name rows, K+1 at row 4096, row 4097 outside the
    // scan budget, and 4200 unrelated names.
    {
        let conn = Connection::open(db_path(&index, &gen)).unwrap();
        conn.execute_batch("BEGIN").unwrap();
        {
            let mut stmt = conn
                .prepare(
                    "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,container,origin,confidence) \
                     VALUES('l1',?1,NULL,'c',?2,'function',?3,'l1','heuristic')",
                )
                .unwrap();
            let mut insert = |key: String, name: &str, container: Option<&str>| {
                stmt.execute(rusqlite::params![key, name, container])
                    .unwrap();
            };
            for i in 0..4093 {
                insert(
                    format!("bnd_4095_other_{i:04}"),
                    "q_4095",
                    Some("Other4095"),
                );
            }
            insert("bnd_4095_unqualified".to_string(), "q_4095", None);
            insert("bnd_4095_tail".to_string(), "q_4095", Some("Tail4095"));
            for i in 0..4094 {
                insert(
                    format!("bnd_4096_other_{i:04}"),
                    "q_4096",
                    Some("Other4096"),
                );
            }
            insert("bnd_4096_unqualified".to_string(), "q_4096", None);
            insert("bnd_4096_tail".to_string(), "q_4096", Some("Tail4096"));
            for i in 0..5 {
                insert(format!("bnd_kplus_early_{i}"), "q_kplus", Some("KPlusC"));
            }
            for i in 0..4090 {
                insert(
                    format!("bnd_kplus_other_{i:04}"),
                    "q_kplus",
                    Some("OtherKPlus"),
                );
            }
            insert("bnd_kplus_row4096".to_string(), "q_kplus", Some("KPlusC"));
            for i in 0..5 {
                insert(format!("bnd_4097_early_{i}"), "q_4097", Some("Early4097"));
            }
            for i in 0..4090 {
                insert(
                    format!("bnd_4097_other_{i:04}"),
                    "q_4097",
                    Some("Other4097"),
                );
            }
            insert(
                "bnd_4097_row4096".to_string(),
                "q_4097",
                Some("Boundary4097"),
            );
            insert(
                "bnd_4097_row4097".to_string(),
                "q_4097",
                Some("Boundary4097"),
            );
            for i in 0..4200 {
                let name = format!("unrelated_{i:04}");
                insert(format!("bnd_unrelated_key_{i:04}"), &name, Some("Noise"));
            }
        }
        conn.execute_batch("COMMIT").unwrap();
    }
    {
        let conn =
            Connection::open_with_flags(db_path(&index, &gen), OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
        let count_name = |name: &str| -> i64 {
            conn.query_row(
                "SELECT COUNT(*) FROM symbols WHERE name=?1",
                rusqlite::params![name],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(count_name("q_4095"), 4095);
        assert_eq!(count_name("q_4096"), 4096);
        assert_eq!(count_name("q_kplus"), 4096);
        assert_eq!(count_name("q_4097"), 4097);
        assert_eq!(count_name("zz_budget_seed"), 1);
        let unrelated: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM symbols WHERE name LIKE 'unrelated_%'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(unrelated, 4200);
        let rows_4097: Vec<(i64, Option<String>)> = {
            let mut stmt = conn
                .prepare(
                    "SELECT id,container FROM symbols WHERE name='q_4097' ORDER BY name ASC,id ASC",
                )
                .unwrap();
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .map(|row| row.unwrap())
                .collect()
        };
        assert_eq!(rows_4097.len(), 4097);
        assert!(rows_4097[0..5]
            .iter()
            .all(|(_, container)| container.as_deref() == Some("Early4097")));
        assert!(rows_4097[5..4095]
            .iter()
            .all(|(_, container)| container.as_deref() == Some("Other4097")));
        assert_eq!(rows_4097[4095].1.as_deref(), Some("Boundary4097"));
        assert_eq!(rows_4097[4096].1.as_deref(), Some("Boundary4097"));
        // Bounded ordered index query plan: idx_symbols_name equality, no
        // temporary B-tree/OFFSET/COUNT scan.
        let plan: Vec<String> = {
            let mut stmt = conn
                .prepare(
                    "EXPLAIN QUERY PLAN SELECT id,name,scheme,kind,lang,container FROM symbols \
                     WHERE name='q_4095' ORDER BY name ASC,id ASC LIMIT 4096",
                )
                .unwrap();
            stmt.query_map([], |row| row.get::<_, String>(3))
                .unwrap()
                .map(|row| row.unwrap())
                .collect()
        };
        assert!(
            plan.iter().any(|line| line.contains("idx_symbols_name")),
            "plan must use idx_symbols_name: {plan:?}"
        );
        assert!(
            !plan
                .iter()
                .any(|line| line.to_ascii_uppercase().contains("TEMP B-TREE")),
            "plan must not use temporary B-tree: {plan:?}"
        );
    }
    let current_before = fs::read(index.join("CURRENT")).unwrap();
    let index_baseline = fingerprint_tree(&index);
    let repo_baseline = tree_snapshot(&repo);

    let service =
        RetainedService::new(&index, &repo, service_options(1, 2, Duration::from_secs(2))).unwrap();
    drop(service.initialize_default(&gen).unwrap());
    let (port, server) = start_router(new_qualified_router(Arc::clone(&service))).await;
    let (default_port, default_server) = start_default_http(&index, &gen, true).await;
    let searcher = Searcher::open_generation(Path::new(""), &index, &gen).unwrap();

    // 4095 same-name rows: cursor exhausted below the 4096 budget.
    let tail_4095 = assert_qualified_page(
        port,
        default_port,
        &index,
        &gen,
        "Tail4095",
        "q_4095",
        1,
        Some(&searcher),
    )
    .await
    .0;
    assert_eq!(tail_4095["entries"].as_array().unwrap().len(), 1);
    assert_eq!(tail_4095["outcome"], "complete");
    assert_eq!(tail_4095["work"]["scanned_rows"], 4095);
    assert_eq!(tail_4095["work"]["matches_seen"], 1);
    assert_eq!(tail_4095["work"]["unqualified_container_rows"], 1);
    let miss_4095 = assert_qualified_page(
        port,
        default_port,
        &index,
        &gen,
        "Nope4095",
        "q_4095",
        1,
        Some(&searcher),
    )
    .await
    .0;
    assert_eq!(miss_4095["entries"], json!([]));
    assert_eq!(miss_4095["outcome"], "missing_qualification_metadata");
    assert_eq!(miss_4095["work"]["scanned_rows"], 4095);
    assert_eq!(miss_4095["work"]["unqualified_container_rows"], 1);
    let other_4095 = assert_qualified_page(
        port,
        default_port,
        &index,
        &gen,
        "Other4095",
        "q_4095",
        100,
        Some(&searcher),
    )
    .await
    .0;
    assert_eq!(other_4095["outcome"], "truncated");
    assert_eq!(other_4095["entries"].as_array().unwrap().len(), 100);
    assert_eq!(other_4095["work"]["scanned_rows"], 101);
    assert_eq!(other_4095["work"]["matches_seen"], 101);

    // Exactly 4096 same-name rows: budget_exhausted even without row 4097.
    let tail_4096 = assert_qualified_page(
        port,
        default_port,
        &index,
        &gen,
        "Tail4096",
        "q_4096",
        1,
        Some(&searcher),
    )
    .await
    .0;
    assert_eq!(tail_4096["entries"].as_array().unwrap().len(), 1);
    assert_eq!(tail_4096["outcome"], "budget_exhausted");
    assert_eq!(tail_4096["work"]["scanned_rows"], 4096);
    assert_eq!(tail_4096["work"]["matches_seen"], 1);
    assert_eq!(tail_4096["work"]["unqualified_container_rows"], 1);
    let miss_4096 = assert_qualified_page(
        port,
        default_port,
        &index,
        &gen,
        "Nope4096",
        "q_4096",
        1,
        Some(&searcher),
    )
    .await
    .0;
    assert_eq!(miss_4096["entries"], json!([]));
    assert_eq!(miss_4096["outcome"], "budget_exhausted");
    assert_eq!(miss_4096["work"]["scanned_rows"], 4096);
    assert_eq!(miss_4096["work"]["unqualified_container_rows"], 1);
    let other_4096 = assert_qualified_page(
        port,
        default_port,
        &index,
        &gen,
        "Other4096",
        "q_4096",
        100,
        Some(&searcher),
    )
    .await
    .0;
    assert_eq!(other_4096["outcome"], "truncated");
    assert_eq!(other_4096["work"]["scanned_rows"], 101);
    assert_eq!(other_4096["work"]["matches_seen"], 101);

    // K+1th exact match at scan row 4096: truncated takes precedence over the
    // budget; exact K at row 4096 without K+1 becomes budget_exhausted.
    let kplus_k4 = assert_qualified_page(
        port,
        default_port,
        &index,
        &gen,
        "KPlusC",
        "q_kplus",
        4,
        Some(&searcher),
    )
    .await
    .0;
    assert_eq!(kplus_k4["outcome"], "truncated");
    assert_eq!(kplus_k4["entries"].as_array().unwrap().len(), 4);
    assert_eq!(kplus_k4["work"]["scanned_rows"], 5);
    assert_eq!(kplus_k4["work"]["matches_seen"], 5);
    let kplus_k5 = assert_qualified_page(
        port,
        default_port,
        &index,
        &gen,
        "KPlusC",
        "q_kplus",
        5,
        Some(&searcher),
    )
    .await
    .0;
    assert_eq!(kplus_k5["outcome"], "truncated");
    assert_eq!(kplus_k5["entries"].as_array().unwrap().len(), 5);
    assert_eq!(kplus_k5["work"]["scanned_rows"], 4096);
    assert_eq!(kplus_k5["work"]["matches_seen"], 6);
    let kplus_k6 = assert_qualified_page(
        port,
        default_port,
        &index,
        &gen,
        "KPlusC",
        "q_kplus",
        6,
        Some(&searcher),
    )
    .await
    .0;
    assert_eq!(kplus_k6["outcome"], "budget_exhausted");
    assert_eq!(kplus_k6["entries"].as_array().unwrap().len(), 6);
    assert_eq!(kplus_k6["work"]["scanned_rows"], 4096);
    assert_eq!(kplus_k6["work"]["matches_seen"], 6);
    let kplus_k100 = assert_qualified_page(
        port,
        default_port,
        &index,
        &gen,
        "KPlusC",
        "q_kplus",
        100,
        Some(&searcher),
    )
    .await
    .0;
    assert_eq!(kplus_k100["outcome"], "budget_exhausted");
    assert_eq!(kplus_k100["entries"].as_array().unwrap().len(), 6);

    // 4097 same-name rows: row 4097 is never scanned (row 4096 boundary
    // match sees no row 4097; would-be K+1 at 4097 becomes budget_exhausted).
    let early_k4 = assert_qualified_page(
        port,
        default_port,
        &index,
        &gen,
        "Early4097",
        "q_4097",
        4,
        Some(&searcher),
    )
    .await
    .0;
    assert_eq!(early_k4["outcome"], "truncated");
    assert_eq!(early_k4["work"]["scanned_rows"], 5);
    assert_eq!(early_k4["work"]["matches_seen"], 5);
    let early_k5 = assert_qualified_page(
        port,
        default_port,
        &index,
        &gen,
        "Early4097",
        "q_4097",
        5,
        Some(&searcher),
    )
    .await
    .0;
    assert_eq!(early_k5["outcome"], "budget_exhausted");
    assert_eq!(early_k5["entries"].as_array().unwrap().len(), 5);
    assert_eq!(early_k5["work"]["scanned_rows"], 4096);
    assert_eq!(early_k5["work"]["matches_seen"], 5);
    let boundary_k1 = assert_qualified_page(
        port,
        default_port,
        &index,
        &gen,
        "Boundary4097",
        "q_4097",
        1,
        Some(&searcher),
    )
    .await
    .0;
    assert_eq!(boundary_k1["outcome"], "budget_exhausted");
    assert_eq!(boundary_k1["entries"].as_array().unwrap().len(), 1);
    assert_eq!(boundary_k1["work"]["scanned_rows"], 4096);
    assert_eq!(boundary_k1["work"]["matches_seen"], 1);
    let boundary_k2 = assert_qualified_page(
        port,
        default_port,
        &index,
        &gen,
        "Boundary4097",
        "q_4097",
        2,
        Some(&searcher),
    )
    .await
    .0;
    assert_eq!(boundary_k2["outcome"], "budget_exhausted");
    assert_eq!(boundary_k2["entries"].as_array().unwrap().len(), 1);
    assert_eq!(boundary_k2["work"]["matches_seen"], 1);
    let miss_4097 = assert_qualified_page(
        port,
        default_port,
        &index,
        &gen,
        "NoMatch4097",
        "q_4097",
        1,
        Some(&searcher),
    )
    .await
    .0;
    assert_eq!(miss_4097["entries"], json!([]));
    assert_eq!(miss_4097["outcome"], "budget_exhausted");
    let other_4097 = assert_qualified_page(
        port,
        default_port,
        &index,
        &gen,
        "Other4097",
        "q_4097",
        100,
        Some(&searcher),
    )
    .await
    .0;
    assert_eq!(other_4097["outcome"], "truncated");
    assert_eq!(other_4097["work"]["scanned_rows"], 106);
    assert_eq!(other_4097["work"]["matches_seen"], 101);

    // 4200 unrelated names are never scanned/counted for these queries.
    let unrelated = assert_qualified_page(
        port,
        default_port,
        &index,
        &gen,
        "Noise",
        "unrelated_0000",
        20,
        Some(&searcher),
    )
    .await
    .0;
    assert_eq!(unrelated["outcome"], "complete");
    assert_eq!(unrelated["entries"].as_array().unwrap().len(), 1);
    assert_eq!(unrelated["work"]["scanned_rows"], 1);
    assert_eq!(unrelated["work"]["matches_seen"], 1);
    assert_eq!(unrelated["work"]["unqualified_container_rows"], 0);
    let no_such = assert_qualified_page(
        port,
        default_port,
        &index,
        &gen,
        "AnyContainer",
        "no_such_qualified_name",
        20,
        Some(&searcher),
    )
    .await
    .0;
    assert_eq!(no_such["entries"], json!([]));
    assert_eq!(no_such["outcome"], "complete");
    assert_eq!(no_such["work"]["scanned_rows"], 0);
    assert_eq!(no_such["work"]["matches_seen"], 0);
    assert_eq!(no_such["work"]["unqualified_container_rows"], 0);

    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(fs::read(index.join("CURRENT")).unwrap(), current_before);
    assert_eq!(fingerprint_tree(&index), index_baseline);
    assert_eq!(tree_snapshot(&repo), repo_baseline);
    stop_router(server).await;
    stop_router(default_server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_symbols_name_qualified_deadline_constructors_routes_strict_query_pin_head_and_default_disabled(
) {
    let fx = QualifiedFixture::new();
    let symbol_a =
        sqlite_symbol_id_by_name_and_container(&fx.index, &fx.gen_a, "WidgetA", "shared_qualified");
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (normal_port, normal_server) =
        start_router(new_qualified_router(Arc::clone(&service))).await;
    let (zero_port, zero_server) = start_router(new_qualified_router_with_deadline(
        Arc::clone(&service),
        Duration::ZERO,
    ))
    .await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a, true).await;
    let (default_sub_port, default_sub) =
        start_default_http_substring(&fx.index, &fx.gen_a, true).await;
    let (disabled_port, disabled_server) = start_default_http(&fx.index, &fx.gen_a, false).await;
    let searcher_a = Searcher::open_generation(Path::new(""), &fx.index, &fx.gen_a).unwrap();
    let pin = query_encode(&fx.gen_a);
    let location_url = format!("/api/v1/symbols/location?snapshot_id={pin}&symbol_id={symbol_a}");
    let name_prefix_url =
        format!("/api/v1/symbols/name-prefix?snapshot_id={pin}&prefix=shared&limit=10");
    let substring_url =
        format!("/api/v1/symbols/name-substring?snapshot_id={pin}&substring=shared&limit=10");
    let qualified_shared_url = qualified_url(
        Some(&fx.gen_a),
        Some("WidgetA"),
        Some("old_qual_name"),
        Some("10"),
        "",
    );
    let (status, payload, body) =
        parity_get(normal_port, default_a_port, &qualified_shared_url).await;
    assert_eq!(status, 200, "{payload}");
    let _ = assert_qualified_payload_matches_oracle(
        &payload,
        &fx.index,
        &fx.gen_a,
        "WidgetA",
        "old_qual_name",
        10,
    );
    let library_page = searcher_a
        .symbol_name_qualified_top_k(&fx.gen_a, "WidgetA", "old_qual_name", Some(10))
        .unwrap();
    assert_eq!(payload, library_page_body(&library_page));
    let (zero_status, zero_payload, zero_body) =
        parity_get(zero_port, default_a_port, &qualified_shared_url).await;
    assert_eq!(zero_status, 200, "{zero_payload}");
    assert_eq!(zero_payload, payload);
    assert_eq!(zero_body, body);

    // Previous 21 routes behavior regression on the new 22nd constructor.
    let (status, prefix_payload, _) =
        parity_get(normal_port, default_a_port, &name_prefix_url).await;
    assert_eq!(status, 200, "{prefix_payload}");
    assert_eq!(prefix_payload["snapshot_id"], fx.gen_a);
    assert_eq!(prefix_payload["prefix"], "shared");
    let (status, location_payload, _) =
        parity_get(normal_port, default_a_port, &location_url).await;
    assert_eq!(status, 200, "{location_payload}");
    assert_eq!(location_payload["snapshot_id"], fx.gen_a);
    assert_eq!(location_payload["symbol_id"], symbol_a);
    let (status, substring_payload, _) =
        parity_get(normal_port, default_sub_port, &substring_url).await;
    assert_eq!(status, 200, "{substring_payload}");
    assert_eq!(substring_payload["snapshot_id"], fx.gen_a);
    assert_eq!(substring_payload["substring"], "shared");

    // All 36 previous retained constructors keep exact path sets: qualified
    // route is still 404 on each (34 earlier pairs + #230 substring pair).
    let old_apps: Vec<(&str, axum::Router)> = vec![
        ("old_00", retained_file_xref_router(Arc::clone(&service))),
        ("old_01", retained_file_xref_history_router(Arc::clone(&service))),
        ("old_02", retained_file_xref_history_refs_router(Arc::clone(&service))),
        ("old_03", retained_file_xref_history_refs_blame_router(Arc::clone(&service))),
        ("old_04", retained_file_xref_history_refs_blame_search_router(Arc::clone(&service))),
        ("old_05", retained_file_xref_history_refs_blame_search_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("old_06", retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&service))),
        ("old_07", retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("old_08", retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(&service))),
        ("old_09", retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("old_10", retained_file_xref_history_refs_blame_search_symbols_files_tree_router(Arc::clone(&service))),
        ("old_11", retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("old_12", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(Arc::clone(&service))),
        ("old_13", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("old_14", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router(Arc::clone(&service))),
        ("old_15", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("old_16", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router(Arc::clone(&service))),
        ("old_17", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("old_18", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router(Arc::clone(&service))),
        ("old_19", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("old_20", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router(Arc::clone(&service))),
        ("old_21", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("old_22", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router(Arc::clone(&service))),
        ("old_23", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("old_24", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router(Arc::clone(&service))),
        ("old_25", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("old_26", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router(Arc::clone(&service))),
        ("old_27", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("old_28", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router(Arc::clone(&service))),
        ("old_29", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("old_30", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router(Arc::clone(&service))),
        ("old_31", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("old_32", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_router(Arc::clone(&service))),
        ("old_33", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("old_34", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_router(Arc::clone(&service))),
        ("old_35", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
    ];
    assert_eq!(old_apps.len(), 36);
    for (label, app) in old_apps {
        assert_eq!(
            oneshot_status(app, "GET", &qualified_shared_url).await,
            StatusCode::NOT_FOUND,
            "old constructor {label} must keep name-qualified absent"
        );
    }

    // New constructor mounts exactly 22 routes (previous 21 + qualified);
    // previously unmounted default/admin routes remain 404.
    let mounted = vec![
        (
            "file",
            format!(
                "/api/v1/file?path={}&snapshot_id={pin}",
                query_encode("src/c_scope.c")
            ),
        ),
        (
            "xref",
            format!(
                "/api/v1/xref?path={}&line=0&character=0&snapshot_id={pin}",
                query_encode("src/c_scope.c")
            ),
        ),
        (
            "file_history_pages",
            "/api/v1/file/history/pages".to_string(),
        ),
        ("refs", "/api/v1/refs".to_string()),
        ("file_blame", "/api/v1/file/blame".to_string()),
        (
            "search",
            format!("/api/v1/search?q=shared_qualified&snapshot_id={pin}"),
        ),
        (
            "symbols",
            format!("/api/v1/symbols?name=shared_qualified&snapshot_id={pin}"),
        ),
        ("files", format!("/api/v1/files?path=src&snapshot_id={pin}")),
        (
            "tree",
            format!("/api/v1/tree?path=src&depth=1&snapshot_id={pin}"),
        ),
        (
            "include",
            format!(
                "/api/v1/include?path={}&line=0&target=decl.h&quoted=true&snapshot_id={pin}",
                query_encode("src/c_scope.c")
            ),
        ),
        (
            "file_symbols",
            format!(
                "/api/v1/file/symbols?path={}&snapshot_id={pin}",
                query_encode("src/c_scope.c")
            ),
        ),
        (
            "xref_spans",
            format!(
                "/api/v1/xref/spans?path={}&snapshot_id={pin}",
                query_encode("src/c_scope.c")
            ),
        ),
        ("relationships", relationships_url(&fx.gen_a, symbol_a)),
        (
            "tree_descendants",
            format!("/api/v1/tree/descendants?snapshot_id={pin}&directory=src"),
        ),
        (
            "file_find",
            format!(
                "/api/v1/file/find?snapshot_id={pin}&path={}&needle=return",
                query_encode("src/c_scope.c")
            ),
        ),
        (
            "files_prefix",
            format!("/api/v1/files/prefix?snapshot_id={pin}&prefix=src/"),
        ),
        (
            "files_basename",
            format!("/api/v1/files/basename?snapshot_id={pin}&basename=c_scope.c"),
        ),
        (
            "files_basename_prefix",
            format!("/api/v1/files/basename-prefix?snapshot_id={pin}&prefix=c_sc"),
        ),
        ("symbols_name_prefix", name_prefix_url.clone()),
        ("symbols_location", location_url.clone()),
        ("symbols_name_substring", substring_url.clone()),
        ("symbols_name_qualified", qualified_shared_url.clone()),
    ];
    assert_eq!(mounted.len(), 22);
    for (label, uri) in &mounted {
        assert_ne!(
            oneshot_status(new_qualified_router(Arc::clone(&service)), "GET", uri).await,
            StatusCode::NOT_FOUND,
            "new constructor route {label} must be mounted"
        );
    }
    for unmounted in [
        "/api/v1/file/history?snapshot_id=x&path=src/c_scope.c",
        "/api/v1/directory/history",
        "/api/v1/file/diff",
        "/api/v1/search/ast?q=shared_qualified",
        "/api/v1/context",
        "/api/v1/health",
        "/api/v1/status",
        "/api/v1/stats",
        "/api/v1/capabilities",
        "/api/v1/workspace",
        "/api/v1/snapshots",
        "/api/v1/symbols/name-qualified-extra?container=x&name=shared_qualified",
        "/api/v1/symbols/name-substring-extra?snapshot_id=x&substring=x",
        "/api/v1/symbols/location-extra?snapshot_id=x&symbol_id=1",
    ] {
        assert_eq!(
            oneshot_status(new_qualified_router(Arc::clone(&service)), "GET", unmounted).await,
            StatusCode::NOT_FOUND,
            "{unmounted}"
        );
    }

    // Zero search deadline constructor does not affect qualified or any
    // previous no-deadline route; search itself remains typed 504.
    for (label, url) in no_deadline_route_urls(
        &fx.gen_a,
        symbol_a,
        &qualified_shared_url,
        &substring_url,
        &name_prefix_url,
        &location_url,
    ) {
        let (status, route_payload, _) = if label == "symbols_name_substring" {
            parity_get(zero_port, default_sub_port, &url).await
        } else if label == "tree_descendants" || label == "symbols_name_qualified" {
            parity_get(zero_port, normal_port, &url).await
        } else {
            parity_get(zero_port, default_a_port, &url).await
        };
        assert_eq!(status, 200, "{label}: {route_payload}");
    }
    let search_url = format!(
        "/api/v1/search?q={}&snapshot_id={pin}",
        query_encode("shared_qualified")
    );
    let (status, normal_search, _) = parity_get(normal_port, default_a_port, &search_url).await;
    assert_eq!(status, 200, "{normal_search}");
    let before = service.admission_stats();
    let (status, _headers, error, _) = http_json(zero_port, "GET", &search_url).await;
    assert_eq!(status, 504, "{error}");
    assert_error_envelope(status, &error, 504, "search_deadline_exceeded");
    let after = service.admission_stats();
    assert_eq!(
        after.executions_started_total,
        before.executions_started_total + 1
    );
    assert_eq!(
        after.executions_finished_total,
        before.executions_finished_total + 1
    );
    assert_eq!(after.executing_now, 0);
    assert_eq!(after.in_flight_now, 0);
    assert_eq!(after.available_permits, service.max_concurrent_requests());
    let (status, zero_after, _) =
        parity_get(zero_port, default_a_port, &qualified_shared_url).await;
    assert_eq!(status, 200, "{zero_after}");
    assert_eq!(zero_after, payload);

    // Strict four-param query validation, once decoding, empty/missing/NUL/
    // oversized container/name and limit boundaries; exact same-gen parity.
    let mut bad_urls: Vec<String> = Vec::new();
    for raw_bad in [
        format!("{ENDPOINT}?container=WidgetA&name=old_qual_name"),
        format!("{ENDPOINT}?snapshot_id={pin}&name=old_qual_name"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=&name=old_qual_name"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name="),
        format!("{ENDPOINT}?snapshot_id=&container=WidgetA&name=old_qual_name"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=Widget%00A&name=old_qual_name"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old%00_qual_name"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&limit=0"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&limit=101"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&limit=999"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&limit=abc"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&limit=%2B1"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&limit=1.0"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&limit=-1"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&limit=%201"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&limit=%EF%BC%91"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&limit="),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&limit=999999999999999999999999999999"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&unknown=1"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&offset=1"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&cursor=x"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&substring=x"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&prefix=x"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&path=a.c"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&max%5Flimit=1"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&%70ath=x"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&work=1"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&container=WidgetA&name=old_qual_name"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&name=old_qual_name"),
        format!("{ENDPOINT}?snapshot_id={pin}&snapshot_id={pin}&container=WidgetA&name=old_qual_name"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&limit=1&limit=2"),
        format!("{ENDPOINT}?snapshot_id={pin}&%63ontainer=WidgetA&container=WidgetA&name=old_qual_name"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&%6Eame=old_qual_name&name=old_qual_name"),
        format!("{ENDPOINT}?snapshot_id={pin}&%73napshot_id={pin}&container=WidgetA&name=old_qual_name"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&%6Cimit=1&limit=2"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=bad%ZZ"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=%FF&name=old_qual_name"),
        format!("{ENDPOINT}?snapshot_id=%FF&container=WidgetA&name=old_qual_name"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=%E4%B8&name=old_qual_name"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&limit=1%ZZ"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&%ZZ=1"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&%FF=1"),
        // Pin/empty priority: missing/empty pin is 400 before business checks.
        format!("{ENDPOINT}?container=WidgetA&name=old_qual_name&limit=0"),
        format!("{ENDPOINT}?snapshot_id=&container=WidgetA&name=old_qual_name&limit=0"),
        format!("{ENDPOINT}?snapshot_id=&snapshot_id={pin}&container=WidgetA&name=old_qual_name"),
        format!("{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&limit=0"),
        // Oversized container/name independently (4097 ASCII / 4098 CJK bytes).
        qualified_url(
            Some(&fx.gen_a),
            Some(&"c".repeat(MAX_SYMBOL_QUALIFIED_BYTES + 1)),
            Some("old_qual_name"),
            Some("20"),
            "",
        ),
        qualified_url(
            Some(&fx.gen_a),
            Some(&long_q_cjk_4098()),
            Some("old_qual_name"),
            Some("20"),
            "",
        ),
        qualified_url(
            Some(&fx.gen_a),
            Some("WidgetA"),
            Some(&"n".repeat(MAX_SYMBOL_QUALIFIED_BYTES + 1)),
            Some("20"),
            "",
        ),
        qualified_url(
            Some(&fx.gen_a),
            Some("WidgetA"),
            Some(&long_q_cjk_4098()),
            Some("20"),
            "",
        ),
    ] {
        bad_urls.push(raw_bad);
    }
    for target in &bad_urls {
        let (status, error, _) = parity_get(normal_port, default_a_port, target).await;
        assert_eq!(status, 400, "{target}: {error}");
        assert_error_envelope(status, &error, 400, "bad_request");
        assert!(error.get("entries").is_none(), "{target}: {error}");
        assert!(error.get("outcome").is_none(), "{target}: {error}");
        assert!(error.get("work").is_none(), "{target}: {error}");
    }
    // Valid 4096-byte container/name boundaries and literal slash/backslash.
    for (container, name, limit) in [
        (long_q_ascii(b'c'), long_q_ascii(b'n'), 20),
        (long_q_cjk_4096(), long_q_cjk_4096(), 20),
        ("/".to_string(), "\\".to_string(), 20),
    ] {
        let url = qualified_url(
            Some(&fx.gen_a),
            Some(&container),
            Some(&name),
            Some("20"),
            "",
        );
        let _ = assert_qualified_payload_from_url(
            normal_port,
            default_a_port,
            &fx.index,
            &fx.gen_a,
            &url,
            &container,
            &name,
            limit,
            Some(&searcher_a),
        )
        .await;
    }
    // Long zero-padded numeric limits parse numerically, never clamp.
    let long_zeros = "0".repeat(5000);
    for (raw_limit, effective) in [
        ("00020".to_string(), 20usize),
        (format!("{long_zeros}20"), 20),
        ("000100".to_string(), 100),
        (format!("{long_zeros}100"), 100),
    ] {
        let url = qualified_url(
            Some(&fx.gen_a),
            Some("WidgetA"),
            Some("old_qual_name"),
            Some(&raw_limit),
            "",
        );
        let (effective_payload, _, _) = assert_qualified_payload_from_url(
            normal_port,
            default_a_port,
            &fx.index,
            &fx.gen_a,
            &url,
            "WidgetA",
            "old_qual_name",
            effective,
            Some(&searcher_a),
        )
        .await;
        assert_eq!(effective_payload["limit"], effective);
    }
    for raw_limit in [
        format!("{long_zeros}0"),
        format!("{long_zeros}101"),
        format!("{long_zeros}999999999999999999999999999999"),
    ] {
        let target = format!(
            "{ENDPOINT}?snapshot_id={pin}&container=WidgetA&name=old_qual_name&limit={raw_limit}"
        );
        let (status, error, _) = parity_get(normal_port, default_a_port, &target).await;
        assert_eq!(status, 400, "{target}: {error}");
        assert_error_envelope(status, &error, 400, "bad_request");
    }

    // Wrong/nonresident/padded/whitespace/old pins are 409 before business
    // validation, no cold-load/CURRENT fallback; strict query errors precede pin.
    let load_before = service.registry_status().load_attempts_total;
    for wrong_pin in [
        "CURRENT",
        "unknown",
        "   ",
        "\t",
        &format!("  {}  ", fx.gen_a),
        &format!("{}\n", fx.gen_a),
        &fx.gen_c,
    ] {
        for suffix in [
            "&container=WidgetA&name=old_qual_name&limit=10".to_string(),
            "&container=&name=old_qual_name&limit=0".to_string(),
            "&limit=0".to_string(),
            "&container=WidgetA%00&name=old_qual_name&limit=0".to_string(),
            "&container=WidgetA&name=%00&limit=0".to_string(),
            String::new(),
        ] {
            let url = format!("{ENDPOINT}?snapshot_id={}{suffix}", query_encode(wrong_pin));
            let error =
                parity_typed_error(normal_port, default_a_port, &url, 409, "snapshot_mismatch")
                    .await;
            assert!(error.get("entries").is_none(), "{url}: {error}");
            assert!(error.get("outcome").is_none(), "{url}: {error}");
            assert!(error.get("work").is_none(), "{url}: {error}");
        }
    }
    assert_eq!(
        service.registry_status().load_attempts_total,
        load_before,
        "nonresident/wrong pin must never cold-load"
    );
    for raw_bad in [
        format!("{ENDPOINT}?snapshot_id=wrong&container=WidgetA&name=old_qual_name&unknown=1"),
        format!(
            "{ENDPOINT}?snapshot_id=wrong&container=WidgetA&name=old_qual_name&container=WidgetA"
        ),
        format!("{ENDPOINT}?snapshot_id=wrong&container=WidgetA&name=%ZZ"),
        format!("{ENDPOINT}?snapshot_id=wrong&%FF=1"),
    ] {
        let (status, error, _) = parity_get(normal_port, default_a_port, &raw_bad).await;
        assert_eq!(status, 400, "{raw_bad}: {error}");
        assert_error_envelope(status, &error, 400, "bad_request");
    }

    // HEAD explicitly 405 + Allow GET + empty body; zero query extraction/
    // admission; POST/PUT/DELETE/PATCH/OPTIONS 405; following GET unchanged.
    let before_head = service.admission_stats();
    for target in [
        qualified_shared_url.clone(),
        qualified_url(Some(&fx.gen_a), Some(""), Some(""), Some("0"), ""),
        format!("{ENDPOINT}?snapshot_id=wrong&container=%ZZ&name=old_qual_name&unknown=1"),
    ] {
        let (status, headers, head_body) = http_raw(normal_port, "HEAD", &target).await;
        assert_eq!(status, 405, "{target}");
        assert_eq!(header_value(&headers, "allow"), Some("GET"));
        assert!(head_body.is_empty());
    }
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_head.executions_started_total
    );
    assert_eq!(
        service.admission_stats().queue_entries_total,
        before_head.queue_entries_total
    );
    for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
        let (status, _headers, _body) = http_raw(normal_port, method, &qualified_shared_url).await;
        assert_eq!(status, 405, "{method}");
    }
    let (status, after_head, _) =
        parity_get(normal_port, default_a_port, &qualified_shared_url).await;
    assert_eq!(status, 200, "{after_head}");
    assert_eq!(after_head, payload);

    // Default standalone disabled behavior/HEAD/capabilities and enabled
    // capabilities remain unchanged; retained opt-in does not flip flags.
    let (disabled_status, _disabled_headers, disabled_payload, _disabled_body) =
        http_json(disabled_port, "GET", &qualified_shared_url).await;
    assert_eq!(disabled_status, 409, "{disabled_payload}");
    assert_error_envelope(
        disabled_status,
        &disabled_payload,
        409,
        "symbol_name_qualified_unavailable",
    );
    assert!(disabled_payload.get("entries").is_none());
    assert!(disabled_payload.get("outcome").is_none());
    assert!(disabled_payload.get("work").is_none());
    for target in [
        qualified_shared_url.clone(),
        format!("{ENDPOINT}?snapshot_id=wrong&container=%ZZ&name=x&limit=999"),
    ] {
        let (status, headers, head_body) = http_raw(disabled_port, "HEAD", &target).await;
        assert_eq!(status, 405, "{target}");
        assert_eq!(header_value(&headers, "allow"), Some("GET"));
        assert!(head_body.is_empty());
    }
    for (port, enabled) in [(disabled_port, false), (default_a_port, true)] {
        let (status, _headers, caps_body) = http_raw(port, "GET", "/api/v1/capabilities").await;
        assert_eq!(status, 200);
        let caps: Value = serde_json::from_slice(&caps_body).unwrap();
        let endpoints = caps["endpoints"].as_array().unwrap();
        assert!(endpoints.iter().any(|endpoint| endpoint == ENDPOINT));
        assert_eq!(caps["features"]["symbol_name_qualified_top_k"], enabled);
        assert_eq!(caps["symbol_name_qualified"]["enabled"], enabled);
        assert_eq!(caps["symbol_name_qualified"]["loopback_only"], true);
        assert_eq!(
            caps["symbol_name_qualified"]["scan_row_budget"],
            MAX_SYMBOL_QUALIFIED_SCAN_ROWS
        );
        assert_eq!(
            caps["symbol_name_qualified"]["covers_large_index_full_scan"],
            false
        );
        assert_eq!(
            caps["symbol_name_qualified"]["outcome_after_budget_exhausted"],
            "unknown"
        );
        assert_eq!(
            caps["symbol_name_qualified"]["missing_qualification_metadata_is_not_no_match"],
            true
        );
        let limitation = caps["symbol_name_qualified"]["limitation"]
            .as_str()
            .unwrap();
        assert!(limitation.contains("4096"), "{limitation}");
        assert!(limitation.contains("budget_exhausted"), "{limitation}");
        assert!(
            limitation.contains("missing_qualification_metadata"),
            "{limitation}"
        );
        assert_eq!(
            caps["limits"]["symbol_name_qualified_limit_default"],
            DEFAULT_SYMBOL_QUALIFIED_LIMIT
        );
        assert_eq!(
            caps["limits"]["symbol_name_qualified_limit_max"],
            MAX_SYMBOL_QUALIFIED_LIMIT
        );
        assert_eq!(
            caps["limits"]["symbol_name_qualified_max_bytes"],
            MAX_SYMBOL_QUALIFIED_BYTES
        );
        assert_eq!(
            caps["limits"]["symbol_name_qualified_scan_rows"],
            MAX_SYMBOL_QUALIFIED_SCAN_ROWS
        );
        assert_eq!(caps["features"]["symbol_name_prefix_top_k"], true);
        assert_eq!(caps["features"]["symbol_location_by_id"], true);
        assert_eq!(caps["limits"]["symbols_limit_max"], 500);
    }
    let (status, old_symbols, _) = parity_get(
        normal_port,
        default_a_port,
        &format!("/api/v1/symbols?name=shared_qualified&snapshot_id={pin}"),
    )
    .await;
    assert_eq!(status, 200, "{old_symbols}");
    assert!(!old_symbols["symbols"].as_array().unwrap().is_empty());

    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(normal_server).await;
    stop_router(zero_server).await;
    stop_router(default_a).await;
    stop_router(default_sub).await;
    stop_router(disabled_server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_symbols_name_qualified_queue_saturation_timeout_queued_rst_and_recovery_over_real_tcp(
) {
    let fx = QualifiedFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 1, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) = start_router(new_qualified_router(Arc::clone(&service))).await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a, true).await;
    let a_url = qualified_url(
        Some(&fx.gen_a),
        Some("WidgetA"),
        Some("old_qual_name"),
        Some("10"),
        "",
    );
    let b_url = qualified_url(
        Some(&fx.gen_b),
        Some("WidgetB"),
        Some("new_qual_name"),
        Some("10"),
        "",
    );
    let c_url = qualified_url(
        Some(&fx.gen_c),
        Some("WidgetB"),
        Some("newer_qual_name"),
        Some("10"),
        "",
    );
    let invalid_urls = [
        qualified_url(
            Some(&fx.gen_a),
            Some(""),
            Some("old_qual_name"),
            Some("20"),
            "",
        ),
        qualified_url(Some(&fx.gen_a), Some("WidgetA"), Some(""), Some("20"), ""),
        qualified_url(
            Some(&fx.gen_a),
            Some("WidgetA"),
            Some("old_qual_name"),
            Some("0"),
            "",
        ),
        qualified_url(
            Some(&fx.gen_a),
            Some("WidgetA"),
            Some("old_qual_name"),
            Some("101"),
            "",
        ),
        qualified_url(
            Some(&fx.gen_a),
            Some("WidgetA\u{0}"),
            Some("old_qual_name"),
            Some("20"),
            "",
        ),
        qualified_url(
            Some(&fx.gen_a),
            Some("WidgetA"),
            Some("old_qual\u{0}_name"),
            Some("20"),
            "",
        ),
    ];
    let unknown_url = format!(
        "{ENDPOINT}?snapshot_id={}&container=WidgetA&name=old_qual_name&unknown=1",
        query_encode(&fx.gen_a)
    );
    let duplicate_url = format!(
        "{ENDPOINT}?snapshot_id={}&container=WidgetA&container=WidgetA&name=old_qual_name",
        query_encode(&fx.gen_a)
    );
    let malformed_url = format!(
        "{ENDPOINT}?snapshot_id={}&container=WidgetA&name=%ZZ",
        query_encode(&fx.gen_a)
    );
    let missing_pin_url = format!("{ENDPOINT}?container=WidgetA&name=old_qual_name&limit=20");
    let empty_pin_url =
        format!("{ENDPOINT}?snapshot_id=&container=WidgetA&name=old_qual_name&limit=20");
    let nonresident_c_invalid_url =
        qualified_url(Some(&fx.gen_c), Some(""), Some(""), Some("0"), "");

    // Prime exact server payloads/bytes before holding the worker.
    let (prime_status, _headers, expected_a, expected_a_body) =
        http_json(port, "GET", &a_url).await;
    assert_eq!(prime_status, 200, "{expected_a}");
    let _ = assert_qualified_payload_matches_oracle(
        &expected_a,
        &fx.index,
        &fx.gen_a,
        "WidgetA",
        "old_qual_name",
        10,
    );
    let (prime_status, _headers, expected_b, _) = http_json(port, "GET", &b_url).await;
    assert_eq!(prime_status, 200, "{expected_b}");
    let _ = assert_qualified_payload_matches_oracle(
        &expected_b,
        &fx.index,
        &fx.gen_b,
        "WidgetB",
        "new_qual_name",
        10,
    );

    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let holder_started = service.admission_stats().executions_started_total;
    let holder_queue = service.admission_stats().queue_entries_total;
    for (url, expected_status, expected_code) in [
        (&unknown_url, 400, "bad_request"),
        (&duplicate_url, 400, "bad_request"),
        (&malformed_url, 400, "bad_request"),
        (&missing_pin_url, 400, "bad_request"),
        (&empty_pin_url, 400, "bad_request"),
        (&nonresident_c_invalid_url, 409, "snapshot_mismatch"),
        (
            &qualified_url(Some("   "), Some(""), Some(""), Some("0"), ""),
            409,
            "snapshot_mismatch",
        ),
    ] {
        let _ = assert_typed_error(port, "GET", url, expected_status, expected_code).await;
        let stats = service.admission_stats();
        assert_eq!(stats.executions_started_total, holder_started, "{url}");
        assert_eq!(stats.queue_entries_total, holder_queue, "{url}");
        assert_eq!(service.status().waiting_queued_requests, 0, "{url}");
    }

    let mut current_holder = Some((holder, release_holder));
    for (case_index, url) in invalid_urls.iter().enumerate() {
        let (case_holder, case_release) = current_holder.take().unwrap();
        let default_body = {
            let (default_status, _default_headers, default_payload, default_body) =
                http_json(default_a_port, "GET", url).await;
            assert_eq!(default_status, 400, "{default_payload}");
            default_body
        };
        let queue_before = service.admission_stats().queue_entries_total;
        let executions_before = service.admission_stats().executions_started_total;
        let queued = {
            let url = url.clone();
            tokio::spawn(async move { http_json(port, "GET", &url).await })
        };
        wait_until(
            Duration::from_secs(5),
            || service.status().waiting_queued_requests >= 1,
            "resident invalid name-qualified request queued",
        )
        .await;
        assert_eq!(
            service.admission_stats().queue_entries_total,
            queue_before + 1,
            "{url}"
        );
        case_release.send(()).unwrap();
        case_holder.await.unwrap();
        let (status, _headers, body, raw_body) = queued.await.unwrap();
        assert_eq!(status, 400, "{url}: {body}");
        assert_error_envelope(status, &body, 400, "bad_request");
        assert_eq!(raw_body, default_body, "{url}: error bytes parity");
        assert_eq!(
            service.admission_stats().executions_started_total,
            executions_before + 1,
            "{url}"
        );
        wait_admission_idle(&service).await;
        if case_index + 1 < invalid_urls.len() {
            current_holder = Some(start_blocking_holder(Arc::clone(&service)).await);
        }
    }

    // Valid fixed A request queued behind held worker; default A->B switch
    // does not change captured generation; saturation returns 503 busy.
    let (holder2, release_holder2) = start_blocking_holder(Arc::clone(&service)).await;
    let holder2_started = service.admission_stats().executions_started_total;
    let queued_task = {
        let url = a_url.clone();
        tokio::spawn(async move { http_json(port, "GET", &url).await })
    };
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "HTTP name-qualified A request queued",
    )
    .await;
    let (sat_status, sat_headers, sat_error, _) = http_json(port, "GET", &a_url).await;
    assert_error_envelope(sat_status, &sat_error, 503, "busy");
    assert_eq!(header_value(&sat_headers, "retry-after"), Some("1"));
    assert!(
        sat_error["error"].as_str().unwrap().contains("saturated"),
        "{sat_error}"
    );
    assert_eq!(
        service.admission_stats().executions_started_total,
        holder2_started
    );
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    release_holder2.send(()).unwrap();
    holder2.await.unwrap();
    let (queued_status, _queued_headers, queued_payload, queued_body) = queued_task.await.unwrap();
    assert_eq!(queued_status, 200, "{queued_payload}");
    assert_eq!(queued_payload["snapshot_id"], fx.gen_a);
    assert_eq!(queued_payload, expected_a);
    assert_eq!(queued_body, expected_a_body);

    for url in &invalid_urls {
        let (status, payload, _) = parity_get(port, default_a_port, url).await;
        assert_eq!(status, 400, "{url}: {payload}");
        assert_error_envelope(status, &payload, 400, "bad_request");
    }

    // No idle connection: checkout occupies the generation pool's only reader.
    let prepared_a = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let checkout = prepared_a.acquire_checkout().unwrap();
    let admission_before_no_idle = service.admission_stats();
    let (status, headers, error, _) = http_json(port, "GET", &a_url).await;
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
    let (status, _headers, still_b, _) = http_json(port, "GET", &b_url).await;
    assert_eq!(status, 200, "{still_b}");
    assert_eq!(still_b, expected_b);
    drop(checkout);
    drop(prepared_a);
    let (status, _headers, recovered_a, _) = http_json(port, "GET", &a_url).await;
    assert_eq!(status, 200, "{recovered_a}");
    assert_eq!(recovered_a, expected_a);

    expect_queued_rst(&service, port, &a_url, &b_url).await;
    let (status, _headers, after_rst_b, _) = http_json(port, "GET", &b_url).await;
    assert_eq!(status, 200, "{after_rst_b}");
    assert_eq!(after_rst_b, expected_b);
    let (status, _headers, after_rst_a, _) = http_json(port, "GET", &a_url).await;
    assert_eq!(status, 200, "{after_rst_a}");
    assert_eq!(after_rst_a, expected_a);

    // Zero search deadline constructor: resident invalid input queues behind
    // a held worker and hits queue timeout 503 busy (NOT 504); after release
    // the same resident invalid input returns typed 400.
    let timeout_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_millis(150)),
    )
    .unwrap();
    drop(timeout_service.initialize_default(&fx.gen_a).unwrap());
    drop(timeout_service.pin_generation(&fx.gen_b).unwrap());
    let (timeout_port, timeout_server) = start_router(new_qualified_router_with_deadline(
        Arc::clone(&timeout_service),
        Duration::ZERO,
    ))
    .await;
    let (timeout_holder, release_timeout_holder) =
        start_blocking_holder(Arc::clone(&timeout_service)).await;
    let timeout_started = timeout_service.admission_stats().executions_started_total;
    let invalid_timeout = tokio::time::timeout(
        Duration::from_secs(5),
        http_json(timeout_port, "GET", &invalid_urls[0]),
    )
    .await
    .expect("queue timeout response must arrive");
    assert_error_envelope(invalid_timeout.0, &invalid_timeout.2, 503, "busy");
    assert_eq!(header_value(&invalid_timeout.1, "retry-after"), Some("1"));
    assert!(invalid_timeout.2["error"]
        .as_str()
        .unwrap()
        .contains("queue exceeded"));
    let timeout_stats = timeout_service.admission_stats();
    assert_eq!(timeout_stats.executions_started_total, timeout_started);
    assert_eq!(timeout_stats.queue_timeouts_total, 1);
    assert_eq!(timeout_stats.waiting_now, 0);
    release_timeout_holder.send(()).unwrap();
    timeout_holder.await.unwrap();
    wait_admission_idle(&timeout_service).await;
    let (status, invalid_payload, _) =
        parity_get(timeout_port, default_a_port, &invalid_urls[0]).await;
    assert_eq!(status, 400, "{invalid_payload}");
    assert_error_envelope(status, &invalid_payload, 400, "bad_request");
    let (timeout_holder2, release_timeout_holder2) =
        start_blocking_holder(Arc::clone(&timeout_service)).await;
    let timeout_started2 = timeout_service.admission_stats().executions_started_total;
    let valid_timeout = tokio::time::timeout(
        Duration::from_secs(5),
        http_json(timeout_port, "GET", &a_url),
    )
    .await
    .expect("valid queue timeout response must arrive");
    assert_error_envelope(valid_timeout.0, &valid_timeout.2, 503, "busy");
    assert_eq!(header_value(&valid_timeout.1, "retry-after"), Some("1"));
    assert!(valid_timeout.2["error"]
        .as_str()
        .unwrap()
        .contains("queue exceeded"));
    let timeout_stats2 = timeout_service.admission_stats();
    assert_eq!(timeout_stats2.executions_started_total, timeout_started2);
    assert_eq!(timeout_stats2.queue_timeouts_total, 2);
    release_timeout_holder2.send(()).unwrap();
    timeout_holder2.await.unwrap();
    wait_admission_idle(&timeout_service).await;
    let (status, _headers, timeout_b, _) = http_json(timeout_port, "GET", &b_url).await;
    assert_eq!(status, 200, "{timeout_b}");
    assert_eq!(timeout_b, expected_b);
    let (status, _headers, timeout_c, _) = http_json(timeout_port, "GET", &c_url).await;
    assert_eq!(status, 409, "nonresident C pin: {timeout_c}");

    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(timeout_service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(timeout_server).await;
    stop_router(default_a).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_symbols_name_qualified_body_gate_head_direct_drop_and_rst_ownership_release()
{
    let fx = QualifiedFixture::new();
    let held_url = qualified_url(
        Some(&fx.gen_a),
        Some("WidgetA"),
        Some("old_qual_name"),
        Some("10"),
        "",
    );
    let b_url = qualified_url(
        Some(&fx.gen_b),
        Some("WidgetB"),
        Some("new_qual_name"),
        Some("10"),
        "",
    );
    let c_url = qualified_url(
        Some(&fx.gen_c),
        Some("WidgetB"),
        Some("newer_qual_name"),
        Some("10"),
        "",
    );
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let gate = BodyGate::new();
    let app = new_qualified_router(Arc::clone(&service)).layer(
        axum::middleware::from_fn_with_state(gate.clone(), gate_qualified_body_first_frame),
    );
    let (port, server) = start_router(app).await;
    let (normal_status, normal_headers, normal_payload, normal_body) =
        http_json(port, "GET", &held_url).await;
    assert_eq!(normal_status, 200, "{normal_payload}");
    assert_eq!(
        header_value(&normal_headers, "content-type"),
        Some("application/json")
    );
    let _ = assert_qualified_payload_matches_oracle(
        &normal_payload,
        &fx.index,
        &fx.gen_a,
        "WidgetA",
        "old_qual_name",
        10,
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
        .expect("gated name-qualified response must produce its first body frame");
    let stats = service.admission_stats();
    assert_eq!(stats.in_flight_now, 0);
    assert_eq!(stats.executing_now, 0);
    assert_eq!(stats.available_permits, service.max_concurrent_requests());
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let (status, _headers, b_payload, _) = http_json(port, "GET", &b_url).await;
    assert_eq!(status, 200, "{b_payload}");
    let _ = assert_qualified_payload_matches_oracle(
        &b_payload,
        &fx.index,
        &fx.gen_b,
        "WidgetB",
        "new_qual_name",
        10,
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

    let before_head = service.admission_stats();
    let (head_status, head_headers, head_body) = http_raw(port, "HEAD", &held_url).await;
    assert_eq!(head_status, 405);
    assert_eq!(header_value(&head_headers, "allow"), Some("GET"));
    assert!(head_body.is_empty());
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_head.executions_started_total
    );
    assert_eq!(
        service.admission_stats().queue_entries_total,
        before_head.queue_entries_total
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
    .expect("draining gated name-qualified response must complete")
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
        "A release after gated name-qualified body drain",
    )
    .await;
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (status, _headers, c_payload, _) = http_json(port, "GET", &c_url).await;
    assert_eq!(status, 200, "{c_payload}");
    let _ = assert_qualified_payload_matches_oracle(
        &c_payload,
        &fx.index,
        &fx.gen_c,
        "WidgetB",
        "newer_qual_name",
        10,
    );
    wait_until(
        Duration::from_secs(10),
        || matches!(service.release_resident(&fx.gen_c), Ok(true)),
        "C release after ordinary GET drain",
    )
    .await;
    wait_admission_idle(&service).await;
    assert_eq!(service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;

    // Direct Router unpolled Response drop releases ownership only on drop.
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
        new_qualified_router_with_deadline(Arc::clone(&direct_service), Duration::from_secs(5));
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
    let (status, _headers, direct_c, _) = http_json(direct_port, "GET", &c_url).await;
    assert_eq!(status, 200, "{direct_c}");
    let _ = assert_qualified_payload_matches_oracle(
        &direct_c,
        &fx.index,
        &fx.gen_c,
        "WidgetB",
        "newer_qual_name",
        10,
    );
    assert_eq!(direct_service.history_stats().active_sessions, 0);
    stop_router(direct_server).await;

    // Zero-linger client RST at the body gate releases A only after RST.
    let rst_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(rst_service.initialize_default(&fx.gen_a).unwrap());
    drop(rst_service.pin_generation(&fx.gen_b).unwrap());
    let rst_gate = BodyGate::new();
    let rst_app = new_qualified_router(Arc::clone(&rst_service)).layer(
        axum::middleware::from_fn_with_state(rst_gate.clone(), gate_qualified_body_first_frame),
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
        .expect("round2 gated name-qualified response must produce first body frame");
    rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after zero-linger client RST at name-qualified body gate",
    )
    .await;
    drop(rst_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _headers, rst_c, _) = http_json(rst_port, "GET", &c_url).await;
    assert_eq!(status, 200, "{rst_c}");
    let _ = assert_qualified_payload_matches_oracle(
        &rst_c,
        &fx.index,
        &fx.gen_c,
        "WidgetB",
        "newer_qual_name",
        10,
    );
    assert_eq!(rst_service.history_stats().active_sessions, 0);
    assert_eq!(rst_service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(rst_server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_symbols_name_qualified_storage_failure_is_sanitized_500() {
    let fx = QualifiedFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    let (port, server) = start_router(new_qualified_router(Arc::clone(&service))).await;
    let (default_port, default_server) = start_default_http(&fx.index, &fx.gen_a, true).await;
    let url = qualified_url(
        Some(&fx.gen_a),
        Some("WidgetA"),
        Some("old_qual_name"),
        Some("10"),
        "",
    );
    // Real reachable storage failure: delete symbols table after pools open.
    {
        let conn = Connection::open(db_path(&fx.index, &fx.gen_a)).unwrap();
        conn.execute_batch("DROP TABLE symbols;").unwrap();
    }
    let (status, headers, body) = parity_raw(port, default_port, "GET", &url).await;
    assert_eq!(status, 500, "{}", String::from_utf8_lossy(&body));
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json")
    );
    let error: Value = serde_json::from_slice(&body).unwrap();
    assert_error_envelope(status, &error, 500, "internal");
    let message = error["error"].as_str().unwrap();
    assert!(!message.contains("symbols"), "{error}");
    assert!(!message.contains("no such table"), "{error}");
    assert!(!message.contains("sqlite"), "{error}");
    assert!(!message.to_ascii_lowercase().contains("select"), "{error}");
    assert!(!message.contains("index.sqlite"), "{error}");
    assert!(
        !message.contains(&fx.index.display().to_string()),
        "{error}"
    );
    assert!(error.get("entries").is_none(), "{error}");
    assert!(error.get("outcome").is_none(), "{error}");
    assert!(error.get("work").is_none(), "{error}");
    assert_eq!(service.history_stats().active_sessions, 0);
    stop_router(server).await;
    stop_router(default_server).await;
}
