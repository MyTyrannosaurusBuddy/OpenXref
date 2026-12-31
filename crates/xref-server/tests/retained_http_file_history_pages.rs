//! #194: opt-in retained fixed-generation GET /api/v1/file/history/pages HTTP
//! adapter over real Git A/B/C fixtures, real TCP, deterministic barriers and
//! #188 service history sessions.

use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Request as AxumRequest, State as AxumState};
use axum::http::Request;
use axum::middleware::Next;
use axum::response::Response;
use futures_util::StreamExt;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::{PoolRegistryError, RetainedPoolRegistryOptions};
use xref_server::{
    retained_file_xref_history_router, retained_file_xref_router, FileHistoryPagesOptions,
    RequestGenerationSelector, RetainedResponse, RetainedService, RetainedServiceError,
    RetainedServiceOptions,
};

const TARGET: &str = "src/history.c";
const HISTORY_ROUTE: &str = "/api/v1/file/history/pages";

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
    git(root, &["config", "user.name", "Retained History Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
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

fn target_content(prelude: &[&str], value: i32, caller: &str) -> String {
    let mut content = String::new();
    for line in prelude {
        content.push_str(line);
        content.push('\n');
    }
    content.push_str(&format!(
        "int shared_name(void) {{ return {value}; }}\nint {caller}(void) {{ return shared_name(); }}\n"
    ));
    content
}

fn build_generation(repo: &Path, index: &Path) -> String {
    let report = build_index(&IndexOptions::new(repo, index)).unwrap();
    assert!(!report.noop, "test fixture expects a published generation");
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn git_blob(repo: &Path, commit: &str, path: &str) -> Vec<u8> {
    let output = Command::new("git")
        .current_dir(repo)
        .args(["show", &format!("{commit}:{path}")])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git show {commit}:{path}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn git_history_ids(repo: &Path, commit: &str, path: &str) -> Vec<String> {
    let output = Command::new("git")
        .current_dir(repo)
        .args(["log", "--format=%H", commit, "--", path])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git log: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

fn shared_name_span(raw: &[u8]) -> (u32, u32) {
    let needle = b"shared_name";
    let start_byte = raw
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("shared_name token must exist in raw Git blob");
    let before = String::from_utf8(raw[..start_byte].to_vec()).unwrap();
    let line = before.bytes().filter(|byte| *byte == b'\n').count() as u32;
    let line_start = before.rfind('\n').map(|index| index + 1).unwrap_or(0);
    let start_character = before[line_start..].encode_utf16().count() as u32;
    (line, start_character)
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
            let name = name.to_string_lossy();
            if name.ends_with("-wal") || name.ends_with("-shm") {
                continue;
            }
            let path = entry.path();
            let file_type = entry
                .file_type()
                .unwrap_or_else(|error| panic!("file_type {}: {error}", path.display()));
            if file_type.is_dir() {
                walk(root, &path, out);
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let bytes =
                fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
            out.insert(rel, blake3::hash(&bytes).to_hex().to_string());
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

struct Fixture {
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
    baseline_fingerprint: BTreeMap<String, String>,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        init_repo(&repo);
        write(&repo, "src/keep.txt", "stable content\n");

        let preludes: [(&[&str], i32, &str); 4] = [
            (&[], 100, "call_p0"),
            (&["// p1 prelude"], 101, "call_p1"),
            (&["// p2 prelude longer", "// p2 second"], 102, "call_p2"),
            (&["// p3 prelude 中文"], 103, "call_p3"),
        ];
        for (index_in_history, (lines, value, caller)) in preludes.iter().enumerate() {
            write(&repo, TARGET, &target_content(lines, *value, caller));
            commit_all(&repo, &format!("prelude {index_in_history}"));
        }

        write(
            &repo,
            TARGET,
            &target_content(&["// A prelude", "// A second"], 111, "call_a"),
        );
        let commit_a = commit_all(&repo, "generation A");
        let gen_a = build_generation(&repo, &index);
        std::thread::sleep(Duration::from_millis(15));
        write(
            &repo,
            TARGET,
            &target_content(&["// B prelude 中文不同"], 222, "call_b"),
        );
        let commit_b = commit_all(&repo, "generation B");
        let gen_b = build_generation(&repo, &index);
        assert_ne!(gen_a, gen_b);
        std::thread::sleep(Duration::from_millis(15));
        write(
            &repo,
            TARGET,
            &target_content(
                &["// C prelude", "// C second", "// C third"],
                333,
                "call_c",
            ),
        );
        let commit_c = commit_all(&repo, "generation C");
        let gen_c = build_generation(&repo, &index);
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_a, gen_c);

        write(
            &repo,
            TARGET,
            "// dirty future marker\nint dirty_shared_name(void) { return 999; }\n",
        );
        write(
            &repo,
            "src/untracked_future.c",
            "int untracked_future(void) { return 777; }\n",
        );
        assert_ne!(git(&repo, &["status", "--porcelain"]), "");
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&current_before).trim(),
            gen_c.as_str()
        );
        let baseline_fingerprint = fingerprint_tree(&index);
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
            baseline_fingerprint,
        }
    }

    fn history_ids(&self, commit: &str) -> Vec<String> {
        git_history_ids(&self.repo, commit, TARGET)
    }

    fn expected_lines(&self, commit: &str) -> Vec<String> {
        let text = String::from_utf8(git_blob(&self.repo, commit, TARGET)).unwrap();
        text.split('\n').map(str::to_string).collect()
    }

    fn assert_index_unchanged(&self) {
        assert_eq!(
            fs::read(self.index.join("CURRENT")).unwrap(),
            self.current_before
        );
        assert_eq!(fingerprint_tree(&self.index), self.baseline_fingerprint);
    }
}

fn service_options(
    workers: usize,
    max_queued: usize,
    queue_timeout: Duration,
    history: FileHistoryPagesOptions,
) -> RetainedServiceOptions {
    RetainedServiceOptions {
        registry: RetainedPoolRegistryOptions {
            max_resident_generations: 2,
            workers_per_generation: 1,
        },
        workers,
        max_queued_requests: max_queued,
        queue_timeout,
        history,
    }
}

fn history_options_defaults() -> FileHistoryPagesOptions {
    FileHistoryPagesOptions {
        page_size_default: 2,
        page_size_max: 8,
        ..Default::default()
    }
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

fn history_url(snapshot_id: &str, path: &str, page_size: Option<usize>) -> String {
    let mut url = format!(
        "{HISTORY_ROUTE}?snapshot_id={}&path={}",
        query_encode(snapshot_id),
        query_encode(path)
    );
    if let Some(page_size) = page_size {
        url.push_str(&format!("&page_size={page_size}"));
    }
    url
}

fn token_url(token: &str) -> String {
    format!("{HISTORY_ROUTE}?page_token={}", query_encode(token))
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

async fn start_history_http(service: Arc<RetainedService>) -> (u16, tokio::task::JoinHandle<()>) {
    start_router(retained_file_xref_history_router(service)).await
}

/// Dedicated multi-thread Tokio runtime for tests that intentionally pause a
/// request inside the synchronous injected clock. The paused gate itself runs
/// through `tokio::task::block_in_place` (the gate targets an async session
/// lookup before admission, holding no registry/session mutex), so blocking
/// one server worker is explicitly handed off by the runtime rather than
/// starving async scheduling. Keeping the server runtime separate from the
/// `#[tokio::test]` driver/client runtime additionally ensures test/client I/O
/// and concurrent winner requests cannot be stalled by a paused handler.
struct DedicatedServer {
    port: u16,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl DedicatedServer {
    fn start(app: axum::Router) -> Self {
        let (port_tx, port_rx) = std::sync::mpsc::sync_channel(1);
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let join = std::thread::Builder::new()
            .name("retained-history-test-server".to_string())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(4)
                    .enable_all()
                    .build()
                    .expect("server test runtime");
                runtime.block_on(async move {
                    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                        .await
                        .expect("bind test server");
                    let port = listener.local_addr().unwrap().port();
                    port_tx.send(port).expect("report test server port");
                    let server = axum::serve(listener, app).with_graceful_shutdown(async move {
                        let _ = shutdown_rx.await;
                    });
                    let _ = server.await;
                });
            })
            .expect("spawn test server thread");
        let port = port_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("test server did not start");
        Self {
            port,
            shutdown: Some(shutdown_tx),
            join: Some(join),
        }
    }

    fn stop(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for DedicatedServer {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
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
    assert!(body["error"].as_str().is_some_and(|text| !text.is_empty()));
    assert_eq!(body["code"], expected_code, "{body}");
    assert_eq!(body["retryable"], expected_code == "busy", "{body}");
}

async fn assert_error(port: u16, target: &str, expected_status: u16, expected_code: &str) -> Value {
    let (status, headers, body, raw) = http_json(port, "GET", target).await;
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json"),
        "{target}"
    );
    assert_eq!(
        status, expected_status,
        "{target}: expected {expected_status}, got {status}: {body}"
    );
    assert_error_envelope(status, &body, expected_status, expected_code);
    let _ = raw;
    body
}

fn parse_entries(payload: &Value) -> Vec<String> {
    payload["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["commit"].as_str().unwrap().to_string())
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn assert_history_page(
    payload: &Value,
    snapshot_id: &str,
    commit: &str,
    expected_ids: &[String],
    page_size: usize,
    has_next: bool,
) -> Option<String> {
    let expected_keys = [
        "snapshot_id",
        "recorded_commit",
        "path",
        "page_size",
        "max_commits_scanned",
        "max_output_bytes",
        "entries",
        "commits_scanned",
        "output_bytes",
        "has_next",
        "range_exhausted",
        "complete",
        "truncated",
        "shallow",
        "renames_followed",
        "rename_boundary_note",
        "incomplete_reasons",
        "next_page_token",
    ]
    .into_iter()
    .collect::<std::collections::BTreeSet<_>>();
    let actual_keys = payload
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(actual_keys, expected_keys, "{payload}");
    assert_eq!(payload["snapshot_id"], snapshot_id);
    assert_eq!(payload["recorded_commit"], commit);
    assert_eq!(payload["path"], TARGET);
    assert_eq!(payload["page_size"], page_size);
    assert_eq!(parse_entries(payload), expected_ids);
    assert_eq!(payload["has_next"], has_next);
    assert_eq!(payload["renames_followed"], false);
    let token = if has_next {
        let token = payload["next_page_token"].as_str().unwrap().to_string();
        assert!(token.starts_with("fhp1:"), "{token}");
        assert_eq!(token.split(':').count(), 4);
        Some(token)
    } else {
        assert_eq!(payload["next_page_token"], Value::Null);
        None
    };
    token
}

async fn assert_file_lines(port: u16, target: &str, expected_lines: &[String]) {
    let (status, _, payload, _) = http_json(port, "GET", target).await;
    assert_eq!(status, 200, "{payload}");
    let lines: Vec<String> = payload["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line.as_str().unwrap().to_string())
        .collect();
    assert_eq!(lines, expected_lines);
}

async fn assert_xref_generation(port: u16, target: &str, gen: &str, commit: &str, repo: &Path) {
    let raw = git_blob(repo, commit, TARGET);
    let (line, start_character) = shared_name_span(&raw);
    let (status, _, payload, _) = http_json(port, "GET", target).await;
    assert_eq!(status, 200, "{payload}");
    assert_eq!(payload["snapshot_id"], gen);
    let target_entry = payload["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|target| target["name"] == "shared_name")
        .expect("shared_name target must resolve");
    let definition = &target_entry["definition"];
    assert_eq!(definition["path"], TARGET);
    assert_eq!(definition["start_line"], line);
    assert_eq!(definition["start_character"], start_character);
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

/// Bounded wait for resident-generation ownership release. Only the typed
/// `PoolStillReferenced` error is retried while another task finishes dropping
/// a body/ownership guard or session; `Ok(false)` and every other error fail
/// immediately, and exhaustion is a hard failure.
async fn await_release_resident(
    service: &RetainedService,
    generation: &str,
    timeout: Duration,
    label: &str,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        match service.release_resident(generation) {
            Ok(true) => return Ok(()),
            Err(RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced {
                ..
            })) => {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "timed out waiting for {label}: generation {generation} still referenced"
                    ));
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok(false) => {
                return Err(format!(
                    "release_resident({generation}) returned Ok(false) for {label}"
                ));
            }
            Err(other) => {
                return Err(format!(
                    "release_resident({generation}) failed unexpectedly for {label}: {other:?}"
                ));
            }
        }
    }
}

async fn release_resident_settled(service: &RetainedService, generation: &str, label: &str) {
    if let Err(message) =
        await_release_resident(service, generation, Duration::from_secs(10), label).await
    {
        panic!("{message}");
    }
}

async fn wait_admission_idle(service: &Arc<RetainedService>) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let stats = service.admission_stats();
        if stats.in_flight_now == 0
            && stats.executing_now == 0
            && stats.waiting_now == 0
            && stats.available_permits == service.max_concurrent_requests()
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "admission did not return to idle: {stats:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn start_blocking_holder(
    service: &Arc<RetainedService>,
) -> (
    tokio::task::JoinHandle<RetainedResponse<Value>>,
    std::sync::mpsc::Sender<()>,
) {
    let prepared = service
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let service = Arc::clone(service);
    let task = tokio::spawn(async move {
        service
            .execute_prepared(prepared, move |_searcher| {
                let _ = entered_tx.send(());
                release_rx.recv().expect("holder release");
                Ok(json!({"holder": true}))
            })
            .await
            .unwrap()
    });
    entered_rx.await.expect("holder must enter blocking worker");
    (task, release_tx)
}

#[derive(Clone)]
struct BodyGate {
    entered: Arc<tokio::sync::Notify>,
    resume: Arc<tokio::sync::Notify>,
}

impl BodyGate {
    fn new() -> Self {
        Self {
            entered: Arc::new(tokio::sync::Notify::new()),
            resume: Arc::new(tokio::sync::Notify::new()),
        }
    }
}

#[derive(Clone)]
struct PrePollGate {
    entered: Arc<tokio::sync::Notify>,
    resume: Arc<tokio::sync::Notify>,
    dropped: Arc<tokio::sync::Notify>,
}

impl PrePollGate {
    fn new() -> Self {
        Self {
            entered: Arc::new(tokio::sync::Notify::new()),
            resume: Arc::new(tokio::sync::Notify::new()),
            dropped: Arc::new(tokio::sync::Notify::new()),
        }
    }
}

struct DropSignalStream<S> {
    inner: Option<S>,
    dropped: Arc<tokio::sync::Notify>,
}

impl<S: futures_util::Stream + Unpin> futures_util::Stream for DropSignalStream<S> {
    type Item = S::Item;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<S::Item>> {
        let inner = self.inner.as_mut().expect("drop signal stream interior");
        std::pin::Pin::new(inner).poll_next(cx)
    }
}

impl<S> Drop for DropSignalStream<S> {
    fn drop(&mut self) {
        // Drop the original response body/ownership guard synchronously before
        // notifying the test waiter: the signal must mean the inner stream has
        // completed its drop, not merely that Drop::drop started.
        drop(self.inner.take());
        self.dropped.notify_one();
    }
}

/// Test-only body wrapper that blocks before the **first poll of the original
/// response body** (so the original body/guard is never polled while gated)
/// and signals `dropped` when that original body stream is actually dropped.
async fn gate_history_before_first_body_poll(
    AxumState(gate): AxumState<PrePollGate>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let gate_this = request.method() == axum::http::Method::GET
        && request.uri().path() == HISTORY_ROUTE
        && request.headers().contains_key("x-test-prepoll");
    let response = next.run(request).await;
    if !gate_this {
        return response;
    }
    let (parts, body) = response.into_parts();
    let inner = DropSignalStream {
        inner: Some(body.into_data_stream()),
        dropped: Arc::clone(&gate.dropped),
    };
    let stream = futures_util::stream::unfold((Some(inner), true), move |(inner, first)| {
        let gate = gate.clone();
        async move {
            let mut inner = inner?;
            if first {
                gate.entered.notify_one();
                gate.resume.notified().await;
            }
            let frame = inner.next().await?;
            Some((frame, (Some(inner), false)))
        }
    });
    Response::from_parts(parts, Body::from_stream(stream))
}

struct GateClockState {
    gate_at: Option<usize>,
    entered: Option<tokio::sync::oneshot::Sender<()>>,
    release: Option<std::sync::mpsc::Receiver<()>>,
}

const DEFAULT_GATE_TIMEOUT: Duration = Duration::from_secs(15);

struct GateClock {
    calls: AtomicUsize,
    state: Mutex<GateClockState>,
    timeout: Duration,
    errors: Mutex<Vec<String>>,
}

impl GateClock {
    fn new() -> Arc<Self> {
        Self::with_timeout(DEFAULT_GATE_TIMEOUT)
    }

    fn with_timeout(timeout: Duration) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            state: Mutex::new(GateClockState {
                gate_at: None,
                entered: None,
                release: None,
            }),
            timeout,
            errors: Mutex::new(Vec::new()),
        })
    }

    fn arm_after(
        &self,
        offset: usize,
        entered: tokio::sync::oneshot::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    ) {
        assert!(offset >= 1);
        let target = self.calls.load(Ordering::SeqCst) + offset;
        let mut state = self.state.lock().unwrap();
        assert!(state.gate_at.is_none(), "one clock gate at a time");
        state.gate_at = Some(target);
        state.entered = Some(entered);
        state.release = Some(release);
    }

    fn record_error(&self, message: impl Into<String>) {
        self.errors.lock().unwrap().push(message.into());
    }

    fn take_errors(&self) -> Vec<String> {
        std::mem::take(&mut *self.errors.lock().unwrap())
    }

    fn now(&self) -> u64 {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let gate = {
            let mut state = self.state.lock().unwrap();
            if state.gate_at == Some(call) {
                state.gate_at = None;
                Some((state.entered.take(), state.release.take()))
            } else {
                None
            }
        };
        if let Some((entered, release)) = gate {
            let (Some(entered), Some(release)) = (entered, release) else {
                self.record_error("test clock gate state incomplete");
                return 0;
            };
            if entered.send(()).is_err() {
                self.record_error("test clock gate entered receiver was dropped");
                return 0;
            }
            let timeout = self.timeout;
            let in_multi_thread_runtime =
                tokio::runtime::Handle::try_current().is_ok_and(|handle| {
                    handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
                });
            let wait = || release.recv_timeout(timeout);
            let result = if in_multi_thread_runtime {
                tokio::task::block_in_place(wait)
            } else {
                wait()
            };
            match result {
                Ok(()) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => self.record_error(format!(
                    "test clock gate timed out after {:?}",
                    self.timeout
                )),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    self.record_error("test clock gate release channel disconnected")
                }
            }
        }
        0
    }
}

#[test]
fn retained_http_history_gate_clock_is_bounded_and_cleans_up_on_failures() {
    // Normal path: entered notification fires while waiting, explicit release
    // completes the synchronous wait without error.
    let clock = GateClock::with_timeout(Duration::from_secs(2));
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    clock.arm_after(1, entered_tx, release_rx);
    let worker_clock = Arc::clone(&clock);
    let worker = std::thread::spawn(move || worker_clock.now());
    entered_rx
        .blocking_recv()
        .expect("gate must notify before waiting");
    release_tx.send(()).unwrap();
    assert_eq!(worker.join().unwrap(), 0);
    assert!(clock.take_errors().is_empty());

    // Intentional missing release: bounded wait must time out, emit diagnostic
    // and clear the gate so later calls and gates do not stay stuck.
    let timeout_clock = GateClock::with_timeout(Duration::from_millis(120));
    let (entered_tx, mut entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    timeout_clock.arm_after(1, entered_tx, release_rx);
    let started = Instant::now();
    assert_eq!(timeout_clock.now(), 0);
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(100) && elapsed < Duration::from_secs(2),
        "bounded gate wait elapsed {elapsed:?}"
    );
    assert!(entered_rx.try_recv().is_ok());
    let errors = timeout_clock.take_errors();
    assert!(
        errors.iter().any(|error| error.contains("timed out")),
        "{errors:?}"
    );
    drop(release_tx);
    let started = Instant::now();
    assert_eq!(timeout_clock.now(), 0);
    assert!(
        started.elapsed() < Duration::from_millis(50),
        "clock must be immediately usable after timeout cleanup"
    );

    // Intentional premature release-channel drop: exits immediately with
    // diagnostic instead of blocking until timeout.
    let (entered_tx, mut entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    timeout_clock.arm_after(1, entered_tx, release_rx);
    drop(release_tx);
    let started = Instant::now();
    assert_eq!(timeout_clock.now(), 0);
    assert!(
        started.elapsed() < Duration::from_millis(50),
        "disconnected release must fail fast"
    );
    assert!(entered_rx.try_recv().is_ok());
    let errors = timeout_clock.take_errors();
    assert!(
        errors
            .iter()
            .any(|error| error.contains("release channel disconnected")),
        "{errors:?}"
    );

    // Entered receiver already dropped: no wait/no block and gate state is
    // cleared for a subsequent successful arm/release.
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    drop(entered_rx);
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    timeout_clock.arm_after(1, entered_tx, release_rx);
    let started = Instant::now();
    assert_eq!(timeout_clock.now(), 0);
    assert!(
        started.elapsed() < Duration::from_millis(50),
        "dropped entered receiver must fail fast"
    );
    drop(release_tx);
    let errors = timeout_clock.take_errors();
    assert!(
        errors
            .iter()
            .any(|error| error.contains("entered receiver was dropped")),
        "{errors:?}"
    );

    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    timeout_clock.arm_after(1, entered_tx, release_rx);
    let worker_clock = Arc::clone(&timeout_clock);
    let worker = std::thread::spawn(move || worker_clock.now());
    entered_rx
        .blocking_recv()
        .expect("cleanup must allow a later gate to arm and notify");
    release_tx.send(()).unwrap();
    assert_eq!(worker.join().unwrap(), 0);
    assert!(timeout_clock.take_errors().is_empty());
}

async fn start_raw_prepoll_request(
    port: u16,
    target: &str,
    zero_linger: bool,
) -> tokio::net::TcpStream {
    let mut stream = if zero_linger {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.set_zero_linger().unwrap();
        socket
            .connect(format!("127.0.0.1:{port}").parse().unwrap())
            .await
            .unwrap()
    } else {
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap()
    };
    let request = format!(
        "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nX-Test-Prepoll: 1\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
    stream
}

async fn gate_history_response_first_frame(
    AxumState(gate): AxumState<BodyGate>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let gate_this = request.method() == axum::http::Method::GET
        && request.uri().path() == HISTORY_ROUTE
        && request.headers().contains_key("x-test-gate");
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

async fn start_raw_history_request(
    port: u16,
    target: &str,
    zero_linger: bool,
) -> tokio::net::TcpStream {
    let mut stream = if zero_linger {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.set_zero_linger().unwrap();
        socket
            .connect(format!("127.0.0.1:{port}").parse().unwrap())
            .await
            .unwrap()
    } else {
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap()
    };
    let request = format!(
        "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nX-Test-Gate: 1\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
    stream
}

fn history_request(target: &str) -> Request<Body> {
    Request::builder()
        .method("GET")
        .uri(target)
        .body(Body::empty())
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_history_fixed_generations_pagination_switch_rollback_and_leases() {
    let fx = Fixture::new();
    let expected_a = fx.history_ids(&fx.commit_a);
    let expected_b = fx.history_ids(&fx.commit_b);
    let expected_c = fx.history_ids(&fx.commit_c);
    assert_eq!(expected_a.len(), 5);
    assert_eq!(expected_b.len(), 6);
    assert_eq!(expected_c.len(), 7);

    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2), history_options_defaults()),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) = start_history_http(Arc::clone(&service)).await;

    // #191 opt-in file/xref router stays history-free; new router adds only
    // the history route and keeps unknown paths 404.
    let old_app = retained_file_xref_router(Arc::clone(&service));
    let (old_port, old_server) = start_router(old_app).await;
    let (status, _, body) =
        http_raw(old_port, "GET", &history_url(&fx.gen_a, TARGET, Some(2))).await;
    assert_eq!(status, 404, "{}", String::from_utf8_lossy(&body));
    let (status, _, _) = http_raw(port, "GET", "/api/v1/health").await;
    assert_eq!(status, 404);
    stop_router(old_server).await;

    // Pinned A first page (default is A), page_size 2.
    let (status, headers, page1, _) =
        http_json(port, "GET", &history_url(&fx.gen_a, TARGET, Some(2))).await;
    assert_eq!(status, 200, "{page1}");
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json")
    );
    let token1 = assert_history_page(&page1, &fx.gen_a, &fx.commit_a, &expected_a[0..2], 2, true)
        .expect("A first page has next token");
    assert_eq!(service.history_stats().active_sessions, 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    assert!(matches!(
        service.pin_generation(&fx.gen_c),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::CapacityExceeded { .. }
        ))
    ));

    // Switch default A->B: new unpinned file/xref see B, new B history uses
    // pinned B; explicit C cannot cold-load/select. The active A session keeps
    // the now non-default resident A referenced so it cannot be released.
    drop(service.switch_default(&fx.gen_a, &fx.gen_b).unwrap());
    assert!(matches!(
        service.release_resident(&fx.gen_a),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::PoolStillReferenced { .. }
        ))
    ));
    assert_file_lines(
        port,
        &format!("/api/v1/file?path={}", query_encode(TARGET)),
        &fx.expected_lines(&fx.commit_b),
    )
    .await;
    let raw_b = git_blob(&fx.repo, &fx.commit_b, TARGET);
    let (line_b, char_b) = shared_name_span(&raw_b);
    assert_xref_generation(
        port,
        &format!(
            "/api/v1/xref?path={}&line={}&character={}",
            query_encode(TARGET),
            line_b,
            char_b + 1
        ),
        &fx.gen_b,
        &fx.commit_b,
        &fx.repo,
    )
    .await;
    let (status, _, b_page, _) =
        http_json(port, "GET", &history_url(&fx.gen_b, TARGET, Some(6))).await;
    assert_eq!(status, 200, "{b_page}");
    assert_history_page(&b_page, &fx.gen_b, &fx.commit_b, &expected_b, 6, false);
    assert_eq!(
        service.history_stats().active_sessions,
        1,
        "terminal B page creates no second session"
    );
    assert_error(
        port,
        &history_url(&fx.gen_c, TARGET, Some(2)),
        409,
        "snapshot_mismatch",
    )
    .await;

    // Rollback B->A: new unpinned file sees A; explicit pin B still sees B.
    drop(service.switch_default(&fx.gen_b, &fx.gen_a).unwrap());
    assert_file_lines(
        port,
        &format!("/api/v1/file?path={}", query_encode(TARGET)),
        &fx.expected_lines(&fx.commit_a),
    )
    .await;
    assert_file_lines(
        port,
        &format!(
            "/api/v1/file?path={}&snapshot_id={}",
            query_encode(TARGET),
            fx.gen_b
        ),
        &fx.expected_lines(&fx.commit_b),
    )
    .await;

    // Create a real future commit D (and dirty worktree again) after the A
    // token was issued; the token continues raw A Git history untouched.
    write(
        &fx.repo,
        TARGET,
        "// future D\nint shared_name(void) { return 444; }\n",
    );
    write(
        &fx.repo,
        "src/future_d.c",
        "int future_d(void) { return 4; }\n",
    );
    let commit_d = commit_all(&fx.repo, "future D");
    write(
        &fx.repo,
        TARGET,
        "// dirty after D\nint dirty_shared_name(void) { return 999; }\n",
    );
    write(
        &fx.repo,
        "src/untracked_future.c",
        "int untracked_future(void) { return 777; }\n",
    );
    assert!(!expected_a.contains(&commit_d));
    assert_ne!(git(&fx.repo, &["rev-parse", "HEAD"]), fx.commit_c);
    drop(service.switch_default(&fx.gen_a, &fx.gen_b).unwrap());
    let (status, _, page2, _) = http_json(port, "GET", &token_url(&token1)).await;
    assert_eq!(status, 200, "{page2}");
    let token2 = assert_history_page(&page2, &fx.gen_a, &fx.commit_a, &expected_a[2..4], 2, true)
        .expect("A second page has next token");
    assert_ne!(token1, token2);
    assert!(token2.contains(":2:"));
    let (status, _, page3, _) = http_json(port, "GET", &token_url(&token2)).await;
    assert_eq!(status, 200, "{page3}");
    assert_history_page(&page3, &fx.gen_a, &fx.commit_a, &expected_a[4..5], 2, false);
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    wait_admission_idle(&service).await;
    release_resident_settled(
        &service,
        &fx.gen_a,
        "A release after terminal history drain",
    )
    .await;
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    drop(service.pin_generation(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    let (status, _, c_page, _) =
        http_json(port, "GET", &history_url(&fx.gen_c, TARGET, Some(7))).await;
    assert_eq!(status, 200, "{c_page}");
    assert_history_page(&c_page, &fx.gen_c, &fx.commit_c, &expected_c, 7, false);
    fx.assert_index_unchanged();
    stop_router(server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_history_query_errors_tokens_head_and_no_admission() {
    let fx = Fixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 4, Duration::from_secs(2), history_options_defaults()),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    let (port, server) = start_history_http(Arc::clone(&service)).await;

    let stats_before = service.admission_stats();
    // Query shape validation before admission/Git.
    for (target, status, code) in [
        (
            format!("{HISTORY_ROUTE}?path={}", query_encode(TARGET)),
            400,
            "bad_request",
        ),
        (
            format!("{HISTORY_ROUTE}?snapshot_id=&path={}", query_encode(TARGET)),
            400,
            "bad_request",
        ),
        (
            format!(
                "{HISTORY_ROUTE}?snapshot_id=+++&path={}",
                query_encode(TARGET)
            ),
            400,
            "bad_request",
        ),
        (
            format!("{HISTORY_ROUTE}?snapshot_id={}", query_encode(&fx.gen_a)),
            400,
            "bad_request",
        ),
        (
            format!(
                "{HISTORY_ROUTE}?snapshot_id={}&path=",
                query_encode(&fx.gen_a)
            ),
            400,
            "bad_request",
        ),
        (history_url(&fx.gen_a, TARGET, Some(0)), 400, "bad_request"),
        (history_url(&fx.gen_a, TARGET, Some(9)), 400, "bad_request"),
        (
            format!(
                "{}?snapshot_id={}&path={}&page_size=abc",
                HISTORY_ROUTE,
                query_encode(&fx.gen_a),
                query_encode(TARGET)
            ),
            400,
            "bad_request",
        ),
        (
            format!(
                "{}?snapshot_id={}&path={}&extra=1",
                HISTORY_ROUTE,
                query_encode(&fx.gen_a),
                query_encode(TARGET)
            ),
            400,
            "bad_request",
        ),
        (
            format!(
                "{}?snapshot_id={}&snapshot_id={}&path={}",
                HISTORY_ROUTE,
                query_encode(&fx.gen_a),
                query_encode(&fx.gen_a),
                query_encode(TARGET)
            ),
            400,
            "bad_request",
        ),
        (
            format!(
                "{}?snapshot_id={}&path=%ZZ",
                HISTORY_ROUTE,
                query_encode(&fx.gen_a)
            ),
            400,
            "bad_request",
        ),
        (
            format!(
                "{}?page_token=abc&snapshot_id={}&path={}",
                HISTORY_ROUTE,
                query_encode(&fx.gen_a),
                query_encode(TARGET)
            ),
            400,
            "bad_request",
        ),
        (
            format!("{}?page_token=", HISTORY_ROUTE),
            400,
            "invalid_page_token",
        ),
        (
            format!("{HISTORY_ROUTE}?page_token=not-a-token"),
            400,
            "invalid_page_token",
        ),
        (
            format!("{HISTORY_ROUTE}?page_token=fhp1:abcd:1:{}", "a".repeat(64)),
            400,
            "invalid_page_token",
        ),
        (
            format!(
                "{HISTORY_ROUTE}?page_token=dhp1:{}:1:{}",
                "a".repeat(32),
                "b".repeat(64)
            ),
            409,
            "file_history_page_mismatch",
        ),
    ] {
        assert_error(port, &target, status, code).await;
    }
    assert_eq!(service.admission_stats(), stats_before);
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);

    // Wrong/nonresident pins fail typed before admission; no C cold load.
    for target in [
        history_url("wrong", TARGET, Some(2)),
        history_url(&fx.gen_c, TARGET, Some(2)),
        history_url(&format!(" {} ", fx.gen_a), TARGET, Some(2)),
    ] {
        assert_error(port, &target, 409, "snapshot_mismatch").await;
    }
    assert_eq!(service.admission_stats(), stats_before);
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_a.as_str())
    );

    // Valid token tamper/sequence/route rejection before admission.
    let (status, _, page1, _) =
        http_json(port, "GET", &history_url(&fx.gen_a, TARGET, Some(2))).await;
    assert_eq!(status, 200, "{page1}");
    let token = assert_history_page(
        &page1,
        &fx.gen_a,
        &fx.commit_a,
        &fx.history_ids(&fx.commit_a)[0..2],
        2,
        true,
    )
    .unwrap();
    let stats_after_open = service.admission_stats();
    assert!(stats_after_open.executions_started_total > stats_before.executions_started_total);
    let parts: Vec<String> = token.split(':').map(str::to_string).collect();
    let mut tampered_mac = parts.clone();
    let last = tampered_mac[3].pop().unwrap();
    tampered_mac[3].push(if last == 'a' { 'b' } else { 'a' });
    let bad_mac = tampered_mac.join(":");
    let bad_mac_error = assert_error(
        port,
        &token_url(&bad_mac),
        409,
        "file_history_page_mismatch",
    )
    .await;
    let mut bad_seq = parts.clone();
    bad_seq[2] = "2".to_string();
    assert_error(
        port,
        &token_url(&bad_seq.join(":")),
        409,
        "file_history_page_mismatch",
    )
    .await;
    let mut bad_sid = parts.clone();
    let sid_replacement = if bad_sid[1].starts_with("00") {
        "11"
    } else {
        "00"
    };
    bad_sid[1] = format!("{sid_replacement}{}", &bad_sid[1][2..]);
    let bad_sid_error = assert_error(
        port,
        &token_url(&bad_sid.join(":")),
        410,
        "file_history_page_unavailable",
    )
    .await;
    assert!(!bad_sid_error.to_string().contains(&token));
    assert_eq!(service.admission_stats(), stats_after_open);

    // HEAD 405 + Allow: GET zero side effects; token remains unconsumed.
    let (status, headers, body) = http_raw(port, "HEAD", &token_url(&token)).await;
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let (status, headers, body) =
        http_raw(port, "HEAD", &history_url(&fx.gen_a, TARGET, Some(2))).await;
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    assert_eq!(service.admission_stats(), stats_after_open);
    assert_eq!(service.history_stats().active_sessions, 1);
    let (status, _, page2, _) = http_json(port, "GET", &token_url(&token)).await;
    assert_eq!(status, 200, "{page2}");
    assert_history_page(
        &page2,
        &fx.gen_a,
        &fx.commit_a,
        &fx.history_ids(&fx.commit_a)[2..4],
        2,
        true,
    );
    // Other methods rejected without consuming the next token.
    let token2 = page2["next_page_token"].as_str().unwrap().to_string();
    let stats_before_methods = service.admission_stats();
    for method in ["POST", "PUT", "DELETE", "PATCH"] {
        let (status, _, body) = http_raw(port, method, &token_url(&token2)).await;
        assert_eq!(status, 405, "{method}");
        assert!(body.is_empty());
    }
    assert_eq!(service.admission_stats(), stats_before_methods);

    // Cross-route tokens (default #84 store vs retained #194 store) are typed
    // 410 unavailable without admission; each route's own token remains valid.
    let default_pool =
        xref_index::search::SearcherPool::open_generation(&fx.index, &fx.gen_a, 1).unwrap();
    let default_app = xref_server::router_with_workers_and_file_history_pages(
        default_pool,
        None,
        1,
        Vec::new(),
        Some(fx.repo.clone()),
        Some(history_options_defaults()),
    );
    let (default_port, default_server) = start_router(default_app).await;
    let (status, _, default_page, _) = http_json(
        default_port,
        "GET",
        &history_url(&fx.gen_a, TARGET, Some(2)),
    )
    .await;
    assert_eq!(status, 200, "{default_page}");
    let default_token = default_page["next_page_token"]
        .as_str()
        .unwrap()
        .to_string();
    let stats_before_cross = service.admission_stats();
    assert_error(
        port,
        &token_url(&default_token),
        410,
        "file_history_page_unavailable",
    )
    .await;
    assert_error(
        default_port,
        &token_url(&token2),
        410,
        "file_history_page_unavailable",
    )
    .await;
    assert_eq!(service.admission_stats(), stats_before_cross);
    stop_router(default_server).await;

    let (status, _, page3, _) = http_json(port, "GET", &token_url(&token2)).await;
    assert_eq!(status, 200, "{page3}");
    assert_history_page(
        &page3,
        &fx.gen_a,
        &fx.commit_a,
        &fx.history_ids(&fx.commit_a)[4..5],
        2,
        false,
    );
    // No local root/source path or raw token leaked in error responses.
    for forbidden in [
        fx.repo.to_string_lossy().as_ref(),
        fx.index.to_string_lossy().as_ref(),
    ] {
        assert!(!bad_mac_error.to_string().contains(forbidden));
    }
    assert!(!bad_mac_error.to_string().contains(&token));
    assert!(!bad_mac_error.to_string().contains(&bad_mac));
    fx.assert_index_unchanged();
    stop_router(server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_history_replay_conflict_expiry_capacity_and_restart() {
    let fx = Fixture::new();
    let expected_a = fx.history_ids(&fx.commit_a);
    let clock = Arc::new(AtomicU64::new(0));
    let clock_options = Arc::clone(&clock);
    let now_ms: Arc<dyn Fn() -> u64 + Send + Sync> =
        Arc::new(move || clock_options.load(Ordering::SeqCst));
    let limits = FileHistoryPagesOptions {
        max_active_sessions: 1,
        idle_timeout_ms: 100,
        max_lifetime_ms: 1000,
        page_size_default: 1,
        page_size_max: 4,
        max_commits_scanned: 123,
        max_output_bytes: 123_456,
        now_ms: Some(now_ms),
    };
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2), limits),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) = start_history_http(Arc::clone(&service)).await;

    // Default page size, scoped scan/output limits, capacity rejection.
    let (status, _, page1, _) = http_json(port, "GET", &history_url(&fx.gen_a, TARGET, None)).await;
    assert_eq!(status, 200, "{page1}");
    assert_eq!(page1["page_size"], 1);
    assert_eq!(page1["max_commits_scanned"], 123);
    assert_eq!(page1["max_output_bytes"], 123_456);
    let token1 = page1["next_page_token"].as_str().unwrap().to_string();
    assert_eq!(service.history_stats().active_sessions, 1);
    let stats_before_capacity = service.admission_stats();
    assert_error(
        port,
        &history_url(&fx.gen_a, TARGET, Some(1)),
        429,
        "file_history_pages_capacity_reached",
    )
    .await;
    assert_eq!(service.admission_stats(), stats_before_capacity);
    assert_error(
        port,
        &history_url(&fx.gen_a, TARGET, Some(5)),
        400,
        "bad_request",
    )
    .await;
    assert_eq!(service.admission_stats(), stats_before_capacity);

    // Page through the scan-capped session; replay old token is typed conflict.
    let (status, _, page2, _) = http_json(port, "GET", &token_url(&token1)).await;
    assert_eq!(status, 200, "{page2}");
    let token2 = page2["next_page_token"].as_str().unwrap().to_string();
    let stats_before_replay = service.admission_stats();
    assert_error(port, &token_url(&token1), 409, "file_history_page_conflict").await;
    assert_eq!(service.admission_stats(), stats_before_replay);

    // Complete the session using page_size 1 continuations until terminal.
    let mut collected = parse_entries(&page1);
    collected.extend(parse_entries(&page2));
    let mut next = Some(token2);
    let mut pages = 1usize;
    while let Some(token) = next {
        let (status, _, page, _) = http_json(port, "GET", &token_url(&token)).await;
        assert_eq!(status, 200, "{page}");
        collected.extend(parse_entries(&page));
        next = page["next_page_token"].as_str().map(str::to_string);
        pages += 1;
        assert!(pages <= 10, "history pagination did not terminate");
    }
    assert_eq!(collected, expected_a);
    assert_eq!(service.history_stats().active_sessions, 0);
    // Replaying the last token after terminal is typed unavailable.
    assert_error(
        port,
        &token_url(&token1),
        410,
        "file_history_page_unavailable",
    )
    .await;

    // Idle expiry purges the session and rejects its token with 410; a fresh
    // first page recovers.
    let (status, _, idle_page, _) =
        http_json(port, "GET", &history_url(&fx.gen_a, TARGET, Some(1))).await;
    assert_eq!(status, 200, "{idle_page}");
    let idle_token = idle_page["next_page_token"].as_str().unwrap().to_string();
    assert_eq!(service.history_stats().active_sessions, 1);
    clock.store(100, Ordering::SeqCst);
    assert_error(
        port,
        &token_url(&idle_token),
        410,
        "file_history_page_unavailable",
    )
    .await;
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_error(
        port,
        &token_url(&idle_token),
        410,
        "file_history_page_unavailable",
    )
    .await;
    let (status, _, fresh1, _) =
        http_json(port, "GET", &history_url(&fx.gen_a, TARGET, Some(1))).await;
    assert_eq!(status, 200, "{fresh1}");
    let fresh_token = fresh1["next_page_token"].as_str().unwrap().to_string();
    assert_eq!(service.history_stats().active_sessions, 1);

    // Max lifetime expiry likewise purges and rejects.
    clock.store(1100, Ordering::SeqCst);
    assert_error(
        port,
        &token_url(&fresh_token),
        410,
        "file_history_page_unavailable",
    )
    .await;
    assert_eq!(service.history_stats().active_sessions, 0);
    let (status, _, fresh2, _) =
        http_json(port, "GET", &history_url(&fx.gen_a, TARGET, Some(4))).await;
    assert_eq!(status, 200, "{fresh2}");
    let fresh2_token = fresh2["next_page_token"].as_str().unwrap().to_string();
    let (status, _, fresh2_last, _) = http_json(port, "GET", &token_url(&fresh2_token)).await;
    assert_eq!(status, 200, "{fresh2_last}");
    assert_eq!(parse_entries(&fresh2).len(), 4);
    assert_eq!(parse_entries(&fresh2_last), expected_a[4..5]);
    assert_eq!(service.history_stats().active_sessions, 0);
    // After terminal/expiry/TTL cleanup the non-default A generation can be
    // released and its reader lease removed.
    drop(service.switch_default(&fx.gen_a, &fx.gen_b).unwrap());
    release_resident_settled(&service, &fx.gen_a, "A release after expiry cleanup").await;
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    stop_router(server).await;

    // Restart/new service instance: old token is typed unavailable and causes
    // zero admission on the new service; fresh tokens differ and recover.
    let service1 = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2), history_options_defaults()),
    )
    .unwrap();
    drop(service1.initialize_default(&fx.gen_a).unwrap());
    let (port1, server1) = start_history_http(Arc::clone(&service1)).await;
    let (status, _, old_page, _) =
        http_json(port1, "GET", &history_url(&fx.gen_a, TARGET, Some(2))).await;
    assert_eq!(status, 200, "{old_page}");
    let old_token = old_page["next_page_token"].as_str().unwrap().to_string();
    let service2 = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2), history_options_defaults()),
    )
    .unwrap();
    drop(service2.initialize_default(&fx.gen_a).unwrap());
    let (port2, server2) = start_history_http(Arc::clone(&service2)).await;
    let stats2_before = service2.admission_stats();
    assert_error(
        port2,
        &token_url(&old_token),
        410,
        "file_history_page_unavailable",
    )
    .await;
    assert_eq!(service2.admission_stats(), stats2_before);
    let (status, _, new_page, _) =
        http_json(port2, "GET", &history_url(&fx.gen_a, TARGET, Some(2))).await;
    assert_eq!(status, 200, "{new_page}");
    let new_token = new_page["next_page_token"].as_str().unwrap().to_string();
    assert_ne!(old_token, new_token);
    // Cross-service token rejection both ways; original service unchanged.
    assert_error(
        port1,
        &token_url(&new_token),
        410,
        "file_history_page_unavailable",
    )
    .await;
    let (status, _, old_next, _) = http_json(port1, "GET", &token_url(&old_token)).await;
    assert_eq!(status, 200, "{old_next}");
    assert_eq!(parse_entries(&old_next), expected_a[2..4]);
    stop_router(server1).await;
    stop_router(server2).await;

    // Concurrent same token: exactly one 200 and one typed 409 conflict; no
    // double advance and continuation sequence remains complete/correct.
    let service3 = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2), history_options_defaults()),
    )
    .unwrap();
    drop(service3.initialize_default(&fx.gen_a).unwrap());
    let (port3, server3) = start_history_http(Arc::clone(&service3)).await;
    let (status, _, c_page1, _) =
        http_json(port3, "GET", &history_url(&fx.gen_a, TARGET, Some(1))).await;
    assert_eq!(status, 200, "{c_page1}");
    let c_token1 = c_page1["next_page_token"].as_str().unwrap().to_string();
    let concurrent_target = token_url(&c_token1);
    let (first, second) = tokio::join!(
        http_json(port3, "GET", &concurrent_target),
        http_json(port3, "GET", &concurrent_target)
    );
    let (winner, loser) = if first.0 == 200 {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(winner.0, 200, "winner: {winner:?}; loser: {loser:?}");
    assert_eq!(loser.0, 409, "loser: {loser:?}");
    assert_error_envelope(loser.0, &loser.2, 409, "file_history_page_conflict");
    let mut collected = parse_entries(&c_page1);
    collected.extend(parse_entries(&winner.2));
    let mut next = winner.2["next_page_token"].as_str().map(str::to_string);
    while let Some(token) = next {
        let (status, _, page, _) = http_json(port3, "GET", &token_url(&token)).await;
        assert_eq!(status, 200, "{page}");
        collected.extend(parse_entries(&page));
        next = page["next_page_token"].as_str().map(str::to_string);
    }
    assert_eq!(collected, expected_a);
    assert_eq!(service3.history_stats().active_sessions, 0);
    fx.assert_index_unchanged();
    stop_router(server3).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_history_admission_cancel_gate_hold_and_queue_timeout() {
    let fx = Fixture::new();
    let expected_a = fx.history_ids(&fx.commit_a);
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(
            1,
            1,
            Duration::from_millis(150),
            FileHistoryPagesOptions {
                max_active_sessions: 4,
                page_size_default: 1,
                page_size_max: 4,
                ..Default::default()
            },
        ),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    let app = retained_file_xref_history_router(Arc::clone(&service));
    let (port, server) = start_router(app.clone()).await;

    // Queue timeout (real TCP) returns typed busy with zero leaked pending
    // reservation/session; recovery works after holder release.
    let (holder, release_holder) = start_blocking_holder(&service).await;
    let timeout_result = tokio::time::timeout(
        Duration::from_secs(5),
        http_json(port, "GET", &history_url(&fx.gen_a, TARGET, Some(1))),
    )
    .await
    .expect("queue timeout response must arrive");
    assert_error_envelope(timeout_result.0, &timeout_result.2, 503, "busy");
    assert!(timeout_result
        .1
        .iter()
        .any(|(k, v)| k == "retry-after" && v == "1"));
    assert_eq!(service.history_stats().pending_initial, 0);
    assert_eq!(service.history_stats().active_sessions, 0);
    assert!(service.admission_stats().queue_timeouts_total >= 1);

    // Deterministic cancelled initial page while queued on admission: poll the
    // request future once (pending at semaphore), drop it, then release holder
    // and verify no pending reservation/session/admission execution leaked.
    let mut cancelled_open = Box::pin(app.clone().oneshot(history_request(&history_url(
        &fx.gen_a,
        TARGET,
        Some(1),
    ))));
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    assert!(matches!(
        cancelled_open.as_mut().poll(&mut cx),
        Poll::Pending
    ));
    assert_eq!(service.history_stats().pending_initial, 1);
    let cancelled_before = service.admission_stats().queue_cancelled_total;
    drop(cancelled_open);
    assert_eq!(service.history_stats().pending_initial, 0);
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(
        service.admission_stats().queue_cancelled_total,
        cancelled_before + 1
    );
    release_holder.send(()).unwrap();
    let held = holder.await.unwrap();
    drop(held);
    wait_admission_idle(&service).await;

    // Queued initial request that stays queued while default/ownership is held
    // executes its captured pinned generation after release (deterministic
    // admission barrier, real TCP).
    let (holder, release_holder) = start_blocking_holder(&service).await;
    let open_target = history_url(&fx.gen_a, TARGET, Some(2));
    let open_task = tokio::spawn(async move { http_json(port, "GET", &open_target).await });
    wait_until(
        Duration::from_secs(5),
        || {
            service.history_stats().pending_initial == 1
                && service.admission_stats().waiting_now == 1
        },
        "queued initial history page",
    )
    .await;
    release_holder.send(()).unwrap();
    drop(holder.await.unwrap());
    let (status, _, page1, _) = open_task.await.unwrap();
    assert_eq!(status, 200, "{page1}");
    let token1 = page1["next_page_token"].as_str().unwrap().to_string();
    assert_eq!(parse_entries(&page1), expected_a[0..2]);
    assert_eq!(service.history_stats().active_sessions, 1);

    // Cancelled queued continuation: token page is not consumed and remains
    // usable after recovery; zero admission execution for cancelled request.
    let (holder, release_holder) = start_blocking_holder(&service).await;
    let stats_before_cancel = service.admission_stats();
    let mut cancelled_continue =
        Box::pin(app.clone().oneshot(history_request(&token_url(&token1))));
    assert!(matches!(
        cancelled_continue.as_mut().poll(&mut cx),
        Poll::Pending
    ));
    assert_eq!(service.admission_stats().waiting_now, 1);
    drop(cancelled_continue);
    assert_eq!(service.admission_stats().waiting_now, 0);
    assert_eq!(
        service.admission_stats().queue_cancelled_total,
        stats_before_cancel.queue_cancelled_total + 1
    );
    assert_eq!(
        service.admission_stats().executions_started_total,
        stats_before_cancel.executions_started_total
    );
    release_holder.send(()).unwrap();
    drop(holder.await.unwrap());
    wait_admission_idle(&service).await;
    let (status, _, page2, _) = http_json(port, "GET", &token_url(&token1)).await;
    assert_eq!(status, 200, "{page2}");
    assert_eq!(parse_entries(&page2), expected_a[2..4]);

    // Connection cap: holding the single pooled connection makes the next
    // history request typed 503 busy with no session/lease leak; releasing the
    // checkout recovers.
    let probe = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let checkout = probe.acquire_checkout().unwrap();
    let (status, _, body, _) = http_json(
        port,
        "GET",
        &token_url(page2["next_page_token"].as_str().unwrap()),
    )
    .await;
    assert_error_envelope(status, &body, 503, "busy");
    drop(checkout);
    drop(probe);
    let (status, _, page3, _) = http_json(
        port,
        "GET",
        &token_url(page2["next_page_token"].as_str().unwrap()),
    )
    .await;
    assert_eq!(status, 200, "{page3}");
    assert_eq!(parse_entries(&page3), expected_a[4..5]);
    assert_eq!(service.history_stats().active_sessions, 0);
    stop_router(server).await;

    // Deterministic body gate Round 0: a continuation response is held after
    // its first frame (handler already consumed the page/advanced sequence);
    // a concurrent/replayed same-token request gets typed 409 conflict without
    // double advance, then the held response drains successfully.
    let concurrent_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2), history_options_defaults()),
    )
    .unwrap();
    drop(concurrent_service.initialize_default(&fx.gen_a).unwrap());
    drop(concurrent_service.pin_generation(&fx.gen_b).unwrap());
    let c_gate = BodyGate::new();
    let c_app = retained_file_xref_history_router(Arc::clone(&concurrent_service)).layer(
        axum::middleware::from_fn_with_state(c_gate.clone(), gate_history_response_first_frame),
    );
    let (c_port, c_server) = start_router(c_app).await;
    let mut c_stream =
        start_raw_history_request(c_port, &history_url(&fx.gen_a, TARGET, Some(2)), false).await;
    tokio::time::timeout(Duration::from_secs(10), c_gate.entered.notified())
        .await
        .expect("gated initial history page first frame");
    c_gate.resume.notify_one();
    let mut c_raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(15), c_stream.read_to_end(&mut c_raw))
        .await
        .expect("gated initial history page drain")
        .unwrap();
    let (status, _headers, c_body) = parse_http_response("GET", &c_raw);
    assert_eq!(status, 200);
    let c_page1: Value = serde_json::from_slice(&c_body).unwrap();
    let c_token1 = c_page1["next_page_token"].as_str().unwrap().to_string();
    let mut c_stream2 = start_raw_history_request(c_port, &token_url(&c_token1), false).await;
    tokio::time::timeout(Duration::from_secs(10), c_gate.entered.notified())
        .await
        .expect("gated continuation history page first frame");
    // The held continuation already advanced the sequence; the concurrent
    // same-token request on the ungated path is typed conflict with no page.
    let (status, _headers, repeated, _) = http_json(c_port, "GET", &token_url(&c_token1)).await;
    assert_error_envelope(status, &repeated, 409, "file_history_page_conflict");
    c_gate.resume.notify_one();
    let mut c_raw2 = Vec::new();
    tokio::time::timeout(Duration::from_secs(15), c_stream2.read_to_end(&mut c_raw2))
        .await
        .expect("gated continuation history page drain")
        .unwrap();
    let (status, _headers, c_body2) = parse_http_response("GET", &c_raw2);
    assert_eq!(status, 200);
    let c_page2: Value = serde_json::from_slice(&c_body2).unwrap();
    let c_token2 = assert_history_page(
        &c_page2,
        &fx.gen_a,
        &fx.commit_a,
        &expected_a[2..4],
        2,
        true,
    )
    .unwrap();
    let (status, _, c_page3, _) = http_json(c_port, "GET", &token_url(&c_token2)).await;
    assert_eq!(status, 200, "{c_page3}");
    assert_history_page(
        &c_page3,
        &fx.gen_a,
        &fx.commit_a,
        &expected_a[4..5],
        2,
        false,
    );
    assert_eq!(concurrent_service.history_stats().active_sessions, 0);
    drop(
        concurrent_service
            .switch_default(&fx.gen_a, &fx.gen_b)
            .unwrap(),
    );
    release_resident_settled(
        &concurrent_service,
        &fx.gen_a,
        "A release after gated concurrent token drain",
    )
    .await;
    drop(concurrent_service.pin_generation(&fx.gen_c).unwrap());
    stop_router(c_server).await;

    // Deterministic body gate Round 1: terminal page response body held keeps
    // A generation ownership after the session is already removed; drain
    // releases A so C can load.
    let gated_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2), history_options_defaults()),
    )
    .unwrap();
    drop(gated_service.initialize_default(&fx.gen_a).unwrap());
    drop(gated_service.pin_generation(&fx.gen_b).unwrap());
    let gate = BodyGate::new();
    let gated_app = retained_file_xref_history_router(Arc::clone(&gated_service)).layer(
        axum::middleware::from_fn_with_state(gate.clone(), gate_history_response_first_frame),
    );
    let (gated_port, gated_server) = start_router(gated_app).await;
    let mut stream =
        start_raw_history_request(gated_port, &history_url(&fx.gen_a, TARGET, Some(5)), false)
            .await;
    tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
        .await
        .expect("terminal history response must reach body gate");
    assert_eq!(gated_service.history_stats().active_sessions, 0);
    drop(gated_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap());
    assert!(matches!(
        gated_service.release_resident(&fx.gen_a),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::PoolStillReferenced { .. }
        ))
    ));
    gate.resume.notify_one();
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(15), stream.read_to_end(&mut raw))
        .await
        .expect("gated terminal history response drain")
        .unwrap();
    let (status, _headers, body) = parse_http_response("GET", &raw);
    assert_eq!(status, 200);
    let payload: Value = serde_json::from_slice(&body).unwrap();
    assert_history_page(&payload, &fx.gen_a, &fx.commit_a, &expected_a, 5, false);
    release_resident_settled(
        &gated_service,
        &fx.gen_a,
        "A release after gated terminal history body drain",
    )
    .await;
    drop(gated_service.pin_generation(&fx.gen_c).unwrap());
    stop_router(gated_server).await;

    // Deterministic body gate Round 2: real TCP zero-linger RST while the
    // terminal history response body is still gated releases last ownership.
    let rst_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2), history_options_defaults()),
    )
    .unwrap();
    drop(rst_service.initialize_default(&fx.gen_a).unwrap());
    drop(rst_service.pin_generation(&fx.gen_b).unwrap());
    let rst_gate = BodyGate::new();
    let rst_app = retained_file_xref_history_router(Arc::clone(&rst_service)).layer(
        axum::middleware::from_fn_with_state(rst_gate.clone(), gate_history_response_first_frame),
    );
    let (rst_port, rst_server) = start_router(rst_app).await;
    let rst_stream =
        start_raw_history_request(rst_port, &history_url(&fx.gen_a, TARGET, Some(5)), true).await;
    tokio::time::timeout(Duration::from_secs(10), rst_gate.entered.notified())
        .await
        .expect("RST terminal history response must reach body gate");
    assert_eq!(rst_service.history_stats().active_sessions, 0);
    drop(rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap());
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::PoolStillReferenced { .. }
        ))
    ));
    drop(rst_stream);
    release_resident_settled(
        &rst_service,
        &fx.gen_a,
        "A release after zero-linger client RST at terminal history body gate",
    )
    .await;
    drop(rst_service.pin_generation(&fx.gen_c).unwrap());
    fx.assert_index_unchanged();
    stop_router(rst_server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_history_delayed_old_token_request_conflicts_without_consuming_next_page() {
    let fx = Fixture::new();
    let expected_a = fx.history_ids(&fx.commit_a);
    let clock = GateClock::new();
    let clock_for_options = Arc::clone(&clock);
    let now_ms: Arc<dyn Fn() -> u64 + Send + Sync> = Arc::new(move || clock_for_options.now());
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(
            1,
            4,
            Duration::from_secs(2),
            FileHistoryPagesOptions {
                max_active_sessions: 4,
                page_size_default: 2,
                page_size_max: 8,
                now_ms: Some(now_ms),
                ..Default::default()
            },
        ),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    let server = DedicatedServer::start(retained_file_xref_history_router(Arc::clone(&service)));
    let port = server.port;

    // Non-terminal delayed old request: resolve validates old token seq 1, then
    // blocks at the second session lookup; a winner drains page 2 and advances
    // the sequence; old resumes -> 409 conflict, winner token still returns
    // terminal page without duplicate/skip and old adds zero admission. The
    // clock gate is bounded (`DEFAULT_GATE_TIMEOUT`) and runs through
    // block_in_place on the dedicated server runtime so the async scheduler and
    // test client can never stall indefinitely; failures/timeouts are recorded
    // and asserted below.
    let (status, _, page1, _) =
        http_json(port, "GET", &history_url(&fx.gen_a, TARGET, Some(2))).await;
    assert_eq!(status, 200, "{page1}");
    let token1 =
        assert_history_page(&page1, &fx.gen_a, &fx.commit_a, &expected_a[0..2], 2, true).unwrap();
    assert_eq!(service.history_stats().active_sessions, 1);
    let stats_before_old = service.admission_stats();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    clock.arm_after(2, entered_tx, release_rx);
    let old_target = token_url(&token1);
    let old_task = tokio::spawn(async move { http_json(port, "GET", &old_target).await });
    tokio::time::timeout(Duration::from_secs(10), entered_rx)
        .await
        .expect("old request must reach second lookup barrier")
        .unwrap();
    let (winner_status, _, winner_page2, _) = http_json(port, "GET", &token_url(&token1)).await;
    assert_eq!(winner_status, 200, "{winner_page2}");
    let token2 = assert_history_page(
        &winner_page2,
        &fx.gen_a,
        &fx.commit_a,
        &expected_a[2..4],
        2,
        true,
    )
    .unwrap();
    let stats_after_winner = service.admission_stats();
    assert_eq!(
        stats_after_winner.queue_entries_total,
        stats_before_old.queue_entries_total + 1
    );
    assert_eq!(
        stats_after_winner.executions_started_total,
        stats_before_old.executions_started_total + 1
    );
    release_tx.send(()).unwrap();
    let (old_status, _old_headers, old_body, _) = old_task.await.unwrap();
    assert_error_envelope(old_status, &old_body, 409, "file_history_page_conflict");
    assert_eq!(
        service.admission_stats().queue_entries_total,
        stats_after_winner.queue_entries_total
    );
    assert_eq!(
        service.admission_stats().queue_cancelled_total,
        stats_after_winner.queue_cancelled_total
    );
    assert_eq!(service.history_stats().active_sessions, 1);
    let (status, _, page3, _) = http_json(port, "GET", &token_url(&token2)).await;
    assert_eq!(status, 200, "{page3}");
    assert_history_page(&page3, &fx.gen_a, &fx.commit_a, &expected_a[4..5], 2, false);
    assert_eq!(service.history_stats().active_sessions, 0);
    let mut combined = parse_entries(&page1);
    combined.extend(parse_entries(&winner_page2));
    combined.extend(parse_entries(&page3));
    assert_eq!(combined, expected_a);
    assert_error(
        port,
        &token_url(&token1),
        410,
        "file_history_page_unavailable",
    )
    .await;

    // Terminal delayed old request: old validates terminal token seq 2 and
    // pauses at second lookup; winner consumes the terminal page and removes
    // the session; old resumes -> 410 unavailable with zero extra admission.
    let (status, _, fresh1, _) =
        http_json(port, "GET", &history_url(&fx.gen_a, TARGET, Some(2))).await;
    assert_eq!(status, 200, "{fresh1}");
    let fresh_token1 =
        assert_history_page(&fresh1, &fx.gen_a, &fx.commit_a, &expected_a[0..2], 2, true).unwrap();
    let (status, _, fresh2, _) = http_json(port, "GET", &token_url(&fresh_token1)).await;
    assert_eq!(status, 200, "{fresh2}");
    let fresh_token2 =
        assert_history_page(&fresh2, &fx.gen_a, &fx.commit_a, &expected_a[2..4], 2, true).unwrap();
    let stats_before_terminal = service.admission_stats();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    clock.arm_after(2, entered_tx, release_rx);
    let old_terminal_target = token_url(&fresh_token2);
    let old_terminal_task =
        tokio::spawn(async move { http_json(port, "GET", &old_terminal_target).await });
    tokio::time::timeout(Duration::from_secs(10), entered_rx)
        .await
        .expect("old terminal request must reach second lookup barrier")
        .unwrap();
    let (winner_status, _, winner_terminal, _) =
        http_json(port, "GET", &token_url(&fresh_token2)).await;
    assert_eq!(winner_status, 200, "{winner_terminal}");
    assert_history_page(
        &winner_terminal,
        &fx.gen_a,
        &fx.commit_a,
        &expected_a[4..5],
        2,
        false,
    );
    assert_eq!(service.history_stats().active_sessions, 0);
    let stats_after_terminal = service.admission_stats();
    assert_eq!(
        stats_after_terminal.queue_entries_total,
        stats_before_terminal.queue_entries_total + 1
    );
    release_tx.send(()).unwrap();
    let (old_status, _old_headers, old_body, _) = old_terminal_task.await.unwrap();
    assert_error_envelope(old_status, &old_body, 410, "file_history_page_unavailable");
    assert_eq!(
        service.admission_stats().queue_entries_total,
        stats_after_terminal.queue_entries_total
    );
    assert_eq!(service.history_stats().active_sessions, 0);
    // Fresh recovery still yields the raw A sequence.
    let (status, _, recovered, _) =
        http_json(port, "GET", &history_url(&fx.gen_a, TARGET, Some(5))).await;
    assert_eq!(status, 200, "{recovered}");
    assert_history_page(&recovered, &fx.gen_a, &fx.commit_a, &expected_a, 5, false);
    let gate_errors = clock.take_errors();
    assert!(
        gate_errors.is_empty(),
        "unexpected gate errors: {gate_errors:?}"
    );
    fx.assert_index_unchanged();
    server.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_history_prepoll_body_drop_cleans_nonterminal_session_and_release_lease() {
    let fx = Fixture::new();
    let expected_a = fx.history_ids(&fx.commit_a);
    let expected_b = fx.history_ids(&fx.commit_b);
    let clock = Arc::new(AtomicU64::new(0));
    let clock_for_options = Arc::clone(&clock);
    let now_ms: Arc<dyn Fn() -> u64 + Send + Sync> =
        Arc::new(move || clock_for_options.load(Ordering::SeqCst));
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(
            1,
            4,
            Duration::from_secs(2),
            FileHistoryPagesOptions {
                max_active_sessions: 1,
                page_size_default: 1,
                page_size_max: 8,
                now_ms: Some(now_ms),
                ..Default::default()
            },
        ),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_b).unwrap());
    drop(service.pin_generation(&fx.gen_a).unwrap());
    let gate = PrePollGate::new();
    let app = retained_file_xref_history_router(Arc::clone(&service)).layer(
        axum::middleware::from_fn_with_state(gate.clone(), gate_history_before_first_body_poll),
    );
    let (port, server) = start_router(app).await;

    // Initial non-terminal page: handler returned Response but original body
    // was never polled. Client zero-linger RST drops the gated original body;
    // fail-closed guard removes the session, releases A and frees capacity.
    let initial_stream =
        start_raw_prepoll_request(port, &history_url(&fx.gen_a, TARGET, Some(1)), true).await;
    tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
        .await
        .expect("initial pre-poll gate entered");
    assert_eq!(service.history_stats().active_sessions, 1);
    assert!(matches!(
        service.release_resident(&fx.gen_a),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::PoolStillReferenced { .. }
        ))
    ));
    assert_error(
        port,
        &history_url(&fx.gen_b, TARGET, Some(8)),
        429,
        "file_history_pages_capacity_reached",
    )
    .await;
    drop(initial_stream);
    tokio::time::timeout(Duration::from_secs(10), gate.dropped.notified())
        .await
        .expect("initial original body drop signal");
    wait_until(
        Duration::from_secs(10),
        || service.history_stats().active_sessions == 0,
        "initial cancelled body cleanup",
    )
    .await;
    release_resident_settled(
        &service,
        &fx.gen_a,
        "A release after initial pre-poll body RST cleanup",
    )
    .await;
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    let (status, _, b_page, _) =
        http_json(port, "GET", &history_url(&fx.gen_b, TARGET, Some(8))).await;
    assert_eq!(status, 200, "{b_page}");
    assert_history_page(&b_page, &fx.gen_b, &fx.commit_b, &expected_b, 8, false);
    assert_eq!(service.history_stats().active_sessions, 0);

    // Continuation non-terminal page: obtain a valid token, gate before the
    // original continuation body is polled, RST; cleanup removes the session
    // and old token is unavailable, capacity/lease are freed and fresh
    // sessions are not affected.
    drop(service.pin_generation(&fx.gen_a).unwrap());
    let (status, _, opened, _) =
        http_json(port, "GET", &history_url(&fx.gen_a, TARGET, Some(1))).await;
    assert_eq!(status, 200, "{opened}");
    let token1 = opened["next_page_token"].as_str().unwrap().to_string();
    assert_eq!(service.history_stats().active_sessions, 1);
    let continuation_stream = start_raw_prepoll_request(port, &token_url(&token1), true).await;
    tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
        .await
        .expect("continuation pre-poll gate entered");
    assert_eq!(service.history_stats().active_sessions, 1);
    assert!(matches!(
        service.release_resident(&fx.gen_a),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::PoolStillReferenced { .. }
        ))
    ));
    assert_error(
        port,
        &history_url(&fx.gen_b, TARGET, Some(8)),
        429,
        "file_history_pages_capacity_reached",
    )
    .await;
    drop(continuation_stream);
    tokio::time::timeout(Duration::from_secs(10), gate.dropped.notified())
        .await
        .expect("continuation original body drop signal");
    wait_until(
        Duration::from_secs(10),
        || service.history_stats().active_sessions == 0,
        "continuation cancelled body cleanup",
    )
    .await;
    release_resident_settled(
        &service,
        &fx.gen_a,
        "A release after continuation pre-poll body RST cleanup",
    )
    .await;
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    assert_error(
        port,
        &token_url(&token1),
        410,
        "file_history_page_unavailable",
    )
    .await;
    let (status, _, b_page, _) =
        http_json(port, "GET", &history_url(&fx.gen_b, TARGET, Some(8))).await;
    assert_eq!(status, 200, "{b_page}");
    assert_history_page(&b_page, &fx.gen_b, &fx.commit_b, &expected_b, 8, false);

    // Positive controls: normal pre-poll gate resume + complete chunked drain
    // commits the initial session and continuation sequence; subsequent tokens
    // remain usable and session/lease survive until terminal.
    drop(service.pin_generation(&fx.gen_a).unwrap());
    let mut initial_stream =
        start_raw_prepoll_request(port, &history_url(&fx.gen_a, TARGET, Some(1)), false).await;
    tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
        .await
        .expect("normal initial pre-poll gate entered");
    assert_eq!(service.history_stats().active_sessions, 1);
    gate.resume.notify_one();
    let mut raw = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(15),
        initial_stream.read_to_end(&mut raw),
    )
    .await
    .expect("normal initial pre-poll drain")
    .unwrap();
    let (status, _headers, body) = parse_http_response("GET", &raw);
    assert_eq!(status, 200);
    let page1: Value = serde_json::from_slice(&body).unwrap();
    let token_a =
        assert_history_page(&page1, &fx.gen_a, &fx.commit_a, &expected_a[0..1], 1, true).unwrap();
    assert_eq!(service.history_stats().active_sessions, 1);
    assert!(matches!(
        service.release_resident(&fx.gen_a),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::PoolStillReferenced { .. }
        ))
    ));
    let mut continuation_stream =
        start_raw_prepoll_request(port, &token_url(&token_a), false).await;
    tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
        .await
        .expect("normal continuation pre-poll gate entered");
    gate.resume.notify_one();
    let mut raw2 = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(15),
        continuation_stream.read_to_end(&mut raw2),
    )
    .await
    .expect("normal continuation pre-poll drain")
    .unwrap();
    let (status, _headers, body2) = parse_http_response("GET", &raw2);
    assert_eq!(status, 200);
    let page2: Value = serde_json::from_slice(&body2).unwrap();
    let token_b =
        assert_history_page(&page2, &fx.gen_a, &fx.commit_a, &expected_a[1..2], 1, true).unwrap();
    assert_ne!(token_a, token_b);
    let (status, _, page3, _) = http_json(port, "GET", &token_url(&token_b)).await;
    assert_eq!(status, 200, "{page3}");
    assert_history_page(&page3, &fx.gen_a, &fx.commit_a, &expected_a[2..3], 1, true);
    // Finish the A sequence normally.
    let mut next = page3["next_page_token"].as_str().map(str::to_string);
    let mut collected = parse_entries(&page1);
    collected.extend(parse_entries(&page2));
    collected.extend(parse_entries(&page3));
    while let Some(token) = next {
        let (status, _, page, _) = http_json(port, "GET", &token_url(&token)).await;
        assert_eq!(status, 200, "{page}");
        collected.extend(parse_entries(&page));
        next = page["next_page_token"].as_str().map(str::to_string);
    }
    assert_eq!(collected, expected_a);
    assert_eq!(service.history_stats().active_sessions, 0);
    release_resident_settled(
        &service,
        &fx.gen_a,
        "A release after normal pre-poll terminal drain",
    )
    .await;
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);

    // Direct Router body-never-polled drop control: dropping the Response
    // without polling its body cleans the pending session and frees A/C.
    drop(service.pin_generation(&fx.gen_a).unwrap());
    let direct_app = retained_file_xref_history_router(Arc::clone(&service));
    let response = direct_app
        .oneshot(history_request(&history_url(&fx.gen_a, TARGET, Some(1))))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(service.history_stats().active_sessions, 1);
    assert!(matches!(
        service.release_resident(&fx.gen_a),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::PoolStillReferenced { .. }
        ))
    ));
    assert_error(
        port,
        &history_url(&fx.gen_b, TARGET, Some(8)),
        429,
        "file_history_pages_capacity_reached",
    )
    .await;
    drop(response);
    wait_until(
        Duration::from_secs(10),
        || service.history_stats().active_sessions == 0,
        "direct unpolled body drop cleanup",
    )
    .await;
    release_resident_settled(
        &service,
        &fx.gen_a,
        "A release after direct unpolled Response drop",
    )
    .await;
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    let (status, _, b_page, _) =
        http_json(port, "GET", &history_url(&fx.gen_b, TARGET, Some(8))).await;
    assert_eq!(status, 200, "{b_page}");
    assert_history_page(&b_page, &fx.gen_b, &fx.commit_b, &expected_b, 8, false);
    fx.assert_index_unchanged();
    stop_router(server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_history_bounded_release_helper_negative_control() {
    let fx = Fixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2), history_options_defaults()),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_b).unwrap());
    drop(service.pin_generation(&fx.gen_a).unwrap());
    assert_eq!(service.history_stats().active_sessions, 0);

    // active_sessions=0 does not mean the resident pool/lease has no Arc
    // holders: a deliberate PreparedRequest reference must make immediate
    // release fail and must exhaust the bounded helper while still held.
    let held = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    assert!(matches!(
        service.release_resident(&fx.gen_a),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::PoolStillReferenced { .. }
        ))
    ));
    let started = Instant::now();
    let error = await_release_resident(
        &service,
        &fx.gen_a,
        Duration::from_millis(150),
        "deliberately held A pool/lease reference",
    )
    .await
    .expect_err("bounded helper must fail while A is still referenced");
    assert!(error.contains("timed out waiting"), "{error}");
    assert!(
        started.elapsed() >= Duration::from_millis(100),
        "bounded helper returned too early: {error}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "bounded helper exceeded its bound: {error}"
    );
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    assert_eq!(service.history_stats().active_sessions, 0);

    // Releasing the deliberate reference lets the same helper succeed and
    // removes the reader lease (exact negative/positive control pair).
    drop(held);
    await_release_resident(
        &service,
        &fx.gen_a,
        Duration::from_secs(5),
        "after dropping held A pool/lease reference",
    )
    .await
    .unwrap();
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);

    // Ok(false) from an already-released nonresident generation fails fast,
    // never retrying until timeout.
    let started = Instant::now();
    let error = await_release_resident(
        &service,
        &fx.gen_a,
        Duration::from_secs(5),
        "already released generation",
    )
    .await
    .expect_err("Ok(false) must fail the bounded helper immediately");
    assert!(error.contains("Ok(false)"), "{error}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "Ok(false) was not rejected immediately: {error}"
    );
    fx.assert_index_unchanged();
}
