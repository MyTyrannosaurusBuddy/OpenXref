//! #244: opt-in retained fixed-generation GET /api/v1/directory/history/pages
//! HTTP adapter over real Git A/B/C fixtures, real TCP, deterministic gates and
//! #242 directory-history service sessions. No default serve/CLI/MCP/Web or
//! standalone #96 behavior is changed.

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
use axum::http::{Request, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

use xref_index::history::{
    open_directory_history_session_for_snapshot, DirectoryHistoryPage,
    DirectoryHistorySessionOptions,
};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::SearcherPool;
use xref_index::{PoolRegistryError, RetainedPoolRegistryOptions};
use xref_server::*;
use xref_server::{
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_router as new_dir_pages_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_router_with_deadline as new_dir_pages_router_with_deadline,
    router_with_workers_and_directory_history_pages, DirectoryHistoryPagesOptions,
    FileHistoryPagesOptions, RequestGenerationSelector, RetainedResponse, RetainedService,
    RetainedServiceError, RetainedServiceOptions,
};

const DIR_DIRECTORY_ROUTE: &str = "/api/v1/directory/history/pages";
const FILE_DIRECTORY_ROUTE: &str = "/api/v1/file/history/pages";

const TARGET: &str = "src/中文 空格+%2B目录";
const SIBLING: &str = "src/中文 空格+%2B目录_extra";
const TOP: &str = "topdir";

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

fn git_optional(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "retained-dir@example.com"]);
    git(root, &["config", "user.name", "Retained Directory Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    git(root, &["config", "core.precomposeunicode", "false"]);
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

fn build_generation(root: &Path, index: &Path) -> (String, serde_json::Value) {
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop, "test fixture expects a published generation");
    let generation = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let manifest: serde_json::Value = serde_json::from_slice(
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
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                if entry.file_name() == ".reader-leases" {
                    continue;
                }
                walk(root, &path, out);
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with("-wal") || name.ends_with("-shm") {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            out.insert(
                rel,
                blake3::hash(&fs::read(&path).unwrap()).to_hex().to_string(),
            );
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn oracle_tree_oid(repo: &Path, commit: &str, path: &str) -> Option<String> {
    let spec = format!("{commit}:{path}");
    let oid = git_optional(repo, &["rev-parse", "--verify", &spec])?;
    let kind = git_optional(repo, &["cat-file", "-t", &oid])?;
    (kind == "tree").then_some(oid)
}

fn oracle_first_parent_hits(repo: &Path, anchor: &str, path: &str) -> Vec<String> {
    let sequence = git(repo, &["rev-list", "--first-parent", anchor]);
    let commits: Vec<&str> = sequence
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let mut hits = Vec::new();
    for (index, commit) in commits.iter().enumerate() {
        let current = oracle_tree_oid(repo, commit, path);
        let first_parent = if index + 1 < commits.len() {
            oracle_tree_oid(repo, commits[index + 1], path)
        } else {
            None
        };
        if current != first_parent {
            hits.push((*commit).to_string());
        }
    }
    hits
}

fn library_pages(
    repo: &Path,
    manifest: &serde_json::Value,
    path: &str,
    page_size: usize,
    options: DirectoryHistorySessionOptions,
) -> Vec<DirectoryHistoryPage> {
    let mut session =
        open_directory_history_session_for_snapshot(repo, manifest, path, options).unwrap();
    let mut pages = Vec::new();
    loop {
        let page = session.next_page(page_size).unwrap();
        let has_next = page.has_next;
        pages.push(page);
        if !has_next {
            break;
        }
    }
    pages
}

struct DirectoryFixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    gen_c: String,
    _commit_a: String,
    manifest_a: serde_json::Value,
    manifest_b: serde_json::Value,
    _manifest_c: serde_json::Value,
    current_before: Vec<u8>,
    index_baseline: BTreeMap<String, String>,
    repo_baseline: BTreeMap<String, String>,
}

impl DirectoryFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        init_repo(&repo);
        write(&repo, &format!("{TARGET}/deep/one.txt"), "v0\n");
        write(&repo, &format!("{SIBLING}/noise.txt"), "n0\n");
        write(&repo, &format!("{TOP}/r.txt"), "r0\n");
        write(&repo, "other.txt", "o0\n");
        let _c0 = commit_all(&repo, "root add literal dirs and topdir");
        for prelude in 1..=3 {
            write(
                &repo,
                &format!("{TARGET}/deep/one.txt"),
                &format!("prelude {prelude}\n"),
            );
            let _ = commit_all(&repo, &format!("prelude edit {prelude}"));
        }
        write(&repo, &format!("{TARGET}/deep/one.txt"), "v1\n");
        write(&repo, "other.txt", "o1\n");
        let commit_a = commit_all(&repo, "A edit target and unrelated");
        let (gen_a, manifest_a) = build_generation(&repo, &index);
        assert_eq!(manifest_a["source_revision"]["commit"], commit_a.as_str());

        std::thread::sleep(Duration::from_millis(15));
        write(&repo, &format!("{SIBLING}/noise.txt"), "n1\n");
        let _c2 = commit_all(&repo, "edit sibling prefix only");
        let main_branch = git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
        git(&repo, &["checkout", "-q", "-b", "feature_target"]);
        write(&repo, &format!("{TARGET}/feature.txt"), "feature\n");
        let _feature = commit_all(&repo, "side branch adds target file");
        git(&repo, &["checkout", "-q", &main_branch]);
        write(&repo, "other.txt", "o2\n");
        let _m0 = commit_all(&repo, "main edits other before merge");
        git(
            &repo,
            &[
                "merge",
                "--no-ff",
                "-q",
                "feature_target",
                "-m",
                "merge target change",
            ],
        );
        write(&repo, &format!("{TOP}/r.txt"), "r1\n");
        let commit_b = commit_all(&repo, "B merge target plus root dir edit");
        let (gen_b, manifest_b) = build_generation(&repo, &index);
        assert_eq!(manifest_b["source_revision"]["commit"], commit_b.as_str());
        assert_ne!(gen_a, gen_b);

        std::thread::sleep(Duration::from_millis(15));
        git(&repo, &["rm", "-r", "-q", "--", TARGET]);
        let _deleted = commit_all(&repo, "delete target directory");
        write(&repo, &format!("{TARGET}/new.txt"), "new\n");
        let _recreated = commit_all(&repo, "recreate target directory");
        write(&repo, "other.txt", "o3\n");
        write(&repo, &format!("{TOP}/r.txt"), "r2\n");
        let commit_c = commit_all(&repo, "C recreate target and edit unrelated/root");
        let (gen_c, manifest_c) = build_generation(&repo, &index);
        assert_eq!(manifest_c["source_revision"]["commit"], commit_c.as_str());
        assert_ne!(gen_b, gen_c);

        // Live HEAD D after pinned C generation, then dirty/untracked content:
        // fixed generation sessions must never observe live HEAD/worktree.
        write(&repo, &format!("{TARGET}/live_d.txt"), "live D content\n");
        let live_head = commit_all(&repo, "D live HEAD after pinned C");
        assert_ne!(live_head, commit_c);
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), live_head);
        write(&repo, &format!("{TARGET}/dirty.txt"), "dirty\n");
        write(&repo, "untracked.txt", "untracked\n");
        assert_ne!(git(&repo, &["status", "--porcelain"]), "");

        let current_before = fs::read(index.join("CURRENT")).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&current_before).trim(),
            gen_c.as_str()
        );
        let index_baseline = fingerprint_tree(&index);
        let repo_baseline = fingerprint_tree(&repo);
        Self {
            _tmp: tmp,
            repo,
            index,
            gen_a,
            gen_b,
            gen_c,
            _commit_a: commit_a,
            manifest_a,
            manifest_b,
            _manifest_c: manifest_c,
            current_before,
            index_baseline,
            repo_baseline,
        }
    }

    fn assert_readonly_unchanged(&self) {
        assert_eq!(
            fs::read(self.index.join("CURRENT")).unwrap(),
            self.current_before
        );
        assert_eq!(fingerprint_tree(&self.index), self.index_baseline);
        assert_eq!(fingerprint_tree(&self.repo), self.repo_baseline);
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
        && request.uri().path() == DIR_DIRECTORY_ROUTE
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
        && request.uri().path() == DIR_DIRECTORY_ROUTE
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

fn old_constructor_apps_44(service: &Arc<RetainedService>) -> Vec<(&'static str, axum::Router)> {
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
        ("old_42", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_router(Arc::clone(service), "gen-old", "gen-new").unwrap()),
        ("old_43", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_router_with_deadline(Arc::clone(service), "gen-old", "gen-new", Duration::from_secs(5)).unwrap()),
    ]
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

fn dir_options_default() -> DirectoryHistoryPagesOptions {
    DirectoryHistoryPagesOptions {
        max_active_sessions: 4,
        page_size_default: 2,
        page_size_max: 4,
        max_commits_scanned: 256,
        max_output_bytes: 262_144,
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

fn initial_uri(snapshot_id: &str, path: &str, page_size: Option<usize>) -> String {
    let mut uri = format!(
        "{DIR_DIRECTORY_ROUTE}?snapshot_id={}&path={}",
        query_encode(snapshot_id),
        query_encode(path)
    );
    if let Some(page_size) = page_size {
        uri.push_str(&format!("&page_size={page_size}"));
    }
    uri
}

fn token_uri(token: &str) -> String {
    format!("{DIR_DIRECTORY_ROUTE}?page_token={}", query_encode(token))
}

fn expected_page_json(
    page: &DirectoryHistoryPage,
    snapshot_id: &str,
    next_page_token: Option<&str>,
) -> Value {
    json!({
        "snapshot_id": snapshot_id,
        "recorded_commit": page.recorded_commit,
        "path": page.path,
        "page_size": page.page_size,
        "max_commits_scanned": page.max_commits_scanned,
        "max_output_bytes": page.max_output_bytes,
        "entries": serde_json::to_value(&page.entries).unwrap(),
        "commits_scanned": page.commits_scanned,
        "output_bytes": page.output_bytes,
        "has_next": page.has_next,
        "range_exhausted": page.range_exhausted,
        "complete": page.complete,
        "truncated": page.truncated,
        "shallow": page.shallow,
        "renames_followed": page.renames_followed,
        "rename_boundary_note": page.rename_boundary_note,
        "incomplete_reasons": page
            .incomplete_reasons
            .iter()
            .map(|reason| reason.as_str())
            .collect::<Vec<_>>(),
        "next_page_token": next_page_token,
    })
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

async fn wait_directory_cleanup(service: &Arc<RetainedService>) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let admission = service.admission_stats();
        let directory = service.directory_history_stats();
        if admission.in_flight_now == 0
            && admission.executing_now == 0
            && admission.waiting_now == 0
            && admission.available_permits == service.max_concurrent_requests()
            && directory.active_sessions == 0
            && directory.pending_initial == 0
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "directory cleanup did not complete: admission={admission:?} directory={directory:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn release_when_unreferenced(service: &Arc<RetainedService>, generation: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match service.release_resident(generation) {
            Ok(released) => return released,
            Err(RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced {
                ..
            })) => {
                assert!(
                    Instant::now() < deadline,
                    "release still referenced: {generation}"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Err(error) => panic!("release_resident({generation}) failed: {error:?}"),
        }
    }
}

async fn wait_lease_count(index: &Path, generation: &str, expected: usize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if lease_count(index, generation) == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "lease count for {generation} did not reach {expected}: {}",
            lease_count(index, generation)
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn wait_no_reader_leases(index: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while index.join(".reader-leases").exists() {
        assert!(
            Instant::now() < deadline,
            "reader lease directory was not removed"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn collect_http_directory_pages(
    port: u16,
    snapshot_id: &str,
    path: &str,
    page_size: usize,
) -> (Vec<Value>, Vec<String>) {
    let mut pages = Vec::new();
    let mut tokens = Vec::new();
    let mut token: Option<String> = None;
    loop {
        let uri = token
            .as_deref()
            .map(token_uri)
            .unwrap_or_else(|| initial_uri(snapshot_id, path, Some(page_size)));
        let (status, _headers, body, _raw) = http_json(port, "GET", &uri).await;
        assert_eq!(status, 200, "{uri}: {body}");
        let next = body["next_page_token"].as_str().map(str::to_string);
        pages.push(body);
        token = next;
        if let Some(current) = token.as_ref() {
            assert!(current.starts_with("dhp1:"));
            assert!(!tokens.contains(current));
            tokens.push(current.clone());
        } else {
            break;
        }
        assert!(pages.len() < 64, "directory pagination did not terminate");
    }
    (pages, tokens)
}

fn strip_token(payload: &Value) -> Value {
    let mut copy = payload.clone();
    copy.as_object_mut().unwrap().remove("next_page_token");
    copy
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_directory_history_pages_real_git_oracle_parity_routes_pins_switch_and_readonly(
) {
    let fx = DirectoryFixture::new();
    let options = dir_options_default();
    let service = RetainedService::new_with_directory_history_options(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, 8, Duration::from_secs(2)),
        options.clone(),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_b).unwrap());
    drop(service.pin_generation(&fx.gen_a).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);

    // New constructor validates fixed pair syntax exactly like #240 and
    // old forty-four constructors keep directory/history/pages absent.
    let err = new_dir_pages_router(Arc::clone(&service), "bad/pin", &fx.gen_b).unwrap_err();
    match err {
        RetainedServiceError::Registry(PoolRegistryError::InvalidGeneration { reason, .. }) => {
            assert!(reason.contains("old_snapshot_id"), "{reason}")
        }
        other => panic!("unexpected constructor error: {other:?}"),
    }
    let err = new_dir_pages_router(Arc::clone(&service), &fx.gen_a, "..").unwrap_err();
    match err {
        RetainedServiceError::Registry(PoolRegistryError::InvalidGeneration { reason, .. }) => {
            assert!(reason.contains("new_snapshot_id"), "{reason}")
        }
        other => panic!("unexpected constructor error: {other:?}"),
    }
    let app = new_dir_pages_router(Arc::clone(&service), &fx.gen_a, &fx.gen_b).unwrap();
    let deadline_app = new_dir_pages_router_with_deadline(
        Arc::clone(&service),
        &fx.gen_a,
        &fx.gen_b,
        Duration::from_secs(3),
    )
    .unwrap();
    assert_ne!(
        oneshot_status(deadline_app, "GET", DIR_DIRECTORY_ROUTE).await,
        StatusCode::NOT_FOUND
    );
    let deadline_err = new_dir_pages_router_with_deadline(
        Arc::clone(&service),
        "",
        &fx.gen_b,
        Duration::from_secs(3),
    )
    .unwrap_err();
    match deadline_err {
        RetainedServiceError::Registry(PoolRegistryError::InvalidGeneration { reason, .. }) => {
            assert!(reason.contains("old_snapshot_id"), "{reason}")
        }
        other => panic!("unexpected deadline constructor error: {other:?}"),
    }
    let (port, server) = start_router(app.clone()).await;
    let new_paths = [
        "/api/v1/file",
        "/api/v1/xref",
        "/api/v1/file/diff",
        "/api/v1/file/history",
        "/api/v1/directory/history",
        "/api/v1/file/history/pages",
        DIR_DIRECTORY_ROUTE,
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
            "new 26-route set missing {path}"
        );
    }
    assert_eq!(
        oneshot_status(app.clone(), "GET", "/api/v1/not-mounted").await,
        StatusCode::NOT_FOUND
    );
    for (label, old_app) in old_constructor_apps_44(&service) {
        assert_eq!(
            oneshot_status(old_app, "GET", &initial_uri(&fx.gen_a, TARGET, Some(1))).await,
            StatusCode::NOT_FOUND,
            "old constructor {label} must keep directory/history/pages absent"
        );
    }

    // Standalone #96 route on a fixed A pool for exact field/budget parity.
    let standalone_pool = SearcherPool::open_generation(&fx.index, &fx.gen_a, 1).unwrap();
    let standalone_app = router_with_workers_and_directory_history_pages(
        standalone_pool,
        None,
        1,
        Vec::new(),
        Some(fx.repo.clone()),
        Some(options.clone()),
    );
    let (standalone_port, standalone_server) = start_router(standalone_app).await;

    // A pinned initial nonterminal page, B default/A pin, default switch, B
    // readability, resident cap, terminal cleanup and A release/C load.
    let expected_a_1 = library_pages(
        &fx.repo,
        &fx.manifest_a,
        TARGET,
        1,
        DirectoryHistorySessionOptions {
            max_commits_scanned: 256,
            max_output_bytes: 262_144,
        },
    );
    assert!(expected_a_1.len() > 2);
    assert!(expected_a_1[0].has_next);
    let expected_b_2 = library_pages(
        &fx.repo,
        &fx.manifest_b,
        TARGET,
        2,
        DirectoryHistorySessionOptions {
            max_commits_scanned: 256,
            max_output_bytes: 262_144,
        },
    );
    let expected_b_top = library_pages(
        &fx.repo,
        &fx.manifest_b,
        TOP,
        2,
        DirectoryHistorySessionOptions {
            max_commits_scanned: 256,
            max_output_bytes: 262_144,
        },
    );
    let expected_a_4 = library_pages(
        &fx.repo,
        &fx.manifest_a,
        TARGET,
        4,
        DirectoryHistorySessionOptions {
            max_commits_scanned: 256,
            max_output_bytes: 262_144,
        },
    );

    // B default/A pin: A page1 page_size=1 nonterminal, then continuation
    // across a default B->A->B switch and B file read.
    let (status, _headers, page1, _) =
        http_json(port, "GET", &initial_uri(&fx.gen_a, TARGET, Some(1))).await;
    assert_eq!(status, 200, "{page1}");
    assert_eq!(service.directory_history_stats().active_sessions, 1);
    assert_eq!(service.directory_history_stats().pending_initial, 0);
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    assert!(matches!(
        service.pin_generation(&fx.gen_c).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);

    // Exact #96 standalone parity for page1 (tokens independent by service).
    let (standalone_status, _h, standalone_page1, _) = http_json(
        standalone_port,
        "GET",
        &initial_uri(&fx.gen_a, TARGET, Some(1)),
    )
    .await;
    assert_eq!(standalone_status, 200, "{standalone_page1}");
    assert_eq!(strip_token(&page1), strip_token(&standalone_page1));
    let token1 = page1["next_page_token"].as_str().unwrap().to_string();
    assert_ne!(
        token1,
        standalone_page1["next_page_token"].as_str().unwrap()
    );
    assert_eq!(
        page1,
        expected_page_json(&expected_a_1[0], &fx.gen_a, Some(&token1))
    );

    drop(service.switch_default(&fx.gen_b, &fx.gen_a).unwrap());
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_a.as_str())
    );
    drop(service.switch_default(&fx.gen_a, &fx.gen_b).unwrap());
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_b.as_str())
    );
    let (status, _h, b_file, _) = http_json(port, "GET", "/api/v1/file?path=other.txt").await;
    assert_eq!(status, 200, "{b_file}");
    assert_eq!(b_file["snapshot_id"], fx.gen_b);

    let mut token = Some(token1.clone());
    let mut retained_pages = vec![page1.clone()];
    let mut standalone_pages = vec![standalone_page1.clone()];
    let mut page_index = 1usize;
    while let Some(current) = token {
        let (status, _h, body, _) = http_json(port, "GET", &token_uri(&current)).await;
        assert_eq!(status, 200, "{body}");
        let (sa_status, _h, sa_body, _) =
            http_json(standalone_port, "GET", &token_uri(&current)).await;
        // Different service secret means standalone rejects the retained token
        // (410 unavailable); #96 parity is checked by fresh standalone pages
        // below instead of cross-token replay.
        assert_eq!(sa_status, 410, "{sa_body}");
        assert_eq!(
            strip_token(&body),
            strip_token(&expected_page_json(
                &expected_a_1[page_index],
                &fx.gen_a,
                None
            ))
        );
        let next = body["next_page_token"].as_str().map(str::to_string);
        assert_eq!(next.is_some(), expected_a_1[page_index].has_next);
        retained_pages.push(body);
        token = next;
        page_index += 1;
    }
    assert_eq!(retained_pages.len(), expected_a_1.len());
    let a_commits: Vec<String> = retained_pages
        .iter()
        .flat_map(|page| page["entries"].as_array().unwrap().iter().cloned())
        .map(|entry| entry["commit"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        a_commits,
        oracle_first_parent_hits(
            &fx.repo,
            fx.manifest_a["source_revision"]["commit"].as_str().unwrap(),
            TARGET
        )
    );
    let _ = &mut standalone_pages;
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert_eq!(service.directory_history_stats().pending_initial, 0);

    // Fresh standalone #96 full sequence parity for A page_size=1 and B page_size=2.
    let standalone_a_pages = collect_http_directory_pages(standalone_port, &fx.gen_a, TARGET, 1)
        .await
        .0;
    assert_eq!(standalone_a_pages.len(), retained_pages.len());
    for (left, right) in standalone_a_pages.iter().zip(retained_pages.iter()) {
        assert_eq!(strip_token(left), strip_token(right));
    }
    stop_router(standalone_server).await;

    // B pages on retained service with #95 parity, plus TOP root-level dir.
    for (gen, manifest, path, page_size, expected) in [
        (&fx.gen_b, &fx.manifest_b, TARGET, 2, &expected_b_2),
        (&fx.gen_b, &fx.manifest_b, TOP, 2, &expected_b_top),
        (&fx.gen_a, &fx.manifest_a, TARGET, 4, &expected_a_4),
    ] {
        let (pages, _tokens) = collect_http_directory_pages(port, gen, path, page_size).await;
        assert_eq!(pages.len(), expected.len(), "{gen} {path} {page_size}");
        for (index, (actual, expected_page)) in pages.iter().zip(expected.iter()).enumerate() {
            let token = actual["next_page_token"].as_str();
            assert_eq!(
                actual,
                &expected_page_json(expected_page, gen, token),
                "parity page {index}"
            );
        }
        let commits: Vec<String> = pages
            .iter()
            .flat_map(|page| page["entries"].as_array().unwrap().iter().cloned())
            .map(|entry| entry["commit"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            commits,
            oracle_first_parent_hits(
                &fx.repo,
                manifest["source_revision"]["commit"].as_str().unwrap(),
                path
            )
        );
    }

    // A is non-default now (B default); terminal cleanup freed A so release
    // succeeds and C can load within resident cap.
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_b.as_str())
    );
    assert!(release_when_unreferenced(&service, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    let c_pin = service.pin_generation(&fx.gen_c).unwrap();
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    drop(c_pin);
    assert!(service.release_resident(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    stop_router(server).await;
    drop(app);
    drop(service);
    wait_lease_count(&fx.index, &fx.gen_b, 0).await;
    fx.assert_readonly_unchanged();
}

fn flip_last_hex(token: &str) -> String {
    let mut chars: Vec<char> = token.chars().collect();
    let last = chars.last_mut().unwrap();
    *last = if *last == 'a' { 'b' } else { 'a' };
    chars.into_iter().collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_directory_history_pages_strict_query_pins_head_tokens_cross_type_and_errors()
{
    let fx = DirectoryFixture::new();
    let options = dir_options_default();
    let service = RetainedService::new_with_directory_history_options(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, 8, Duration::from_secs(2)),
        options.clone(),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let app = new_dir_pages_router(Arc::clone(&service), &fx.gen_a, &fx.gen_b).unwrap();
    let (port, server) = start_router(app.clone()).await;
    let stats_before = service.admission_stats();
    let loads_before = service.registry_status().load_attempts_total;

    let invalid_queries = [
        format!("{DIR_DIRECTORY_ROUTE}?path={}", query_encode(TARGET)),
        format!(
            "{DIR_DIRECTORY_ROUTE}?snapshot_id=&path={}",
            query_encode(TARGET)
        ),
        format!(
            "{DIR_DIRECTORY_ROUTE}?snapshot_id=+++&path={}",
            query_encode(TARGET)
        ),
        format!(
            "{DIR_DIRECTORY_ROUTE}?snapshot_id={}",
            query_encode(&fx.gen_a)
        ),
        format!(
            "{DIR_DIRECTORY_ROUTE}?snapshot_id={}&path=",
            query_encode(&fx.gen_a)
        ),
        format!(
            "{DIR_DIRECTORY_ROUTE}?snapshot_id={}&path={}&page_size=",
            query_encode(&fx.gen_a),
            query_encode(TARGET)
        ),
        initial_uri(&fx.gen_a, TARGET, Some(0)),
        initial_uri(&fx.gen_a, TARGET, Some(5)),
        format!(
            "{DIR_DIRECTORY_ROUTE}?snapshot_id={}&path={}&page_size=abc",
            query_encode(&fx.gen_a),
            query_encode(TARGET)
        ),
        format!(
            "{DIR_DIRECTORY_ROUTE}?snapshot_id={}&path={}&extra=1",
            query_encode(&fx.gen_a),
            query_encode(TARGET)
        ),
        format!(
            "{DIR_DIRECTORY_ROUTE}?snapshot_id={}&snapshot_id={}&path={}",
            query_encode(&fx.gen_a),
            query_encode(&fx.gen_a),
            query_encode(TARGET)
        ),
        format!(
            "{DIR_DIRECTORY_ROUTE}?snapshot_id={}&path=%ZZ",
            query_encode(&fx.gen_a)
        ),
        format!(
            "{DIR_DIRECTORY_ROUTE}?page_token=abc&snapshot_id={}&path={}",
            query_encode(&fx.gen_a),
            query_encode(TARGET)
        ),
        format!(
            "{DIR_DIRECTORY_ROUTE}?snapshot_id={}&page_token=abc",
            query_encode(&fx.gen_a)
        ),
    ];
    for target in &invalid_queries {
        assert_error(port, target, 400, "bad_request").await;
    }
    for target in [
        format!("{DIR_DIRECTORY_ROUTE}?page_token="),
        format!("{DIR_DIRECTORY_ROUTE}?page_token=not-a-token"),
    ] {
        assert_error(port, &target, 400, "invalid_page_token").await;
    }
    assert_error(
        port,
        &format!(
            "{DIR_DIRECTORY_ROUTE}?page_token=fhp1:{}:1:{}",
            "a".repeat(32),
            "a".repeat(64)
        ),
        409,
        "directory_history_page_mismatch",
    )
    .await;
    assert_eq!(service.admission_stats(), stats_before);
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert_eq!(service.directory_history_stats().pending_initial, 0);
    assert_eq!(service.history_stats().active_sessions, 0);

    // Wrong/nonresident/padded pins fail typed before admission, no C load.
    for target in [
        initial_uri("wrong", TARGET, Some(2)),
        initial_uri(&fx.gen_c, TARGET, Some(2)),
        initial_uri(&format!(" {} ", fx.gen_a), TARGET, Some(2)),
    ] {
        assert_error(port, &target, 409, "snapshot_mismatch").await;
    }
    assert_eq!(service.admission_stats(), stats_before);
    assert_eq!(service.registry_status().load_attempts_total, loads_before);
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);

    // Invalid / missing literal paths map to existing typed errors and never
    // create a session; leading-zero page_size parses numerically.
    for (path, status, code) in [
        ("../escape", 400, "bad_request"),
        ("/etc", 400, "bad_request"),
        ("missing-dir", 404, "not_found"),
    ] {
        assert_error(port, &initial_uri(&fx.gen_a, path, Some(1)), status, code).await;
    }
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    let target = format!(
        "{DIR_DIRECTORY_ROUTE}?snapshot_id={}&path={}&page_size=0001",
        query_encode(&fx.gen_a),
        query_encode(TARGET)
    );
    let (status, _h, page1, _) = http_json(port, "GET", &target).await;
    assert_eq!(status, 200, "{page1}");
    assert_eq!(page1["page_size"], 1);
    let token1 = page1["next_page_token"].as_str().unwrap().to_string();
    assert!(token1.starts_with("dhp1:"));
    let stats_after_open = service.admission_stats();
    assert_eq!(service.directory_history_stats().active_sessions, 1);

    // HEAD first/continuation explicit 405 Allow: GET zero side effects;
    // other methods 405 and do not advance the session/token.
    for (method, uri) in [
        ("HEAD", initial_uri(&fx.gen_a, TARGET, Some(1))),
        ("HEAD", token_uri(&token1)),
    ] {
        let (status, headers, body) = http_raw(port, method, &uri).await;
        assert_eq!(status, 405, "{uri}");
        assert_eq!(header_value(&headers, "allow"), Some("GET"));
        assert!(body.is_empty());
    }
    for method in ["POST", "PUT", "DELETE", "PATCH"] {
        let (status, _headers, body) = http_raw(port, method, &token_uri(&token1)).await;
        assert_eq!(status, 405, "{method}");
        assert!(body.is_empty());
    }
    assert_eq!(service.admission_stats(), stats_after_open);
    assert_eq!(service.directory_history_stats().active_sessions, 1);

    // Token tamper/sequence/future/missing binding errors; no root/token leak.
    let parts: Vec<String> = token1.split(':').map(str::to_string).collect();
    assert_eq!(parts.len(), 4);
    let bad_mac = flip_last_hex(&token1);
    let bad_mac_error = assert_error(
        port,
        &token_uri(&bad_mac),
        409,
        "directory_history_page_mismatch",
    )
    .await;
    let mut future_seq = parts.clone();
    future_seq[2] = "2".to_string();
    assert_error(
        port,
        &token_uri(&future_seq.join(":")),
        409,
        "directory_history_page_mismatch",
    )
    .await;
    let mut bad_sid = parts.clone();
    bad_sid[1] = format!(
        "{}{}",
        if bad_sid[1].starts_with("00") {
            "11"
        } else {
            "00"
        },
        &bad_sid[1][2..]
    );
    let bad_sid_error = assert_error(
        port,
        &token_uri(&bad_sid.join(":")),
        410,
        "directory_history_page_unavailable",
    )
    .await;
    for forbidden in [
        fx.repo.to_string_lossy().as_ref(),
        fx.index.to_string_lossy().as_ref(),
        token1.as_str(),
        bad_mac.as_str(),
    ] {
        assert!(
            !bad_mac_error.to_string().contains(forbidden),
            "{bad_mac_error}"
        );
        assert!(
            !bad_sid_error.to_string().contains(forbidden),
            "{bad_sid_error}"
        );
    }
    assert_eq!(service.admission_stats(), stats_after_open);

    // Cross-type fhp1/dhp1 rejection both ways.
    let file_target = format!("{TARGET}/deep/one.txt");
    let file_initial = format!(
        "{FILE_DIRECTORY_ROUTE}?snapshot_id={}&path={}&page_size=1",
        query_encode(&fx.gen_a),
        query_encode(&file_target)
    );
    let (status, _h, file_page, _) = http_json(port, "GET", &file_initial).await;
    assert_eq!(status, 200, "{file_page}");
    let file_token = file_page["next_page_token"].as_str().unwrap().to_string();
    assert!(file_token.starts_with("fhp1:"));
    assert_error(
        port,
        &token_uri(&file_token),
        409,
        "directory_history_page_mismatch",
    )
    .await;
    let (status, _h, file_cross, _) = http_json(
        port,
        "GET",
        &format!(
            "{FILE_DIRECTORY_ROUTE}?page_token={}",
            query_encode(&token1)
        ),
    )
    .await;
    assert_eq!(status, 409, "{file_cross}");
    assert_error_envelope(status, &file_cross, 409, "file_history_page_mismatch");
    let mut file_next = Some(file_token);
    while let Some(current) = file_next {
        let (status, _h, body, _) = http_json(
            port,
            "GET",
            &format!(
                "{FILE_DIRECTORY_ROUTE}?page_token={}",
                query_encode(&current)
            ),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        file_next = body["next_page_token"].as_str().map(str::to_string);
    }

    // Standalone #96 token and another service instance token are 410
    // unavailable on retained service; retained token likewise 410 on #96.
    let standalone_pool = SearcherPool::open_generation(&fx.index, &fx.gen_a, 1).unwrap();
    let standalone_app = router_with_workers_and_directory_history_pages(
        standalone_pool,
        None,
        1,
        Vec::new(),
        Some(fx.repo.clone()),
        Some(options.clone()),
    );
    let (standalone_port, standalone_server) = start_router(standalone_app).await;
    let (status, _h, default_page, _) = http_json(
        standalone_port,
        "GET",
        &initial_uri(&fx.gen_a, TARGET, Some(1)),
    )
    .await;
    assert_eq!(status, 200, "{default_page}");
    let default_token = default_page["next_page_token"]
        .as_str()
        .unwrap()
        .to_string();
    assert_error(
        port,
        &token_uri(&default_token),
        410,
        "directory_history_page_unavailable",
    )
    .await;
    assert_error(
        standalone_port,
        &token_uri(&token1),
        410,
        "directory_history_page_unavailable",
    )
    .await;
    stop_router(standalone_server).await;

    let service2 = RetainedService::new_with_directory_history_options(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, 8, Duration::from_secs(2)),
        options.clone(),
    )
    .unwrap();
    drop(service2.initialize_default(&fx.gen_a).unwrap());
    drop(service2.pin_generation(&fx.gen_b).unwrap());
    let app2 = new_dir_pages_router(Arc::clone(&service2), &fx.gen_a, &fx.gen_b).unwrap();
    let (port2, server2) = start_router(app2).await;
    let stats2 = service2.admission_stats();
    assert_error(
        port2,
        &token_uri(&token1),
        410,
        "directory_history_page_unavailable",
    )
    .await;
    assert_eq!(service2.admission_stats(), stats2);
    stop_router(server2).await;
    drop(service2);

    // Successful continuation, replay conflict, terminal unavailable.
    let (status, _h, page2, _) = http_json(port, "GET", &token_uri(&token1)).await;
    assert_eq!(status, 200, "{page2}");
    let token2 = page2["next_page_token"].as_str().map(str::to_string);
    assert_error(
        port,
        &token_uri(&token1),
        409,
        "directory_history_page_conflict",
    )
    .await;
    let mut token = token2;
    let mut pages = 1usize;
    while let Some(current) = token {
        let (status, _h, body, _) = http_json(port, "GET", &token_uri(&current)).await;
        assert_eq!(status, 200, "{body}");
        token = body["next_page_token"].as_str().map(str::to_string);
        pages += 1;
        assert!(pages < 40);
    }
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert_error(
        port,
        &token_uri(&token1),
        410,
        "directory_history_page_unavailable",
    )
    .await;
    assert_eq!(service.history_stats().active_sessions, 0);
    stop_router(server).await;
    drop(app);
    drop(service);
    wait_lease_count(&fx.index, &fx.gen_a, 0).await;
    wait_lease_count(&fx.index, &fx.gen_b, 0).await;
    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_directory_history_pages_budgets_ttl_capacity_shallow_and_errors() {
    let fx = DirectoryFixture::new();
    let clock = Arc::new(AtomicU64::new(0));
    let clock_options = Arc::clone(&clock);
    let now_ms: Arc<dyn Fn() -> u64 + Send + Sync> =
        Arc::new(move || clock_options.load(Ordering::SeqCst));
    let options = DirectoryHistoryPagesOptions {
        max_active_sessions: 1,
        idle_timeout_ms: 100,
        max_lifetime_ms: 1000,
        page_size_default: 1,
        page_size_max: 4,
        max_commits_scanned: 2,
        max_output_bytes: 262_144,
        now_ms: Some(now_ms),
    };
    let service = RetainedService::new_with_directory_history_options(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, 8, Duration::from_secs(2)),
        options,
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let app = new_dir_pages_router(Arc::clone(&service), &fx.gen_a, &fx.gen_b).unwrap();
    let (port, server) = start_router(app.clone()).await;

    let expected = library_pages(
        &fx.repo,
        &fx.manifest_a,
        TARGET,
        1,
        DirectoryHistorySessionOptions {
            max_commits_scanned: 2,
            max_output_bytes: 262_144,
        },
    );
    assert!(expected.last().unwrap().truncated);
    assert!(expected
        .last()
        .unwrap()
        .incomplete_reasons
        .iter()
        .any(|reason| { reason.as_str() == "commit_scan_limit_reached" }));
    let (pages, _) = collect_http_directory_pages(port, &fx.gen_a, TARGET, 1).await;
    assert_eq!(pages.len(), expected.len());
    for (index, (actual, expected_page)) in pages.iter().zip(expected.iter()).enumerate() {
        let token = actual["next_page_token"].as_str();
        assert_eq!(actual["page_size"], 1);
        assert_eq!(actual["max_commits_scanned"], 2);
        assert_eq!(actual["max_output_bytes"], 262_144);
        assert_eq!(
            actual,
            &expected_page_json(expected_page, &fx.gen_a, token),
            "budget page {index}"
        );
    }
    assert_eq!(service.directory_history_stats().active_sessions, 0);

    // Capacity 1: active session blocks another first page with 429 and zero
    // admission; page_size errors are 400 before capacity.
    let (status, _h, page1, _) =
        http_json(port, "GET", &initial_uri(&fx.gen_a, TARGET, None)).await;
    assert_eq!(status, 200, "{page1}");
    assert_eq!(page1["page_size"], 1);
    let token1 = page1["next_page_token"].as_str().unwrap().to_string();
    assert_eq!(service.directory_history_stats().active_sessions, 1);
    let stats_before_capacity = service.admission_stats();
    assert_error(
        port,
        &initial_uri(&fx.gen_a, TARGET, Some(1)),
        429,
        "directory_history_pages_capacity_reached",
    )
    .await;
    assert_eq!(service.admission_stats(), stats_before_capacity);
    assert_error(
        port,
        &initial_uri(&fx.gen_a, TARGET, Some(5)),
        400,
        "bad_request",
    )
    .await;
    assert_eq!(service.admission_stats(), stats_before_capacity);

    // Replay after continuation conflict; terminal removes session and replay
    // is 410; TTL idle expiry and max lifetime expiry both purge and 410.
    let (status, _h, page2, _) = http_json(port, "GET", &token_uri(&token1)).await;
    assert_eq!(status, 200, "{page2}");
    let token2 = page2["next_page_token"].as_str().map(str::to_string);
    if token2.is_some() {
        assert_error(
            port,
            &token_uri(&token1),
            409,
            "directory_history_page_conflict",
        )
        .await;
    }
    let mut token = token2;
    while let Some(current) = token {
        let (status, _h, body, _) = http_json(port, "GET", &token_uri(&current)).await;
        assert_eq!(status, 200, "{body}");
        token = body["next_page_token"].as_str().map(str::to_string);
    }
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert_error(
        port,
        &token_uri(&token1),
        410,
        "directory_history_page_unavailable",
    )
    .await;

    let (status, _h, idle_page, _) =
        http_json(port, "GET", &initial_uri(&fx.gen_a, TARGET, Some(1))).await;
    assert_eq!(status, 200, "{idle_page}");
    let idle_token = idle_page["next_page_token"].as_str().unwrap().to_string();
    clock.store(100, Ordering::SeqCst);
    assert_error(
        port,
        &token_uri(&idle_token),
        410,
        "directory_history_page_unavailable",
    )
    .await;
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    let (status, _h, fresh_page, _) =
        http_json(port, "GET", &initial_uri(&fx.gen_a, TARGET, Some(1))).await;
    assert_eq!(status, 200, "{fresh_page}");
    let fresh_token = fresh_page["next_page_token"].as_str().unwrap().to_string();
    clock.store(1100, Ordering::SeqCst);
    assert_error(
        port,
        &token_uri(&fresh_token),
        410,
        "directory_history_page_unavailable",
    )
    .await;
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    drop(service.switch_default(&fx.gen_a, &fx.gen_b).unwrap());
    assert!(release_when_unreferenced(&service, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    drop(service.pin_generation(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    assert!(service.release_resident(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    stop_router(server).await;
    drop(app);
    drop(service);
    wait_lease_count(&fx.index, &fx.gen_a, 0).await;
    wait_lease_count(&fx.index, &fx.gen_b, 0).await;
    wait_no_reader_leases(&fx.index).await;

    // Real shallow repository shallow_repository partial pages and cleanup.
    let tmp = tempfile::tempdir().unwrap();
    let shallow_repo = tmp.path().join("shallow-repo");
    let shallow_index = tmp.path().join("shallow-index");
    init_repo(&shallow_repo);
    write(&shallow_repo, "src/area/a.txt", "v0\n");
    let _s1 = commit_all(&shallow_repo, "s1 root add area");
    write(&shallow_repo, "src/area/a.txt", "v1\n");
    let boundary = commit_all(&shallow_repo, "s2 boundary edit area");
    write(&shallow_repo, "other.txt", "other\n");
    let _s3 = commit_all(&shallow_repo, "s3 edit other");
    write(&shallow_repo, "src/area/a.txt", "v2\n");
    let _s4 = commit_all(&shallow_repo, "s4 head edit area");
    fs::write(
        shallow_repo.join(".git").join("shallow"),
        format!("{boundary}\n"),
    )
    .unwrap();
    let (shallow_gen, shallow_manifest) = build_generation(&shallow_repo, &shallow_index);
    let shallow_service = RetainedService::new_with_directory_history_options(
        &shallow_index,
        &shallow_repo,
        service_options(1, 1, 1, 2, Duration::from_secs(2)),
        DirectoryHistoryPagesOptions::default(),
    )
    .unwrap();
    drop(shallow_service.initialize_default(&shallow_gen).unwrap());
    let shallow_app =
        new_dir_pages_router(Arc::clone(&shallow_service), &shallow_gen, &shallow_gen).unwrap();
    let (shallow_port, shallow_server) = start_router(shallow_app.clone()).await;
    let expected_shallow = library_pages(
        &shallow_repo,
        &shallow_manifest,
        "src/area",
        1,
        DirectoryHistorySessionOptions::default(),
    );
    assert!(!expected_shallow.is_empty());
    for page in &expected_shallow {
        assert!(page.shallow);
        assert!(!page.complete);
        assert!(!page.truncated);
        assert_eq!(
            page.incomplete_reasons
                .iter()
                .map(|reason| reason.as_str())
                .collect::<Vec<_>>(),
            vec!["shallow_repository"]
        );
    }
    let (shallow_pages, _) =
        collect_http_directory_pages(shallow_port, &shallow_gen, "src/area", 1).await;
    assert_eq!(shallow_pages.len(), expected_shallow.len());
    for (actual, expected_page) in shallow_pages.iter().zip(expected_shallow.iter()) {
        let token = actual["next_page_token"].as_str();
        assert_eq!(
            actual,
            &expected_page_json(expected_page, &shallow_gen, token)
        );
    }
    let last_shallow = shallow_pages.last().unwrap();
    assert_eq!(last_shallow["shallow"], true);
    assert_eq!(last_shallow["complete"], false);
    assert_eq!(last_shallow["truncated"], false);
    assert_eq!(
        last_shallow["incomplete_reasons"],
        json!(["shallow_repository"])
    );
    assert_eq!(last_shallow["next_page_token"], Value::Null);
    assert_eq!(shallow_service.directory_history_stats().active_sessions, 0);
    stop_router(shallow_server).await;
    drop(shallow_app);
    drop(shallow_service);

    // Non-Git fixed root mapping preserves typed 409 and leaves no session.
    let wrong_root = tempfile::tempdir().unwrap();
    let bad_service = RetainedService::new_with_directory_history_options(
        &fx.index,
        wrong_root.path(),
        service_options(1, 1, 1, 2, Duration::from_secs(2)),
        DirectoryHistoryPagesOptions::default(),
    )
    .unwrap();
    drop(bad_service.initialize_default(&fx.gen_a).unwrap());
    let bad_app = new_dir_pages_router(Arc::clone(&bad_service), &fx.gen_a, &fx.gen_a).unwrap();
    let (bad_port, bad_server) = start_router(bad_app).await;
    assert_error(
        bad_port,
        &initial_uri(&fx.gen_a, TARGET, Some(1)),
        409,
        "history_repository_unavailable",
    )
    .await;
    assert_eq!(bad_service.directory_history_stats().active_sessions, 0);
    assert_eq!(bad_service.directory_history_stats().pending_initial, 0);
    stop_router(bad_server).await;
    drop(bad_service);
    fx.assert_readonly_unchanged();
}

fn directory_request(target: &str) -> Request<Body> {
    Request::builder()
        .method("GET")
        .uri(target)
        .body(Body::empty())
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_directory_history_pages_queue_timeout_queued_cancel_no_idle_and_delayed_tokens(
) {
    let fx = DirectoryFixture::new();
    let service = RetainedService::new_with_directory_history_options(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, 1, Duration::from_millis(150)),
        dir_options_default(),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let app = new_dir_pages_router(Arc::clone(&service), &fx.gen_a, &fx.gen_b).unwrap();
    let (port, server) = start_router(app.clone()).await;

    // Queue timeout -> 503 busy Retry-After: 1, zero pending/session leak.
    let (holder, release_holder) = start_blocking_holder(&service).await;
    let timeout_result = tokio::time::timeout(
        Duration::from_secs(5),
        http_json(port, "GET", &initial_uri(&fx.gen_a, TARGET, Some(1))),
    )
    .await
    .expect("queue timeout response");
    assert_eq!(timeout_result.0, 503, "{}", timeout_result.2);
    assert_error_envelope(timeout_result.0, &timeout_result.2, 503, "busy");
    assert_eq!(header_value(&timeout_result.1, "retry-after"), Some("1"));
    assert_eq!(service.directory_history_stats().pending_initial, 0);
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert!(service.admission_stats().queue_timeouts_total >= 1);

    // Deterministic queued initial cancellation: pending reservation dropped.
    let mut cancelled_open = Box::pin(app.clone().oneshot(directory_request(&initial_uri(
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
    assert_eq!(service.directory_history_stats().pending_initial, 1);
    let cancelled_before = service.admission_stats().queue_cancelled_total;
    drop(cancelled_open);
    assert_eq!(service.directory_history_stats().pending_initial, 0);
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert_eq!(
        service.admission_stats().queue_cancelled_total,
        cancelled_before + 1
    );
    release_holder.send(()).unwrap();
    drop(holder.await.unwrap());
    wait_admission_idle(&service).await;

    // Queued initial request executes captured pinned A after holder release.
    let (holder, release_holder) = start_blocking_holder(&service).await;
    let open_target = initial_uri(&fx.gen_a, TARGET, Some(1));
    let open_task = tokio::spawn(async move { http_json(port, "GET", &open_target).await });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if service.directory_history_stats().pending_initial == 1
            && service.admission_stats().waiting_now == 1
        {
            break;
        }
        assert!(Instant::now() < deadline, "queued open did not appear");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    release_holder.send(()).unwrap();
    drop(holder.await.unwrap());
    let (status, _h, page1, _) = open_task.await.unwrap();
    assert_eq!(status, 200, "{page1}");
    let token1 = page1["next_page_token"].as_str().unwrap().to_string();
    assert_eq!(service.directory_history_stats().active_sessions, 1);

    // Queued continuation cancel keeps token unconsumed; same token retries.
    let (holder, release_holder) = start_blocking_holder(&service).await;
    let stats_before_cancel = service.admission_stats();
    let mut cancelled_continue =
        Box::pin(app.clone().oneshot(directory_request(&token_uri(&token1))));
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
    let (status, _h, page2, _) = http_json(port, "GET", &token_uri(&token1)).await;
    assert_eq!(status, 200, "{page2}");
    let token2 = page2["next_page_token"].as_str().unwrap().to_string();

    // No idle connection -> 503 busy and token remains retryable.
    let probe = service
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    let checkout = probe.acquire_checkout().unwrap();
    let (status, _h, body, _) = http_json(port, "GET", &token_uri(&token2)).await;
    assert_eq!(status, 503, "{body}");
    assert_error_envelope(status, &body, 503, "busy");
    assert_eq!(header_value(&_h, "retry-after"), Some("1"));
    drop(checkout);
    drop(probe);
    let (status, _h, page3, _) = http_json(port, "GET", &token_uri(&token2)).await;
    assert_eq!(status, 200, "{page3}");
    let mut token = page3["next_page_token"].as_str().map(str::to_string);
    while let Some(current) = token {
        let (status, _h, body, _) = http_json(port, "GET", &token_uri(&current)).await;
        assert_eq!(status, 200, "{body}");
        token = body["next_page_token"].as_str().map(str::to_string);
    }
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    stop_router(server).await;
    drop(app);
    drop(service);
    wait_lease_count(&fx.index, &fx.gen_a, 0).await;
    wait_lease_count(&fx.index, &fx.gen_b, 0).await;
    wait_no_reader_leases(&fx.index).await;

    // Deterministic delayed old-token request: resolve validates seq, pauses
    // in raw lookup clock; winner advances sequence; old conflicts without
    // admission. Terminal winner removes session; delayed old gets 410.
    let clock = GateClock::new();
    let clock_for_options = Arc::clone(&clock);
    let now_ms: Arc<dyn Fn() -> u64 + Send + Sync> = Arc::new(move || clock_for_options.now());
    let delayed_service = RetainedService::new_with_directory_history_options(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 4, 4, Duration::from_secs(2)),
        DirectoryHistoryPagesOptions {
            max_active_sessions: 4,
            page_size_default: 1,
            page_size_max: 8,
            now_ms: Some(now_ms),
            ..Default::default()
        },
    )
    .unwrap();
    drop(delayed_service.initialize_default(&fx.gen_a).unwrap());
    drop(delayed_service.pin_generation(&fx.gen_b).unwrap());
    let delayed_app =
        new_dir_pages_router(Arc::clone(&delayed_service), &fx.gen_a, &fx.gen_b).unwrap();
    let (delayed_port, delayed_server) = start_router(delayed_app).await;

    let (status, _h, delayed_page1, _) = http_json(
        delayed_port,
        "GET",
        &initial_uri(&fx.gen_a, TARGET, Some(1)),
    )
    .await;
    assert_eq!(status, 200, "{delayed_page1}");
    let delayed_token1 = delayed_page1["next_page_token"]
        .as_str()
        .unwrap()
        .to_string();
    let stats_before_old = delayed_service.admission_stats();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    clock.arm_after(2, entered_tx, release_rx);
    let old_target = token_uri(&delayed_token1);
    let old_task = tokio::spawn(async move { http_json(delayed_port, "GET", &old_target).await });
    tokio::time::timeout(Duration::from_secs(10), entered_rx)
        .await
        .expect("delayed old request gate")
        .unwrap();
    let (winner_status, _h, winner_page2, _) =
        http_json(delayed_port, "GET", &token_uri(&delayed_token1)).await;
    assert_eq!(winner_status, 200, "{winner_page2}");
    let winner_token2 = winner_page2["next_page_token"]
        .as_str()
        .unwrap()
        .to_string();
    let stats_after_winner = delayed_service.admission_stats();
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
    assert_error_envelope(
        old_status,
        &old_body,
        409,
        "directory_history_page_conflict",
    );
    assert_eq!(
        delayed_service.admission_stats().queue_entries_total,
        stats_after_winner.queue_entries_total
    );
    assert_eq!(delayed_service.directory_history_stats().active_sessions, 1);
    let mut token = Some(winner_token2);
    while let Some(current) = token {
        let (status, _h, body, _) = http_json(delayed_port, "GET", &token_uri(&current)).await;
        assert_eq!(status, 200, "{body}");
        token = body["next_page_token"].as_str().map(str::to_string);
    }
    assert_eq!(delayed_service.directory_history_stats().active_sessions, 0);
    assert_error(
        delayed_port,
        &token_uri(&delayed_token1),
        410,
        "directory_history_page_unavailable",
    )
    .await;

    // Terminal delayed old request: fresh TARGET page1 (page_size 4) is
    // nonterminal and its continuation page2 is terminal; old pauses at raw
    // lookup while winner consumes terminal page2; old resumes -> 410 with
    // zero extra admission.
    let (status, _h, top1, _) = http_json(
        delayed_port,
        "GET",
        &initial_uri(&fx.gen_a, TARGET, Some(4)),
    )
    .await;
    assert_eq!(status, 200, "{top1}");
    let top_token1 = top1["next_page_token"].as_str().unwrap().to_string();
    let stats_before_terminal = delayed_service.admission_stats();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    clock.arm_after(2, entered_tx, release_rx);
    let old_terminal_target = token_uri(&top_token1);
    let old_terminal_task =
        tokio::spawn(async move { http_json(delayed_port, "GET", &old_terminal_target).await });
    tokio::time::timeout(Duration::from_secs(10), entered_rx)
        .await
        .expect("delayed terminal gate")
        .unwrap();
    let (winner_status, _h, winner_terminal, _) =
        http_json(delayed_port, "GET", &token_uri(&top_token1)).await;
    assert_eq!(winner_status, 200, "{winner_terminal}");
    assert_eq!(winner_terminal["next_page_token"], Value::Null);
    let stats_after_terminal = delayed_service.admission_stats();
    assert_eq!(
        stats_after_terminal.queue_entries_total,
        stats_before_terminal.queue_entries_total + 1
    );
    release_tx.send(()).unwrap();
    let (old_status, _old_headers, old_body, _) = old_terminal_task.await.unwrap();
    assert_error_envelope(
        old_status,
        &old_body,
        410,
        "directory_history_page_unavailable",
    );
    assert_eq!(
        delayed_service.admission_stats().queue_entries_total,
        stats_after_terminal.queue_entries_total
    );
    assert_eq!(delayed_service.directory_history_stats().active_sessions, 0);
    let gate_errors = clock.take_errors();
    assert!(gate_errors.is_empty(), "{gate_errors:?}");
    stop_router(delayed_server).await;
    drop(delayed_service);

    // Real TCP queued request RST: single worker held, initial page queues on
    // bounded admission; client zero-linger RST cancels the queued handler and
    // releases its pending reservation/admission without creating a session.
    let queued_service = RetainedService::new_with_directory_history_options(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, 1, Duration::from_secs(3)),
        dir_options_default(),
    )
    .unwrap();
    drop(queued_service.initialize_default(&fx.gen_a).unwrap());
    let queued_app =
        new_dir_pages_router(Arc::clone(&queued_service), &fx.gen_a, &fx.gen_a).unwrap();
    let (queued_port, queued_server) = start_router(queued_app).await;
    let (holder, release_holder) = start_blocking_holder(&queued_service).await;
    let queued_stats_before = queued_service.admission_stats();
    let queued_stream =
        start_raw_prepoll_request(queued_port, &initial_uri(&fx.gen_a, TARGET, Some(1)), true)
            .await;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if queued_service.directory_history_stats().pending_initial == 1
            && queued_service.admission_stats().waiting_now == 1
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "queued RST request did not queue"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    drop(queued_stream);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let directory = queued_service.directory_history_stats();
        let admission = queued_service.admission_stats();
        if directory.pending_initial == 0
            && directory.active_sessions == 0
            && admission.waiting_now == 0
            && admission.queue_cancelled_total > queued_stats_before.queue_cancelled_total
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "queued RST cancellation did not clean up: directory={directory:?} admission={admission:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    release_holder.send(()).unwrap();
    drop(holder.await.unwrap());
    wait_directory_cleanup(&queued_service).await;
    stop_router(queued_server).await;
    drop(queued_service);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_directory_history_pages_body_gate_rst_prepoll_drop_concurrent_and_ownership()
{
    let fx = DirectoryFixture::new();
    let options = dir_options_default();
    let lib_options = DirectoryHistorySessionOptions {
        max_commits_scanned: 256,
        max_output_bytes: 262_144,
    };
    let expected_a = library_pages(&fx.repo, &fx.manifest_a, TARGET, 2, lib_options);
    assert_eq!(expected_a.len(), 3);
    assert!(expected_a[0].has_next);
    assert!(expected_a[1].has_next);
    assert!(!expected_a[2].has_next);
    let expected_a_1 = library_pages(&fx.repo, &fx.manifest_a, TARGET, 1, lib_options);
    assert!(expected_a_1.len() > 2);
    let expected_sibling = library_pages(&fx.repo, &fx.manifest_a, SIBLING, 2, lib_options);
    assert_eq!(expected_sibling.len(), 1);
    assert!(!expected_sibling[0].has_next);

    // Round 1: concurrent same nonterminal token race and continuation body
    // gate. Exactly one concurrent request drains the page, the other gets
    // typed 409 conflict; while a gated continuation body is held A is still
    // owned, C cannot pin into the resident cap, and B remains readable; after
    // gate release the sequence continues, terminal cleanup frees A and C can
    // load.
    let service = RetainedService::new_with_directory_history_options(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, 8, Duration::from_secs(2)),
        options.clone(),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_b).unwrap());
    drop(service.pin_generation(&fx.gen_a).unwrap());
    let app = new_dir_pages_router(Arc::clone(&service), &fx.gen_a, &fx.gen_b).unwrap();
    let (port, server) = start_router(app.clone()).await;

    let (status, _h, page1, _) =
        http_json(port, "GET", &initial_uri(&fx.gen_a, TARGET, Some(2))).await;
    assert_eq!(status, 200, "{page1}");
    let token1 = page1["next_page_token"].as_str().unwrap().to_string();
    assert_eq!(
        page1,
        expected_page_json(&expected_a[0], &fx.gen_a, Some(&token1))
    );
    assert_eq!(service.directory_history_stats().active_sessions, 1);
    let concurrent_target = token_uri(&token1);
    let (first, second) = tokio::join!(
        http_json(port, "GET", &concurrent_target),
        http_json(port, "GET", &concurrent_target)
    );
    let (winner, loser) = if first.0 == 200 {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(winner.0, 200, "winner: {winner:?}; loser: {loser:?}");
    assert_eq!(loser.0, 409, "loser: {loser:?}");
    assert_error_envelope(loser.0, &loser.2, 409, "directory_history_page_conflict");
    let token2 = winner.2["next_page_token"].as_str().unwrap().to_string();
    assert_eq!(
        winner.2,
        expected_page_json(&expected_a[1], &fx.gen_a, Some(&token2))
    );
    let (status, _h, page3, _) = http_json(port, "GET", &token_uri(&token2)).await;
    assert_eq!(status, 200, "{page3}");
    assert_eq!(page3, expected_page_json(&expected_a[2], &fx.gen_a, None));
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert!(release_when_unreferenced(&service, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    drop(service.pin_generation(&fx.gen_a).unwrap());

    let (status, _h, gated_initial, _) =
        http_json(port, "GET", &initial_uri(&fx.gen_a, TARGET, Some(2))).await;
    assert_eq!(status, 200, "{gated_initial}");
    let gated_token1 = gated_initial["next_page_token"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        gated_initial,
        expected_page_json(&expected_a[0], &fx.gen_a, Some(&gated_token1))
    );
    let gate = BodyGate::new();
    let gated_app = app.clone().layer(axum::middleware::from_fn_with_state(
        gate.clone(),
        gate_history_response_first_frame,
    ));
    let (gated_port, gated_server) = start_router(gated_app).await;
    let mut gated_stream =
        start_raw_history_request(gated_port, &token_uri(&gated_token1), false).await;
    tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
        .await
        .expect("continuation directory body gate entered");
    assert_eq!(service.directory_history_stats().active_sessions, 1);
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    assert!(matches!(
        service.pin_generation(&fx.gen_c).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    let (status, _h, b_file, _) = http_json(port, "GET", "/api/v1/file?path=other.txt").await;
    assert_eq!(status, 200, "{b_file}");
    assert_eq!(b_file["snapshot_id"], fx.gen_b);
    assert_error(
        port,
        &token_uri(&gated_token1),
        409,
        "directory_history_page_conflict",
    )
    .await;
    assert_eq!(service.directory_history_stats().active_sessions, 1);
    gate.resume.notify_one();
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(15), gated_stream.read_to_end(&mut raw))
        .await
        .expect("gated continuation directory body drain")
        .unwrap();
    let (status, _headers, body) = parse_http_response("GET", &raw);
    assert_eq!(status, 200);
    let gated_page2: Value = serde_json::from_slice(&body).unwrap();
    let gated_token2 = gated_page2["next_page_token"].as_str().unwrap().to_string();
    assert_eq!(
        gated_page2,
        expected_page_json(&expected_a[1], &fx.gen_a, Some(&gated_token2))
    );
    assert_eq!(service.directory_history_stats().active_sessions, 1);
    assert_error(
        port,
        &token_uri(&gated_token1),
        409,
        "directory_history_page_conflict",
    )
    .await;
    let (status, _h, gated_page3, _) = http_json(port, "GET", &token_uri(&gated_token2)).await;
    assert_eq!(status, 200, "{gated_page3}");
    assert_eq!(
        gated_page3,
        expected_page_json(&expected_a[2], &fx.gen_a, None)
    );
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert!(release_when_unreferenced(&service, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    drop(service.pin_generation(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    assert!(service.release_resident(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    stop_router(gated_server).await;
    stop_router(server).await;
    drop(app);
    drop(service);
    wait_lease_count(&fx.index, &fx.gen_b, 0).await;
    fx.assert_readonly_unchanged();

    // Round 2: terminal response body gate holds A ownership even though the
    // #242 session is already removed; normal drain and zero-linger client RST
    // each release A so C can load within the resident cap while B stays
    // readable during the hold.
    let service2 = RetainedService::new_with_directory_history_options(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, 8, Duration::from_secs(2)),
        options.clone(),
    )
    .unwrap();
    drop(service2.initialize_default(&fx.gen_b).unwrap());
    drop(service2.pin_generation(&fx.gen_a).unwrap());
    let gate2 = BodyGate::new();
    let app2 = new_dir_pages_router(Arc::clone(&service2), &fx.gen_a, &fx.gen_b)
        .unwrap()
        .layer(axum::middleware::from_fn_with_state(
            gate2.clone(),
            gate_history_response_first_frame,
        ));
    let (port2, server2) = start_router(app2).await;
    let mut terminal_stream =
        start_raw_history_request(port2, &initial_uri(&fx.gen_a, SIBLING, Some(2)), false).await;
    tokio::time::timeout(Duration::from_secs(10), gate2.entered.notified())
        .await
        .expect("terminal directory body gate entered");
    assert_eq!(service2.directory_history_stats().active_sessions, 0);
    assert!(matches!(
        service2.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    assert!(matches!(
        service2.pin_generation(&fx.gen_c).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    let (status, _h, b_file, _) = http_json(port2, "GET", "/api/v1/file?path=other.txt").await;
    assert_eq!(status, 200, "{b_file}");
    assert_eq!(b_file["snapshot_id"], fx.gen_b);
    gate2.resume.notify_one();
    let mut raw = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(15),
        terminal_stream.read_to_end(&mut raw),
    )
    .await
    .expect("gated terminal directory body drain")
    .unwrap();
    let (status, _headers, body) = parse_http_response("GET", &raw);
    assert_eq!(status, 200);
    let terminal_page: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        terminal_page,
        expected_page_json(&expected_sibling[0], &fx.gen_a, None)
    );
    assert!(release_when_unreferenced(&service2, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    drop(service2.pin_generation(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    assert!(service2.release_resident(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    stop_router(server2).await;

    drop(service2.pin_generation(&fx.gen_a).unwrap());
    let rst_gate = BodyGate::new();
    let app2b = new_dir_pages_router(Arc::clone(&service2), &fx.gen_a, &fx.gen_b)
        .unwrap()
        .layer(axum::middleware::from_fn_with_state(
            rst_gate.clone(),
            gate_history_response_first_frame,
        ));
    let (rst_port, rst_server) = start_router(app2b).await;
    let rst_stream =
        start_raw_history_request(rst_port, &initial_uri(&fx.gen_a, SIBLING, Some(2)), true).await;
    tokio::time::timeout(Duration::from_secs(10), rst_gate.entered.notified())
        .await
        .expect("RST terminal directory body gate entered");
    assert_eq!(service2.directory_history_stats().active_sessions, 0);
    assert!(matches!(
        service2.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    assert!(matches!(
        service2.pin_generation(&fx.gen_c).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    let (status, _h, b_file, _) = http_json(rst_port, "GET", "/api/v1/file?path=other.txt").await;
    assert_eq!(status, 200, "{b_file}");
    assert_eq!(b_file["snapshot_id"], fx.gen_b);
    drop(rst_stream);
    assert!(release_when_unreferenced(&service2, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    drop(service2.pin_generation(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    assert!(service2.release_resident(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    stop_router(rst_server).await;
    drop(service2);
    wait_lease_count(&fx.index, &fx.gen_b, 0).await;
    fx.assert_readonly_unchanged();

    // Round 3: pre-poll original body never polled (initial and continuation
    // zero-linger RST), positive pre-poll resume/drain controls, and direct
    // Router Response drop without body polling; all fail closed/clean up and
    // free the single session capacity plus A ownership.
    let cap_one_options = DirectoryHistoryPagesOptions {
        max_active_sessions: 1,
        ..options.clone()
    };
    let service3 = RetainedService::new_with_directory_history_options(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, 8, Duration::from_secs(2)),
        cap_one_options,
    )
    .unwrap();
    drop(service3.initialize_default(&fx.gen_b).unwrap());
    drop(service3.pin_generation(&fx.gen_a).unwrap());
    let gate3 = PrePollGate::new();
    let app3 = new_dir_pages_router(Arc::clone(&service3), &fx.gen_a, &fx.gen_b).unwrap();
    let prepoll_app = app3.clone().layer(axum::middleware::from_fn_with_state(
        gate3.clone(),
        gate_history_before_first_body_poll,
    ));
    let (port3, server3) = start_router(prepoll_app).await;

    let initial_stream =
        start_raw_prepoll_request(port3, &initial_uri(&fx.gen_a, TARGET, Some(1)), true).await;
    tokio::time::timeout(Duration::from_secs(10), gate3.entered.notified())
        .await
        .expect("initial pre-poll gate entered");
    assert_eq!(service3.directory_history_stats().active_sessions, 1);
    assert!(matches!(
        service3.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    assert_error(
        port3,
        &initial_uri(&fx.gen_b, TOP, Some(4)),
        429,
        "directory_history_pages_capacity_reached",
    )
    .await;
    drop(initial_stream);
    tokio::time::timeout(Duration::from_secs(10), gate3.dropped.notified())
        .await
        .expect("initial original body drop signal");
    wait_directory_cleanup(&service3).await;
    assert!(release_when_unreferenced(&service3, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    drop(service3.pin_generation(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    assert!(service3.release_resident(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    let (status, _h, b_page, _) =
        http_json(port3, "GET", &initial_uri(&fx.gen_b, TOP, Some(4))).await;
    assert_eq!(status, 200, "{b_page}");
    assert_eq!(b_page["snapshot_id"], fx.gen_b);
    assert_eq!(b_page["next_page_token"], Value::Null);
    assert_eq!(service3.directory_history_stats().active_sessions, 0);

    drop(service3.pin_generation(&fx.gen_a).unwrap());
    let (status, _h, opened, _) =
        http_json(port3, "GET", &initial_uri(&fx.gen_a, TARGET, Some(1))).await;
    assert_eq!(status, 200, "{opened}");
    let continuation_token = opened["next_page_token"].as_str().unwrap().to_string();
    assert_eq!(service3.directory_history_stats().active_sessions, 1);
    let continuation_stream =
        start_raw_prepoll_request(port3, &token_uri(&continuation_token), true).await;
    tokio::time::timeout(Duration::from_secs(10), gate3.entered.notified())
        .await
        .expect("continuation pre-poll gate entered");
    assert_eq!(service3.directory_history_stats().active_sessions, 1);
    assert!(matches!(
        service3.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    assert_error(
        port3,
        &initial_uri(&fx.gen_b, TOP, Some(4)),
        429,
        "directory_history_pages_capacity_reached",
    )
    .await;
    drop(continuation_stream);
    tokio::time::timeout(Duration::from_secs(10), gate3.dropped.notified())
        .await
        .expect("continuation original body drop signal");
    wait_directory_cleanup(&service3).await;
    assert!(release_when_unreferenced(&service3, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    assert_error(
        port3,
        &token_uri(&continuation_token),
        410,
        "directory_history_page_unavailable",
    )
    .await;
    drop(service3.pin_generation(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    assert!(service3.release_resident(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    let (status, _h, b_page, _) =
        http_json(port3, "GET", &initial_uri(&fx.gen_b, TOP, Some(4))).await;
    assert_eq!(status, 200, "{b_page}");
    assert_eq!(b_page["next_page_token"], Value::Null);
    assert_eq!(service3.directory_history_stats().active_sessions, 0);

    // Positive pre-poll gate resume + full chunked drain for initial and
    // continuation pages keeps session/tokens alive and commits normally.
    drop(service3.pin_generation(&fx.gen_a).unwrap());
    let mut initial_stream =
        start_raw_prepoll_request(port3, &initial_uri(&fx.gen_a, TARGET, Some(1)), false).await;
    tokio::time::timeout(Duration::from_secs(10), gate3.entered.notified())
        .await
        .expect("normal initial pre-poll gate entered");
    assert_eq!(service3.directory_history_stats().active_sessions, 1);
    gate3.resume.notify_one();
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
    let token_a = page1["next_page_token"].as_str().unwrap().to_string();
    assert_eq!(
        page1,
        expected_page_json(&expected_a_1[0], &fx.gen_a, Some(&token_a))
    );
    assert_eq!(service3.directory_history_stats().active_sessions, 1);
    assert!(matches!(
        service3.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    let mut continuation_stream =
        start_raw_prepoll_request(port3, &token_uri(&token_a), false).await;
    tokio::time::timeout(Duration::from_secs(10), gate3.entered.notified())
        .await
        .expect("normal continuation pre-poll gate entered");
    gate3.resume.notify_one();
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
    let token_b = page2["next_page_token"].as_str().unwrap().to_string();
    assert_ne!(token_a, token_b);
    assert_eq!(
        page2,
        expected_page_json(&expected_a_1[1], &fx.gen_a, Some(&token_b))
    );
    let (status, _h, page3, _) = http_json(port3, "GET", &token_uri(&token_b)).await;
    assert_eq!(status, 200, "{page3}");
    let mut next = page3["next_page_token"].as_str().map(str::to_string);
    assert_eq!(
        page3,
        expected_page_json(&expected_a_1[2], &fx.gen_a, next.as_deref())
    );
    let mut index = 3usize;
    while let Some(current) = next.take() {
        let (status, _h, page, _) = http_json(port3, "GET", &token_uri(&current)).await;
        assert_eq!(status, 200, "{page}");
        next = page["next_page_token"].as_str().map(str::to_string);
        assert_eq!(
            page,
            expected_page_json(&expected_a_1[index], &fx.gen_a, next.as_deref())
        );
        index += 1;
        assert!(index <= expected_a_1.len());
    }
    assert_eq!(index, expected_a_1.len());
    assert_eq!(service3.directory_history_stats().active_sessions, 0);
    assert!(release_when_unreferenced(&service3, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);

    // Direct Router body-never-polled Response drop control.
    drop(service3.pin_generation(&fx.gen_a).unwrap());
    let direct_app = new_dir_pages_router(Arc::clone(&service3), &fx.gen_a, &fx.gen_b).unwrap();
    let response = direct_app
        .oneshot(directory_request(&initial_uri(&fx.gen_a, TARGET, Some(1))))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(service3.directory_history_stats().active_sessions, 1);
    assert!(matches!(
        service3.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    assert_error(
        port3,
        &initial_uri(&fx.gen_b, TOP, Some(4)),
        429,
        "directory_history_pages_capacity_reached",
    )
    .await;
    drop(response);
    wait_directory_cleanup(&service3).await;
    assert!(release_when_unreferenced(&service3, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    drop(service3.pin_generation(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    assert!(service3.release_resident(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    let (status, _h, b_page, _) =
        http_json(port3, "GET", &initial_uri(&fx.gen_b, TOP, Some(4))).await;
    assert_eq!(status, 200, "{b_page}");
    assert_eq!(b_page["next_page_token"], Value::Null);
    assert_eq!(service3.directory_history_stats().active_sessions, 0);

    stop_router(server3).await;
    drop(app3);
    drop(service3);
    wait_lease_count(&fx.index, &fx.gen_a, 0).await;
    wait_lease_count(&fx.index, &fx.gen_b, 0).await;
    fx.assert_readonly_unchanged();
}

struct PanicFaultClock {
    now_ms: AtomicU64,
    calls: AtomicUsize,
    panic_at: AtomicUsize,
}

impl PanicFaultClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            now_ms: AtomicU64::new(0),
            calls: AtomicUsize::new(0),
            panic_at: AtomicUsize::new(0),
        })
    }

    /// One-shot panic on the Nth clock call counted from now; the target is
    /// cleared before panicking so recovery/cleanup calls succeed.
    fn arm_panic_after(&self, offset: usize) {
        assert!(offset >= 1);
        let target = self.calls.load(Ordering::SeqCst) + offset;
        self.panic_at.store(target, Ordering::SeqCst);
    }

    fn clear_fault(&self) {
        self.panic_at.store(0, Ordering::SeqCst);
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn now(&self) -> u64 {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.panic_at.load(Ordering::SeqCst) == call {
            self.panic_at.store(0, Ordering::SeqCst);
            panic!("injected directory history HTTP clock panic at call {call}");
        }
        self.now_ms.load(Ordering::SeqCst)
    }

    fn clock(self: &Arc<Self>) -> Arc<dyn Fn() -> u64 + Send + Sync> {
        let clock = Arc::clone(self);
        Arc::new(move || clock.now())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_directory_history_pages_initial_handoff_clock_fault_cleanup_and_same_path_survivor(
) {
    let fx = DirectoryFixture::new();
    let lib_options = DirectoryHistorySessionOptions {
        max_commits_scanned: 256,
        max_output_bytes: 262_144,
    };
    let expected_a_1 = library_pages(&fx.repo, &fx.manifest_a, TARGET, 1, lib_options);

    // Part 1: original P2 injection - one-shot clock panic armed for the old
    // third call (1 reserve, 2 worker completion, 3 HTTP post-open lookup).
    // The HTTP initial handler must not perform that post-publish clock lookup:
    // exactly two calls, normal non-terminal delivery, no orphan session, and
    // the token remains continuable.
    let clock = PanicFaultClock::new();
    let service = RetainedService::new_with_directory_history_options(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, 8, Duration::from_secs(2)),
        DirectoryHistoryPagesOptions {
            max_active_sessions: 1,
            idle_timeout_ms: 5000,
            max_lifetime_ms: 10000,
            page_size_default: 1,
            page_size_max: 4,
            max_commits_scanned: 256,
            max_output_bytes: 262_144,
            now_ms: Some(clock.clock()),
        },
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_b).unwrap());
    drop(service.pin_generation(&fx.gen_a).unwrap());
    let app = new_dir_pages_router(Arc::clone(&service), &fx.gen_a, &fx.gen_b).unwrap();
    let (port, server) = start_router(app.clone()).await;

    clock.arm_panic_after(3);
    let (status, _h, page1, _) =
        http_json(port, "GET", &initial_uri(&fx.gen_a, TARGET, Some(1))).await;
    assert_eq!(status, 200, "{page1}");
    assert_eq!(
        clock.calls(),
        2,
        "initial HTTP open must not do a post-publish clock lookup"
    );
    // The removed handoff lookup leaves the one-shot call-3 fault unconsumed;
    // clear it before stats/continuation clock reads.
    clock.clear_fault();
    let token1 = page1["next_page_token"].as_str().unwrap().to_string();
    assert_eq!(
        page1,
        expected_page_json(&expected_a_1[0], &fx.gen_a, Some(&token1))
    );
    let stats = service.directory_history_stats();
    assert_eq!(stats.active_sessions, 1);
    assert_eq!(stats.pending_initial, 0);
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    assert!(matches!(
        service.pin_generation(&fx.gen_c).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    let (status, _h, b_file, _) = http_json(port, "GET", "/api/v1/file?path=other.txt").await;
    assert_eq!(status, 200, "{b_file}");
    assert_eq!(b_file["snapshot_id"], fx.gen_b);

    // Verify the same session/token continues normally to terminal.
    let mut next = Some(token1.clone());
    let mut page_index = 1usize;
    while let Some(current) = next.take() {
        let (status, _h, page, _) = http_json(port, "GET", &token_uri(&current)).await;
        assert_eq!(status, 200, "{page}");
        next = page["next_page_token"].as_str().map(str::to_string);
        assert_eq!(
            page,
            expected_page_json(&expected_a_1[page_index], &fx.gen_a, next.as_deref())
        );
        page_index += 1;
    }
    assert_eq!(page_index, expected_a_1.len());
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert!(release_when_unreferenced(&service, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);

    // Worker-phase clock panic on an HTTP initial request (second call, after
    // reserve): typed 500, zero active/pending session, A releasable and C
    // loadable, B still readable; no hidden session waits for TTL.
    drop(service.pin_generation(&fx.gen_a).unwrap());
    clock.arm_panic_after(2);
    let (status, _h, panic_body, _) =
        http_json(port, "GET", &initial_uri(&fx.gen_a, TARGET, Some(1))).await;
    assert_eq!(status, 500, "{panic_body}");
    assert_eq!(panic_body["code"], "internal");
    wait_directory_cleanup(&service).await;
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert_eq!(service.directory_history_stats().pending_initial, 0);
    assert!(release_when_unreferenced(&service, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    drop(service.pin_generation(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    assert!(service.release_resident(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    let (status, _h, b_file, _) = http_json(port, "GET", "/api/v1/file?path=other.txt").await;
    assert_eq!(status, 200, "{b_file}");
    assert_eq!(b_file["snapshot_id"], fx.gen_b);
    stop_router(server).await;
    drop(app);
    drop(service);
    wait_lease_count(&fx.index, &fx.gen_b, 0).await;
    wait_no_reader_leases(&fx.index).await;
    fx.assert_readonly_unchanged();

    // Part 2: two independent sessions with the same snapshot/path/page_size;
    // dropping session 1's consumed-but-unpolled continuation must fail closed
    // only that exact session (old token 410), leaving session 2 to continue its
    // exact oracle sequence while A ownership/capacity/readability decisions
    // are unaffected.
    let service2 = RetainedService::new_with_directory_history_options(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, 8, Duration::from_secs(2)),
        DirectoryHistoryPagesOptions {
            max_active_sessions: 2,
            page_size_default: 1,
            page_size_max: 4,
            max_commits_scanned: 256,
            max_output_bytes: 262_144,
            ..Default::default()
        },
    )
    .unwrap();
    drop(service2.initialize_default(&fx.gen_b).unwrap());
    drop(service2.pin_generation(&fx.gen_a).unwrap());
    let app2 = new_dir_pages_router(Arc::clone(&service2), &fx.gen_a, &fx.gen_b).unwrap();
    let (port2, server2) = start_router(app2.clone()).await;

    let (status, _h, session_a_page1, _) =
        http_json(port2, "GET", &initial_uri(&fx.gen_a, TARGET, Some(1))).await;
    assert_eq!(status, 200, "{session_a_page1}");
    let token_a = session_a_page1["next_page_token"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, _h, session_b_page1, _) =
        http_json(port2, "GET", &initial_uri(&fx.gen_a, TARGET, Some(1))).await;
    assert_eq!(status, 200, "{session_b_page1}");
    let token_b = session_b_page1["next_page_token"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(token_a, token_b);
    assert_eq!(
        session_a_page1,
        expected_page_json(&expected_a_1[0], &fx.gen_a, Some(&token_a))
    );
    assert_eq!(
        session_b_page1,
        expected_page_json(&expected_a_1[0], &fx.gen_a, Some(&token_b))
    );
    assert_eq!(service2.directory_history_stats().active_sessions, 2);
    assert_eq!(service2.directory_history_stats().pending_initial, 0);

    let direct_app = new_dir_pages_router(Arc::clone(&service2), &fx.gen_a, &fx.gen_b).unwrap();
    let unpolled = direct_app
        .oneshot(directory_request(&token_uri(&token_a)))
        .await
        .unwrap();
    assert_eq!(unpolled.status(), 200);
    assert_eq!(service2.directory_history_stats().active_sessions, 2);
    assert!(matches!(
        service2.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(unpolled);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if service2.directory_history_stats().active_sessions == 1 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "session A fail-closed cleanup did not complete"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    wait_admission_idle(&service2).await;
    assert_error(
        port2,
        &token_uri(&token_a),
        410,
        "directory_history_page_unavailable",
    )
    .await;
    assert_eq!(service2.directory_history_stats().active_sessions, 1);
    assert!(matches!(
        service2.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));

    let mut collected = vec![session_b_page1.clone()];
    let mut next = Some(token_b);
    let mut page_index = 1usize;
    while let Some(current) = next.take() {
        let (status, _h, page, _) = http_json(port2, "GET", &token_uri(&current)).await;
        assert_eq!(status, 200, "{page}");
        next = page["next_page_token"].as_str().map(str::to_string);
        assert_eq!(
            page,
            expected_page_json(&expected_a_1[page_index], &fx.gen_a, next.as_deref())
        );
        collected.push(page);
        page_index += 1;
    }
    assert_eq!(page_index, expected_a_1.len());
    assert_eq!(collected.len(), expected_a_1.len());
    assert_eq!(service2.directory_history_stats().active_sessions, 0);
    assert!(release_when_unreferenced(&service2, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    drop(service2.pin_generation(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    assert!(service2.release_resident(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    let (status, _h, b_file, _) = http_json(port2, "GET", "/api/v1/file?path=other.txt").await;
    assert_eq!(status, 200, "{b_file}");
    assert_eq!(b_file["snapshot_id"], fx.gen_b);
    stop_router(server2).await;
    drop(app2);
    drop(service2);
    wait_lease_count(&fx.index, &fx.gen_b, 0).await;
    fx.assert_readonly_unchanged();
}
