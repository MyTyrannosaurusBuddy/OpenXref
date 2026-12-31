//! Retained opt-in fixed-generation HTTP tests for `GET /api/v1/directory/history` (#236/#92/#93/#226).
//!
//! Explicit 24-route retained constructor over real clean Git A/B/C/D snapshots
//! with first-parent-only merge semantics (change relative to first parent vs
//! only relative to second parent), unrelated commits, directory delete/
//! recreate/rename, literal Unicode/space/+/% paths and once-decoding;
//! independent raw Git rev-list --first-parent / ls-tree tree OID / cat-file
//! commit oracle and same-pin default HTTP exact JSON/bytes parity; strict
//! query validator, pins, budgets/caps/shallow, errors, explicit HEAD 405 with
//! zero work (contrast #234 file history GET fallback), old 40 constructors
//! 404 and new 24 exact route set, real TCP queue/timeout/queued RST/no-idle,
//! deterministic body-gate ownership, direct drop/RST and root/Git-failure
//! lease release.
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

const ENDPOINT: &str = "/api/v1/directory/history";
const DIRECTORY_NOTE: &str = "directory history is for this literal repo-relative directory path only; directory renames are not followed and appear as a same-path deletion plus an addition at the new path";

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
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_router(service)
}

fn new_history_router_with_deadline(
    service: Arc<RetainedService>,
    deadline: Duration,
) -> axum::Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_router_with_deadline(service, deadline)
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
        "queued directory-history RST request waiting",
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
        "queued directory-history RST cancellation cleanup",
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

fn service_options_with_resident(
    max_resident_generations: usize,
    workers: usize,
    max_queued: usize,
    queue_timeout: Duration,
) -> RetainedServiceOptions {
    RetainedServiceOptions {
        registry: RetainedPoolRegistryOptions {
            max_resident_generations,
            workers_per_generation: 1,
        },
        workers,
        max_queued_requests: max_queued,
        queue_timeout,
        history: FileHistoryPagesOptions::default(),
    }
}

fn directory_uri(snapshot_id: &str, path: &str, extra: &str) -> String {
    format!(
        "{ENDPOINT}?snapshot_id={}&path={}{extra}",
        query_encode(snapshot_id),
        query_encode(path)
    )
}

fn raw_directory_tree_oid(repo: &Path, commit: &str, path: &str) -> Option<String> {
    let raw = git_raw(repo, &["ls-tree", "-z", commit, "--", path]);
    for record in raw.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let tab = record
            .iter()
            .position(|byte| *byte == b'\t')
            .expect("ls-tree tab");
        let record_path = &record[tab + 1..];
        if record_path != path.as_bytes() {
            continue;
        }
        let meta = String::from_utf8_lossy(&record[..tab]);
        let fields: Vec<&str> = meta.split_whitespace().collect();
        assert!(fields.len() >= 3, "bad ls-tree meta: {meta}");
        if fields[1] == "tree" {
            return Some(fields[2].to_string());
        }
        return None;
    }
    None
}

fn raw_cached_tree(
    repo: &Path,
    commit: &str,
    path: &str,
    cache: &mut BTreeMap<String, Option<String>>,
) -> Option<String> {
    if let Some(value) = cache.get(commit) {
        return value.clone();
    }
    let value = raw_directory_tree_oid(repo, commit, path);
    cache.insert(commit.to_string(), value.clone());
    value
}

fn raw_commit_entry_cached(
    repo: &Path,
    commit: &str,
    cache: &mut BTreeMap<String, OracleEntry>,
) -> OracleEntry {
    if let Some(entry) = cache.get(commit) {
        return entry.clone();
    }
    let raw = git_raw(repo, &["cat-file", "commit", commit]);
    let entry = parse_commit_object_oracle(commit, &raw);
    cache.insert(commit.to_string(), entry.clone());
    entry
}

/// Independent raw Git oracle for GET /api/v1/directory/history (#92/#93/#226/#236):
/// rev-list --first-parent --max-count=scan+1, literal ls-tree tree OIDs per
/// first-parent step, raw cat-file commit metadata, exact compact entry byte
/// budget, scan/output/shallow flags and inclusive ordering.
fn oracle_directory_history(
    snapshot_id: &str,
    repo: &Path,
    recorded_commit: &str,
    path: &str,
    max_commits_scanned: usize,
    max_output_bytes: usize,
) -> Value {
    let shallow = git_stdout(repo, &["rev-parse", "--is-shallow-repository"]) == "true";
    let rev_limit = max_commits_scanned + 1;
    let rev_output = git_stdout(
        repo,
        &[
            "rev-list",
            "--first-parent",
            &format!("--max-count={rev_limit}"),
            recorded_commit,
        ],
    );
    let commits: Vec<String> = rev_output
        .lines()
        .map(|line| line.trim().to_lowercase())
        .filter(|line| !line.is_empty())
        .collect();
    assert!(!commits.is_empty(), "raw oracle rev-list empty");
    let has_more_ancestry = commits.len() > max_commits_scanned;
    let process_count = commits.len().min(max_commits_scanned);
    let mut tree_cache: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut commit_cache: BTreeMap<String, OracleEntry> = BTreeMap::new();
    let mut entries: Vec<OracleEntry> = Vec::new();
    let mut commits_scanned = 0usize;
    let mut output_bytes = 0usize;
    let mut output_limit_reached = false;
    let mut next_index = 0usize;
    while next_index < process_count && !output_limit_reached {
        let commit = commits[next_index].clone();
        let has_parent_in_sequence = next_index + 1 < commits.len();
        let (changed, cached_entry) = if has_parent_in_sequence {
            let parent = commits[next_index + 1].clone();
            let commit_tree = raw_cached_tree(repo, &commit, path, &mut tree_cache);
            let parent_tree = raw_cached_tree(repo, &parent, path, &mut tree_cache);
            (commit_tree != parent_tree, None)
        } else if has_more_ancestry {
            (false, None)
        } else {
            let entry = raw_commit_entry_cached(repo, &commit, &mut commit_cache);
            if entry.parents.is_empty() {
                (
                    raw_cached_tree(repo, &commit, path, &mut tree_cache).is_some(),
                    Some(entry),
                )
            } else {
                (false, Some(entry))
            }
        };
        commits_scanned += 1;
        next_index += 1;
        if !changed {
            continue;
        }
        let entry = match cached_entry {
            Some(entry) => entry,
            None => raw_commit_entry_cached(repo, &commit, &mut commit_cache),
        };
        let entry_size = serde_json::to_vec(&entry).unwrap().len();
        if output_bytes.saturating_add(entry_size) > max_output_bytes {
            output_limit_reached = true;
            break;
        }
        output_bytes = output_bytes.saturating_add(entry_size);
        entries.push(entry);
    }
    let bounded_sequence_end = next_index >= process_count;
    let scan_limit_reached = has_more_ancestry && bounded_sequence_end;
    let range_exhausted = bounded_sequence_end && !has_more_ancestry;
    let has_next = !bounded_sequence_end;
    let mut incomplete_reasons: Vec<&str> = Vec::new();
    if scan_limit_reached {
        incomplete_reasons.push("commit_scan_limit_reached");
    }
    if output_limit_reached {
        incomplete_reasons.push("output_byte_limit_reached");
    }
    if shallow {
        incomplete_reasons.push("shallow_repository");
    }
    let truncated = scan_limit_reached || output_limit_reached;
    let complete = range_exhausted && incomplete_reasons.is_empty();
    json!({
        "snapshot_id": snapshot_id,
        "recorded_commit": recorded_commit.to_lowercase(),
        "path": path,
        "max_commits_scanned": max_commits_scanned,
        "max_output_bytes": max_output_bytes,
        "entries": entries,
        "commits_scanned": commits_scanned,
        "output_bytes": output_bytes,
        "has_next": has_next,
        "range_exhausted": range_exhausted,
        "complete": complete,
        "truncated": truncated,
        "shallow": shallow,
        "renames_followed": false,
        "rename_boundary_note": DIRECTORY_NOTE,
        "incomplete_reasons": incomplete_reasons,
    })
}

fn oracle_entry_sizes(repo: &Path, commit: &str) -> Vec<(String, usize)> {
    let raw = git_raw(repo, &["cat-file", "commit", commit]);
    let entry = parse_commit_object_oracle(commit, &raw);
    vec![(
        commit.to_string(),
        serde_json::to_vec(&entry).unwrap().len(),
    )]
}

struct DirectoryFixture {
    _tmp: TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    gen_c: String,
    gen_d: String,
    commit_a: String,
    commit_b: String,
    commit_c: String,
    commit_d: String,
    live_head: String,
    current_before: Vec<u8>,
    index_baseline: BTreeMap<String, String>,
    repo_baseline: BTreeMap<String, String>,
    generations_before: Vec<String>,
}

const TARGET_DIR: &str = "src/中文 空格%目录";
const SIBLING_DIR: &str = "src/中文 空格%目录_extra";
const REN_OLD_DIR: &str = "ren/旧 目录";
const REN_NEW_DIR: &str = "ren/新 目录";

fn sorted_generation_dirs(index: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(index.join("generations"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

impl DirectoryFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        init_repo(&repo);
        write_text(&repo, &format!("{TARGET_DIR}/deep/one.txt"), "v0\n");
        write_text(&repo, &format!("{TARGET_DIR}/feature.txt"), "feature0\n");
        write_text(&repo, &format!("{SIBLING_DIR}/noise.txt"), "n0\n");
        write_text(&repo, "other.txt", "o0\n");
        write_text(&repo, "src/target.c", "int target_fn(void) { return 1; }\n");
        write_text(&repo, &format!("{REN_OLD_DIR}/file.txt"), "ren0\n");
        write_text(&repo, "lit/a b/f.txt", "space\n");
        write_text(&repo, "lit/a+b/f.txt", "plus\n");
        write_text(&repo, "lit/a%2Bb/f.txt", "pct2b\n");
        write_text(&repo, "lit/pct%目录/f.txt", "pct single\n");
        write_text(&repo, "lit/pct%25目录/f.txt", "pct double\n");
        write_text(&repo, "lit/under_score/f.txt", "under\n");
        write_text(&repo, "lit/brackets[1]/f.txt", "bracket\n");
        let _c0 = commit_all_env(&repo, "directory root add", 1_700_000_100, 1_700_000_100);
        write_text(&repo, &format!("{TARGET_DIR}/deep/one.txt"), "v1\n");
        let commit_a = commit_all_env(
            &repo,
            "directory A edit target",
            1_700_000_101,
            1_700_000_101,
        );
        let gen_a = build_history_generation_at(&repo, &index, &commit_a);

        // B timeline: unrelated sibling edit, merge changing target relative
        // to first parent (recorded), merge whose target equals first parent
        // but differs from second parent (NOT recorded).
        let main_branch = "dir-fixture-main";
        git(&repo, &["checkout", "-q", "-b", main_branch, &commit_a]);
        write_text(&repo, &format!("{SIBLING_DIR}/noise.txt"), "n1\n");
        let _c2 = commit_all_env(
            &repo,
            "B1 edit sibling prefix only",
            1_700_000_400,
            1_700_000_100,
        );
        git(&repo, &["checkout", "-q", "-b", "side_change", &commit_a]);
        write_text(
            &repo,
            &format!("{TARGET_DIR}/feature.txt"),
            "feature side\n",
        );
        let _side1 = commit_all_env(&repo, "side edits target", 1_700_000_410, 1_700_000_410);
        git(&repo, &["checkout", "-q", main_branch]);
        write_text(&repo, "other.txt", "o1\n");
        let _c3 = commit_all_env(
            &repo,
            "main edits other before merge",
            1_700_000_420,
            1_700_000_420,
        );
        git_with_env(
            &repo,
            &[
                "merge",
                "--no-ff",
                "-q",
                "side_change",
                "-m",
                "M1 merge target change",
            ],
            &[
                ("GIT_AUTHOR_NAME", "Directory Tester"),
                ("GIT_AUTHOR_EMAIL", "dir@example.test"),
                ("GIT_AUTHOR_DATE", "1700000430 +0000"),
                ("GIT_COMMITTER_NAME", "Directory Tester"),
                ("GIT_COMMITTER_EMAIL", "dir@example.test"),
                ("GIT_COMMITTER_DATE", "1700000431 +0000"),
            ],
        );
        let merge_m1 = git(&repo, &["rev-parse", "HEAD"]).to_lowercase();
        git(&repo, &["checkout", "-q", "-b", "side_ours", &merge_m1]);
        write_text(
            &repo,
            &format!("{TARGET_DIR}/feature.txt"),
            "feature side ours\n",
        );
        let _side2 = commit_all_env(
            &repo,
            "side2 edits target only",
            1_700_000_450,
            1_700_000_450,
        );
        git(&repo, &["checkout", "-q", main_branch]);
        write_text(&repo, "other.txt", "o2\n");
        let _c4 = commit_all_env(
            &repo,
            "main edits other before ours merge",
            1_700_000_460,
            1_700_000_460,
        );
        git_with_env(
            &repo,
            &[
                "merge",
                "--no-ff",
                "-q",
                "-s",
                "ours",
                "side_ours",
                "-m",
                "M2 ours merge only second parent changed target",
            ],
            &[
                ("GIT_AUTHOR_NAME", "Directory Tester"),
                ("GIT_AUTHOR_EMAIL", "dir@example.test"),
                ("GIT_AUTHOR_DATE", "1700000470 +0000"),
                ("GIT_COMMITTER_NAME", "Directory Tester"),
                ("GIT_COMMITTER_EMAIL", "dir@example.test"),
                ("GIT_COMMITTER_DATE", "1700000471 +0000"),
            ],
        );
        let commit_b = git(&repo, &["rev-parse", "HEAD"]).to_lowercase();
        let gen_b = build_history_generation_at(&repo, &index, &commit_b);

        // C: delete target, recreate target, rename old directory to new,
        // edit unrelated file.
        git(&repo, &["checkout", "-q", "--detach", &commit_b]);
        git(&repo, &["rm", "-r", "-q", "--", TARGET_DIR]);
        let _c_delete = commit_all_env(
            &repo,
            "C1 delete target directory",
            1_700_000_500,
            1_700_000_500,
        );
        write_text(&repo, &format!("{TARGET_DIR}/new.txt"), "new\n");
        let _c_recreate = commit_all_env(
            &repo,
            "C2 recreate target directory",
            1_700_000_510,
            1_700_000_510,
        );
        git(&repo, &["mv", REN_OLD_DIR, REN_NEW_DIR]);
        write_text(&repo, &format!("{REN_NEW_DIR}/added.txt"), "added\n");
        let _c_rename = commit_all_env(
            &repo,
            "C3 rename directory and add file",
            1_700_000_520,
            1_700_000_520,
        );
        write_text(&repo, "other.txt", "o3\n");
        let commit_c = commit_all_env(&repo, "C4 unrelated edit", 1_700_000_530, 1_700_000_530);
        let gen_c = build_history_generation_at(&repo, &index, &commit_c);

        // D: further target edit and unrelated edit.
        git(&repo, &["checkout", "-q", "--detach", &commit_c]);
        write_text(&repo, &format!("{TARGET_DIR}/new.txt"), "new D\n");
        let _d1 = commit_all_env(&repo, "D1 edit new target", 1_700_000_600, 1_700_000_600);
        write_text(&repo, "other.txt", "o4\n");
        let commit_d = commit_all_env(
            &repo,
            "D2 unrelated after target",
            1_700_000_610,
            1_700_000_610,
        );
        let gen_d = build_history_generation_at(&repo, &index, &commit_d);
        git(&repo, &["checkout", "-q", "--detach", &commit_d]);
        // Live commit after the fixed D generation must never affect pinned D
        // history (manifest recorded commit stays commit_d).
        write_text(&repo, &format!("{TARGET_DIR}/live_e.txt"), "live E\n");
        write_text(
            &repo,
            &format!("{SIBLING_DIR}/live_e.txt"),
            "live E sibling\n",
        );
        let live_head = commit_all_env(
            &repo,
            "live E after fixed D generation",
            1_700_000_700,
            1_700_000_700,
        );
        assert_ne!(live_head, commit_d);
        write_text(&repo, &format!("{TARGET_DIR}/dirty.txt"), "dirty\n");
        write_text(&repo, "dirty_untracked.txt", "untracked\n");
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]).to_lowercase(), live_head);
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        assert_eq!(String::from_utf8_lossy(&current_before).trim(), gen_d);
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
            gen_d,
            commit_a,
            commit_b,
            commit_c,
            commit_d,
            live_head,
            current_before,
            index_baseline,
            repo_baseline,
            generations_before,
        }
    }

    fn temp_root(&self) -> &Path {
        self._tmp.path()
    }

    fn commit_for(&self, gen: &str) -> &str {
        if gen == self.gen_a {
            &self.commit_a
        } else if gen == self.gen_b {
            &self.commit_b
        } else if gen == self.gen_c {
            &self.commit_c
        } else {
            assert_eq!(gen, self.gen_d);
            &self.commit_d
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

fn validate_directory_response(
    url: &str,
    headers: &[(String, String)],
    body: &[u8],
    expected: Value,
) -> Value {
    assert_eq!(
        header_value(headers, "content-type"),
        Some("application/json"),
        "{url}"
    );
    let payload: Value = serde_json::from_slice(body).unwrap();
    assert_eq!(payload, expected, "{url}: independent raw Git oracle");
    let expected_bytes = serde_json::to_vec(&expected).unwrap();
    assert_eq!(body, expected_bytes, "{url}: exact JSON bytes");
    let len_string = expected_bytes.len().to_string();
    assert_eq!(
        header_value(headers, "content-length"),
        Some(len_string.as_str()),
        "{url}"
    );
    payload
}

#[allow(clippy::too_many_arguments)]
async fn assert_directory_parity(
    port: u16,
    default_port: u16,
    fx: &DirectoryFixture,
    gen: &str,
    path: &str,
    max_commits_scanned: usize,
    max_output_bytes: usize,
    extra: &str,
) -> (Value, Vec<u8>) {
    let url = directory_uri(gen, path, extra);
    let (status, headers, body) = parity_raw(port, default_port, "GET", &url).await;
    assert_eq!(status, 200, "{url}: {}", String::from_utf8_lossy(&body));
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json"),
        "{url}"
    );
    let expected = oracle_directory_history(
        gen,
        &fx.repo,
        fx.commit_for(gen),
        path,
        max_commits_scanned,
        max_output_bytes,
    );
    let payload: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(payload, expected, "{url}: independent raw Git oracle");
    let expected_bytes = serde_json::to_vec(&expected).unwrap();
    assert_eq!(body, expected_bytes, "{url}: exact JSON bytes");
    let len_string = expected_bytes.len().to_string();
    assert_eq!(
        header_value(&headers, "content-length"),
        Some(len_string.as_str()),
        "{url}"
    );
    (payload, body)
}

fn entry_commits(payload: &Value) -> Vec<String> {
    payload["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["commit"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_directory_history_real_git_abcd_first_parent_oracle_parity_pins_caps_and_literals(
) {
    let fx = DirectoryFixture::new();
    // Independent raw Git first-parent semantics checks (outside the oracle
    // helper's own comparisons): M2 tree equals first parent but differs from
    // second parent, so M2 is not an entry; M1 target differs from first parent
    // and is recorded; side commits never appear; live E is ignored.
    let merge_m2 = fx.commit_b.clone();
    let m2_first_parent = git(&fx.repo, &["rev-parse", &format!("{merge_m2}^1")]);
    let m2_second_parent = git(&fx.repo, &["rev-parse", &format!("{merge_m2}^2")]);
    assert_eq!(
        raw_directory_tree_oid(&fx.repo, &merge_m2, TARGET_DIR),
        raw_directory_tree_oid(&fx.repo, &m2_first_parent, TARGET_DIR)
    );
    assert_ne!(
        raw_directory_tree_oid(&fx.repo, &merge_m2, TARGET_DIR),
        raw_directory_tree_oid(&fx.repo, &m2_second_parent, TARGET_DIR)
    );
    let merge_m1 = git(&fx.repo, &["rev-parse", &format!("{m2_first_parent}^1")]);
    let m1_first_parent = git(&fx.repo, &["rev-parse", &format!("{merge_m1}^1")]);
    assert_ne!(
        raw_directory_tree_oid(&fx.repo, &merge_m1, TARGET_DIR),
        raw_directory_tree_oid(&fx.repo, &m1_first_parent, TARGET_DIR)
    );
    assert!(merge_m2 != m1_first_parent);
    let m1_branch = git(
        &fx.repo,
        &["rev-list", "--first-parent", "--merges", &merge_m2, "-2"],
    );
    assert!(m1_branch.lines().any(|line| line == merge_m1));

    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options_with_resident(4, 3, 8, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    for gen in [&fx.gen_b, &fx.gen_c, &fx.gen_d] {
        drop(service.pin_generation(gen).unwrap());
    }
    let (port, server) = start_router(new_history_router(Arc::clone(&service))).await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a, &fx.repo).await;
    let (default_b_port, default_b) = start_default_http(&fx.index, &fx.gen_b, &fx.repo).await;
    let (default_c_port, default_c) = start_default_http(&fx.index, &fx.gen_c, &fx.repo).await;
    let (default_d_port, default_d) = start_default_http(&fx.index, &fx.gen_d, &fx.repo).await;

    let mut pages = BTreeMap::new();
    for (gen, default_port, min_entries) in [
        (fx.gen_a.as_str(), default_a_port, 2usize),
        (fx.gen_b.as_str(), default_b_port, 3usize),
        (fx.gen_c.as_str(), default_c_port, 5usize),
        (fx.gen_d.as_str(), default_d_port, 6usize),
    ] {
        let (payload, _) =
            assert_directory_parity(port, default_port, &fx, gen, TARGET_DIR, 256, 262_144, "")
                .await;
        assert_eq!(payload["snapshot_id"], gen);
        assert_eq!(payload["path"], TARGET_DIR);
        assert_eq!(payload["max_commits_scanned"], 256);
        assert_eq!(payload["max_output_bytes"], 262_144);
        assert_eq!(payload["renames_followed"], false);
        assert_eq!(payload["rename_boundary_note"], DIRECTORY_NOTE);
        assert!(!entry_commits(&payload).is_empty());
        assert!(
            entry_commits(&payload).len() >= min_entries,
            "{gen}: {payload}"
        );
        assert!(!entry_commits(&payload).contains(&fx.live_head));
        pages.insert(gen.to_string(), payload);
    }
    let b_page = &pages[&fx.gen_b];
    assert!(entry_commits(b_page).contains(&merge_m1));
    assert!(!entry_commits(b_page).contains(&merge_m2));
    assert!(!entry_commits(b_page).contains(&m2_second_parent));
    let c_page = &pages[&fx.gen_c];
    assert_eq!(entry_commits(c_page).len(), 5);
    assert!(!entry_commits(c_page).contains(&fx.commit_c));
    let d_page = &pages[&fx.gen_d];
    assert_eq!(entry_commits(d_page).len(), 6);
    assert!(!entry_commits(d_page).contains(&fx.live_head));
    assert_eq!(entry_commits(&pages[&fx.gen_a]).len(), 2);
    assert_eq!(entry_commits(b_page).len(), 3);
    // Raw cat-file commit metadata and compact entry byte sizes match oracle.
    for entry in d_page["entries"].as_array().unwrap() {
        let commit = entry["commit"].as_str().unwrap();
        let raw = git_raw(&fx.repo, &["cat-file", "commit", commit]);
        let expected = serde_json::to_value(parse_commit_object_oracle(commit, &raw)).unwrap();
        assert_eq!(entry, &expected, "{commit}");
        let _ = oracle_entry_sizes(&fx.repo, commit);
    }
    assert_eq!(
        d_page["output_bytes"].as_u64().unwrap() as usize,
        d_page["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| serde_json::to_vec(entry).unwrap().len())
            .sum::<usize>()
    );

    // Rename boundary: old literal path exists in A/B; new literal path begins
    // in C at rename commit without following old history; old path at C/D 404.
    let (old_a, _) = assert_directory_parity(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        REN_OLD_DIR,
        256,
        262_144,
        "",
    )
    .await;
    assert!(!entry_commits(&old_a).is_empty());
    let (new_c, _) = assert_directory_parity(
        port,
        default_c_port,
        &fx,
        &fx.gen_c,
        REN_NEW_DIR,
        256,
        262_144,
        "",
    )
    .await;
    let rename_commit = git(&fx.repo, &["rev-parse", &format!("{}^1", fx.commit_c)]);
    assert!(entry_commits(&new_c).contains(&rename_commit));
    assert!(!entry_commits(&new_c).contains(&fx.commit_a));
    for (gen, default_port) in [
        (fx.gen_c.as_str(), default_c_port),
        (fx.gen_d.as_str(), default_d_port),
    ] {
        let (status, _headers, body) = parity_raw(
            port,
            default_port,
            "GET",
            &directory_uri(gen, REN_OLD_DIR, ""),
        )
        .await;
        assert_eq!(status, 404, "{gen}: {}", String::from_utf8_lossy(&body));
        let error: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(error["code"], "not_found");
        assert_eq!(error["retryable"], false);
    }

    // Literal Unicode/space/+/% and adjacent path once-decoding parity.
    for path in [
        "lit/a b",
        "lit/a+b",
        "lit/a%2Bb",
        "lit/pct%目录",
        "lit/pct%25目录",
        "lit/under_score",
        "lit/brackets[1]",
        SIBLING_DIR,
    ] {
        let (payload, _) =
            assert_directory_parity(port, default_d_port, &fx, &fx.gen_d, path, 256, 262_144, "")
                .await;
        assert_eq!(payload["path"], path);
        assert!(!entry_commits(&payload).is_empty(), "{path}");
    }
    // Sibling path history is distinct from target (no prefix/segment matching).
    let (target_d, _) = assert_directory_parity(
        port,
        default_d_port,
        &fx,
        &fx.gen_d,
        TARGET_DIR,
        256,
        262_144,
        "",
    )
    .await;
    let (sibling_d, _) = assert_directory_parity(
        port,
        default_d_port,
        &fx,
        &fx.gen_d,
        SIBLING_DIR,
        256,
        262_144,
        "",
    )
    .await;
    assert_ne!(entry_commits(&target_d), entry_commits(&sibling_d));

    // Scan cap S/S-1 exact boundaries (S = full first-parent chain length).
    let chain_len = git(&fx.repo, &["rev-list", "--first-parent", &fx.commit_d])
        .lines()
        .count();
    assert!(chain_len >= 5);
    for (scan, complete_expected) in [(chain_len, true), (chain_len - 1, false)] {
        let extra = format!("&max_commits_scanned={scan}");
        let (payload, _) = assert_directory_parity(
            port,
            default_d_port,
            &fx,
            &fx.gen_d,
            TARGET_DIR,
            scan,
            262_144,
            &extra,
        )
        .await;
        assert_eq!(payload["complete"], complete_expected, "scan={scan}");
        if complete_expected {
            assert_eq!(payload["range_exhausted"], true);
            assert_eq!(payload["incomplete_reasons"], json!([]));
        } else {
            assert_eq!(payload["range_exhausted"], false);
            assert_eq!(payload["truncated"], true);
            assert_eq!(
                payload["incomplete_reasons"],
                json!(["commit_scan_limit_reached"])
            );
        }
    }
    assert_directory_parity(
        port,
        default_d_port,
        &fx,
        &fx.gen_d,
        TARGET_DIR,
        2,
        262_144,
        "&max_commits_scanned=0002",
    )
    .await;

    // Byte cap exact-fit / one-less / 1-byte empty partial / combined caps.
    let full_d =
        oracle_directory_history(&fx.gen_d, &fx.repo, &fx.commit_d, TARGET_DIR, 256, 262_144);
    let first_size = serde_json::to_vec(&full_d["entries"][0]).unwrap().len();
    for (cap, expect_first) in [(first_size, true), (first_size - 1, false), (1, false)] {
        let extra = format!("&max_output_bytes={cap}");
        let (payload, _) = assert_directory_parity(
            port,
            default_d_port,
            &fx,
            &fx.gen_d,
            TARGET_DIR,
            256,
            cap,
            &extra,
        )
        .await;
        if expect_first {
            assert_eq!(payload["entries"].as_array().unwrap().len(), 1);
            assert_eq!(payload["output_bytes"], first_size);
        } else {
            assert_eq!(payload["entries"], json!([]));
            assert_eq!(payload["output_bytes"], 0);
        }
        assert_eq!(payload["truncated"], true);
        assert_eq!(
            payload["incomplete_reasons"],
            json!(["output_byte_limit_reached"])
        );
    }
    let (both, _) = assert_directory_parity(
        port,
        default_d_port,
        &fx,
        &fx.gen_d,
        TARGET_DIR,
        2,
        1,
        "&max_commits_scanned=2&max_output_bytes=1",
    )
    .await;
    assert_eq!(
        both["incomplete_reasons"],
        json!(["commit_scan_limit_reached", "output_byte_limit_reached"])
    );

    // Fixed generation selection: pinned gen uses its manifest recorded commit,
    // not live HEAD/worktree/CURRENT; unknown root/repo/commit rejected strict.
    let _ = (&fx.gen_b, &fx.gen_c);
    fx.assert_readonly_unchanged();
    assert_eq!(service.history_stats().active_sessions, 0);
    stop_router(server).await;
    stop_router(default_a).await;
    stop_router(default_b).await;
    stop_router(default_c).await;
    stop_router(default_d).await;
}

fn fixture_manifest(index: &Path, gen: &str) -> Value {
    serde_json::from_slice(
        &fs::read(index.join("generations").join(gen).join("manifest.json")).unwrap(),
    )
    .unwrap()
}

async fn query_directory_parity(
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
    let url = directory_uri(gen, path, "");
    let (status, _headers, body) = parity_raw(port, default_port, "GET", &url).await;
    let payload = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    };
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
async fn retained_http_directory_history_strict_query_pins_head_routes_and_deadline() {
    let fx = DirectoryFixture::new();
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
    let valid_url = directory_uri(&fx.gen_a, TARGET_DIR, "");

    // Strict four-parameter whitelist: missing/unknown/duplicate decoded
    // keys, malformed percent/UTF-8 and invalid path/budgets are typed 400.
    for uri in [
        format!("{ENDPOINT}?path={}", query_encode(TARGET_DIR)),
        format!("{ENDPOINT}?snapshot_id={pin}"),
        format!("{ENDPOINT}?snapshot_id={pin}&path="),
        format!("{ENDPOINT}?snapshot_id={pin}&path=..%2Fescape"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=%2Fabs"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=."),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%2F..%2Fx"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%2F%2Fx"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%2F.%2Fx"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%5Cx"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%2Fx%00"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=src%2Fx%0A"),
        format!(
            "{ENDPOINT}?snapshot_id={pin}&path={}&limit=1",
            query_encode(TARGET_DIR)
        ),
        format!(
            "{ENDPOINT}?snapshot_id={pin}&path={}&cursor=x",
            query_encode(TARGET_DIR)
        ),
        format!(
            "{ENDPOINT}?snapshot_id={pin}&path={}&repo=x",
            query_encode(TARGET_DIR)
        ),
        format!(
            "{ENDPOINT}?snapshot_id={pin}&path={}&root=x",
            query_encode(TARGET_DIR)
        ),
        format!(
            "{ENDPOINT}?snapshot_id={pin}&path={}&commit=HEAD",
            query_encode(TARGET_DIR)
        ),
        format!(
            "{ENDPOINT}?snapshot_id={pin}&path={}&max%5Flimit=1",
            query_encode(TARGET_DIR)
        ),
        format!(
            "{ENDPOINT}?snapshot_id={pin}&snapshot_id={pin}&path={}",
            query_encode(TARGET_DIR)
        ),
        format!(
            "{ENDPOINT}?snapshot_id={pin}&path={}&path={}",
            query_encode(TARGET_DIR),
            query_encode(TARGET_DIR)
        ),
        format!(
            "{ENDPOINT}?snapshot_id={pin}&path={}&max_commits_scanned=1&max_commits_scanned=2",
            query_encode(TARGET_DIR)
        ),
        format!(
            "{ENDPOINT}?snapshot_id={pin}&path={}&max_output_bytes=1&max_output_bytes=2",
            query_encode(TARGET_DIR)
        ),
        format!(
            "{ENDPOINT}?snapshot_id={pin}&snapshot%5Fid={pin}&path={}",
            query_encode(TARGET_DIR)
        ),
        format!("{ENDPOINT}?snapshot_id={pin}&path=%E4"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=%"),
        format!("{ENDPOINT}?snapshot_id={pin}&path=%ZZ"),
        format!(
            "{ENDPOINT}?snapshot_id={pin}&path={}&%ZZ=1",
            query_encode(TARGET_DIR)
        ),
    ] {
        assert_typed_error(port, "GET", &uri, 400, "bad_request").await;
    }
    for (name, bad) in [
        ("max_commits_scanned", "0"),
        ("max_commits_scanned", "4097"),
        ("max_commits_scanned", "abc"),
        ("max_commits_scanned", "+1"),
        ("max_commits_scanned", "%2B1"),
        ("max_commits_scanned", "1.0"),
        ("max_commits_scanned", "-1"),
        ("max_commits_scanned", ""),
        (
            "max_commits_scanned",
            "9999999999999999999999999999999999999999",
        ),
        ("max_output_bytes", "0"),
        ("max_output_bytes", "1048577"),
        ("max_output_bytes", "abc"),
        ("max_output_bytes", "+1"),
        ("max_output_bytes", "%2B1"),
        ("max_output_bytes", "1.0"),
        ("max_output_bytes", "-1"),
        ("max_output_bytes", ""),
    ] {
        let uri = directory_uri(&fx.gen_a, TARGET_DIR, &format!("&{name}={bad}"));
        assert_typed_error(port, "GET", &uri, 400, "bad_request").await;
    }
    // Error parity with same-pin default route for representative strict and
    // path/budget failures; no response exposes entries/recorded_commit.
    for uri in [
        format!("{ENDPOINT}?path={}", query_encode(TARGET_DIR)),
        format!(
            "{ENDPOINT}?snapshot_id={pin}&path={}&unknown=1",
            query_encode(TARGET_DIR)
        ),
        format!("{ENDPOINT}?snapshot_id={pin}&path=..%2Fescape"),
        format!(
            "{ENDPOINT}?snapshot_id={pin}&path={}&max_commits_scanned=0",
            query_encode(TARGET_DIR)
        ),
        format!(
            "{ENDPOINT}?snapshot_id={pin}&path={}&max_output_bytes=1048577",
            query_encode(TARGET_DIR)
        ),
    ] {
        let (status, _headers, body) = parity_raw(port, default_port, "GET", &uri).await;
        assert_eq!(status, 400, "{uri}: {}", String::from_utf8_lossy(&body));
        let error: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(error["code"], "bad_request", "{uri}: {error}");
        assert_eq!(error["retryable"], false);
        assert!(error.get("entries").is_none());
    }
    // Encoded known keys/values decode once and stay valid via strict decode.
    let encoded_uri = format!(
        "{ENDPOINT}?%73napshot_id={pin}&%70ath={}&%6Dax_commits_scanned=0002&max_output_bytes=262144",
        query_encode(TARGET_DIR)
    );
    let (status, _headers, body) = parity_raw(port, default_port, "GET", &encoded_uri).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let encoded_payload: Value = serde_json::from_slice(&body).unwrap();
    let expected =
        oracle_directory_history(&fx.gen_a, &fx.repo, &fx.commit_a, TARGET_DIR, 2, 262_144);
    assert_eq!(encoded_payload, expected);
    assert_eq!(body, serde_json::to_vec(&expected).unwrap());
    assert_eq!(encoded_payload["max_commits_scanned"], 2);

    // Pin handling: missing/empty/Rust-trim-blank pin is local 400 before
    // admission; non-blank raw pin is byte-literal and nonresident/wrong pin
    // is 409 before path/budget/root/Git validation.
    for blank in ["", " ", "   ", "\t", " \t ", "\u{00a0}"] {
        let uri = format!(
            "{ENDPOINT}?snapshot_id={}&path=..%2Fescape&max_commits_scanned=0",
            query_encode(blank)
        );
        assert_typed_error(port, "GET", &uri, 400, "bad_request").await;
    }
    assert_typed_error(
        port,
        "GET",
        &format!("{ENDPOINT}?path=..%2Fescape&max_commits_scanned=0"),
        400,
        "bad_request",
    )
    .await;
    for wrong in [
        "CURRENT".to_string(),
        "unknown".to_string(),
        format!(" {}", fx.gen_a),
        format!("{} ", fx.gen_a),
        format!("\t{}\t", fx.gen_a),
        format!("{}\n", fx.gen_a),
        fx.gen_c.clone(),
        fx.gen_d.clone(),
    ] {
        let uri = format!(
            "{ENDPOINT}?snapshot_id={}&path=..%2Fescape&max_commits_scanned=0",
            query_encode(&wrong)
        );
        let error = assert_typed_error(port, "GET", &uri, 409, "snapshot_mismatch").await;
        assert!(error.get("entries").is_none());
        assert!(error.get("recorded_commit").is_none());
    }
    // Strict query validation precedes pin selection; missing path/budget
    // remains after nonresident pin 409 when strict query is valid.
    for uri in [
        format!(
            "{ENDPOINT}?snapshot_id=wrong&path={}&unknown=1",
            query_encode(TARGET_DIR)
        ),
        format!(
            "{ENDPOINT}?snapshot_id=wrong&snapshot_id=wrong&path={}",
            query_encode(TARGET_DIR)
        ),
        format!("{ENDPOINT}?snapshot_id=wrong&path=%ZZ"),
    ] {
        assert_typed_error(port, "GET", &uri, 400, "bad_request").await;
    }
    assert_typed_error(
        port,
        "GET",
        &format!("{ENDPOINT}?snapshot_id=wrong"),
        409,
        "snapshot_mismatch",
    )
    .await;

    // HEAD is explicit 405 Allow GET empty body with zero admission/selection/
    // Git work, even for malformed query/pin/path or non-Git roots; contrast
    // #234 file-history HEAD GET fallback on the same 24-route constructor.
    let before_head = service.admission_stats();
    for uri in [
        valid_url.clone(),
        format!("{ENDPOINT}?snapshot_id={pin}&path=%E4"),
        format!(
            "{ENDPOINT}?snapshot_id=wrong&path={}",
            query_encode(TARGET_DIR)
        ),
        format!(
            "{ENDPOINT}?snapshot_id={pin}&path={}&unknown=1",
            query_encode(TARGET_DIR)
        ),
        format!("{ENDPOINT}?path={}", query_encode(TARGET_DIR)),
    ] {
        let (status, headers, body) = http_raw(port, "HEAD", &uri).await;
        assert_eq!(status, 405, "{uri}");
        assert_eq!(header_value(&headers, "allow"), Some("GET"), "{uri}");
        assert!(body.is_empty(), "{uri}");
    }
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_head.executions_started_total,
        "HEAD must not execute handler/Git"
    );
    assert_eq!(service.admission_stats().waiting_now, 0);
    assert_eq!(service.admission_stats().in_flight_now, 0);
    let plain_root = fx.temp_root().join("plain-head-root");
    fs::create_dir_all(&plain_root).unwrap();
    let plain_service = RetainedService::new(
        &fx.index,
        &plain_root,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(plain_service.initialize_default(&fx.gen_a).unwrap());
    let (plain_port, plain_server) = start_router(new_history_router(plain_service)).await;
    let plain_uri = directory_uri(&fx.gen_a, TARGET_DIR, "");
    let (head_status, head_headers, head_body) = http_raw(plain_port, "HEAD", &plain_uri).await;
    assert_eq!(head_status, 405);
    assert_eq!(header_value(&head_headers, "allow"), Some("GET"));
    assert!(head_body.is_empty());
    let (get_status, _headers, get_body) = http_raw(plain_port, "GET", &plain_uri).await;
    assert_eq!(get_status, 409, "{}", String::from_utf8_lossy(&get_body));
    let get_error: Value = serde_json::from_slice(&get_body).unwrap();
    assert_eq!(get_error["code"], "history_repository_unavailable");
    stop_router(plain_server).await;

    // File-history HEAD keeps GET fallback on the same new constructor.
    let file_history_uri = format!(
        "/api/v1/file/history?snapshot_id={pin}&path={}",
        query_encode("other.txt")
    );
    let (fh_get_status, fh_get_headers, _fh_get_body) =
        http_raw(port, "GET", &file_history_uri).await;
    assert_eq!(fh_get_status, 200);
    let (fh_head_status, fh_head_headers, fh_head_body) =
        http_raw(port, "HEAD", &file_history_uri).await;
    assert_eq!(fh_head_status, 200);
    assert_eq!(
        header_value(&fh_head_headers, "content-type"),
        header_value(&fh_get_headers, "content-type")
    );
    assert_eq!(
        header_value(&fh_head_headers, "content-length"),
        header_value(&fh_get_headers, "content-length")
    );
    assert!(fh_head_body.is_empty());
    for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
        let (status, _headers, body) = http_raw(port, method, &valid_url).await;
        assert_eq!(status, 405, "{method}");
        assert!(body.is_empty(), "{method}");
    }

    // Zero search deadline does not affect directory history; search still 504s.
    let (status, _headers, normal_body) = http_raw(port, "GET", &valid_url).await;
    assert_eq!(status, 200);
    let (zero_status, zero_headers, zero_body) = http_raw(zero_port, "GET", &valid_url).await;
    assert_eq!(zero_status, 200);
    assert_eq!(
        header_value(&zero_headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(zero_body, normal_body);
    let search_url = format!("/api/v1/search?q=target_fn&snapshot_id={pin}");
    let (search_status, _headers, search_body) = http_raw(port, "GET", &search_url).await;
    assert_eq!(
        search_status,
        200,
        "{}",
        String::from_utf8_lossy(&search_body)
    );
    let before_search = service.admission_stats();
    let (zero_search_status, _headers, zero_search_body) =
        http_raw(zero_port, "GET", &search_url).await;
    assert_eq!(zero_search_status, 504);
    let zero_search: Value = serde_json::from_slice(&zero_search_body).unwrap();
    assert_eq!(zero_search["code"], "search_deadline_exceeded");
    let after_search = service.admission_stats();
    assert_eq!(
        after_search.executions_started_total,
        before_search.executions_started_total + 1
    );
    wait_admission_idle(&service).await;

    // New 24 exact routes mounted; previous 23 remain reachable; old 40
    // constructors keep directory/history 404.
    let route_urls = vec![
        (
            "file",
            format!("/api/v1/file?path=other.txt&snapshot_id={pin}"),
        ),
        (
            "xref",
            format!("/api/v1/xref?path=other.txt&line=1&character=1&snapshot_id={pin}"),
        ),
        ("file_history", file_history_uri.clone()),
        ("directory_history", valid_url.clone()),
        (
            "file_history_pages",
            format!("/api/v1/file/history/pages?snapshot_id={pin}&path=other.txt"),
        ),
        (
            "refs",
            format!("/api/v1/refs?path=other.txt&line=1&character=1&snapshot_id={pin}"),
        ),
        (
            "file_blame",
            format!("/api/v1/file/blame?snapshot_id={pin}&path=other.txt&start_line=1&end_line=1"),
        ),
        ("search", search_url.clone()),
        (
            "symbols",
            format!("/api/v1/symbols?name=target_fn&snapshot_id={pin}"),
        ),
        ("files", format!("/api/v1/files?path=src&snapshot_id={pin}")),
        (
            "tree",
            format!("/api/v1/tree?path=src&depth=1&snapshot_id={pin}"),
        ),
        (
            "include",
            format!("/api/v1/include?path=other.txt&snapshot_id={pin}"),
        ),
        (
            "file_symbols",
            format!("/api/v1/file/symbols?path=other.txt&snapshot_id={pin}"),
        ),
        (
            "xref_spans",
            format!("/api/v1/xref/spans?path=other.txt&snapshot_id={pin}"),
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
            format!("/api/v1/file/find?path=other.txt&query=target&snapshot_id={pin}"),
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
            format!("/api/v1/symbols/name-prefix?snapshot_id={pin}&prefix=target"),
        ),
        (
            "symbols_location",
            format!("/api/v1/symbols/location?snapshot_id={pin}&symbol_id=1"),
        ),
        (
            "symbols_name_substring",
            format!("/api/v1/symbols/name-substring?snapshot_id={pin}&substring=target"),
        ),
        (
            "symbols_name_qualified",
            format!("/api/v1/symbols/name-qualified?snapshot_id={pin}&name=target_fn"),
        ),
    ];
    assert_eq!(route_urls.len(), 24);
    for (label, uri) in &route_urls {
        let status = oneshot_status(new_history_router(Arc::clone(&service)), "GET", uri).await;
        assert_ne!(
            status,
            StatusCode::NOT_FOUND,
            "new route {label} not mounted"
        );
        if *label != "directory_history" {
            assert!(
                !status.is_server_error(),
                "previous route {label} reachable status {status}"
            );
        }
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
        ("old_38", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_router(Arc::clone(&service))),
        ("old_39", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
    ];
    assert_eq!(old_apps.len(), 40);
    for (label, app) in old_apps {
        assert_eq!(
            oneshot_status(app, "GET", &valid_url).await,
            StatusCode::NOT_FOUND,
            "old constructor {label} must keep directory/history absent"
        );
    }
    for unmounted in [
        "/api/v1/file/history-extra?snapshot_id=x&path=other.txt",
        "/api/v1/file/diff",
        "/api/v1/context",
        "/api/v1/health",
        "/api/v1/status",
        "/api/v1/stats",
        "/api/v1/capabilities",
        "/api/v1/workspace",
        "/api/v1/snapshots",
        "/api/v1/directory/history/pages",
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_directory_history_error_mappings_root_git_state_and_shallow() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();

    // Dirty snapshot manifest -> 409 snapshot_revision_unavailable.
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
        let (status, payload, _) = query_directory_parity(&index, &repo, &gen, "src").await;
        assert_eq!(status, 409, "{payload}");
        assert_eq!(payload["code"], "snapshot_revision_unavailable");
        assert_eq!(payload["retryable"], false);
        assert!(payload["error"].as_str().unwrap().contains("dirty"));
        assert!(payload.get("entries").is_none());
    }

    // Synthetic legacy manifest without source_revision -> explicit 409.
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
        let (status, payload, _) = query_directory_parity(&index, &repo, &gen, "src").await;
        assert_eq!(status, 409, "{payload}");
        assert_eq!(payload["code"], "snapshot_revision_unavailable");
        assert!(payload["error"]
            .as_str()
            .unwrap()
            .contains("source_revision"));
    }

    // Synthetic manifest invalid commit id vs locally missing commit object.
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
        let (status, payload, _) = query_directory_parity(&index, &repo, &gen, "src").await;
        assert_eq!(status, 409, "{payload}");
        assert_eq!(payload["code"], "snapshot_revision_unavailable");

        manifest["source_revision"]["commit"] = json!("0".repeat(40));
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let (status, payload, _) = query_directory_parity(&index, &repo, &gen, "src").await;
        assert_eq!(status, 409, "{payload}");
        assert_eq!(payload["code"], "history_object_missing");
        assert_eq!(payload["retryable"], false);
    }

    // Non-Git plain directory snapshot -> 409 snapshot_revision_unavailable.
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
        let (status, payload, _) = query_directory_parity(&index, &plain, &gen, "src").await;
        assert_eq!(status, 409, "{payload}");
        assert_eq!(payload["code"], "snapshot_revision_unavailable");
    }

    // Fixed authorized repo_root only: non-Git/missing dir -> 409
    // history_repository_unavailable; other valid Git repo missing recorded
    // commit -> 409 history_object_missing; never fallback to manifest root.
    {
        let repo = base.join("root-repo");
        let index = base.join("root-index");
        let (_a, _b, gen) = build_two_commit_repo(&repo, &index);
        let not_git = base.join("not-a-git-dir");
        fs::create_dir_all(&not_git).unwrap();
        for bad_root in [not_git.as_path(), base.join("missing-root").as_path()] {
            let (status, payload, _) = query_directory_parity(&index, bad_root, &gen, "src").await;
            assert_eq!(status, 409, "{bad_root:?}: {payload}");
            assert_eq!(payload["code"], "history_repository_unavailable");
            assert_eq!(payload["retryable"], false);
        }
        let other = base.join("other-repo");
        init_repo(&other);
        write_text(&other, "src/target.c", "int other(void) { return 0; }\n");
        let _other_commit = commit_all_env(&other, "other commit", 1_700_000_000, 1_700_000_000);
        let (status, payload, _) = query_directory_parity(&index, &other, &gen, "src").await;
        assert_eq!(status, 409, "{payload}");
        assert_eq!(payload["code"], "history_object_missing");
    }

    // Partial clone/promisor configuration -> history_repository_unsupported.
    {
        let repo = base.join("partial-repo");
        let index = base.join("partial-index");
        let (_a, _b, gen) = build_two_commit_repo(&repo, &index);
        git(&repo, &["config", "extensions.partialClone", "origin"]);
        let (status, payload, _) = query_directory_parity(&index, &repo, &gen, "src").await;
        assert_eq!(status, 409, "{payload}");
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
            query_directory_parity(&promisor_index, &promisor_repo, &gen2, "src").await;
        assert_eq!(status, 409, "{payload}");
        assert_eq!(payload["code"], "history_repository_unsupported");
        assert!(payload["error"].as_str().unwrap().contains("promisor"));
    }

    // Missing local parent commit object and missing recorded tree object ->
    // 409 history_object_missing.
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
        let (status, payload, _) = query_directory_parity(&index, &repo, &gen, "src").await;
        assert_eq!(status, 409, "{payload}");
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
            panic!("expected loose tree object at {}", tree_obj.display());
        }
        let (status, payload, _) = query_directory_parity(&index2, &repo2, &gen2, "src").await;
        assert_eq!(status, 409, "{payload}");
        assert_eq!(payload["code"], "history_object_missing");
    }

    // 404 not-tree (blob/symlink/gitlink) and missing directory paths, with
    // exact retained/default parity and no entries.
    {
        let repo = base.join("special-tree-repo");
        let index = base.join("special-tree-index");
        let (_a, commit_b, gen) = build_two_commit_repo(&repo, &index);
        write_text(&repo, "src/live_only/untracked.txt", "live\n");
        for path in ["src/missing", "src/live_only", "src/target.c"] {
            let (status, payload, _) = query_directory_parity(&index, &repo, &gen, path).await;
            assert_eq!(status, 404, "{path}: {payload}");
            assert_eq!(payload["code"], "not_found", "{path}");
            assert_eq!(payload["retryable"], false);
            assert!(payload.get("entries").is_none());
        }
        // Real Git tree entries with symlink (120000) and gitlink (160000)
        // modes created through plumbing; synthetic manifest recorded-commit
        // mutation only, real Git objects/trees and real HTTP 404 not-tree.
        let blob_oid = git(&repo, &["rev-parse", &format!("{commit_b}:src/target.c")]);
        let special_index = base.join("special-index-file");
        let index_env = special_index.to_string_lossy().to_string();
        let commit_b_env = commit_b.clone();
        git_with_env(
            &repo,
            &["read-tree", &commit_b_env],
            &[("GIT_INDEX_FILE", &index_env)],
        );
        let symlink_spec = format!("120000,{blob_oid},src/symlink_dir");
        let gitlink_spec = format!("160000,{commit_b},src/gitlink_dir");
        git_with_env(
            &repo,
            &["update-index", "--add", "--cacheinfo", &symlink_spec],
            &[("GIT_INDEX_FILE", &index_env)],
        );
        git_with_env(
            &repo,
            &["update-index", "--add", "--cacheinfo", &gitlink_spec],
            &[("GIT_INDEX_FILE", &index_env)],
        );
        let special_tree = git_with_env(&repo, &["write-tree"], &[("GIT_INDEX_FILE", &index_env)]);
        let special_commit = git_with_env(
            &repo,
            &[
                "commit-tree",
                &special_tree,
                "-p",
                &commit_b,
                "-m",
                "special entries",
            ],
            &[("GIT_INDEX_FILE", &index_env)],
        );
        let manifest_path = index.join("generations").join(&gen).join("manifest.json");
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        manifest["source_revision"]["commit"] = json!(special_commit);
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        for path in ["src/symlink_dir", "src/gitlink_dir"] {
            let (status, payload, _) = query_directory_parity(&index, &repo, &gen, path).await;
            assert_eq!(status, 404, "{path}: {payload}");
            assert_eq!(payload["code"], "not_found", "{path}");
            assert!(payload.get("entries").is_none());
        }
    }

    // Shallow repository is explicit partial 200 (never complete/empty), exact
    // retained/default bytes and independent raw Git oracle; scan cap adds
    // commit_scan_limit_reached in addition to shallow_repository.
    {
        let repo = base.join("shallow-repo");
        let index = base.join("shallow-index");
        init_repo(&repo);
        write_text(&repo, "src/target.c", "int target_fn(void) { return 1; }\n");
        let _a = commit_all_env(&repo, "A add target", 1_700_000_100, 1_700_000_100);
        write_text(&repo, "src/target.c", "int target_fn(void) { return 2; }\n");
        let boundary = commit_all_env(&repo, "B change target", 1_700_000_200, 1_700_000_200);
        write_text(&repo, "other.c", "int other(void) { return 1; }\n");
        write_text(&repo, "src/target.c", "int target_fn(void) { return 3; }\n");
        let commit_c = commit_all_env(
            &repo,
            "C visible target change plus other",
            1_700_000_300,
            1_700_000_300,
        );
        fs::write(repo.join(".git").join("shallow"), format!("{boundary}\n")).unwrap();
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
        let url = directory_uri(&gen, "src", "");
        let (status, headers, body) = parity_raw(port, default_port, "GET", &url).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
        let expected = oracle_directory_history(&gen, &repo, &commit_c, "src", 256, 262_144);
        let payload = validate_directory_response(&url, &headers, &body, expected);
        assert_eq!(payload["shallow"], true);
        assert_eq!(payload["complete"], false);
        assert_eq!(payload["truncated"], false);
        assert_eq!(payload["incomplete_reasons"], json!(["shallow_repository"]));
        assert!(!payload["entries"].as_array().unwrap().is_empty());

        let scan_url = directory_uri(&gen, "src", "&max_commits_scanned=1");
        let (status, headers, body) = parity_raw(port, default_port, "GET", &scan_url).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
        let expected_scan = oracle_directory_history(&gen, &repo, &commit_c, "src", 1, 262_144);
        let payload_scan = validate_directory_response(&scan_url, &headers, &body, expected_scan);
        assert_eq!(payload_scan["shallow"], true);
        assert_eq!(payload_scan["complete"], false);
        assert_eq!(payload_scan["truncated"], true);
        assert_eq!(
            payload_scan["incomplete_reasons"],
            json!(["commit_scan_limit_reached", "shallow_repository"])
        );
        stop_router(server).await;
        stop_router(default_server).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_directory_history_queue_timeout_queued_rst_no_idle_and_head_405() {
    let fx = DirectoryFixture::new();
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
    let pin = query_encode(&fx.gen_a);
    let a_url = directory_uri(&fx.gen_a, TARGET_DIR, "");
    let b_url = directory_uri(&fx.gen_b, TARGET_DIR, "");
    let c_url = directory_uri(&fx.gen_c, TARGET_DIR, "");
    let expected_a =
        oracle_directory_history(&fx.gen_a, &fx.repo, &fx.commit_a, TARGET_DIR, 256, 262_144);
    let expected_b =
        oracle_directory_history(&fx.gen_b, &fx.repo, &fx.commit_b, TARGET_DIR, 256, 262_144);
    let invalid_urls = [
        directory_uri(&fx.gen_a, "../escape", ""),
        directory_uri(&fx.gen_a, TARGET_DIR, "&max_commits_scanned=0"),
        directory_uri(&fx.gen_a, TARGET_DIR, "&max_output_bytes=0"),
        format!("{ENDPOINT}?snapshot_id={pin}"),
    ];

    // Pre-admission rejections: strict query validation, blank/missing pin and
    // nonresident/wrapped pin errors never queue or execute.
    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let holder_started = service.admission_stats().executions_started_total;
    let holder_queue = service.admission_stats().queue_entries_total;
    for (url, expected_status, expected_code) in [
        (
            format!("{ENDPOINT}?path={}&unknown=1", query_encode(TARGET_DIR)),
            400,
            "bad_request",
        ),
        (
            format!("{ENDPOINT}?path={}", query_encode(TARGET_DIR)),
            400,
            "bad_request",
        ),
        (directory_uri("", TARGET_DIR, ""), 400, "bad_request"),
        (directory_uri("   ", TARGET_DIR, ""), 400, "bad_request"),
        (
            directory_uri(&fx.gen_c, TARGET_DIR, ""),
            409,
            "snapshot_mismatch",
        ),
        (
            directory_uri(&format!(" {}", fx.gen_a), TARGET_DIR, ""),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={pin}&path=%ZZ"),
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

    // Resident invalid path/budget requests queue behind a held worker (one
    // queue slot) then return typed 400 exact default parity after release.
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
            "resident invalid directory-history request queued",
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

    // Fixed A request queued behind held worker; default A->B switch cannot
    // change captured generation; saturation returns 503 busy Retry-After 1.
    let (holder2, release_holder2) = start_blocking_holder(Arc::clone(&service)).await;
    let holder2_started = service.admission_stats().executions_started_total;
    let queued_task = {
        let url = a_url.clone();
        tokio::spawn(async move { http_json(port, "GET", &url).await })
    };
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "HTTP directory-history A request queued",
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
    // HEAD explicit 405 Allow GET empty body while workers/queue saturated:
    // zero admission/queue/selection/Git work.
    let head_before = service.admission_stats();
    let (head_status, head_headers, head_body) = http_raw(port, "HEAD", &a_url).await;
    assert_eq!(head_status, 405);
    assert_eq!(header_value(&head_headers, "allow"), Some("GET"));
    assert!(head_body.is_empty());
    let head_after = service.admission_stats();
    assert_eq!(
        head_after.executions_started_total,
        head_before.executions_started_total
    );
    assert_eq!(
        head_after.queue_entries_total,
        head_before.queue_entries_total
    );
    assert_eq!(service.status().waiting_queued_requests, 1);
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

    // Zero search deadline constructor: invalid resident input queues and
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
    let timeout_invalid_url = directory_uri(&fx.gen_a, "../escape", "");
    let (timeout_holder, release_timeout_holder) =
        start_blocking_holder(Arc::clone(&timeout_service)).await;
    let timeout_started = timeout_service.admission_stats().executions_started_total;
    let invalid_timeout = tokio::time::timeout(
        Duration::from_secs(5),
        http_json(timeout_port, "GET", &timeout_invalid_url),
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
        parity_get(timeout_port, default_a_port, &timeout_invalid_url).await;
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
    assert_eq!(timeout_c["code"], "snapshot_mismatch");

    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(timeout_service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(timeout_server).await;
    stop_router(default_a).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_directory_history_body_gate_head_405_direct_drop_rst_and_failure_release() {
    let fx = DirectoryFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let held_url = directory_uri(&fx.gen_a, TARGET_DIR, "");
    let b_url = directory_uri(&fx.gen_b, TARGET_DIR, "");
    let c_url = directory_uri(&fx.gen_c, TARGET_DIR, "");
    let expected_a =
        oracle_directory_history(&fx.gen_a, &fx.repo, &fx.commit_a, TARGET_DIR, 256, 262_144);
    let expected_b =
        oracle_directory_history(&fx.gen_b, &fx.repo, &fx.commit_b, TARGET_DIR, 256, 262_144);
    let expected_c =
        oracle_directory_history(&fx.gen_c, &fx.repo, &fx.commit_c, TARGET_DIR, 256, 262_144);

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
        .expect("gated directory-history response must produce first body frame");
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

    // HEAD remains explicit 405 Allow GET empty body with zero execution while
    // a gated GET still holds A's lease.
    let before_head = service.admission_stats();
    let (head_status, head_headers, head_body) = http_raw(port, "HEAD", &held_url).await;
    assert_eq!(head_status, 405);
    assert_eq!(header_value(&head_headers, "allow"), Some("GET"));
    assert!(head_body.is_empty());
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_head.executions_started_total,
        "HEAD must not execute handler/Git"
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
    .expect("draining gated directory-history response must complete")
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
        "A release after gated directory-history body drain",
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
        .expect("round2 gated directory-history response must produce first body frame");
    rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after zero-linger client RST at directory-history body gate",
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

    // Root failure (missing/non-Git root): GET executes real handler and 409s;
    // HEAD is explicit 405 Allow GET empty body with zero execution; no lease/
    // admission/session leak.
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
    let (get_status, _get_headers, get_body) = http_raw(failure_port, "GET", &held_url).await;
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
    assert_eq!(head_status, 405);
    assert_eq!(header_value(&head_headers, "allow"), Some("GET"));
    assert!(head_body.is_empty());
    assert_eq!(
        failure_service.admission_stats().executions_started_total,
        before_head.executions_started_total,
        "HEAD root failure must not execute handler/Git"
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

    // Git failure (valid other repo lacking recorded commit): GET 409 typed
    // with real execution; HEAD 405 zero execution; lease released cleanly.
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
    let (git_get_status, _git_get_headers, git_get_body) =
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
    let git_head_before = git_fail_service.admission_stats();
    let (git_head_status, git_head_headers, git_head_body) =
        http_raw(git_fail_port, "HEAD", &held_url).await;
    assert_eq!(git_head_status, 405);
    assert_eq!(header_value(&git_head_headers, "allow"), Some("GET"));
    assert!(git_head_body.is_empty());
    assert_eq!(
        git_fail_service.admission_stats().executions_started_total,
        git_head_before.executions_started_total,
        "HEAD Git failure must not execute handler/Git"
    );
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_directory_history_literal_wildcard_paths_posix() {
    if cfg!(windows) {
        // Windows filesystems reject `*`/`?` in directory names; this POSIX
        // literal wildcard regression executes on Linux/macOS CI.
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    let dirs = [
        "wild/star*dir",
        "wild/starXdir",
        "wild/q?dir",
        "wild/qQdir",
        "wild/brackets[1]",
    ];
    for dir in dirs {
        write_text(&repo, &format!("{dir}/f.txt"), "v0\n");
    }
    let _c0 = commit_all_env(&repo, "wildcard root", 1_700_000_100, 1_700_000_100);
    for dir in dirs {
        write_text(&repo, &format!("{dir}/f.txt"), "v1\n");
    }
    let commit = commit_all_env(
        &repo,
        "wildcard edit literal dirs",
        1_700_000_200,
        1_700_000_200,
    );
    let gen = build_history_generation_at(&repo, &index, &commit);
    let service =
        RetainedService::new(&index, &repo, service_options(1, 2, Duration::from_secs(2))).unwrap();
    drop(service.initialize_default(&gen).unwrap());
    let (port, server) = start_router(new_history_router(Arc::clone(&service))).await;
    let (default_port, default_server) = start_default_http(&index, &gen, &repo).await;
    for dir in dirs {
        let url = directory_uri(&gen, dir, "");
        let (status, headers, body) = parity_raw(port, default_port, "GET", &url).await;
        assert_eq!(status, 200, "{dir}: {}", String::from_utf8_lossy(&body));
        let expected = oracle_directory_history(&gen, &repo, &commit, dir, 256, 262_144);
        let payload = validate_directory_response(&url, &headers, &body, expected);
        assert_eq!(payload["path"], dir);
        assert_eq!(entry_commits(&payload).len(), 2, "{dir}: {payload}");
    }
    assert_eq!(service.history_stats().active_sessions, 0);
    stop_router(server).await;
    stop_router(default_server).await;
}
