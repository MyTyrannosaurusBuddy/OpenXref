//! #200: opt-in retained fixed-generation GET /api/v1/search HTTP adapter
//! over real Git A/B/C fixtures, raw `git show` content oracle, single-generation
//! default HTTP byte parity, deterministic ownership/admission barriers and
//! read-only fingerprint checks.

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

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::SearcherPool;
use xref_index::{PoolRegistryError, RetainedPoolRegistryOptions};
use xref_server::{
    retained_file_xref_history_refs_blame_router,
    retained_file_xref_history_refs_blame_search_router,
    retained_file_xref_history_refs_blame_search_router_with_deadline,
    retained_file_xref_history_refs_router, retained_file_xref_history_router,
    retained_file_xref_router, FileHistoryPagesOptions, RequestGenerationSelector, RetainedService,
    RetainedServiceError, RetainedServiceOptions,
};

const SEARCH_ROUTE: &str = "/api/v1/search";
const ALPHA_PATH: &str = "src/alpha.c";
const DENSE_PATH: &str = "src/dense.txt";
const FILTER_PATH: &str = "src/filter_one.txt";
const GEN_PATH: &str = "src/gen_a.txt";
const MANY_PATH: &str = "src/many.txt";
const UNICODE_PATH: &str = "src/unicode 中文 😀 空格+100%.txt";
const ALL_PATHS: [&str; 6] = [
    ALPHA_PATH,
    DENSE_PATH,
    FILTER_PATH,
    GEN_PATH,
    MANY_PATH,
    UNICODE_PATH,
];
const DENSE_LINE: &str = "dense_needle\n";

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
        &["config", "user.email", "retained-search@example.com"],
    );
    git(root, &["config", "user.name", "Retained Search Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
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

fn build_generation(repo: &Path, index: &Path) -> (String, Value) {
    let report = build_index(&IndexOptions::new(repo, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    let generation = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let manifest = serde_json::from_slice(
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
            if byte.is_ascii_alphanumeric() || b"-_.~/".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

fn search_url(
    snapshot_id: Option<&str>,
    q: &str,
    limit: Option<usize>,
    offset: Option<usize>,
    extra: &str,
) -> String {
    let mut url = format!("{SEARCH_ROUTE}?q={}", query_encode(q));
    if let Some(snapshot_id) = snapshot_id {
        url.push_str(&format!("&snapshot_id={}", query_encode(snapshot_id)));
    }
    if let Some(limit) = limit {
        url.push_str(&format!("&limit={limit}"));
    }
    if let Some(offset) = offset {
        url.push_str(&format!("&offset={offset}"));
    }
    url.push_str(extra);
    url
}

struct SearchFixture {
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

impl SearchFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        init_repo(&repo);
        let dense: String = (0..501).map(|_| DENSE_LINE).collect();
        let alpha_a = "// 前言 😀\r\nint oracle_needle(void) { return 1; }\r\nint tail(void) { return oracle_regex42; }\n";
        let unicode = "标题 😀 oracle_needle 中文\r\n第二行 😀😀 oracle_needle end\r\n";
        let filter = "oracle_needle\n";
        let many_a =
            "A0 page_needle\nA1 page_needle\nA2 page_needle\nA3 page_needle\nA4 page_needle\n";
        let many_b = "B0 page_needle\nB1 page_needle\nB2 page_needle\n";
        let many_c = "C0 page_needle\n";
        write(&repo, ALPHA_PATH, alpha_a);
        write(&repo, DENSE_PATH, &dense);
        write(&repo, FILTER_PATH, filter);
        write(&repo, GEN_PATH, "gen_marker_a\n");
        write(&repo, MANY_PATH, many_a);
        write(&repo, UNICODE_PATH, unicode);
        let commit_a = commit_all(&repo, "A base search fixture");
        let (gen_a, manifest_a) = build_generation(&repo, &index);
        assert_eq!(manifest_a["source_revision"]["commit"], commit_a.as_str());
        std::thread::sleep(Duration::from_millis(15));

        write(&repo, GEN_PATH, "gen_marker_b\n");
        write(&repo, MANY_PATH, many_b);
        let commit_b = commit_all(&repo, "B change generation marker and page fixture");
        let (gen_b, manifest_b) = build_generation(&repo, &index);
        assert_eq!(manifest_b["source_revision"]["commit"], commit_b.as_str());
        assert_ne!(gen_a, gen_b);
        std::thread::sleep(Duration::from_millis(15));

        write(&repo, GEN_PATH, "gen_marker_c\n");
        write(&repo, MANY_PATH, many_c);
        let commit_c = commit_all(&repo, "C change generation marker and page fixture");
        let (gen_c, manifest_c) = build_generation(&repo, &index);
        assert_eq!(manifest_c["source_revision"]["commit"], commit_c.as_str());
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_a, gen_c);
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), commit_c);

        // Dirty/untracked worktree must never appear in any indexed snapshot.
        write(
            &repo,
            ALPHA_PATH,
            "// dirty dirty_marker\nint dirty_needle(void) { return 0; }\n",
        );
        write(
            &repo,
            "src/dirty_untracked.txt",
            "dirty_marker dirty page_needle oracle_needle\n",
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

    fn raw_blob(&self, gen: &str, path: &str) -> String {
        let commit = self.commit_for(gen);
        let output = Command::new("git")
            .current_dir(&self.repo)
            .args([
                "-c",
                "core.quotepath=false",
                "show",
                &format!("{commit}:{path}"),
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git show {commit}:{path} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    fn blobs(&self, gen: &str) -> Vec<(&'static str, String)> {
        ALL_PATHS
            .iter()
            .map(|path| (*path, self.raw_blob(gen, path)))
            .collect()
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

async fn start_default_search_http(
    index: &Path,
    generation: &str,
) -> (u16, tokio::task::JoinHandle<()>) {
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

fn assert_search_shape(body: &Value) {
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
            "full_scan",
            "hits",
            "next_offset",
            "scanned_files",
            "snapshot_id",
            "truncated"
        ],
        "{body}"
    );
    for hit in body["hits"].as_array().unwrap() {
        let hit = hit
            .as_object()
            .unwrap_or_else(|| panic!("not hit object: {hit}"));
        let mut keys: Vec<&str> = hit.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "end_byte",
                "end_character",
                "end_line",
                "highlight_end",
                "highlight_start",
                "kind",
                "path",
                "start_byte",
                "start_character",
                "start_line",
                "text"
            ],
            "{hit:?}"
        );
    }
}

fn hit_from_bytes(path: &str, content: &str, start: usize, end: usize, expected: &str) -> Value {
    let bytes = content.as_bytes();
    assert!(start < end && end <= bytes.len());
    assert!(content.is_char_boundary(start));
    assert!(content.is_char_boundary(end));
    assert_eq!(&content[start..end], expected);
    let line_start = content[..start]
        .rfind('\n')
        .map(|index| index + 1)
        .unwrap_or(0);
    let line = content[..start]
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count() as u64;
    let line_end = content[start..]
        .find('\n')
        .map(|index| start + index)
        .unwrap_or(content.len());
    let raw_line = &content[line_start..line_end];
    let line_text = raw_line.trim_end_matches(['\n', '\r']);
    let snippet_line = line_text.trim_end();
    let end_line = content[..end].bytes().filter(|byte| *byte == b'\n').count() as u64;
    assert_eq!(line, end_line, "fixture matches must stay on one line");
    let rel_start = start - line_start;
    let rel_end = end - line_start;
    assert!(rel_end <= snippet_line.len());
    let start_character = content[line_start..start].encode_utf16().count() as u64;
    let end_character = content[line_start..end].encode_utf16().count() as u64;
    let highlight_start = if rel_start < rel_end {
        Some(snippet_line[..rel_start].encode_utf16().count() as u64)
    } else {
        None
    };
    let highlight_end = if rel_start < rel_end {
        Some(snippet_line[..rel_end].encode_utf16().count() as u64)
    } else {
        None
    };
    assert!(highlight_start.is_some());
    json!({
        "path": path,
        "kind": "match",
        "text": snippet_line,
        "start_byte": start as u64,
        "end_byte": end as u64,
        "start_line": line,
        "start_character": start_character,
        "end_line": end_line,
        "end_character": end_character,
        "highlight_start": highlight_start,
        "highlight_end": highlight_end,
    })
}

fn expected_literal_hits(
    blobs: &[(&'static str, String)],
    literal: &str,
    allowed: impl Fn(&str) -> bool,
) -> Vec<Value> {
    assert!(!literal.is_empty());
    let mut out = Vec::new();
    for (path, content) in blobs {
        if !allowed(path) {
            continue;
        }
        let mut from = 0usize;
        while let Some(relative) = content[from..].find(literal) {
            let start = from + relative;
            let end = start + literal.len();
            out.push(hit_from_bytes(path, content, start, end, literal));
            from = end;
        }
    }
    out
}

fn blob<'a>(blobs: &'a [(&'static str, String)], path: &str) -> &'a str {
    &blobs
        .iter()
        .find(|(candidate, _)| *candidate == path)
        .unwrap_or_else(|| panic!("missing fixture blob {path}"))
        .1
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

async fn gate_search_body_first_frame(
    AxumState(gate): AxumState<BodyGate>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let gate_this = request.method() == axum::http::Method::GET
        && request.uri().path() == SEARCH_ROUTE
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_search_fixed_generations_oracle_pages_routes_and_parity() {
    let fx = SearchFixture::new();

    // Existing four retained constructors keep their exact route sets: search
    // is not mounted on any of them.
    for (label, app) in [
        (
            "file_xref",
            retained_file_xref_router(
                RetainedService::new(
                    &fx.index,
                    &fx.repo,
                    service_options(1, 1, Duration::from_secs(2)),
                )
                .unwrap(),
            ),
        ),
        (
            "file_xref_history",
            retained_file_xref_history_router(
                RetainedService::new(
                    &fx.index,
                    &fx.repo,
                    service_options(1, 1, Duration::from_secs(2)),
                )
                .unwrap(),
            ),
        ),
        (
            "file_xref_history_refs",
            retained_file_xref_history_refs_router(
                RetainedService::new(
                    &fx.index,
                    &fx.repo,
                    service_options(1, 1, Duration::from_secs(2)),
                )
                .unwrap(),
            ),
        ),
        (
            "file_xref_history_refs_blame",
            retained_file_xref_history_refs_blame_router(
                RetainedService::new(
                    &fx.index,
                    &fx.repo,
                    service_options(1, 1, Duration::from_secs(2)),
                )
                .unwrap(),
            ),
        ),
    ] {
        let status = oneshot_status(
            app,
            "GET",
            &search_url(None, "oracle_needle", Some(1), None, ""),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{label}");
    }

    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());

    // New constructor keeps the five existing retained routes and adds the
    // GET-only search route (unmounted paths stay 404).
    for (label, uri, expected) in [
        (
            "file mounted",
            format!("/api/v1/file?path=src/alpha.c&snapshot_id={}", fx.gen_a),
            StatusCode::OK,
        ),
        (
            "xref mounted",
            format!(
                "/api/v1/xref?path=src/alpha.c&line=0&character=0&snapshot_id={}",
                fx.gen_a
            ),
            StatusCode::OK,
        ),
        (
            "refs mounted",
            "/api/v1/refs?symbol_id=abc".to_string(),
            StatusCode::BAD_REQUEST,
        ),
        (
            "blame mounted",
            "/api/v1/file/blame?path=src/alpha.c".to_string(),
            StatusCode::BAD_REQUEST,
        ),
        (
            "history mounted",
            "/api/v1/file/history/pages".to_string(),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let status = oneshot_status(
            retained_file_xref_history_refs_blame_search_router(Arc::clone(&service)),
            "GET",
            &uri,
        )
        .await;
        assert_eq!(status, expected, "{label}");
    }
    assert_eq!(
        oneshot_status(
            retained_file_xref_history_refs_blame_search_router(Arc::clone(&service)),
            "GET",
            "/api/v1/health",
        )
        .await,
        StatusCode::NOT_FOUND
    );

    let (port, server) = start_router(retained_file_xref_history_refs_blame_search_router(
        Arc::clone(&service),
    ))
    .await;
    let (default_a_port, default_a) = start_default_search_http(&fx.index, &fx.gen_a).await;
    let (default_b_port, default_b) = start_default_search_http(&fx.index, &fx.gen_b).await;

    // CURRENT is a tombstone during all request paths: no retained search or
    // route may read or rewrite CURRENT.
    let tombstone = b"gen-current-tombstone-must-never-be-read\n";
    fs::write(fx.index.join("CURRENT"), tombstone).unwrap();

    let blobs_a = fx.blobs(&fx.gen_a);
    let blobs_b = fx.blobs(&fx.gen_b);
    for (gen, blobs, default_port) in [
        (fx.gen_a.as_str(), &blobs_a, default_a_port),
        (fx.gen_b.as_str(), &blobs_b, default_b_port),
    ] {
        // Literal CJK/emoji/CRLF oracle with exact raw Git blob bytes and
        // UTF-16 coordinates; byte-for-byte default single-generation parity.
        for literal in ["oracle_needle", "😀", "中文"] {
            let url = search_url(Some(gen), &format!("case:yes {literal}"), None, None, "");
            let (status, payload, _) = parity_get(port, default_port, &url).await;
            assert_eq!(status, 200, "{url}: {payload}");
            assert_search_shape(&payload);
            assert_eq!(payload["snapshot_id"], gen);
            let expected = expected_literal_hits(blobs, literal, |_| true);
            assert!(!expected.is_empty(), "{literal}");
            assert_eq!(payload["hits"], json!(expected), "{url}");
            assert_eq!(payload["complete"], true, "{url}");
            assert_eq!(payload["truncated"], false, "{url}");
            assert_eq!(payload["next_offset"], Value::Null, "{url}");
        }

        // Regex literal with case-sensitive exact matched bytes.
        let url = search_url(Some(gen), "case:yes /oracle_regex[0-9]+/", None, None, "");
        let (status, payload, _) = parity_get(port, default_port, &url).await;
        assert_eq!(status, 200, "{payload}");
        assert_search_shape(&payload);
        let alpha = blob(blobs, ALPHA_PATH);
        let regex_start = alpha.find("oracle_regex42").unwrap();
        let regex_hit = hit_from_bytes(
            ALPHA_PATH,
            alpha,
            regex_start,
            regex_start + "oracle_regex42".len(),
            "oracle_regex42",
        );
        assert_eq!(payload["hits"], json!([regex_hit]));

        // File filter positive and negated path filter.
        for (q, allowed_filter) in [
            (
                "case:yes oracle_needle file:filter_one",
                Some("src/filter_one.txt"),
            ),
            ("case:yes oracle_needle -file:filter_one", None),
        ] {
            let url = search_url(Some(gen), q, None, None, "");
            let (status, payload, _) = parity_get(port, default_port, &url).await;
            assert_eq!(status, 200, "{url}: {payload}");
            assert_search_shape(&payload);
            let expected =
                expected_literal_hits(blobs, "oracle_needle", |path| match allowed_filter {
                    Some(only) => path == only,
                    None => path != "src/filter_one.txt",
                });
            assert!(!expected.is_empty());
            assert_eq!(payload["hits"], json!(expected), "{url}");
        }

        // Unknown query/no-hit is a valid complete empty result.
        let url = search_url(Some(gen), "zzzz_no_such_token_9f3a", None, None, "");
        let (status, payload, _) = parity_get(port, default_port, &url).await;
        assert_eq!(status, 200, "{payload}");
        assert_search_shape(&payload);
        assert_eq!(payload["hits"], json!([]));
        assert_eq!(payload["complete"], true);
        assert_eq!(payload["truncated"], false);
        assert_eq!(payload["next_offset"], Value::Null);

        // Full result and offset pagination are a stable prefix with exact
        // next_offset/complete/truncated last-page semantics.
        let expected_page = expected_literal_hits(blobs, "page_needle", |_| true);
        let expected_pages: Vec<(usize, usize, Option<usize>, bool, bool)> =
            if gen == fx.gen_a.as_str() {
                vec![
                    (0, 2, Some(2), false, true),
                    (2, 2, Some(4), false, false),
                    (4, 1, None, true, false),
                ]
            } else {
                vec![(0, 2, Some(2), false, false), (2, 1, None, true, false)]
            };
        let mut collected = Vec::new();
        for (offset, count, next_offset, complete, truncated) in expected_pages {
            let url = search_url(Some(gen), "case:yes page_needle", Some(2), Some(offset), "");
            let (status, payload, _) = parity_get(port, default_port, &url).await;
            assert_eq!(status, 200, "{url}: {payload}");
            assert_search_shape(&payload);
            let hits = payload["hits"].as_array().unwrap();
            assert_eq!(hits.len(), count, "{url}");
            assert_eq!(
                payload["hits"],
                json!(expected_page[offset..offset + count]),
                "{url}"
            );
            assert_eq!(
                payload["next_offset"],
                next_offset.map(|value| json!(value)).unwrap_or(Value::Null),
                "{url}"
            );
            assert_eq!(payload["complete"], complete, "{url}");
            assert_eq!(payload["truncated"], truncated, "{url}");
            collected.extend(hits.iter().cloned());
        }
        assert_eq!(collected.len(), expected_page.len());
        assert_eq!(json!(collected), json!(expected_page));
    }

    // Dense single-file 500-match cap: exact boundary returns 100 remaining
    // hits with truncated=true, complete=false, next_offset=null; parities
    // with default single-generation HTTP.
    let dense = blob(&blobs_a, DENSE_PATH);
    let dense_expected: Vec<Value> = (400..500)
        .map(|line| {
            let start = line * DENSE_LINE.len();
            hit_from_bytes(
                DENSE_PATH,
                dense,
                start,
                start + "dense_needle".len(),
                "dense_needle",
            )
        })
        .collect();
    let dense_url = search_url(
        Some(&fx.gen_a),
        "case:yes dense_needle",
        Some(200),
        Some(400),
        "",
    );
    let (status, dense_payload, _) = parity_get(port, default_a_port, &dense_url).await;
    assert_eq!(status, 200, "{dense_payload}");
    assert_search_shape(&dense_payload);
    assert_eq!(dense_payload["hits"], json!(dense_expected));
    assert_eq!(dense_payload["complete"], false);
    assert_eq!(dense_payload["truncated"], true);
    assert_eq!(dense_payload["next_offset"], Value::Null);

    // Default no-pin captures current default; explicit pinned A stays A
    // after default switch; continuing A's offset pagination differs from B's
    // stateless no-pin pagination.
    let (status, p_no_pin_a, _) = parity_get(
        port,
        default_a_port,
        &search_url(None, "case:yes page_needle", Some(2), Some(0), ""),
    )
    .await;
    assert_eq!(status, 200, "{p_no_pin_a}");
    assert_eq!(p_no_pin_a["snapshot_id"], fx.gen_a);
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();

    let (status, p_no_pin_b, _) = parity_get(
        port,
        default_b_port,
        &search_url(None, "case:yes page_needle", Some(2), Some(0), ""),
    )
    .await;
    assert_eq!(status, 200, "{p_no_pin_b}");
    assert_eq!(p_no_pin_b["snapshot_id"], fx.gen_b);

    let expected_a = expected_literal_hits(&blobs_a, "page_needle", |_| true);
    let expected_b = expected_literal_hits(&blobs_b, "page_needle", |_| true);
    let (status, a_page2, _) = parity_get(
        port,
        default_a_port,
        &search_url(
            Some(&fx.gen_a),
            "case:yes page_needle",
            Some(2),
            Some(2),
            "",
        ),
    )
    .await;
    assert_eq!(status, 200, "{a_page2}");
    assert_eq!(a_page2["snapshot_id"], fx.gen_a);
    assert_eq!(a_page2["hits"], json!(expected_a[2..4]));
    assert_eq!(a_page2["next_offset"], 4);

    let (status, b_page2, _) = parity_get(
        port,
        default_b_port,
        &search_url(None, "case:yes page_needle", Some(2), Some(2), ""),
    )
    .await;
    assert_eq!(status, 200, "{b_page2}");
    assert_eq!(b_page2["snapshot_id"], fx.gen_b);
    assert_eq!(b_page2["hits"], json!(expected_b[2..3]));
    assert_eq!(b_page2["next_offset"], Value::Null);
    assert_ne!(a_page2, b_page2);

    // Generation marker differences: A/B/C markers stay in their generations,
    // dirty/untracked worktree markers never appear, and C is never cold-loaded
    // by a request.
    let marker_url_a = search_url(Some(&fx.gen_a), "case:yes gen_marker_a", None, None, "");
    let (status, marker_a, _) = parity_get(port, default_a_port, &marker_url_a).await;
    assert_eq!(status, 200, "{marker_a}");
    assert_eq!(marker_a["hits"].as_array().unwrap().len(), 1);
    assert_eq!(marker_a["hits"][0]["path"], GEN_PATH);
    let marker_url_b = search_url(Some(&fx.gen_b), "case:yes gen_marker_b", None, None, "");
    let (status, marker_b, _) = parity_get(port, default_b_port, &marker_url_b).await;
    assert_eq!(status, 200, "{marker_b}");
    assert_eq!(marker_b["hits"].as_array().unwrap().len(), 1);
    let marker_url_a_in_b = search_url(Some(&fx.gen_b), "case:yes gen_marker_a", None, None, "");
    let (status, no_a_in_b, _) = parity_get(port, default_b_port, &marker_url_a_in_b).await;
    assert_eq!(status, 200, "{no_a_in_b}");
    assert_eq!(no_a_in_b["hits"], json!([]));
    let (status, _, no_b_in_a, _) = http_json(
        port,
        "GET",
        &search_url(Some(&fx.gen_a), "case:yes gen_marker_b", None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{no_b_in_a}");
    assert_eq!(no_b_in_a["hits"], json!([]));
    for q in [
        "case:yes dirty_marker",
        "case:yes dirty_needle",
        "case:yes gen_marker_c",
        "case:yes C0 page_needle",
    ] {
        for gen in [&fx.gen_a, &fx.gen_b] {
            let url = search_url(Some(gen), q, None, None, "");
            let (status, payload, _) = parity_get(
                port,
                if gen == &fx.gen_a {
                    default_a_port
                } else {
                    default_b_port
                },
                &url,
            )
            .await;
            assert_eq!(status, 200, "{url}: {payload}");
            assert_eq!(payload["hits"], json!([]), "{url}");
        }
    }

    // Unknown pinned/invalid/non-resident pin: typed 409 snapshot_mismatch,
    // no fallback, no cold-load, no admission.
    let load_attempts_before = service.registry_status().load_attempts_total;
    for bad_pin in [
        "",
        "   ",
        &format!(" {} ", fx.gen_a),
        &fx.gen_c,
        "../gen",
        "/etc/passwd",
    ] {
        let stats_before = service.admission_stats();
        let url = search_url(Some(bad_pin), "case:yes oracle_needle", None, None, "");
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
        service
            .prepare_request(RequestGenerationSelector::Pinned(fx.gen_c.clone()))
            .unwrap_err(),
        RetainedServiceError::PinNotResident { .. }
    ));
    assert!(matches!(
        service.pin_generation(&fx.gen_c).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));

    // Extra unknown/malicious parameters are ignored exactly like default
    // search; no path/root probe or index escape is introduced.
    let base_url = search_url(Some(&fx.gen_a), "case:yes oracle_needle", Some(3), None, "");
    let (status, base_payload, base_body) = parity_get(port, default_a_port, &base_url).await;
    assert_eq!(status, 200, "{base_payload}");
    assert_search_shape(&base_payload);
    for extra in [
        "&future=1",
        "&future=1&future=2",
        "&path=../../etc/passwd",
        "&root=/etc/passwd",
        "&repo=/elsewhere",
        "&commit=deadbeef",
        "&budget=1&timeout=1",
        "&max%5Fbytes=1",
        "&deadline_ms=0&search_execution_deadline_ms=0",
    ] {
        let url = format!("{base_url}{extra}");
        let (status, payload, body) = parity_get(port, default_a_port, &url).await;
        assert_eq!(status, 200, "{url}: {payload}");
        assert_search_shape(&payload);
        assert_eq!(body, base_body, "{url}");
        assert_eq!(payload, base_payload, "{url}");
    }

    // Query validation/error priority parity with default single-generation.
    for url in [
        "/api/v1/search",
        "/api/v1/search?q=",
        "/api/v1/search?q=case%3Ayes%20oracle_needle&limit=abc",
        "/api/v1/search?q=case%3Ayes%20oracle_needle&limit=-1",
        "/api/v1/search?q=case%3Ayes%20oracle_needle&offset=10001",
        "/api/v1/search?q=case%3Ayes%20oracle_needle&offset=18446744073709551616",
        "/api/v1/search?q=case%3Ayes%20oracle_needle&limit=1&limit=2",
        "/api/v1/search?q=case%3Ayes%20oracle_needle&offset=1&offset=2",
        "/api/v1/search?q=sym%3Afoo",
        "/api/v1/search?q=file%3Aalpha",
        "/api/v1/search?q=%2Fhello(%3F%3Dx)%2F",
    ] {
        let (status, error, _) = parity_get(port, default_b_port, url).await;
        assert_error_envelope(status, &error, 400, "bad_request");
    }

    // limit clamps to 1..=200; offset=10000 legal empty last page.
    let (status, clamp_zero, _) = parity_get(
        port,
        default_b_port,
        &search_url(None, "case:yes page_needle", Some(0), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{clamp_zero}");
    assert_eq!(clamp_zero["hits"].as_array().unwrap().len(), 1);
    assert_eq!(clamp_zero["next_offset"], 1);
    let (status, clamp_max, _) = parity_get(
        port,
        default_b_port,
        &search_url(None, "case:yes page_needle", Some(999), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{clamp_max}");
    assert_eq!(clamp_max["hits"], json!(expected_b));
    assert_eq!(clamp_max["complete"], true);
    let (status, offset_limit, _) = parity_get(
        port,
        default_b_port,
        &search_url(None, "case:yes page_needle", None, Some(10000), ""),
    )
    .await;
    assert_eq!(status, 200, "{offset_limit}");
    assert_eq!(offset_limit["hits"], json!([]));
    assert_eq!(offset_limit["complete"], true);
    assert_eq!(offset_limit["truncated"], false);
    assert_eq!(offset_limit["next_offset"], Value::Null);

    // HEAD follows axum GET-only default fallback: same status/content-type/
    // content-length and empty body (success and error), not 405.
    for url in [
        search_url(Some(&fx.gen_a), "case:yes page_needle", Some(2), None, ""),
        "/api/v1/search".to_string(),
    ] {
        let (get_status, get_headers, get_body) = http_raw(port, "GET", &url).await;
        let (head_status, head_headers, head_body) = http_raw(port, "HEAD", &url).await;
        let (default_get_status, default_headers, _) = http_raw(default_a_port, "GET", &url).await;
        assert_eq!(head_status, get_status, "{url}");
        assert_eq!(head_status, default_get_status, "{url}");
        assert_eq!(head_body, b"", "{url}");
        assert_ne!(head_status, 405, "{url}");
        assert_eq!(
            header_value(&head_headers, "content-type"),
            Some("application/json")
        );
        assert_eq!(
            header_value(&head_headers, "content-type"),
            header_value(&get_headers, "content-type"),
            "{url}"
        );
        assert_eq!(
            header_value(&head_headers, "content-type"),
            header_value(&default_headers, "content-type"),
            "{url}"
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
                Some(get_body.len().to_string().as_str()),
                "{url}"
            );
        }
    }
    for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
        let (status, _headers, _body) = http_raw(
            port,
            method,
            &search_url(None, "oracle_needle", None, None, ""),
        )
        .await;
        assert_eq!(status, 405, "{method}");
    }
    let (not_found, _, _) = http_raw(port, "GET", "/api/v1/health").await;
    assert_eq!(not_found, 404);

    // Restore CURRENT and prove request paths never wrote index, CURRENT,
    // SQLite/packs or Git worktree/object store.
    fs::write(fx.index.join("CURRENT"), &fx.current_before).unwrap();
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(default_a).await;
    stop_router(default_b).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_search_zero_default_deadline_errors_and_no_default_behavior() {
    let fx = SearchFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());

    let (normal_port, normal_server) = start_router(
        retained_file_xref_history_refs_blame_search_router(Arc::clone(&service)),
    )
    .await;
    let (zero_port, zero_server) = start_router(
        retained_file_xref_history_refs_blame_search_router_with_deadline(
            Arc::clone(&service),
            Duration::ZERO,
        ),
    )
    .await;
    let (default_a_port, default_a) = start_default_search_http(&fx.index, &fx.gen_a).await;
    let (default_b_port, default_b) = start_default_search_http(&fx.index, &fx.gen_b).await;

    // Default constructor uses the existing 5s library deadline and behaves
    // exactly like default single-generation HTTP for normal searches.
    let normal_url = search_url(Some(&fx.gen_a), "case:yes oracle_needle", None, None, "");
    let (status, normal_payload, _) = parity_get(normal_port, default_a_port, &normal_url).await;
    assert_eq!(status, 200, "{normal_payload}");
    assert_search_shape(&normal_payload);
    assert_eq!(normal_payload["snapshot_id"], fx.gen_a);
    let (status, default_no_pin, _) = parity_get(
        normal_port,
        default_a_port,
        &search_url(None, "case:yes oracle_needle", None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{default_no_pin}");
    assert_eq!(default_no_pin["snapshot_id"], fx.gen_a);

    // Explicitly injected zero deadline: deterministic cooperative typed 504
    // from the started worker, no Retry-After, no cancellation counters, and
    // slot/checkout/lease fully recovered for normal router B afterward.
    let zero_url = search_url(Some(&fx.gen_a), "case:yes page_needle", Some(2), None, "");
    let before = service.admission_stats();
    let (status, headers, error, raw) = http_json(zero_port, "GET", &zero_url).await;
    assert_eq!(status, 504, "{error}");
    assert_error_envelope(status, &error, 504, "search_deadline_exceeded");
    assert_eq!(header_value(&headers, "retry-after"), None);
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json")
    );
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("deadline exceeded"),
        "{error}"
    );
    assert!(!raw.is_empty());
    let after = service.admission_stats();
    assert_eq!(
        after.executions_started_total,
        before.executions_started_total + 1
    );
    assert_eq!(
        after.executions_finished_total,
        before.executions_finished_total + 1
    );
    assert_eq!(
        after.executions_errored_total,
        before.executions_errored_total + 1
    );
    assert_eq!(
        after.executions_succeeded_total,
        before.executions_succeeded_total
    );
    assert_eq!(after.executing_now, 0);
    assert_eq!(after.in_flight_now, 0);
    assert_eq!(after.available_permits, 1);
    assert_eq!(after.search_cancelled_executions_total, 0);
    assert_eq!(after.search_cancelled_before_start_total, 0);
    assert_eq!(service.status().waiting_queued_requests, 0);
    assert_eq!(
        service
            .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
            .unwrap()
            .available_connections(),
        1
    );
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);

    // B is readable on the normal router after the started search was
    // deadline-aborted: worker slot, per-generation checkout and lease released.
    let b_url = search_url(Some(&fx.gen_b), "case:yes page_needle", Some(2), None, "");
    let (status, b_payload, _) = parity_get(normal_port, default_b_port, &b_url).await;
    assert_eq!(status, 200, "{b_payload}");
    assert_search_shape(&b_payload);
    assert_eq!(b_payload["snapshot_id"], fx.gen_b);
    let expected_b =
        expected_literal_hits(&blobs_placeholder(&fx, &fx.gen_b), "page_needle", |_| true);
    assert_eq!(b_payload["hits"], json!(expected_b[..2]));
    let (status, a_payload, _) = parity_get(normal_port, default_a_port, &normal_url).await;
    assert_eq!(status, 200, "{a_payload}");
    assert_eq!(a_payload["snapshot_id"], fx.gen_a);

    // Empty-candidate query still checks the deadline after candidate planning.
    let before_empty = service.admission_stats();
    let (status, headers, error, _) = http_json(
        zero_port,
        "GET",
        &search_url(
            Some(&fx.gen_a),
            "zzzz_no_such_candidate_9f3a",
            None,
            None,
            "",
        ),
    )
    .await;
    assert_eq!(status, 504, "{error}");
    assert_error_envelope(status, &error, 504, "search_deadline_exceeded");
    assert_eq!(header_value(&headers, "retry-after"), None);
    let after_empty = service.admission_stats();
    assert_eq!(
        after_empty.executions_started_total,
        before_empty.executions_started_total + 1
    );
    assert_eq!(
        after_empty.executions_finished_total,
        before_empty.executions_finished_total + 1
    );
    assert_eq!(after_empty.executing_now, 0);

    // Structural validation wins before the deadline: wrong/non-resident pins
    // stay 409 with zero admission; malformed/empty query and offset limit stay
    // 400 bad_request and match default HTTP bytes.
    let before_bad_pin = service.admission_stats();
    let (status, headers, error, _) = http_json(
        zero_port,
        "GET",
        &search_url(Some("wrong-pin"), "case:yes page_needle", None, None, ""),
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    assert_eq!(header_value(&headers, "retry-after"), None);
    let after_bad_pin = service.admission_stats();
    assert_eq!(
        after_bad_pin.executions_started_total,
        before_bad_pin.executions_started_total
    );
    assert_eq!(
        after_bad_pin.queue_entries_total,
        before_bad_pin.queue_entries_total
    );
    let (status, error, _) =
        parity_get(zero_port, default_a_port, "/api/v1/search?q=%2F%5B%2F").await;
    assert_error_envelope(status, &error, 400, "bad_request");
    let (status, error, _) = parity_get(
        zero_port,
        default_a_port,
        "/api/v1/search?q=case%3Ayes%20page_needle&offset=10001",
    )
    .await;
    assert_error_envelope(status, &error, 400, "bad_request");
    // Normal router still healthy after validation errors.
    let (status, recovered, _) = parity_get(normal_port, default_b_port, &b_url).await;
    assert_eq!(status, 200, "{recovered}");

    // No initialized default: no-pin uses PreparedRequest::Default semantics
    // and returns typed retryable 503 busy (Retry-After: 1) without admission,
    // cold-load or CURRENT read; explicit resident pin still works.
    let no_default = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(no_default.pin_generation(&fx.gen_a).unwrap());
    let (no_default_port, no_default_server) = start_router(
        retained_file_xref_history_refs_blame_search_router(Arc::clone(&no_default)),
    )
    .await;
    let load_attempts_before = no_default.registry_status().load_attempts_total;
    let (status, headers, error, _) = http_json(
        no_default_port,
        "GET",
        &search_url(None, "case:yes oracle_needle", None, None, ""),
    )
    .await;
    assert_error_envelope(status, &error, 503, "busy");
    assert_eq!(header_value(&headers, "retry-after"), Some("1"));
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("no default generation"),
        "{error}"
    );
    let nd_stats = no_default.admission_stats();
    assert_eq!(nd_stats.executions_started_total, 0);
    assert_eq!(nd_stats.queue_entries_total, 0);
    assert_eq!(
        no_default.registry_status().load_attempts_total,
        load_attempts_before
    );
    let (status, _, pinned_a, _) = http_json(
        no_default_port,
        "GET",
        &search_url(Some(&fx.gen_a), "case:yes oracle_needle", None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{pinned_a}");
    assert_search_shape(&pinned_a);
    assert_eq!(pinned_a["snapshot_id"], fx.gen_a);
    let (status, _, error, _) = http_json(
        no_default_port,
        "GET",
        &search_url(Some("gen_c_or_unknown"), "oracle_needle", None, None, ""),
    )
    .await;
    assert_eq!(status, 409, "{error}");
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    assert_eq!(
        no_default.registry_status().load_attempts_total,
        load_attempts_before
    );

    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    assert_eq!(no_default.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(zero_server).await;
    stop_router(normal_server).await;
    stop_router(no_default_server).await;
    stop_router(default_a).await;
    stop_router(default_b).await;
}

fn blobs_placeholder(fx: &SearchFixture, gen: &str) -> Vec<(&'static str, String)> {
    fx.blobs(gen)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_search_queue_saturation_timeout_queued_rst_and_recovery_over_real_tcp() {
    let fx = SearchFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 1, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) = start_router(retained_file_xref_history_refs_blame_search_router(
        Arc::clone(&service),
    ))
    .await;

    // Hold the sole admitted worker. A real HTTP no-pin request captures the
    // in-memory default A before admission and queues; switching default A->B
    // while queued must not change that already-captured A generation.
    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let holder_started = service.admission_stats().executions_started_total;
    let queued_url = search_url(None, "case:yes page_needle", Some(2), Some(0), "");
    let queued_task = {
        let queued_url = queued_url.clone();
        tokio::spawn(async move { http_json(port, "GET", &queued_url).await })
    };
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "HTTP search request queued",
    )
    .await;

    // Queue saturation is typed 503 busy with Retry-After: 1 and zero extra
    // admission execution.
    let (sat_status, sat_headers, sat_error, _) = http_json(
        port,
        "GET",
        &search_url(None, "case:yes page_needle", Some(1), None, ""),
    )
    .await;
    assert_error_envelope(sat_status, &sat_error, 503, "busy");
    assert_eq!(header_value(&sat_headers, "retry-after"), Some("1"));
    assert!(
        sat_error["error"].as_str().unwrap().contains("saturated"),
        "{sat_error}"
    );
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
    assert_search_shape(&queued_payload);
    assert_eq!(queued_payload["snapshot_id"], fx.gen_a);
    let blobs_a = fx.blobs(&fx.gen_a);
    let expected_a = expected_literal_hits(&blobs_a, "page_needle", |_| true);
    assert_eq!(queued_payload["hits"], json!(expected_a[..2]));
    assert_eq!(service.status().waiting_queued_requests, 0);
    assert_eq!(
        service.admission_stats().executions_started_total,
        holder_started + 1
    );

    // New no-pin request reads default B; explicit pin A still reads A.
    let (status, _, unpinned_b, _) = http_json(
        port,
        "GET",
        &search_url(None, "case:yes page_needle", Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{unpinned_b}");
    assert_eq!(unpinned_b["snapshot_id"], fx.gen_b);
    let blobs_b = fx.blobs(&fx.gen_b);
    let expected_b = expected_literal_hits(&blobs_b, "page_needle", |_| true);
    assert_eq!(unpinned_b["hits"], json!(expected_b[..2]));
    let (status, _, explicit_a, _) = http_json(
        port,
        "GET",
        &search_url(Some(&fx.gen_a), "case:yes page_needle", Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{explicit_a}");
    assert_eq!(explicit_a["snapshot_id"], fx.gen_a);
    assert_eq!(explicit_a["hits"], json!(expected_a[..2]));

    // External checkout holds A's only SQLite connection: pinned A search is
    // typed 503 busy without preemption/fallback; B remains readable and A
    // recovers after drop.
    let prepared_a = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let checkout = prepared_a.acquire_checkout().unwrap();
    let admission_before_no_idle = service.admission_stats();
    let (status, headers, error, _) = http_json(
        port,
        "GET",
        &search_url(Some(&fx.gen_a), "case:yes page_needle", Some(2), None, ""),
    )
    .await;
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
    assert!(
        service.admission_stats().executions_never_started_total
            > admission_before_no_idle.executions_never_started_total
    );
    let (status, _, still_b, _) = http_json(
        port,
        "GET",
        &search_url(Some(&fx.gen_b), "case:yes page_needle", Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{still_b}");
    assert_eq!(still_b["snapshot_id"], fx.gen_b);
    drop(checkout);
    drop(prepared_a);
    let (status, _, recovered_a, _) = http_json(
        port,
        "GET",
        &search_url(Some(&fx.gen_a), "case:yes page_needle", Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{recovered_a}");
    assert_eq!(recovered_a["snapshot_id"], fx.gen_a);

    // Real TCP zero-linger queued RST: client disconnects while waiting for
    // admission; queue cancellation cleans the waiter with zero extra
    // execution; holder release leaves the service readable for B.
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
        search_url(Some(&fx.gen_a), "case:yes page_needle", Some(2), None, "")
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
        "queued RST request waiting",
    )
    .await;
    // Observe implicit waiting cleanup if the reset already arrived; otherwise
    // drop the socket with zero linger now.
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
        "queued RST cancellation cleanup",
    )
    .await;
    let after_rst_cancel = service.admission_stats();
    assert_eq!(
        after_rst_cancel.executions_started_total, stats_holder_rst.executions_started_total,
        "queued RST must never execute blocking search work"
    );
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    wait_admission_idle(&service).await;
    let (status, _, after_rst_b, _) = http_json(
        port,
        "GET",
        &search_url(Some(&fx.gen_b), "case:yes page_needle", Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{after_rst_b}");
    assert_eq!(after_rst_b["snapshot_id"], fx.gen_b);

    // Queue timeout with real TCP on a short-timeout worker: typed 503 busy
    // Retry-After: 1, queue_timeouts increments, zero extra execution; after
    // holder release B succeeds.
    let timeout_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_millis(150)),
    )
    .unwrap();
    drop(timeout_service.initialize_default(&fx.gen_a).unwrap());
    drop(timeout_service.pin_generation(&fx.gen_b).unwrap());
    let (timeout_port, timeout_server) = start_router(
        retained_file_xref_history_refs_blame_search_router(Arc::clone(&timeout_service)),
    )
    .await;
    let (timeout_holder, release_timeout_holder) =
        start_blocking_holder(Arc::clone(&timeout_service)).await;
    let timeout_started = timeout_service.admission_stats().executions_started_total;
    let timeout_result = tokio::time::timeout(
        Duration::from_secs(5),
        http_json(
            timeout_port,
            "GET",
            &search_url(Some(&fx.gen_a), "case:yes page_needle", Some(2), None, ""),
        ),
    )
    .await
    .expect("queue timeout response must arrive");
    assert_error_envelope(timeout_result.0, &timeout_result.2, 503, "busy");
    assert_eq!(header_value(&timeout_result.1, "retry-after"), Some("1"));
    assert!(
        timeout_result.2["error"]
            .as_str()
            .unwrap()
            .contains("queue exceeded"),
        "{}",
        timeout_result.2
    );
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
        &search_url(Some(&fx.gen_b), "case:yes page_needle", Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{timeout_b}");
    assert_eq!(timeout_b["snapshot_id"], fx.gen_b);

    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    assert_eq!(timeout_service.history_stats().active_sessions, 0);
    assert_eq!(timeout_service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(timeout_server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_search_body_gate_head_direct_drop_and_rst_ownership_release() {
    let fx = SearchFixture::new();
    let blobs_a = fx.blobs(&fx.gen_a);
    let expected_a = expected_literal_hits(&blobs_a, "page_needle", |_| true);
    let blobs_b = fx.blobs(&fx.gen_b);
    let expected_b = expected_literal_hits(&blobs_b, "page_needle", |_| true);

    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let gate = BodyGate::new();
    let app = retained_file_xref_history_refs_blame_search_router(Arc::clone(&service)).layer(
        axum::middleware::from_fn_with_state(gate.clone(), gate_search_body_first_frame),
    );
    let (port, server) = start_router(app).await;

    let held_url = search_url(Some(&fx.gen_a), "case:yes page_needle", Some(2), None, "");
    let (normal_status, normal_headers, normal_payload, normal_body) =
        http_json(port, "GET", &held_url).await;
    assert_eq!(normal_status, 200, "{normal_payload}");
    assert_eq!(
        header_value(&normal_headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(normal_payload["hits"], json!(expected_a[..2]));

    // Deterministic first-frame body gate: response ownership is held after
    // the worker returned; default can switch A->B, B remains readable, A
    // cannot release and C cannot load; HEAD uses GET fallback 200/empty body
    // and releases its own guard (the gated GET continues holding A).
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
        .expect("gated search response must produce its first real body frame");
    let stats = service.admission_stats();
    assert_eq!(stats.in_flight_now, 0);
    assert_eq!(stats.executing_now, 0);
    assert_eq!(stats.executing_now, 0);
    assert_eq!(stats.available_permits, 1);
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();

    let (status, _, b_payload, _) = http_json(
        port,
        "GET",
        &search_url(None, "case:yes page_needle", Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(b_payload["snapshot_id"], fx.gen_b);
    assert_eq!(b_payload["hits"], json!(expected_b[..2]));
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
    // Still held by the gated GET (HEAD's own guard must have been released).
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));

    // Drain through the gate: exact bytes and ownership released, A can be
    // released, C loads and is readable.
    gate.resume.notify_one();
    let mut held_raw = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(15),
        held_client.read_to_end(&mut held_raw),
    )
    .await
    .expect("draining gated search response must complete")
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
        "A release after gated search body drain",
    )
    .await;
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, c_payload, _) = http_json(
        port,
        "GET",
        &search_url(Some(&fx.gen_c), "case:yes page_needle", Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{c_payload}");
    assert_eq!(c_payload["snapshot_id"], fx.gen_c);
    assert_eq!(service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;

    // Direct Router unpolled Response also holds A ownership until dropped;
    // dropping it releases A and permits C load/read.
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
        retained_file_xref_history_refs_blame_search_router(Arc::clone(&direct_service));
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
    let (status, _, direct_c, _) = http_json(
        direct_port,
        "GET",
        &search_url(Some(&fx.gen_c), "case:yes page_needle", Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{direct_c}");
    assert_eq!(direct_c["snapshot_id"], fx.gen_c);
    assert_eq!(direct_service.history_stats().active_sessions, 0);
    stop_router(direct_server).await;

    // Round 2: zero-linger client RST while the deterministic body gate holds
    // the first frame drops the response ownership and lets C load/read.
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
        retained_file_xref_history_refs_blame_search_router(Arc::clone(&rst_service)).layer(
            axum::middleware::from_fn_with_state(rst_gate.clone(), gate_search_body_first_frame),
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
        .expect("round2 gated search response must produce first body frame");
    rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after zero-linger client RST at search body gate",
    )
    .await;
    drop(rst_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, rst_c, _) = http_json(
        rst_port,
        "GET",
        &search_url(Some(&fx.gen_c), "case:yes page_needle", Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{rst_c}");
    assert_eq!(rst_c["snapshot_id"], fx.gen_c);
    assert_eq!(rst_service.history_stats().active_sessions, 0);
    assert_eq!(rst_service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(rst_server).await;
}
