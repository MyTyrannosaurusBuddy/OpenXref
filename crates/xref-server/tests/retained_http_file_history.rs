//! Retained opt-in fixed-generation HTTP tests for `GET /api/v1/file/history` (#234).
//!
//! Explicit 23-route retained constructor over real clean Git A/B/C/D snapshots
//! with merge/multiple parents, delete+recreate, rename boundary, unrelated
//! commits and non-monotonic times; independent raw Git rev-list/cat-file/
//! ls-tree/diff-tree oracle and same-pin default HTTP exact byte parity; HEAD
//! GET-fallback semantics, old 38 constructor absence and new 23-route exact
//! set; real TCP queue/timeout/queued RST/no-idle; deterministic body-gate
//! ownership, direct drop/RST and root/Git-failure lease release.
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
use serde::Serialize;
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

const ENDPOINT: &str = "/api/v1/file/history";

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
        &["config", "user.email", "retained-history@example.com"],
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

fn new_history_router(service: Arc<RetainedService>) -> axum::Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_router(service)
}

fn new_history_router_with_deadline(
    service: Arc<RetainedService>,
    deadline: Duration,
) -> axum::Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_router_with_deadline(service, deadline)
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
    repo_root: &Path,
) -> (u16, tokio::task::JoinHandle<()>) {
    let pool = SearcherPool::open_generation(index, generation, 2).unwrap();
    let app = xref_server::router_with_workers_and_history_root(
        pool,
        None,
        2,
        Vec::new(),
        Some(repo_root.to_path_buf()),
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

async fn gate_history_body_first_frame(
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
        "queued file-history RST request waiting",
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
        "queued file-history RST cancellation cleanup",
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

const RENAME_NOTE: &str = "file history is for this literal repo-relative path only; renames are not followed, so earlier commits may exist under a different path";

fn git_version() -> String {
    git_stdout(Path::new("."), &["--version"])
}

fn git_stdout(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .args(["--no-optional-locks", "--literal-pathspecs"])
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} failed to start: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn git_raw(repo: &Path, args: &[&str]) -> Vec<u8> {
    let output = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .args(["--no-optional-locks", "--literal-pathspecs"])
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} failed to start: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn git_with_env(repo: &Path, args: &[&str], envs: &[(&str, &str)]) -> String {
    let mut command = Command::new("git");
    command
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .args(["--no-optional-locks", "--literal-pathspecs"])
        .args(args)
        .current_dir(repo);
    for (key, value) in envs {
        command.env(key, value);
    }
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} failed to start: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn commit_all_env(repo: &Path, message: &str, author_ts: i64, committer_ts: i64) -> String {
    git(repo, &["add", "-A"]);
    let author_date = format!("{author_ts} +0000");
    let committer_date = format!("{committer_ts} +0000");
    git_with_env(
        repo,
        &["commit", "-q", "-m", message],
        &[
            ("GIT_AUTHOR_NAME", "History \"Tester\" \\ 中文"),
            ("GIT_AUTHOR_EMAIL", "history@example.com"),
            ("GIT_AUTHOR_DATE", &author_date),
            ("GIT_COMMITTER_NAME", "History Committer"),
            ("GIT_COMMITTER_EMAIL", "committer@example.com"),
            ("GIT_COMMITTER_DATE", &committer_date),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_TERMINAL_PROMPT", "0"),
        ],
    );
    git(repo, &["rev-parse", "HEAD"]).to_lowercase()
}

fn build_history_generation_at(repo: &Path, index: &Path, commit: &str) -> String {
    git(repo, &["checkout", "-q", "--detach", commit]);
    assert_eq!(git(repo, &["status", "--porcelain"]), "");
    let report = build_index(&IndexOptions::new(repo, index)).unwrap();
    assert!(!report.noop);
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
    assert_eq!(manifest["source_revision"]["status"], "clean");
    assert_eq!(manifest["source_revision"]["commit"], commit);
    generation
}

#[derive(Clone, Serialize, Debug)]
struct OracleEntry {
    commit: String,
    parents: Vec<String>,
    author_name: String,
    author_email: String,
    author_time: i64,
    committer_time: i64,
    subject: String,
}

fn parse_git_ident(value: &str) -> (String, String, i64) {
    let mut parts = value.rsplitn(3, ' ');
    let _timezone = parts.next().expect("timezone");
    let timestamp = parts
        .next()
        .expect("timestamp")
        .parse::<i64>()
        .expect("timestamp i64");
    let name_email = parts.next().expect("name/email");
    let (name, email) = name_email.rsplit_once('<').expect("email open");
    let email = email.strip_suffix('>').expect("email close");
    (name.trim().to_string(), email.to_string(), timestamp)
}

fn parse_commit_object_oracle(commit: &str, raw: &[u8]) -> OracleEntry {
    let header_end = raw.windows(2).position(|window| window == b"\n\n");
    let (header_bytes, message_bytes) = match header_end {
        Some(index) => (&raw[..index], &raw[index + 2..]),
        None => (raw, &b""[..]),
    };
    let header = String::from_utf8_lossy(header_bytes);
    let mut parents = Vec::new();
    let mut author = None;
    let mut committer_time = None;
    for line in header.lines() {
        if let Some(parent) = line.strip_prefix("parent ") {
            parents.push(parent.trim().to_lowercase());
        } else if let Some(ident) = line.strip_prefix("author ") {
            author = Some(parse_git_ident(ident));
        } else if let Some(ident) = line.strip_prefix("committer ") {
            committer_time = Some(parse_git_ident(ident).2);
        }
    }
    let (author_name, author_email, author_time) = author.expect("author header");
    let committer_time = committer_time.expect("committer header");
    let subject = String::from_utf8_lossy(message_bytes)
        .split('\n')
        .next()
        .unwrap_or("")
        .trim_end_matches('\r')
        .to_string();
    OracleEntry {
        commit: commit.to_lowercase(),
        parents,
        author_name,
        author_email,
        author_time,
        committer_time,
        subject,
    }
}

fn oracle_file_history(
    repo: &Path,
    recorded_commit: &str,
    path: &str,
    limit: usize,
    max_commits_scanned: usize,
    max_output_bytes: usize,
) -> Value {
    let shallow = git_stdout(repo, &["rev-parse", "--is-shallow-repository"]) == "true";
    assert_eq!(
        git_stdout(repo, &["cat-file", "-t", recorded_commit]),
        "commit"
    );
    let ls_tree = git_raw(repo, &["ls-tree", "-z", recorded_commit, "--", path]);
    let mut saw_blob = false;
    for record in ls_tree.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let tab = record
            .iter()
            .position(|byte| *byte == b'\t')
            .expect("ls-tree tab");
        let meta = String::from_utf8_lossy(&record[..tab]);
        let kind = meta.split_whitespace().nth(1);
        if &record[tab + 1..] == path.as_bytes() {
            assert_eq!(kind, Some("blob"));
            saw_blob = true;
        }
    }
    assert!(saw_blob, "oracle path must be a tracked blob at commit");

    let rev_limit = max_commits_scanned.checked_add(1).expect("scan overflow");
    let rev_list = git_stdout(
        repo,
        &[
            "rev-list",
            &format!("--max-count={rev_limit}"),
            recorded_commit,
        ],
    );
    let commits: Vec<String> = rev_list
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| line.to_lowercase())
        .collect();
    assert!(!commits.is_empty());
    let has_more_ancestry = commits.len() > max_commits_scanned;
    let process_count = commits.len().min(max_commits_scanned);
    let mut commits_scanned = 0usize;
    let mut selected: Vec<String> = Vec::new();
    let mut limit_reached = false;
    for commit in commits.iter().take(process_count) {
        commits_scanned += 1;
        let touched = git_raw(
            repo,
            &[
                "diff-tree",
                "--no-commit-id",
                "--name-only",
                "-r",
                "-m",
                "--root",
                "-z",
                commit,
                "--",
                path,
            ],
        );
        if !touched.is_empty() {
            if selected.len() >= limit {
                limit_reached = true;
                break;
            }
            selected.push(commit.clone());
        }
    }
    let scan_cap_reached = !limit_reached && has_more_ancestry;
    let mut entries: Vec<OracleEntry> = Vec::new();
    let mut output_bytes = 0usize;
    let mut output_limit_reached = false;
    for commit in &selected {
        let raw_commit = git_raw(repo, &["cat-file", "commit", commit]);
        let entry = parse_commit_object_oracle(commit, &raw_commit);
        let entry_size = serde_json::to_vec(&entry).unwrap().len();
        if output_bytes.saturating_add(entry_size) > max_output_bytes {
            output_limit_reached = true;
            break;
        }
        output_bytes = output_bytes.saturating_add(entry_size);
        entries.push(entry);
    }
    let truncated = limit_reached || scan_cap_reached || output_limit_reached;
    let mut reasons: Vec<&'static str> = Vec::new();
    if limit_reached {
        reasons.push("limit_reached");
    }
    if scan_cap_reached {
        reasons.push("commit_scan_limit_reached");
    }
    if output_limit_reached {
        reasons.push("output_byte_limit_reached");
    }
    if shallow {
        reasons.push("shallow_repository");
    }
    let entries_value: Vec<Value> = entries
        .iter()
        .map(|entry| serde_json::to_value(entry).unwrap())
        .collect();
    json!({
        "snapshot_id": Value::Null,
        "recorded_commit": recorded_commit.to_lowercase(),
        "path": path,
        "limit": limit,
        "max_commits_scanned": max_commits_scanned,
        "max_output_bytes": max_output_bytes,
        "entries": entries_value,
        "commits_scanned": commits_scanned,
        "output_bytes": output_bytes,
        "complete": reasons.is_empty(),
        "truncated": truncated,
        "shallow": shallow,
        "renames_followed": false,
        "rename_boundary_note": RENAME_NOTE,
        "incomplete_reasons": reasons,
    })
}

fn oracle_entry_sizes(
    repo: &Path,
    recorded_commit: &str,
    path: &str,
    limit: usize,
    max_commits_scanned: usize,
) -> Vec<usize> {
    let rev_limit = max_commits_scanned.checked_add(1).unwrap();
    let rev_list = git_stdout(
        repo,
        &[
            "rev-list",
            &format!("--max-count={rev_limit}"),
            recorded_commit,
        ],
    );
    let commits: Vec<String> = rev_list
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| line.to_lowercase())
        .collect();
    let process_count = commits.len().min(max_commits_scanned);
    let mut selected: Vec<String> = Vec::new();
    for commit in commits.iter().take(process_count) {
        let touched = git_raw(
            repo,
            &[
                "diff-tree",
                "--no-commit-id",
                "--name-only",
                "-r",
                "-m",
                "--root",
                "-z",
                commit,
                "--",
                path,
            ],
        );
        if !touched.is_empty() {
            if selected.len() >= limit {
                break;
            }
            selected.push(commit.clone());
        }
    }
    selected
        .iter()
        .map(|commit| {
            let raw = git_raw(repo, &["cat-file", "commit", commit]);
            serde_json::to_vec(&parse_commit_object_oracle(commit, &raw))
                .unwrap()
                .len()
        })
        .collect()
}

fn history_url(
    snapshot_id: &str,
    path: &str,
    limit: Option<usize>,
    max_commits_scanned: Option<usize>,
    max_output_bytes: Option<usize>,
    extra: &str,
) -> String {
    let mut url = format!(
        "{ENDPOINT}?snapshot_id={}&path={}",
        query_encode(snapshot_id),
        query_encode(path)
    );
    if let Some(limit) = limit {
        url.push_str(&format!("&limit={limit}"));
    }
    if let Some(max_commits_scanned) = max_commits_scanned {
        url.push_str(&format!("&max_commits_scanned={max_commits_scanned}"));
    }
    if let Some(max_output_bytes) = max_output_bytes {
        url.push_str(&format!("&max_output_bytes={max_output_bytes}"));
    }
    url.push_str(extra);
    url
}

fn fixture_manifest(index: &Path, gen: &str) -> Value {
    serde_json::from_slice(
        &fs::read(index.join("generations").join(gen).join("manifest.json")).unwrap(),
    )
    .unwrap()
}

fn verify_raw_git_tree_and_blobs(repo: &Path, commit: &str, expected_paths: &[&str]) {
    assert_eq!(git_stdout(repo, &["cat-file", "-t", commit]), "commit");
    let tree_oid = git_stdout(repo, &["rev-parse", &format!("{commit}^{{tree}}")]);
    assert_eq!(git_stdout(repo, &["cat-file", "-t", &tree_oid]), "tree");
    let ls_tree = git_raw(repo, &["ls-tree", "-r", "-z", commit]);
    let mut paths = BTreeSet::new();
    for record in ls_tree.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let tab = record.iter().position(|byte| *byte == b'\t').expect("tab");
        let meta = String::from_utf8_lossy(&record[..tab]);
        let fields: Vec<&str> = meta.split_whitespace().collect();
        assert_eq!(fields.len(), 3, "ls-tree fields: {record:?}");
        assert_eq!(fields[1], "blob");
        let oid = fields[2];
        let path = std::str::from_utf8(&record[tab + 1..]).unwrap();
        paths.insert(path.to_string());
        assert_eq!(git_stdout(repo, &["cat-file", "-t", oid]), "blob", "{path}");
        assert!(
            !git_raw(repo, &["cat-file", "blob", oid]).is_empty(),
            "raw blob must be readable: {path}"
        );
    }
    for expected in expected_paths {
        assert!(paths.contains(*expected), "{commit}: missing {expected}");
    }
}

struct HistoryFixture {
    _tmp: TempDir,
    repo: PathBuf,
    index: PathBuf,
    commit_a: String,
    commit_b: String,
    commit_c: String,
    commit_d: String,
    gen_a: String,
    gen_b: String,
    gen_c: String,
    gen_d: String,
    commit_by_gen: BTreeMap<String, String>,
    current_before: Vec<u8>,
    index_baseline: BTreeMap<String, String>,
    repo_baseline: BTreeMap<String, String>,
    generations_before: Vec<String>,
}

impl HistoryFixture {
    fn commit_for(&self, gen: &str) -> &str {
        self.commit_by_gen
            .get(gen)
            .expect("known fixture generation")
    }

    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let repo = root.join("repo");
        let index = root.join("index");
        init_repo(&repo);
        write_text(&repo, "src/target.c", "int target_fn(void) { return 1; }\n");
        write_text(&repo, "src/other.c", "int other_fn(void) { return 1; }\n");
        write_text(&repo, "src/old_name.c", "int old_fn(void) { return 1; }\n");
        write_text(&repo, SPECIAL_PATH, "int special_fn(void) { return 1; }\n");
        let commit_a = commit_all_env(
            &repo,
            "A add target \"quoted\" \\ 中文",
            1_700_000_300,
            1_700_000_300,
        );
        let branch = git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]);

        write_text(&repo, "src/other.c", "int other_fn(void) { return 2; }\n");
        let _commit_b1 =
            commit_all_env(&repo, "B1 change other only", 1_700_000_400, 1_700_000_100);
        write_text(&repo, "src/target.c", "int target_fn(void) { return 2; }\n");
        let commit_b = commit_all_env(&repo, "B2 change target", 1_700_000_010, 1_700_000_020);

        git(&repo, &["checkout", "-q", "-b", "side", &commit_a]);
        write_text(&repo, "src/side.c", "int side_fn(void) { return 1; }\n");
        let _commit_side = commit_all_env(&repo, "S side unrelated", 1_700_000_500, 1_700_000_500);

        git(&repo, &["checkout", "-q", &branch]);
        git_with_env(
            &repo,
            &["merge", "--no-ff", "-q", "side", "-m", "C merge side"],
            &[
                ("GIT_AUTHOR_NAME", "History \"Tester\" \\ 中文"),
                ("GIT_AUTHOR_EMAIL", "history@example.com"),
                ("GIT_AUTHOR_DATE", "1700000050 +0000"),
                ("GIT_COMMITTER_NAME", "History Committer"),
                ("GIT_COMMITTER_EMAIL", "committer@example.com"),
                ("GIT_COMMITTER_DATE", "1700000060 +0000"),
            ],
        );
        let commit_c = git(&repo, &["rev-parse", "HEAD"]).to_lowercase();

        fs::remove_file(repo.join("src/target.c")).unwrap();
        let _commit_d1 = commit_all_env(&repo, "D1 delete target", 1_700_000_600, 1_700_000_600);
        write_text(&repo, "src/target.c", "int target_fn(void) { return 3; }\n");
        write_text(&repo, SPECIAL_PATH, "int special_fn(void) { return 2; }\n");
        let _commit_d2 = commit_all_env(
            &repo,
            "D2 recreate target and special",
            1_700_000_200,
            1_700_000_700,
        );
        fs::remove_file(repo.join("src/old_name.c")).unwrap();
        write_text(&repo, "src/new_name.c", "int new_fn(void) { return 1; }\n");
        let commit_d = commit_all_env(&repo, "D3 rename old to new", 1_700_000_800, 1_700_000_050);

        let gen_a = build_history_generation_at(&repo, &index, &commit_a);
        let gen_b = build_history_generation_at(&repo, &index, &commit_b);
        let gen_c = build_history_generation_at(&repo, &index, &commit_c);
        let gen_d = build_history_generation_at(&repo, &index, &commit_d);
        assert_ne!(gen_a, gen_b);
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_c, gen_d);
        git(&repo, &["checkout", "-q", &branch]);
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]).to_lowercase(), commit_d);

        // Dirty live worktree + untracked file after clean D snapshot.
        write_text(
            &repo,
            "src/target.c",
            "int dirty_live(void) { return 99; }\n",
        );
        write_text(
            &repo,
            "src/dirty_untracked.c",
            "int dirty_live2(void) { return 0; }\n",
        );
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&current_before).trim(),
            gen_d.as_str()
        );
        let index_baseline = fingerprint_tree(&index);
        let repo_baseline = tree_snapshot(&repo);
        let generations_before = sorted_generation_dirs(&index);
        let mut commit_by_gen = BTreeMap::new();
        commit_by_gen.insert(gen_a.clone(), commit_a.clone());
        commit_by_gen.insert(gen_b.clone(), commit_b.clone());
        commit_by_gen.insert(gen_c.clone(), commit_c.clone());
        commit_by_gen.insert(gen_d.clone(), commit_d.clone());
        Self {
            _tmp: tmp,
            repo,
            index,
            commit_a,
            commit_b,
            commit_c,
            commit_d,
            gen_a,
            gen_b,
            gen_c,
            gen_d,
            commit_by_gen,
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
    }
}

const SPECIAL_PATH: &str = "src/特殊 文件+100%.c";

fn sorted_generation_dirs(index: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(index.join("generations"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[allow(clippy::too_many_arguments)]
async fn assert_history_payload_from_url(
    port: u16,
    default_port: u16,
    repo: &Path,
    gen: &str,
    commit: &str,
    url: &str,
    path: &str,
    limit: usize,
    max_commits_scanned: usize,
    max_output_bytes: usize,
) -> (Value, Vec<u8>) {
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
    let mut expected = oracle_file_history(
        repo,
        commit,
        path,
        limit,
        max_commits_scanned,
        max_output_bytes,
    );
    expected["snapshot_id"] = json!(gen);
    assert_eq!(payload, expected, "{url}: oracle mismatch");
    assert_eq!(
        body,
        serde_json::to_vec(&expected).unwrap(),
        "{url}: canonical oracle bytes"
    );
    (payload, body)
}

#[allow(clippy::too_many_arguments)]
async fn assert_history_page(
    port: u16,
    default_port: u16,
    repo: &Path,
    gen: &str,
    commit: &str,
    path: &str,
    limit: Option<usize>,
    max_commits_scanned: Option<usize>,
    max_output_bytes: Option<usize>,
    extra: &str,
) -> (Value, Vec<u8>) {
    let url = history_url(
        gen,
        path,
        limit,
        max_commits_scanned,
        max_output_bytes,
        extra,
    );
    assert_history_payload_from_url(
        port,
        default_port,
        repo,
        gen,
        commit,
        &url,
        path,
        limit.unwrap_or(20),
        max_commits_scanned.unwrap_or(256),
        max_output_bytes.unwrap_or(262_144),
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_file_history_real_git_abcd_merge_oracle_parity_pins_caps_and_encoded_paths()
{
    let fx = HistoryFixture::new();
    assert!(git_version().starts_with("git version "));
    eprintln!("history fixture git version: {}", git_version());
    assert!(
        !git(&fx.repo, &["status", "--porcelain"]).is_empty(),
        "fixture worktree must be dirty after clean D snapshot"
    );
    assert_eq!(
        git(&fx.repo, &["rev-parse", "HEAD"]).to_lowercase(),
        fx.commit_d
    );
    verify_raw_git_tree_and_blobs(
        &fx.repo,
        &fx.commit_a,
        &[
            "src/target.c",
            "src/other.c",
            "src/old_name.c",
            SPECIAL_PATH,
        ],
    );
    verify_raw_git_tree_and_blobs(
        &fx.repo,
        &fx.commit_b,
        &[
            "src/target.c",
            "src/other.c",
            "src/old_name.c",
            SPECIAL_PATH,
        ],
    );
    verify_raw_git_tree_and_blobs(
        &fx.repo,
        &fx.commit_c,
        &[
            "src/target.c",
            "src/other.c",
            "src/old_name.c",
            "src/side.c",
            SPECIAL_PATH,
        ],
    );
    verify_raw_git_tree_and_blobs(
        &fx.repo,
        &fx.commit_d,
        &[
            "src/target.c",
            "src/other.c",
            "src/new_name.c",
            "src/side.c",
            SPECIAL_PATH,
        ],
    );

    let service_ab = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service_ab.initialize_default(&fx.gen_a).unwrap());
    drop(service_ab.pin_generation(&fx.gen_b).unwrap());
    let service_cd = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service_cd.initialize_default(&fx.gen_c).unwrap());
    drop(service_cd.pin_generation(&fx.gen_d).unwrap());
    let (port_ab, server_ab) = start_router(new_history_router(Arc::clone(&service_ab))).await;
    let (port_cd, server_cd) = start_router(new_history_router(Arc::clone(&service_cd))).await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a, &fx.repo).await;
    let (default_b_port, default_b) = start_default_http(&fx.index, &fx.gen_b, &fx.repo).await;
    let (default_c_port, default_c) = start_default_http(&fx.index, &fx.gen_c, &fx.repo).await;
    let (default_d_port, default_d) = start_default_http(&fx.index, &fx.gen_d, &fx.repo).await;
    fs::write(fx.index.join("CURRENT"), b"gen-current-tombstone\n").unwrap();
    let port_for = |gen: &str| {
        if gen == fx.gen_c || gen == fx.gen_d {
            port_cd
        } else {
            port_ab
        }
    };
    let default_for = |gen: &str| {
        if gen == fx.gen_a {
            default_a_port
        } else if gen == fx.gen_b {
            default_b_port
        } else if gen == fx.gen_c {
            default_c_port
        } else {
            default_d_port
        }
    };
    let commit_for = |gen: &str| fx.commit_for(gen).to_string();
    let commits_of = |payload: &Value| -> Vec<String> {
        payload["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["commit"].as_str().unwrap().to_string())
            .collect()
    };

    // A: root commit only.
    let (a_target, _) = assert_history_page(
        port_for(&fx.gen_a),
        default_for(&fx.gen_a),
        &fx.repo,
        &fx.gen_a,
        &commit_for(&fx.gen_a),
        "src/target.c",
        None,
        None,
        None,
        "",
    )
    .await;
    assert_eq!(commits_of(&a_target), vec![fx.commit_a.clone()]);
    assert_eq!(a_target["snapshot_id"], fx.gen_a);
    assert_eq!(a_target["recorded_commit"], fx.commit_a);
    assert_eq!(a_target["path"], "src/target.c");
    assert_eq!(a_target["limit"], 20);
    assert_eq!(a_target["max_commits_scanned"], 256);
    assert_eq!(a_target["max_output_bytes"], 262_144);
    assert_eq!(a_target["complete"], true);
    assert_eq!(a_target["truncated"], false);
    assert_eq!(a_target["shallow"], false);
    assert_eq!(a_target["renames_followed"], false);
    assert_eq!(a_target["rename_boundary_note"], RENAME_NOTE);
    assert_eq!(a_target["incomplete_reasons"], json!([]));
    assert!(a_target["output_bytes"].as_u64().unwrap() > 0);
    let (a_special, _) = assert_history_page(
        port_for(&fx.gen_a),
        default_for(&fx.gen_a),
        &fx.repo,
        &fx.gen_a,
        &commit_for(&fx.gen_a),
        SPECIAL_PATH,
        None,
        None,
        None,
        "",
    )
    .await;
    assert_eq!(commits_of(&a_special), vec![fx.commit_a.clone()]);
    assert_eq!(a_special["path"], SPECIAL_PATH);

    // B2: B1 touches only other.c, so target history skips it (commits_scanned
    // still counts the unrelated ancestor).
    let (b_target, _) = assert_history_page(
        port_for(&fx.gen_b),
        default_for(&fx.gen_b),
        &fx.repo,
        &fx.gen_b,
        &commit_for(&fx.gen_b),
        "src/target.c",
        None,
        None,
        None,
        "",
    )
    .await;
    assert_eq!(
        commits_of(&b_target),
        vec![fx.commit_b.clone(), fx.commit_a.clone()]
    );
    assert_eq!(b_target["commits_scanned"], 3);
    assert_eq!(b_target["complete"], true);
    let (b_other, _) = assert_history_page(
        port_for(&fx.gen_b),
        default_for(&fx.gen_b),
        &fx.repo,
        &fx.gen_b,
        &commit_for(&fx.gen_b),
        "src/other.c",
        None,
        None,
        None,
        "",
    )
    .await;
    assert_eq!(b_other["entries"].as_array().unwrap().len(), 2);
    assert!(!commits_of(&b_other).contains(&fx.commit_b));
    assert!(commits_of(&b_other).contains(&fx.commit_a));

    // C merge with two parents: target is unchanged relative to first parent
    // B2 but differs from second parent side, so diff-tree -m includes M.
    let (c_target, _) = assert_history_page(
        port_for(&fx.gen_c),
        default_for(&fx.gen_c),
        &fx.repo,
        &fx.gen_c,
        &commit_for(&fx.gen_c),
        "src/target.c",
        None,
        None,
        None,
        "",
    )
    .await;
    let c_target_commits = commits_of(&c_target);
    assert_eq!(c_target_commits.len(), 3);
    assert!(
        c_target_commits.contains(&fx.commit_c),
        "{c_target_commits:?}"
    );
    assert!(
        c_target_commits.contains(&fx.commit_b),
        "{c_target_commits:?}"
    );
    assert!(
        c_target_commits.contains(&fx.commit_a),
        "{c_target_commits:?}"
    );
    assert_eq!(c_target["commits_scanned"], 5);
    assert_eq!(c_target["complete"], true);
    let (c_other, _) = assert_history_page(
        port_for(&fx.gen_c),
        default_for(&fx.gen_c),
        &fx.repo,
        &fx.gen_c,
        &commit_for(&fx.gen_c),
        "src/other.c",
        None,
        None,
        None,
        "",
    )
    .await;
    let c_other_commits = commits_of(&c_other);
    assert!(
        c_other_commits.contains(&fx.commit_c),
        "{c_other_commits:?}"
    );
    assert!(
        c_other_commits.contains(&fx.commit_a),
        "{c_other_commits:?}"
    );
    assert!(c_other_commits.len() <= 3);
    let (c_new_name_raw, _headers, _body) = parity_raw(
        port_for(&fx.gen_c),
        default_for(&fx.gen_c),
        "GET",
        &history_url(&fx.gen_c, "src/new_name.c", None, None, None, ""),
    )
    .await;
    assert_eq!(c_new_name_raw, 404);

    // D3: delete+recreate target, merge, non-monotonic times, unrelated skip,
    // rename boundary (new_name created at D3, old_name absent at recorded D3).
    let (d_target, d_target_body) = assert_history_page(
        port_for(&fx.gen_d),
        default_for(&fx.gen_d),
        &fx.repo,
        &fx.gen_d,
        &commit_for(&fx.gen_d),
        "src/target.c",
        None,
        None,
        None,
        "",
    )
    .await;
    let d_commits = commits_of(&d_target);
    assert_eq!(d_commits.len(), 5);
    assert!(d_commits.contains(&fx.commit_c));
    assert!(d_commits.contains(&fx.commit_b));
    assert!(d_commits.contains(&fx.commit_a));
    assert!(!d_commits.contains(&fx.commit_d));
    assert_eq!(d_target["commits_scanned"], 8);
    assert_eq!(d_target["complete"], true);
    assert_eq!(d_target["truncated"], false);
    assert_eq!(d_target["incomplete_reasons"], json!([]));
    assert_eq!(d_target["recorded_commit"], fx.commit_d);

    let (d_new_name, _) = assert_history_page(
        port_for(&fx.gen_d),
        default_for(&fx.gen_d),
        &fx.repo,
        &fx.gen_d,
        &commit_for(&fx.gen_d),
        "src/new_name.c",
        None,
        None,
        None,
        "",
    )
    .await;
    assert_eq!(commits_of(&d_new_name), vec![fx.commit_d.clone()]);
    for (path, expected_status, expected_code) in [
        ("src/old_name.c", 404, "not_found"),
        ("src/missing.c", 404, "not_found"),
        ("src", 404, "not_found"),
    ] {
        let (status, _headers, body) = parity_raw(
            port_for(&fx.gen_d),
            default_for(&fx.gen_d),
            "GET",
            &history_url(&fx.gen_d, path, None, None, None, ""),
        )
        .await;
        assert_eq!(
            status,
            expected_status,
            "{path}: {}",
            String::from_utf8_lossy(&body)
        );
        let payload: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["code"], expected_code, "{path}: {payload}");
        assert_eq!(payload["retryable"], false, "{path}: {payload}");
    }

    // Special literal path (spaces/Unicode/+/%) via once percent/form decode.
    let (d_special, _) = assert_history_page(
        port_for(&fx.gen_d),
        default_for(&fx.gen_d),
        &fx.repo,
        &fx.gen_d,
        &commit_for(&fx.gen_d),
        SPECIAL_PATH,
        None,
        None,
        None,
        "",
    )
    .await;
    assert_eq!(d_special["path"], SPECIAL_PATH);
    assert_eq!(d_special["entries"].as_array().unwrap().len(), 2);
    let special_commits = commits_of(&d_special);
    assert!(special_commits.contains(&fx.commit_a));
    assert!(!special_commits.contains(&fx.commit_d));

    // Raw once-decoded special path (`+` -> space, `%2B` literal plus, `%25`
    // literal percent) and encoded known keys.
    let raw_special = format!(
        "{ENDPOINT}?%73napshot_id={}&%70ath=src%2F%E7%89%B9%E6%AE%8A+%E6%96%87%E4%BB%B6%2B100%25.c",
        query_encode(&fx.gen_d)
    );
    let (raw_special_payload, _) = assert_history_payload_from_url(
        port_for(&fx.gen_d),
        default_for(&fx.gen_d),
        &fx.repo,
        &fx.gen_d,
        &commit_for(&fx.gen_d),
        &raw_special,
        SPECIAL_PATH,
        20,
        256,
        262_144,
    )
    .await;
    assert_eq!(raw_special_payload["path"], SPECIAL_PATH);
    assert_eq!(raw_special_payload, d_special);

    // Unknown query extensions (root/repo/commit) and repeated keys follow the
    // actual shared ApiQuery behavior; never select another root or revision.
    let extension_url = history_url(
        &fx.gen_d,
        "src/target.c",
        None,
        None,
        None,
        "&root=%2Ftmp%2Fother&repo=other&commit=deadbeef",
    );
    let (extension_payload, _) = assert_history_payload_from_url(
        port_for(&fx.gen_d),
        default_for(&fx.gen_d),
        &fx.repo,
        &fx.gen_d,
        &commit_for(&fx.gen_d),
        &extension_url,
        "src/target.c",
        20,
        256,
        262_144,
    )
    .await;
    assert_eq!(extension_payload["recorded_commit"], fx.commit_d);
    assert_eq!(extension_payload["entries"], d_target["entries"]);
    for extra in [
        "&limit=1&limit=2",
        "&path=src%2Fother.c",
        "&max_commits_scanned=1&max_commits_scanned=2",
        "&unknown=1&unknown=2",
    ] {
        let target = format!(
            "{ENDPOINT}?snapshot_id={}&path={}{extra}",
            query_encode(&fx.gen_d),
            query_encode("src/target.c")
        );
        let (r_status, r_headers, r_body) =
            parity_raw(port_for(&fx.gen_d), default_for(&fx.gen_d), "GET", &target).await;
        assert!(
            r_status == 200 || r_status == 400,
            "{extra}: {r_status} {}",
            String::from_utf8_lossy(&r_body)
        );
        if r_status == 200 {
            assert_eq!(
                header_value(&r_headers, "content-type"),
                Some("application/json")
            );
        }
    }

    // Limit K/K+1 boundaries: limit=1/2/4 truncate with limit_reached; exact
    // 5 entries complete; limit 100 same complete.
    for limit in [1usize, 2, 4] {
        let (payload, _) = assert_history_page(
            port_for(&fx.gen_d),
            default_for(&fx.gen_d),
            &fx.repo,
            &fx.gen_d,
            &commit_for(&fx.gen_d),
            "src/target.c",
            Some(limit),
            None,
            None,
            "",
        )
        .await;
        assert_eq!(payload["entries"].as_array().unwrap().len(), limit);
        assert_eq!(payload["truncated"], true);
        assert_eq!(payload["complete"], false);
        assert_eq!(payload["incomplete_reasons"], json!(["limit_reached"]));
    }
    for limit in [5usize, 100] {
        let (payload, _) = assert_history_page(
            port_for(&fx.gen_d),
            default_for(&fx.gen_d),
            &fx.repo,
            &fx.gen_d,
            &commit_for(&fx.gen_d),
            "src/target.c",
            Some(limit),
            None,
            None,
            "",
        )
        .await;
        assert_eq!(payload["entries"].as_array().unwrap().len(), 5);
        assert_eq!(payload["truncated"], false);
        assert_eq!(payload["complete"], true);
        assert_eq!(payload["incomplete_reasons"], json!([]));
    }

    // Scan cap exact/off-by-one, empty partial, and the subtle scan-cap-over-
    // limit-reached loop precedence (limit is filled exactly at the last
    // processed commit while older ancestry remains).
    let total_ancestors: usize = git_stdout(&fx.repo, &["rev-list", "--count", &fx.commit_d])
        .parse()
        .unwrap();
    assert_eq!(total_ancestors, 8);
    let (scan_exact, _) = assert_history_page(
        port_for(&fx.gen_d),
        default_for(&fx.gen_d),
        &fx.repo,
        &fx.gen_d,
        &commit_for(&fx.gen_d),
        "src/target.c",
        None,
        Some(total_ancestors),
        None,
        "",
    )
    .await;
    assert_eq!(scan_exact["complete"], true);
    assert_eq!(scan_exact["truncated"], false);
    let (scan_off1, _) = assert_history_page(
        port_for(&fx.gen_d),
        default_for(&fx.gen_d),
        &fx.repo,
        &fx.gen_d,
        &commit_for(&fx.gen_d),
        "src/target.c",
        None,
        Some(total_ancestors - 1),
        None,
        "",
    )
    .await;
    assert_eq!(scan_off1["commits_scanned"], total_ancestors - 1);
    assert_eq!(scan_off1["truncated"], true);
    assert_eq!(scan_off1["complete"], false);
    assert_eq!(
        scan_off1["incomplete_reasons"],
        json!(["commit_scan_limit_reached"])
    );
    let (scan_empty_partial, _) = assert_history_page(
        port_for(&fx.gen_d),
        default_for(&fx.gen_d),
        &fx.repo,
        &fx.gen_d,
        &commit_for(&fx.gen_d),
        "src/target.c",
        Some(10),
        Some(1),
        None,
        "",
    )
    .await;
    assert_eq!(scan_empty_partial["commits_scanned"], 1);
    assert_eq!(scan_empty_partial["entries"], json!([]));
    assert_eq!(scan_empty_partial["output_bytes"], 0);
    assert_eq!(scan_empty_partial["truncated"], true);
    assert_eq!(scan_empty_partial["complete"], false);
    assert_eq!(
        scan_empty_partial["incomplete_reasons"],
        json!(["commit_scan_limit_reached"])
    );
    let (scan_two, _) = assert_history_page(
        port_for(&fx.gen_d),
        default_for(&fx.gen_d),
        &fx.repo,
        &fx.gen_d,
        &commit_for(&fx.gen_d),
        "src/target.c",
        None,
        Some(2),
        None,
        "",
    )
    .await;
    assert_eq!(scan_two["commits_scanned"], 2);
    assert_eq!(scan_two["entries"].as_array().unwrap().len(), 1);
    assert_eq!(scan_two["entries"][0]["commit"], d_commits[0]);
    let (scan_limit_precedence, _) = assert_history_page(
        port_for(&fx.gen_c),
        default_for(&fx.gen_c),
        &fx.repo,
        &fx.gen_c,
        &commit_for(&fx.gen_c),
        "src/target.c",
        Some(2),
        Some(3),
        None,
        "",
    )
    .await;
    assert_eq!(
        scan_limit_precedence["entries"].as_array().unwrap().len(),
        2
    );
    assert_eq!(scan_limit_precedence["truncated"], true);
    assert_eq!(scan_limit_precedence["complete"], false);
    assert_eq!(
        scan_limit_precedence["incomplete_reasons"],
        json!(["commit_scan_limit_reached"])
    );

    // Output byte cap exact/off-by-one including empty partial.
    let entry_sizes = oracle_entry_sizes(&fx.repo, &fx.commit_d, "src/target.c", 20, 256);
    assert_eq!(entry_sizes.len(), 5);
    let total_entry_bytes: usize = entry_sizes.iter().sum();
    assert_eq!(
        d_target["output_bytes"].as_u64().unwrap() as usize,
        total_entry_bytes
    );
    for (
        max_bytes,
        expected_len,
        expected_output,
        expected_truncated,
        expected_complete,
        expected_reasons,
    ) in [
        (
            entry_sizes[0] - 1,
            0usize,
            0usize,
            true,
            false,
            json!(["output_byte_limit_reached"]),
        ),
        (
            entry_sizes[0],
            1usize,
            entry_sizes[0],
            true,
            false,
            json!(["output_byte_limit_reached"]),
        ),
        (
            entry_sizes[0] + entry_sizes[1],
            2usize,
            entry_sizes[0] + entry_sizes[1],
            true,
            false,
            json!(["output_byte_limit_reached"]),
        ),
        (
            total_entry_bytes - 1,
            4usize,
            entry_sizes[0] + entry_sizes[1] + entry_sizes[2] + entry_sizes[3],
            true,
            false,
            json!(["output_byte_limit_reached"]),
        ),
        (
            total_entry_bytes,
            5usize,
            total_entry_bytes,
            false,
            true,
            json!([]),
        ),
    ] {
        let (payload, _) = assert_history_page(
            port_for(&fx.gen_d),
            default_for(&fx.gen_d),
            &fx.repo,
            &fx.gen_d,
            &commit_for(&fx.gen_d),
            "src/target.c",
            None,
            None,
            Some(max_bytes),
            "",
        )
        .await;
        assert_eq!(
            payload["entries"].as_array().unwrap().len(),
            expected_len,
            "{max_bytes}"
        );
        assert_eq!(
            payload["output_bytes"].as_u64().unwrap() as usize,
            expected_output
        );
        assert_eq!(payload["truncated"], expected_truncated);
        assert_eq!(payload["complete"], expected_complete);
        assert_eq!(payload["incomplete_reasons"], expected_reasons);
        assert_eq!(payload["commits_scanned"], 8);
    }
    let (combined_caps, _) = assert_history_page(
        port_for(&fx.gen_d),
        default_for(&fx.gen_d),
        &fx.repo,
        &fx.gen_d,
        &commit_for(&fx.gen_d),
        "src/target.c",
        Some(2),
        None,
        Some(entry_sizes[0] - 1),
        "",
    )
    .await;
    assert_eq!(combined_caps["entries"], json!([]));
    assert_eq!(combined_caps["output_bytes"], 0);
    assert_eq!(combined_caps["truncated"], true);
    assert_eq!(combined_caps["complete"], false);
    assert_eq!(
        combined_caps["incomplete_reasons"],
        json!(["limit_reached", "output_byte_limit_reached"])
    );

    // Exact same-pin default HTTP bytes already asserted per query; direct
    // current tombstone/default server equality for D target.
    assert!(!server_ab.is_finished());
    assert!(!server_cd.is_finished());
    let _ = (
        default_a_port,
        default_b_port,
        default_c_port,
        &d_target_body,
    );
    let _ = (&fx.commit_a, &fx.commit_b, &fx.commit_c, &fx.commit_d);
    fs::write(fx.index.join("CURRENT"), &fx.current_before).unwrap();
    fx.assert_readonly_unchanged();
    assert_eq!(service_ab.history_stats().active_sessions, 0);
    assert_eq!(service_cd.history_stats().active_sessions, 0);
    stop_router(server_ab).await;
    stop_router(server_cd).await;
    stop_router(default_a).await;
    stop_router(default_b).await;
    stop_router(default_c).await;
    stop_router(default_d).await;
}

fn history_route_urls(gen: &str, symbol_id: i64) -> Vec<(&'static str, String)> {
    let pin = query_encode(gen);
    vec![
        ("file", format!("/api/v1/file?path=src/target.c&snapshot_id={pin}")),
        ("xref", format!("/api/v1/xref?path=src/target.c&line=0&character=0&snapshot_id={pin}")),
        (
            "file_history",
            history_url(gen, "src/target.c", None, None, None, ""),
        ),
        (
            "file_history_pages",
            format!("/api/v1/file/history/pages?snapshot_id={pin}&path=src/target.c"),
        ),
        ("refs", format!("/api/v1/refs?snapshot_id={pin}")),
        (
            "file_blame",
            format!("/api/v1/file/blame?snapshot_id={pin}&path=src/target.c&start_line=0&end_line=1"),
        ),
        ("search", format!("/api/v1/search?q=target_fn&snapshot_id={pin}")),
        ("symbols", format!("/api/v1/symbols?name=target_fn&snapshot_id={pin}")),
        ("files", format!("/api/v1/files?path=src&snapshot_id={pin}")),
        ("tree", format!("/api/v1/tree?path=src&depth=1&snapshot_id={pin}")),
        (
            "include",
            format!("/api/v1/include?path=src/target.c&line=0&target=decl.h&quoted=true&snapshot_id={pin}"),
        ),
        (
            "file_symbols",
            format!("/api/v1/file/symbols?path=src/target.c&snapshot_id={pin}"),
        ),
        (
            "xref_spans",
            format!("/api/v1/xref/spans?path=src/target.c&snapshot_id={pin}"),
        ),
        (
            "relationships",
            format!(
                "/api/v1/relationships?snapshot_id={pin}&symbol_id={symbol_id}&direction=outgoing"
            ),
        ),
        (
            "tree_descendants",
            format!("/api/v1/tree/descendants?snapshot_id={pin}&directory=src"),
        ),
        (
            "file_find",
            format!("/api/v1/file/find?snapshot_id={pin}&path=src/target.c&needle=return"),
        ),
        (
            "files_prefix",
            format!("/api/v1/files/prefix?snapshot_id={pin}&prefix=src/"),
        ),
        (
            "files_basename",
            format!("/api/v1/files/basename?snapshot_id={pin}&basename=target.c"),
        ),
        (
            "files_basename_prefix",
            format!("/api/v1/files/basename-prefix?snapshot_id={pin}&prefix=target"),
        ),
        (
            "symbols_name_prefix",
            format!("/api/v1/symbols/name-prefix?snapshot_id={pin}&prefix=target&limit=10"),
        ),
        (
            "symbols_location",
            format!("/api/v1/symbols/location?snapshot_id={pin}&symbol_id={symbol_id}"),
        ),
        (
            "symbols_name_substring",
            format!("/api/v1/symbols/name-substring?snapshot_id={pin}&substring=target&limit=10"),
        ),
        (
            "symbols_name_qualified",
            format!("/api/v1/symbols/name-qualified?snapshot_id={pin}&container=c&name=target_fn&limit=10"),
        ),
    ]
}

fn sample_symbol_id(index: &Path, gen: &str) -> i64 {
    let conn = Connection::open_with_flags(
        index.join("generations").join(gen).join("index.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    conn.query_row(
        "SELECT id FROM symbols WHERE name='target_fn' ORDER BY id LIMIT 1",
        [],
        |row| row.get(0),
    )
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_file_history_query_head_constructors_routes_and_deadline() {
    let fx = HistoryFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) = start_router(new_history_router(Arc::clone(&service))).await;
    let (zero_port, zero_server) = start_router(new_history_router_with_deadline(
        Arc::clone(&service),
        Duration::ZERO,
    ))
    .await;
    let (default_port, default_server) = start_default_http(&fx.index, &fx.gen_a, &fx.repo).await;
    let pin = query_encode(&fx.gen_a);
    let valid_url = history_url(&fx.gen_a, "src/target.c", None, None, None, "");

    // Query extractor is not a strict whitelist: same ApiQuery behavior and
    // once-decoding/malformed encoding parity with same-pin default HTTP.
    for target in [
        format!("{ENDPOINT}?snapshot_id={pin}"),
        format!("{ENDPOINT}?snapshot_id={pin}&path="),
        format!("{ENDPOINT}?snapshot_id={pin}&path=../escape"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=%2Fabs"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%2F%2Fx"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%2F.%2Fx"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%5Cx"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%2Fx%00"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%2Fx%0A"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%2Ftarget.c&limit=0"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%2Ftarget.c&limit=101"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%2Ftarget.c&limit=abc"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%2Ftarget.c&limit=-1"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%2Ftarget.c&limit=99999999999999999999999"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%2Ftarget.c&limit="),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%2Ftarget.c&max_commits_scanned=0"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%2Ftarget.c&max_commits_scanned=4097"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%2Ftarget.c&max_output_bytes=0"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%2Ftarget.c&max_output_bytes=1048577"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=%ZZ"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%2Ftarget.c&limit=1&limit=2"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%2Fother.c&path=src%2Ftarget.c"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%2Ftarget.c&unknown=1&unknown=2"),
    ] {
        let (status, _headers, body) = parity_raw(port, default_port, "GET", &target).await;
        assert!(
            status == 200 || status == 400 || status == 404,
            "{target}: {status} {}",
            String::from_utf8_lossy(&body)
        );
        if status == 400 || status == 404 {
            let error: Value = serde_json::from_slice(&body).unwrap();
            let expected_code = if status == 400 {
                "bad_request"
            } else {
                "not_found"
            };
            assert_eq!(error["code"], expected_code, "{target}: {error}");
            assert_eq!(error["retryable"], false, "{target}: {error}");
        }
    }
    let oversized = history_url(&fx.gen_a, &"a".repeat(4097), None, None, None, "");
    let (status, _headers, body) = parity_raw(port, default_port, "GET", &oversized).await;
    assert_eq!(status, 400, "{}", String::from_utf8_lossy(&body));

    // Encoded known keys/values decode once and match oracle bytes.
    let encoded_url = format!("{ENDPOINT}?%73napshot_id={pin}&%70ath=src%2Ftarget.c&%6Cimit=1");
    let (encoded_payload, _) = assert_history_payload_from_url(
        port,
        default_port,
        &fx.repo,
        &fx.gen_a,
        &fx.commit_a,
        &encoded_url,
        "src/target.c",
        1,
        256,
        262_144,
    )
    .await;
    assert_eq!(encoded_payload["limit"], 1);

    // Pin handling: missing/empty/trim-whitespace are local 400 with exact
    // parity; non-blank raw pins are byte-literal (padded/wrong/newline 409).
    for blank in ["", " ", "   ", "\t", " \t "] {
        let url = history_url(blank, "src/target.c", None, None, None, "");
        let (status, _headers, body) = parity_raw(port, default_port, "GET", &url).await;
        assert_eq!(status, 400, "{blank:?}: {}", String::from_utf8_lossy(&body));
        let error: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(error["code"], "bad_request");
    }
    let (status, _headers, body) = parity_raw(
        port,
        default_port,
        "GET",
        &format!("{ENDPOINT}?path=src%2Ftarget.c"),
    )
    .await;
    assert_eq!(status, 400, "{}", String::from_utf8_lossy(&body));
    for wrong in [
        "CURRENT".to_string(),
        "unknown".to_string(),
        format!(" {}", fx.gen_a),
        format!("{} ", fx.gen_a),
        format!("\t{}\t", fx.gen_a),
        format!("{}\n", fx.gen_a),
        fx.gen_c.clone(),
    ] {
        let url = history_url(&wrong, "src/target.c", None, None, None, "");
        let (status, headers, body) = http_raw(port, "GET", &url).await;
        assert_eq!(status, 409, "{wrong:?}: {}", String::from_utf8_lossy(&body));
        assert_eq!(
            header_value(&headers, "content-type"),
            Some("application/json")
        );
        let error: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(error.as_object().unwrap().len(), 3);
        for key in ["error", "code", "retryable"] {
            assert!(error.get(key).is_some(), "{wrong:?}: {error}");
        }
        assert_eq!(error["code"], "snapshot_mismatch", "{wrong:?}: {error}");
        assert_eq!(error["retryable"], false);
        assert!(error.get("entries").is_none());
        assert!(error.get("recorded_commit").is_none());
    }
    // Wrong pin precedes options/root/Git/path validation after a successful
    // extractor; missing path or nonnumeric limit fails in the extractor first.
    for suffix in [
        "&path=src%2Ftarget.c&limit=0",
        "&path=../escape&limit=0",
        "&path=src%2Ftarget.c&max_commits_scanned=0",
    ] {
        let url = format!("{ENDPOINT}?snapshot_id={}&{suffix}", query_encode("wrong"));
        let (status, _headers, body) = http_raw(port, "GET", &url).await;
        assert_eq!(status, 409, "{url}: {}", String::from_utf8_lossy(&body));
    }
    for target in [
        format!("{ENDPOINT}?snapshot_id=wrong&limit=0"),
        format!("{ENDPOINT}?snapshot_id=wrong&path=src%2Ftarget.c&limit=abc"),
        format!("{ENDPOINT}?snapshot_id=wrong"),
    ] {
        let (status, _headers, _body) = http_raw(port, "GET", &target).await;
        assert_eq!(status, 400, "{target}");
    }

    // HEAD uses the route's existing GET fallback: same status/content-type/
    // content-length, empty body, and actually executes the fixed-generation
    // handler/admission; errors keep the same fallback shape. Other methods 405.
    let (get_status, get_headers, get_body) = http_raw(port, "GET", &valid_url).await;
    assert_eq!(get_status, 200);
    let get_length = header_value(&get_headers, "content-length")
        .unwrap()
        .to_string();
    let before_head = service.admission_stats();
    let (head_status, head_headers, head_body) = http_raw(port, "HEAD", &valid_url).await;
    assert_eq!(head_status, 200);
    assert_eq!(
        header_value(&head_headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(
        header_value(&head_headers, "content-length"),
        Some(get_length.as_str())
    );
    assert!(head_body.is_empty());
    let after_head = service.admission_stats();
    assert_eq!(
        after_head.executions_started_total,
        before_head.executions_started_total + 1,
        "HEAD must execute the real fixed-generation handler"
    );
    for target in [
        history_url(&fx.gen_a, "src/missing.c", None, None, None, ""),
        format!("{ENDPOINT}?snapshot_id={pin}"),
        format!("{ENDPOINT}?snapshot_id=wrong&path=src%2Ftarget.c"),
    ] {
        let (get_status, get_headers, _get_body) = http_raw(port, "GET", &target).await;
        let (head_status, head_headers, head_body) = http_raw(port, "HEAD", &target).await;
        assert_eq!(head_status, get_status, "{target}");
        assert_eq!(
            header_value(&head_headers, "content-type"),
            header_value(&get_headers, "content-type"),
            "{target}"
        );
        assert_eq!(
            header_value(&head_headers, "content-length"),
            header_value(&get_headers, "content-length"),
            "{target}"
        );
        assert!(head_body.is_empty(), "{target}");
    }
    // Default route HEAD has the same GET-fallback shape.
    let (default_head_status, default_head_headers, default_head_body) =
        http_raw(default_port, "HEAD", &valid_url).await;
    assert_eq!(default_head_status, 200);
    assert_eq!(
        header_value(&default_head_headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(
        header_value(&default_head_headers, "content-length"),
        Some(get_length.as_str())
    );
    assert!(default_head_body.is_empty());
    for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
        let (status, _headers, _body) = http_raw(port, method, &valid_url).await;
        assert_eq!(status, 405, "{method}");
    }
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);

    // Zero search deadline does not affect file history; search still 504s.
    let (status, headers, zero_body) = parity_raw(zero_port, default_port, "GET", &valid_url).await;
    assert_eq!(status, 200);
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(zero_body, get_body);
    let search_url = format!("/api/v1/search?q=target_fn&snapshot_id={pin}");
    let (normal_search_status, _normal_search_headers, normal_search_body) =
        http_raw(port, "GET", &search_url).await;
    assert_eq!(normal_search_status, 200);
    let before_search = service.admission_stats();
    let (zero_search_status, _headers, zero_search_body) =
        http_raw(zero_port, "GET", &search_url).await;
    assert_eq!(
        zero_search_status,
        504,
        "{}",
        String::from_utf8_lossy(&zero_search_body)
    );
    let zero_search: Value = serde_json::from_slice(&zero_search_body).unwrap();
    assert_eq!(zero_search["code"], "search_deadline_exceeded");
    let after_search = service.admission_stats();
    assert_eq!(
        after_search.executions_started_total,
        before_search.executions_started_total + 1
    );
    assert_eq!(after_search.executing_now, 0);
    assert_eq!(after_search.in_flight_now, 0);
    assert_eq!(
        after_search.available_permits,
        service.max_concurrent_requests()
    );
    let (again_status, _headers, again_body) =
        parity_raw(zero_port, default_port, "GET", &valid_url).await;
    assert_eq!(again_status, 200);
    assert_eq!(again_body, get_body);
    assert!(!normal_search_body.is_empty());

    // Previous 22 routes regression on the new 23rd constructor; old 38
    // constructors keep file/history absent.
    let symbol_id = sample_symbol_id(&fx.index, &fx.gen_a);
    let route_urls = history_route_urls(&fx.gen_a, symbol_id);
    assert_eq!(route_urls.len(), 23);
    for (label, uri) in &route_urls {
        assert_ne!(
            oneshot_status(new_history_router(Arc::clone(&service)), "GET", uri).await,
            StatusCode::NOT_FOUND,
            "new constructor route {label} must be mounted"
        );
    }
    for (label, uri) in &route_urls {
        if *label == "file_history" {
            continue;
        }
        let status = oneshot_status(new_history_router(Arc::clone(&service)), "GET", uri).await;
        assert!(
            !status.is_server_error(),
            "previous route {label} must stay reachable: {status}"
        );
    }
    for (label, uri) in [
        (
            "file",
            format!("/api/v1/file?path=src/target.c&snapshot_id={pin}"),
        ),
        (
            "symbols",
            format!("/api/v1/symbols?name=target_fn&snapshot_id={pin}"),
        ),
        ("files", format!("/api/v1/files?path=src&snapshot_id={pin}")),
        (
            "tree",
            format!("/api/v1/tree?path=src&depth=1&snapshot_id={pin}"),
        ),
    ] {
        let (status, _headers, body) = parity_raw(port, default_port, "GET", &uri).await;
        assert_eq!(status, 200, "{label}: {}", String::from_utf8_lossy(&body));
    }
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
        ("old_36", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_router(Arc::clone(&service))),
        ("old_37", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
    ];
    assert_eq!(old_apps.len(), 38);
    for (label, app) in old_apps {
        assert_eq!(
            oneshot_status(app, "GET", &valid_url).await,
            StatusCode::NOT_FOUND,
            "old constructor {label} must keep file/history absent"
        );
    }
    for unmounted in [
        "/api/v1/file/history-extra?snapshot_id=x&path=src/target.c",
        "/api/v1/symbols/name-qualified-extra?container=x&name=y",
        "/api/v1/directory/history",
        "/api/v1/file/diff",
        "/api/v1/context",
        "/api/v1/health",
        "/api/v1/status",
        "/api/v1/stats",
        "/api/v1/capabilities",
        "/api/v1/workspace",
        "/api/v1/snapshots",
    ] {
        assert_eq!(
            oneshot_status(new_history_router(Arc::clone(&service)), "GET", unmounted).await,
            StatusCode::NOT_FOUND,
            "{unmounted}"
        );
    }
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    stop_router(server).await;
    stop_router(zero_server).await;
    stop_router(default_server).await;
}

async fn query_history_parity(
    index: &Path,
    repo_root: &Path,
    gen: &str,
    path: &str,
) -> (u16, Value, Vec<u8>) {
    let service = RetainedService::new(
        index,
        repo_root,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(gen).unwrap());
    let (port, server) = start_router(new_history_router(Arc::clone(&service))).await;
    let (default_port, default_server) = start_default_http(index, gen, repo_root).await;
    let url = history_url(gen, path, None, None, None, "");
    let (status, _headers, body) = parity_raw(port, default_port, "GET", &url).await;
    let payload: Value = serde_json::from_slice(&body).unwrap();
    stop_router(server).await;
    stop_router(default_server).await;
    (status, payload, body)
}

fn build_two_commit_repo(repo: &Path, index: &Path) -> (String, String, String) {
    init_repo(repo);
    write_text(repo, "src/target.c", "int target_fn(void) { return 1; }\n");
    let commit_a = commit_all_env(repo, "A add target", 1_700_000_100, 1_700_000_100);
    write_text(repo, "src/target.c", "int target_fn(void) { return 2; }\n");
    let commit_b = commit_all_env(repo, "B change target", 1_700_000_200, 1_700_000_200);
    let gen = build_history_generation_at(repo, index, &commit_b);
    (commit_a, commit_b, gen)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_file_history_error_mappings_root_git_state_and_shallow() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();

    // Dirty snapshot manifest: captured commit null/status dirty -> 409
    // snapshot_revision_unavailable, exact retained/default bytes.
    {
        let repo = base.join("dirty-repo");
        let index = base.join("dirty-index");
        init_repo(&repo);
        write_text(&repo, "src/target.c", "int target_fn(void) { return 1; }\n");
        let _a = commit_all_env(&repo, "A clean base", 1_700_000_100, 1_700_000_100);
        write_text(
            &repo,
            "src/target.c",
            "int target_fn(void) { return 999; }\n",
        );
        let report = build_index(&IndexOptions::new(&repo, &index)).unwrap();
        assert!(!report.noop);
        let gen = fs::read_to_string(index.join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();
        let manifest = fixture_manifest(&index, &gen);
        assert_eq!(manifest["source_revision"]["status"], "dirty");
        assert!(manifest["source_revision"]["commit"].is_null());
        let (status, payload, _) = query_history_parity(&index, &repo, &gen, "src/target.c").await;
        assert_eq!(status, 409);
        assert_eq!(payload["code"], "snapshot_revision_unavailable");
        assert_eq!(payload["retryable"], false);
        assert!(payload["error"].as_str().unwrap().contains("dirty"));
        assert!(payload.get("entries").is_none());
    }

    // Synthetic manifest metadata mutation: legacy manifest without
    // source_revision is explicit, not empty history.
    {
        let repo = base.join("legacy-repo");
        let index = base.join("legacy-index");
        let (_a, _b, gen) = build_two_commit_repo(&repo, &index);
        let manifest_path = index.join("generations").join(&gen).join("manifest.json");
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        manifest.as_object_mut().unwrap().remove("source_revision");
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let (status, payload, _) = query_history_parity(&index, &repo, &gen, "src/target.c").await;
        assert_eq!(status, 409);
        assert_eq!(payload["code"], "snapshot_revision_unavailable");
        assert!(payload["error"]
            .as_str()
            .unwrap()
            .contains("source_revision"));
    }

    // Synthetic manifest metadata mutation: invalid recorded commit id and
    // syntactically valid but locally missing commit object stay distinct.
    {
        let repo = base.join("bad-commit-id-repo");
        let index = base.join("bad-commit-id-index");
        let (_a, _b, gen) = build_two_commit_repo(&repo, &index);
        let manifest_path = index.join("generations").join(&gen).join("manifest.json");
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        manifest["source_revision"]["commit"] = json!("not-a-commit");
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let (status, payload, _) = query_history_parity(&index, &repo, &gen, "src/target.c").await;
        assert_eq!(status, 409);
        assert_eq!(payload["code"], "snapshot_revision_unavailable");

        manifest["source_revision"]["commit"] = json!("0".repeat(40));
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let (status, payload, _) = query_history_parity(&index, &repo, &gen, "src/target.c").await;
        assert_eq!(status, 409);
        assert_eq!(payload["code"], "history_object_missing");
        assert_eq!(payload["retryable"], false);
    }

    // Non-Git plain directory snapshot: kind directory/status unknown -> 409
    // snapshot_revision_unavailable.
    {
        let plain = base.join("plain");
        let index = base.join("plain-index");
        fs::create_dir_all(&plain).unwrap();
        write_text(
            &plain,
            "src/target.c",
            "int target_fn(void) { return 1; }\n",
        );
        let report = build_index(&IndexOptions::new(&plain, &index)).unwrap();
        assert!(!report.noop);
        let gen = fs::read_to_string(index.join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();
        let manifest = fixture_manifest(&index, &gen);
        assert_eq!(manifest["source_revision"]["kind"], "directory");
        assert_eq!(manifest["source_revision"]["status"], "unknown");
        let (status, payload, _) = query_history_parity(&index, &plain, &gen, "src/target.c").await;
        assert_eq!(status, 409);
        assert_eq!(payload["code"], "snapshot_revision_unavailable");
    }

    // Fixed authorized repo_root only: non-Git dir and missing dir are
    // history_repository_unavailable and never fall back to the manifest root.
    {
        let repo = base.join("root-repo");
        let index = base.join("root-index");
        let (_a, _b, gen) = build_two_commit_repo(&repo, &index);
        let not_git = base.join("not-a-git-dir");
        fs::create_dir_all(&not_git).unwrap();
        for bad_root in [not_git.as_path(), base.join("missing-root").as_path()] {
            let (status, payload, _) =
                query_history_parity(&index, bad_root, &gen, "src/target.c").await;
            assert_eq!(status, 409, "{bad_root:?}: {payload}");
            assert_eq!(payload["code"], "history_repository_unavailable");
            assert_eq!(payload["retryable"], false);
        }
        // Another valid Git repo is used as-is (never falls back to manifest
        // root): its missing recorded commit is history_object_missing.
        let other = base.join("other-repo");
        init_repo(&other);
        write_text(&other, "src/target.c", "int other(void) { return 0; }\n");
        let _other_commit = commit_all_env(&other, "other commit", 1_700_000_000, 1_700_000_000);
        let (status, payload, _) = query_history_parity(&index, &other, &gen, "src/target.c").await;
        assert_eq!(status, 409);
        assert_eq!(payload["code"], "history_object_missing");
    }

    // Partial clone/promisor configuration after clean capture ->
    // history_repository_unsupported (no lazy fetch).
    {
        let repo = base.join("partial-repo");
        let index = base.join("partial-index");
        let (_a, _b, gen) = build_two_commit_repo(&repo, &index);
        git(&repo, &["config", "extensions.partialClone", "origin"]);
        let (status, payload, _) = query_history_parity(&index, &repo, &gen, "src/target.c").await;
        assert_eq!(status, 409);
        assert_eq!(payload["code"], "history_repository_unsupported");
        assert!(payload["error"].as_str().unwrap().contains("partialClone"));

        let promisor_repo = base.join("promisor-repo");
        let promisor_index = base.join("promisor-index");
        let (_a2, _b2, gen2) = build_two_commit_repo(&promisor_repo, &promisor_index);
        git(
            &promisor_repo,
            &["config", "remote.origin.promisor", "true"],
        );
        let (status, payload, _) =
            query_history_parity(&promisor_index, &promisor_repo, &gen2, "src/target.c").await;
        assert_eq!(status, 409);
        assert_eq!(payload["code"], "history_repository_unsupported");
        assert!(payload["error"].as_str().unwrap().contains("promisor"));
    }

    // Missing local parent commit object and missing recorded-commit tree
    // object -> 409 history_object_missing, exact retained/default parity.
    {
        let repo = base.join("missing-parent-repo");
        let index = base.join("missing-parent-index");
        let (parent, _child, gen) = build_two_commit_repo(&repo, &index);
        let parent_obj = repo
            .join(".git")
            .join("objects")
            .join(&parent[..2])
            .join(&parent[2..]);
        assert!(parent_obj.is_file());
        fs::remove_file(&parent_obj).unwrap();
        let (status, payload, _) = query_history_parity(&index, &repo, &gen, "src/target.c").await;
        assert_eq!(status, 409);
        assert_eq!(payload["code"], "history_object_missing");
        assert_eq!(payload["retryable"], false);

        let repo2 = base.join("missing-tree-repo");
        let index2 = base.join("missing-tree-index");
        let (_parent2, child2, gen2) = build_two_commit_repo(&repo2, &index2);
        let tree_oid = git(&repo2, &["rev-parse", &format!("{child2}^{{tree}}")]);
        let tree_obj = repo2
            .join(".git")
            .join("objects")
            .join(&tree_oid[..2])
            .join(&tree_oid[2..]);
        if tree_obj.is_file() {
            fs::remove_file(&tree_obj).unwrap();
        } else {
            // Packed objects: force a loose copy/removal via git unpack-objects
            // is unnecessary; skip only when the fixture object is packed.
            panic!("expected loose tree object at {}", tree_obj.display());
        }
        let (status, payload, _) =
            query_history_parity(&index2, &repo2, &gen2, "src/target.c").await;
        assert_eq!(status, 409);
        assert_eq!(payload["code"], "history_object_missing");
    }

    // Absence at recorded commit is typed 404 not_found (tracked directory,
    // missing path, live dirty untracked path), exact parity and no entries.
    {
        let repo = base.join("absence-repo");
        let index = base.join("absence-index");
        let (_a, _b, gen) = build_two_commit_repo(&repo, &index);
        write_text(&repo, "src/live_only.c", "int live(void) { return 0; }\n");
        for path in ["src/missing.c", "src/live_only.c", "src"] {
            let (status, payload, _) = query_history_parity(&index, &repo, &gen, path).await;
            assert_eq!(status, 404, "{path}: {payload}");
            assert_eq!(payload["code"], "not_found", "{path}");
            assert_eq!(payload["retryable"], false);
            assert!(payload.get("entries").is_none());
        }
    }

    // Shallow repository is explicit partial 200 (never complete/empty), with
    // raw Git rev-list oracle parity; shallow plus limit adds both reasons.
    {
        let repo = base.join("shallow-repo");
        let index = base.join("shallow-index");
        init_repo(&repo);
        write_text(&repo, "src/target.c", "int target_fn(void) { return 1; }\n");
        let _a = commit_all_env(&repo, "A add target", 1_700_000_100, 1_700_000_100);
        write_text(&repo, "src/target.c", "int target_fn(void) { return 2; }\n");
        let commit_b = commit_all_env(&repo, "B change target", 1_700_000_200, 1_700_000_200);
        write_text(&repo, "src/other.c", "int other_fn(void) { return 1; }\n");
        let commit_c = commit_all_env(&repo, "C add other", 1_700_000_300, 1_700_000_300);
        fs::write(repo.join(".git").join("shallow"), format!("{commit_b}\n")).unwrap();
        assert_eq!(
            git(&repo, &["rev-parse", "--is-shallow-repository"]),
            "true"
        );
        let gen = build_history_generation_at(&repo, &index, &commit_c);
        let service =
            RetainedService::new(&index, &repo, service_options(1, 2, Duration::from_secs(2)))
                .unwrap();
        drop(service.initialize_default(&gen).unwrap());
        let (port, server) = start_router(new_history_router(Arc::clone(&service))).await;
        let (default_port, default_server) = start_default_http(&index, &gen, &repo).await;
        let (payload, _) = assert_history_page(
            port,
            default_port,
            &repo,
            &gen,
            &commit_c,
            "src/target.c",
            None,
            None,
            None,
            "",
        )
        .await;
        assert_eq!(payload["shallow"], true);
        assert_eq!(payload["complete"], false);
        assert_eq!(payload["truncated"], false);
        assert_eq!(payload["incomplete_reasons"], json!(["shallow_repository"]));
        assert!(!payload["entries"].as_array().unwrap().is_empty());
        let (limited, _) = assert_history_page(
            port,
            default_port,
            &repo,
            &gen,
            &commit_c,
            "src/target.c",
            Some(1),
            None,
            None,
            "",
        )
        .await;
        assert_eq!(limited["shallow"], true);
        assert_eq!(limited["truncated"], false);
        assert_eq!(limited["complete"], false);
        assert_eq!(limited["incomplete_reasons"], json!(["shallow_repository"]));
        assert_eq!(limited["entries"].as_array().unwrap().len(), 1);
        stop_router(server).await;
        stop_router(default_server).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_file_history_queue_timeout_queued_rst_no_idle_and_head_admission() {
    let fx = HistoryFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 1, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) = start_router(new_history_router(Arc::clone(&service))).await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a, &fx.repo).await;
    let a_url = history_url(&fx.gen_a, "src/target.c", None, None, None, "");
    let b_url = history_url(&fx.gen_b, "src/target.c", None, None, None, "");
    let c_url = history_url(&fx.gen_c, "src/target.c", None, None, None, "");
    let mut expected_a =
        oracle_file_history(&fx.repo, &fx.commit_a, "src/target.c", 20, 256, 262_144);
    expected_a["snapshot_id"] = json!(fx.gen_a);
    let mut expected_b =
        oracle_file_history(&fx.repo, &fx.commit_b, "src/target.c", 20, 256, 262_144);
    expected_b["snapshot_id"] = json!(fx.gen_b);
    let invalid_urls = [
        history_url(&fx.gen_a, "src/target.c", Some(0), None, None, ""),
        history_url(&fx.gen_a, "../escape", None, None, None, ""),
        history_url(&fx.gen_a, "src/target.c", None, Some(0), None, ""),
        history_url(&fx.gen_a, "src/target.c", None, None, Some(0), ""),
    ];

    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let holder_started = service.admission_stats().executions_started_total;
    let holder_queue = service.admission_stats().queue_entries_total;
    for (url, expected_status, expected_code) in [
        (
            format!("{ENDPOINT}?path=src%2Ftarget.c"),
            400,
            "bad_request",
        ),
        (
            history_url("", "src/target.c", None, None, None, ""),
            400,
            "bad_request",
        ),
        (
            history_url("   ", "src/target.c", None, None, None, ""),
            400,
            "bad_request",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={}", query_encode(&fx.gen_a)),
            400,
            "bad_request",
        ),
        (
            history_url(&fx.gen_c, "src/target.c", None, None, None, ""),
            409,
            "snapshot_mismatch",
        ),
        (
            history_url(
                &format!(" {}", fx.gen_a),
                "src/target.c",
                None,
                None,
                None,
                "",
            ),
            409,
            "snapshot_mismatch",
        ),
        (
            format!(
                "{ENDPOINT}?snapshot_id={}&path=src%2Ftarget.c&limit=abc",
                query_encode(&fx.gen_a)
            ),
            400,
            "bad_request",
        ),
    ] {
        let _ = assert_typed_error(port, "GET", &url, expected_status, expected_code).await;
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
            "resident invalid file-history request queued",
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
        "HTTP file-history A request queued",
    )
    .await;
    let (sat_status, sat_headers, sat_error, _) = http_json(port, "GET", &a_url).await;
    assert_error_envelope(sat_status, &sat_error, 503, "busy");
    assert_eq!(header_value(&sat_headers, "retry-after"), Some("1"));
    assert!(sat_error["error"].as_str().unwrap().contains("saturated"));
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
    assert!(error["error"]
        .as_str()
        .unwrap()
        .contains("idle SQLite connection"));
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

    // HEAD enters bounded admission and runs the real handler (not a 405 or
    // zero-query fallback), and releases lease after returning an empty body.
    let (head_holder, release_head_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let head_started = service.admission_stats().executions_started_total;
    let head_task = {
        let url = a_url.clone();
        tokio::spawn(async move { http_raw(port, "HEAD", &url).await })
    };
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "HEAD file-history request queued in admission",
    )
    .await;
    release_head_holder.send(()).unwrap();
    head_holder.await.unwrap();
    let (head_status, head_headers, head_body) = head_task.await.unwrap();
    assert_eq!(head_status, 200);
    assert_eq!(
        header_value(&head_headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(
        header_value(&head_headers, "content-length").map(str::to_string),
        Some(serde_json::to_vec(&expected_a).unwrap().len().to_string())
    );
    assert!(head_body.is_empty());
    assert_eq!(
        service.admission_stats().executions_started_total,
        head_started + 1
    );
    wait_admission_idle(&service).await;

    // Zero search deadline constructor: resident invalid input queues and
    // times out as 503 busy (not 504); release then returns typed 400.
    let timeout_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_millis(150)),
    )
    .unwrap();
    drop(timeout_service.initialize_default(&fx.gen_a).unwrap());
    drop(timeout_service.pin_generation(&fx.gen_b).unwrap());
    let (timeout_port, timeout_server) = start_router(new_history_router_with_deadline(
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
async fn retained_http_file_history_body_gate_head_direct_drop_rst_and_failure_lease_release() {
    let fx = HistoryFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let held_url = history_url(&fx.gen_a, "src/target.c", None, None, None, "");
    let b_url = history_url(&fx.gen_b, "src/target.c", None, None, None, "");
    let c_url = history_url(&fx.gen_c, "src/target.c", None, None, None, "");
    let mut expected_a =
        oracle_file_history(&fx.repo, &fx.commit_a, "src/target.c", 20, 256, 262_144);
    expected_a["snapshot_id"] = json!(fx.gen_a);
    let mut expected_b =
        oracle_file_history(&fx.repo, &fx.commit_b, "src/target.c", 20, 256, 262_144);
    expected_b["snapshot_id"] = json!(fx.gen_b);
    let mut expected_c =
        oracle_file_history(&fx.repo, &fx.commit_c, "src/target.c", 20, 256, 262_144);
    expected_c["snapshot_id"] = json!(fx.gen_c);

    let gate = BodyGate::new();
    let app = new_history_router(Arc::clone(&service)).layer(axum::middleware::from_fn_with_state(
        gate.clone(),
        gate_history_body_first_frame,
    ));
    let (port, server) = start_router(app).await;
    let (normal_status, normal_headers, normal_payload, normal_body) =
        http_json(port, "GET", &held_url).await;
    assert_eq!(normal_status, 200, "{normal_payload}");
    assert_eq!(
        header_value(&normal_headers, "content-type"),
        Some("application/json")
    );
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
        .expect("gated file-history response must produce first body frame");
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
    assert_eq!(head_status, 200);
    assert_eq!(
        header_value(&head_headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(
        header_value(&head_headers, "content-length").map(str::to_string),
        Some(normal_body.len().to_string())
    );
    assert!(head_body.is_empty());
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_head.executions_started_total + 1,
        "HEAD must execute the real fixed-generation handler"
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
    .expect("draining gated file-history response must complete")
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
        "A release after gated file-history body drain",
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
        new_history_router_with_deadline(Arc::clone(&direct_service), Duration::from_secs(5));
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
    let rst_app = new_history_router(Arc::clone(&rst_service)).layer(
        axum::middleware::from_fn_with_state(rst_gate.clone(), gate_history_body_first_frame),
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
        .expect("round2 gated file-history response must produce first body frame");
    rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after zero-linger client RST at file-history body gate",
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

    // Root failure (missing/non-Git root) executes the real handler on GET and
    // HEAD, returns typed 409 and does not leak leases/admission/sessions.
    let bad_root = tempfile::tempdir().unwrap();
    let bad_root_path = bad_root.path().join("not-git");
    fs::create_dir_all(&bad_root_path).unwrap();
    let failure_service = RetainedService::new(
        &fx.index,
        &bad_root_path,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(failure_service.initialize_default(&fx.gen_a).unwrap());
    drop(failure_service.pin_generation(&fx.gen_b).unwrap());
    failure_service
        .switch_default(&fx.gen_a, &fx.gen_b)
        .unwrap();
    let (failure_port, failure_server) =
        start_router(new_history_router(Arc::clone(&failure_service))).await;
    let before_get = failure_service.admission_stats();
    let (get_status, get_headers, get_body) = http_raw(failure_port, "GET", &held_url).await;
    assert_eq!(get_status, 409, "{}", String::from_utf8_lossy(&get_body));
    let get_error: Value = serde_json::from_slice(&get_body).unwrap();
    assert_eq!(get_error["code"], "history_repository_unavailable");
    assert_eq!(get_error["retryable"], false);
    assert_eq!(
        failure_service.admission_stats().executions_started_total,
        before_get.executions_started_total + 1
    );
    wait_admission_idle(&failure_service).await;
    let before_head = failure_service.admission_stats();
    let (head_status, head_headers, head_body) = http_raw(failure_port, "HEAD", &held_url).await;
    assert_eq!(head_status, get_status);
    assert_eq!(
        header_value(&head_headers, "content-type"),
        header_value(&get_headers, "content-type")
    );
    assert_eq!(
        header_value(&head_headers, "content-length"),
        header_value(&get_headers, "content-length")
    );
    assert!(head_body.is_empty());
    assert_eq!(
        failure_service.admission_stats().executions_started_total,
        before_head.executions_started_total + 1
    );
    wait_admission_idle(&failure_service).await;
    wait_until(
        Duration::from_secs(10),
        || matches!(failure_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after root-failure GET/HEAD responses",
    )
    .await;
    assert_eq!(failure_service.history_stats().active_sessions, 0);
    assert_eq!(failure_service.history_stats().pending_initial, 0);
    stop_router(failure_server).await;

    // Git failure (valid other repo lacking the recorded commit) also releases
    // admission/lease cleanly on GET and HEAD.
    let other_repo = tempfile::tempdir().unwrap();
    let other_repo_path = other_repo.path().join("other-git");
    init_repo(&other_repo_path);
    write_text(
        &other_repo_path,
        "src/target.c",
        "int other_target(void) { return 0; }\n",
    );
    let _other_commit = commit_all_env(
        &other_repo_path,
        "other unrelated repo commit",
        1_700_000_900,
        1_700_000_900,
    );
    let git_fail_service = RetainedService::new(
        &fx.index,
        &other_repo_path,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(git_fail_service.initialize_default(&fx.gen_a).unwrap());
    drop(git_fail_service.pin_generation(&fx.gen_b).unwrap());
    git_fail_service
        .switch_default(&fx.gen_a, &fx.gen_b)
        .unwrap();
    let (git_fail_port, git_fail_server) =
        start_router(new_history_router(Arc::clone(&git_fail_service))).await;
    let (git_get_status, git_get_headers, git_get_body) =
        http_raw(git_fail_port, "GET", &held_url).await;
    assert_eq!(
        git_get_status,
        409,
        "{}",
        String::from_utf8_lossy(&git_get_body)
    );
    let git_error: Value = serde_json::from_slice(&git_get_body).unwrap();
    assert_eq!(git_error["code"], "history_object_missing");
    wait_admission_idle(&git_fail_service).await;
    let (git_head_status, git_head_headers, git_head_body) =
        http_raw(git_fail_port, "HEAD", &held_url).await;
    assert_eq!(git_head_status, git_get_status);
    assert_eq!(
        header_value(&git_head_headers, "content-type"),
        header_value(&git_get_headers, "content-type")
    );
    assert_eq!(
        header_value(&git_head_headers, "content-length"),
        header_value(&git_get_headers, "content-length")
    );
    assert!(git_head_body.is_empty());
    wait_admission_idle(&git_fail_service).await;
    wait_until(
        Duration::from_secs(10),
        || matches!(git_fail_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after Git-failure GET/HEAD responses",
    )
    .await;
    assert_eq!(git_fail_service.history_stats().active_sessions, 0);
    assert_eq!(git_fail_service.history_stats().pending_initial, 0);
    stop_router(git_fail_server).await;
    fx.assert_readonly_unchanged();
}
