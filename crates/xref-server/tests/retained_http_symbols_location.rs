//! Retained opt-in fixed-generation HTTP tests for `GET /api/v1/symbols/location` (#227).
//!
//! Explicit 20-route retained constructor over real Git A/B/C fixed generations
//! and raw SQLite/Git oracle for #104/#105 fixed-snapshot single-identity
//! location lookup, prefix-candidate -> location flow, same-generation default
//! HTTP exact parity, hard 4096/4097 location bound, strict two-parameter query
//! and raw-pin semantics, old constructor route sets, deadline compatibility,
//! real TCP queue/timeout/queued RST/no-idle and deterministic body-gate/HEAD/
//! direct-drop/RST ownership release.

use std::collections::{BTreeMap, BTreeSet, HashMap};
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
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;
use tower::ServiceExt;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{SearcherPool, MAX_SYMBOL_LOCATION_ROWS};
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

const LOCATION_ROUTE: &str = "/api/v1/symbols/location";
const PREFIX_ROUTE: &str = "/api/v1/symbols/name-prefix";
const SPECIAL_PATH: &str = "src/中文 空格+%2B😀.c";
const CRLF_UTF8_CONTENT: &str = "// é\r\n/* 😀 CJK 中文 */ int gamma(void) { return 1; }\r\nint shared_name(void) { return 2; }\r\n";
const UTF8_CONTENT: &str = "/* é */\nint utf8_fn(void) { return 0; }\n";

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
        &["config", "user.email", "retained-prefix@example.com"],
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

fn new_symbol_location_router(service: Arc<RetainedService>) -> axum::Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_router(service)
}

fn new_symbol_location_router_with_deadline(
    service: Arc<RetainedService>,
    deadline: Duration,
) -> axum::Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_router_with_deadline(service, deadline)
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
        && request.uri().path() == LOCATION_ROUTE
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

fn symbol_location_url(snapshot_id: Option<&str>, symbol_id: Option<&str>, extra: &str) -> String {
    let mut params: Vec<String> = Vec::new();
    if let Some(snapshot_id) = snapshot_id {
        params.push(format!("snapshot_id={}", query_encode(snapshot_id)));
    }
    if let Some(symbol_id) = symbol_id {
        params.push(format!("symbol_id={symbol_id}"));
    }
    let mut url = if params.is_empty() {
        LOCATION_ROUTE.to_string()
    } else {
        format!("{LOCATION_ROUTE}?{}", params.join("&"))
    };
    url.push_str(extra);
    url
}

fn symbol_prefix_url(snapshot_id: &str, prefix: &str, limit: Option<&str>) -> String {
    let mut url = format!(
        "{PREFIX_ROUTE}?snapshot_id={}&prefix={}",
        query_encode(snapshot_id),
        query_encode(prefix)
    );
    if let Some(limit) = limit {
        url.push_str(&format!("&limit={limit}"));
    }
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
    location_url: &str,
    name_prefix_url: &str,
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
                query_encode("src/impl.c")
            ),
        ),
        (
            "file_symbols",
            format!(
                "/api/v1/file/symbols?path={}&snapshot_id={pin}",
                query_encode("src/impl.c")
            ),
        ),
        (
            "xref_spans",
            format!(
                "/api/v1/xref/spans?path={}&snapshot_id={pin}",
                query_encode("src/impl.c")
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
                query_encode("src/impl.c")
            ),
        ),
        (
            "files_prefix",
            format!(
                "/api/v1/files/prefix?snapshot_id={pin}&prefix={}",
                query_encode("src/")
            ),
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
    ]
}

async fn expect_symbol_location_queued_rst(
    service: &Arc<RetainedService>,
    port: u16,
    a_url: &str,
    b_url: &str,
) {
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
        "queued symbol-location RST request waiting",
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
        "queued symbol-location RST cancellation cleanup",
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

fn file_id(store: &Store, path: &str) -> i64 {
    store
        .conn()
        .query_row("SELECT id FROM files WHERE path=?1", params![path], |row| {
            row.get(0)
        })
        .unwrap()
}

#[derive(Clone, Copy, Debug)]
struct ControlledIds {
    prio: i64,
    decl: i64,
    other: i64,
    bad_fallback: i64,
    all_bad: i64,
    orphan: i64,
    empty: i64,
    i64_max: Option<i64>,
    limit_4096_def: Option<i64>,
    limit_4097_def: Option<i64>,
}

const CROSS_ID: i64 = 900_001;

fn insert_symbol_with_id(store: &Store, id: i64, key: &str, name: &str) {
    store
        .conn()
        .execute(
            "INSERT INTO symbols(id,scheme,key,raw_symbol,lang,name,kind,container,origin,confidence) \
             VALUES(?1,'l1',?2,NULL,'c',?3,'function',NULL,'l1','heuristic')",
            params![id, key, name],
        )
        .unwrap();
}

fn inject_controlled_rows(
    index: &Path,
    generation: &str,
    variant: &str,
    with_limit: bool,
) -> ControlledIds {
    let db = index
        .join("generations")
        .join(generation)
        .join("index.sqlite");
    let mut store = Store::open_rw(&db).unwrap();
    let dual_a = file_id(&store, "src/dual_a.c");
    let dual_b = file_id(&store, "src/dual_b.c");
    let f_utf8 = file_id(&store, "src/utf8.c");
    let size_a: i64 = store
        .conn()
        .query_row(
            "SELECT size FROM files WHERE id=?1",
            params![dual_a],
            |row| row.get(0),
        )
        .unwrap();
    let mid = UTF8_CONTENT.find('é').unwrap() as u32 + 1;

    let prio = add_symbol(
        &mut store,
        "l1",
        &format!("ctrl_prio_{variant}"),
        "c",
        "ctrl_prio",
        "function",
        None,
    );
    store
        .insert_symbol_location(prio, dual_a, 0, 3, 1, 1, 1, 4, "declaration")
        .unwrap();
    store
        .insert_symbol_location(prio, dual_b, 0, 3, 1, 1, 1, 4, "definition")
        .unwrap();

    let decl = add_symbol(
        &mut store,
        "l1",
        &format!("ctrl_decl_{variant}"),
        "c",
        "ctrl_decl",
        "function",
        None,
    );
    store
        .insert_symbol_location(decl, dual_a, 0, 3, 1, 1, 1, 4, "declaration")
        .unwrap();

    let other = add_symbol(
        &mut store,
        "l1",
        &format!("ctrl_other_{variant}"),
        "c",
        "ctrl_other",
        "function",
        None,
    );
    store
        .insert_symbol_location(other, dual_a, 0, 3, 1, 1, 1, 4, "reference")
        .unwrap();

    let bad_fallback = add_symbol(
        &mut store,
        "l1",
        &format!("ctrl_bad_fallback_{variant}"),
        "c",
        "ctrl_bad_fallback",
        "function",
        None,
    );
    store
        .insert_symbol_location(
            bad_fallback,
            dual_a,
            0,
            (size_a as u32).saturating_add(10),
            1,
            1,
            1,
            4,
            "definition",
        )
        .unwrap();
    store
        .insert_symbol_location(bad_fallback, dual_b, 0, 3, 1, 1, 1, 4, "declaration")
        .unwrap();

    // Corrupt file row with a root-outside path copied from dual_a's content
    // range; only ownership/path validation rejects it.
    store
        .conn()
        .execute(
            "INSERT INTO files(doc_id,path,path_key,repo,lang,size,mtime,hash,is_ascii, \
                               content_pack,content_offset,content_length,indexed_at) \
             SELECT (SELECT COALESCE(MAX(doc_id),0)+1 FROM files), \
                    '../outside.c','../outside.c',repo,lang,size,mtime,hash,is_ascii, \
                    content_pack,content_offset,content_length,indexed_at \
             FROM files WHERE path='src/dual_a.c'",
            [],
        )
        .unwrap();
    let outside_id = store.conn().last_insert_rowid();

    let all_bad = add_symbol(
        &mut store,
        "l1",
        &format!("ctrl_all_bad_{variant}"),
        "c",
        "ctrl_all_bad",
        "function",
        None,
    );
    store
        .insert_symbol_location(all_bad, outside_id, 0, 3, 1, 1, 1, 4, "definition")
        .unwrap();
    store
        .insert_symbol_location(
            all_bad,
            dual_a,
            0,
            (size_a as u32).saturating_add(10),
            1,
            1,
            1,
            4,
            "definition",
        )
        .unwrap();
    store
        .conn()
        .execute_batch("PRAGMA foreign_keys=OFF;")
        .unwrap();
    store
        .conn()
        .execute(
            "INSERT INTO symbol_locations \
             (symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin) \
             VALUES(?1,999999999,0,3,1,1,1,4,'definition','l1')",
            params![all_bad],
        )
        .unwrap();
    store
        .conn()
        .execute_batch("PRAGMA foreign_keys=ON;")
        .unwrap();
    store
        .insert_symbol_location(all_bad, dual_b, 0, 3, 0, 1, 1, 4, "definition")
        .unwrap();
    store
        .insert_symbol_location(all_bad, f_utf8, mid, mid + 1, 1, 1, 1, 2, "definition")
        .unwrap();
    store
        .insert_symbol_location(all_bad, dual_b, 0, 3, 1, 1, 1, 4, "")
        .unwrap();

    let orphan = store
        .upsert_external_symbol("scip", &format!("ext_ctrl_orphan_{variant}"))
        .unwrap();
    let empty = add_symbol(
        &mut store,
        "l1",
        &format!("ctrl_empty_{variant}"),
        "c",
        "ctrl_empty",
        "function",
        None,
    );

    // Same bare symbol_id across generations maps to different identity and
    // path; location lookup must stay pinned to the selected generation.
    let cross_name = format!("cross_id_{variant}");
    insert_symbol_with_id(
        &store,
        CROSS_ID,
        &format!("cross_key_{variant}"),
        &cross_name,
    );
    let cross_file = match variant {
        "a" => dual_a,
        "b" => dual_b,
        "c" => file_id(&store, "src/c_only.c"),
        _ => panic!("unknown variant {variant}"),
    };
    store
        .insert_symbol_location(CROSS_ID, cross_file, 0, 3, 1, 1, 1, 4, "definition")
        .unwrap();

    let mut i64_max = None;
    let mut limit_4096_def = None;
    let mut limit_4097_def = None;
    if with_limit && variant == "a" {
        let limit_4096 = add_symbol(
            &mut store,
            "l1",
            "ctrl_limit_4096_def",
            "c",
            "ctrl_limit_4096_def",
            "function",
            None,
        );
        store.conn().execute_batch("BEGIN").unwrap();
        {
            let mut stmt = store
                .conn()
                .prepare(
                    "INSERT INTO symbol_locations \
                     (symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin) \
                     VALUES(?1,?2,0,3,1,1,1,4,?3,'l1')",
                )
                .unwrap();
            for _ in 0..(MAX_SYMBOL_LOCATION_ROWS - 1) {
                stmt.execute(params![limit_4096, dual_a, "declaration"])
                    .unwrap();
            }
            stmt.execute(params![limit_4096, dual_a, "definition"])
                .unwrap();
        }
        store.conn().execute_batch("COMMIT").unwrap();
        limit_4096_def = Some(limit_4096);

        let limit_4097 = add_symbol(
            &mut store,
            "l1",
            "ctrl_limit_4097_def",
            "c",
            "ctrl_limit_4097_def",
            "function",
            None,
        );
        store.conn().execute_batch("BEGIN").unwrap();
        {
            let mut stmt = store
                .conn()
                .prepare(
                    "INSERT INTO symbol_locations \
                     (symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin) \
                     VALUES(?1,?2,0,3,1,1,1,4,?3,'l1')",
                )
                .unwrap();
            for _ in 0..MAX_SYMBOL_LOCATION_ROWS {
                stmt.execute(params![limit_4097, dual_a, "declaration"])
                    .unwrap();
            }
            stmt.execute(params![limit_4097, dual_a, "definition"])
                .unwrap();
        }
        store.conn().execute_batch("COMMIT").unwrap();
        limit_4097_def = Some(limit_4097);

        // Insert rowid i64::MAX last: no later auto-increment symbols insert.
        insert_symbol_with_id(&store, i64::MAX, "ctrl_i64_max_key", "ctrl_i64_max");
        store
            .insert_symbol_location(i64::MAX, dual_a, 0, 3, 1, 1, 1, 4, "definition")
            .unwrap();
        i64_max = Some(i64::MAX);
    }

    ControlledIds {
        prio,
        decl,
        other,
        bad_fallback,
        all_bad,
        orphan,
        empty,
        i64_max,
        limit_4096_def,
        limit_4097_def,
    }
}

struct LocationFixture {
    _tmp: TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    gen_c: String,
    commit_a: String,
    commit_b: String,
    commit_c: String,
    ctrl_a: ControlledIds,
    ctrl_b: ControlledIds,
    ctrl_c: ControlledIds,
    current_before: Vec<u8>,
    index_baseline: BTreeMap<String, String>,
    repo_baseline: BTreeMap<String, String>,
}

impl LocationFixture {
    fn write_common(repo: &Path) {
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
        write_text(repo, "include/decl.h", "int decl_only_missing(int x);\n");
        write_text(
            repo,
            "src/impl.c",
            "#include \"decl.h\"\nint api_fn(int x);\nint api_fn(int x) { return x; }\n",
        );
        write_text(
            repo,
            "src/crlf_utf8.c",
            "// é\r\n/* é */ int alpha(void) { return 1; }\r\nint beta(void) { return 2; }\r\n",
        );
        write_text(repo, "src/utf8.c", UTF8_CONTENT);
        write_text(repo, SPECIAL_PATH, CRLF_UTF8_CONTENT);
        write_text(repo, "src/rename.c", "int old_name(void) { return 4; }\n");
    }

    fn new(with_limit: bool) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let repo = root.join("repo");
        let index = root.join("index");
        init_repo(&repo);
        Self::write_common(&repo);
        let commit_a = commit_all(&repo, "location A");
        let gen_a = build_generation(&repo, &index, &commit_a);
        let ctrl_a = inject_controlled_rows(&index, &gen_a, "a", with_limit);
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
        write_text(&repo, "src/b_only.c", "int seed_beta(void) { return 6; }\n");
        write_text(&repo, "src/rename.c", "int new_name(void) { return 5; }\n");
        let commit_b = commit_all(&repo, "location B");
        let gen_b = build_generation(&repo, &index, &commit_b);
        let ctrl_b = inject_controlled_rows(&index, &gen_b, "b", false);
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
        write_text(
            &repo,
            "src/c_only.c",
            "int seed_only_c(void) { return 7; }\n",
        );
        write_text(
            &repo,
            "src/rename.c",
            "int new_name_c(void) { return 8; }\n",
        );
        let commit_c = commit_all(&repo, "location C");
        let gen_c = build_generation(&repo, &index, &commit_c);
        let ctrl_c = inject_controlled_rows(&index, &gen_c, "c", false);
        for (left, right) in [(&gen_a, &gen_b), (&gen_b, &gen_c), (&gen_a, &gen_c)] {
            assert_ne!(left, right);
        }
        // Dirty live worktree/untracked after clean C snapshot; must never leak.
        write_text(
            &repo,
            "src/dual_a.c",
            "int dirty_live_symbol(void) { return 99; }\n",
        );
        write_text(
            &repo,
            "src/dirty_untracked.c",
            "int dirty_live(void) { return 1; }\n",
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
            ctrl_a,
            ctrl_b,
            ctrl_c,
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

    fn ctrl_for(&self, gen: &str) -> ControlledIds {
        if gen == self.gen_a {
            self.ctrl_a
        } else if gen == self.gen_b {
            self.ctrl_b
        } else {
            assert_eq!(gen, self.gen_c);
            self.ctrl_c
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

fn raw_git_blob(
    cache: &mut HashMap<(String, String), Option<Vec<u8>>>,
    repo: &Path,
    commit: &str,
    path: &str,
) -> Option<Vec<u8>> {
    let key = (commit.to_string(), path.to_string());
    if let Some(value) = cache.get(&key) {
        return value.clone();
    }
    let output = Command::new("git")
        .current_dir(repo)
        .args(["show", &format!("{commit}:{path}")])
        .output()
        .ok()?;
    let value = output.status.success().then_some(output.stdout);
    cache.insert(key, value.clone());
    value
}

fn oracle_safe_path(path: &str) -> bool {
    if path.is_empty()
        || path.len() > 4096
        || path.contains('\0')
        || path.chars().any(char::is_control)
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains(':')
    {
        return false;
    }
    path.split('/')
        .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn oracle_boundary(bytes: &[u8], position: usize) -> bool {
    position <= bytes.len() && (position == bytes.len() || (bytes[position] & 0xC0) != 0x80)
}

fn oracle_line_col(bytes: &[u8], offset: usize) -> (u32, u32) {
    let mut line = 1u32;
    let mut line_start = 0usize;
    for (index, byte) in bytes.iter().enumerate().take(offset) {
        if *byte == b'\n' {
            line += 1;
            line_start = index + 1;
        }
    }
    (line, (offset - line_start + 1) as u32)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OracleLocation {
    location_id: i64,
    path: String,
    role: String,
    start_byte: u32,
    end_byte: u32,
    line: u32,
    col: u32,
    end_line: u32,
    end_col: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OracleIdentity {
    snapshot_id: String,
    symbol_id: i64,
    name: String,
    scheme: String,
    kind: String,
    lang: String,
    container: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum OracleResolution {
    Unknown,
    NoReadable(OracleIdentity),
    Located(OracleIdentity, OracleLocation),
    LimitExceeded(String, i64),
}

fn oracle_location(fx: &LocationFixture, gen: &str, symbol_id: i64) -> OracleResolution {
    let db = fx.index.join("generations").join(gen).join("index.sqlite");
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let identity_row: Option<(i64, String, String, String, String, Option<String>)> = conn
        .query_row(
            "SELECT id,name,scheme,kind,lang,container FROM symbols WHERE id=?1",
            params![symbol_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()
        .unwrap();
    let Some((id, name, scheme, kind, lang, container)) = identity_row else {
        return OracleResolution::Unknown;
    };
    let identity = OracleIdentity {
        snapshot_id: gen.to_string(),
        symbol_id: id,
        name,
        scheme,
        kind,
        lang,
        container,
    };
    let commit = fx.commit_for(gen);
    let mut stmt = conn
        .prepare(
            "SELECT l.id,l.file_id,l.role,l.start_byte,l.end_byte,l.line,l.col,l.end_line,l.end_col, \
                    f.path,f.size \
             FROM symbol_locations l LEFT JOIN files f ON f.id=l.file_id \
             WHERE l.symbol_id=?1 ORDER BY l.id ASC LIMIT 4097",
        )
        .unwrap();
    let mut rows = stmt.query(params![symbol_id]).unwrap();
    let mut accessed = 0usize;
    let mut chosen: Option<OracleLocation> = None;
    let mut cache: HashMap<(String, String), Option<Vec<u8>>> = HashMap::new();
    while let Some(row) = rows.next().unwrap() {
        if accessed == MAX_SYMBOL_LOCATION_ROWS {
            return OracleResolution::LimitExceeded(gen.to_string(), symbol_id);
        }
        accessed += 1;
        let location_id: i64 = row.get(0).unwrap();
        let _file_id: i64 = row.get(1).unwrap();
        let role: String = row.get(2).unwrap();
        let start_i: i64 = row.get(3).unwrap();
        let end_i: i64 = row.get(4).unwrap();
        let line_i: i64 = row.get(5).unwrap();
        let col_i: i64 = row.get(6).unwrap();
        let end_line_i: i64 = row.get(7).unwrap();
        let end_col_i: i64 = row.get(8).unwrap();
        let db_path: Option<String> = row.get(9).unwrap();
        let db_size: Option<i64> = row.get(10).unwrap();
        let valid = (|| -> Option<OracleLocation> {
            if role.is_empty() || role.contains('\0') || role.chars().any(char::is_control) {
                return None;
            }
            let start = u32::try_from(start_i).ok()?;
            let end = u32::try_from(end_i).ok()?;
            let line = u32::try_from(line_i).ok()?;
            let col = u32::try_from(col_i).ok()?;
            let end_line = u32::try_from(end_line_i).ok()?;
            let end_col = u32::try_from(end_col_i).ok()?;
            if start >= end
                || line == 0
                || col == 0
                || end_line == 0
                || end_col == 0
                || end_line < line
            {
                return None;
            }
            if end_line == line && end_col <= col {
                return None;
            }
            let path = db_path?;
            let size_i = db_size?;
            if size_i < 0 || !oracle_safe_path(&path) {
                return None;
            }
            let blob = raw_git_blob(&mut cache, &fx.repo, commit, &path)?;
            if blob.len() as i64 != size_i {
                return None;
            }
            let start_u = start as usize;
            let end_u = end as usize;
            if end_u > blob.len()
                || !oracle_boundary(&blob, start_u)
                || !oracle_boundary(&blob, end_u)
            {
                return None;
            }
            if oracle_line_col(&blob, start_u) != (line, col)
                || oracle_line_col(&blob, end_u) != (end_line, end_col)
            {
                return None;
            }
            Some(OracleLocation {
                location_id,
                path,
                role: role.clone(),
                start_byte: start,
                end_byte: end,
                line,
                col,
                end_line,
                end_col,
            })
        })();
        let Some(location) = valid else {
            continue;
        };
        if location.role == "definition" {
            return OracleResolution::Located(identity, location);
        }
        let replace = match &chosen {
            None => true,
            Some(current) => {
                let new_priority = if location.role == "declaration" {
                    1u8
                } else {
                    2u8
                };
                let current_priority = if current.role == "declaration" {
                    1u8
                } else {
                    2u8
                };
                (new_priority, location.location_id) < (current_priority, current.location_id)
            }
        };
        if replace {
            chosen = Some(location);
        }
    }
    match chosen {
        Some(location) => OracleResolution::Located(identity, location),
        None => OracleResolution::NoReadable(identity),
    }
}

fn identity_value(identity: &OracleIdentity) -> Value {
    json!({
        "snapshot_id": &identity.snapshot_id,
        "symbol_id": identity.symbol_id,
        "name": &identity.name,
        "scheme": &identity.scheme,
        "kind": &identity.kind,
        "lang": &identity.lang,
        "container": &identity.container,
    })
}

fn oracle_expected_body(resolution: &OracleResolution) -> Value {
    match resolution {
        OracleResolution::Located(identity, location) => {
            let mut body = identity_value(identity);
            let obj = body.as_object_mut().unwrap();
            obj.insert("status".to_string(), json!("located"));
            obj.insert(
                "location".to_string(),
                json!({
                    "location_id": location.location_id,
                    "path": &location.path,
                    "role": &location.role,
                    "start_byte": location.start_byte,
                    "end_byte": location.end_byte,
                    "line": location.line,
                    "col": location.col,
                    "end_line": location.end_line,
                    "end_col": location.end_col,
                }),
            );
            body
        }
        OracleResolution::NoReadable(identity) => {
            let mut body = identity_value(identity);
            body.as_object_mut()
                .unwrap()
                .insert("status".to_string(), json!("no_readable_location"));
            body
        }
        _ => panic!("no 200 oracle body for {resolution:?}"),
    }
}

fn assert_location_shape(body: &Value, located: bool) {
    let obj = body.as_object().unwrap();
    let mut expected: BTreeSet<&str> = [
        "snapshot_id",
        "symbol_id",
        "name",
        "scheme",
        "kind",
        "lang",
        "container",
        "status",
    ]
    .into_iter()
    .collect();
    if located {
        expected.insert("location");
        let loc = body["location"].as_object().unwrap();
        assert_eq!(
            loc.keys().map(String::as_str).collect::<BTreeSet<_>>(),
            [
                "location_id",
                "path",
                "role",
                "start_byte",
                "end_byte",
                "line",
                "col",
                "end_line",
                "end_col"
            ]
            .into_iter()
            .collect::<BTreeSet<_>>()
        );
    } else {
        assert!(body.get("location").is_none());
    }
    assert_eq!(
        obj.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        expected
    );
    for forbidden in ["work", "total", "cursor", "next_cursor", "symbol"] {
        assert!(obj.get(forbidden).is_none(), "{forbidden} in {body}");
    }
}

async fn assert_location_matches_oracle(
    retained_port: u16,
    default_port: u16,
    fx: &LocationFixture,
    gen: &str,
    symbol_id: i64,
) -> Value {
    let resolution = oracle_location(fx, gen, symbol_id);
    let url = symbol_location_url(Some(gen), Some(&symbol_id.to_string()), "");
    match resolution {
        OracleResolution::Located(..) | OracleResolution::NoReadable(..) => {
            let (status, headers, body) =
                parity_raw(retained_port, default_port, "GET", &url).await;
            assert_eq!(status, 200, "{url}: {}", String::from_utf8_lossy(&body));
            let payload: Value = serde_json::from_slice(&body).unwrap();
            let located = matches!(resolution, OracleResolution::Located(..));
            assert_location_shape(&payload, located);
            let expected = oracle_expected_body(&resolution);
            assert_eq!(payload, expected, "{url}");
            assert_eq!(body, serde_json::to_vec(&expected).unwrap(), "{url}");
            assert_eq!(
                header_value(&headers, "content-type"),
                Some("application/json")
            );
            payload
        }
        OracleResolution::Unknown => {
            let (status, payload, _) = parity_get(retained_port, default_port, &url).await;
            assert_eq!(status, 404, "{url}: {payload}");
            assert_error_envelope(status, &payload, 404, "not_found");
            assert!(payload.get("status").is_none());
            assert!(payload.get("location").is_none());
            assert!(payload.get("work").is_none());
            payload
        }
        OracleResolution::LimitExceeded(..) => {
            let (status, payload, _) = parity_get(retained_port, default_port, &url).await;
            assert_eq!(status, 500, "{url}: {payload}");
            assert_error_envelope(status, &payload, 500, "symbol_location_limit_exceeded");
            assert!(payload.get("status").is_none());
            assert!(payload.get("location").is_none());
            assert!(payload.get("work").is_none());
            assert!(payload.get("snapshot_id").is_none());
            let message = payload["error"].as_str().unwrap();
            assert!(!message.contains("4096"), "{payload}");
            assert!(!message.contains("SELECT"), "{payload}");
            assert!(!message.contains("dual_a"), "{payload}");
            payload
        }
    }
}

fn assert_real_location_raw_git(
    fx: &LocationFixture,
    gen: &str,
    symbol_id: i64,
) -> (OracleIdentity, OracleLocation) {
    let OracleResolution::Located(identity, location) = oracle_location(fx, gen, symbol_id) else {
        panic!("expected located real symbol {symbol_id} in {gen}");
    };
    let mut cache = HashMap::new();
    let blob = raw_git_blob(&mut cache, &fx.repo, fx.commit_for(gen), &location.path)
        .expect("located path must be in raw Git tree");
    let start = location.start_byte as usize;
    let end = location.end_byte as usize;
    assert!(start < end && end <= blob.len());
    let slice = &blob[start..end];
    std::str::from_utf8(slice).expect("real parser raw Git byte range must be valid UTF-8");
    assert_eq!(
        slice,
        identity.name.as_bytes(),
        "real parser location byte range must cover the symbol name in the raw Git blob"
    );
    assert_eq!(oracle_line_col(&blob, start), (location.line, location.col));
    assert_eq!(
        oracle_line_col(&blob, end),
        (location.end_line, location.end_col)
    );
    (identity, location)
}

fn raw_symbol_ids_by_name(index: &Path, gen: &str, name: &str) -> Vec<i64> {
    let db = index.join("generations").join(gen).join("index.sqlite");
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut stmt = conn
        .prepare("SELECT id FROM symbols WHERE name=?1 ORDER BY id")
        .unwrap();
    stmt.query_map(params![name], |row| row.get(0))
        .unwrap()
        .map(|row| row.unwrap())
        .collect()
}

fn location_raw_rows(index: &Path, gen: &str, symbol_id: i64) -> Vec<(String, String)> {
    let db = index.join("generations").join(gen).join("index.sqlite");
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT l.role, f.path FROM symbol_locations l JOIN files f ON f.id=l.file_id \
             WHERE l.symbol_id=?1 ORDER BY l.id ASC",
        )
        .unwrap();
    stmt.query_map(params![symbol_id], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(|row| row.unwrap())
        .collect()
}

fn fixture_expected_location_body(fx: &LocationFixture, gen: &str, symbol_id: i64) -> Value {
    oracle_expected_body(&oracle_location(fx, gen, symbol_id))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_symbols_location_fixed_git_abc_oracle_parity_prefix_flow_and_hard_limit() {
    let fx = LocationFixture::new(true);
    for gen in [&fx.gen_a, &fx.gen_b, &fx.gen_c] {
        let shared_ids = raw_symbol_ids_by_name(&fx.index, gen, "shared_name");
        assert!(shared_ids.len() >= 3, "{gen}: shared_name identities");
        for id in shared_ids {
            let (identity, location) = assert_real_location_raw_git(&fx, gen, id);
            assert_eq!(identity.name, "shared_name");
            assert_eq!(location.role, "definition");
        }
        let api_ids = raw_symbol_ids_by_name(&fx.index, gen, "api_fn");
        assert_eq!(api_ids.len(), 1, "{gen}: real api_fn identity");
        let (_identity, api_loc) = assert_real_location_raw_git(&fx, gen, api_ids[0]);
        assert_eq!(api_loc.role, "definition");
        assert_eq!(api_loc.path, "src/impl.c");
        assert_eq!(
            location_raw_rows(&fx.index, gen, api_ids[0]),
            vec![
                ("declaration".to_string(), "src/impl.c".to_string()),
                ("definition".to_string(), "src/impl.c".to_string()),
            ]
        );
        let decl_ids = raw_symbol_ids_by_name(&fx.index, gen, "decl_only_missing");
        assert_eq!(decl_ids.len(), 1, "{gen}: real declaration-only identity");
        let (_id, decl_loc) = assert_real_location_raw_git(&fx, gen, decl_ids[0]);
        assert_eq!(decl_loc.role, "declaration");
        assert_eq!(decl_loc.path, "include/decl.h");
        assert_eq!(
            location_raw_rows(&fx.index, gen, decl_ids[0]),
            vec![("declaration".to_string(), "include/decl.h".to_string())]
        );
        let gamma_ids = raw_symbol_ids_by_name(&fx.index, gen, "gamma");
        assert_eq!(gamma_ids.len(), 1);
        let (_id, gamma_loc) = assert_real_location_raw_git(&fx, gen, gamma_ids[0]);
        assert_eq!(gamma_loc.role, "definition");
        assert_eq!(gamma_loc.path, SPECIAL_PATH);
        assert_eq!(gamma_loc.line, 2);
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
    let (port, server) = start_router(new_symbol_location_router(Arc::clone(&service))).await;
    let (c_port, c_server) = start_router(new_symbol_location_router(Arc::clone(&c_service))).await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let (default_b_port, default_b) = start_default_http(&fx.index, &fx.gen_b).await;
    let (default_c_port, default_c) = start_default_http(&fx.index, &fx.gen_c).await;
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

    let caps = http_json(default_a_port, "GET", "/api/v1/capabilities")
        .await
        .2;
    let endpoints = caps["endpoints"].as_array().unwrap();
    assert!(endpoints.iter().any(|value| value == LOCATION_ROUTE));
    assert!(endpoints.iter().any(|value| value == PREFIX_ROUTE));
    assert_eq!(caps["features"]["symbol_location_by_id"], true);
    assert_eq!(caps["features"]["symbol_name_prefix_top_k"], true);
    assert_eq!(caps["features"]["symbol_search"], true);
    assert_eq!(caps["limits"]["symbols_limit_max"], 500);
    assert_eq!(caps["limits"]["symbol_name_prefix_limit_default"], 20);
    assert_eq!(caps["limits"]["symbol_name_prefix_limit_max"], 100);

    for gen in [fx.gen_a.clone(), fx.gen_b.clone(), fx.gen_c.clone()] {
        let retained_port = port_for(&gen);
        let default_port = default_for(&gen);
        let pin = query_encode(&gen);
        // Prefix candidate -> location flow on the same fixed pin.
        for prefix in [
            "shared",
            "api_fn",
            "decl_only",
            "gamma",
            "old_name",
            "new_name",
            "new_name_c",
            "seed_",
        ] {
            let (status, prefix_payload, _) = parity_get(
                retained_port,
                default_port,
                &symbol_prefix_url(&gen, prefix, None),
            )
            .await;
            assert_eq!(status, 200, "{gen} {prefix}: {prefix_payload}");
            let entries = prefix_payload["entries"].as_array().unwrap();
            if matches!(prefix, "shared" | "api_fn" | "decl_only" | "gamma") {
                assert!(!entries.is_empty(), "{gen} {prefix}");
            }
            for entry in entries {
                let id = entry["symbol_id"].as_i64().unwrap();
                let body =
                    assert_location_matches_oracle(retained_port, default_port, &fx, &gen, id)
                        .await;
                assert_eq!(body["snapshot_id"], gen);
                assert_eq!(body["symbol_id"], id);
                assert_eq!(body["name"], entry["name"]);
                if body["status"] == "located" {
                    assert_location_shape(&body, true);
                }
            }
        }
        // Real Git source symbols and raw Git blob/byte-range oracle.
        let mut shared_paths = BTreeSet::new();
        for name in [
            "shared_name",
            "api_fn",
            "decl_only_missing",
            "gamma",
            "old_name",
            "new_name",
            "new_name_c",
            "seed_beta",
            "seed_only_c",
        ] {
            for id in raw_symbol_ids_by_name(&fx.index, &gen, name) {
                let (_identity, _location) = assert_real_location_raw_git(&fx, &gen, id);
                let body =
                    assert_location_matches_oracle(retained_port, default_port, &fx, &gen, id)
                        .await;
                assert_eq!(body["name"], name);
                assert_eq!(body["status"], "located");
                if name == "shared_name" {
                    shared_paths.insert(body["location"]["path"].as_str().unwrap().to_string());
                }
                if name == "api_fn" {
                    assert_eq!(body["location"]["role"], "definition");
                    assert_eq!(body["location"]["path"], "src/impl.c");
                }
                if name == "decl_only_missing" {
                    assert_eq!(body["location"]["role"], "declaration");
                    assert_eq!(body["location"]["path"], "include/decl.h");
                }
                if name == "gamma" {
                    assert_eq!(body["location"]["path"], SPECIAL_PATH);
                    let mut cache = HashMap::new();
                    let blob =
                        raw_git_blob(&mut cache, &fx.repo, fx.commit_for(&gen), SPECIAL_PATH)
                            .expect("special path raw Git blob");
                    let int_pos =
                        find_subsequence(&blob, b"int gamma").expect("int gamma in raw Git blob");
                    let start = int_pos + b"int ".len();
                    let end = start + b"gamma".len();
                    assert_eq!(&blob[start..end], b"gamma");
                    let (line, col) = oracle_line_col(&blob, start);
                    let (end_line, end_col) = oracle_line_col(&blob, end);
                    let line2_start = blob.iter().position(|byte| *byte == b'\n').unwrap() + 1;
                    let utf16_col = std::str::from_utf8(&blob[line2_start..start])
                        .unwrap()
                        .encode_utf16()
                        .count()
                        + 1;
                    assert_eq!(line, 2);
                    assert!(col as usize > utf16_col);
                    assert_eq!(body["location"]["start_byte"], start);
                    assert_eq!(body["location"]["end_byte"], end);
                    assert_eq!(body["location"]["line"], line);
                    assert_eq!(body["location"]["col"], col);
                    assert_eq!(body["location"]["end_line"], end_line);
                    assert_eq!(body["location"]["end_col"], end_col);
                    assert_eq!(body["location"]["role"], "definition");
                }
            }
        }
        assert_eq!(
            shared_paths,
            [
                "src/dual_a.c".to_string(),
                "src/dual_b.c".to_string(),
                SPECIAL_PATH.to_string(),
            ]
            .into_iter()
            .collect::<BTreeSet<_>>(),
            "{gen}"
        );
        // Rename/delete/add isolation in prefix candidate and location lookup.
        if gen == fx.gen_a {
            let (status, old_name, _) = parity_get(
                retained_port,
                default_port,
                &symbol_prefix_url(&gen, "old_name", None),
            )
            .await;
            assert_eq!(status, 200, "{old_name}");
            assert_eq!(old_name["entries"].as_array().unwrap().len(), 1);
        } else {
            let (status, old_name, _) = parity_get(
                retained_port,
                default_port,
                &symbol_prefix_url(&gen, "old_name", None),
            )
            .await;
            assert_eq!(status, 200, "{old_name}");
            assert_eq!(old_name["entries"], json!([]));
        }

        // Controlled SQLite rows (explicitly synthetic metadata, not passed
        // off as Git source symbols): priority/fallback/bad/orphan/empty.
        let ctrl = fx.ctrl_for(&gen);
        let prio =
            assert_location_matches_oracle(retained_port, default_port, &fx, &gen, ctrl.prio).await;
        assert_eq!(prio["status"], "located");
        assert_eq!(prio["location"]["role"], "definition");
        assert_eq!(prio["location"]["path"], "src/dual_b.c");
        let decl =
            assert_location_matches_oracle(retained_port, default_port, &fx, &gen, ctrl.decl).await;
        assert_eq!(decl["location"]["role"], "declaration");
        assert_eq!(decl["location"]["path"], "src/dual_a.c");
        let other =
            assert_location_matches_oracle(retained_port, default_port, &fx, &gen, ctrl.other)
                .await;
        assert_eq!(other["location"]["role"], "reference");
        let fallback = assert_location_matches_oracle(
            retained_port,
            default_port,
            &fx,
            &gen,
            ctrl.bad_fallback,
        )
        .await;
        assert_eq!(fallback["location"]["role"], "declaration");
        assert_eq!(fallback["location"]["path"], "src/dual_b.c");
        for id in [ctrl.all_bad, ctrl.empty] {
            let body =
                assert_location_matches_oracle(retained_port, default_port, &fx, &gen, id).await;
            assert_eq!(body["status"], "no_readable_location");
            assert!(body.get("location").is_none());
        }
        let orphan =
            assert_location_matches_oracle(retained_port, default_port, &fx, &gen, ctrl.orphan)
                .await;
        assert_eq!(orphan["status"], "no_readable_location");
        assert_eq!(orphan["scheme"], "scip");
        assert_eq!(orphan["kind"], "external");
        assert_eq!(orphan["lang"], "");
        assert_eq!(orphan["container"], Value::Null);
        assert!(orphan.get("location").is_none());
        let cross =
            assert_location_matches_oracle(retained_port, default_port, &fx, &gen, CROSS_ID).await;
        let variant = if gen == fx.gen_a {
            "a"
        } else if gen == fx.gen_b {
            "b"
        } else {
            "c"
        };
        assert_eq!(cross["snapshot_id"], gen);
        assert_eq!(cross["symbol_id"], CROSS_ID);
        assert_eq!(cross["name"], format!("cross_id_{variant}"));
        assert_eq!(cross["status"], "located");
        assert_eq!(cross["location"]["role"], "definition");
        let expected_cross_path = match variant {
            "a" => "src/dual_a.c",
            "b" => "src/dual_b.c",
            _ => "src/c_only.c",
        };
        assert_eq!(cross["location"]["path"], expected_cross_path);
        let unknown =
            assert_location_matches_oracle(retained_port, default_port, &fx, &gen, 9_999_999).await;
        assert_eq!(unknown["code"], "not_found");
        assert!(unknown.get("status").is_none());
        assert!(unknown.get("location").is_none());

        if gen == fx.gen_a {
            let max_id = ctrl.i64_max.expect("i64 max controlled row");
            assert_eq!(max_id, i64::MAX);
            let max_body =
                assert_location_matches_oracle(retained_port, default_port, &fx, &gen, max_id)
                    .await;
            assert_eq!(max_body["status"], "located");
            assert_eq!(max_body["location"]["role"], "definition");
            let long_zeros = "0".repeat(5000);
            let long_max_url = format!(
                "{LOCATION_ROUTE}?snapshot_id={pin}&symbol_id={long_zeros}{}",
                i64::MAX
            );
            let (status, long_body, long_raw) =
                parity_get(retained_port, default_port, &long_max_url).await;
            assert_eq!(status, 200, "{long_body}");
            assert_eq!(long_body, max_body);
            assert_eq!(long_raw, serde_json::to_vec(&max_body).unwrap());
            let leading_decl = format!(
                "{LOCATION_ROUTE}?snapshot_id={pin}&symbol_id=000{}",
                ctrl.decl
            );
            let (status, leading_payload, _) =
                parity_get(retained_port, default_port, &leading_decl).await;
            assert_eq!(status, 200, "{leading_payload}");
            assert_eq!(leading_payload, decl);
            let limit_4096 = ctrl.limit_4096_def.unwrap();
            let body_4096 =
                assert_location_matches_oracle(retained_port, default_port, &fx, &gen, limit_4096)
                    .await;
            assert_eq!(body_4096["status"], "located");
            assert_eq!(body_4096["location"]["role"], "definition");
            let limit_4097 = ctrl.limit_4097_def.unwrap();
            let oracle_4097 = oracle_location(&fx, &gen, limit_4097);
            assert_eq!(
                oracle_4097,
                OracleResolution::LimitExceeded(gen.clone(), limit_4097)
            );
            let limit_error =
                assert_location_matches_oracle(retained_port, default_port, &fx, &gen, limit_4097)
                    .await;
            assert_eq!(limit_error["code"], "symbol_location_limit_exceeded");
            assert!(limit_error["error"]
                .as_str()
                .unwrap()
                .contains("bounded location inspection limit"));
        }
    }

    // Old /api/v1/symbols and prefix/refs/relationships routes remain intact.
    let a_symbol = raw_symbol_ids_by_name(&fx.index, &fx.gen_a, "shared_name")[0];
    let (status, old_symbols, _) = parity_get(
        port,
        default_a_port,
        &format!(
            "/api/v1/symbols?name=shared_name&snapshot_id={}",
            query_encode(&fx.gen_a)
        ),
    )
    .await;
    assert_eq!(status, 200, "{old_symbols}");
    assert!(old_symbols["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .any(|symbol| symbol["name"] == "shared_name"));
    let (status, old_prefix, _) = parity_get(
        port,
        default_a_port,
        &symbol_prefix_url(&fx.gen_a, "shared", None),
    )
    .await;
    assert_eq!(status, 200, "{old_prefix}");
    let (status, old_refs, _) = parity_get(
        port,
        default_a_port,
        &format!(
            "/api/v1/refs?symbol_id={a_symbol}&snapshot_id={}",
            query_encode(&fx.gen_a)
        ),
    )
    .await;
    assert_eq!(status, 200, "{old_refs}");
    let (status, old_rel, _) = parity_get(
        port,
        default_a_port,
        &relationships_url(&fx.gen_a, a_symbol),
    )
    .await;
    assert_eq!(status, 200, "{old_rel}");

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
async fn retained_http_symbols_location_deadline_constructors_routes_strict_query_pin_head_and_no_default(
) {
    let fx = LocationFixture::new(false);
    let symbol_a = fx.ctrl_a.decl;
    let symbol_b = fx.ctrl_b.decl;
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (normal_port, normal_server) =
        start_router(new_symbol_location_router(Arc::clone(&service))).await;
    let (zero_port, zero_server) = start_router(new_symbol_location_router_with_deadline(
        Arc::clone(&service),
        Duration::ZERO,
    ))
    .await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let location_url = symbol_location_url(Some(&fx.gen_a), Some(&symbol_a.to_string()), "");
    let expected_a = fixture_expected_location_body(&fx, &fx.gen_a, symbol_a);
    let (status, payload, body) = parity_get(normal_port, default_a_port, &location_url).await;
    assert_eq!(status, 200, "{payload}");
    assert_location_shape(&payload, true);
    assert_eq!(payload, expected_a);
    assert_eq!(body, serde_json::to_vec(&expected_a).unwrap());
    let (zero_status, zero_payload, zero_body) =
        parity_get(zero_port, default_a_port, &location_url).await;
    assert_eq!(zero_status, 200, "{zero_payload}");
    assert_eq!(zero_payload, payload);
    assert_eq!(zero_body, body);

    // All thirty-two previous constructors keep their exact path sets
    // (symbols/location still 404).
    let probe_url = location_url.clone();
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
            "search_deadline",
            retained_file_xref_history_refs_blame_search_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "symbols_default",
            retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&service)),
        ),
        (
            "symbols_deadline",
            retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "files_default",
            retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(&service)),
        ),
        (
            "files_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "tree_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_router(Arc::clone(
                &service,
            )),
        ),
        (
            "tree_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "include_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(
                Arc::clone(&service),
            ),
        ),
        (
            "include_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "file_symbols_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router(
                Arc::clone(&service),
            ),
        ),
        (
            "file_symbols_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "xref_spans_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router(
                Arc::clone(&service),
            ),
        ),
        (
            "xref_spans_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "relationships_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router(
                Arc::clone(&service),
            ),
        ),
        (
            "relationships_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "tree_descendants_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router(
                Arc::clone(&service),
            ),
        ),
        (
            "tree_descendants_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "file_find_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router(
                Arc::clone(&service),
            ),
        ),
        (
            "file_find_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "files_prefix_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router(
                Arc::clone(&service),
            ),
        ),
        (
            "files_prefix_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "files_basename_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router(
                Arc::clone(&service),
            ),
        ),
        (
            "files_basename_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "files_basename_prefix_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router(
                Arc::clone(&service),
            ),
        ),
        (
            "files_basename_prefix_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "symbols_name_prefix_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router(
                Arc::clone(&service),
            ),
        ),
        (
            "symbols_name_prefix_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
    ] {
        assert_eq!(
            oneshot_status(app, "GET", &probe_url).await,
            StatusCode::NOT_FOUND,
            "{label}"
        );
    }

    // The new constructor mounts all twenty routes; non-mounted endpoints stay 404.
    let pin = query_encode(&fx.gen_a);
    let mounted = vec![
        (
            "file",
            format!(
                "/api/v1/file?path={}&snapshot_id={pin}",
                query_encode("src/impl.c")
            ),
        ),
        (
            "xref",
            format!(
                "/api/v1/xref?path={}&line=0&character=0&snapshot_id={pin}",
                query_encode("src/impl.c")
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
                query_encode("src/impl.c")
            ),
        ),
        (
            "file_symbols",
            format!(
                "/api/v1/file/symbols?path={}&snapshot_id={pin}",
                query_encode("src/impl.c")
            ),
        ),
        (
            "xref_spans",
            format!(
                "/api/v1/xref/spans?path={}&snapshot_id={pin}",
                query_encode("src/impl.c")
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
                query_encode("src/impl.c")
            ),
        ),
        (
            "files_prefix",
            format!(
                "/api/v1/files/prefix?snapshot_id={pin}&prefix={}",
                query_encode("src/")
            ),
        ),
        (
            "files_basename",
            format!("/api/v1/files/basename?snapshot_id={pin}&basename=dual_a.c"),
        ),
        (
            "files_basename_prefix",
            format!("/api/v1/files/basename-prefix?snapshot_id={pin}&prefix=dual"),
        ),
        (
            "symbols_name_prefix",
            symbol_prefix_url(&fx.gen_a, "shared", None),
        ),
        ("symbols_location", probe_url.clone()),
    ];
    for (label, uri) in &mounted {
        assert_ne!(
            oneshot_status(new_symbol_location_router(Arc::clone(&service)), "GET", uri).await,
            StatusCode::NOT_FOUND,
            "new constructor route {label} must be mounted"
        );
    }
    for unmounted in [
        "/api/v1/file/history?snapshot_id=x&path=src/impl.c",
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
        "/api/v1/symbols/name-substring?prefix=shared",
        "/api/v1/symbols/name-qualified?container=x&name=shared_name",
        "/api/v1/symbols/location-extra?snapshot_id=x&symbol_id=1",
    ] {
        assert_eq!(
            oneshot_status(
                new_symbol_location_router(Arc::clone(&service)),
                "GET",
                unmounted
            )
            .await,
            StatusCode::NOT_FOUND,
            "{unmounted}"
        );
    }
    for (label, url) in no_deadline_route_urls(
        &fx.gen_a,
        symbol_a,
        &location_url,
        &symbol_prefix_url(&fx.gen_a, "shared", None),
    ) {
        let (status, route_payload, _) = if label == "tree_descendants" {
            parity_get(zero_port, normal_port, &url).await
        } else {
            parity_get(zero_port, default_a_port, &url).await
        };
        assert_eq!(status, 200, "{label}: {route_payload}");
    }
    let search_url = format!(
        "/api/v1/search?q={}&snapshot_id={}",
        query_encode("shared_name"),
        query_encode(&fx.gen_a)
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
    let (status, zero_after, _) = parity_get(zero_port, default_a_port, &location_url).await;
    assert_eq!(status, 200, "{zero_after}");
    assert_eq!(zero_after, payload);

    // Strict query/pin/HEAD cases on the normal retained port.
    let mut bad_urls: Vec<(String, u16, &str)> = Vec::new();
    for raw in [
        format!("{LOCATION_ROUTE}?snapshot_id=x&snapshot_id=x&symbol_id={symbol_a}"),
        format!("{LOCATION_ROUTE}?snapshot_id={pin}&symbol_id={symbol_a}&symbol_id={symbol_a}"),
        format!("{LOCATION_ROUTE}?snapshot_id={pin}&symbol_id={symbol_a}&offset=1"),
        format!("{LOCATION_ROUTE}?snapshot_id={pin}&symbol_id={symbol_a}&limit=1"),
        format!("{LOCATION_ROUTE}?snapshot_id={pin}&symbol_id={symbol_a}&prefix=x"),
        format!("{LOCATION_ROUTE}?snapshot_id={pin}&symbol_id={symbol_a}&role=definition"),
        format!("{LOCATION_ROUTE}?snapshot_id={pin}&symbol_id={symbol_a}&cursor=x"),
        format!("{LOCATION_ROUTE}?snapshot_id={pin}&symbol_id={symbol_a}&work=1"),
        format!("{LOCATION_ROUTE}?snapshot_id={pin}&symbol_id={symbol_a}&%6Cimit=1"),
        format!("{LOCATION_ROUTE}?snapshot_id={pin}&%73ymbol_id={symbol_a}&symbol_id=2"),
        format!("{LOCATION_ROUTE}?snapshot_id={pin}&%73napshot_id={pin}&symbol_id={symbol_a}"),
        format!("{LOCATION_ROUTE}?snapshot_id=%FF&symbol_id={symbol_a}"),
        format!("{LOCATION_ROUTE}?symbol_id=%FF"),
        format!("{LOCATION_ROUTE}?snapshot_id={pin}&symbol_id={symbol_a}&%FF=1"),
        format!("{LOCATION_ROUTE}?snapshot_id={pin}&symbol_id={symbol_a}&%ZZ=1"),
        format!("{LOCATION_ROUTE}?snapshot_id={pin}&symbol_id=%31%ZZ"),
        format!("{LOCATION_ROUTE}?snapshot_id={pin}&symbol_id=%E4%B8"),
        format!("{LOCATION_ROUTE}?snapshot_id={pin}&symbol_id=%31&symbol_id=2"),
        format!("{LOCATION_ROUTE}?snapshot_id={pin}&symbol%5Fid=1&symbol_id=2"),
    ] {
        bad_urls.push((raw, 400, "bad_request"));
    }
    for raw_id in [
        "",
        "0",
        "-1",
        "+1",
        "%2B1",
        "1.0",
        "0x10",
        "1e2",
        "%201",
        "1%20",
        "%00",
        "999999999999999999999999999999",
        "9223372036854775808",
        "%EF%BC%91",
    ] {
        bad_urls.push((
            symbol_location_url(Some(&fx.gen_a), Some(raw_id), ""),
            400,
            "bad_request",
        ));
    }
    bad_urls.push((
        format!("{LOCATION_ROUTE}?snapshot_id={pin}"),
        400,
        "bad_request",
    ));
    bad_urls.push((
        format!("{LOCATION_ROUTE}?snapshot_id={pin}&symbol_id={symbol_a}&symbol_id="),
        400,
        "bad_request",
    ));
    // Missing/empty pin is 400; non-empty wrong/padded/whitespace/wrapped pin
    // is 409 before symbol_id parsing/validation.
    for url in [
        symbol_location_url(None, Some(&symbol_a.to_string()), ""),
        symbol_location_url(Some(""), Some(&symbol_a.to_string()), ""),
        format!("{LOCATION_ROUTE}?symbol_id={symbol_a}"),
    ] {
        bad_urls.push((url, 400, "bad_request"));
    }
    for (url, expected_status, expected_code) in bad_urls {
        let (status, error, _) = parity_get(normal_port, default_a_port, &url).await;
        assert_eq!(status, expected_status, "{url}: {error}");
        assert_error_envelope(status, &error, expected_status, expected_code);
    }
    let admission_before = service.admission_stats();
    for wrong_pin in [
        "   ",
        "  gen  ",
        "CURRENT",
        "gen_unknown",
        &format!("  {}  ", fx.gen_a),
        &fx.gen_c,
    ] {
        for symbol_id in [
            Some(symbol_b.to_string()),
            None,
            Some("0".to_string()),
            Some("bad".to_string()),
            Some("9223372036854775808".to_string()),
        ] {
            let url = match &symbol_id {
                Some(id) => symbol_location_url(Some(wrong_pin), Some(id), ""),
                None => format!("{LOCATION_ROUTE}?snapshot_id={}", query_encode(wrong_pin)),
            };
            let error =
                parity_typed_error(normal_port, default_a_port, &url, 409, "snapshot_mismatch")
                    .await;
            assert!(error.get("status").is_none(), "{url}: {error}");
            assert!(error.get("location").is_none(), "{url}: {error}");
            assert!(error.get("work").is_none(), "{url}: {error}");
        }
    }
    // Query extraction/validation precedes pin comparison.
    for raw in [
        format!("{LOCATION_ROUTE}?snapshot_id=wrong&symbol_id=1&unknown=1"),
        format!("{LOCATION_ROUTE}?snapshot_id=wrong&symbol_id=1&symbol_id=1"),
        format!("{LOCATION_ROUTE}?snapshot_id=wrong&symbol_id=%ZZ"),
        format!("{LOCATION_ROUTE}?snapshot_id=wrong&%FF=1"),
    ] {
        let (status, error, _) = parity_get(normal_port, default_a_port, &raw).await;
        assert_eq!(status, 400, "{raw}: {error}");
        assert_error_envelope(status, &error, 400, "bad_request");
    }
    // Encoded known key/value once decode; leading zeros and long zero-prefix
    // numeric ids are accepted.
    assert_eq!(
        service.admission_stats().executions_started_total,
        admission_before.executions_started_total
    );
    assert_eq!(
        service.admission_stats().queue_entries_total,
        admission_before.queue_entries_total
    );
    let encoded_keys = format!(
        "{LOCATION_ROUTE}?%73napshot_id={}&%73ymbol_id={}",
        query_encode(&fx.gen_a),
        query_encode(&symbol_a.to_string())
    );
    let (status, encoded_payload, encoded_body) =
        parity_get(normal_port, default_a_port, &encoded_keys).await;
    assert_eq!(status, 200, "{encoded_payload}");
    assert_eq!(encoded_payload, payload);
    assert_eq!(encoded_body, body);
    let long_zeros = "0".repeat(5000);
    let long_id_url =
        format!("{LOCATION_ROUTE}?snapshot_id={pin}&symbol_id={long_zeros}{symbol_a}");
    let (status, long_payload, long_body) =
        parity_get(normal_port, default_a_port, &long_id_url).await;
    assert_eq!(status, 200, "{long_payload}");
    assert_eq!(long_payload, payload);
    assert_eq!(long_body, body);
    let long_zero_url = format!("{LOCATION_ROUTE}?snapshot_id={pin}&symbol_id={long_zeros}0");
    let (status, long_zero_error, _) =
        parity_get(normal_port, default_a_port, &long_zero_url).await;
    assert_eq!(status, 400, "{long_zero_error}");
    assert_error_envelope(status, &long_zero_error, 400, "bad_request");
    let long_overflow_url =
        format!("{LOCATION_ROUTE}?snapshot_id={pin}&symbol_id={long_zeros}9223372036854775808");
    let (status, long_overflow_error, _) =
        parity_get(normal_port, default_a_port, &long_overflow_url).await;
    assert_eq!(status, 400, "{long_overflow_error}");
    assert_error_envelope(status, &long_overflow_error, 400, "bad_request");
    let head_before = service.admission_stats();
    for target in [
        location_url.clone(),
        symbol_location_url(Some(&fx.gen_a), Some("0"), ""),
        symbol_location_url(None, Some(&symbol_a.to_string()), ""),
        format!("{LOCATION_ROUTE}?snapshot_id=wrong&symbol_id=%ZZ"),
    ] {
        let (status, headers, head_body) = http_raw(normal_port, "HEAD", &target).await;
        assert_eq!(status, 405, "{target}");
        assert_eq!(header_value(&headers, "allow"), Some("GET"));
        assert!(head_body.is_empty());
    }
    assert_eq!(
        service.admission_stats().executions_started_total,
        head_before.executions_started_total
    );
    assert_eq!(
        service.admission_stats().queue_entries_total,
        head_before.queue_entries_total
    );
    for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
        let (status, _headers, _body) = http_raw(normal_port, method, &location_url).await;
        assert_eq!(status, 405, "{method}");
    }
    let (status, after_head, _) = parity_get(normal_port, default_a_port, &location_url).await;
    assert_eq!(status, 200, "{after_head}");
    assert_eq!(after_head, payload);

    // No-default service still requires the raw explicit pin; no Default
    // selector exists and failures never cold-load/capture.
    let no_default = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(no_default.pin_generation(&fx.gen_a).unwrap());
    let (nd_port, nd_server) =
        start_router(new_symbol_location_router(Arc::clone(&no_default))).await;
    let load_before = no_default.registry_status().load_attempts_total;
    let missing = assert_typed_error(
        nd_port,
        "GET",
        &symbol_location_url(None, Some(&symbol_a.to_string()), ""),
        400,
        "bad_request",
    )
    .await;
    assert!(missing["error"].as_str().unwrap().contains("snapshot_id"));
    assert_typed_error(
        nd_port,
        "GET",
        &symbol_location_url(Some(""), Some(&symbol_a.to_string()), ""),
        400,
        "bad_request",
    )
    .await;
    for bad in ["   ", "  gen  ", "unknown", fx.gen_b.as_str()] {
        assert_typed_error(
            nd_port,
            "GET",
            &symbol_location_url(Some(bad), Some("0"), ""),
            409,
            "snapshot_mismatch",
        )
        .await;
    }
    assert_eq!(no_default.admission_stats().executions_started_total, 0);
    assert_eq!(no_default.admission_stats().queue_entries_total, 0);
    assert_eq!(
        no_default.registry_status().load_attempts_total,
        load_before
    );
    assert_eq!(no_default.registry_status().default_generation, None);
    let (status, nd_payload, nd_body) = parity_get(nd_port, default_a_port, &location_url).await;
    assert_eq!(status, 200, "{nd_payload}");
    assert_eq!(nd_payload, expected_a);
    assert_eq!(nd_body, serde_json::to_vec(&expected_a).unwrap());
    let unknown_body =
        assert_location_matches_oracle(nd_port, default_a_port, &fx, &fx.gen_a, 9_999_999).await;
    assert_eq!(unknown_body["code"], "not_found");
    assert_eq!(
        no_default.registry_status().load_attempts_total,
        load_before
    );
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(no_default.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(normal_server).await;
    stop_router(zero_server).await;
    stop_router(nd_server).await;
    stop_router(default_a).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_symbols_location_queue_saturation_timeout_queued_rst_and_recovery_over_real_tcp(
) {
    let fx = LocationFixture::new(false);
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 1, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) = start_router(new_symbol_location_router(Arc::clone(&service))).await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let id_a = fx.ctrl_a.decl;
    let id_b = fx.ctrl_b.decl;
    let a_url = symbol_location_url(Some(&fx.gen_a), Some(&id_a.to_string()), "");
    let b_url = symbol_location_url(Some(&fx.gen_b), Some(&id_b.to_string()), "");
    let expected_a = fixture_expected_location_body(&fx, &fx.gen_a, id_a);
    let expected_b = fixture_expected_location_body(&fx, &fx.gen_b, id_b);
    let invalid_urls = [
        symbol_location_url(Some(&fx.gen_a), Some("0"), ""),
        symbol_location_url(Some(&fx.gen_a), None, ""),
        symbol_location_url(Some(&fx.gen_a), Some("bad"), ""),
        symbol_location_url(Some(&fx.gen_a), Some("9223372036854775808"), ""),
        format!(
            "{LOCATION_ROUTE}?snapshot_id={}&symbol_id=%00",
            query_encode(&fx.gen_a)
        ),
    ];
    let unknown_url = format!(
        "{LOCATION_ROUTE}?snapshot_id={}&symbol_id=1&unknown=1",
        query_encode(&fx.gen_a)
    );
    let duplicate_url = format!(
        "{LOCATION_ROUTE}?snapshot_id={}&symbol_id=1&symbol_id=1",
        query_encode(&fx.gen_a)
    );
    let malformed_url = format!(
        "{LOCATION_ROUTE}?snapshot_id={}&symbol_id=%ZZ",
        query_encode(&fx.gen_a)
    );
    let missing_pin_url = format!("{LOCATION_ROUTE}?symbol_id=1");
    let empty_pin_url = format!("{LOCATION_ROUTE}?snapshot_id=&symbol_id=1");
    let nonresident_c_invalid_url = symbol_location_url(Some(&fx.gen_c), Some("0"), "");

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
            &symbol_location_url(Some("   "), Some("0"), ""),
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

    let invalid_cases: Vec<(&str, &str)> = invalid_urls
        .iter()
        .map(|url| (url.as_str(), "bad_request"))
        .collect();
    let invalid_case_count = invalid_cases.len();
    let mut current_holder = Some((holder, release_holder));
    for (case_index, (url, expected_code)) in invalid_cases.into_iter().enumerate() {
        let (case_holder, case_release) = current_holder.take().unwrap();
        let queue_before = service.admission_stats().queue_entries_total;
        let executions_before = service.admission_stats().executions_started_total;
        let queued = {
            let url = url.to_string();
            tokio::spawn(async move { http_json(port, "GET", &url).await })
        };
        wait_until(
            Duration::from_secs(5),
            || service.status().waiting_queued_requests >= 1,
            "resident invalid symbol-location request queued",
        )
        .await;
        assert_eq!(
            service.admission_stats().queue_entries_total,
            queue_before + 1,
            "{url}"
        );
        case_release.send(()).unwrap();
        case_holder.await.unwrap();
        let (status, _headers, body, _) = queued.await.unwrap();
        assert_eq!(status, 400, "{url}: {body}");
        assert_error_envelope(status, &body, 400, expected_code);
        assert_eq!(
            service.admission_stats().executions_started_total,
            executions_before + 1,
            "{url}"
        );
        wait_admission_idle(&service).await;
        if case_index + 1 < invalid_case_count {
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
        "HTTP symbol-location A request queued",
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

    expect_symbol_location_queued_rst(&service, port, &a_url, &b_url).await;
    let (status, _headers, after_rst_b, _) = http_json(port, "GET", &b_url).await;
    assert_eq!(status, 200, "{after_rst_b}");
    assert_eq!(after_rst_b, expected_b);

    // Zero search deadline constructor: resident invalid-symbol request queues
    // behind a held worker and hits queue timeout 503 busy (NOT 504 deadline);
    // after release the same resident invalid input returns typed 400.
    let timeout_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_millis(150)),
    )
    .unwrap();
    drop(timeout_service.initialize_default(&fx.gen_a).unwrap());
    drop(timeout_service.pin_generation(&fx.gen_b).unwrap());
    let (timeout_port, timeout_server) = start_router(new_symbol_location_router_with_deadline(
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

    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(timeout_service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(timeout_server).await;
    stop_router(default_a).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_symbols_location_body_gate_head_direct_drop_and_rst_ownership_release() {
    let fx = LocationFixture::new(false);
    let id_a = fx.ctrl_a.decl;
    let id_b = fx.ctrl_b.decl;
    let id_c = fx.ctrl_c.decl;
    let held_url = symbol_location_url(Some(&fx.gen_a), Some(&id_a.to_string()), "");
    let b_url = symbol_location_url(Some(&fx.gen_b), Some(&id_b.to_string()), "");
    let c_url = symbol_location_url(Some(&fx.gen_c), Some(&id_c.to_string()), "");
    let expected_a = fixture_expected_location_body(&fx, &fx.gen_a, id_a);
    let expected_b = fixture_expected_location_body(&fx, &fx.gen_b, id_b);
    let expected_c = fixture_expected_location_body(&fx, &fx.gen_c, id_c);
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let gate = BodyGate::new();
    let app = new_symbol_location_router(Arc::clone(&service)).layer(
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
    assert_location_shape(&normal_payload, true);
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
        .expect("gated symbol-location response must produce its first body frame");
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
    .expect("draining gated symbol-location response must complete")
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
        "A release after gated symbol-location body drain",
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
    let direct_app = new_symbol_location_router_with_deadline(
        Arc::clone(&direct_service),
        Duration::from_secs(5),
    );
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
    let rst_app = new_symbol_location_router(Arc::clone(&rst_service)).layer(
        axum::middleware::from_fn_with_state(
            rst_gate.clone(),
            gate_symbol_location_body_first_frame,
        ),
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
        .expect("round2 gated symbol-location response must produce first body frame");
    rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after zero-linger client RST at symbol-location body gate",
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
async fn retained_http_symbols_location_old_layout_missing_table_is_sanitized_internal_500() {
    for layout in ["missing_table", "corrupt_schema"] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let repo = root.join("repo");
        let index = root.join("index");
        init_repo(&repo);
        write_text(&repo, "seed.c", "int seed_symbol(void) { return 0; }\n");
        let commit = commit_all(&repo, &format!("{layout} seed"));
        let gen = build_generation(&repo, &index, &commit);
        let db = index.join("generations").join(&gen).join("index.sqlite");
        let symbol_id: i64 = {
            let conn = Connection::open(&db).unwrap();
            let id = conn
                .query_row(
                    "SELECT id FROM symbols WHERE name='seed_symbol'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            match layout {
                "missing_table" => conn.execute_batch("DROP TABLE symbol_locations;").unwrap(),
                "corrupt_schema" => conn
                    .execute_batch(
                        "ALTER TABLE symbol_locations RENAME COLUMN role TO role_corrupt;",
                    )
                    .unwrap(),
                _ => panic!("unknown layout {layout}"),
            }
            id
        };
        let service =
            RetainedService::new(&index, &repo, service_options(1, 2, Duration::from_secs(2)))
                .unwrap();
        drop(service.initialize_default(&gen).unwrap());
        let (port, server) = start_router(new_symbol_location_router(Arc::clone(&service))).await;
        let (default_port, default_server) = start_default_http(&index, &gen).await;
        let url = symbol_location_url(Some(&gen), Some(&symbol_id.to_string()), "");
        let (status, error, body) = parity_get(port, default_port, &url).await;
        assert_eq!(status, 500, "{layout}: {error}");
        assert_error_envelope(status, &error, 500, "internal");
        assert_eq!(
            String::from_utf8(body).unwrap(),
            error.to_string(),
            "{layout}: typed 500 body must be exact JSON"
        );
        assert!(error.get("status").is_none());
        assert!(error.get("location").is_none());
        assert!(error.get("work").is_none());
        let message = error["error"].as_str().unwrap();
        assert!(!message.contains("symbol_locations"), "{layout}: {error}");
        assert!(!message.contains("role"), "{layout}: {error}");
        assert!(!message.contains("SELECT"), "{layout}: {error}");
        assert!(!message.contains("seed.c"), "{layout}: {error}");
        assert!(
            !message.contains(&index.display().to_string()),
            "{layout}: {error}"
        );
        assert_eq!(service.history_stats().active_sessions, 0);
        stop_router(server).await;
        stop_router(default_server).await;
    }
}
