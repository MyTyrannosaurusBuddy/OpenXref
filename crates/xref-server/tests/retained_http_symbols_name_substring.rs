//! Retained opt-in fixed-generation HTTP tests for `GET /api/v1/symbols/name-substring` (#230).
//!
//! Explicit 21-route retained constructor over real Git A/B/C fixed generations
//! and explicitly distinguished injected SQLite metadata; independent raw
//! SQLite literal-substring/4096-budget/K+1 oracle; same-generation enabled
//! default HTTP byte parity; complete/truncated/budget_exhausted states and
//! 4096/4097 cursor boundary; strict three-parameter query and raw-pin
//! semantics; old 34 constructor route sets and new 21-route exact set;
//! disabled default serve/capabilities unchanged; real TCP queue/timeout/
//! queued RST/no-idle; deterministic body-gate/HEAD/direct-drop/RST ownership
//! release and sanitized storage 500.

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

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{
    SearcherPool, DEFAULT_SYMBOL_SUBSTRING_LIMIT, MAX_SYMBOL_SUBSTRING_BYTES,
    MAX_SYMBOL_SUBSTRING_LIMIT, MAX_SYMBOL_SUBSTRING_SCAN_ROWS,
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

const ENDPOINT: &str = "/api/v1/symbols/name-substring";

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
        &["config", "user.email", "retained-substring@example.com"],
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

fn new_substring_router(service: Arc<RetainedService>) -> axum::Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_router(service)
}

fn new_substring_router_with_deadline(
    service: Arc<RetainedService>,
    deadline: Duration,
) -> axum::Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_router_with_deadline(service, deadline)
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

async fn gate_symbol_location_body_first_frame(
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

fn substring_url(
    snapshot_id: Option<&str>,
    substring: Option<&str>,
    limit: Option<&str>,
    extra: &str,
) -> String {
    let mut params: Vec<String> = Vec::new();
    if let Some(snapshot_id) = snapshot_id {
        params.push(format!("snapshot_id={}", query_encode(snapshot_id)));
    }
    if let Some(substring) = substring {
        params.push(format!("substring={}", query_encode(substring)));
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
    name_substring_url: &str,
    name_prefix_url: &str,
    location_url: &str,
) -> Vec<(&'static str, String)> {
    let pin = query_encode(generation);
    vec![
        ("files", format!("/api/v1/files?path=src&snapshot_id={pin}")),
        (
            "symbols",
            format!("/api/v1/symbols?name=shared_name&snapshot_id={pin}"),
        ),
        (
            "tree",
            format!("/api/v1/tree?path=src&depth=1&snapshot_id={pin}"),
        ),
        (
            "include",
            format!(
                "/api/v1/include?path={}&line=0&target=decl.h&quoted=true&snapshot_id={pin}",
                query_encode("src/dual_a.c")
            ),
        ),
        (
            "file_symbols",
            format!(
                "/api/v1/file/symbols?path={}&snapshot_id={pin}",
                query_encode("src/dual_a.c")
            ),
        ),
        (
            "xref_spans",
            format!(
                "/api/v1/xref/spans?path={}&snapshot_id={pin}",
                query_encode("src/dual_a.c")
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
                query_encode("src/dual_a.c")
            ),
        ),
        (
            "files_prefix",
            format!("/api/v1/files/prefix?snapshot_id={pin}&prefix=src/"),
        ),
        (
            "files_basename",
            format!("/api/v1/files/basename?snapshot_id={pin}&basename=dual_a.c"),
        ),
        (
            "files_basename_prefix",
            format!("/api/v1/files/basename-prefix?snapshot_id={pin}&prefix=dual"),
        ),
        ("symbols_name_prefix", name_prefix_url.to_string()),
        ("symbols_location", location_url.to_string()),
        ("symbols_name_substring", name_substring_url.to_string()),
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
        "queued name-substring RST request waiting",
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
        "queued name-substring RST cancellation cleanup",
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
    body: Value,
    scanned_rows: usize,
    matches_seen: usize,
    truncated: bool,
    budget_exhausted: bool,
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

fn oracle_page(index: &Path, gen: &str, substring: &str, limit: usize) -> OraclePage {
    let mut rows = raw_sqlite_symbols(index, gen);
    rows.sort_by(|a, b| {
        a.name
            .as_bytes()
            .cmp(b.name.as_bytes())
            .then_with(|| a.symbol_id.cmp(&b.symbol_id))
    });
    let total_rows = rows.len();
    let mut entries: Vec<OracleEntry> = Vec::new();
    let mut scanned_rows = 0usize;
    let mut matches_seen = 0usize;
    let mut truncated = false;
    let mut budget_exhausted = false;
    let mut broke = false;
    for row in rows.iter().take(MAX_SYMBOL_SUBSTRING_SCAN_ROWS) {
        scanned_rows += 1;
        if row.name.contains(substring) {
            matches_seen += 1;
            if entries.len() == limit {
                truncated = true;
                broke = true;
                break;
            }
            entries.push(row.clone());
        }
    }
    if !broke && total_rows >= MAX_SYMBOL_SUBSTRING_SCAN_ROWS {
        budget_exhausted = true;
    }
    let outcome = if truncated {
        "truncated"
    } else if budget_exhausted {
        "budget_exhausted"
    } else {
        "complete"
    };
    let entries_json: Vec<Value> = entries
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
    OraclePage {
        body: json!({
            "snapshot_id": gen,
            "substring": substring,
            "limit": limit,
            "entries": entries_json,
            "outcome": outcome,
        }),
        scanned_rows,
        matches_seen,
        truncated,
        budget_exhausted,
    }
}

fn assert_substring_shape(payload: &Value, expected_substring: &str, limit: usize) {
    let obj = payload.as_object().unwrap();
    let expected_top: BTreeSet<&str> = ["snapshot_id", "substring", "limit", "entries", "outcome"]
        .into_iter()
        .collect();
    assert_eq!(
        obj.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        expected_top
    );
    assert!(obj["snapshot_id"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(obj["substring"], expected_substring);
    assert_eq!(obj["limit"], limit);
    let outcome = obj["outcome"].as_str().unwrap();
    assert!(matches!(
        outcome,
        "complete" | "truncated" | "budget_exhausted"
    ));
    for forbidden in [
        "truncated",
        "complete",
        "total",
        "cursor",
        "next_cursor",
        "work",
        "location",
        "locations",
        "entries_count",
    ] {
        assert!(
            obj.get(forbidden).is_none(),
            "forbidden top field {forbidden} in {payload}"
        );
    }
    let entries = obj["entries"].as_array().unwrap();
    assert!(entries.len() <= limit, "{payload}");
    if outcome == "truncated" {
        assert_eq!(entries.len(), limit, "{payload}");
        assert!(!entries.is_empty(), "{payload}");
    }
    let entry_fields: BTreeSet<&str> = ["symbol_id", "name", "scheme", "kind", "lang", "container"]
        .into_iter()
        .collect();
    let mut previous: Option<(Vec<u8>, i64)> = None;
    for entry in entries {
        let record = entry.as_object().unwrap();
        assert_eq!(
            record.keys().map(String::as_str).collect::<BTreeSet<_>>(),
            entry_fields,
            "{entry}"
        );
        let symbol_id = entry["symbol_id"].as_i64().unwrap();
        let name = entry["name"].as_str().unwrap();
        assert!(
            name.contains(expected_substring),
            "name {name:?} does not contain literal substring {expected_substring:?}"
        );
        assert!(entry["scheme"].is_string(), "{entry}");
        assert!(entry["kind"].is_string(), "{entry}");
        assert!(entry["lang"].is_string(), "{entry}");
        assert!(
            entry["container"].is_null() || entry["container"].is_string(),
            "{entry}"
        );
        for forbidden in ["location", "path", "role", "work"] {
            assert!(record.get(forbidden).is_none(), "{entry}");
        }
        let key = (name.as_bytes().to_vec(), symbol_id);
        if let Some(previous) = &previous {
            assert!(
                previous < &key,
                "entries not strictly (name bytes,id) ascending: {previous:?} then {key:?}"
            );
        }
        previous = Some(key);
    }
}

async fn assert_substring_payload_from_url(
    port: u16,
    default_port: u16,
    index: &Path,
    gen: &str,
    url: &str,
    expected_substring: &str,
    limit: usize,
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
    assert_substring_shape(&payload, expected_substring, limit);
    let oracle = oracle_page(index, gen, expected_substring, limit);
    assert_eq!(payload, oracle.body, "{url}: oracle mismatch");
    (payload, body, oracle)
}

async fn assert_substring_page(
    port: u16,
    default_port: u16,
    index: &Path,
    gen: &str,
    substring: &str,
    limit: usize,
) -> (Value, Vec<u8>, OraclePage) {
    let url = substring_url(Some(gen), Some(substring), Some(&limit.to_string()), "");
    assert_substring_payload_from_url(port, default_port, index, gen, &url, substring, limit).await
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

fn inject_base_symbols(index: &Path, gen: &str, variant: &str) {
    let mut store = Store::open_rw(&db_path(index, gen)).unwrap();
    for index in 0..25 {
        let (scheme, lang, kind, container) = match index {
            0 => ("scip", "c", "external", Some("ns")),
            1 => ("l1", "cpp", "method", Some("ClassDup")),
            _ => ("l1", "c", "function", None),
        };
        add_symbol(
            &mut store,
            scheme,
            &format!("sub_dup_key_{variant}_{index:02}"),
            lang,
            "dup_needle",
            kind,
            container,
        );
    }
    for index in 0..7 {
        add_symbol(
            &mut store,
            "l1",
            &format!("sub_seven_key_{variant}_{index:02}"),
            "c",
            &format!("seven_needle_{index}"),
            "function",
            None,
        );
    }
    for index in 0..8 {
        add_symbol(
            &mut store,
            "l1",
            &format!("sub_eight_key_{variant}_{index:02}"),
            "c",
            &format!("eight_needle_{index}"),
            "function",
            None,
        );
    }
    for index in 0..100 {
        add_symbol(
            &mut store,
            "l1",
            &format!("sub_rank_key_{variant}_{index:03}"),
            "c",
            &format!("rank_needle_{index:03}"),
            "function",
            None,
        );
    }
    let extras = [
        ("c", "syn_alpha", "function", None),
        ("c", "syn_alpha_beta", "function", None),
        ("c", "syn_beta_alpha", "function", None),
        ("c", "syn_gamma_alpha_tail", "function", None),
        ("c", "syn_Alpha", "function", None),
        ("c", "syn_ALPHA", "function", None),
        ("c", "caf\u{e9}_middle", "function", None),
        ("c", "cafe\u{0301}_middle", "function", None),
        ("c", "cafeteria", "function", None),
        (
            "c",
            "\u{4e2d}\u{6587}_\u{540d}\u{5b57}_\u{4e2d}\u{95f4}",
            "function",
            Some("\u{6a21}\u{5757}"),
        ),
        ("c", "\u{4e2d}\u{6587}\u{540d}", "function", None),
        ("c", "\u{4e2d}\u{6587} \u{7a7a}\u{683c}", "function", None),
        ("c", "\u{4e2d}\u{6587}%_\u{5b57}\u{9762}", "function", None),
        ("c", "  spaces  ", "variable", None),
        ("c", "%_literal", "function", None),
        ("c", "%_next", "function", None),
        ("c", "a_b", "function", None),
        ("c", "a%b", "function", None),
        ("c", "axb", "function", None),
        ("c", "star*name", "function", None),
        ("c", "starXname", "function", None),
        ("cpp", "foo+bar", "function", Some("space")),
        ("cpp", "foo+bar2", "function", Some("space")),
        ("cpp", "operator++", "function", Some("ns\\space")),
        ("c", "double%", "function", None),
        ("c", "double%25", "function", None),
    ];
    for (index, (lang, name, kind, container)) in extras.into_iter().enumerate() {
        add_symbol(
            &mut store,
            "l1",
            &format!("sub_extra_key_{variant}_{index:02}"),
            lang,
            name,
            kind,
            container,
        );
    }
    // External placeholder identity with no location row (substring never joins
    // or filters by locations).
    store.upsert_external_symbol("scip", "ext_orphan").unwrap();
    // Same bare SQLite id across generations maps to different controlled
    // synthetic identities (not real Git source rows).
    let cross_name = format!("cross_needle_{variant}");
    store
        .conn()
        .execute(
            "INSERT INTO symbols(id,scheme,key,raw_symbol,lang,name,kind,container,origin,confidence) \
             VALUES(700001,'l1',?1,NULL,'c',?2,'function',NULL,'l1','heuristic')",
            rusqlite::params![format!("sub_cross_key_{variant}"), cross_name],
        )
        .unwrap();
}

fn git_show_optional(root: &Path, spec: &str) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .current_dir(root)
        .args(["show", spec])
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

fn scan_c_function_names(bytes: &[u8]) -> BTreeSet<String> {
    let text = String::from_utf8_lossy(bytes);
    let mut names = BTreeSet::new();
    let mut rest = text.as_ref();
    while let Some(position) = rest.find("int ") {
        let after = &rest[position + 4..];
        let name: String = after
            .chars()
            .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
            .collect();
        if !name.is_empty() && after[name.len()..].starts_with('(') {
            names.insert(name.clone());
        }
        let advance = position + 4 + name.len().max(1);
        rest = &rest[advance..];
    }
    names
}

fn raw_git_function_names(repo: &Path, commit: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for path in [
        "src/seed.c",
        "src/dual_a.c",
        "src/dual_b.c",
        "src/needle.c",
        "src/alpha.c",
        "src/rename.c",
        "src/b_only.c",
        "src/c_only.c",
    ] {
        if let Some(blob) = git_show_optional(repo, &format!("{commit}:{path}")) {
            names.extend(scan_c_function_names(&blob));
        }
    }
    names
}

struct SubstringFixture {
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

impl SubstringFixture {
    fn write_a(repo: &Path) {
        write_text(
            repo,
            "src/dual_a.c",
            "int shared_name(void) { return 1; }\n",
        );
        write_text(
            repo,
            "src/dual_b.c",
            "int shared_name(void) { return 2; }\n",
        );
        write_text(
            repo,
            "src/needle.c",
            "int needle_start(void) { return 1; }\n\
             int middle_needle_here(void) { return 2; }\n\
             int tail_needle(void) { return 3; }\n\
             int NoNeedle(void) { return 4; }\n\
             int keep_needle(void) { return 5; }\n",
        );
        write_text(
            repo,
            "src/alpha.c",
            "int alpha(void) { return 1; }\n\
             int alpha_beta(void) { return 2; }\n\
             int beta_alpha(void) { return 3; }\n",
        );
        write_text(repo, "src/rename.c", "int old_name(void) { return 1; }\n");
    }

    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let repo = root.join("repo");
        let index = root.join("index");
        init_repo(&repo);
        Self::write_a(&repo);
        let commit_a = commit_all(&repo, "substring A");
        let gen_a = build_generation(&repo, &index, &commit_a);
        inject_base_symbols(&index, &gen_a, "a");
        std::thread::sleep(Duration::from_millis(15));

        write_text(
            &repo,
            "src/dual_a.c",
            "int shared_name(void) { return 11; }\n",
        );
        write_text(
            &repo,
            "src/dual_b.c",
            "int shared_name(void) { return 12; }\n",
        );
        std::fs::remove_file(repo.join("src/rename.c")).unwrap();
        write_text(&repo, "src/rename.c", "int new_name(void) { return 2; }\n");
        write_text(
            &repo,
            "src/b_only.c",
            "int b_only_needle(void) { return 7; }\n",
        );
        let commit_b = commit_all(&repo, "substring B");
        let gen_b = build_generation(&repo, &index, &commit_b);
        inject_base_symbols(&index, &gen_b, "b");
        std::thread::sleep(Duration::from_millis(15));

        write_text(
            &repo,
            "src/dual_a.c",
            "int shared_name(void) { return 21; }\n",
        );
        write_text(
            &repo,
            "src/dual_b.c",
            "int shared_name(void) { return 22; }\n",
        );
        std::fs::remove_file(repo.join("src/rename.c")).unwrap();
        write_text(
            &repo,
            "src/rename.c",
            "int newer_name(void) { return 3; }\n",
        );
        write_text(
            &repo,
            "src/c_only.c",
            "int c_only_needle(void) { return 8; }\n",
        );
        let commit_c = commit_all(&repo, "substring C");
        let gen_c = build_generation(&repo, &index, &commit_c);
        inject_base_symbols(&index, &gen_c, "c");
        assert_ne!(gen_a, gen_b);
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_a, gen_c);

        // Dirty live worktree after clean C build: must never leak into any
        // pinned fixed-generation server.
        write_text(
            &repo,
            "src/dual_a.c",
            "int dirty_needle_live(void) { return 99; }\n",
        );
        write_text(
            &repo,
            "src/dirty_untracked.c",
            "int dirty_needle_untracked(void) { return 1; }\n",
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

fn sqlite_symbol_id_by_name(index: &Path, gen: &str, name: &str) -> i64 {
    let conn =
        Connection::open_with_flags(db_path(index, gen), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    conn.query_row(
        "SELECT id FROM symbols WHERE name=?1 ORDER BY id LIMIT 1",
        rusqlite::params![name],
        |row| row.get(0),
    )
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_symbols_name_substring_real_git_abc_oracle_parity_outcomes_and_dirty() {
    let fx = SubstringFixture::new();

    // Independent raw Git source names vs SQLite real rows; synthetic metadata
    // rows are explicitly distinguished (origin l1, absent from raw Git).
    for (gen, commit) in [
        (&fx.gen_a, &fx.commit_a),
        (&fx.gen_b, &fx.commit_b),
        (&fx.gen_c, &fx.commit_c),
    ] {
        let git_names = raw_git_function_names(&fx.repo, commit);
        for expected in ["shared_name", "needle_start", "keep_needle"] {
            assert!(git_names.contains(expected), "{gen}: {expected}");
        }
        let conn =
            Connection::open_with_flags(db_path(&fx.index, gen), OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
        let tree_names: BTreeSet<String> = {
            let mut stmt = conn
                .prepare("SELECT name FROM symbols WHERE origin='tree-sitter'")
                .unwrap();
            stmt.query_map([], |row| row.get::<_, String>(0))
                .unwrap()
                .map(|row| row.unwrap())
                .collect()
        };
        assert_eq!(tree_names, git_names, "{gen}: real Git source names");
        let synthetic_names: BTreeSet<String> = {
            let mut stmt = conn
                .prepare("SELECT name FROM symbols WHERE origin='l1' AND key LIKE 'sub_%'")
                .unwrap();
            stmt.query_map([], |row| row.get::<_, String>(0))
                .unwrap()
                .map(|row| row.unwrap())
                .collect()
        };
        assert!(synthetic_names.contains("dup_needle"), "{gen}");
        assert!(synthetic_names.contains("rank_needle_000"), "{gen}");
        assert!(
            synthetic_names.contains("cross_needle_a")
                || synthetic_names.contains("cross_needle_b")
                || synthetic_names.contains("cross_needle_c")
        );
        for synthetic in &synthetic_names {
            assert!(
                !git_names.contains(synthetic),
                "synthetic metadata name {synthetic} must not be a Git source name"
            );
        }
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
        let cross = manual
            .iter()
            .find(|entry| entry.symbol_id == 700_001)
            .expect("controlled cross generation id");
        assert_eq!(
            cross.name,
            format!("cross_needle_{}", fx.variant_for(gen)),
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
    let (port, server) = start_router(new_substring_router(Arc::clone(&service))).await;
    let (c_port, c_server) = start_router(new_substring_router(Arc::clone(&c_service))).await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a, true).await;
    let (default_b_port, default_b) = start_default_http(&fx.index, &fx.gen_b, true).await;
    let (default_c_port, default_c) = start_default_http(&fx.index, &fx.gen_c, true).await;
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
        for (substring, limit) in [
            ("needle", 100),
            ("needle", 20),
            ("needle", 1),
            ("rank_needle", 100),
            ("rank_needle", 99),
            ("seven_needle", 7),
            ("seven_needle", 6),
            ("seven_needle", 8),
            ("eight_needle", 7),
            ("eight_needle", 8),
            ("dup_needle", DEFAULT_SYMBOL_SUBSTRING_LIMIT),
            ("dup_needle", 24),
            ("dup_needle", 25),
            ("dup_needle", 100),
            ("shared", 10),
            ("needle_start", 10),
            ("needle_here", 10),
            ("tail_needle", 10),
            ("NoNeedle", 10),
            ("noneedle", 10),
            ("syn_alpha", 10),
            ("syn_Alpha", 10),
            ("syn_ALPHA", 10),
            ("syn_alpha_", 10),
            ("%_", 10),
            ("a_b", 10),
            ("a%b", 10),
            ("star*", 10),
            ("star", 10),
            ("foo+bar", 10),
            ("operator", 10),
            ("double%", 10),
            ("double%25", 10),
            ("  spaces  ", 10),
            (" ", 10),
            ("caf\u{e9}", 10),
            ("cafe\u{0301}", 10),
            ("cafeteria", 10),
            ("\u{4e2d}\u{6587}", 10),
            ("\u{4e2d}\u{6587}_", 10),
            ("\u{4e2d}\u{6587}%_", 10),
            ("ext_orphan", 10),
            ("no_such_substring_xyz", 20),
            ("old_name", 10),
            ("new_name", 10),
            ("newer_name", 10),
            ("b_only_needle", 10),
            ("c_only_needle", 10),
            ("cross_needle", 10),
            ("dirty_needle", 10),
        ] {
            assert_substring_page(
                retained_port,
                default_port,
                &fx.index,
                &gen,
                substring,
                limit,
            )
            .await;
        }

        let (needle_100, _, needle_info) =
            assert_substring_page(retained_port, default_port, &fx.index, &gen, "needle", 100)
                .await;
        assert_eq!(needle_100["entries"].as_array().unwrap().len(), 100);
        assert_eq!(needle_100["outcome"], "truncated");
        assert!(!needle_info.budget_exhausted && needle_info.truncated);

        let (rank_100, _, _) = assert_substring_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "rank_needle",
            100,
        )
        .await;
        assert_eq!(rank_100["entries"].as_array().unwrap().len(), 100);
        assert_eq!(rank_100["outcome"], "complete");
        let (rank_99, _, _) = assert_substring_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "rank_needle",
            99,
        )
        .await;
        assert_eq!(rank_99["entries"].as_array().unwrap().len(), 99);
        assert_eq!(rank_99["outcome"], "truncated");
        let (seven_k, _, _) = assert_substring_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "seven_needle",
            7,
        )
        .await;
        assert_eq!(seven_k["entries"].as_array().unwrap().len(), 7);
        assert_eq!(seven_k["outcome"], "complete");
        let (seven_k1, _, _) = assert_substring_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "seven_needle",
            6,
        )
        .await;
        assert_eq!(seven_k1["entries"].as_array().unwrap().len(), 6);
        assert_eq!(seven_k1["outcome"], "truncated");
        let (eight_k1, _, _) = assert_substring_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "eight_needle",
            7,
        )
        .await;
        assert_eq!(eight_k1["entries"].as_array().unwrap().len(), 7);
        assert_eq!(eight_k1["outcome"], "truncated");

        let (dup_25, _, _) = assert_substring_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "dup_needle",
            25,
        )
        .await;
        let dup_entries = dup_25["entries"].as_array().unwrap();
        assert_eq!(dup_entries.len(), 25);
        assert_eq!(dup_25["outcome"], "complete");
        assert!(dup_entries
            .iter()
            .all(|entry| entry["name"] == "dup_needle"));
        let dup_ids: BTreeSet<i64> = dup_entries
            .iter()
            .map(|entry| entry["symbol_id"].as_i64().unwrap())
            .collect();
        assert_eq!(dup_ids.len(), 25);
        assert_eq!(dup_entries[0]["scheme"], "scip");
        assert_eq!(dup_entries[0]["kind"], "external");
        assert_eq!(dup_entries[0]["container"], "ns");
        assert_eq!(dup_entries[1]["scheme"], "l1");
        assert_eq!(dup_entries[1]["kind"], "method");
        assert_eq!(dup_entries[1]["lang"], "cpp");
        assert_eq!(dup_entries[1]["container"], "ClassDup");
        assert!(dup_entries[2]["container"].is_null());

        let (shared, _, _) =
            assert_substring_page(retained_port, default_port, &fx.index, &gen, "shared", 10).await;
        let shared_entries = shared["entries"].as_array().unwrap();
        assert_eq!(shared_entries.len(), 2);
        assert!(shared_entries
            .iter()
            .all(|entry| entry["name"] == "shared_name"));
        assert_ne!(
            shared_entries[0]["symbol_id"],
            shared_entries[1]["symbol_id"]
        );
        assert_eq!(shared["outcome"], "complete");

        let (orphan, _, _) = assert_substring_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "ext_orphan",
            10,
        )
        .await;
        assert_eq!(orphan["outcome"], "complete");
        assert_eq!(orphan["entries"].as_array().unwrap().len(), 1);
        assert_eq!(orphan["entries"][0]["scheme"], "scip");
        assert_eq!(orphan["entries"][0]["kind"], "external");
        assert_eq!(orphan["entries"][0]["lang"], "");
        assert!(orphan["entries"][0]["container"].is_null());
        assert!(orphan["entries"][0].get("location").is_none());

        let (cross, _, _) = assert_substring_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "cross_needle",
            10,
        )
        .await;
        assert_eq!(cross["outcome"], "complete");
        assert_eq!(cross["entries"].as_array().unwrap().len(), 1);
        assert_eq!(cross["entries"][0]["symbol_id"], 700_001);
        assert_eq!(
            cross["entries"][0]["name"],
            format!("cross_needle_{variant}")
        );

        let (dirty, _, _) = assert_substring_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "dirty_needle",
            10,
        )
        .await;
        assert_eq!(dirty["outcome"], "complete");
        assert_eq!(dirty["entries"], json!([]));
        let (no_such, _, _) = assert_substring_page(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            "no_such_substring_xyz",
            20,
        )
        .await;
        assert_eq!(no_such["outcome"], "complete");
        assert_eq!(no_such["entries"], json!([]));
        let (default_limit, _, _) = assert_substring_payload_from_url(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            &substring_url(Some(&gen), Some("needle"), None, ""),
            "needle",
            DEFAULT_SYMBOL_SUBSTRING_LIMIT,
        )
        .await;
        assert_eq!(default_limit["limit"], DEFAULT_SYMBOL_SUBSTRING_LIMIT);
        assert_eq!(default_limit["outcome"], "truncated");

        for (substring, expected) in [
            ("old_name", gen == fx.gen_a),
            ("new_name", gen == fx.gen_b),
            ("newer_name", gen == fx.gen_c),
            ("b_only_needle", gen != fx.gen_a),
            ("c_only_needle", gen == fx.gen_c),
        ] {
            let (payload, _, _) =
                assert_substring_page(retained_port, default_port, &fx.index, &gen, substring, 10)
                    .await;
            if expected {
                assert_eq!(payload["outcome"], "complete", "{gen} {substring}");
                assert!(!payload["entries"].as_array().unwrap().is_empty());
            } else {
                assert_eq!(payload["outcome"], "complete", "{gen} {substring}");
                assert_eq!(payload["entries"], json!([]), "{gen} {substring}");
            }
        }

        let (percent_names, _, _) =
            assert_substring_page(retained_port, default_port, &fx.index, &gen, "%_", 10).await;
        let pnames: BTreeSet<&str> = percent_names["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            pnames,
            ["%_literal", "%_next", "\u{4e2d}\u{6587}%_\u{5b57}\u{9762}"]
                .into_iter()
                .collect::<BTreeSet<_>>()
        );
        for (substring, expected_names) in [
            ("a_b", vec!["a_b", "alpha_beta", "syn_alpha_beta"]),
            ("a%b", vec!["a%b"]),
            ("star*", vec!["star*name"]),
            ("foo+bar", vec!["foo+bar", "foo+bar2"]),
            ("double%25", vec!["double%25"]),
            ("caf\u{e9}", vec!["caf\u{e9}_middle"]),
            ("cafe\u{0301}", vec!["cafe\u{0301}_middle"]),
            ("cafeteria", vec!["cafeteria"]),
        ] {
            let (payload, _, _) =
                assert_substring_page(retained_port, default_port, &fx.index, &gen, substring, 10)
                    .await;
            let names: Vec<&str> = payload["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| entry["name"].as_str().unwrap())
                .collect();
            assert_eq!(names, expected_names, "{gen} {substring}");
        }
        let (double_prefix, _, _) =
            assert_substring_page(retained_port, default_port, &fx.index, &gen, "double%", 10)
                .await;
        let double_names: Vec<&str> = double_prefix["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["name"].as_str().unwrap())
            .collect();
        assert_eq!(double_names, ["double%", "double%25"]);

        // Raw once encoding: form `+` is space; literal `+` is `%2B`;
        // `%25` is literal percent; `%2525` decodes once to literal `%25`.
        let pin = query_encode(&gen);
        for (raw_substring, expected_substring, limit) in [
            ("needle", "needle", 20),
            ("foo+bar", "foo bar", 20),
            ("foo%2Bbar", "foo+bar", 20),
            ("double%25", "double%", 20),
            ("double%2525", "double%25", 20),
            ("%25_", "%_", 20),
            ("star%2A", "star*", 20),
            ("a%5Fb", "a_b", 20),
            ("%20%20spaces%20%20", "  spaces  ", 20),
            ("caf%C3%A9", "caf\u{e9}", 20),
            ("cafe%CC%81", "cafe\u{0301}", 20),
            ("%E4%B8%AD%E6%96%87", "\u{4e2d}\u{6587}", 20),
        ] {
            let url = format!("{ENDPOINT}?snapshot_id={pin}&substring={raw_substring}");
            let _ = assert_substring_payload_from_url(
                retained_port,
                default_port,
                &fx.index,
                &gen,
                &url,
                expected_substring,
                limit,
            )
            .await;
        }
        let encoded_keys_url =
            format!("{ENDPOINT}?%73napshot_id={pin}&%73ubstring=shared&%6Cimit=10");
        let (encoded, _, _) = assert_substring_payload_from_url(
            retained_port,
            default_port,
            &fx.index,
            &gen,
            &encoded_keys_url,
            "shared",
            10,
        )
        .await;
        assert_eq!(encoded["entries"].as_array().unwrap().len(), 2);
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
async fn retained_http_symbols_name_substring_budget_4096_4097_boundary_and_three_outcomes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let repo = root.join("repo");
    let index = root.join("index");
    init_repo(&repo);
    write_text(
        &repo,
        "src/seed.c",
        "int zz_needle_late(void) { return 0; }\n",
    );
    let commit = commit_all(&repo, "substring boundary seed");
    let gen = build_generation(&repo, &index, &commit);
    // Explicitly synthetic SQLite metadata (not real Git source rows):
    // 4091 nonmatching same_prefix rows followed by six z_needle_* rows;
    // real Git symbol zz_needle_late sorts after them at row 4098.
    {
        let store = Store::open_rw(&db_path(&index, &gen)).unwrap();
        let conn = store.conn();
        conn.execute_batch("BEGIN").unwrap();
        {
            let mut stmt = conn
                .prepare(
                    "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,container,origin,confidence) \
                     VALUES('l1',?1,NULL,'c',?2,'function',NULL,'l1','exact')",
                )
                .unwrap();
            for i in 0..4091 {
                stmt.execute(rusqlite::params![
                    format!("boundary_same_key_{i:05}"),
                    "same_prefix"
                ])
                .unwrap();
            }
            for i in 0..6 {
                stmt.execute(rusqlite::params![
                    format!("boundary_needle_key_{i}"),
                    format!("z_needle_{i}")
                ])
                .unwrap();
            }
        }
        conn.execute_batch("COMMIT").unwrap();
    }
    let ordered: Vec<(i64, String)> = {
        let conn =
            Connection::open_with_flags(db_path(&index, &gen), OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
        let mut stmt = conn
            .prepare("SELECT id,name FROM symbols ORDER BY name ASC,id ASC")
            .unwrap();
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .map(|row| row.unwrap())
            .collect()
    };
    assert_eq!(ordered.len(), 4098);
    assert!(ordered
        .iter()
        .take(4091)
        .all(|(_, name)| name == "same_prefix"));
    assert_eq!(ordered[4091].1, "z_needle_0");
    assert_eq!(ordered[4095].1, "z_needle_4");
    assert_eq!(ordered[4096].1, "z_needle_5");
    assert_eq!(ordered[4097].1, "zz_needle_late");
    assert!(raw_git_function_names(&repo, &commit).contains("zz_needle_late"));
    let current_before = fs::read(index.join("CURRENT")).unwrap();
    let index_baseline = fingerprint_tree(&index);
    let repo_baseline = tree_snapshot(&repo);

    let service =
        RetainedService::new(&index, &repo, service_options(1, 2, Duration::from_secs(2))).unwrap();
    drop(service.initialize_default(&gen).unwrap());
    let (port, server) = start_router(new_substring_router(Arc::clone(&service))).await;
    let (default_port, default_server) = start_default_http(&index, &gen, true).await;

    let (same_k1, _, info_same1) =
        assert_substring_page(port, default_port, &index, &gen, "same_prefix", 1).await;
    assert_eq!(same_k1["outcome"], "truncated");
    assert_eq!(same_k1["entries"].as_array().unwrap().len(), 1);
    assert_eq!(info_same1.scanned_rows, 2);
    assert_eq!(info_same1.matches_seen, 2);

    let (needle_k4, _, info_k4) =
        assert_substring_page(port, default_port, &index, &gen, "needle", 4).await;
    assert_eq!(needle_k4["outcome"], "truncated");
    let k4_names: Vec<&str> = needle_k4["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        k4_names,
        ["z_needle_0", "z_needle_1", "z_needle_2", "z_needle_3"]
    );
    assert_eq!(info_k4.scanned_rows, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
    assert_eq!(info_k4.matches_seen, 5);
    assert!(!info_k4.budget_exhausted && info_k4.truncated);

    for limit in [5, 6, 100] {
        let (needle_k, _, info) =
            assert_substring_page(port, default_port, &index, &gen, "needle", limit).await;
        assert_eq!(needle_k["outcome"], "budget_exhausted");
        let names: Vec<&str> = needle_k["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "z_needle_0",
                "z_needle_1",
                "z_needle_2",
                "z_needle_3",
                "z_needle_4"
            ]
        );
        assert_eq!(info.scanned_rows, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
        assert_eq!(info.matches_seen, 5);
        assert!(info.budget_exhausted && !info.truncated);
        assert_ne!(needle_k["outcome"], "complete");
        assert_ne!(needle_k["outcome"], "truncated");
    }
    // K=4 matches exact row4096 K+1 lookahead; K=5 has entries==limit but
    // row4097 z_needle_5 is outside budget, so budget_exhausted (unknown more),
    // never truncated/complete.
    let (z_k4, _, info_z4) =
        assert_substring_page(port, default_port, &index, &gen, "z_needle", 4).await;
    assert_eq!(z_k4["outcome"], "truncated");
    assert_eq!(z_k4["entries"].as_array().unwrap().len(), 4);
    assert_eq!(info_z4.scanned_rows, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
    let (z_k5, _, info_z5) =
        assert_substring_page(port, default_port, &index, &gen, "z_needle", 5).await;
    assert_eq!(z_k5["outcome"], "budget_exhausted");
    assert_eq!(z_k5["entries"].as_array().unwrap().len(), 5);
    assert_eq!(info_z5.scanned_rows, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
    assert_eq!(info_z5.matches_seen, 5);

    // Real Git match zz_needle_late exists at row 4098, strictly outside the
    // 4096-row budget: HTTP 200 budget_exhausted + [] (not 404/complete).
    let (late, _, info_late) =
        assert_substring_page(port, default_port, &index, &gen, "needle_late", 20).await;
    assert_eq!(late["outcome"], "budget_exhausted");
    assert_eq!(late["entries"], json!([]));
    assert_eq!(info_late.scanned_rows, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
    assert_eq!(info_late.matches_seen, 0);
    assert_eq!(
        raw_sqlite_symbols(&index, &gen)
            .iter()
            .filter(|entry| entry.name == "zz_needle_late")
            .count(),
        1
    );
    let (no_such, _, _) =
        assert_substring_page(port, default_port, &index, &gen, "no_such_substring", 20).await;
    assert_eq!(no_such["outcome"], "budget_exhausted");
    assert_eq!(no_such["entries"], json!([]));

    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(fs::read(index.join("CURRENT")).unwrap(), current_before);
    assert_eq!(fingerprint_tree(&index), index_baseline);
    assert_eq!(tree_snapshot(&repo), repo_baseline);
    stop_router(server).await;
    stop_router(default_server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_symbols_name_substring_deadline_constructors_routes_strict_query_pin_head_and_default_disabled(
) {
    let fx = SubstringFixture::new();
    let symbol_a = sqlite_symbol_id_by_name(&fx.index, &fx.gen_a, "shared_name");
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (normal_port, normal_server) =
        start_router(new_substring_router(Arc::clone(&service))).await;
    let (zero_port, zero_server) = start_router(new_substring_router_with_deadline(
        Arc::clone(&service),
        Duration::ZERO,
    ))
    .await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a, true).await;
    let (disabled_port, disabled_server) = start_default_http(&fx.index, &fx.gen_a, false).await;
    let pin = query_encode(&fx.gen_a);
    let location_url = format!("/api/v1/symbols/location?snapshot_id={pin}&symbol_id={symbol_a}");
    let name_prefix_url =
        format!("/api/v1/symbols/name-prefix?snapshot_id={pin}&prefix=shared&limit=10");
    let substring_shared_url = substring_url(Some(&fx.gen_a), Some("shared"), Some("10"), "");
    let oracle = oracle_page(&fx.index, &fx.gen_a, "shared", 10);
    let (status, payload, body) =
        parity_get(normal_port, default_a_port, &substring_shared_url).await;
    assert_eq!(status, 200, "{payload}");
    assert_substring_shape(&payload, "shared", 10);
    assert_eq!(payload, oracle.body);
    let (zero_status, zero_payload, zero_body) =
        parity_get(zero_port, default_a_port, &substring_shared_url).await;
    assert_eq!(zero_status, 200, "{zero_payload}");
    assert_eq!(zero_payload, payload);
    assert_eq!(zero_body, body);

    // Previous 20 routes behavior regression on the new 21st constructor.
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

    // All 34 previous retained constructors keep exact path sets: substring
    // route is still 404 on each.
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
    ];
    assert_eq!(old_apps.len(), 34);
    for (label, app) in old_apps {
        assert_eq!(
            oneshot_status(app, "GET", &substring_shared_url).await,
            StatusCode::NOT_FOUND,
            "old constructor {label} must keep name-substring absent"
        );
    }

    // New constructor mounts exactly the 21 routes (previous 20 + substring);
    // previously unmounted default/admin routes remain 404.
    let mounted = vec![
        (
            "file",
            format!(
                "/api/v1/file?path={}&snapshot_id={pin}",
                query_encode("src/dual_a.c")
            ),
        ),
        (
            "xref",
            format!(
                "/api/v1/xref?path={}&line=0&character=0&snapshot_id={pin}",
                query_encode("src/dual_a.c")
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
            format!("/api/v1/search?q=shared_name&snapshot_id={pin}"),
        ),
        (
            "symbols",
            format!("/api/v1/symbols?name=shared_name&snapshot_id={pin}"),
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
                query_encode("src/needle.c")
            ),
        ),
        (
            "file_symbols",
            format!(
                "/api/v1/file/symbols?path={}&snapshot_id={pin}",
                query_encode("src/needle.c")
            ),
        ),
        (
            "xref_spans",
            format!(
                "/api/v1/xref/spans?path={}&snapshot_id={pin}",
                query_encode("src/needle.c")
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
                query_encode("src/needle.c")
            ),
        ),
        (
            "files_prefix",
            format!("/api/v1/files/prefix?snapshot_id={pin}&prefix=src/"),
        ),
        (
            "files_basename",
            format!("/api/v1/files/basename?snapshot_id={pin}&basename=needle.c"),
        ),
        (
            "files_basename_prefix",
            format!("/api/v1/files/basename-prefix?snapshot_id={pin}&prefix=needle"),
        ),
        ("symbols_name_prefix", name_prefix_url.clone()),
        ("symbols_location", location_url.clone()),
        ("symbols_name_substring", substring_shared_url.clone()),
    ];
    assert_eq!(mounted.len(), 21);
    for (label, uri) in &mounted {
        assert_ne!(
            oneshot_status(new_substring_router(Arc::clone(&service)), "GET", uri).await,
            StatusCode::NOT_FOUND,
            "new constructor route {label} must be mounted"
        );
    }
    for unmounted in [
        "/api/v1/file/history?snapshot_id=x&path=src/dual_a.c",
        "/api/v1/directory/history",
        "/api/v1/file/diff",
        "/api/v1/search/ast?q=shared_name",
        "/api/v1/context",
        "/api/v1/health",
        "/api/v1/status",
        "/api/v1/stats",
        "/api/v1/capabilities",
        "/api/v1/workspace",
        "/api/v1/snapshots",
        "/api/v1/symbols/name-qualified?container=x&name=shared_name",
        "/api/v1/symbols/name-substring-extra?snapshot_id=x&substring=x",
        "/api/v1/symbols/location-extra?snapshot_id=x&symbol_id=1",
    ] {
        assert_eq!(
            oneshot_status(new_substring_router(Arc::clone(&service)), "GET", unmounted).await,
            StatusCode::NOT_FOUND,
            "{unmounted}"
        );
    }

    // Zero search deadline constructor does not affect name-substring or any
    // previous no-deadline route; search itself remains typed 504.
    for (label, url) in no_deadline_route_urls(
        &fx.gen_a,
        symbol_a,
        &substring_shared_url,
        &name_prefix_url,
        &location_url,
    ) {
        let (status, route_payload, _) = if label == "tree_descendants" {
            parity_get(zero_port, normal_port, &url).await
        } else {
            parity_get(zero_port, default_a_port, &url).await
        };
        assert_eq!(status, 200, "{label}: {route_payload}");
    }
    let search_url = format!(
        "/api/v1/search?q={}&snapshot_id={pin}",
        query_encode("shared_name")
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
        parity_get(zero_port, default_a_port, &substring_shared_url).await;
    assert_eq!(status, 200, "{zero_after}");
    assert_eq!(zero_after, payload);

    // Strict three-param query validation, once decoding, empty/missing/NUL/
    // oversized substring and limit boundaries; exact same-gen parity.
    let mut bad_urls: Vec<String> = Vec::new();
    for raw_bad in [
        format!("{ENDPOINT}?snapshot_id={pin}"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring="),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&limit=0"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&limit=101"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&limit=999"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&limit=abc"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&limit=%2B1"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&limit=1.0"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&limit=-1"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&limit=%201"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&limit=%EF%BC%91"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&limit="),
        format!(
            "{ENDPOINT}?snapshot_id={pin}&substring=shared&limit=999999999999999999999999999999"
        ),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=%00"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&unknown=1"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&offset=1"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&cursor=x"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&prefix=shared"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&path=a.c"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&max%5Flimit=1"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&%70ath=x"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&work=1"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&substring=shared"),
        format!("{ENDPOINT}?snapshot_id={pin}&snapshot_id={pin}&substring=shared"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&limit=1&limit=2"),
        format!("{ENDPOINT}?snapshot_id={pin}&%73ubstring=shared&substring=shared"),
        format!("{ENDPOINT}?snapshot_id={pin}&%73napshot_id={pin}&substring=shared"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared%ZZ"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=%FF"),
        format!("{ENDPOINT}?snapshot_id=%FF&substring=shared"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=%E4%B8"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&limit=1%ZZ"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&%ZZ=1"),
        format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&%FF=1"),
        // Pin/empty priority: missing/empty pin is 400 before business checks.
        format!("{ENDPOINT}?substring=shared&limit=0"),
        format!("{ENDPOINT}?snapshot_id=&substring=shared&limit=0"),
        format!("{ENDPOINT}?snapshot_id=&snapshot_id={pin}&substring=shared"),
        // Oversized substrings (4097 ASCII / 4098 CJK bytes).
        substring_url(
            Some(&fx.gen_a),
            Some(&"x".repeat(MAX_SYMBOL_SUBSTRING_BYTES + 1)),
            Some("20"),
            "",
        ),
        substring_url(
            Some(&fx.gen_a),
            Some(&"\u{4e2d}".repeat(1366)),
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
    // Valid 4096-byte ASCII/CJK substring boundaries and literal / \ are 200.
    for (substring, limit) in [
        ("x".repeat(MAX_SYMBOL_SUBSTRING_BYTES), 20),
        (format!("{}\u{0061}", "\u{4e2d}".repeat(1365)), 20),
        ("/".to_string(), 20),
        ("\\".to_string(), 20),
    ] {
        let url = substring_url(Some(&fx.gen_a), Some(&substring), Some("20"), "");
        let _ = assert_substring_payload_from_url(
            normal_port,
            default_a_port,
            &fx.index,
            &fx.gen_a,
            &url,
            &substring,
            limit,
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
        let url = substring_url(Some(&fx.gen_a), Some("shared"), Some(&raw_limit), "");
        let (effective_payload, _, _) = assert_substring_payload_from_url(
            normal_port,
            default_a_port,
            &fx.index,
            &fx.gen_a,
            &url,
            "shared",
            effective,
        )
        .await;
        assert_eq!(effective_payload["limit"], effective);
    }
    for raw_limit in [
        format!("{long_zeros}0"),
        format!("{long_zeros}101"),
        format!("{long_zeros}999999999999999999999999999999"),
    ] {
        let target = format!("{ENDPOINT}?snapshot_id={pin}&substring=shared&limit={raw_limit}");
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
        &fx.gen_c,
    ] {
        for suffix in [
            format!("&substring={}", query_encode("shared")),
            "&substring=".to_string(),
            "&limit=0".to_string(),
            "&substring=%00&limit=0".to_string(),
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
        format!("{ENDPOINT}?snapshot_id=wrong&substring=shared&unknown=1"),
        format!("{ENDPOINT}?snapshot_id=wrong&substring=shared&substring=shared"),
        format!("{ENDPOINT}?snapshot_id=wrong&substring=%ZZ"),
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
        substring_shared_url.clone(),
        substring_url(Some(&fx.gen_a), Some(""), Some("0"), ""),
        format!("{ENDPOINT}?snapshot_id=wrong&substring=%ZZ&unknown=1"),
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
        let (status, _headers, _body) = http_raw(normal_port, method, &substring_shared_url).await;
        assert_eq!(status, 405, "{method}");
    }
    let (status, after_head, _) =
        parity_get(normal_port, default_a_port, &substring_shared_url).await;
    assert_eq!(status, 200, "{after_head}");
    assert_eq!(after_head, payload);

    // Default standalone disabled behavior/HEAD/capabilities and enabled
    // capabilities remain unchanged; retained opt-in does not flip flags.
    let (disabled_status, _disabled_headers, disabled_payload, _disabled_body) =
        http_json(disabled_port, "GET", &substring_shared_url).await;
    assert_eq!(disabled_status, 409, "{disabled_payload}");
    assert_error_envelope(
        disabled_status,
        &disabled_payload,
        409,
        "symbol_name_substring_unavailable",
    );
    assert!(disabled_payload.get("entries").is_none());
    assert!(disabled_payload.get("outcome").is_none());
    for target in [
        substring_shared_url.clone(),
        format!("{ENDPOINT}?snapshot_id=wrong&substring=%ZZ&limit=999"),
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
        assert_eq!(caps["features"]["symbol_name_substring_top_k"], enabled);
        assert_eq!(caps["symbol_name_substring"]["enabled"], enabled);
        assert_eq!(caps["symbol_name_substring"]["loopback_only"], true);
        assert_eq!(
            caps["symbol_name_substring"]["scan_row_budget"],
            MAX_SYMBOL_SUBSTRING_SCAN_ROWS
        );
        assert_eq!(
            caps["symbol_name_substring"]["covers_large_index_full_scan"],
            false
        );
        let limitation = caps["symbol_name_substring"]["limitation"]
            .as_str()
            .unwrap();
        assert!(limitation.contains("4096"), "{limitation}");
        assert!(limitation.contains("full-index"), "{limitation}");
        assert!(limitation.contains("budget_exhausted"), "{limitation}");
        assert_eq!(
            caps["limits"]["symbol_name_substring_limit_default"],
            DEFAULT_SYMBOL_SUBSTRING_LIMIT
        );
        assert_eq!(
            caps["limits"]["symbol_name_substring_limit_max"],
            MAX_SYMBOL_SUBSTRING_LIMIT
        );
        assert_eq!(
            caps["limits"]["symbol_name_substring_max_bytes"],
            MAX_SYMBOL_SUBSTRING_BYTES
        );
        assert_eq!(
            caps["limits"]["symbol_name_substring_scan_rows"],
            MAX_SYMBOL_SUBSTRING_SCAN_ROWS
        );
        assert_eq!(caps["features"]["symbol_name_prefix_top_k"], true);
        assert_eq!(caps["features"]["symbol_location_by_id"], true);
        assert_eq!(caps["limits"]["symbols_limit_max"], 500);
    }
    let (status, old_symbols, _) = parity_get(
        normal_port,
        default_a_port,
        &format!("/api/v1/symbols?name=shared_name&snapshot_id={pin}"),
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
    stop_router(disabled_server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_symbols_name_substring_queue_saturation_timeout_queued_rst_and_recovery_over_real_tcp(
) {
    let fx = SubstringFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 1, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) = start_router(new_substring_router(Arc::clone(&service))).await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a, true).await;
    let a_url = substring_url(Some(&fx.gen_a), Some("shared"), Some("10"), "");
    let b_url = substring_url(Some(&fx.gen_b), Some("b_only_needle"), Some("10"), "");
    let c_url = substring_url(Some(&fx.gen_c), Some("c_only_needle"), Some("10"), "");
    let expected_a = oracle_page(&fx.index, &fx.gen_a, "shared", 10).body;
    let expected_b = oracle_page(&fx.index, &fx.gen_b, "b_only_needle", 10).body;
    let invalid_urls = [
        substring_url(Some(&fx.gen_a), Some(""), Some("20"), ""),
        substring_url(Some(&fx.gen_a), Some("shared"), Some("0"), ""),
        substring_url(Some(&fx.gen_a), Some("shared"), Some("101"), ""),
        substring_url(Some(&fx.gen_a), Some("\0"), Some("20"), ""),
    ];
    let unknown_url = format!(
        "{ENDPOINT}?snapshot_id={}&substring=shared&unknown=1",
        query_encode(&fx.gen_a)
    );
    let duplicate_url = format!(
        "{ENDPOINT}?snapshot_id={}&substring=shared&substring=shared",
        query_encode(&fx.gen_a)
    );
    let malformed_url = format!(
        "{ENDPOINT}?snapshot_id={}&substring=%ZZ",
        query_encode(&fx.gen_a)
    );
    let missing_pin_url = format!("{ENDPOINT}?substring=shared&limit=20");
    let empty_pin_url = format!("{ENDPOINT}?snapshot_id=&substring=shared&limit=20");
    let nonresident_c_invalid_url = substring_url(Some(&fx.gen_c), Some(""), Some("0"), "");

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
            &substring_url(Some("   "), Some(""), Some("0"), ""),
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
            "resident invalid name-substring request queued",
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
        "HTTP name-substring A request queued",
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
    assert_eq!(queued_body, serde_json::to_vec(&expected_a).unwrap());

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

    // Zero search deadline constructor: resident invalid-substring request
    // queues behind a held worker and hits queue timeout 503 busy (NOT 504);
    // after release the same resident invalid input returns typed 400.
    let timeout_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_millis(150)),
    )
    .unwrap();
    drop(timeout_service.initialize_default(&fx.gen_a).unwrap());
    drop(timeout_service.pin_generation(&fx.gen_b).unwrap());
    let (timeout_port, timeout_server) = start_router(new_substring_router_with_deadline(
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
    // C is nonresident on timeout_service -> 409 snapshot_mismatch.
    let _ = (status, timeout_c);
    assert_eq!(status, 409, "nonresident C pin");
    let _ = c_url;

    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(timeout_service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(timeout_server).await;
    stop_router(default_a).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_symbols_name_substring_body_gate_head_direct_drop_and_rst_ownership_release()
{
    let fx = SubstringFixture::new();
    let held_url = substring_url(Some(&fx.gen_a), Some("shared"), Some("10"), "");
    let b_url = substring_url(Some(&fx.gen_b), Some("b_only_needle"), Some("10"), "");
    let c_url = substring_url(Some(&fx.gen_c), Some("c_only_needle"), Some("10"), "");
    let expected_a = oracle_page(&fx.index, &fx.gen_a, "shared", 10).body;
    let expected_b = oracle_page(&fx.index, &fx.gen_b, "b_only_needle", 10).body;
    let expected_c = oracle_page(&fx.index, &fx.gen_c, "c_only_needle", 10).body;
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let gate = BodyGate::new();
    let app = new_substring_router(Arc::clone(&service)).layer(
        axum::middleware::from_fn_with_state(gate.clone(), gate_symbol_location_body_first_frame),
    );
    let (port, server) = start_router(app).await;
    let (normal_status, normal_headers, normal_payload, normal_body) =
        http_json(port, "GET", &held_url).await;
    assert_eq!(normal_status, 200, "{normal_payload}");
    assert_eq!(
        header_value(&normal_headers, "content-type"),
        Some("application/json")
    );
    assert_substring_shape(&normal_payload, "shared", 10);
    assert_eq!(normal_payload, expected_a);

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
        .expect("gated name-substring response must produce its first body frame");
    let stats = service.admission_stats();
    assert_eq!(stats.in_flight_now, 0);
    assert_eq!(stats.executing_now, 0);
    assert_eq!(stats.available_permits, service.max_concurrent_requests());
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let (status, _headers, b_payload, _) = http_json(port, "GET", &b_url).await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(b_payload, expected_b);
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
    .expect("draining gated name-substring response must complete")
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
        "A release after gated name-substring body drain",
    )
    .await;
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (status, _headers, c_payload, _) = http_json(port, "GET", &c_url).await;
    assert_eq!(status, 200, "{c_payload}");
    assert_eq!(c_payload, expected_c);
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
        new_substring_router_with_deadline(Arc::clone(&direct_service), Duration::from_secs(5));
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
    assert_eq!(direct_c, expected_c);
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
    let rst_app =
        new_substring_router(Arc::clone(&rst_service)).layer(axum::middleware::from_fn_with_state(
            rst_gate.clone(),
            gate_symbol_location_body_first_frame,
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
        .expect("round2 gated name-substring response must produce first body frame");
    rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after zero-linger client RST at name-substring body gate",
    )
    .await;
    drop(rst_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _headers, rst_c, _) = http_json(rst_port, "GET", &c_url).await;
    assert_eq!(status, 200, "{rst_c}");
    assert_eq!(rst_c, expected_c);
    assert_eq!(rst_service.history_stats().active_sessions, 0);
    assert_eq!(rst_service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(rst_server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_symbols_name_substring_storage_failure_is_sanitized_500() {
    let fx = SubstringFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    let (port, server) = start_router(new_substring_router(Arc::clone(&service))).await;
    let (default_port, default_server) = start_default_http(&fx.index, &fx.gen_a, true).await;
    let url = substring_url(Some(&fx.gen_a), Some("shared"), Some("10"), "");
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
