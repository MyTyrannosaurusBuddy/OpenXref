//! #191: opt-in retained fixed-generation HTTP file/xref thin routes over real
//! TCP. Uses the real #185 registry/CAS, #188 RetainedService ownership and
//! existing file/xref constructors against real temporary Git A/B/C fixtures.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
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
use xref_index::search::SearcherPool;
use xref_index::{PoolRegistryError, RetainedPoolRegistryOptions};
use xref_server::{
    retained_file_xref_router, FileHistoryPagesOptions, RequestGenerationSelector,
    RetainedResponse, RetainedService, RetainedServiceError, RetainedServiceOptions,
};

const TARGET: &str = "src/file.c";
const BIG: &str = "src/big.txt";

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
    git(root, &["config", "user.email", "retained-http@example.com"]);
    git(root, &["config", "user.name", "Retained HTTP Test"]);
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
    assert!(!report.noop, "fixture expects a published generation");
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

/// Independent raw Git blob coordinate oracle for the first shared_name token.
fn shared_name_span(raw: &[u8]) -> (u32, u32, u32, u32, u32) {
    let needle = b"shared_name";
    let start_byte = raw
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("shared_name token must exist in raw Git blob");
    let end_byte = start_byte + needle.len();
    let before = String::from_utf8(raw[..start_byte].to_vec()).unwrap();
    let line = before.bytes().filter(|byte| *byte == b'\n').count() as u32;
    let line_start = before.rfind('\n').map(|index| index + 1).unwrap_or(0);
    let start_character = before[line_start..].encode_utf16().count() as u32;
    let end_character = start_character + needle.len() as u32;
    (
        line,
        start_character,
        start_byte as u32,
        end_byte as u32,
        end_character,
    )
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
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.ends_with("-wal") || name.ends_with("-shm") {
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
        // Large enough (> loopback send buffer) to leave an HTTP response body
        // unfinished while the client intentionally does not read.
        let big_line = format!("{}\n", "x".repeat(4000));
        let big_content = big_line.repeat(200);
        write(&repo, BIG, &big_content);

        let target_a = target_content(&["// A 中文 prelude", "// A second"], 111, "call_a");
        write(&repo, TARGET, &target_a);
        let commit_a = commit_all(&repo, "generation A");
        let gen_a = build_generation(&repo, &index);
        let manifest_a: Value = serde_json::from_slice(
            &fs::read(index.join("generations").join(&gen_a).join("manifest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest_a["source_revision"]["commit"], commit_a.as_str());

        std::thread::sleep(Duration::from_millis(15));
        let target_b = target_content(&["// B 中文不同"], 222, "call_b");
        write(&repo, TARGET, &target_b);
        let commit_b = commit_all(&repo, "generation B");
        let gen_b = build_generation(&repo, &index);
        assert_ne!(gen_a, gen_b);
        let manifest_b: Value = serde_json::from_slice(
            &fs::read(index.join("generations").join(&gen_b).join("manifest.json")).unwrap(),
        )
        .unwrap();
        let pack_generations: Vec<&str> = manifest_b["content"]["packs"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|pack| pack["generation"].as_str())
            .collect();
        assert!(
            pack_generations.contains(&gen_a.as_str()),
            "generation B must reference a content pack owned by A: {pack_generations:?}"
        );

        std::thread::sleep(Duration::from_millis(15));
        let target_c = target_content(
            &["// C prelude", "// C second", "// C third"],
            333,
            "call_c",
        );
        write(&repo, TARGET, &target_c);
        let commit_c = commit_all(&repo, "generation C");
        let gen_c = build_generation(&repo, &index);
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_a, gen_c);

        // Dirty worktree and future untracked content after fixed C build.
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

    fn expected_lines(&self, commit: &str) -> Vec<String> {
        let text = String::from_utf8(git_blob(&self.repo, commit, TARGET)).unwrap();
        text.split('\n').map(str::to_string).collect()
    }

    fn expected_big_lines(&self, commit: &str) -> Vec<String> {
        let text = String::from_utf8(git_blob(&self.repo, commit, BIG)).unwrap();
        text.split('\n').map(str::to_string).collect()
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

async fn start_router(app: axum::Router) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (port, handle)
}

async fn start_retained_http(service: Arc<RetainedService>) -> (u16, tokio::task::JoinHandle<()>) {
    start_router(retained_file_xref_router(service)).await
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
        parse_http_response(method, &raw)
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

fn assert_file_generation(value: &Value, generation: &str, lines: &[String]) {
    assert_eq!(value["snapshot_id"], generation);
    assert_eq!(value["path"], TARGET);
    let actual: Vec<&str> = value["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line.as_str().unwrap())
        .collect();
    let expected: Vec<&str> = lines.iter().map(String::as_str).collect();
    assert_eq!(actual, expected);
    assert_eq!(value["total_lines"].as_u64(), Some(lines.len() as u64));
}

fn assert_xref_generation(value: &Value, fx: &Fixture, generation: &str, commit: &str) {
    assert_eq!(value["snapshot_id"], generation);
    assert_eq!(value["status"], "resolved");
    let raw = git_blob(&fx.repo, commit, TARGET);
    let (line, start_character, start_byte, end_byte, end_character) = shared_name_span(&raw);
    let target = value["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|target| target["name"] == "shared_name")
        .expect("shared_name target must resolve from raw Git blob fixture");
    let definition = &target["definition"];
    assert_eq!(definition["path"], TARGET);
    assert_eq!(definition["start_line"].as_u64(), Some(line as u64));
    assert_eq!(
        definition["start_character"].as_u64(),
        Some(start_character as u64)
    );
    assert_eq!(definition["end_line"].as_u64(), Some(line as u64));
    assert_eq!(
        definition["end_character"].as_u64(),
        Some(end_character as u64)
    );
    assert_eq!(definition["start_byte"].as_u64(), Some(start_byte as u64));
    assert_eq!(definition["end_byte"].as_u64(), Some(end_byte as u64));
}

fn xref_target(fx: &Fixture, commit: &str) -> String {
    let raw = git_blob(&fx.repo, commit, TARGET);
    let (line, start_character, _, _, _) = shared_name_span(&raw);
    format!(
        "/api/v1/xref?path={}&line={}&character={}",
        query_encode(TARGET),
        line,
        start_character + 1
    )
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

async fn start_blocking_holder(
    service: &Arc<RetainedService>,
    selector: RequestGenerationSelector,
) -> (
    tokio::task::JoinHandle<Result<RetainedResponse<Value>, RetainedServiceError>>,
    std::sync::mpsc::Sender<()>,
) {
    let prepared = service.prepare_request(selector).unwrap();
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

/// Test-only Axum middleware that polls the original response body to its
/// first real frame, signals `entered`, and pauses before delivering that
/// frame to the transport. This is deterministic and independent of socket
/// send/receive buffer sizes.
async fn gate_big_response_first_frame(
    AxumState(gate): AxumState<BodyGate>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let gate_this = request.method() == axum::http::Method::GET
        && request.uri().path() == "/api/v1/file"
        && request
            .uri()
            .query()
            .is_some_and(|query| query.contains("src/big.txt"));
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_file_xref_serves_fixed_generations_pins_and_rollback_over_real_tcp() {
    let fx = Fixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    let (port, server) = start_retained_http(Arc::clone(&service)).await;

    // Default single-snapshot A router for byte/semantics parity.
    let default_pool = SearcherPool::open_generation(&fx.index, &fx.gen_a, 1).unwrap();
    let default_app = xref_server::router_with_workers(default_pool, None, 1, Vec::new());
    let (default_port, default_server) = start_router(default_app).await;

    let lines_a = fx.expected_lines(&fx.commit_a);
    let lines_b = fx.expected_lines(&fx.commit_b);
    let xref_a_path = xref_target(&fx, &fx.commit_a);
    let xref_b_path = xref_target(&fx, &fx.commit_b);

    // No-pin requests select the in-memory default A.
    let (status, headers, file_a, file_a_body) =
        http_json(port, "GET", "/api/v1/file?path=src/file.c").await;
    assert_eq!(status, 200, "{file_a}");
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json")
    );
    let file_a_len = file_a_body.len().to_string();
    assert_eq!(
        header_value(&headers, "content-length"),
        Some(file_a_len.as_str())
    );
    assert_eq!(header_value(&headers, "transfer-encoding"), None);
    assert_file_generation(&file_a, &fx.gen_a, &lines_a);
    let (status, _, xref_a, _) = http_json(port, "GET", &xref_a_path).await;
    assert_eq!(status, 200, "{xref_a}");
    assert_xref_generation(&xref_a, &fx, &fx.gen_a, &fx.commit_a);

    // Existing default single-snapshot A route returns identical status/body
    // for the same pinned query and error cases.
    let pinned_file = format!(
        "/api/v1/file?path={}&snapshot_id={}",
        query_encode(TARGET),
        fx.gen_a
    );
    let (d_status, d_headers, d_body) = http_raw(default_port, "GET", &pinned_file).await;
    let (o_status, o_headers, o_body) = http_raw(port, "GET", &pinned_file).await;
    assert_eq!(o_status, 200);
    assert_eq!(o_status, d_status);
    assert_eq!(o_body, d_body);
    assert_eq!(
        header_value(&o_headers, "content-type"),
        header_value(&d_headers, "content-type")
    );
    let pinned_xref = format!("{xref_a_path}&snapshot_id={}", fx.gen_a);
    let (d_status, _, d_body) = http_raw(default_port, "GET", &pinned_xref).await;
    let (o_status, _, o_body) = http_raw(port, "GET", &pinned_xref).await;
    assert_eq!(o_status, 200);
    assert_eq!(o_status, d_status);
    assert_eq!(o_body, d_body);

    // GET-only axum default HEAD behavior: same status/headers, empty body.
    let (head_status, head_headers, head_body) = http_raw(port, "HEAD", &pinned_file).await;
    assert_eq!(head_status, 200);
    assert!(head_body.is_empty());
    assert_eq!(
        header_value(&head_headers, "content-type"),
        header_value(&o_headers, "content-type")
    );
    assert_eq!(
        header_value(&head_headers, "content-length"),
        Some(file_a_body.len().to_string().as_str())
    );

    // Invalid/empty/whitespace/CURRENT/traversal/nonresident pins fail typed
    // without fallback, cold load, CURRENT read or admission side effects.
    let load_attempts_before = service.status().registry.load_attempts_total;
    let admission_before = service.admission_stats();
    for raw_pin in [
        String::new(),
        "   ".to_string(),
        "CURRENT".to_string(),
        format!("../{}", fx.gen_a),
        "missing-generation".to_string(),
        fx.gen_c.clone(),
        format!(" {} ", fx.gen_a),
    ] {
        let target = format!(
            "/api/v1/file?path={}&snapshot_id={}",
            query_encode(TARGET),
            query_encode(&raw_pin)
        );
        let (status, _, error, _) = http_json(port, "GET", &target).await;
        assert_error_envelope(status, &error, 409, "snapshot_mismatch");
        let status_head = http_raw(
            port,
            "HEAD",
            &format!(
                "/api/v1/xref?path={}&line=0&character=0&snapshot_id={}",
                query_encode(TARGET),
                query_encode(&raw_pin)
            ),
        )
        .await;
        assert_eq!(status_head.0, 409);
        assert!(status_head.2.is_empty());
    }
    let admission_after = service.admission_stats();
    assert_eq!(admission_after.in_flight_now, 0);
    assert_eq!(
        admission_after.queue_entries_total,
        admission_before.queue_entries_total
    );
    assert_eq!(
        admission_after.executions_started_total,
        admission_before.executions_started_total
    );
    let registry_after_invalid = service.status().registry;
    assert_eq!(
        registry_after_invalid.load_attempts_total,
        load_attempts_before
    );
    assert_eq!(registry_after_invalid.load_successes_total, 1);
    assert_eq!(
        registry_after_invalid.default_generation.as_deref(),
        Some(fx.gen_a.as_str())
    );
    assert_eq!(registry_after_invalid.resident_pools.len(), 1);

    // Explicit pin B is initially not resident; operator pin loads it, then
    // both explicit pins and default behave independently.
    let (status, _, error, _) = http_json(
        port,
        "GET",
        &format!(
            "/api/v1/file?path={}&snapshot_id={}",
            query_encode(TARGET),
            fx.gen_b
        ),
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (status, _, file_b, _) = http_json(
        port,
        "GET",
        &format!(
            "/api/v1/file?path={}&snapshot_id={}",
            query_encode(TARGET),
            fx.gen_b
        ),
    )
    .await;
    assert_eq!(status, 200, "{file_b}");
    assert_file_generation(&file_b, &fx.gen_b, &lines_b);
    let (status, _, xref_b, _) = http_json(
        port,
        "GET",
        &format!("{xref_b_path}&snapshot_id={}", fx.gen_b),
    )
    .await;
    assert_eq!(status, 200, "{xref_b}");
    assert_xref_generation(&xref_b, &fx, &fx.gen_b, &fx.commit_b);
    let (status, _, still_a, _) = http_json(port, "GET", "/api/v1/file?path=src/file.c").await;
    assert_eq!(status, 200);
    assert_file_generation(&still_a, &fx.gen_a, &lines_a);
    let (status, _, pinned_a, _) = http_json(port, "GET", &pinned_file).await;
    assert_eq!(status, 200);
    assert_file_generation(&pinned_a, &fx.gen_a, &lines_a);

    // Switch default A->B: new no-pin requests select B while explicit pin A
    // stays A. Wrong expected keeps default B. Rollback B->A keeps pin B.
    let report = service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert_eq!(report.previous_generation, fx.gen_a);
    assert_eq!(report.new_generation, fx.gen_b);
    let (status, _, new_default, _) = http_json(port, "GET", "/api/v1/file?path=src/file.c").await;
    assert_eq!(status, 200, "{new_default}");
    assert_file_generation(&new_default, &fx.gen_b, &lines_b);
    let (status, _, new_default_xref, _) = http_json(port, "GET", &xref_b_path).await;
    assert_eq!(status, 200);
    assert_xref_generation(&new_default_xref, &fx, &fx.gen_b, &fx.commit_b);
    let (status, _, pinned_a_again, _) = http_json(port, "GET", &pinned_file).await;
    assert_eq!(status, 200);
    assert_file_generation(&pinned_a_again, &fx.gen_a, &lines_a);

    let switch_error = match service.switch_default(&fx.gen_a, &fx.gen_c) {
        Ok(_) => panic!("expected wrong expected default to fail"),
        Err(error) => error,
    };
    assert!(matches!(
        switch_error,
        RetainedServiceError::Registry(PoolRegistryError::ExpectedDefaultMismatch { .. })
    ));
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_b.as_str())
    );
    let (status, _, still_b, _) = http_json(port, "GET", "/api/v1/file?path=src/file.c").await;
    assert_eq!(status, 200);
    assert_file_generation(&still_b, &fx.gen_b, &lines_b);

    service.switch_default(&fx.gen_b, &fx.gen_a).unwrap();
    let (status, _, rolled_back, _) = http_json(port, "GET", "/api/v1/file?path=src/file.c").await;
    assert_eq!(status, 200);
    assert_file_generation(&rolled_back, &fx.gen_a, &lines_a);
    let (status, _, pinned_b_again, _) = http_json(
        port,
        "GET",
        &format!(
            "/api/v1/file?path={}&snapshot_id={}",
            query_encode(TARGET),
            fx.gen_b
        ),
    )
    .await;
    assert_eq!(status, 200);
    assert_file_generation(&pinned_b_again, &fx.gen_b, &lines_b);

    // Capacity C is built but not resident; operator pin fails typed capacity
    // and HTTP pin stays typed without side effects/default change.
    let capacity_before = service.registry_status().capacity_rejections_total;
    let capacity_error = service.pin_generation(&fx.gen_c).unwrap_err();
    assert!(matches!(
        capacity_error,
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));
    assert_eq!(
        service.registry_status().capacity_rejections_total,
        capacity_before + 1
    );
    let load_attempts_before_c = service.registry_status().load_attempts_total;
    let (status, _, error, _) = http_json(
        port,
        "GET",
        &format!(
            "/api/v1/xref?path={}&line=0&character=0&snapshot_id={}",
            query_encode(TARGET),
            fx.gen_c
        ),
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    assert_eq!(
        service.registry_status().load_attempts_total,
        load_attempts_before_c
    );
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_a.as_str())
    );

    // Existing file/xref parameter/error envelope parity with default server.
    for (opt_target, default_target) in [
        (
            format!("/api/v1/file?path=missing.c&snapshot_id={}", fx.gen_a),
            format!("/api/v1/file?path=missing.c&snapshot_id={}", fx.gen_a),
        ),
        (
            format!(
                "/api/v1/file?path=src/file.c&start_line=9&end_line=2&snapshot_id={}",
                fx.gen_a
            ),
            format!(
                "/api/v1/file?path=src/file.c&start_line=9&end_line=2&snapshot_id={}",
                fx.gen_a
            ),
        ),
        (
            format!(
                "/api/v1/xref?path=src/file.c&line=999&character=0&snapshot_id={}",
                fx.gen_a
            ),
            format!(
                "/api/v1/xref?path=src/file.c&line=999&character=0&snapshot_id={}",
                fx.gen_a
            ),
        ),
        (
            "/api/v1/file?path=src/file.c&start_line=-1".to_string(),
            format!(
                "/api/v1/file?path=src/file.c&start_line=-1&snapshot_id={}",
                fx.gen_a
            ),
        ),
    ] {
        let (o_status, o_headers, o_body) = http_raw(port, "GET", &opt_target).await;
        let (d_status, d_headers, d_body) = http_raw(default_port, "GET", &default_target).await;
        if opt_target.contains("start_line=-1") {
            assert_eq!(o_status, 400);
            let error: Value = serde_json::from_slice(&o_body).unwrap();
            assert_error_envelope(o_status, &error, 400, "bad_request");
            assert_eq!(d_status, 400);
            assert_eq!(o_body, d_body);
        } else {
            assert_eq!(o_status, d_status, "{opt_target}");
            assert_eq!(o_body, d_body, "{opt_target}");
        }
        assert_eq!(
            header_value(&o_headers, "content-type"),
            header_value(&d_headers, "content-type")
        );
    }

    // Non-file/xref routes are not mounted and unsupported methods rejected.
    let (status, _, body) = http_raw(port, "GET", "/api/v1/health").await;
    assert_eq!(status, 404);
    assert!(!body.starts_with(b"{"));
    let (status, _, _) = http_raw(port, "GET", "/api/v1/search?q=x").await;
    assert_eq!(status, 404);
    let (status, _, _) = http_raw(port, "POST", "/api/v1/file?path=src/file.c").await;
    assert_eq!(status, 405);

    // Read path never touches CURRENT/manifests/packs/main SQLite files.
    assert_eq!(
        fs::read(fx.index.join("CURRENT")).unwrap(),
        fx.current_before
    );
    assert_eq!(fingerprint_tree(&fx.index), fx.baseline_fingerprint);
    server.abort();
    default_server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_queued_request_keeps_prepared_generation_and_admission_errors_are_typed() {
    let fx = Fixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 1, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) = start_retained_http(Arc::clone(&service)).await;
    let lines_a = fx.expected_lines(&fx.commit_a);
    let lines_b = fx.expected_lines(&fx.commit_b);

    // Occupy the only admission worker. The HTTP request below will prepare
    // default A then wait in admission; switching default to B afterwards must
    // not change its already-captured A generation.
    let (holder, release_holder) =
        start_blocking_holder(&service, RequestGenerationSelector::Default).await;
    let http_port = port;
    let queued_a =
        tokio::spawn(
            async move { http_json(http_port, "GET", "/api/v1/file?path=src/file.c").await },
        );
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "first HTTP request queued",
    )
    .await;
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    // The queued HTTP request already owns the fixed A PreparedRequest, so A
    // (now non-default) still cannot be released while it waits/executes.
    let release_error = service.release_resident(&fx.gen_a).unwrap_err();
    assert!(matches!(
        release_error,
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));

    // Queue is bounded at one waiting request: a second HTTP request is
    // immediately typed 503 busy (retryable) rather than queued/falling back.
    let admission_before_saturated = service.admission_stats();
    let saturated_before = service.status().queue_saturated_rejections_total;
    let (sat_status, _, sat_error, _) = http_json(
        port,
        "GET",
        "/api/v1/xref?path=src/file.c&line=0&character=0",
    )
    .await;
    assert_error_envelope(sat_status, &sat_error, 503, "busy");
    assert!(
        sat_error["error"].as_str().unwrap().contains("saturated"),
        "{sat_error}"
    );
    let admission_after_saturated = service.admission_stats();
    assert!(service.status().queue_saturated_rejections_total > saturated_before);
    assert_eq!(
        admission_after_saturated.executions_started_total,
        admission_before_saturated.executions_started_total
    );

    release_holder.send(()).unwrap();
    let holder_response = holder.await.unwrap().unwrap();
    drop(holder_response);
    let (queued_status, _, queued_payload, _) = queued_a.await.unwrap();
    assert_eq!(queued_status, 200, "{queued_payload}");
    assert_file_generation(&queued_payload, &fx.gen_a, &lines_a);

    // New no-pin requests see default B; explicit pins still select A/B.
    let (status, _, now_b, _) = http_json(port, "GET", "/api/v1/file?path=src/file.c").await;
    assert_eq!(status, 200);
    assert_file_generation(&now_b, &fx.gen_b, &lines_b);
    let (status, _, pin_a, _) = http_json(
        port,
        "GET",
        &format!(
            "/api/v1/file?path={}&snapshot_id={}",
            query_encode(TARGET),
            fx.gen_a
        ),
    )
    .await;
    assert_eq!(status, 200);
    assert_file_generation(&pin_a, &fx.gen_a, &lines_a);

    // No idle connection: an external checkout occupies A's single
    // connection; the HTTP request gets typed busy capacity failure without
    // preemption, and succeeds once the checkout is dropped.
    let prepared_a = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let checkout = prepared_a.acquire_checkout().unwrap();
    let admission_before_no_idle = service.admission_stats();
    let (status, _, error, _) = http_json(
        port,
        "GET",
        &format!(
            "/api/v1/file?path={}&snapshot_id={}",
            query_encode(TARGET),
            fx.gen_a
        ),
    )
    .await;
    assert_error_envelope(status, &error, 503, "busy");
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("idle SQLite connection"),
        "{error}"
    );
    assert!(
        service.admission_stats().executions_never_started_total
            > admission_before_no_idle.executions_never_started_total
    );
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_b.as_str())
    );
    drop(checkout);
    drop(prepared_a);
    let (status, _, recovered, _) = http_json(
        port,
        "GET",
        &format!(
            "/api/v1/file?path={}&snapshot_id={}",
            query_encode(TARGET),
            fx.gen_a
        ),
    )
    .await;
    assert_eq!(status, 200);
    assert_file_generation(&recovered, &fx.gen_a, &lines_a);

    // Per-generation connection cap: holding B's only checkout makes B HTTP
    // busy typed while A remains independently serviceable (no connection
    // stealing across generations), and B recovers after drop.
    let prepared_b = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_b.clone()))
        .unwrap();
    let checkout_b = prepared_b.acquire_checkout().unwrap();
    let (status, _, payload_a, _) = http_json(
        port,
        "GET",
        &format!(
            "/api/v1/file?path={}&snapshot_id={}",
            query_encode(TARGET),
            fx.gen_a
        ),
    )
    .await;
    assert_eq!(status, 200, "{payload_a}");
    assert_file_generation(&payload_a, &fx.gen_a, &lines_a);
    let (status, _, error, _) = http_json(
        port,
        "GET",
        &format!(
            "/api/v1/file?path={}&snapshot_id={}",
            query_encode(TARGET),
            fx.gen_b
        ),
    )
    .await;
    assert_error_envelope(status, &error, 503, "busy");
    assert!(error["error"]
        .as_str()
        .unwrap()
        .contains("idle SQLite connection"));
    drop(checkout_b);
    drop(prepared_b);
    let (status, _, payload_b, _) = http_json(
        port,
        "GET",
        &format!(
            "/api/v1/file?path={}&snapshot_id={}",
            query_encode(TARGET),
            fx.gen_b
        ),
    )
    .await;
    assert_eq!(status, 200, "{payload_b}");
    assert_file_generation(&payload_b, &fx.gen_b, &lines_b);

    // Concurrent A/B requests both succeed using their fixed pools.
    let url_a = format!(
        "/api/v1/file?path={}&snapshot_id={}",
        query_encode(TARGET),
        fx.gen_a
    );
    let url_b = format!(
        "/api/v1/file?path={}&snapshot_id={}",
        query_encode(TARGET),
        fx.gen_b
    );
    let concurrent_a = tokio::spawn(async move { http_json(port, "GET", &url_a).await });
    let concurrent_b = tokio::spawn(async move { http_json(port, "GET", &url_b).await });
    let (a_result, b_result) = tokio::join!(concurrent_a, concurrent_b);
    let (a_status, _, a_value, _) = a_result.unwrap();
    let (b_status, _, b_value, _) = b_result.unwrap();
    assert_eq!(a_status, 200, "{a_value}");
    assert_eq!(b_status, 200, "{b_value}");
    assert_file_generation(&a_value, &fx.gen_a, &lines_a);
    assert_file_generation(&b_value, &fx.gen_b, &lines_b);
    server.abort();

    // No initialized default + explicitly pinned nonresident generation both
    // fail typed without fallback or load attempts.
    let uninitialized = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(1)),
    )
    .unwrap();
    let (uninitialized_port, uninitialized_server) =
        start_retained_http(Arc::clone(&uninitialized)).await;
    let (status, _, error, _) =
        http_json(uninitialized_port, "GET", "/api/v1/file?path=src/file.c").await;
    assert_error_envelope(status, &error, 503, "busy");
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("no default generation is initialized"),
        "{error}"
    );
    let (status, _, error, _) = http_json(
        uninitialized_port,
        "GET",
        &format!(
            "/api/v1/file?path={}&snapshot_id={}",
            query_encode(TARGET),
            fx.gen_a
        ),
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    assert_eq!(uninitialized.registry_status().load_attempts_total, 0);
    uninitialized_server.abort();

    // Queue timeout with a separate service on the same real fixture:
    // worker occupied, short queue timeout -> typed 503 busy, no fallback.
    let timeout_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_millis(120)),
    )
    .unwrap();
    drop(timeout_service.initialize_default(&fx.gen_a).unwrap());
    let (timeout_port, timeout_server) = start_retained_http(Arc::clone(&timeout_service)).await;
    let (timeout_holder, timeout_release) =
        start_blocking_holder(&timeout_service, RequestGenerationSelector::Default).await;
    let (status, _, error, _) =
        http_json(timeout_port, "GET", "/api/v1/file?path=src/file.c").await;
    assert_error_envelope(status, &error, 503, "busy");
    assert!(
        error["error"].as_str().unwrap().contains("exceeded"),
        "{error}"
    );
    assert!(timeout_service.admission_stats().queue_timeouts_total >= 1);
    assert_eq!(
        timeout_service
            .registry_status()
            .default_generation
            .as_deref(),
        Some(fx.gen_a.as_str())
    );
    timeout_release.send(()).unwrap();
    let timeout_holder_response = timeout_holder.await.unwrap().unwrap();
    drop(timeout_holder_response);
    let (status, _, recovered, _) =
        http_json(timeout_port, "GET", "/api/v1/file?path=src/file.c").await;
    assert_eq!(status, 200);
    assert_file_generation(&recovered, &fx.gen_a, &lines_a);
    timeout_server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_body_gate_cross_generation_drain_head_and_client_rst_release() {
    let fx = Fixture::new();
    let lines_b = fx.expected_lines(&fx.commit_b);
    let lines_c = fx.expected_lines(&fx.commit_c);
    let big_lines_a = fx.expected_big_lines(&fx.commit_a);
    let target_big = format!("/api/v1/file?path={}", query_encode(BIG));

    // Round 1: real TCP default-A BIG response produces its first real body
    // frame, waits at a deterministic gate, default switches A->B, then the
    // response drains completely, independent HEADs do not hold ownership,
    // and A can be released so C can load.
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let gate = BodyGate::new();
    let app = retained_file_xref_router(Arc::clone(&service)).layer(
        axum::middleware::from_fn_with_state(gate.clone(), gate_big_response_first_frame),
    );
    let (port, server) = start_router(app).await;

    let mut client = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let request = format!(
        "GET {target_big} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    client.write_all(request.as_bytes()).await.unwrap();
    client.flush().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
        .await
        .expect("original response body must produce its first frame at the gate");
    let stats = service.admission_stats();
    assert_eq!(stats.in_flight_now, 0);
    assert_eq!(stats.executing_now, 0);

    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let (status, _, now_b, _) = http_json(port, "GET", "/api/v1/file?path=src/file.c").await;
    assert_eq!(status, 200, "{now_b}");
    assert_file_generation(&now_b, &fx.gen_b, &lines_b);
    let release_error = service.release_resident(&fx.gen_a).unwrap_err();
    assert!(matches!(
        release_error,
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    let pin_error = service.pin_generation(&fx.gen_c).unwrap_err();
    assert!(matches!(
        pin_error,
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));

    gate.resume.notify_one();
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(15), client.read_to_end(&mut raw))
        .await
        .expect("gated response drain must complete")
        .unwrap();
    let (status, headers, body) = parse_http_response("GET", &raw);
    assert_eq!(status, 200);
    let payload: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(payload["snapshot_id"], fx.gen_a);
    assert_eq!(payload["path"], BIG);
    assert_eq!(payload["lines"], json!(big_lines_a));
    assert_eq!(
        payload["total_lines"].as_u64(),
        Some(big_lines_a.len() as u64)
    );
    let content_length = header_value(&headers, "content-length")
        .expect("GET content-length")
        .parse::<usize>()
        .unwrap();
    assert_eq!(content_length, body.len());

    // Independent HEAD success/error: same status/content-length, empty body,
    // never gated (HEAD is not GET), and do not keep A ownership after drain.
    let head_ok = http_raw(
        port,
        "HEAD",
        &format!("{target_big}&snapshot_id={}", fx.gen_a),
    )
    .await;
    assert_eq!(head_ok.0, 200);
    assert!(head_ok.2.is_empty());
    assert_eq!(
        header_value(&head_ok.1, "content-length"),
        Some(content_length.to_string().as_str())
    );
    let head_err = http_raw(
        port,
        "HEAD",
        &format!("{target_big}&snapshot_id=missing-generation"),
    )
    .await;
    assert_eq!(head_err.0, 409);
    assert!(head_err.2.is_empty());

    wait_until(
        Duration::from_secs(10),
        || matches!(service.release_resident(&fx.gen_a), Ok(true)),
        "A release after gated body drain and HEADs",
    )
    .await;
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, payload_c, _) = http_json(
        port,
        "GET",
        &format!(
            "/api/v1/file?path={}&snapshot_id={}",
            query_encode(TARGET),
            fx.gen_c
        ),
    )
    .await;
    assert_eq!(status, 200, "{payload_c}");
    assert_file_generation(&payload_c, &fx.gen_c, &lines_c);
    assert_eq!(
        fs::read(fx.index.join("CURRENT")).unwrap(),
        fx.current_before
    );
    assert_eq!(fingerprint_tree(&fx.index), fx.baseline_fingerprint);
    server.abort();

    // Round 2: same deterministic body gate, but the real TCP client aborts
    // with an abortive close (zero linger RST) while the frame is still gated
    // and never resumed. Bounded wait must observe A ownership released so C
    // can be loaded, with no writes to CURRENT/main index files.
    let rst_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(rst_service.initialize_default(&fx.gen_a).unwrap());
    drop(rst_service.pin_generation(&fx.gen_b).unwrap());
    let rst_gate = BodyGate::new();
    let rst_app = retained_file_xref_router(Arc::clone(&rst_service)).layer(
        axum::middleware::from_fn_with_state(rst_gate.clone(), gate_big_response_first_frame),
    );
    let (rst_port, rst_server) = start_router(rst_app).await;
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_zero_linger().unwrap();
    let mut rst_client = socket
        .connect(format!("127.0.0.1:{rst_port}").parse().unwrap())
        .await
        .unwrap();
    let request = format!(
        "GET {target_big} HTTP/1.1\r\nHost: 127.0.0.1:{rst_port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    rst_client.write_all(request.as_bytes()).await.unwrap();
    rst_client.flush().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), rst_gate.entered.notified())
        .await
        .expect("round2 original response body must produce its first frame");
    rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let release_error = rst_service.release_resident(&fx.gen_a).unwrap_err();
    assert!(matches!(
        release_error,
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after zero-linger client RST at body gate",
    )
    .await;
    drop(rst_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, payload_c, _) = http_json(
        rst_port,
        "GET",
        &format!(
            "/api/v1/file?path={}&snapshot_id={}",
            query_encode(TARGET),
            fx.gen_c
        ),
    )
    .await;
    assert_eq!(status, 200, "{payload_c}");
    assert_file_generation(&payload_c, &fx.gen_c, &lines_c);
    assert_eq!(
        fs::read(fx.index.join("CURRENT")).unwrap(),
        fx.current_before
    );
    assert_eq!(fingerprint_tree(&fx.index), fx.baseline_fingerprint);
    rst_server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_response_and_external_holder_keep_lease_until_dropped_then_c_can_load() {
    let fx = Fixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) = start_retained_http(Arc::clone(&service)).await;
    let lines_c = fx.expected_lines(&fx.commit_c);

    // External RetainedResponse holder keeps B resident; release is fail
    // closed until the holder drops, then C can be loaded.
    let held_b = service
        .file_window_json(
            RequestGenerationSelector::Pinned(fx.gen_b.clone()),
            TARGET,
            None,
            None,
        )
        .await
        .unwrap();
    let release_error = service.release_resident(&fx.gen_b).unwrap_err();
    assert!(matches!(
        release_error,
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(held_b);
    assert!(service.release_resident(&fx.gen_b).unwrap());
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, payload_c, _) = http_json(
        port,
        "GET",
        &format!(
            "/api/v1/file?path={}&snapshot_id={}",
            query_encode(TARGET),
            fx.gen_c
        ),
    )
    .await;
    assert_eq!(status, 200, "{payload_c}");
    assert_file_generation(&payload_c, &fx.gen_c, &lines_c);
    // Wait for normal response body completion to release its ownership,
    // then release C and load B again for the unfinished raw TCP response.
    wait_until(
        Duration::from_secs(5),
        || matches!(service.release_resident(&fx.gen_c), Ok(true)),
        "C release after completed HTTP response",
    )
    .await;
    drop(service.pin_generation(&fx.gen_b).unwrap());
    wait_until(
        Duration::from_secs(5),
        || {
            let stats = service.admission_stats();
            stats.in_flight_now == 0 && stats.executing_now == 0
        },
        "admission idle before big response",
    )
    .await;

    // In-process HTTP Response ownership: an unpolled response body still
    // owns the prepared B response/lease until the Response/Body is dropped.
    let target = format!(
        "/api/v1/file?path={}&snapshot_id={}",
        query_encode(BIG),
        fx.gen_b
    );
    let app = retained_file_xref_router(Arc::clone(&service));
    let held_response = app
        .clone()
        .oneshot(Request::builder().uri(&target).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(held_response.status(), 200);
    let release_error = service.release_resident(&fx.gen_b).unwrap_err();
    assert!(matches!(
        release_error,
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(held_response);

    // Real TCP normal completion: read the complete owned B response, verify
    // it, then release B only after the body finished and its guard dropped.
    let (status, _, payload_b, body_b) = http_json(port, "GET", &target).await;
    assert_eq!(status, 200, "{payload_b}");
    assert_eq!(payload_b["snapshot_id"], fx.gen_b);
    assert_eq!(payload_b["path"], BIG);
    assert!(!body_b.is_empty());
    wait_until(
        Duration::from_secs(10),
        || matches!(service.release_resident(&fx.gen_b), Ok(true)),
        "B release after completed real TCP response",
    )
    .await;
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, payload_c, _) = http_json(
        port,
        "GET",
        &format!(
            "/api/v1/file?path={}&snapshot_id={}",
            query_encode(TARGET),
            fx.gen_c
        ),
    )
    .await;
    assert_eq!(status, 200, "{payload_c}");
    assert_file_generation(&payload_c, &fx.gen_c, &lines_c);
    assert_eq!(
        fs::read(fx.index.join("CURRENT")).unwrap(),
        fx.current_before
    );
    assert_eq!(fingerprint_tree(&fx.index), fx.baseline_fingerprint);
    server.abort();
}
