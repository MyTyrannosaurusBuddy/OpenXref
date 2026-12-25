//! Real `xref serve` + raw MCP stdio tests for `openxref_file_blame` (#165).
//!
//! The first test uses a real multi-author Git repository with A/B clean
//! snapshots, a later unpinned C commit, a dirty worktree and literal UTF-8 /
//! space / `+` / `%` / NFC / NFD paths. The second test uses a controlled mock
//! backend for 401/404/409/500 and empty-partial passthrough and is explicitly
//! separate from the real Git tests.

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
use xref_index::history::{pinned_file_blame_for_snapshot, FileBlameOptions};
use xref_index::pipeline::{build_index, IndexOptions};

const BLAME_PATH: &str = "src/中文 空格+%_ file.c";
const NFC_PATH: &str = "src/nfc/caf\u{00e9}+%_ file.c";
const NFD_PATH: &str = "src/nfd/cafe\u{0301}+%_ file.c";
const LONG_PATH: &str = "src/long.c";

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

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
    git(root, &["config", "core.autocrlf", "false"]);
    // Keep NFC/NFD literal path fixtures byte-faithful on macOS runners too.
    git(root, &["config", "core.precomposeunicode", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_as(root: &Path, name: &str, email: &str, message: &str) -> String {
    git(root, &["config", "user.name", name]);
    git(root, &["config", "user.email", email]);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn build_generation(root: &Path, index: &Path) -> (String, Value) {
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop);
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

fn blame_uri(pin: &str, path: &str, start: usize, end: usize) -> String {
    format!(
        "/api/v1/file/blame?snapshot_id={}&path={}&start_line={start}&end_line={end}",
        query_encode(pin),
        query_encode(path)
    )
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

struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

fn http_request(port: u16, method: &str, path: &str) -> io::Result<HttpResponse> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(60)))?;
    stream.set_write_timeout(Some(Duration::from_secs(60)))?;
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes())?;
    stream.flush()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let header_end = find_subsequence(&raw, b"\r\n\r\n")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing HTTP headers"))?;
    let headers_text = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid headers"))?;
    let mut lines = headers_text.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid status line"))?;
    let body = raw[header_end + 4..].to_vec();
    Ok(HttpResponse { status, body })
}

fn http_get(port: u16, path: &str) -> io::Result<(u16, Value)> {
    let response = http_request(port, "GET", path)?;
    let value = serde_json::from_slice(&response.body)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    Ok((response.status, value))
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

fn start_server(binary: &str, index: &Path, repo: &Path, port: u16, snapshot: &str) -> Server {
    let child = Command::new(binary)
        .args(["serve", "-i"])
        .arg(index)
        .arg("-r")
        .arg(repo)
        .args(["--snapshot", snapshot])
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
        assert!(
            Instant::now() < deadline,
            "xref serve did not become healthy"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn git_blame_oracle(
    repo: &Path,
    commit: &str,
    path: &str,
    start_line: usize,
    end_line: usize,
) -> Vec<(u64, String, String, u64)> {
    let range = format!("{start_line},{end_line}");
    let output = Command::new("git")
        .current_dir(repo)
        .args([
            "-c",
            "core.quotePath=false",
            "blame",
            "--line-porcelain",
            "-L",
            &range,
            commit,
            "--",
            path,
        ])
        .output()
        .unwrap_or_else(|error| panic!("git blame failed to start: {error}"));
    assert!(
        output.status.success(),
        "git blame failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    let lines = text.lines().collect::<Vec<_>>();
    let mut out = Vec::new();
    let mut index = 0usize;
    while index < lines.len() {
        let parts = lines[index].split_whitespace().collect::<Vec<_>>();
        let is_header = parts.len() >= 3
            && parts[0].len() >= 40
            && parts[0].bytes().all(|byte| byte.is_ascii_hexdigit())
            && parts[1].parse::<u64>().is_ok()
            && parts[2].parse::<u64>().is_ok();
        if !is_header {
            index += 1;
            continue;
        }
        let commit_id = parts[0].to_string();
        let original_line = parts[1].parse::<u64>().unwrap();
        let line_number = parts[2].parse::<u64>().unwrap();
        let mut source_path = String::new();
        index += 1;
        while index < lines.len() && !lines[index].starts_with('\t') {
            if let Some(value) = lines[index].strip_prefix("filename ") {
                source_path = value.to_string();
            }
            index += 1;
        }
        assert!(
            !source_path.is_empty(),
            "git blame oracle missing filename for {commit_id}"
        );
        out.push((line_number, commit_id, source_path, original_line));
        index += 1;
    }
    out
}

fn assert_blame_matches_oracle_and_library(
    response: &Value,
    repo: &Path,
    manifest: &Value,
    pin: &str,
    path: &str,
    start_line: usize,
    end_line: usize,
) {
    let oracle = git_blame_oracle(
        repo,
        response["recorded_commit"].as_str().unwrap(),
        path,
        start_line,
        end_line,
    );
    let lines = response["lines"].as_array().expect("lines array");
    assert_eq!(lines.len(), oracle.len(), "{path} lines");
    for (line, expected) in lines.iter().zip(&oracle) {
        assert_eq!(line["line_number"], expected.0);
        assert_eq!(line["commit"], expected.1);
        assert_eq!(line["source_path"], expected.2);
        assert_eq!(line["original_line"], expected.3);
        let mut keys = line
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        keys.sort();
        assert_eq!(
            keys,
            vec!["commit", "line_number", "original_line", "source_path"]
        );
    }
    let library = pinned_file_blame_for_snapshot(
        repo,
        manifest,
        path,
        start_line,
        end_line,
        FileBlameOptions::default(),
    )
    .unwrap();
    assert_eq!(response["snapshot_id"], pin);
    assert_eq!(response["recorded_commit"], library.recorded_commit);
    assert_eq!(response["path"], library.path);
    assert_eq!(response["start_line"], library.start_line as u64);
    assert_eq!(response["end_line"], library.end_line as u64);
    assert_eq!(response["max_lines"], 200);
    assert_eq!(response["max_output_bytes"], 262_144);
    assert_eq!(response["timeout_ms"], 5000);
    assert_eq!(response["output_bytes"], library.output_bytes as u64);
    assert_eq!(response["complete"], library.complete);
    assert_eq!(response["truncated"], library.truncated);
    assert_eq!(response["shallow"], library.shallow);
    assert_eq!(response["moves_copies_followed"], false);
    assert_eq!(response["attribution_note"], library.attribution_note);
    assert_eq!(
        response["incomplete_reasons"],
        json!(library
            .incomplete_reasons
            .iter()
            .map(|reason| reason.as_str())
            .collect::<Vec<_>>())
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
        self.expected_responses += 1;
        let stdin = self.stdin.as_mut().expect("mcp stdin open");
        writeln!(stdin, "{}", serde_json::to_string(&message).unwrap()).unwrap();
        stdin.flush().unwrap();
        let line = self
            .rx
            .recv_timeout(Duration::from_secs(20))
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
                "clientInfo": {"name": "mcp-file-blame-test", "version": "1.0"}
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
                        client.set_read_timeout(Some(Duration::from_secs(20))).ok();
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
                        let request_line = String::from_utf8_lossy(&raw[..header_end])
                            .lines()
                            .next()
                            .unwrap_or("")
                            .to_string();
                        thread_requests.lock().unwrap().push(request_line.clone());
                        // Forward GET to the real loopback server.
                        let target = request_line.split_whitespace().nth(1).unwrap_or("/");
                        let mut upstream = TcpStream::connect(("127.0.0.1", target_port)).unwrap();
                        upstream
                            .set_read_timeout(Some(Duration::from_secs(20)))
                            .ok();
                        let upstream_request = format!(
                            "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{target_port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
                        );
                        let _ = upstream.write_all(upstream_request.as_bytes());
                        let _ = upstream.flush();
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

fn parse_captured_get(request_line: &str) -> (String, String, Vec<(String, String)>) {
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();
    let (path, raw_query) = target
        .split_once('?')
        .map(|(p, q)| (p.to_string(), q.to_string()))
        .unwrap_or((target.clone(), String::new()));
    let pairs = raw_query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, value)| (key.to_string(), percent_decode_once(value)))
        .collect();
    (method, path, pairs)
}

fn query_value<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

fn assert_mcp_text_matches_structured(result: &Value) {
    let content = result["content"].as_array().unwrap();
    assert_eq!(content.len(), 1, "{result}");
    assert_eq!(content[0]["type"], "text");
    let text_json: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text_json, result["structuredContent"]);
}

#[allow(clippy::too_many_arguments)]
fn mcp_blame_success(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: u16,
    manifest: &Value,
    repo: &Path,
    pin: &str,
    path: &str,
    start_line: usize,
    end_line: usize,
    label: &str,
) -> Value {
    let result = client.call_tool(
        "openxref_file_blame",
        json!({"snapshot_id": pin, "path": path, "start_line": start_line, "end_line": end_line}),
    );
    let requests = proxy.take_requests();
    assert_eq!(requests.len(), 1, "{label}: {requests:?}");
    let (method, req_path, pairs) = parse_captured_get(&requests[0]);
    assert_eq!(method, "GET", "{label}");
    assert_eq!(req_path, "/api/v1/file/blame", "{label}");
    assert_eq!(query_value(&pairs, "snapshot_id"), Some(pin), "{label}");
    assert_eq!(query_value(&pairs, "path"), Some(path), "{label}");
    assert_eq!(
        query_value(&pairs, "start_line"),
        Some(start_line.to_string().as_str()),
        "{label}"
    );
    assert_eq!(
        query_value(&pairs, "end_line"),
        Some(end_line.to_string().as_str()),
        "{label}"
    );
    let raw_target = requests[0].split_whitespace().nth(1).unwrap();
    assert!(
        !raw_target.contains('+'),
        "literal plus must be encoded once: {raw_target}"
    );
    assert!(
        !raw_target.contains(' '),
        "literal space must be encoded once: {raw_target}"
    );
    let outer = &result["result"];
    assert_eq!(outer["isError"], false, "{label}: {outer}");
    assert!(!outer["isError"].as_bool().unwrap(), "{label}");
    assert_mcp_text_matches_structured(outer);
    let structured = &outer["structuredContent"];
    assert_eq!(
        structured["requested"],
        json!({"path": path, "start_line": start_line, "end_line": end_line}),
        "{label}"
    );
    assert_eq!(
        structured["provenance"],
        json!({"endpoint": "/api/v1/file/blame", "snapshot_id": pin}),
        "{label}"
    );
    let (status, direct) = http_get(port, &blame_uri(pin, path, start_line, end_line)).unwrap();
    assert_eq!(status, 200, "{label}: {direct}");
    assert_eq!(structured["response"], direct, "{label}");
    assert_blame_matches_oracle_and_library(
        &structured["response"],
        repo,
        manifest,
        pin,
        path,
        start_line,
        end_line,
    );
    structured["response"].clone()
}

#[allow(clippy::too_many_arguments)]
fn mcp_blame_error(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: Option<u16>,
    args: Value,
    expected_status: u16,
    expected_code: &str,
    expected_requests: usize,
    label: &str,
) -> Value {
    let result = client.call_tool("openxref_file_blame", args.clone());
    let requests = proxy.take_requests();
    assert_eq!(requests.len(), expected_requests, "{label}: {requests:?}");
    let outer = &result["result"];
    assert_eq!(outer["isError"], true, "{label}: {outer}");
    assert_mcp_text_matches_structured(outer);
    assert!(
        outer["structuredContent"].get("response").is_none(),
        "{label}: {outer}"
    );
    assert_eq!(
        outer["structuredContent"]["code"], expected_code,
        "{label}: {outer}"
    );
    assert_eq!(
        outer["_meta"]["http_status"], expected_status,
        "{label}: {outer}"
    );
    if expected_requests == 1 {
        let (method, req_path, _) = parse_captured_get(&requests[0]);
        assert_eq!(method, "GET", "{label}");
        assert_eq!(req_path, "/api/v1/file/blame", "{label}");
        if expected_status == 409 && expected_code == "snapshot_mismatch" {
            assert!(
                outer["_meta"]["hint"].as_str().unwrap().contains("re-pin"),
                "{label}"
            );
        }
    }
    if let Some(port) = port {
        if expected_status != 400 || expected_requests == 1 {
            let (_, direct) = http_get(
                port,
                &blame_uri(
                    args["snapshot_id"].as_str().unwrap_or(""),
                    args["path"].as_str().unwrap_or(""),
                    args["start_line"].as_u64().unwrap_or(0) as usize,
                    args["end_line"].as_u64().unwrap_or(0) as usize,
                ),
            )
            .unwrap_or((0, Value::Null));
            if expected_requests == 1 && expected_status != 400 {
                assert_eq!(outer["structuredContent"], direct, "{label}");
            }
        }
    }
    outer["structuredContent"].clone()
}

fn mcp_blame_error_zero(client: &mut McpClient, proxy: &RecordingProxy, args: Value, label: &str) {
    let result = client.call_tool("openxref_file_blame", args);
    assert!(
        proxy.take_requests().is_empty(),
        "{label}: local invalid request must not reach backend"
    );
    let outer = &result["result"];
    assert_eq!(outer["isError"], true, "{label}: {outer}");
    assert_mcp_text_matches_structured(outer);
    assert_eq!(
        outer["structuredContent"]["code"], "bad_request",
        "{label}: {outer}"
    );
    assert_eq!(outer["structuredContent"]["retryable"], false, "{label}");
    assert_eq!(outer["_meta"]["http_status"], 400, "{label}: {outer}");
    assert!(
        outer["structuredContent"].get("response").is_none(),
        "{label}"
    );
}

#[test]
fn cli_serve_file_blame_real_git_ab_tcp_mcp_oracle_and_boundaries() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);

    let content_a =
        "line1 alpha\nline2 bravo\nline3 charlie\nline4 delta\nline5 echo\nline6 foxtrot\n";
    write(&repo, BLAME_PATH, content_a);
    write(&repo, NFC_PATH, "nfc literal path line\n");
    write(&repo, NFD_PATH, "nfd literal path line\n");
    let mut long = String::new();
    for line in 1..=220 {
        long.push_str(&format!("long line {line}\n"));
    }
    write(&repo, LONG_PATH, &long);
    let commit_a = commit_as(&repo, "Alice 作者", "alice@example.test", "generation A");
    let (gen_a, manifest_a) = build_generation(&repo, &index);

    let content_b =
        "line1 alpha\nline2 bravo B\nline3 charlie\nline4 delta B\nline5 echo\nline6 foxtrot B\n";
    write(&repo, BLAME_PATH, content_b);
    write(&repo, NFC_PATH, "nfc literal path line B\n");
    write(&repo, NFD_PATH, "nfd literal path line B\n");
    let commit_b = commit_as(&repo, "Bob 作者", "bob@example.test", "generation B");
    let (gen_b, manifest_b) = build_generation(&repo, &index);
    assert_ne!(gen_a, gen_b);
    assert_ne!(commit_a, commit_b);

    // Later unpinned C commit (same path changed) must not leak into pinned A/B.
    write(&repo, BLAME_PATH, "line1 alpha C\nline2 bravo C\nline3 charlie C\nline4 delta C\nline5 echo C\nline6 foxtrot C\n");
    let commit_c = commit_as(
        &repo,
        "Carol 作者",
        "carol@example.test",
        "generation C unpinned",
    );
    assert_ne!(commit_c, commit_b);
    let (gen_c, _manifest_c) = build_generation(&repo, &index);
    assert_eq!(
        fs::read_to_string(index.join("CURRENT")).unwrap().trim(),
        gen_c
    );

    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let _serve_a = start_server(binary, &index, &repo, port_a, &gen_a);
    let port_b = free_port();
    let _serve_b = start_server(binary, &index, &repo, port_b, &gen_b);

    // Make the live worktree dirty after all clean snapshots were built.
    let dirty_marker = "DIRTY LIVE WORKTREE MUST NOT LEAK\n";
    fs::write(repo.join(BLAME_PATH), dirty_marker).unwrap();
    write(&repo, "src/untracked_dirty_only.c", "untracked dirty\n");
    let head_before = git(&repo, &["rev-parse", "HEAD"]);
    let status_before = git(&repo, &["status", "--porcelain"]);

    let proxy_a = RecordingProxy::start(port_a);
    let proxy_b = RecordingProxy::start(port_b);
    let mut client_a = McpClient::start(binary, &proxy_a.url());
    let mut client_b = McpClient::start(binary, &proxy_b.url());
    let init_a = client_a.init();
    let _init_b = client_b.init();
    let listed = client_a.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 13);
    let tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_file_blame")
        .expect("openxref_file_blame tool");
    assert_eq!(
        tool["inputSchema"]["required"],
        json!(["snapshot_id", "path", "start_line", "end_line"])
    );
    assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    assert_eq!(tool["inputSchema"]["properties"]["path"]["maxLength"], 4096);
    assert_eq!(
        tool["inputSchema"]["properties"]["start_line"]["minimum"],
        1
    );
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    assert_eq!(tool["annotations"]["destructiveHint"], false);
    assert_eq!(tool["annotations"]["idempotentHint"], true);
    assert_eq!(tool["annotations"]["openWorldHint"], false);
    assert!(init_a["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_file_blame"));
    let desc = tool["description"].as_str().unwrap();
    for needle in [
        "GET /api/v1/file/blame",
        "max_lines=200",
        "max_output_bytes=262144",
        "timeout_ms=5000",
        "zero backend request",
        "409 snapshot_mismatch",
        "incomplete_reasons",
    ] {
        assert!(desc.contains(needle), "{needle}: {desc}");
    }

    // 1) A/B single-line and multi-line parity, multiple authors and literal paths.
    let a_single = mcp_blame_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &manifest_a,
        &repo,
        &gen_a,
        BLAME_PATH,
        2,
        2,
        "A 2..2",
    );
    let b_single = mcp_blame_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &manifest_b,
        &repo,
        &gen_b,
        BLAME_PATH,
        2,
        2,
        "B 2..2",
    );
    assert_eq!(a_single["recorded_commit"], commit_a);
    assert_eq!(b_single["recorded_commit"], commit_b);
    assert_eq!(a_single["lines"][0]["commit"], commit_a);
    assert_eq!(b_single["lines"][0]["commit"], commit_b);
    assert_eq!(a_single["lines"][0]["original_line"], 2);
    assert_eq!(b_single["lines"][0]["original_line"], 2);
    let a_multi = mcp_blame_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &manifest_a,
        &repo,
        &gen_a,
        BLAME_PATH,
        1,
        4,
        "A 1..4",
    );
    let b_multi = mcp_blame_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &manifest_b,
        &repo,
        &gen_b,
        BLAME_PATH,
        1,
        5,
        "B 1..5",
    );
    assert_eq!(a_multi["lines"].as_array().unwrap().len(), 4);
    assert_eq!(b_multi["lines"].as_array().unwrap().len(), 5);
    assert_eq!(b_multi["recorded_commit"], commit_b);
    mcp_blame_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &manifest_a,
        &repo,
        &gen_a,
        NFC_PATH,
        1,
        1,
        "NFC literal path",
    );
    mcp_blame_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &manifest_b,
        &repo,
        &gen_b,
        NFD_PATH,
        1,
        1,
        "NFD literal path",
    );

    // 2) Exact 200-line boundary valid; 201 local zero backend.
    let long_page = mcp_blame_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &manifest_a,
        &repo,
        &gen_a,
        LONG_PATH,
        1,
        200,
        "200-line boundary",
    );
    assert_eq!(long_page["lines"].as_array().unwrap().len(), 200);
    assert_eq!(long_page["complete"], true);
    mcp_blame_error_zero(
        &mut client_b,
        &proxy_b,
        json!({"snapshot_id": gen_b, "path": LONG_PATH, "start_line": 1, "end_line": 201}),
        "201-line range",
    );
    mcp_blame_error_zero(
        &mut client_a,
        &proxy_a,
        json!({"snapshot_id": "wrong-pin", "path": LONG_PATH, "start_line": 1, "end_line": 201}),
        "wrong pin + 201-line range",
    );

    // 3) Literal path 4096/4097 bytes (ASCII and UTF-8), zero-request local errors.
    let path_4096 = format!("{}c", "a".repeat(4095));
    let path_4096_utf8 = "\u{00e9}".repeat(2048);
    let path_4097 = format!("{}c", "a".repeat(4096));
    let path_4097_utf8 = format!("{}x", "\u{00e9}".repeat(2048));
    assert_eq!(path_4096.len(), 4096);
    assert_eq!(path_4096_utf8.len(), 4096);
    for path in [path_4096.as_str(), path_4096_utf8.as_str()] {
        let result = client_a.call_tool(
            "openxref_file_blame",
            json!({"snapshot_id": gen_a, "path": path, "start_line": 1, "end_line": 1}),
        );
        let requests = proxy_a.take_requests();
        assert_eq!(requests.len(), 1, "{path}");
        let outer = &result["result"];
        assert_eq!(outer["isError"], true, "{path}: {outer}");
        assert_eq!(
            outer["structuredContent"]["code"], "not_found",
            "{path}: {outer}"
        );
        assert_eq!(outer["_meta"]["http_status"], 404, "{path}");
    }
    for path in [path_4097.as_str(), path_4097_utf8.as_str()] {
        mcp_blame_error_zero(
            &mut client_a,
            &proxy_a,
            json!({"snapshot_id": gen_a, "path": path, "start_line": 1, "end_line": 1}),
            "4097-byte path",
        );
    }

    // 4) Structural and boundary-invalid arguments: local typed 400, zero backend,
    // including wrong-pin combinations.
    let base = |path: &str, start: Value, end: Value, extra: Option<(&str, Value)>| {
        let mut value = json!({
            "snapshot_id": gen_a,
            "path": path,
            "start_line": start,
            "end_line": end,
        });
        if let Some((key, extra_value)) = extra {
            value[key] = extra_value;
        }
        value
    };
    let invalid_cases = vec![
        (
            "missing snapshot_id",
            json!({"path": BLAME_PATH, "start_line": 1, "end_line": 1}),
        ),
        (
            "empty snapshot_id",
            json!({"snapshot_id": "", "path": BLAME_PATH, "start_line": 1, "end_line": 1}),
        ),
        (
            "blank snapshot_id",
            json!({"snapshot_id": "   ", "path": BLAME_PATH, "start_line": 1, "end_line": 1}),
        ),
        (
            "null snapshot_id",
            json!({"snapshot_id": null, "path": BLAME_PATH, "start_line": 1, "end_line": 1}),
        ),
        (
            "numeric snapshot_id",
            json!({"snapshot_id": 12, "path": BLAME_PATH, "start_line": 1, "end_line": 1}),
        ),
        (
            "missing path",
            json!({"snapshot_id": gen_a, "start_line": 1, "end_line": 1}),
        ),
        ("null path", base("", json!(1), json!(1), None)),
        (
            "number path",
            json!({"snapshot_id": gen_a, "path": 7, "start_line": 1, "end_line": 1}),
        ),
        ("empty path", base("", json!(1), json!(1), None)),
        (
            "NUL path",
            base("src/a\u{0000}b.c", json!(1), json!(1), None),
        ),
        ("control path", base("src/a\tb.c", json!(1), json!(1), None)),
        ("backslash path", base("src\\a.c", json!(1), json!(1), None)),
        ("absolute path", base("/src/a.c", json!(1), json!(1), None)),
        ("dotdot path", base("src/../a.c", json!(1), json!(1), None)),
        ("dot path", base("src/./a.c", json!(1), json!(1), None)),
        (
            "empty component path",
            base("src//a.c", json!(1), json!(1), None),
        ),
        (
            "trailing slash path",
            base("src/a/", json!(1), json!(1), None),
        ),
        (
            "missing start_line",
            json!({"snapshot_id": gen_a, "path": BLAME_PATH, "end_line": 1}),
        ),
        (
            "missing end_line",
            json!({"snapshot_id": gen_a, "path": BLAME_PATH, "start_line": 1}),
        ),
        (
            "null start_line",
            base(BLAME_PATH, Value::Null, json!(1), None),
        ),
        (
            "null end_line",
            base(BLAME_PATH, json!(1), Value::Null, None),
        ),
        (
            "bool start_line",
            base(BLAME_PATH, json!(true), json!(1), None),
        ),
        (
            "float start_line",
            base(BLAME_PATH, json!(1.5), json!(2), None),
        ),
        (
            "float end_line",
            base(BLAME_PATH, json!(1), json!(2.0), None),
        ),
        (
            "string start_line",
            base(BLAME_PATH, json!("1"), json!(1), None),
        ),
        (
            "negative start_line",
            base(BLAME_PATH, json!(-1), json!(1), None),
        ),
        (
            "negative end_line",
            base(BLAME_PATH, json!(1), json!(-1), None),
        ),
        (
            "zero start_line",
            base(BLAME_PATH, json!(0), json!(1), None),
        ),
        ("zero end_line", base(BLAME_PATH, json!(1), json!(0), None)),
        ("start > end", base(BLAME_PATH, json!(3), json!(2), None)),
        (
            "unknown repo",
            base(
                BLAME_PATH,
                json!(1),
                json!(1),
                Some(("repo", json!("other"))),
            ),
        ),
        (
            "unknown root",
            base(
                BLAME_PATH,
                json!(1),
                json!(1),
                Some(("root", json!("/tmp"))),
            ),
        ),
        (
            "unknown commit",
            base(
                BLAME_PATH,
                json!(1),
                json!(1),
                Some(("commit", json!("HEAD"))),
            ),
        ),
        (
            "unknown revision",
            base(
                BLAME_PATH,
                json!(1),
                json!(1),
                Some(("revision", json!("main"))),
            ),
        ),
        (
            "unknown max_lines",
            base(
                BLAME_PATH,
                json!(1),
                json!(1),
                Some(("max_lines", json!(1))),
            ),
        ),
        (
            "unknown max_output_bytes",
            base(
                BLAME_PATH,
                json!(1),
                json!(1),
                Some(("max_output_bytes", json!(1))),
            ),
        ),
        (
            "unknown timeout_ms",
            base(
                BLAME_PATH,
                json!(1),
                json!(1),
                Some(("timeout_ms", json!(1))),
            ),
        ),
        (
            "unknown budget",
            base(BLAME_PATH, json!(1), json!(1), Some(("budget", json!(1)))),
        ),
        (
            "wrong pin + bad path",
            json!({"snapshot_id": "wrong-pin", "path": "../escape.c", "start_line": 1, "end_line": 1}),
        ),
        (
            "wrong pin + bad range",
            json!({"snapshot_id": "wrong-pin", "path": BLAME_PATH, "start_line": 2, "end_line": 1}),
        ),
        (
            "wrong pin + float line",
            json!({"snapshot_id": "wrong-pin", "path": BLAME_PATH, "start_line": 1.0, "end_line": 1}),
        ),
        (
            "wrong pin + 4097 path",
            json!({"snapshot_id": "wrong-pin", "path": path_4097, "start_line": 1, "end_line": 1}),
        ),
    ];
    for (label, args) in invalid_cases {
        mcp_blame_error_zero(&mut client_a, &proxy_a, args, label);
    }

    // 5) Valid wrong pin retains backend pin-priority 409 with re-pin hint;
    // non-tracked path is 404; normal requests recover after invalid ones.
    mcp_blame_error(
        &mut client_a,
        &proxy_a,
        Some(port_a),
        json!({"snapshot_id": "wrong-pin", "path": BLAME_PATH, "start_line": 1, "end_line": 1}),
        409,
        "snapshot_mismatch",
        1,
        "valid wrong pin",
    );
    mcp_blame_error(
        &mut client_a,
        &proxy_a,
        Some(port_a),
        json!({"snapshot_id": gen_a, "path": "src/no_such_file.c", "start_line": 1, "end_line": 1}),
        404,
        "not_found",
        1,
        "valid missing path",
    );
    let recovered = mcp_blame_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &manifest_a,
        &repo,
        &gen_a,
        BLAME_PATH,
        2,
        2,
        "recovery after errors",
    );
    assert_eq!(recovered["lines"][0]["commit"], commit_a);

    // 6) Dirty live worktree and unpinned C do not change pinned A/B or write resources.
    let dirty_a = mcp_blame_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &manifest_a,
        &repo,
        &gen_a,
        BLAME_PATH,
        1,
        4,
        "A after dirty",
    );
    assert_eq!(dirty_a["lines"], a_multi["lines"]);
    let dirty_b = mcp_blame_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &manifest_b,
        &repo,
        &gen_b,
        BLAME_PATH,
        1,
        5,
        "B after dirty",
    );
    assert_eq!(dirty_b["lines"], b_multi["lines"]);
    assert!(!serde_json::to_string(&dirty_a)
        .unwrap()
        .contains("DIRTY LIVE WORKTREE"));
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head_before);
    assert_eq!(git(&repo, &["status", "--porcelain"]), status_before);
    assert_eq!(
        fs::read_to_string(repo.join(BLAME_PATH)).unwrap(),
        dirty_marker
    );

    let _ = client_a.finish();
    let _ = client_b.finish();
    assert!(proxy_a.take_requests().is_empty());
    assert!(proxy_b.take_requests().is_empty());
}

#[test]
fn mcp_stdio_file_blame_real_dirty_non_git_shallow_missing_and_output_cap() {
    let binary = env!("CARGO_BIN_EXE_xref");

    let call_and_compare =
        |client: &mut McpClient, port: u16, args: Value, expected_status: u16| {
            let result = client.call_tool("openxref_file_blame", args.clone());
            let outer = &result["result"];
            assert_mcp_text_matches_structured(outer);
            let (status, direct) = http_get(
                port,
                &blame_uri(
                    args["snapshot_id"].as_str().unwrap(),
                    args["path"].as_str().unwrap(),
                    args["start_line"].as_u64().unwrap() as usize,
                    args["end_line"].as_u64().unwrap() as usize,
                ),
            )
            .unwrap();
            assert_eq!(status, expected_status, "{direct}");
            if expected_status == 200 {
                assert_eq!(outer["isError"], false, "{outer}");
                assert_eq!(outer["structuredContent"]["response"], direct, "{outer}");
            } else {
                assert_eq!(outer["isError"], true, "{outer}");
                assert_eq!(outer["structuredContent"], direct, "{outer}");
                assert_eq!(outer["_meta"]["http_status"], expected_status, "{outer}");
            }
            outer["structuredContent"]["response"].clone()
        };

    // Dirty snapshot: typed 409 snapshot_revision_unavailable (never empty 200).
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("dirty-repo");
        let index = tmp.path().join("dirty-index");
        init_repo(&repo);
        write(&repo, "src/p.c", "one\ntwo\nthree\n");
        let _ = commit_as(&repo, "Dirty Base", "dirty@example.test", "base");
        write(&repo, "src/p.c", "dirty worktree bytes\n");
        let (generation, manifest) = build_generation(&repo, &index);
        assert_eq!(manifest["source_revision"]["status"], "dirty");
        let port = free_port();
        let _server = start_server(binary, &index, &repo, port, &generation);
        let mut client = McpClient::start(binary, &format!("http://127.0.0.1:{port}"));
        let _ = client.init();
        let args =
            json!({"snapshot_id": generation, "path": "src/p.c", "start_line": 1, "end_line": 1});
        let result = client.call_tool("openxref_file_blame", args.clone());
        let outer = &result["result"];
        assert_eq!(outer["isError"], true);
        assert_eq!(
            outer["structuredContent"]["code"],
            "snapshot_revision_unavailable"
        );
        assert_eq!(outer["_meta"]["http_status"], 409);
        assert_eq!(
            outer["structuredContent"],
            http_get(port, &blame_uri(&generation, "src/p.c", 1, 1))
                .unwrap()
                .1
        );
        let _ = client.finish();
    }

    // Non-Git directory snapshot: typed 409 snapshot_revision_unavailable.
    {
        let tmp = tempfile::tempdir().unwrap();
        let plain = tmp.path().join("plain");
        let index = tmp.path().join("plain-index");
        write(&plain, "src/p.c", "one\ntwo\n");
        let (generation, manifest) = build_generation(&plain, &index);
        assert_eq!(manifest["source_revision"]["kind"], "directory");
        let port = free_port();
        let _server = start_server(binary, &index, &plain, port, &generation);
        let mut client = McpClient::start(binary, &format!("http://127.0.0.1:{port}"));
        let _ = client.init();
        let args =
            json!({"snapshot_id": generation, "path": "src/p.c", "start_line": 1, "end_line": 1});
        let result = client.call_tool("openxref_file_blame", args.clone());
        let outer = &result["result"];
        assert_eq!(outer["isError"], true);
        assert_eq!(
            outer["structuredContent"]["code"],
            "snapshot_revision_unavailable"
        );
        assert_eq!(
            outer["structuredContent"],
            http_get(port, &blame_uri(&generation, "src/p.c", 1, 1))
                .unwrap()
                .1
        );
        let _ = client.finish();
    }

    // Missing tree object at recorded commit: typed 409 history_object_missing.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("missing-repo");
        let index = tmp.path().join("missing-index");
        init_repo(&repo);
        write(&repo, "src/tree.c", "one\ntwo\n");
        let commit = commit_as(&repo, "Missing", "missing@example.test", "base");
        let (generation, _) = build_generation(&repo, &index);
        let tree_oid = git(&repo, &["rev-parse", &format!("{commit}^{{tree}}")]);
        let tree_object = repo
            .join(".git")
            .join("objects")
            .join(&tree_oid[..2])
            .join(&tree_oid[2..]);
        assert!(tree_object.is_file());
        fs::remove_file(&tree_object).unwrap();
        let port = free_port();
        let _server = start_server(binary, &index, &repo, port, &generation);
        let mut client = McpClient::start(binary, &format!("http://127.0.0.1:{port}"));
        let _ = client.init();
        let args = json!({"snapshot_id": generation, "path": "src/tree.c", "start_line": 1, "end_line": 1});
        let result = client.call_tool("openxref_file_blame", args.clone());
        let outer = &result["result"];
        assert_eq!(outer["isError"], true);
        assert_eq!(outer["structuredContent"]["code"], "history_object_missing");
        assert_eq!(outer["_meta"]["http_status"], 409);
        assert_eq!(
            outer["structuredContent"],
            http_get(port, &blame_uri(&generation, "src/tree.c", 1, 1))
                .unwrap()
                .1
        );
        let _ = client.finish();
    }

    // Shallow repository: real 200 partial with shallow=true, complete=false,
    // truncated=false, incomplete_reasons=["shallow_repository"] and non-empty lines.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("shallow-repo");
        let index = tmp.path().join("shallow-index");
        init_repo(&repo);
        write(&repo, "src/p.c", "one\ntwo\nthree\n");
        let _ = commit_as(&repo, "Shallow A", "a@example.test", "A");
        write(&repo, "src/p.c", "one\ntwo B\nthree\n");
        let _ = commit_as(&repo, "Shallow B", "b@example.test", "B");
        write(&repo, "src/q.c", "other\n");
        let c3 = commit_as(&repo, "Shallow C", "c@example.test", "C");
        fs::write(repo.join(".git").join("shallow"), format!("{c3}\n")).unwrap();
        assert_eq!(
            git(&repo, &["rev-parse", "--is-shallow-repository"]),
            "true"
        );
        let (generation, _) = build_generation(&repo, &index);
        let port = free_port();
        let _server = start_server(binary, &index, &repo, port, &generation);
        let mut client = McpClient::start(binary, &format!("http://127.0.0.1:{port}"));
        let _ = client.init();
        let args =
            json!({"snapshot_id": generation, "path": "src/p.c", "start_line": 1, "end_line": 3});
        let outer = call_and_compare(&mut client, port, args, 200);
        let response = &outer;
        assert_eq!(response["shallow"], true);
        assert_eq!(response["complete"], false);
        assert_eq!(response["truncated"], false);
        assert_eq!(
            response["incomplete_reasons"],
            json!(["shallow_repository"])
        );
        assert!(!response["lines"].as_array().unwrap().is_empty());
        let _ = client.finish();
    }

    // Fixed 256 KiB output byte cap: real 200 partial with complete=false,
    // truncated=true, incomplete_reasons=["output_byte_limit_reached"], prefix only.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("big-repo");
        let index = tmp.path().join("big-index");
        init_repo(&repo);
        let long = "x".repeat(3_000);
        let mut content = String::new();
        for line in 1..=150 {
            content.push_str(&format!("line_{line:03}_{long}\n"));
        }
        write(&repo, "src/big.txt", &content);
        let _ = commit_as(&repo, "Big", "big@example.test", "big");
        let (generation, _) = build_generation(&repo, &index);
        let port = free_port();
        let _server = start_server(binary, &index, &repo, port, &generation);
        let mut client = McpClient::start(binary, &format!("http://127.0.0.1:{port}"));
        let _ = client.init();
        let args = json!({"snapshot_id": generation, "path": "src/big.txt", "start_line": 1, "end_line": 150});
        let outer = call_and_compare(&mut client, port, args, 200);
        assert_eq!(outer["complete"], false);
        assert_eq!(outer["truncated"], true);
        assert_eq!(outer["shallow"], false);
        assert_eq!(
            outer["incomplete_reasons"],
            json!(["output_byte_limit_reached"])
        );
        let lines = outer["lines"].as_array().unwrap();
        assert!(!lines.is_empty() && lines.len() < 150);
        for (index, line) in lines.iter().enumerate() {
            assert_eq!(line["line_number"], (index + 1) as u64);
        }
        assert!(outer.get("next_cursor").is_none());
        assert!(outer.get("next_offset").is_none());
        assert!(outer.get("cursor").is_none());
        let _ = client.finish();
    }
}

// ---------------------------------------------------------------------------
// Controlled mock backend test: explicitly NOT a real Git fixture. Used only to
// exercise typed 401/404/409/500 passthrough and empty-partial preservation.
// ---------------------------------------------------------------------------

struct MockBackend {
    port: u16,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockBackend {
    fn start() -> Self {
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
                        let line = String::from_utf8_lossy(&raw[..header_end])
                            .lines()
                            .next()
                            .unwrap_or("")
                            .to_string();
                        thread_requests.lock().unwrap().push(line.clone());
                        let (_, _, pairs) = parse_captured_get(&line);
                        let pin = query_value(&pairs, "snapshot_id").unwrap_or("");
                        let path = query_value(&pairs, "path").unwrap_or("");
                        let start_line = query_value(&pairs, "start_line").unwrap_or("1");
                        let end_line = query_value(&pairs, "end_line").unwrap_or("1");
                        let (status, reason, body) = match path {
                            "auth.c" => (
                                401,
                                "Unauthorized",
                                json!({"error": "authentication required", "code": "unauthorized", "retryable": false}),
                            ),
                            "missing.c" => (
                                404,
                                "Not Found",
                                json!({"error": "path unavailable", "code": "not_found", "retryable": false}),
                            ),
                            "unavail.c" => (
                                409,
                                "Conflict",
                                json!({"error": "snapshot revision unavailable", "code": "snapshot_revision_unavailable", "retryable": false}),
                            ),
                            "boom.c" => (
                                500,
                                "Internal Server Error",
                                json!({"error": "internal error", "code": "internal", "retryable": false}),
                            ),
                            "mismatch.c" => (
                                200,
                                "OK",
                                json!({
                                    "snapshot_id": "other-pin",
                                    "recorded_commit": "a".repeat(40),
                                    "path": path,
                                    "start_line": 1,
                                    "end_line": 1,
                                    "max_lines": 200,
                                    "max_output_bytes": 262144,
                                    "timeout_ms": 5000,
                                    "lines": [],
                                    "output_bytes": 0,
                                    "complete": true,
                                    "truncated": false,
                                    "shallow": false,
                                    "moves_copies_followed": false,
                                    "attribution_note": "mock",
                                    "incomplete_reasons": []
                                }),
                            ),
                            "partial.c" => (
                                200,
                                "OK",
                                json!({
                                    "snapshot_id": pin,
                                    "recorded_commit": "b".repeat(40),
                                    "path": path,
                                    "start_line": 1,
                                    "end_line": 1,
                                    "max_lines": 200,
                                    "max_output_bytes": 262144,
                                    "timeout_ms": 5000,
                                    "lines": [],
                                    "output_bytes": 0,
                                    "complete": false,
                                    "truncated": false,
                                    "shallow": true,
                                    "moves_copies_followed": false,
                                    "attribution_note": "shallow repository",
                                    "incomplete_reasons": ["shallow_repository"]
                                }),
                            ),
                            _ => (
                                200,
                                "OK",
                                json!({
                                    "snapshot_id": pin,
                                    "recorded_commit": "c".repeat(40),
                                    "path": path,
                                    "start_line": start_line.parse::<u64>().unwrap(),
                                    "end_line": end_line.parse::<u64>().unwrap(),
                                    "max_lines": 200,
                                    "max_output_bytes": 262144,
                                    "timeout_ms": 5000,
                                    "lines": [{
                                        "line_number": start_line.parse::<u64>().unwrap(),
                                        "commit": "d".repeat(40),
                                        "source_path": path,
                                        "original_line": start_line.parse::<u64>().unwrap()
                                    }],
                                    "output_bytes": 123,
                                    "complete": true,
                                    "truncated": false,
                                    "shallow": false,
                                    "moves_copies_followed": false,
                                    "attribution_note": "mock controlled backend",
                                    "incomplete_reasons": []
                                }),
                            ),
                        };
                        let body_bytes = serde_json::to_vec(&body).unwrap();
                        let response = format!(
                            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body_bytes.len()
                        );
                        let _ = stream.write_all(response.as_bytes());
                        let _ = stream.write_all(&body_bytes);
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

    fn take_requests(&self) -> Vec<String> {
        std::mem::take(&mut *self.requests.lock().unwrap())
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

#[test]
fn mcp_stdio_file_blame_controlled_mock_backend_401_404_409_500_and_empty_partial() {
    let binary = env!("CARGO_BIN_EXE_xref");
    let mock = MockBackend::start();
    let mut client = McpClient::start(binary, &mock.url());
    let _ = client.init();
    let args = |path: &str, start: Value, end: Value| {
        json!({
            "snapshot_id": "mock-pin",
            "path": path,
            "start_line": start,
            "end_line": end,
        })
    };

    for (path, status, code) in [
        ("auth.c", 401, "unauthorized"),
        ("missing.c", 404, "not_found"),
        ("unavail.c", 409, "snapshot_revision_unavailable"),
        ("boom.c", 500, "internal"),
    ] {
        let result = client.call_tool("openxref_file_blame", args(path, json!(1), json!(1)));
        assert_eq!(mock.take_requests().len(), 1, "{path}");
        let outer = &result["result"];
        assert_eq!(outer["isError"], true, "{path}: {outer}");
        assert_mcp_text_matches_structured(outer);
        assert_eq!(outer["structuredContent"]["code"], code, "{path}");
        assert_eq!(outer["_meta"]["http_status"], status, "{path}");
        assert!(outer["structuredContent"].get("response").is_none());
    }

    let partial = client.call_tool("openxref_file_blame", args("partial.c", json!(1), json!(1)));
    assert_eq!(mock.take_requests().len(), 1);
    let outer = &partial["result"];
    assert_eq!(outer["isError"], false, "{partial}");
    assert_mcp_text_matches_structured(outer);
    let response = &outer["structuredContent"]["response"];
    assert_eq!(response["complete"], false);
    assert_eq!(response["truncated"], false);
    assert_eq!(response["shallow"], true);
    assert_eq!(
        response["incomplete_reasons"],
        json!(["shallow_repository"])
    );
    assert!(response["lines"].as_array().unwrap().is_empty());
    assert_eq!(response["lines"], json!([]));

    let mismatch = client.call_tool(
        "openxref_file_blame",
        args("mismatch.c", json!(1), json!(1)),
    );
    assert_eq!(mock.take_requests().len(), 1);
    let outer = &mismatch["result"];
    assert_eq!(outer["isError"], true, "{mismatch}");
    assert_eq!(outer["structuredContent"]["code"], "snapshot_mismatch");
    assert_eq!(outer["_meta"]["http_status"], 409);
    assert!(outer["_meta"]["hint"].as_str().unwrap().contains("re-pin"));
    assert!(outer["structuredContent"].get("response").is_none());

    let ok = client.call_tool("openxref_file_blame", args("slice.c", json!(2), json!(2)));
    assert_eq!(mock.take_requests().len(), 1);
    let outer = &ok["result"];
    assert_eq!(outer["isError"], false);
    assert_mcp_text_matches_structured(outer);
    assert_eq!(
        outer["structuredContent"]["response"]["lines"][0]["commit"],
        "d".repeat(40)
    );

    // Local invalid calls must not issue any mock HTTP request, and a valid
    // request afterwards must recover.
    let invalid = client.call_tool(
        "openxref_file_blame",
        json!({"snapshot_id": "mock-pin", "path": "slice.c", "start_line": 1, "end_line": 201}),
    );
    assert!(mock.take_requests().is_empty());
    assert_eq!(
        invalid["result"]["structuredContent"]["code"],
        "bad_request"
    );
    let recovered = client.call_tool("openxref_file_blame", args("slice.c", json!(2), json!(2)));
    assert_eq!(mock.take_requests().len(), 1);
    assert_eq!(recovered["result"]["isError"], false);
    let _ = client.finish();
    assert!(mock.take_requests().is_empty());
}
