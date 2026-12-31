//! #198: opt-in retained fixed-generation GET /api/v1/file/blame HTTP adapter
//! over real Git A/B/C fixtures, raw `git blame --line-porcelain` oracle,
//! single-generation default HTTP byte parity, deterministic ownership gates
//! and read-only fingerprint checks.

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
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;
use tower::ServiceExt;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::SearcherPool;
use xref_index::{PoolRegistryError, RetainedPoolRegistryOptions};
use xref_server::{
    retained_file_xref_history_refs_blame_router, retained_file_xref_history_refs_router,
    retained_file_xref_history_router, retained_file_xref_router, FileHistoryPagesOptions,
    RequestGenerationSelector, RetainedService, RetainedServiceError, RetainedServiceOptions,
};

const BLAME_ROUTE: &str = "/api/v1/file/blame";
const PINNED_PATH: &str = "src/中文 空格+100%.c";
const LONG_PATH: &str = "src/long.txt";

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
        &["config", "user.email", "retained-blame@example.com"],
    );
    git(root, &["config", "user.name", "Retained Blame Test"]);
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

fn generation_manifest_path(index: &Path, generation: &str) -> PathBuf {
    index
        .join("generations")
        .join(generation)
        .join("manifest.json")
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

fn blame_url(
    snapshot_id: &str,
    path: &str,
    start_line: usize,
    end_line: usize,
    extra: &str,
) -> String {
    format!(
        "{BLAME_ROUTE}?snapshot_id={}&path={}&start_line={start_line}&end_line={end_line}{extra}",
        query_encode(snapshot_id),
        query_encode(path)
    )
}

fn unquote_git_path(raw: &str) -> String {
    if !(raw.starts_with('"') && raw.ends_with('"')) {
        return raw.to_string();
    }
    let inner = &raw[1..raw.len() - 1];
    let mut bytes = Vec::new();
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            let mut buffer = [0u8; 4];
            bytes.extend_from_slice(ch.encode_utf8(&mut buffer).as_bytes());
            continue;
        }
        let escaped = chars.next().expect("escaping char");
        match escaped {
            'n' => bytes.push(b'\n'),
            't' => bytes.push(b'\t'),
            'r' => bytes.push(b'\r'),
            '\\' => bytes.push(b'\\'),
            '"' => bytes.push(b'"'),
            '0'..='7' => {
                let mut value = escaped.to_digit(8).unwrap();
                for _ in 0..2 {
                    let next = chars.next().expect("octal digit");
                    value = value * 8 + next.to_digit(8).expect("octal digit");
                }
                bytes.push(value as u8);
            }
            other => bytes.push(other as u8),
        }
    }
    String::from_utf8(bytes).unwrap()
}

fn raw_git_blame_lines(
    repo: &Path,
    recorded_commit: &str,
    path: &str,
    start_line: usize,
    end_line: usize,
) -> Vec<Value> {
    let output = Command::new("git")
        .current_dir(repo)
        .args([
            "-c",
            "core.quotepath=false",
            "blame",
            "--line-porcelain",
            "-L",
            &format!("{start_line},{end_line}"),
            recorded_commit,
            "--",
            path,
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git blame failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let mut out = Vec::new();
    let mut commit: Option<String> = None;
    let mut original_line: Option<u64> = None;
    let mut line_number: Option<u64> = None;
    let mut source_path: Option<String> = None;
    for line in stdout.lines() {
        if let Some(_content) = line.strip_prefix('\t') {
            out.push(json!({
                "line_number": line_number.take().expect("blame line number"),
                "commit": commit.take().expect("blame commit"),
                "source_path": source_path.take().unwrap_or_else(|| path.to_string()),
                "original_line": original_line.take().expect("blame original line"),
            }));
            continue;
        }
        if let Some(rest) = line.strip_prefix("filename ") {
            source_path = Some(unquote_git_path(rest));
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 3 {
            let commit_token = parts[0].trim_start_matches('^');
            if commit_token.len() >= 40
                && commit_token.chars().all(|ch| ch.is_ascii_hexdigit())
                && parts[1].parse::<u64>().is_ok()
                && parts[2].parse::<u64>().is_ok()
            {
                commit = Some(commit_token.to_string());
                original_line = Some(parts[1].parse().unwrap());
                line_number = Some(parts[2].parse().unwrap());
            }
        }
    }
    assert_eq!(
        out.len(),
        end_line - start_line + 1,
        "raw git blame line count"
    );
    out
}

struct BlameFixture {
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

impl BlameFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        init_repo(&repo);
        let content_a =
            "line1 alpha A\nline2 bravo A\nline3 charlie A\nline4 delta A\nline5 echo A\n";
        let content_b = "line1 alpha A\nline2 bravo B\nline3 charlie A\nline4 delta B\nline5 echo A\nline6 foxtrot B\n";
        let content_c = "line1 alpha C\nline2 bravo B\nline3 charlie C\nline4 delta B\nline5 echo A\nline6 foxtrot B\nline7 golf C\n";
        let long_content: String = (1..=250)
            .map(|line| format!("long line {line:03}\n"))
            .collect();
        write(&repo, PINNED_PATH, content_a);
        write(&repo, LONG_PATH, &long_content);
        let commit_a = commit_all(&repo, "A add pinned path and long file");
        let (gen_a, manifest_a) = build_generation(&repo, &index);
        assert_eq!(manifest_a["source_revision"]["commit"], commit_a.as_str());
        std::thread::sleep(Duration::from_millis(15));
        write(&repo, PINNED_PATH, content_b);
        let commit_b = commit_all(&repo, "B modify lines");
        let (gen_b, manifest_b) = build_generation(&repo, &index);
        assert_eq!(manifest_b["source_revision"]["commit"], commit_b.as_str());
        assert_ne!(gen_a, gen_b);
        std::thread::sleep(Duration::from_millis(15));
        write(&repo, PINNED_PATH, content_c);
        let commit_c = commit_all(&repo, "C modify more lines");
        let (gen_c, manifest_c) = build_generation(&repo, &index);
        assert_eq!(manifest_c["source_revision"]["commit"], commit_c.as_str());
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_a, gen_c);
        write(&repo, PINNED_PATH, "DIRTY WORKTREE MUST NOT APPEAR\n");
        write(&repo, "untracked-dirty.txt", "untracked\n");
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), commit_c);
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

async fn start_retained_blame_http(
    service: Arc<RetainedService>,
) -> (u16, tokio::task::JoinHandle<()>) {
    start_router(retained_file_xref_history_refs_blame_router(service)).await
}

async fn start_default_blame_http(
    index: &Path,
    generation: &str,
    root: &Path,
) -> (u16, tokio::task::JoinHandle<()>) {
    let pool = SearcherPool::open_generation(index, generation, 2).unwrap();
    let app = xref_server::router_with_workers_and_history_root(
        pool,
        None,
        2,
        Vec::new(),
        Some(root.to_path_buf()),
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

fn assert_matches_raw_blame(
    body: &Value,
    snapshot_id: &str,
    commit: &str,
    path: &str,
    start_line: usize,
    end_line: usize,
    repo: &Path,
) {
    assert_eq!(body["snapshot_id"], snapshot_id);
    assert_eq!(body["recorded_commit"], commit);
    assert_eq!(body["path"], path);
    assert_eq!(body["start_line"], start_line as u64);
    assert_eq!(body["end_line"], end_line as u64);
    assert_eq!(body["max_lines"], 200);
    assert_eq!(body["max_output_bytes"], 262_144);
    assert_eq!(body["timeout_ms"], 5_000);
    assert_eq!(
        body["lines"],
        json!(raw_git_blame_lines(
            repo, commit, path, start_line, end_line
        ))
    );
    assert_eq!(body["complete"], true);
    assert_eq!(body["truncated"], false);
    assert_eq!(body["shallow"], false);
    assert_eq!(body["moves_copies_followed"], false);
    assert_eq!(body["incomplete_reasons"], json!([]));
    assert!(body["output_bytes"].is_u64());
    assert!(body["attribution_note"].is_null() || body["attribution_note"].is_string());
    for forbidden in [
        "source",
        "source_content",
        "content",
        "text",
        "author_name",
        "author_email",
        "subject",
        "commit_message",
        "next_cursor",
        "next_offset",
        "cursor",
        "next_page_token",
    ] {
        assert!(
            body.get(forbidden).is_none(),
            "blame leaked {forbidden}: {body}"
        );
        for line in body["lines"].as_array().unwrap() {
            assert!(
                line.get(forbidden).is_none(),
                "blame line leaked {forbidden}: {line}"
            );
        }
    }
}

async fn oneshot_response(
    app: axum::Router,
    method: &str,
    uri: &str,
) -> (StatusCode, Option<String>, Option<String>, Vec<u8>) {
    let response = app
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let allow = response
        .headers()
        .get("allow")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let body = response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    (status, allow, content_type, body)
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_file_blame_fixed_generations_oracle_queries_head_and_routes() {
    let fx = BlameFixture::new();
    let current_tombstone = b"gen-current-must-never-be-read\n";
    fs::write(fx.index.join("CURRENT"), current_tombstone).unwrap();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    let (port, server) = start_retained_blame_http(Arc::clone(&service)).await;
    let (default_a_port, default_a) =
        start_default_blame_http(&fx.index, &fx.gen_a, &fx.repo).await;
    let (default_b_port, default_b) =
        start_default_blame_http(&fx.index, &fx.gen_b, &fx.repo).await;
    let (default_c_port, default_c) =
        start_default_blame_http(&fx.index, &fx.gen_c, &fx.repo).await;
    drop(service.pin_generation(&fx.gen_b).unwrap());

    // Fixed generation A/B responses match raw `git blame --line-porcelain`
    // and the single-generation default HTTP route byte-for-byte; C stays
    // unpinned/nonresident until A is released at the end of this test.
    for (gen, commit, default_port, ranges) in [
        (
            fx.gen_a.as_str(),
            fx.commit_a.as_str(),
            default_a_port,
            vec![(1usize, 1usize), (2, 2), (3, 5), (1, 5)],
        ),
        (
            fx.gen_b.as_str(),
            fx.commit_b.as_str(),
            default_b_port,
            vec![(1, 6), (2, 2), (3, 4), (4, 6)],
        ),
    ] {
        for (start_line, end_line) in ranges {
            let url = blame_url(gen, PINNED_PATH, start_line, end_line, "");
            let (status, body, _) = parity_get(port, default_port, &url).await;
            assert_eq!(status, 200, "{url}: {body}");
            assert_matches_raw_blame(
                &body,
                gen,
                commit,
                PINNED_PATH,
                start_line,
                end_line,
                &fx.repo,
            );
        }
    }
    // The B recorded commit must preserve A attribution for unchanged lines.
    let (status, b_body, _) = parity_get(
        port,
        default_b_port,
        &blame_url(&fx.gen_b, PINNED_PATH, 1, 6, ""),
    )
    .await;
    assert_eq!(status, 200, "{b_body}");
    assert_eq!(b_body["lines"][1]["commit"], fx.commit_b);
    assert_eq!(b_body["lines"][2]["commit"], fx.commit_a);

    // Exact 200-line request succeeds completely on the long fixture path.
    let long_url = blame_url(&fx.gen_a, LONG_PATH, 1, 200, "");
    let (status, long_body, _) = parity_get(port, default_a_port, &long_url).await;
    assert_eq!(status, 200, "{long_body}");
    assert_matches_raw_blame(
        &long_body,
        &fx.gen_a,
        &fx.commit_a,
        LONG_PATH,
        1,
        200,
        &fx.repo,
    );
    assert_eq!(long_body["lines"].as_array().unwrap().len(), 200);

    // Literal plus/percent/CJK/space path and one-decode semantics.
    let double_encoded = format!(
        "{BLAME_ROUTE}?snapshot_id={}&path=src%2F%E4%B8%AD%E6%96%87%20%E7%A9%BA%E6%A0%BC%2B100%2525.c&start_line=1&end_line=1",
        query_encode(&fx.gen_a)
    );
    let (status, body, _) = parity_get(port, default_a_port, &double_encoded).await;
    assert_error_envelope(status, &body, 404, "not_found");
    let raw_plus = format!(
        "{BLAME_ROUTE}?snapshot_id={}&path=src%2F%E4%B8%AD%E6%96%87%20%E7%A9%BA%E6%A0%BC+100%25.c&start_line=1&end_line=1",
        query_encode(&fx.gen_a)
    );
    let (status, body, _) = parity_get(port, default_a_port, &raw_plus).await;
    assert_error_envelope(status, &body, 404, "not_found");

    // Query/range/path validation parity with default single-gen HTTP.
    let mut errors = vec![
        format!(
            "{BLAME_ROUTE}?path={}&start_line=1&end_line=1",
            query_encode(PINNED_PATH)
        ),
        blame_url("", PINNED_PATH, 1, 1, ""),
        blame_url("   \t", PINNED_PATH, 1, 1, ""),
        format!(
            "{BLAME_ROUTE}?snapshot_id={}&start_line=1&end_line=1",
            fx.gen_a
        ),
        format!(
            "{BLAME_ROUTE}?snapshot_id={}&path={}&start_line=1",
            fx.gen_a,
            query_encode(PINNED_PATH)
        ),
        format!(
            "{BLAME_ROUTE}?snapshot_id={}&path={}&end_line=1",
            fx.gen_a,
            query_encode(PINNED_PATH)
        ),
        format!(
            "{BLAME_ROUTE}?snapshot_id={}&path={}&start_line=abc&end_line=1",
            fx.gen_a,
            query_encode(PINNED_PATH)
        ),
    ];
    for (start, end) in [(0, 1), (1, 0), (4, 2), (1, 201), (99, 100), (6, 7)] {
        errors.push(blame_url(&fx.gen_a, PINNED_PATH, start, end, ""));
    }
    for extra in [
        "&max_lines=1",
        "&max_output_bytes=1",
        "&timeout=1",
        "&timeout_ms=1",
        "&max%5Flines=1",
        "&repo=/elsewhere",
        "&root=/elsewhere",
        "&commit=deadbeef",
        "&future=1",
    ] {
        errors.push(blame_url(&fx.gen_a, PINNED_PATH, 1, 1, extra));
    }
    errors.push(format!(
        "{BLAME_ROUTE}?snapshot_id={}&path={}&path={}&start_line=1&end_line=1",
        fx.gen_a,
        query_encode(PINNED_PATH),
        query_encode(PINNED_PATH)
    ));
    errors.push(format!(
        "{BLAME_ROUTE}?snapshot_id={}&path={}&start_line=1&end_line=1&extra=%ZZ",
        fx.gen_a,
        query_encode(PINNED_PATH)
    ));
    errors.push(format!(
        "{BLAME_ROUTE}?snapshot_id={}&path={}&start_line=1&end_line=1&extra=%FF",
        fx.gen_a,
        query_encode(PINNED_PATH)
    ));
    for bad_path in ["../escape", "/abs/src/a.c", "src/missing.c"] {
        errors.push(blame_url(&fx.gen_a, bad_path, 1, 1, ""));
    }
    for url in errors {
        let (status, body, _) = parity_get(port, default_a_port, &url).await;
        assert!(status >= 400, "{url}: {body}");
        assert_error_envelope(status, &body, status, body["code"].as_str().unwrap());
    }

    // Padded pin is trimmed by the legacy default handler but retained pins are
    // byte-literal: retained rejects 409 while default still returns 200.
    let padded = blame_url(&format!(" {} ", fx.gen_a), PINNED_PATH, 1, 1, "");
    let (status, _, body, _) = http_json(port, "GET", &padded).await;
    assert_error_envelope(status, &body, 409, "snapshot_mismatch");
    let (default_padded_status, _, default_padded_body, _) =
        http_json(default_a_port, "GET", &padded).await;
    assert_eq!(default_padded_status, 200, "{default_padded_body}");

    // Invalid/nonresident pins fail typed before admission/load/fallback.
    let load_before = service.registry_status().load_attempts_total;
    let admission_before = service.admission_stats();
    for raw_pin in [
        "CURRENT".to_string(),
        format!("../{}", fx.gen_a),
        "missing-generation".to_string(),
        fx.gen_c.clone(),
    ] {
        let url = blame_url(&raw_pin, PINNED_PATH, 1, 1, "");
        let (status, _, error, _) = http_json(port, "GET", &url).await;
        assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    }
    assert_eq!(service.registry_status().load_attempts_total, load_before);
    assert_eq!(
        service.admission_stats().executions_started_total,
        admission_before.executions_started_total
    );
    assert_eq!(service.registry_status().resident_pools.len(), 2);
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_a.as_str())
    );

    // HEAD follows default GET-only axum fallback (not 405) for success/errors:
    // same status/content-type/content-length as default and empty body.
    for url in [
        blame_url(&fx.gen_a, PINNED_PATH, 1, 5, ""),
        blame_url(&fx.gen_a, PINNED_PATH, 0, 1, ""),
    ] {
        let (status, headers, body) = http_raw(port, "HEAD", &url).await;
        let (default_status, default_headers, default_body) =
            http_raw(default_a_port, "HEAD", &url).await;
        assert_eq!(status, default_status, "{url}");
        assert_eq!(
            header_value(&headers, "content-type"),
            header_value(&default_headers, "content-type"),
            "{url}"
        );
        assert_eq!(
            header_value(&headers, "content-length"),
            header_value(&default_headers, "content-length"),
            "{url}"
        );
        assert!(body.is_empty() && default_body.is_empty(), "{url}");
        assert_ne!(status, 405, "{url}");
    }
    for method in ["POST", "PUT", "DELETE", "PATCH"] {
        let (status, _, _) =
            http_raw(port, method, &blame_url(&fx.gen_a, PINNED_PATH, 1, 1, "")).await;
        assert_eq!(status, 405, "{method}");
    }
    let (status, _, body) = http_raw(port, "GET", "/api/v1/health").await;
    assert_eq!(status, 404);
    assert!(!body.starts_with(b"{"));
    let (status, _, _) = http_raw(port, "GET", "/api/v1/search?q=x").await;
    assert_eq!(status, 404);

    // Existing three constructors keep blame 404; new constructor keeps the
    // four prior retained routes and adds blame.
    let valid = blame_url(&fx.gen_a, PINNED_PATH, 1, 1, "");
    for old in [
        retained_file_xref_router(Arc::clone(&service)),
        retained_file_xref_history_router(Arc::clone(&service)),
        retained_file_xref_history_refs_router(Arc::clone(&service)),
    ] {
        let (status, _, _, body) = oneshot_response(old, "GET", &valid).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(!body.starts_with(b"{"));
    }
    let app = retained_file_xref_history_refs_blame_router(Arc::clone(&service));
    let (status, _, _, body) = oneshot_response(app.clone(), "GET", &valid).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let (status, allow, _, body) = oneshot_response(
        app.clone(),
        "HEAD",
        "/api/v1/file/history/pages?snapshot_id=x&path=missing.txt",
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(allow.as_deref(), Some("GET"));
    assert!(body.is_empty());
    let (status, allow, _, body) =
        oneshot_response(app.clone(), "HEAD", "/api/v1/refs?symbol_id=1").await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(allow.as_deref(), Some("GET"));
    assert!(body.is_empty());
    let file_url = format!(
        "/api/v1/file?path={}&snapshot_id={}",
        query_encode(PINNED_PATH),
        fx.gen_a
    );
    let (status, _, _, _) = oneshot_response(app, "GET", &file_url).await;
    assert_eq!(status, StatusCode::OK);

    // Normal/error/HEAD requests leave no lease; A can release then C loads.
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    wait_until(
        Duration::from_secs(5),
        || matches!(service.release_resident(&fx.gen_a), Ok(true)),
        "A release after retained blame errors/HEAD/normal requests",
    )
    .await;
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let c_url = blame_url(&fx.gen_c, PINNED_PATH, 1, 7, "");
    let (status, c_body, _) = parity_get(port, default_c_port, &c_url).await;
    assert_eq!(status, 200, "{c_body}");
    assert_matches_raw_blame(
        &c_body,
        &fx.gen_c,
        &fx.commit_c,
        PINNED_PATH,
        1,
        7,
        &fx.repo,
    );
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    assert_eq!(
        fs::read(fx.index.join("CURRENT")).unwrap(),
        current_tombstone
    );
    fs::write(fx.index.join("CURRENT"), &fx.current_before).unwrap();
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(default_a).await;
    stop_router(default_b).await;
    stop_router(default_c).await;
}

async fn start_scenario_pair(
    index: &Path,
    service_root: &Path,
    http_root: &Path,
    generation: &str,
) -> (
    u16,
    tokio::task::JoinHandle<()>,
    Arc<RetainedService>,
    u16,
    tokio::task::JoinHandle<()>,
) {
    let service = RetainedService::new(
        index,
        service_root,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(generation).unwrap());
    let (port, handle) = start_retained_blame_http(Arc::clone(&service)).await;
    let (default_port, default_handle) =
        start_default_blame_http(index, generation, http_root).await;
    (port, handle, service, default_port, default_handle)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_file_blame_typed_errors_partial_and_readonly() {
    let tmp = tempfile::tempdir().unwrap();

    // Dirty snapshot: explicit 409 snapshot_revision_unavailable.
    let dirty_repo = tmp.path().join("dirty-repo");
    let dirty_index = tmp.path().join("dirty-index");
    init_repo(&dirty_repo);
    write(&dirty_repo, "src/p.c", "one\ntwo\n");
    let _dirty_base = commit_all(&dirty_repo, "clean base");
    write(&dirty_repo, "src/p.c", "dirty worktree bytes\n");
    let (dirty_gen, dirty_manifest) = build_generation(&dirty_repo, &dirty_index);
    assert_eq!(dirty_manifest["source_revision"]["status"], "dirty");
    let (port, handle, service, default_port, default_handle) =
        start_scenario_pair(&dirty_index, &dirty_repo, &dirty_repo, &dirty_gen).await;
    let dirty_url = blame_url(&dirty_gen, "src/p.c", 1, 1, "");
    let (status, body, _) = parity_get(port, default_port, &dirty_url).await;
    assert_error_envelope(status, &body, 409, "snapshot_revision_unavailable");
    assert_eq!(service.history_stats().active_sessions, 0);
    stop_router(handle).await;
    stop_router(default_handle).await;

    // Legacy manifest without source_revision: explicit 409
    // snapshot_revision_unavailable (configured fixed root still present).
    let legacy_repo = tmp.path().join("legacy-repo");
    let legacy_index = tmp.path().join("legacy-index");
    init_repo(&legacy_repo);
    write(&legacy_repo, "src/p.c", "one\ntwo\n");
    let _legacy_commit = commit_all(&legacy_repo, "legacy base");
    let (legacy_gen, _) = build_generation(&legacy_repo, &legacy_index);
    let legacy_manifest_path = generation_manifest_path(&legacy_index, &legacy_gen);
    let mut legacy_manifest: Value =
        serde_json::from_slice(&fs::read(&legacy_manifest_path).unwrap()).unwrap();
    legacy_manifest
        .as_object_mut()
        .unwrap()
        .remove("source_revision");
    fs::write(
        &legacy_manifest_path,
        serde_json::to_vec_pretty(&legacy_manifest).unwrap(),
    )
    .unwrap();
    let (port, handle, _service, default_port, default_handle) =
        start_scenario_pair(&legacy_index, &legacy_repo, &legacy_repo, &legacy_gen).await;
    let (status, body, _) = parity_get(
        port,
        default_port,
        &blame_url(&legacy_gen, "src/p.c", 1, 1, ""),
    )
    .await;
    assert_error_envelope(status, &body, 409, "snapshot_revision_unavailable");
    stop_router(handle).await;
    stop_router(default_handle).await;

    // Non-Git directory snapshot: explicit 409 snapshot_revision_unavailable.
    let plain_repo = tmp.path().join("plain");
    let plain_index = tmp.path().join("plain-index");
    write(&plain_repo, "src/p.c", "one\ntwo\n");
    let (plain_gen, plain_manifest) = build_generation(&plain_repo, &plain_index);
    assert_eq!(plain_manifest["source_revision"]["kind"], "directory");
    let (port, handle, _service, default_port, default_handle) =
        start_scenario_pair(&plain_index, &plain_repo, &plain_repo, &plain_gen).await;
    let (status, body, _) = parity_get(
        port,
        default_port,
        &blame_url(&plain_gen, "src/p.c", 1, 1, ""),
    )
    .await;
    assert_error_envelope(status, &body, 409, "snapshot_revision_unavailable");
    stop_router(handle).await;
    stop_router(default_handle).await;

    // Clean repo reused for root/configuration/object/shallow/cap scenarios.
    let clean_repo = tmp.path().join("clean-repo");
    let clean_index = tmp.path().join("clean-index");
    init_repo(&clean_repo);
    write(&clean_repo, "src/p.c", "one\ntwo\nthree\n");
    let _clean_commit = commit_all(&clean_repo, "clean base");
    let (clean_gen, _) = build_generation(&clean_repo, &clean_index);

    // Explicit non-Git authorized root: typed 409 history_repository_unavailable.
    let non_git = tmp.path().join("not-a-repo");
    fs::create_dir_all(&non_git).unwrap();
    let (port, handle, _service, default_port, default_handle) =
        start_scenario_pair(&clean_index, &non_git, &non_git, &clean_gen).await;
    let (status, body, _) = parity_get(
        port,
        default_port,
        &blame_url(&clean_gen, "src/p.c", 1, 1, ""),
    )
    .await;
    assert_error_envelope(status, &body, 409, "history_repository_unavailable");
    stop_router(handle).await;
    stop_router(default_handle).await;

    // partialClone and effective blame.* configuration: typed 409
    // history_repository_unsupported; requests never fetch/mutate the repo.
    git(
        &clean_repo,
        &["config", "extensions.partialClone", "origin"],
    );
    let before = tree_snapshot(&clean_repo);
    let (port, handle, _service, default_port, default_handle) =
        start_scenario_pair(&clean_index, &clean_repo, &clean_repo, &clean_gen).await;
    let (status, body, _) = parity_get(
        port,
        default_port,
        &blame_url(&clean_gen, "src/p.c", 1, 1, ""),
    )
    .await;
    assert_error_envelope(status, &body, 409, "history_repository_unsupported");
    assert!(body["error"].as_str().unwrap().contains("partialClone"));
    assert_eq!(tree_snapshot(&clean_repo), before);
    stop_router(handle).await;
    stop_router(default_handle).await;
    git(
        &clean_repo,
        &["config", "--unset", "extensions.partialClone"],
    );
    write(&clean_repo, "worktree-ignore-revs.txt", "");
    git(
        &clean_repo,
        &["config", "blame.ignoreRevsFile", "worktree-ignore-revs.txt"],
    );
    let before = tree_snapshot(&clean_repo);
    let (port, handle, _service, default_port, default_handle) =
        start_scenario_pair(&clean_index, &clean_repo, &clean_repo, &clean_gen).await;
    let (status, body, _) = parity_get(
        port,
        default_port,
        &blame_url(&clean_gen, "src/p.c", 1, 1, ""),
    )
    .await;
    assert_error_envelope(status, &body, 409, "history_repository_unsupported");
    assert!(body["error"]
        .as_str()
        .unwrap()
        .to_ascii_lowercase()
        .contains("blame"));
    assert_eq!(tree_snapshot(&clean_repo), before);
    stop_router(handle).await;
    stop_router(default_handle).await;
    git(&clean_repo, &["config", "--unset", "blame.ignoreRevsFile"]);

    // Missing tree object at recorded commit: typed 409 history_object_missing.
    let missing_repo = tmp.path().join("missing-repo");
    let missing_index = tmp.path().join("missing-index");
    init_repo(&missing_repo);
    write(&missing_repo, "src/tree.c", "one\ntwo\n");
    let missing_commit = commit_all(&missing_repo, "tree base");
    let (missing_gen, _) = build_generation(&missing_repo, &missing_index);
    let tree_oid = git(
        &missing_repo,
        &["rev-parse", &format!("{missing_commit}^{{tree}}")],
    );
    let tree_object = missing_repo
        .join(".git")
        .join("objects")
        .join(&tree_oid[..2])
        .join(&tree_oid[2..]);
    assert!(tree_object.is_file());
    fs::remove_file(&tree_object).unwrap();
    let (port, handle, _service, default_port, default_handle) =
        start_scenario_pair(&missing_index, &missing_repo, &missing_repo, &missing_gen).await;
    let (status, body, _) = parity_get(
        port,
        default_port,
        &blame_url(&missing_gen, "src/tree.c", 1, 1, ""),
    )
    .await;
    assert_error_envelope(status, &body, 409, "history_object_missing");
    stop_router(handle).await;
    stop_router(default_handle).await;

    // Shallow repository: HTTP 200 explicit partial, parity with default.
    let shallow_repo = tmp.path().join("shallow-repo");
    let shallow_index = tmp.path().join("shallow-index");
    init_repo(&shallow_repo);
    write(&shallow_repo, "src/p.c", "one\ntwo\nthree\n");
    let _c1 = commit_all(&shallow_repo, "A add p.c");
    write(&shallow_repo, "src/p.c", "one\ntwo B\nthree\n");
    let _c2 = commit_all(&shallow_repo, "B edit p.c");
    write(&shallow_repo, "src/q.c", "other\n");
    let c3 = commit_all(&shallow_repo, "C add q.c");
    fs::write(shallow_repo.join(".git").join("shallow"), format!("{c3}\n")).unwrap();
    assert_eq!(
        git(&shallow_repo, &["rev-parse", "--is-shallow-repository"]),
        "true"
    );
    let (shallow_gen, shallow_manifest) = build_generation(&shallow_repo, &shallow_index);
    assert_eq!(shallow_manifest["source_revision"]["commit"], c3.as_str());
    let (port, handle, _service, default_port, default_handle) =
        start_scenario_pair(&shallow_index, &shallow_repo, &shallow_repo, &shallow_gen).await;
    let shallow_url = blame_url(&shallow_gen, "src/p.c", 1, 3, "");
    let (status, body, _) = parity_get(port, default_port, &shallow_url).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["shallow"], true);
    assert_eq!(body["complete"], false);
    assert_eq!(body["truncated"], false);
    assert_eq!(body["incomplete_reasons"], json!(["shallow_repository"]));
    assert!(!body["lines"].as_array().unwrap().is_empty());
    stop_router(handle).await;
    stop_router(default_handle).await;

    // Fixed 256 KiB output cap partial: HTTP 200 parity, complete=false,
    // truncated=true, no cursor or commit-message/source leaks.
    let big_repo = tmp.path().join("big-repo");
    let big_index = tmp.path().join("big-index");
    init_repo(&big_repo);
    let long = "x".repeat(3_000);
    let mut big_content = String::new();
    for line in 1..=150 {
        big_content.push_str(&format!("line_{line:03}_{long}\n"));
    }
    write(&big_repo, "src/big.txt", &big_content);
    let _big_commit = commit_all(&big_repo, "large fixture");
    let (big_gen, _) = build_generation(&big_repo, &big_index);
    let (port, handle, _service, default_port, default_handle) =
        start_scenario_pair(&big_index, &big_repo, &big_repo, &big_gen).await;
    let big_url = blame_url(&big_gen, "src/big.txt", 1, 150, "");
    let (status, body, _) = parity_get(port, default_port, &big_url).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["complete"], false);
    assert_eq!(body["truncated"], true);
    assert_eq!(body["shallow"], false);
    assert_eq!(
        body["incomplete_reasons"],
        json!(["output_byte_limit_reached"])
    );
    let lines = body["lines"].as_array().unwrap();
    assert!(!lines.is_empty());
    assert!(lines.len() < 150);
    for (index, line) in lines.iter().enumerate() {
        assert_eq!(line["line_number"], (index + 1) as u64);
        assert!(line.get("source").is_none());
    }
    for forbidden in [
        "next_cursor",
        "next_offset",
        "cursor",
        "source",
        "author_name",
    ] {
        assert!(body.get(forbidden).is_none(), "{body}");
    }
    stop_router(handle).await;
    stop_router(default_handle).await;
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

async fn gate_blame_body_first_frame(
    AxumState(gate): AxumState<BodyGate>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let gate_this = request.method() == axum::http::Method::GET
        && request.uri().path() == BLAME_ROUTE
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_file_blame_queue_checkout_and_body_gate_ownership_release_over_real_tcp() {
    let fx = BlameFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 1, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let gate = BodyGate::new();
    let app = retained_file_xref_history_refs_blame_router(Arc::clone(&service)).layer(
        axum::middleware::from_fn_with_state(gate.clone(), gate_blame_body_first_frame),
    );
    let (port, server) = start_router(app).await;

    // Deterministic queue: occupy the only worker; a pinned-A blame request
    // captures A before admission and waits. Switching default to B does not
    // alter its captured generation; queue saturation is typed 503 busy.
    let prepared = service
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_holder_tx, release_holder_rx) = std::sync::mpsc::channel::<()>();
    let holder_service = Arc::clone(&service);
    let holder = tokio::spawn(async move {
        holder_service
            .execute_prepared(prepared, move |_searcher| {
                let _ = entered_tx.send(());
                release_holder_rx.recv().expect("holder release");
                Ok(json!({"holder": true}))
            })
            .await
    });
    entered_rx.await.expect("blocking holder must enter worker");
    let queued_url = blame_url(&fx.gen_a, PINNED_PATH, 1, 5, "");
    let queued_port = port;
    let queued_url_for_task = queued_url.clone();
    let queued_task =
        tokio::spawn(async move { http_json(queued_port, "GET", &queued_url_for_task).await });
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "retained blame request queued",
    )
    .await;
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    let admission_before_saturated = service.admission_stats();
    let (sat_status, sat_headers, sat_error, _) =
        http_json(port, "GET", &blame_url(&fx.gen_b, PINNED_PATH, 1, 6, "")).await;
    assert_error_envelope(sat_status, &sat_error, 503, "busy");
    assert_eq!(header_value(&sat_headers, "retry-after"), Some("1"));
    assert!(sat_error["error"].as_str().unwrap().contains("saturated"));
    assert_eq!(
        service.admission_stats().executions_started_total,
        admission_before_saturated.executions_started_total
    );
    release_holder_tx.send(()).unwrap();
    drop(holder.await.unwrap().unwrap());
    let (queued_status, _, queued_payload, _) = queued_task.await.unwrap();
    assert_eq!(queued_status, 200, "{queued_payload}");
    assert_matches_raw_blame(
        &queued_payload,
        &fx.gen_a,
        &fx.commit_a,
        PINNED_PATH,
        1,
        5,
        &fx.repo,
    );
    assert_eq!(service.status().waiting_queued_requests, 0);
    let (status, _, b_payload, _) =
        http_json(port, "GET", &blame_url(&fx.gen_b, PINNED_PATH, 1, 6, "")).await;
    assert_eq!(status, 200, "{b_payload}");
    assert_matches_raw_blame(
        &b_payload,
        &fx.gen_b,
        &fx.commit_b,
        PINNED_PATH,
        1,
        6,
        &fx.repo,
    );

    // Checkout capacity: external checkout on A makes pinned A typed 503 busy
    // while B remains independently readable; dropping recovers A.
    let prepared_a = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let checkout = prepared_a.acquire_checkout().unwrap();
    let admission_before_no_idle = service.admission_stats();
    let (status, headers, error, _) =
        http_json(port, "GET", &blame_url(&fx.gen_a, PINNED_PATH, 1, 5, "")).await;
    assert_error_envelope(status, &error, 503, "busy");
    assert_eq!(header_value(&headers, "retry-after"), Some("1"));
    assert!(error["error"]
        .as_str()
        .unwrap()
        .contains("idle SQLite connection"));
    assert!(
        service.admission_stats().executions_never_started_total
            > admission_before_no_idle.executions_never_started_total
    );
    let (status, _, b_payload, _) =
        http_json(port, "GET", &blame_url(&fx.gen_b, PINNED_PATH, 1, 6, "")).await;
    assert_eq!(status, 200, "{b_payload}");
    assert_matches_raw_blame(
        &b_payload,
        &fx.gen_b,
        &fx.commit_b,
        PINNED_PATH,
        1,
        6,
        &fx.repo,
    );
    drop(checkout);
    drop(prepared_a);
    let (status, _, a_payload, _) =
        http_json(port, "GET", &blame_url(&fx.gen_a, PINNED_PATH, 1, 5, "")).await;
    assert_eq!(status, 200, "{a_payload}");
    assert_matches_raw_blame(
        &a_payload,
        &fx.gen_a,
        &fx.commit_a,
        PINNED_PATH,
        1,
        5,
        &fx.repo,
    );

    // Deterministic first-frame body gate: switch default A->B while pinned A
    // response is held; B readable; A cannot release; C capacity full; HEAD
    // keeps default GET-fallback 200/empty body and releases its own guard;
    // direct Router unpolled Response also holds A until dropped.
    service.switch_default(&fx.gen_b, &fx.gen_a).unwrap();
    let held_url = blame_url(&fx.gen_a, PINNED_PATH, 1, 5, "");
    let (normal_status, _, normal_payload, normal_body) = http_json(port, "GET", &held_url).await;
    assert_eq!(normal_status, 200, "{normal_payload}");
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
        .expect("gated blame response must produce its first real body frame");
    let stats = service.admission_stats();
    assert_eq!(stats.in_flight_now, 0);
    assert_eq!(stats.executing_now, 0);
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let (status, _, b_payload, _) =
        http_json(port, "GET", &blame_url(&fx.gen_b, PINNED_PATH, 1, 6, "")).await;
    assert_eq!(status, 200, "{b_payload}");
    assert_matches_raw_blame(
        &b_payload,
        &fx.gen_b,
        &fx.commit_b,
        PINNED_PATH,
        1,
        6,
        &fx.repo,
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
    assert_ne!(head_status, 405);
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));

    let direct_app = retained_file_xref_history_refs_blame_router(Arc::clone(&service));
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
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(held_direct);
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
    .expect("draining gated blame response must complete")
    .unwrap();
    let (held_status, held_headers, held_body) = parse_http_response("GET", &held_raw);
    assert_eq!(held_status, 200);
    assert_eq!(
        header_value(&held_headers, "content-type"),
        Some("application/json")
    );
    let held_payload: Value = serde_json::from_slice(&held_body).unwrap();
    assert_matches_raw_blame(
        &held_payload,
        &fx.gen_a,
        &fx.commit_a,
        PINNED_PATH,
        1,
        5,
        &fx.repo,
    );
    wait_until(
        Duration::from_secs(10),
        || matches!(service.release_resident(&fx.gen_a), Ok(true)),
        "A release after gated blame drain and dropped direct Response",
    )
    .await;
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, c_payload, _) =
        http_json(port, "GET", &blame_url(&fx.gen_c, PINNED_PATH, 1, 7, "")).await;
    assert_eq!(status, 200, "{c_payload}");
    assert_matches_raw_blame(
        &c_payload,
        &fx.gen_c,
        &fx.commit_c,
        PINNED_PATH,
        1,
        7,
        &fx.repo,
    );
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;

    // Round 2: zero-linger client RST at the body gate releases A ownership
    // and allows C to load/read while remaining read-only.
    let rst_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(rst_service.initialize_default(&fx.gen_a).unwrap());
    drop(rst_service.pin_generation(&fx.gen_b).unwrap());
    let rst_gate = BodyGate::new();
    let rst_app = retained_file_xref_history_refs_blame_router(Arc::clone(&rst_service)).layer(
        axum::middleware::from_fn_with_state(rst_gate.clone(), gate_blame_body_first_frame),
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
        .expect("round2 gated blame response must produce first body frame");
    rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after zero-linger client RST at blame body gate",
    )
    .await;
    drop(rst_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, c_payload, _) = http_json(
        rst_port,
        "GET",
        &blame_url(&fx.gen_c, PINNED_PATH, 1, 7, ""),
    )
    .await;
    assert_eq!(status, 200, "{c_payload}");
    assert_matches_raw_blame(
        &c_payload,
        &fx.gen_c,
        &fx.commit_c,
        PINNED_PATH,
        1,
        7,
        &fx.repo,
    );
    assert_eq!(rst_service.history_stats().active_sessions, 0);
    assert_eq!(rst_service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(rst_server).await;
}
