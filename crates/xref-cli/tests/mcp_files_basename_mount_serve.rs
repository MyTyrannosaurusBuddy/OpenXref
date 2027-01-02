//! Real multi-mount Git/catalog `xref serve` + raw MCP stdio/TCP HTTP tests and
//! clearly separated controlled mock-backend tests for the #303 explicit
//! literal `mount` extension of existing `openxref_files_basename` over the
//! #300 scoped `GET /api/v1/files/basename` route. No new MCP tool is added.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use xref_index::pipeline::{build_index, IndexOptions};

static SERIAL_TEST_LOCK: Mutex<()> = Mutex::new(());

const ROUTE: &str = "/api/v1/files/basename";
const DEFAULT_LIMIT: u64 = 20;
const FICTIONAL_AUTHOR: &str = "Fictional Mount Basename Author";
const FICTIONAL_EMAIL: &str = "fictional.mount.basename@example.test";

fn write_bytes(root: &Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn write(root: &Path, rel: &str, content: &str) {
    write_bytes(root, rel, content.as_bytes());
}

fn git_output(root: &Path, args: &[&str]) -> Vec<u8> {
    let output = Command::new("git")
        .current_dir(root)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} failed to start: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed (status {:?}): stdout={} stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn git(root: &Path, args: &[&str]) -> String {
    String::from_utf8_lossy(&git_output(root, args))
        .trim()
        .to_string()
}

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.name", FICTIONAL_AUTHOR]);
    git(root, &["config", "user.email", FICTIONAL_EMAIL]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.safecrlf", "false"]);
    git(root, &["config", "core.precomposeunicode", "false"]);
    git(root, &["config", "core.ignorecase", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn current_generation(index: &Path) -> String {
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn build_generation(root: &Path, index: &Path) -> String {
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    current_generation(index)
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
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

fn http_get_raw(port: u16, path: &str) -> io::Result<(u16, Vec<u8>, Value)> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(60)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes())?;
    stream.flush()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let header_end = find_subsequence(&raw, b"\r\n\r\n")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing headers"))?;
    let headers = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid headers"))?;
    let status = headers
        .split("\r\n")
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid status"))?;
    let mut chunked = false;
    let mut content_length = None;
    for line in headers.split("\r\n").skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            } else if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse::<usize>().ok();
            }
        }
    }
    let mut body = raw[header_end + 4..].to_vec();
    if chunked {
        body = decode_chunked(&body);
    } else if let Some(length) = content_length {
        if body.len() < length {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated HTTP body",
            ));
        }
        body.truncate(length);
    }
    let value: Value = serde_json::from_slice(&body)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    Ok((status, body, value))
}

fn http_get(port: u16, path: &str) -> io::Result<(u16, Value)> {
    http_get_raw(port, path).map(|(status, _raw, value)| (status, value))
}

struct Server(Option<Child>);
impl Drop for Server {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn start_server(
    binary: &str,
    index: &Path,
    root: &Path,
    port: u16,
    snapshot_id: &str,
    extra_flags: &[&str],
) -> Server {
    let mut command = Command::new(binary);
    command
        .args(["serve", "-i"])
        .arg(index)
        .arg("-r")
        .arg(root)
        .args(["--snapshot", snapshot_id]);
    command.args(extra_flags);
    let child = command
        .args(["-p", &port.to_string(), "--bind", "127.0.0.1"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn xref serve");
    let mut server = Server(Some(child));
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(Some(status)) = server.0.as_mut().unwrap().try_wait() {
            panic!("xref serve exited early: {status}");
        }
        if let Ok((200, body)) = http_get(port, "/api/v1/health") {
            if body["ready"] == true {
                return server;
            }
        }
        assert!(Instant::now() < deadline, "xref serve not healthy");
        thread::sleep(Duration::from_millis(25));
    }
}

fn percent_encode(raw: &str) -> String {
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

fn percent_decode_once(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap();
                out.push(u8::from_str_radix(hex, 16).unwrap());
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DecodedRequest {
    snapshot_id: String,
    basename: String,
    limit: Option<String>,
    mount: Option<String>,
    pairs: Vec<(String, String)>,
}

fn parse_request_line(request_line: &str) -> DecodedRequest {
    let mut parts = request_line.split_whitespace();
    assert_eq!(parts.next(), Some("GET"), "{request_line}");
    let raw_target = parts.next().expect("request target");
    let (path, raw_query) = raw_target.split_once('?').unwrap_or((raw_target, ""));
    assert_eq!(path, ROUTE, "unexpected backend route: {request_line}");
    let pairs: Vec<(String, String)> = raw_query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').expect("query pair");
            (key.to_string(), percent_decode_once(value))
        })
        .collect();
    let find = |key: &str| -> Option<String> {
        let mut found = pairs
            .iter()
            .filter(|(name, _)| name == key)
            .map(|(_, value)| value.clone());
        let first = found.next();
        assert!(
            found.next().is_none(),
            "duplicate query key {key}: {pairs:?}"
        );
        first
    };
    for (key, _) in &pairs {
        assert!(
            matches!(key.as_str(), "snapshot_id" | "basename" | "limit" | "mount"),
            "unexpected query key {key}"
        );
    }
    DecodedRequest {
        snapshot_id: find("snapshot_id").expect("snapshot_id query"),
        basename: find("basename").expect("basename query"),
        limit: find("limit"),
        mount: find("mount"),
        pairs,
    }
}

fn limit_text(value: &Value) -> Option<String> {
    match value {
        Value::Number(number) => {
            if let Some(v) = number.as_i64() {
                Some(v.to_string())
            } else {
                number.as_u64().map(|v| v.to_string())
            }
        }
        _ => None,
    }
}

fn direct_basename_path(args: &Value) -> String {
    let mut pairs = vec![
        (
            "snapshot_id",
            args["snapshot_id"].as_str().unwrap_or_default().to_string(),
        ),
        (
            "basename",
            args["basename"].as_str().unwrap_or_default().to_string(),
        ),
    ];
    if let Some(limit) = args.get("limit").and_then(limit_text) {
        pairs.push(("limit", limit));
    }
    if let Some(mount) = args.get("mount").and_then(Value::as_str) {
        pairs.push(("mount", mount.to_string()));
    }
    let query = pairs
        .iter()
        .map(|(key, value)| format!("{key}={}", percent_encode(value)))
        .collect::<Vec<_>>()
        .join("&");
    format!("{ROUTE}?{query}")
}

fn assert_text_matches_structured(result: &Value) {
    let text = result["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        text,
        serde_json::to_string(&result["structuredContent"]).unwrap()
    );
}

struct McpClient {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    rx: mpsc::Receiver<String>,
    reader: Option<thread::JoinHandle<()>>,
    stderr: Option<thread::JoinHandle<String>>,
    seen: Vec<String>,
    next_id: u64,
    expected_responses: usize,
}

impl McpClient {
    fn start(binary: &str, backend: &str) -> Self {
        let mut child = Command::new(binary)
            .args(["mcp", "--backend", backend])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn xref mcp");
        let stdin = child.stdin.take().expect("mcp stdin");
        let stdout = child.stdout.take().expect("mcp stdout");
        let stderr = child.stderr.take().expect("mcp stderr");
        let (tx, rx) = mpsc::channel();
        let reader = thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr = thread::spawn(move || {
            let mut text = String::new();
            let _ = BufReader::new(stderr).read_to_string(&mut text);
            text
        });
        Self {
            child: Some(child),
            stdin: Some(stdin),
            rx,
            reader: Some(reader),
            stderr: Some(stderr),
            seen: Vec::new(),
            next_id: 0,
            expected_responses: 0,
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let mut message = json!({"jsonrpc": "2.0", "id": id, "method": method});
        if !params.is_null() {
            message["params"] = params;
        }
        self.send_message(&message)
    }

    fn send_message(&mut self, message: &Value) -> Value {
        let id = message["id"].clone();
        self.expected_responses += 1;
        let stdin = self.stdin.as_mut().expect("mcp stdin open");
        writeln!(stdin, "{}", serde_json::to_string(message).unwrap()).unwrap();
        stdin.flush().unwrap();
        let line = self
            .rx
            .recv_timeout(Duration::from_secs(120))
            .expect("timed out waiting for MCP response");
        self.seen.push(line.clone());
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["jsonrpc"], "2.0");
        assert_eq!(value["id"], id);
        value
    }

    fn notify(&mut self, method: &str, params: Value) {
        let mut message = json!({"jsonrpc": "2.0", "method": method});
        if !params.is_null() {
            message["params"] = params;
        }
        let stdin = self.stdin.as_mut().expect("mcp stdin open");
        writeln!(stdin, "{}", serde_json::to_string(&message).unwrap()).unwrap();
        stdin.flush().unwrap();
    }

    fn init(&mut self) -> Value {
        let init = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "mcp-files-basename-mount-test", "version": "1.0"}
            }),
        );
        self.notify("notifications/initialized", json!({}));
        init
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
    }

    fn finish(mut self) -> (Vec<String>, String) {
        self.stdin.take();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut exited = false;
        while Instant::now() < deadline {
            if let Some(child) = self.child.as_mut() {
                if let Ok(Some(_)) = child.try_wait() {
                    exited = true;
                    break;
                }
            }
            thread::sleep(Duration::from_millis(25));
        }
        if !exited {
            if let Some(child) = self.child.as_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
            panic!("xref mcp did not exit after stdin close");
        }
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
        while let Ok(line) = self.rx.try_recv() {
            self.seen.push(line);
        }
        let stderr = self
            .stderr
            .take()
            .and_then(|handle| handle.join().ok())
            .unwrap_or_default();
        assert_eq!(self.seen.len(), self.expected_responses);
        (self.seen, stderr)
    }
}

struct RecordingProxy {
    port: u16,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl RecordingProxy {
    fn start(target_port: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_requests = Arc::clone(&requests);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut client, _)) => {
                        client.set_nonblocking(false).ok();
                        client.set_read_timeout(Some(Duration::from_secs(10))).ok();
                        let mut raw = Vec::new();
                        let mut buf = [0u8; 4096];
                        let header_end = loop {
                            match client.read(&mut buf) {
                                Ok(0) => break None,
                                Ok(n) => {
                                    raw.extend_from_slice(&buf[..n]);
                                    if let Some(pos) = find_subsequence(&raw, b"\r\n\r\n") {
                                        break Some(pos);
                                    }
                                }
                                Err(_) => break None,
                            }
                        };
                        let Some(header_end) = header_end else {
                            continue;
                        };
                        let headers = String::from_utf8_lossy(&raw[..header_end]);
                        let request_line = headers.lines().next().unwrap_or("").to_string();
                        thread_requests.lock().unwrap().push(request_line.clone());
                        let mut upstream = TcpStream::connect(("127.0.0.1", target_port)).unwrap();
                        upstream
                            .set_read_timeout(Some(Duration::from_secs(60)))
                            .ok();
                        upstream.write_all(&raw[..=header_end + 3]).unwrap();
                        let mut response = Vec::new();
                        let _ = upstream.read_to_end(&mut response);
                        let _ = client.write_all(&response);
                        let _ = client.flush();
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn take_requests(&self) -> Vec<String> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }
}

impl Drop for RecordingProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Clone)]
struct MockRequest {
    method: String,
    target: String,
}

struct MockBackend {
    port: u16,
    requests: Arc<Mutex<Vec<MockRequest>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockBackend {
    fn start<F>(responder: F) -> Self
    where
        F: Fn(&MockRequest) -> Vec<u8> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_requests = Arc::clone(&requests);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).ok();
                        stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
                        let mut raw = Vec::new();
                        let mut buf = [0u8; 4096];
                        let header_end = loop {
                            match stream.read(&mut buf) {
                                Ok(0) => break None,
                                Ok(n) => {
                                    raw.extend_from_slice(&buf[..n]);
                                    if let Some(pos) = find_subsequence(&raw, b"\r\n\r\n") {
                                        break Some(pos);
                                    }
                                }
                                Err(_) => break None,
                            }
                        };
                        let Some(header_end) = header_end else {
                            continue;
                        };
                        let headers = String::from_utf8_lossy(&raw[..header_end]);
                        let request_line = headers.lines().next().unwrap_or("");
                        let mut parts = request_line.split_whitespace();
                        let method = parts.next().unwrap_or("").to_string();
                        let target = parts.next().unwrap_or("").to_string();
                        let request = MockRequest { method, target };
                        thread_requests.lock().unwrap().push(request.clone());
                        let response = responder(&request);
                        let _ = stream.write_all(&response);
                        let _ = stream.flush();
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn requests(&self) -> Vec<MockRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for MockBackend {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn mock_http_json(status: u16, reason: &str, body: &Value) -> Vec<u8> {
    let bytes = serde_json::to_vec(body).unwrap();
    let mut response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    )
    .into_bytes();
    response.extend_from_slice(&bytes);
    response
}

fn parse_mock_target(target: &str) -> DecodedRequest {
    parse_request_line(&format!("GET {target} HTTP/1.1"))
}

fn mock_file(path: &str, lang: &str, size: Value, mtime: Value) -> Value {
    json!({"path": path, "lang": lang, "size": size, "mtime": mtime})
}

fn valid_mock_unscoped(decoded: &DecodedRequest, limit: u64) -> Value {
    let files = if decoded.basename == "no_hit" {
        json!([])
    } else {
        json!([mock_file(
            &format!("a/src/{}", decoded.basename),
            "c",
            json!(12),
            json!(-5)
        )])
    };
    json!({
        "snapshot_id": decoded.snapshot_id,
        "basename": decoded.basename,
        "limit": limit,
        "files": files,
        "truncated": false,
    })
}

fn valid_mock_scoped(decoded: &DecodedRequest, limit: u64) -> Value {
    let mount = decoded.mount.as_deref().unwrap_or_default();
    let files = if decoded.basename == "no_hit" {
        json!([])
    } else {
        json!([mock_file(
            &format!("{mount}/src/{}", decoded.basename),
            "c",
            json!(12),
            json!(-5)
        )])
    };
    let returned = files.as_array().map_or(0u64, |items| items.len() as u64);
    json!({
        "snapshot_id": decoded.snapshot_id,
        "mount": mount,
        "basename": decoded.basename,
        "limit": limit,
        "files": files,
        "truncated": false,
        "work": {
            "algorithm": "sorted_basename_mount_bucket_lookup",
            "selector_validation_probes": 1,
            "mount_scope_lookups": 1,
            "bucket_lookups": 1,
            "ownership_checks": 0,
            "candidate_entries_accessed": returned,
            "path_comparisons": 0,
            "entries_returned": returned,
        }
    })
}

#[test]
fn mcp_files_basename_shared_validator_parity_fixture() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../tools/fixtures/files-basename-mount-validator-parity.json"
    ))
    .unwrap();
    assert_eq!(
        fixture["schema"],
        "openxref-files-basename-mount-validator-parity-v1"
    );
    let cases = fixture["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 76);
    let binary = env!("CARGO_BIN_EXE_xref");
    let mut accepted = 0usize;
    let mut rejected = 0usize;
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let accept = case["accept"].as_bool().unwrap();
        let args = case["args"].clone();
        let payload = case["payload"].clone();
        let respond = payload.clone();
        let mock = MockBackend::start(move |_request| mock_http_json(200, "OK", &respond));
        let mut client = McpClient::start(binary, &mock.url());
        client.init();
        let result = client.call_tool("openxref_files_basename", args.clone());
        assert_eq!(
            mock.requests().len(),
            1,
            "{name}: exactly one GET and no retry"
        );
        assert_eq!(mock.requests()[0].method, "GET", "{name}");
        assert_eq!(
            mock.requests()[0].target,
            direct_basename_path(&args),
            "{name}: wire target"
        );
        if accept {
            accepted += 1;
            let result = &result["result"];
            assert_eq!(result["isError"], false, "{name}: {result}");
            assert_text_matches_structured(result);
            assert_eq!(result["structuredContent"], payload, "{name}");
        } else {
            rejected += 1;
            let expected_code = case
                .get("expected_code")
                .and_then(Value::as_str)
                .unwrap_or("internal");
            let result = &result["result"];
            assert_eq!(result["isError"], true, "{name}: {result}");
            assert_eq!(
                result["structuredContent"]["code"], expected_code,
                "{name}: {result}"
            );
            assert_eq!(
                result["structuredContent"]["retryable"], false,
                "{name}: {result}"
            );
            assert_text_matches_structured(result);
            if expected_code == "snapshot_mismatch" {
                assert_eq!(result["_meta"]["http_status"], 409, "{name}");
                assert!(result["_meta"]["hint"].as_str().unwrap().contains("re-pin"));
            }
        }
        let _ = client.finish();
    }
    assert_eq!((accepted, rejected), (15, 61));
}

#[test]
fn mcp_files_basename_mount_controlled_mock_local_old_server_and_typed_errors() {
    let _serial = SERIAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mock = MockBackend::start(|request| {
        let decoded = parse_mock_target(&request.target);
        let limit = decoded
            .limit
            .as_deref()
            .and_then(|text| text.parse::<u64>().ok())
            .unwrap_or(DEFAULT_LIMIT);
        match decoded.basename.as_str() {
            "old_server_400" => mock_http_json(
                400,
                "Bad Request",
                &json!({
                    "error": "query parameter \"mount\" is not accepted by /api/v1/files/basename; only snapshot_id, basename and limit are supported",
                    "code": "bad_request",
                    "retryable": false
                }),
            ),
            "old_server_5field" => mock_http_json(200, "OK", &valid_mock_unscoped(&decoded, 20)),
            "typed_400" => mock_http_json(
                400,
                "Bad Request",
                &json!({"error": "safe backend bad request", "code": "bad_request", "retryable": false}),
            ),
            "typed_404" => mock_http_json(
                404,
                "Not Found",
                &json!({"error": "safe backend not found", "code": "not_found", "retryable": false}),
            ),
            "typed_409" => mock_http_json(
                409,
                "Conflict",
                &json!({"error": "safe backend snapshot mismatch", "code": "snapshot_mismatch", "retryable": false}),
            ),
            "typed_500" => mock_http_json(
                500,
                "Internal Server Error",
                &json!({"error": "safe backend internal", "code": "internal", "retryable": false}),
            ),
            "typed_503" => mock_http_json(
                503,
                "Service Unavailable",
                &json!({"error": "safe backend busy", "code": "busy", "retryable": true}),
            ),
            "wrong_snapshot" if decoded.mount.is_some() => {
                let mut value = valid_mock_scoped(&decoded, limit);
                value["snapshot_id"] = json!("other-pin");
                mock_http_json(200, "OK", &value)
            }
            _ => {
                if decoded.mount.is_some() {
                    mock_http_json(200, "OK", &valid_mock_scoped(&decoded, limit))
                } else {
                    mock_http_json(200, "OK", &valid_mock_unscoped(&decoded, limit))
                }
            }
        }
    });
    let binary = env!("CARGO_BIN_EXE_xref");
    let mut client = McpClient::start(binary, &mock.url());
    let init = client.init();
    let listed = client.request("tools/list", json!({}));
    assert_eq!(
        listed["result"]["tools"].as_array().unwrap().len(),
        29,
        "existing tool inventory plus two new tools must be 29"
    );
    let tool = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "openxref_files_basename")
        .expect("openxref_files_basename tool definition");
    let props = tool["inputSchema"]["properties"].as_object().unwrap();
    assert!(props.contains_key("mount"));
    assert_eq!(props["mount"]["type"], "string");
    let instructions = init["result"]["instructions"].as_str().unwrap();
    assert!(instructions.contains("optional literal string mount"));
    assert!(instructions.contains("closed seven-field"));

    // Local structural invalidity: typed 400 and zero backend requests.
    let local_bad = [
        json!({"snapshot_id": "pin", "basename": "alpha.c", "mount": null}),
        json!({"snapshot_id": "pin", "basename": "alpha.c", "mount": true}),
        json!({"snapshot_id": "pin", "basename": "alpha.c", "mount": 7}),
        json!({"snapshot_id": "pin", "basename": "alpha.c", "mount": 1.5}),
        json!({"snapshot_id": "pin", "basename": "alpha.c", "mount": []}),
        json!({"snapshot_id": "pin", "basename": "alpha.c", "mount": {}}),
        json!({"snapshot_id": "pin", "basename": "alpha.c", "mount": "a", "extra": true}),
        json!({"snapshot_id": "pin", "basename": "alpha.c", "mount": "a", "path": "a.c"}),
        json!({"snapshot_id": "", "basename": "alpha.c", "mount": null}),
        json!({"snapshot_id": "pin", "basename": "alpha.c", "mount": "a", "limit": null}),
        json!({"snapshot_id": "pin", "basename": "alpha.c", "mount": "a", "limit": 1.5}),
        json!({"mount": "a"}),
    ];
    for args in local_bad {
        let before = mock.requests().len();
        let result = client.call_tool("openxref_files_basename", args.clone());
        assert_eq!(
            mock.requests().len(),
            before,
            "local invalid args must send zero backend requests: {args}"
        );
        let result = &result["result"];
        assert_eq!(result["isError"], true, "{args}: {result}");
        assert_eq!(result["structuredContent"]["code"], "bad_request", "{args}");
        assert_eq!(result["structuredContent"]["retryable"], false, "{args}");
        assert_eq!(result["_meta"]["http_status"], 400, "{args}");
        assert_text_matches_structured(result);
    }

    // Old no-mount unscoped positive control remains unchanged.
    {
        let args = json!({"snapshot_id": "pin", "basename": "success", "limit": 2});
        let direct = direct_basename_path(&args);
        let before = mock.requests().len();
        let result = client.call_tool("openxref_files_basename", args.clone());
        assert_eq!(mock.requests().len(), before + 1);
        assert_eq!(mock.requests().last().unwrap().target, direct);
        let decoded = parse_mock_target(&direct);
        assert!(decoded.mount.is_none());
        let result = &result["result"];
        assert_eq!(result["isError"], false, "{result}");
        assert_text_matches_structured(result);
        assert_eq!(
            result["structuredContent"],
            valid_mock_unscoped(&decoded, 2)
        );
        assert_eq!(result["structuredContent"].as_object().unwrap().len(), 5);
    }

    // Scoped legal request: one GET, mount last after optional limit, raw echo.
    {
        let args = json!({
            "snapshot_id": "pin",
            "basename": "success",
            "limit": 3,
            "mount": "z café+100% 空格"
        });
        let direct = direct_basename_path(&args);
        assert_eq!(
            direct,
            format!(
                "{ROUTE}?snapshot_id=pin&basename=success&limit=3&mount={}",
                percent_encode("z café+100% 空格")
            )
        );
        let before = mock.requests().len();
        let result = client.call_tool("openxref_files_basename", args.clone());
        assert_eq!(mock.requests().len(), before + 1);
        assert_eq!(mock.requests().last().unwrap().target, direct);
        let parsed = parse_mock_target(&direct);
        assert_eq!(
            parsed
                .pairs
                .iter()
                .map(|(key, _)| key.as_str())
                .collect::<Vec<_>>(),
            ["snapshot_id", "basename", "limit", "mount"]
        );
        assert_eq!(parsed.mount.as_deref(), Some("z café+100% 空格"));
        let result = &result["result"];
        assert_eq!(result["isError"], false, "{result}");
        assert_text_matches_structured(result);
        assert_eq!(result["structuredContent"], valid_mock_scoped(&parsed, 3));
        assert_eq!(result["structuredContent"].as_object().unwrap().len(), 7);
    }

    // Every structural string (empty/NUL/Unicode/space/+/%/overlong) is
    // forwarded byte-literally once; backend typed 400 is passed through.
    let raw_mounts = [
        String::new(),
        "a/b".to_string(),
        "a//b".to_string(),
        "z café+100% 空格".to_string(),
        "cafe\u{0301}".to_string(),
        "a b+c%2B".to_string(),
        "a\u{0}b".to_string(),
        "m".repeat(4097),
    ];
    for mount in raw_mounts {
        let args = json!({"snapshot_id": "pin", "basename": "typed_400", "mount": mount});
        let direct = direct_basename_path(&args);
        let before = mock.requests().len();
        let result = client.call_tool("openxref_files_basename", args.clone());
        assert_eq!(mock.requests().len(), before + 1, "mount {mount:?}");
        assert_eq!(
            mock.requests().last().unwrap().target,
            direct,
            "mount {mount:?}: target must be once-encoded raw literal"
        );
        let parsed = parse_mock_target(&direct);
        assert_eq!(parsed.mount.as_deref(), Some(mount.as_str()));
        let result = &result["result"];
        assert_eq!(result["isError"], true, "mount {mount:?}: {result}");
        assert_eq!(result["structuredContent"]["code"], "bad_request");
        assert_eq!(result["_meta"]["http_status"], 400);
        assert_text_matches_structured(result);
    }

    // Old server strict-whitelist typed 400 is honest pass-through, no retry.
    {
        let args =
            json!({"snapshot_id": "pin", "basename": "old_server_400", "mount": "mount-one"});
        let direct = direct_basename_path(&args);
        let before = mock.requests().len();
        let result = client.call_tool("openxref_files_basename", args.clone());
        assert_eq!(mock.requests().len(), before + 1);
        assert_eq!(mock.requests().last().unwrap().target, direct);
        let result = &result["result"];
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(result["structuredContent"]["code"], "bad_request");
        assert_eq!(result["structuredContent"]["retryable"], false);
        assert_eq!(result["_meta"]["http_status"], 400);
        assert_text_matches_structured(result);
    }

    // Old server that ignores mount and returns a 200 unscoped five-field
    // payload for an explicit mount request must fail closed as typed internal.
    {
        let args =
            json!({"snapshot_id": "pin", "basename": "old_server_5field", "mount": "mount-one"});
        let direct = direct_basename_path(&args);
        let before = mock.requests().len();
        let result = client.call_tool("openxref_files_basename", args.clone());
        assert_eq!(mock.requests().len(), before + 1);
        assert_eq!(mock.requests().last().unwrap().target, direct);
        let result = &result["result"];
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(result["structuredContent"]["code"], "internal");
        assert_eq!(result["structuredContent"]["retryable"], false);
        assert_text_matches_structured(result);
        assert!(result["structuredContent"].get("files").is_none());
    }

    // Backend typed 400/404/409/500/503 pass through with exact status/retry.
    for (basename, status, code, retryable) in [
        ("typed_400", 400u16, "bad_request", false),
        ("typed_404", 404, "not_found", false),
        ("typed_409", 409, "snapshot_mismatch", false),
        ("typed_500", 500, "internal", false),
        ("typed_503", 503, "busy", true),
    ] {
        let args = json!({"snapshot_id": "pin", "basename": basename, "mount": "mount-one"});
        let direct = direct_basename_path(&args);
        let before = mock.requests().len();
        let result = client.call_tool("openxref_files_basename", args.clone());
        assert_eq!(mock.requests().len(), before + 1, "{basename}");
        assert_eq!(mock.requests().last().unwrap().target, direct);
        let result = &result["result"];
        assert_eq!(result["isError"], true, "{basename}: {result}");
        assert_eq!(result["structuredContent"]["code"], code);
        assert_eq!(result["structuredContent"]["retryable"], retryable);
        assert_eq!(result["_meta"]["http_status"], status);
        if code == "snapshot_mismatch" {
            assert!(result["_meta"]["hint"].as_str().unwrap().contains("re-pin"));
        }
        assert_text_matches_structured(result);
    }

    // 200 wrong snapshot echo for explicit mount -> typed 409 snapshot_mismatch.
    {
        let args =
            json!({"snapshot_id": "pin", "basename": "wrong_snapshot", "mount": "mount-one"});
        let before = mock.requests().len();
        let result = client.call_tool("openxref_files_basename", args.clone());
        assert_eq!(mock.requests().len(), before + 1);
        let result = &result["result"];
        assert_eq!(result["isError"], true);
        assert_eq!(result["structuredContent"]["code"], "snapshot_mismatch");
        assert_eq!(result["_meta"]["http_status"], 409);
        assert!(result["_meta"]["hint"].as_str().unwrap().contains("re-pin"));
        assert_text_matches_structured(result);
    }

    let _ = client.finish();
}

fn raw_git_files(mount_dir: &Path, mount: &str, commit: &str) -> Vec<(String, u64)> {
    let output = git_output(
        mount_dir,
        &["ls-tree", "-r", "-z", "--long", "--full-tree", commit],
    );
    let mut files = Vec::new();
    for record in output.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let tab = record
            .iter()
            .position(|byte| *byte == b'\t')
            .expect("ls-tree record has tab");
        let header = String::from_utf8(record[..tab].to_vec()).unwrap();
        let fields: Vec<&str> = header.split_whitespace().collect();
        assert!(fields.len() >= 4, "unexpected ls-tree header: {header:?}");
        if fields[1] != "blob" {
            continue;
        }
        let size: u64 = fields[3].parse().unwrap();
        let rel = String::from_utf8(record[tab + 1..].to_vec()).unwrap();
        files.push((format!("{mount}/{rel}"), size));
    }
    files
}

fn raw_workspace_files(
    workspace: &Path,
    commits: &BTreeMap<&'static str, String>,
    mounts: &[&'static str],
) -> Vec<(String, u64)> {
    let mut files = Vec::new();
    for mount in mounts {
        let commit = commits
            .get(mount)
            .unwrap_or_else(|| panic!("missing commit for {mount}"));
        files.extend(raw_git_files(&workspace.join(mount), mount, commit));
    }
    files
}

fn longest_owner<'a>(path: &str, mounts: &[&'a str]) -> Option<&'a str> {
    let mut best: Option<&'a str> = None;
    for mount in mounts {
        let owned = path == *mount
            || path
                .strip_prefix(mount)
                .is_some_and(|rest| rest.starts_with('/'));
        if owned && best.is_none_or(|current| mount.len() > current.len()) {
            best = Some(mount);
        }
    }
    best
}

fn binary_search_probes(sorted: &[&str], target: &str) -> usize {
    let mut lo = 0usize;
    let mut hi = sorted.len();
    let mut probes = 0usize;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        probes += 1;
        match sorted[mid].cmp(target) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => return probes,
        }
    }
    probes
}

fn expected_selector_probes(
    catalog_mounts: &[&str],
    selected_mounts: Option<&[&str]>,
    mount: &str,
) -> usize {
    let mut probes = 0usize;
    if let Some(selected) = selected_mounts {
        let mut sorted = selected.to_vec();
        sorted.sort();
        probes += binary_search_probes(&sorted, mount);
    }
    let mut sorted = catalog_mounts.to_vec();
    sorted.sort();
    probes + binary_search_probes(&sorted, mount)
}

fn expected_scoped_files<'a>(
    raw_files: &'a [(String, u64)],
    mounts: &[&str],
    mount: &str,
    basename: &str,
    limit: u64,
) -> (Vec<&'a (String, u64)>, bool) {
    let mut matches: Vec<&(String, u64)> = raw_files
        .iter()
        .filter(|(path, _)| {
            longest_owner(path, mounts) == Some(mount)
                && path
                    .rsplit_once('/')
                    .map_or(path.as_str(), |(_, last)| last)
                    .as_bytes()
                    == basename.as_bytes()
        })
        .collect();
    matches.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let truncated = matches.len() > limit as usize;
    matches.truncate(limit as usize);
    (matches, truncated)
}

fn assert_forbidden_absent(value: &Value, forbidden: &[String], label: &str) {
    let rendered = value.to_string();
    for needle in forbidden {
        assert!(
            !rendered.contains(needle),
            "{label}: leaked {needle:?} in {rendered}"
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn check_scoped_success(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: u16,
    args: &Value,
    raw_files: &[(String, u64)],
    catalog_mounts: &[&str],
    selected_mounts: Option<&[&str]>,
    forbidden: &[String],
) -> Value {
    let snapshot_id = args["snapshot_id"].as_str().unwrap();
    let mount = args["mount"].as_str().unwrap();
    let basename = args["basename"].as_str().unwrap();
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_LIMIT);
    let (expected_files, expected_truncated) =
        expected_scoped_files(raw_files, catalog_mounts, mount, basename, limit);
    let expected_probes = expected_selector_probes(catalog_mounts, selected_mounts, mount);
    let expected_work = json!({
        "algorithm": "sorted_basename_mount_bucket_lookup",
        "selector_validation_probes": expected_probes,
        "mount_scope_lookups": 1,
        "bucket_lookups": 1,
        "ownership_checks": 0,
        "candidate_entries_accessed": if expected_truncated { limit + 1 } else { expected_files.len() as u64 },
        "path_comparisons": 0,
        "entries_returned": expected_files.len() as u64,
    });
    let direct_path = direct_basename_path(args);
    let _ = proxy.take_requests();
    let result = client.call_tool("openxref_files_basename", args.clone());
    let requests = proxy.take_requests();
    assert_eq!(
        requests.len(),
        1,
        "{args}: exactly one GET, got {requests:?}"
    );
    assert_eq!(
        requests[0].split_whitespace().nth(1).unwrap(),
        direct_path,
        "{args}: wire encoding must match direct once-encoded path"
    );
    let result = &result["result"];
    assert_eq!(result["isError"], false, "{args}: {result}");
    assert_text_matches_structured(result);
    assert_forbidden_absent(result, forbidden, &format!("scoped success {args}"));
    let structured = &result["structuredContent"];
    let (status, _raw, direct) = http_get_raw(port, &direct_path).unwrap();
    assert_eq!(status, 200, "{args}: {direct}");
    assert_eq!(structured, &direct, "{args}");
    assert_eq!(
        structured.as_object().unwrap().len(),
        7,
        "{args}: closed seven-field shape"
    );
    assert_eq!(structured["snapshot_id"], snapshot_id);
    assert_eq!(structured["mount"], mount);
    assert_eq!(structured["basename"], basename);
    assert_eq!(structured["limit"], limit);
    assert_eq!(structured["truncated"], expected_truncated, "{args}");
    assert_eq!(structured["work"], expected_work, "{args}: work oracle");
    for forbidden_field in ["file_id", "total", "cursor", "next_cursor", "complete"] {
        assert!(
            structured.get(forbidden_field).is_none(),
            "{args}: unexpected field {forbidden_field}"
        );
    }
    let files = structured["files"].as_array().unwrap();
    assert_eq!(files.len(), expected_files.len(), "{args}: file count");
    for (index, (entry, (expected_path, expected_size))) in
        files.iter().zip(expected_files.iter()).enumerate()
    {
        assert_eq!(
            entry.as_object().unwrap().len(),
            4,
            "{args}: files[{index}] closed row"
        );
        assert_eq!(entry["path"], expected_path.as_str(), "{args}");
        assert_eq!(entry["size"], *expected_size, "{args}");
        assert!(entry["lang"].is_string(), "{args}");
        assert!(entry["mtime"].is_i64(), "{args}");
    }
    structured.clone()
}

#[allow(clippy::too_many_arguments)]
fn check_unscoped_success(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: u16,
    args: &Value,
    raw_files: &[(String, u64)],
    _mounts: &[&str],
    forbidden: &[String],
) -> Value {
    let snapshot_id = args["snapshot_id"].as_str().unwrap();
    let basename = args["basename"].as_str().unwrap();
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_LIMIT);
    let mut expected_files: Vec<&(String, u64)> = raw_files
        .iter()
        .filter(|(path, _)| {
            path.rsplit_once('/')
                .map_or(path.as_str(), |(_, last)| last)
                .as_bytes()
                == basename.as_bytes()
        })
        .collect();
    expected_files.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let expected_truncated = expected_files.len() > limit as usize;
    expected_files.truncate(limit as usize);
    let direct_path = direct_basename_path(args);
    assert!(!direct_path.contains("mount="));
    let _ = proxy.take_requests();
    let result = client.call_tool("openxref_files_basename", args.clone());
    let requests = proxy.take_requests();
    assert_eq!(
        requests.len(),
        1,
        "{args}: exactly one GET, got {requests:?}"
    );
    assert_eq!(requests[0].split_whitespace().nth(1).unwrap(), direct_path);
    let result = &result["result"];
    assert_eq!(result["isError"], false, "{args}: {result}");
    assert_text_matches_structured(result);
    assert_forbidden_absent(result, forbidden, &format!("unscoped success {args}"));
    let structured = &result["structuredContent"];
    let (status, _raw, direct) = http_get_raw(port, &direct_path).unwrap();
    assert_eq!(status, 200, "{args}: {direct}");
    assert_eq!(structured, &direct, "{args}");
    assert_eq!(
        structured.as_object().unwrap().len(),
        5,
        "{args}: unchanged closed five-field shape"
    );
    assert_eq!(structured["snapshot_id"], snapshot_id);
    assert_eq!(structured["basename"], basename);
    assert_eq!(structured["limit"], limit);
    assert_eq!(structured["truncated"], expected_truncated, "{args}");
    for forbidden_field in ["mount", "work", "file_id", "total", "cursor", "complete"] {
        assert!(
            structured.get(forbidden_field).is_none(),
            "{args}: unexpected field {forbidden_field}"
        );
    }
    let files = structured["files"].as_array().unwrap();
    assert_eq!(files.len(), expected_files.len(), "{args}: file count");
    for (entry, (expected_path, expected_size)) in files.iter().zip(expected_files.iter()) {
        assert_eq!(entry["path"], expected_path.as_str(), "{args}");
        assert_eq!(entry["size"], *expected_size, "{args}");
    }
    structured.clone()
}

#[allow(clippy::too_many_arguments)]
fn check_scoped_error(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: u16,
    args: &Value,
    expected_status: u16,
    expected_code: &str,
    forbidden: &[String],
) -> Value {
    let direct_path = direct_basename_path(args);
    let _ = proxy.take_requests();
    let result = client.call_tool("openxref_files_basename", args.clone());
    let requests = proxy.take_requests();
    assert_eq!(
        requests.len(),
        1,
        "{args}: exactly one GET and no retry, got {requests:?}"
    );
    assert_eq!(
        requests[0].split_whitespace().nth(1).unwrap(),
        direct_path,
        "{args}: wire encoding must match direct once-encoded path"
    );
    let result = &result["result"];
    assert_eq!(result["isError"], true, "{args}: {result}");
    assert_text_matches_structured(result);
    assert_forbidden_absent(result, forbidden, &format!("scoped error {args}"));
    let (status, direct) = http_get(port, &direct_path).unwrap();
    assert_eq!(status, expected_status, "{args}: {direct}");
    assert_eq!(direct["code"], expected_code, "{args}: {direct}");
    assert_eq!(result["structuredContent"], direct, "{args}");
    assert_eq!(result["_meta"]["http_status"], expected_status);
    if expected_code == "snapshot_mismatch" {
        assert!(result["_meta"]["hint"].as_str().unwrap().contains("re-pin"));
    }
    direct
}

fn check_local_bad_real(client: &mut McpClient, proxy: &RecordingProxy, args: &Value) {
    let _ = proxy.take_requests();
    let result = client.call_tool("openxref_files_basename", args.clone());
    assert!(
        proxy.take_requests().is_empty(),
        "{args}: local invalid args must send zero backend requests"
    );
    let result = &result["result"];
    assert_eq!(result["isError"], true, "{args}: {result}");
    assert_eq!(result["structuredContent"]["code"], "bad_request", "{args}");
    assert_eq!(result["structuredContent"]["retryable"], false, "{args}");
    assert_eq!(result["_meta"]["http_status"], 400, "{args}");
    assert_text_matches_structured(result);
}

fn assert_direct_error(port: u16, path: &str, status: u16, code: &str) {
    let (actual_status, _raw, body) = http_get_raw(port, path).unwrap();
    assert_eq!(actual_status, status, "{path}: {body}");
    assert_eq!(body["code"], code, "{path}: {body}");
    assert_eq!(body["retryable"], false, "{path}: {body}");
    assert_eq!(body.as_object().unwrap().len(), 3, "{path}: {body}");
}

#[test]
fn mcp_files_basename_mount_real_git_multi_mount_http_stdio_oracle_and_errors() {
    let _serial = SERIAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("workspace 空格=等号");
    let index = tmp.path().join("index 目录=索引 中文");
    fs::create_dir_all(&workspace).unwrap();
    write(
        &workspace,
        ".repo/manifest.xml",
        concat!(
            "<manifest>\n",
            "  <project name=\"shared/project\" path=\"a\" revision=\"declared/a\"/>\n",
            "  <project name=\"shared/project\" path=\"a/tools\" revision=\"declared/a-tools\"/>\n",
            "  <project name=\"shared/project\" path=\"a2\" revision=\"declared/a2\"/>\n",
            "  <project name=\"shared/project\" path=\"z café+100% 空格\" revision=\"declared/nfc\"/>\n",
            "  <project name=\"shared/project\" path=\"z cafe\u{0301}+50% 空格\" revision=\"declared/nfd\"/>\n",
            "</manifest>\n"
        ),
    );

    const MOUNT_PARENT: &str = "a";
    const MOUNT_NESTED: &str = "a/tools";
    const MOUNT_SIBLING: &str = "a2";
    const MOUNT_NFC: &str = "z café+100% 空格";
    const MOUNT_NFD: &str = "z cafe\u{0301}+50% 空格";
    const ALL_MOUNTS: [&str; 5] = [
        MOUNT_PARENT,
        MOUNT_NESTED,
        MOUNT_SIBLING,
        MOUNT_NFC,
        MOUNT_NFD,
    ];
    const SORTED_ALL_MOUNTS: [&str; 5] = [
        "a",
        "a/tools",
        "a2",
        "z cafe\u{0301}+50% 空格",
        "z café+100% 空格",
    ];

    let parent_dir = workspace.join(MOUNT_PARENT);
    let nested_dir = workspace.join(MOUNT_NESTED);
    let sibling_dir = workspace.join(MOUNT_SIBLING);
    let nfc_dir = workspace.join(MOUNT_NFC);
    let nfd_dir = workspace.join(MOUNT_NFD);

    init_repo(&nested_dir);
    write(
        &nested_dir,
        "src/nested_only.c",
        "int nested_only(void) { return 1; }\n",
    );
    write(
        &nested_dir,
        "src/shared.c",
        "int nested_shared(void) { return 1; }\n",
    );
    let nested_commit_a = commit_all(&nested_dir, "nested A fictional");

    init_repo(&parent_dir);
    for i in 0..10 {
        write(
            &parent_dir,
            &format!("shared/{i:02}/g.c"),
            &format!("int parent_g_{i}(void) {{ return {i}; }}\n"),
        );
    }
    write(
        &parent_dir,
        "src/parent_only.c",
        "int parent_only(void) { return 1; }\n",
    );
    git(&parent_dir, &["add", "tools"]);
    let parent_commit_a = commit_all(&parent_dir, "parent A fictional");

    init_repo(&sibling_dir);
    write(
        &sibling_dir,
        "src/one/g.c",
        "int sibling_g_1(void) { return 1; }\n",
    );
    write(
        &sibling_dir,
        "src/two/g.c",
        "int sibling_g_2(void) { return 2; }\n",
    );
    write(
        &sibling_dir,
        "src/a2_only.c",
        "int a2_only(void) { return 3; }\n",
    );
    let sibling_commit_a = commit_all(&sibling_dir, "sibling A fictional");

    init_repo(&nfc_dir);
    for i in 0..25 {
        write(
            &nfc_dir,
            &format!("shared/{i:02}/shared.c"),
            &format!("int nfc_shared_{i}(void) {{ return {i}; }}\n"),
        );
    }
    for i in 0..101 {
        write(
            &nfc_dir,
            &format!("many/{i:03}/many.c"),
            &format!("int many_{i}(void) {{ return {i}; }}\n"),
        );
    }
    for i in 0..2 {
        write(
            &nfc_dir,
            &format!("exact2/{i:02}/exact2.c"),
            &format!("int exact2_{i}(void) {{ return {i}; }}\n"),
        );
    }
    write(
        &nfc_dir,
        "src/中文😀.c",
        "int unicode_bmp_supp(void) { return 1; }\n",
    );
    write(&nfc_dir, "src/café.c", "int nfc_file(void) { return 1; }\n");
    write(
        &nfc_dir,
        "src/plus+100% name.c",
        "int plus_percent(void) { return 1; }\n",
    );
    let nfc_commit_a = commit_all(&nfc_dir, "nfc A fictional");

    init_repo(&nfd_dir);
    write(
        &nfd_dir,
        "src/cafe\u{0301}.c",
        "int nfd_file(void) { return 1; }\n",
    );
    write(
        &nfd_dir,
        "src/nfd_only.c",
        "int nfd_only(void) { return 1; }\n",
    );
    let nfd_commit_a = commit_all(&nfd_dir, "nfd A fictional");

    let mut commits_a: BTreeMap<&'static str, String> = BTreeMap::new();
    commits_a.insert(MOUNT_PARENT, parent_commit_a);
    commits_a.insert(MOUNT_NESTED, nested_commit_a.clone());
    commits_a.insert(MOUNT_SIBLING, sibling_commit_a.clone());
    commits_a.insert(MOUNT_NFC, nfc_commit_a);
    commits_a.insert(MOUNT_NFD, nfd_commit_a.clone());

    // Verify the real fixture Git metadata uses clearly fictional authors.
    let log_meta = git(&parent_dir, &["log", "-1", "--format=%an%n%ae"]);
    assert!(log_meta.contains(FICTIONAL_AUTHOR));
    assert!(log_meta.contains(FICTIONAL_EMAIL));

    let gen_a = build_generation(&workspace, &index);
    let binary = env!("CARGO_BIN_EXE_xref");
    let forbidden = vec![
        tmp.path().to_string_lossy().into_owned(),
        workspace.to_string_lossy().into_owned(),
        index.to_string_lossy().into_owned(),
        parent_dir.to_string_lossy().into_owned(),
        nested_dir.to_string_lossy().into_owned(),
        sibling_dir.to_string_lossy().into_owned(),
        nfc_dir.to_string_lossy().into_owned(),
        nfd_dir.to_string_lossy().into_owned(),
        FICTIONAL_AUTHOR.to_string(),
        FICTIONAL_EMAIL.to_string(),
        "fatal:".to_string(),
        "workspace_repositories".to_string(),
        "manifest.json".to_string(),
    ];

    // Fixed loaded A server starts before generation B exists.
    let port_a = free_port();
    let server_a = start_server(binary, &index, &workspace, port_a, &gen_a, &[]);
    let proxy_a = RecordingProxy::start(port_a);
    let mut client_a = McpClient::start(binary, &proxy_a.url());
    client_a.init();

    // Advance to fixed generation B (changed sizes/content and one new file).
    write(
        &nfc_dir,
        "src/中文😀.c",
        "int unicode_bmp_supp(void) { return 2; }\n// longer B content\n",
    );
    write(&nfc_dir, "src/b_only.c", "int b_only(void) { return 2; }\n");
    write(
        &parent_dir,
        "src/parent_only.c",
        "int parent_only(void) { return 10; }\n// parent B longer\n",
    );
    let parent_commit_b = commit_all(&parent_dir, "parent B fictional");
    let nfc_commit_b = commit_all(&nfc_dir, "nfc B fictional");
    let mut commits_b = commits_a.clone();
    for mount in ALL_MOUNTS {
        match mount {
            MOUNT_PARENT => {
                commits_b.insert(MOUNT_PARENT, parent_commit_b.clone());
            }
            MOUNT_NFC => {
                commits_b.insert(MOUNT_NFC, nfc_commit_b.clone());
            }
            _ => {}
        }
    }
    let gen_b = build_generation(&workspace, &index);
    assert_ne!(gen_a, gen_b);

    let port_b = free_port();
    let server_b = start_server(binary, &index, &workspace, port_b, &gen_b, &[]);
    let proxy_b = RecordingProxy::start(port_b);
    let mut client_b = McpClient::start(binary, &proxy_b.url());
    client_b.init();

    // Auxiliary real fixtures at B: explicit subset selection, malformed
    // unsupported catalog, and legacy/plain single-repo without catalog.
    let subset_index = tmp.path().join("index-subset");
    let mut subset_opts = IndexOptions::new(&workspace, &subset_index);
    subset_opts.selected_mounts = Some(vec![MOUNT_NFC.to_string(), MOUNT_NESTED.to_string()]);
    let subset_report = build_index(&subset_opts).unwrap();
    let subset_gen = subset_report.generation.clone();
    let unsupported_index = tmp.path().join("index-unsupported");
    let unsupported_gen = build_generation(&workspace, &unsupported_index);
    let unsupported_manifest_path = unsupported_index
        .join("generations")
        .join(&unsupported_gen)
        .join("manifest.json");
    let mut unsupported_manifest: Value =
        serde_json::from_slice(&fs::read(&unsupported_manifest_path).unwrap()).unwrap();
    unsupported_manifest["workspace_repositories"]["unexpected_internal_field"] = json!(true);
    fs::write(
        &unsupported_manifest_path,
        serde_json::to_vec_pretty(&unsupported_manifest).unwrap(),
    )
    .unwrap();
    let legacy_root = tmp.path().join("legacy repo 空格");
    let legacy_index = tmp.path().join("legacy index 目录");
    init_repo(&legacy_root);
    write(
        &legacy_root,
        "src/main.c",
        "int legacy(void) { return 1; }\n",
    );
    let _ = commit_all(&legacy_root, "legacy fictional");
    let legacy_gen = build_generation(&legacy_root, &legacy_index);
    let port_subset = free_port();
    let server_subset = start_server(
        binary,
        &subset_index,
        &workspace,
        port_subset,
        &subset_gen,
        &[],
    );
    let proxy_subset = RecordingProxy::start(port_subset);
    let mut client_subset = McpClient::start(binary, &proxy_subset.url());
    client_subset.init();
    let port_unsupported = free_port();
    let server_unsupported = start_server(
        binary,
        &unsupported_index,
        &workspace,
        port_unsupported,
        &unsupported_gen,
        &[],
    );
    let proxy_unsupported = RecordingProxy::start(port_unsupported);
    let mut client_unsupported = McpClient::start(binary, &proxy_unsupported.url());
    client_unsupported.init();
    let port_legacy = free_port();
    let server_legacy = start_server(
        binary,
        &legacy_index,
        &legacy_root,
        port_legacy,
        &legacy_gen,
        &[],
    );
    let proxy_legacy = RecordingProxy::start(port_legacy);
    let mut client_legacy = McpClient::start(binary, &proxy_legacy.url());
    client_legacy.init();

    // Build C and dirty the live worktree AFTER fixed A/B servers loaded.
    write(&nfc_dir, "src/c_only.c", "int c_only(void) { return 3; }\n");
    write(
        &nfc_dir,
        "shared/00/shared.c",
        "int nfc_shared_0(void) { return 100; }\n// C longer\n",
    );
    let _ = commit_all(&nfc_dir, "nfc C fictional");
    let gen_c = build_generation(&workspace, &index);
    assert_ne!(gen_b, gen_c);
    assert_eq!(current_generation(&index), gen_c);
    write(
        &nfc_dir,
        "src/中文😀.c",
        "DIRTY LIVE WORKTREE CONTENT MUST NOT APPEAR ANYWHERE 1234567890\n",
    );
    write(&nfc_dir, "dirty/untracked.c", "dirty untracked\n");
    write(
        &parent_dir,
        "src/parent_only.c",
        "DIRTY LIVE PARENT MUST NOT APPEAR ANYWHERE\n",
    );
    write(
        &parent_dir,
        "dirty_parent/untracked.c",
        "dirty parent untracked\n",
    );
    let current_before = fs::read(index.join("CURRENT")).unwrap();
    let dirty_unicode_before = fs::read(nfc_dir.join("src/中文😀.c")).unwrap();

    let raw_b = raw_workspace_files(&workspace, &commits_b, &ALL_MOUNTS);
    let raw_a = raw_workspace_files(&workspace, &commits_a, &ALL_MOUNTS);
    let subset_mounts = [MOUNT_NESTED, MOUNT_NFC];
    let raw_subset = raw_workspace_files(&workspace, &commits_b, &subset_mounts);

    // Old no-mount unscoped positive control + global K filled by other mount.
    let unscoped_g = check_unscoped_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "basename": "g.c", "limit": 3}),
        &raw_b,
        &ALL_MOUNTS,
        &forbidden,
    );
    assert_eq!(unscoped_g["truncated"], true);
    assert!(unscoped_g["files"]
        .as_array()
        .unwrap()
        .iter()
        .all(|entry| entry["path"].as_str().unwrap().starts_with("a/shared/")));

    // Scoped sibling mount K=3 returns its own 2 rows (not global K-filtered).
    let scoped_a2 = check_scoped_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "mount": MOUNT_SIBLING, "basename": "g.c", "limit": 3}),
        &raw_b,
        &SORTED_ALL_MOUNTS,
        None,
        &forbidden,
    );
    assert_eq!(scoped_a2["files"].as_array().unwrap().len(), 2);
    assert_eq!(scoped_a2["truncated"], false);
    assert_eq!(scoped_a2["work"]["candidate_entries_accessed"], 2);
    assert!(scoped_a2["files"]
        .as_array()
        .unwrap()
        .iter()
        .all(|entry| entry["path"].as_str().unwrap().starts_with("a2/")));

    // Exact K/K+1/no-hit/default 20/max 100 and work counts.
    let scoped_default = check_scoped_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "mount": MOUNT_NFC, "basename": "shared.c"}),
        &raw_b,
        &SORTED_ALL_MOUNTS,
        None,
        &forbidden,
    );
    assert_eq!(scoped_default["limit"], 20);
    assert_eq!(scoped_default["files"].as_array().unwrap().len(), 20);
    assert_eq!(scoped_default["truncated"], true);
    assert_eq!(scoped_default["work"]["candidate_entries_accessed"], 21);

    let scoped_k1 = check_scoped_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "mount": MOUNT_NFC, "basename": "shared.c", "limit": 1}),
        &raw_b,
        &SORTED_ALL_MOUNTS,
        None,
        &forbidden,
    );
    assert_eq!(scoped_k1["files"].as_array().unwrap().len(), 1);
    assert_eq!(scoped_k1["truncated"], true);
    assert_eq!(scoped_k1["work"]["candidate_entries_accessed"], 2);

    let scoped_k24 = check_scoped_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "mount": MOUNT_NFC, "basename": "shared.c", "limit": 24}),
        &raw_b,
        &SORTED_ALL_MOUNTS,
        None,
        &forbidden,
    );
    assert_eq!(scoped_k24["files"].as_array().unwrap().len(), 24);
    assert_eq!(scoped_k24["truncated"], true);
    assert_eq!(scoped_k24["work"]["candidate_entries_accessed"], 25);

    let scoped_exact25 = check_scoped_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "mount": MOUNT_NFC, "basename": "shared.c", "limit": 25}),
        &raw_b,
        &SORTED_ALL_MOUNTS,
        None,
        &forbidden,
    );
    assert_eq!(scoped_exact25["files"].as_array().unwrap().len(), 25);
    assert_eq!(scoped_exact25["truncated"], false);
    assert_eq!(scoped_exact25["work"]["candidate_entries_accessed"], 25);

    let scoped_exact2 = check_scoped_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "mount": MOUNT_NFC, "basename": "exact2.c", "limit": 2}),
        &raw_b,
        &SORTED_ALL_MOUNTS,
        None,
        &forbidden,
    );
    assert_eq!(scoped_exact2["files"].as_array().unwrap().len(), 2);
    assert_eq!(scoped_exact2["truncated"], false);

    let scoped_max = check_scoped_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "mount": MOUNT_NFC, "basename": "many.c", "limit": 100}),
        &raw_b,
        &SORTED_ALL_MOUNTS,
        None,
        &forbidden,
    );
    assert_eq!(scoped_max["limit"], 100);
    assert_eq!(scoped_max["files"].as_array().unwrap().len(), 100);
    assert_eq!(scoped_max["truncated"], true);
    assert_eq!(scoped_max["work"]["candidate_entries_accessed"], 101);

    let scoped_nohit = check_scoped_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "mount": MOUNT_NFC, "basename": "missing.c"}),
        &raw_b,
        &SORTED_ALL_MOUNTS,
        None,
        &forbidden,
    );
    assert_eq!(scoped_nohit["files"].as_array().unwrap().len(), 0);
    assert_eq!(scoped_nohit["truncated"], false);
    assert_eq!(scoped_nohit["work"]["candidate_entries_accessed"], 0);
    assert_eq!(scoped_nohit["work"]["entries_returned"], 0);

    // Parent/nested longest-segment-boundary ownership isolation.
    let parent_shared_nohit = check_scoped_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "mount": MOUNT_PARENT, "basename": "shared.c"}),
        &raw_b,
        &SORTED_ALL_MOUNTS,
        None,
        &forbidden,
    );
    assert_eq!(parent_shared_nohit["files"].as_array().unwrap().len(), 0);
    let nested_shared = check_scoped_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "mount": MOUNT_NESTED, "basename": "shared.c"}),
        &raw_b,
        &SORTED_ALL_MOUNTS,
        None,
        &forbidden,
    );
    assert_eq!(nested_shared["files"].as_array().unwrap().len(), 1);
    assert_eq!(nested_shared["files"][0]["path"], "a/tools/src/shared.c");
    let parent_nested_nohit = check_scoped_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "mount": MOUNT_PARENT, "basename": "nested_only.c"}),
        &raw_b,
        &SORTED_ALL_MOUNTS,
        None,
        &forbidden,
    );
    assert_eq!(parent_nested_nohit["files"].as_array().unwrap().len(), 0);
    let nested_only = check_scoped_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "mount": MOUNT_NESTED, "basename": "nested_only.c"}),
        &raw_b,
        &SORTED_ALL_MOUNTS,
        None,
        &forbidden,
    );
    assert_eq!(nested_only["files"].as_array().unwrap().len(), 1);

    // Unicode BMP+supplementary, literal +/%/space, NFC/NFD and mount names
    // with space/+/% are encoded exactly once and remain distinct.
    let unicode_b = check_scoped_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "mount": MOUNT_NFC, "basename": "中文😀.c"}),
        &raw_b,
        &SORTED_ALL_MOUNTS,
        None,
        &forbidden,
    );
    assert_eq!(unicode_b["files"].as_array().unwrap().len(), 1);
    let plus_percent = check_scoped_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "mount": MOUNT_NFC, "basename": "plus+100% name.c"}),
        &raw_b,
        &SORTED_ALL_MOUNTS,
        None,
        &forbidden,
    );
    assert_eq!(plus_percent["files"].as_array().unwrap().len(), 1);
    let _ = proxy_b.take_requests();
    let _ = client_b.call_tool(
        "openxref_files_basename",
        json!({"snapshot_id": gen_b, "mount": MOUNT_NFC, "basename": "plus+100% name.c"}),
    );
    let requests = proxy_b.take_requests();
    assert_eq!(requests.len(), 1);
    let target = requests[0].split_whitespace().nth(1).unwrap();
    assert!(target.contains("mount=z%20caf%C3%A9%2B100%25%20%E7%A9%BA%E6%A0%BC"));
    assert!(target.contains("basename=plus%2B100%25%20name.c"));
    let nfc_hit = check_scoped_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "mount": MOUNT_NFC, "basename": "café.c"}),
        &raw_b,
        &SORTED_ALL_MOUNTS,
        None,
        &forbidden,
    );
    assert_eq!(nfc_hit["files"].as_array().unwrap().len(), 1);
    let nfc_nfd_nohit = check_scoped_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "mount": MOUNT_NFC, "basename": "cafe\u{0301}.c"}),
        &raw_b,
        &SORTED_ALL_MOUNTS,
        None,
        &forbidden,
    );
    assert_eq!(nfc_nfd_nohit["files"].as_array().unwrap().len(), 0);
    let nfd_hit = check_scoped_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "mount": MOUNT_NFD, "basename": "cafe\u{0301}.c"}),
        &raw_b,
        &SORTED_ALL_MOUNTS,
        None,
        &forbidden,
    );
    assert_eq!(nfd_hit["files"].as_array().unwrap().len(), 1);
    let nfd_nfc_nohit = check_scoped_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "mount": MOUNT_NFD, "basename": "café.c"}),
        &raw_b,
        &SORTED_ALL_MOUNTS,
        None,
        &forbidden,
    );
    assert_eq!(nfd_nfc_nohit["files"].as_array().unwrap().len(), 0);

    // Explicit captured subset selection: selected mounts work with real
    // probes, unselected/unknown are typed 404, unscoped remains available.
    let subset_nfc = check_scoped_success(
        &mut client_subset,
        &proxy_subset,
        port_subset,
        &json!({"snapshot_id": subset_gen, "mount": MOUNT_NFC, "basename": "shared.c"}),
        &raw_subset,
        &subset_mounts,
        Some(&subset_mounts),
        &forbidden,
    );
    assert_eq!(subset_nfc["work"]["selector_validation_probes"], 2);
    assert_eq!(subset_nfc["truncated"], true);
    let subset_nested = check_scoped_success(
        &mut client_subset,
        &proxy_subset,
        port_subset,
        &json!({"snapshot_id": subset_gen, "mount": MOUNT_NESTED, "basename": "shared.c"}),
        &raw_subset,
        &subset_mounts,
        Some(&subset_mounts),
        &forbidden,
    );
    assert_eq!(subset_nested["files"].as_array().unwrap().len(), 1);
    assert_eq!(subset_nested["work"]["selector_validation_probes"], 4);
    let subset_unscoped = check_unscoped_success(
        &mut client_subset,
        &proxy_subset,
        port_subset,
        &json!({"snapshot_id": subset_gen, "basename": "shared.c"}),
        &raw_subset,
        &subset_mounts,
        &forbidden,
    );
    assert_eq!(subset_unscoped.as_object().unwrap().len(), 5);
    for unselected in [MOUNT_PARENT, MOUNT_SIBLING, "missing"] {
        let error = check_scoped_error(
            &mut client_subset,
            &proxy_subset,
            port_subset,
            &json!({"snapshot_id": subset_gen, "mount": unselected, "basename": "shared.c"}),
            404,
            "not_found",
            &forbidden,
        );
        assert_eq!(
            error["error"],
            "mount selector is not in this snapshot's captured mount selection"
        );
    }

    // Fixed loaded A/B against old pin, later generation C, CURRENT and dirty
    // live worktree: byte-literal pin priority and immutable metadata only.
    let unicode_a = check_scoped_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &json!({"snapshot_id": gen_a, "mount": MOUNT_NFC, "basename": "中文😀.c"}),
        &raw_a,
        &SORTED_ALL_MOUNTS,
        None,
        &forbidden,
    );
    let b_size_for_unicode = raw_b
        .iter()
        .find(|(path, _)| path == &format!("{MOUNT_NFC}/src/中文😀.c"))
        .unwrap()
        .1;
    let a_size_for_unicode = raw_a
        .iter()
        .find(|(path, _)| path == &format!("{MOUNT_NFC}/src/中文😀.c"))
        .unwrap()
        .1;
    assert_eq!(unicode_a["files"][0]["size"], a_size_for_unicode);
    assert_eq!(unicode_b["files"][0]["size"], b_size_for_unicode);
    assert_ne!(a_size_for_unicode, b_size_for_unicode);
    let dirty_len = dirty_unicode_before.len() as u64;
    assert_ne!(b_size_for_unicode, dirty_len);
    let b_c_only_nohit = check_scoped_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "mount": MOUNT_NFC, "basename": "c_only.c"}),
        &raw_b,
        &SORTED_ALL_MOUNTS,
        None,
        &forbidden,
    );
    assert_eq!(b_c_only_nohit["files"].as_array().unwrap().len(), 0);
    let dirty_nohit = check_scoped_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "mount": MOUNT_NFC, "basename": "untracked.c"}),
        &raw_b,
        &SORTED_ALL_MOUNTS,
        None,
        &forbidden,
    );
    assert_eq!(dirty_nohit["files"].as_array().unwrap().len(), 0);
    for wrong_pin in [gen_a.as_str(), gen_c.as_str(), "CURRENT", " pin "] {
        let error = check_scoped_error(
            &mut client_b,
            &proxy_b,
            port_b,
            &json!({"snapshot_id": wrong_pin, "mount": MOUNT_NFC, "basename": "shared.c"}),
            409,
            "snapshot_mismatch",
            &forbidden,
        );
        assert_eq!(error["retryable"], false);
    }
    // Wrong pin wins even with invalid selector/limit/basename shapes.
    check_scoped_error(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_a, "mount": "", "basename": "", "limit": 0}),
        409,
        "snapshot_mismatch",
        &forbidden,
    );
    check_scoped_error(
        &mut client_a,
        &proxy_a,
        port_a,
        &json!({"snapshot_id": gen_b, "mount": MOUNT_NFC, "basename": "shared.c"}),
        409,
        "snapshot_mismatch",
        &forbidden,
    );

    // Unknown mount, empty/invalid/overlong selectors, legacy/plain and
    // malformed catalogs are honest typed backend errors; no host path leaks.
    check_scoped_error(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "mount": "unknown-mount", "basename": "shared.c"}),
        404,
        "not_found",
        &forbidden,
    );
    for mount in [
        String::new(),
        "a//b".to_string(),
        "../escape".to_string(),
        "a\\b".to_string(),
        "a:b".to_string(),
        "m".repeat(4097),
    ] {
        check_scoped_error(
            &mut client_b,
            &proxy_b,
            port_b,
            &json!({"snapshot_id": gen_b, "mount": mount, "basename": "shared.c"}),
            400,
            "bad_request",
            &forbidden,
        );
    }
    check_scoped_error(
        &mut client_legacy,
        &proxy_legacy,
        port_legacy,
        &json!({"snapshot_id": legacy_gen, "mount": "a", "basename": "main.c"}),
        409,
        "mount_search_catalog_unavailable",
        &forbidden,
    );
    let legacy_commit = git(&legacy_root, &["rev-parse", "HEAD"]);
    let legacy_raw: Vec<(String, u64)> = raw_git_files(&legacy_root, "", &legacy_commit)
        .into_iter()
        .map(|(path, size)| (path.strip_prefix('/').unwrap().to_string(), size))
        .collect();
    let legacy_unscoped = check_unscoped_success(
        &mut client_legacy,
        &proxy_legacy,
        port_legacy,
        &json!({"snapshot_id": legacy_gen, "basename": "main.c"}),
        &legacy_raw,
        &[],
        &forbidden,
    );
    assert_eq!(legacy_unscoped.as_object().unwrap().len(), 5);
    check_scoped_error(
        &mut client_unsupported,
        &proxy_unsupported,
        port_unsupported,
        &json!({"snapshot_id": unsupported_gen, "mount": MOUNT_PARENT, "basename": "g.c"}),
        409,
        "mount_search_catalog_unsupported",
        &forbidden,
    );

    // Raw HTTP query contract: duplicate/unknown/malformed/empty/invalid
    // mount encodings reject with typed 400; direct duplicates never occur
    // from adapter single-encoded requests.
    let base_query = format!("snapshot_id={}&basename=g.c", percent_encode(&gen_b));
    assert_direct_error(
        port_b,
        &format!(
            "{ROUTE}?{base_query}&mount={}&mount={}",
            percent_encode(MOUNT_PARENT),
            percent_encode(MOUNT_PARENT)
        ),
        400,
        "bad_request",
    );
    assert_direct_error(
        port_b,
        &format!("{ROUTE}?{base_query}&mount=%ZZ"),
        400,
        "bad_request",
    );
    assert_direct_error(
        port_b,
        &format!("{ROUTE}?{base_query}&unknown=1"),
        400,
        "bad_request",
    );
    assert_direct_error(
        port_b,
        &format!("{ROUTE}?{base_query}&mount="),
        400,
        "bad_request",
    );
    assert_direct_error(
        port_b,
        &format!("{ROUTE}?{base_query}&mount=a%2F..%2Fb"),
        400,
        "bad_request",
    );

    // Local structural invalid args on the real MCP proxy send zero GETs;
    // legal structural calls send exactly one GET.
    let local_bad = [
        json!({"snapshot_id": gen_b, "basename": "shared.c", "mount": null}),
        json!({"snapshot_id": gen_b, "basename": "shared.c", "mount": true}),
        json!({"snapshot_id": gen_b, "basename": "shared.c", "mount": 7}),
        json!({"snapshot_id": gen_b, "basename": "shared.c", "mount": []}),
        json!({"snapshot_id": gen_b, "basename": "shared.c", "mount": {}}),
        json!({"snapshot_id": gen_b, "basename": "shared.c", "mount": MOUNT_NFC, "extra": true}),
        json!({"snapshot_id": "wrong", "basename": "shared.c", "mount": null}),
    ];
    for args in local_bad {
        check_local_bad_real(&mut client_b, &proxy_b, &args);
    }
    // One legal structural call still sends exactly one GET after local errors.
    let _ = check_scoped_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &json!({"snapshot_id": gen_b, "mount": MOUNT_NFC, "basename": "shared.c", "limit": 1}),
        &raw_b,
        &SORTED_ALL_MOUNTS,
        None,
        &forbidden,
    );

    // Read-only invariant: CURRENT and dirty worktree bytes were not modified.
    assert_eq!(fs::read(index.join("CURRENT")).unwrap(), current_before);
    assert_eq!(
        fs::read(nfc_dir.join("src/中文😀.c")).unwrap(),
        dirty_unicode_before
    );

    let _ = client_a.finish();
    let _ = client_b.finish();
    let _ = client_subset.finish();
    let _ = client_unsupported.finish();
    let _ = client_legacy.finish();
    drop((
        server_a,
        server_b,
        server_subset,
        server_unsupported,
        server_legacy,
    ));
}
