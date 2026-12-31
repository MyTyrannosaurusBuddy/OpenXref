//! Real `xref serve --mount-history-root` + raw MCP stdio and mock-backend tests
//! for `openxref_mount_file_history` (#301), a thin read-only adapter over
//! `GET /api/v1/file/mount-history` (#262/#266).

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};
use xref_index::pipeline::{build_index, IndexOptions};

const MOUNT_HISTORY_ROUTE: &str = "/api/v1/file/mount-history";

const MOUNT_ONE: &str = "mount-one";
const MOUNT_TWO: &str = "mount-two";
const MOUNT_SHALLOW: &str = "mount-shallow";
const MOUNT_MISSING: &str = "mount-missing";
const MOUNT_UNMAPPED: &str = "mount-unmapped";
const MOUNT_SAME_A: &str = "mount-same-a";
const MOUNT_SAME_B: &str = "mount-same-b";
const SAME_PATH: &str = "src/same.c";
const SPECIAL_PATH: &str = "src/中文 空格+a+%2B.c";
const NFC_PATH: &str = "src/nfc/caf\u{00e9}+%[1].txt";
const NFD_PATH: &str = "src/nfd/cafe\u{0301}+%[1].txt";
const RENAME_OLD: &str = "src/old name.c";
const RENAME_NEW: &str = "src/new name.c";
const README_ONLY_PATH: &str = "src/readme-only.c";
const LOOSE_PATH: &str = "loose.c";
const VENDOR_PATH: &str = "vendor/non-git/src/vendor.c";
const MOUNT_HISTORY_RENAME_BOUNDARY_NOTE: &str = "file history is for this literal repo-relative path only; renames are not followed, so earlier commits may exist under a different path";

static SERVER_TEST_LOCK: Mutex<()> = Mutex::new(());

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
        .env("GIT_LITERAL_PATHSPECS", "1")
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

fn init_repo(root: &Path, name: &str, email: &str) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", email]);
    git(root, &["config", "user.name", name]);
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

fn build_generation(root: &Path, index: &Path) -> (String, Value) {
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    let generation = current_generation(index);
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
    (generation, manifest)
}

fn mount_commit(manifest: &Value, mount: &str) -> String {
    manifest["workspace_repositories"]["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["mount"] == mount)
        .unwrap()["source_revision"]["commit"]
        .as_str()
        .unwrap()
        .to_string()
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

fn raw_http(port: u16, method: &str, path: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).unwrap();
    stream.flush().unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let header_end = find_subsequence(&raw, b"\r\n\r\n").expect("HTTP headers");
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

fn get_json(port: u16, path: &str) -> (u16, Vec<(String, String)>, Value) {
    let (status, headers, body) = raw_http(port, "GET", path);
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body)
            .unwrap_or_else(|e| panic!("invalid JSON ({e}): {}", String::from_utf8_lossy(&body)))
    };
    (status, headers, value)
}

fn mcp_percent_encode(raw: &str) -> String {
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

fn history_mcp_path(
    snapshot_id: &str,
    path: &str,
    limit: Option<u64>,
    max_commits_scanned: Option<u64>,
    max_output_bytes: Option<u64>,
) -> String {
    let mut target = format!(
        "{MOUNT_HISTORY_ROUTE}?snapshot_id={}&path={}",
        mcp_percent_encode(snapshot_id),
        mcp_percent_encode(path)
    );
    if let Some(limit) = limit {
        target.push_str(&format!("&limit={limit}"));
    }
    if let Some(scan) = max_commits_scanned {
        target.push_str(&format!("&max_commits_scanned={scan}"));
    }
    if let Some(output) = max_output_bytes {
        target.push_str(&format!("&max_output_bytes={output}"));
    }
    target
}

fn mcp_mount_history_args(
    snapshot_id: &str,
    path: &str,
    limit: Option<u64>,
    max_commits_scanned: Option<u64>,
    max_output_bytes: Option<u64>,
) -> Value {
    let mut args = json!({"snapshot_id": snapshot_id, "path": path});
    if let Some(limit) = limit {
        args["limit"] = json!(limit);
    }
    if let Some(scan) = max_commits_scanned {
        args["max_commits_scanned"] = json!(scan);
    }
    if let Some(output) = max_output_bytes {
        args["max_output_bytes"] = json!(output);
    }
    args
}

fn free_port() -> u16 {
    let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let listener = std::net::TcpListener::bind(addr).unwrap();
    listener.local_addr().unwrap().port()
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

fn start_server(binary: &str, args: &[String], port: u16, trace: Option<&Path>) -> (Server, u16) {
    let mut command = Command::new(binary);
    command
        .args(args)
        .args(["--bind", "127.0.0.1", "-p", &port.to_string()]);
    if let Some(trace) = trace {
        command.env("GIT_TRACE", trace);
    }
    let child = command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn xref serve");
    let mut server = Server(Some(child));
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(Some(status)) = server.0.as_mut().unwrap().try_wait() {
            panic!("xref serve exited early: {status}");
        }
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            let (status, _headers, body) = get_json(port, "/api/v1/health");
            if status == 200 && body["ready"] == true {
                return (server, port);
            }
        }
        assert!(
            Instant::now() < deadline,
            "xref serve did not become healthy on 127.0.0.1:{port}"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn tree_fingerprint(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => panic!("read_dir {}: {error}", dir.display()),
        };
        for entry in entries {
            let entry = entry.unwrap();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name == ".reader-leases" || name.ends_with("-wal") || name.ends_with("-shm") {
                continue;
            }
            let path = entry.path();
            let file_type = entry.file_type().unwrap();
            assert!(!file_type.is_symlink(), "unexpected symlink: {path:?}");
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if file_type.is_dir() {
                out.insert(format!("{rel}/"), "dir".to_string());
                walk(root, &path, out);
            } else {
                let bytes = fs::read(&path).unwrap();
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                bytes.hash(&mut hasher);
                out.insert(rel, format!("{:016x}:{}", hasher.finish(), bytes.len()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn collect_strings<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::String(text) => out.push(text),
        Value::Array(items) => {
            for item in items {
                collect_strings(item, out);
            }
        }
        Value::Object(map) => {
            for item in map.values() {
                collect_strings(item, out);
            }
        }
        _ => {}
    }
}

fn assert_no_path_or_stderr_leak(value: &Value, forbidden: &[PathBuf]) {
    let mut strings = Vec::new();
    collect_strings(value, &mut strings);
    for path in forbidden {
        let mut variants = Vec::new();
        let display = path.to_string_lossy().to_string();
        variants.push(display.clone());
        variants.push(display.replace('\\', "/"));
        variants.push(display.replace('/', "\\"));
        if let Ok(canon) = fs::canonicalize(path) {
            let canon_display = canon.to_string_lossy().to_string();
            variants.push(canon_display.clone());
            variants.push(canon_display.replace('\\', "/"));
            variants.push(canon_display.replace('/', "\\"));
        }
        for variant in variants {
            if variant.is_empty() {
                continue;
            }
            for text in &strings {
                assert!(
                    !text.contains(&variant),
                    "response leaked local path {variant:?} in {text:?}"
                );
            }
        }
    }
    for text in &strings {
        let lower = text.to_ascii_lowercase();
        for forbidden_fragment in [
            "fatal:",
            "not a git repository",
            "usage: git",
            "no such file or directory",
        ] {
            assert!(
                !lower.contains(forbidden_fragment),
                "response leaked git stderr fragment {forbidden_fragment:?} in {text:?}"
            );
        }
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
                        thread_requests.lock().unwrap().push(request_line);
                        let mut upstream = TcpStream::connect(("127.0.0.1", target_port)).unwrap();
                        upstream
                            .set_read_timeout(Some(Duration::from_secs(120)))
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
#[allow(dead_code)]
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

    fn clear_requests(&self) {
        self.requests.lock().unwrap().clear();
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

fn mock_json(status: u16, reason: &str, body: &Value) -> Vec<u8> {
    let bytes = serde_json::to_vec(body).unwrap();
    let mut response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    )
    .into_bytes();
    response.extend_from_slice(&bytes);
    response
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
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let stderr = child.stderr.take().expect("stderr");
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

    fn request_raw_call_arguments(&mut self, name: &str, raw_arguments: &str) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let message = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"tools/call\",\"params\":{{\"name\":\"{name}\",\"arguments\":{raw_arguments}}}}}"
        );
        self.expected_responses += 1;
        let stdin = self.stdin.as_mut().expect("stdin");
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
        let line = self
            .rx
            .recv_timeout(Duration::from_secs(120))
            .expect("MCP timeout");
        self.seen.push(line.clone());
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["jsonrpc"], "2.0");
        assert_eq!(value["id"], id);
        value
    }

    fn send_message(&mut self, message: &Value) -> Value {
        let id = message["id"].clone();
        self.expected_responses += 1;
        let stdin = self.stdin.as_mut().expect("stdin");
        writeln!(stdin, "{}", serde_json::to_string(message).unwrap()).unwrap();
        stdin.flush().unwrap();
        let line = self
            .rx
            .recv_timeout(Duration::from_secs(120))
            .expect("MCP timeout");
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
        let stdin = self.stdin.as_mut().expect("stdin");
        writeln!(stdin, "{}", serde_json::to_string(&message).unwrap()).unwrap();
        stdin.flush().unwrap();
    }

    fn init(&mut self) -> Value {
        let init = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "mcp-mount-history-test", "version": "1.0"}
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

fn assert_text_matches_structured(result: &Value) {
    let text = result["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        text,
        serde_json::to_string(&result["structuredContent"]).unwrap()
    );
}

fn assert_success(result: &Value) -> &Value {
    assert_eq!(result["result"]["isError"], false, "{result}");
    assert_text_matches_structured(&result["result"]);
    &result["result"]["structuredContent"]
}

fn mcp_mount_history_valid_sample(
    snapshot_id: &str,
    mount: &str,
    workspace_path: &str,
    repo_relative_path: &str,
    limit: u64,
    max_commits_scanned: u64,
    max_output_bytes: u64,
) -> Value {
    let entry = OracleEntry {
        commit: "1".repeat(40),
        parents: vec!["2".repeat(40)],
        author_name: "Fictional Author".to_string(),
        author_email: "author@example.test".to_string(),
        author_time: -5,
        committer_time: 1_700_000_000,
        subject: "fictional subject 中文".to_string(),
    };
    let entries = vec![entry];
    let output_bytes = formatted_entry_bytes(&entries);
    json!({
        "snapshot_id": snapshot_id,
        "mount": mount,
        "project_name": "shared/project",
        "recorded_commit": "1".repeat(40),
        "workspace_path": workspace_path,
        "repo_relative_path": repo_relative_path,
        "limit": limit,
        "max_commits_scanned": max_commits_scanned,
        "max_output_bytes": max_output_bytes,
        "entries": serde_json::to_value(&entries).unwrap(),
        "commits_scanned": 1,
        "output_bytes": output_bytes,
        "complete": true,
        "truncated": false,
        "shallow": false,
        "renames_followed": false,
        "rename_boundary_note": MOUNT_HISTORY_RENAME_BOUNDARY_NOTE,
        "incomplete_reasons": [],
    })
}

#[test]
fn mcp_mount_file_history_local_validation_raw_encoding_and_typed_errors() {
    let binary = env!("CARGO_BIN_EXE_xref");
    let special_workspace = format!("{MOUNT_ONE}/{SPECIAL_PATH}");
    let response = mcp_mount_history_valid_sample(
        "gen-b",
        MOUNT_ONE,
        &special_workspace,
        SPECIAL_PATH,
        20,
        256,
        262_144,
    );
    let respond = response.clone();
    let mock = MockBackend::start(move |_request| mock_json(200, "OK", &respond));
    let mut client = McpClient::start(binary, &mock.url());
    client.init();
    mock.clear_requests();

    let valid_args = json!({
        "snapshot_id": "gen-b",
        "path": special_workspace,
    });
    let long_path = format!("{MOUNT_ONE}/{}", "a".repeat(4090));
    let mut invalid_cases = vec![
        json!({}),
        json!({"path": special_workspace}),
        json!({"snapshot_id": "gen-b"}),
        json!({"snapshot_id": null, "path": special_workspace}),
        json!({"snapshot_id": 1, "path": special_workspace}),
        json!({"snapshot_id": true, "path": special_workspace}),
        json!({"snapshot_id": "", "path": special_workspace}),
        json!({"snapshot_id": "   ", "path": special_workspace}),
        json!({"snapshot_id": " \t\n ", "path": special_workspace}),
        json!({"snapshot_id": "gen-b", "path": null}),
        json!({"snapshot_id": "gen-b", "path": 7}),
        json!({"snapshot_id": "gen-b", "path": ""}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "limit": null}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "limit": 1.0}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "limit": "1"}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "limit": true}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "limit": []}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "limit": {}}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "limit": 0}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "limit": -1}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "limit": 101}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "max_commits_scanned": null}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "max_commits_scanned": 1.0}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "max_commits_scanned": "1"}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "max_commits_scanned": true}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "max_commits_scanned": []}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "max_commits_scanned": {}}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "max_commits_scanned": 0}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "max_commits_scanned": -1}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "max_commits_scanned": 4097}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "max_output_bytes": null}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "max_output_bytes": 1.0}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "max_output_bytes": "1"}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "max_output_bytes": true}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "max_output_bytes": []}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "max_output_bytes": {}}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "max_output_bytes": 0}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "max_output_bytes": -1}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "max_output_bytes": 1_048_577}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "extra": 1}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "root": "/tmp/x"}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "repo": "/tmp/x"}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "mount": MOUNT_ONE}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "project": "shared/project"}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "commit": "1"}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "revision": "HEAD"}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "cursor": "opaque"}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "page_token": "opaque"}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "git_args": ["--all"]}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "timeout_ms": 5000}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "snapshot": "gen-b"}),
    ];
    for invalid_path in [
        "/abs/src/a.c",
        "mount-one\\src\\a.c",
        "mount-one/../a.c",
        "mount-one/./a.c",
        "mount-one//a.c",
        "mount-one/src/",
        "mount-one/src/\u{0000}a.c",
        "mount-one/src/a\nb.c",
        "mount-one/src/a\u{007f}b.c",
    ] {
        invalid_cases.push(json!({
            "snapshot_id": "gen-b",
            "path": invalid_path,
        }));
    }
    invalid_cases.push(json!({
        "snapshot_id": "gen-b",
        "path": long_path,
    }));
    for bad in invalid_cases {
        let result = client.call_tool("openxref_mount_file_history", bad.clone());
        assert_eq!(result["result"]["isError"], true, "{bad}: {result}");
        assert_eq!(
            result["result"]["structuredContent"]["code"], "bad_request",
            "{bad}: {result}"
        );
        assert_eq!(
            result["result"]["structuredContent"]["retryable"], false,
            "{bad}: {result}"
        );
        assert_eq!(
            result["result"]["_meta"]["http_status"], 400,
            "{bad}: {result}"
        );
        assert_text_matches_structured(&result["result"]);
        assert!(mock.requests().is_empty(), "local reject sent GET: {bad}");
    }
    for raw in [
        r#"{"snapshot_id":"gen-b","path":"mount-one/src/a.c","limit":18446744073709551616}"#,
        r#"{"snapshot_id":"gen-b","path":"mount-one/src/a.c","max_commits_scanned":18446744073709551616}"#,
        r#"{"snapshot_id":"gen-b","path":"mount-one/src/a.c","max_output_bytes":18446744073709551616}"#,
    ] {
        let result = client.request_raw_call_arguments("openxref_mount_file_history", raw);
        assert_eq!(
            result["result"]["structuredContent"]["code"], "bad_request",
            "{raw}: {result}"
        );
        assert_eq!(
            result["result"]["_meta"]["http_status"], 400,
            "{raw}: {result}"
        );
        assert!(mock.requests().is_empty(), "overflow raw sent GET: {raw}");
    }

    let result = client.call_tool("openxref_mount_file_history", valid_args);
    assert_eq!(assert_success(&result), &response);
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(
        requests[0].target,
        history_mcp_path("gen-b", &special_workspace, None, None, None)
    );
    assert!(requests[0].target.contains("%E4%B8%AD%E6%96%87"));
    assert!(requests[0].target.contains("%252B"));
    assert!(requests[0].target.contains("%2B"));
    assert!(requests[0].target.contains("%20"));
    mock.clear_requests();

    // Explicit options are echoed and forwarded in the fixed #262 order;
    // omitted options remain absent so HTTP defaults apply.
    let explicit_response = mcp_mount_history_valid_sample(
        "gen-b",
        MOUNT_ONE,
        &special_workspace,
        SPECIAL_PATH,
        5,
        4096,
        1_048_576,
    );
    let explicit_for_mock = explicit_response.clone();
    let explicit_mock =
        MockBackend::start(move |_request| mock_json(200, "OK", &explicit_for_mock));
    let mut explicit_client = McpClient::start(binary, &explicit_mock.url());
    explicit_client.init();
    let explicit_result = explicit_client.call_tool(
        "openxref_mount_file_history",
        mcp_mount_history_args(
            "gen-b",
            &special_workspace,
            Some(5),
            Some(4096),
            Some(1_048_576),
        ),
    );
    assert_eq!(assert_success(&explicit_result), &explicit_response);
    let requests = explicit_mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].target,
        history_mcp_path(
            "gen-b",
            &special_workspace,
            Some(5),
            Some(4096),
            Some(1_048_576)
        )
    );
    let _ = explicit_client.finish();

    // Non-blank padded/CR/LF pins are forwarded byte-literally (never trimmed)
    // so the backend can reject them with its actual typed 409 identity.
    for raw_pin in [
        " gen-b".to_string(),
        "gen-b\n".to_string(),
        "gen-b\r\n".to_string(),
        "CURRENT".to_string(),
    ] {
        let pin_body = json!({
            "code": "snapshot_mismatch",
            "error": "snapshot pin does not match the loaded fixed snapshot",
            "retryable": false,
        });
        let body_for_mock = pin_body.clone();
        let expected_pin = raw_pin.clone();
        let pin_mock =
            MockBackend::start(move |_request| mock_json(409, "Conflict", &body_for_mock));
        let mut pin_client = McpClient::start(binary, &pin_mock.url());
        pin_client.init();
        let pin_result = pin_client.call_tool(
            "openxref_mount_file_history",
            json!({"snapshot_id": expected_pin, "path": special_workspace}),
        );
        assert_eq!(
            pin_result["result"]["structuredContent"], pin_body,
            "{pin_result}"
        );
        assert_eq!(
            pin_result["result"]["_meta"]["http_status"], 409,
            "{pin_result}"
        );
        assert!(pin_result["result"]["_meta"]["hint"]
            .as_str()
            .unwrap()
            .contains("re-pin"));
        let requests = pin_mock.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].target,
            history_mcp_path(&raw_pin, &special_workspace, None, None, None)
        );
        let _ = pin_client.finish();
    }

    for (status, code, retryable, reason) in [
        (400, "bad_request", false, "Bad Request"),
        (404, "not_found", false, "Not Found"),
        (404, "mount_file_uncaptured", false, "Not Found"),
        (409, "snapshot_mismatch", false, "Conflict"),
        (409, "snapshot_revision_unavailable", false, "Conflict"),
        (409, "history_repository_unavailable", false, "Conflict"),
        (409, "history_repository_unsupported", false, "Conflict"),
        (409, "history_object_missing", false, "Conflict"),
        (409, "mount_file_provenance_unavailable", false, "Conflict"),
        (
            409,
            "mount_file_authorization_unavailable",
            false,
            "Conflict",
        ),
        (
            500,
            "history_git_unsupported",
            false,
            "Internal Server Error",
        ),
        (500, "internal", false, "Internal Server Error"),
        (503, "busy", true, "Service Unavailable"),
    ] {
        let body = json!({
            "code": code,
            "error": format!("typed {code}"),
            "retryable": retryable,
        });
        let body_for_mock = body.clone();
        let case_mock =
            MockBackend::start(move |_request| mock_json(status, reason, &body_for_mock));
        let mut case_client = McpClient::start(binary, &case_mock.url());
        case_client.init();
        let result = case_client.call_tool(
            "openxref_mount_file_history",
            json!({"snapshot_id": "gen-b", "path": special_workspace}),
        );
        assert_eq!(result["result"]["isError"], true, "{result}");
        assert_eq!(result["result"]["structuredContent"], body, "{result}");
        assert_eq!(result["result"]["_meta"]["http_status"], status, "{result}");
        assert_text_matches_structured(&result["result"]);
        assert_eq!(case_mock.requests().len(), 1);
        let _ = case_client.finish();
    }

    let mut wrong_snapshot = response.clone();
    wrong_snapshot["snapshot_id"] = json!("other-snapshot");
    let wrong_for_mock = wrong_snapshot.clone();
    let wrong_mock = MockBackend::start(move |_request| mock_json(200, "OK", &wrong_for_mock));
    let mut wrong_client = McpClient::start(binary, &wrong_mock.url());
    wrong_client.init();
    let result = wrong_client.call_tool(
        "openxref_mount_file_history",
        json!({"snapshot_id": "gen-b", "path": special_workspace}),
    );
    assert_eq!(
        result["result"]["structuredContent"]["code"], "snapshot_mismatch",
        "{result}"
    );
    assert_eq!(result["result"]["_meta"]["http_status"], 409, "{result}");
    assert!(result["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));
    assert_text_matches_structured(&result["result"]);
    assert_eq!(wrong_mock.requests().len(), 1);
    let _ = wrong_client.finish();

    for malformed_body in [json!([]), json!("string"), json!(null)] {
        let body_for_mock = malformed_body.clone();
        let case_mock = MockBackend::start(move |_request| mock_json(200, "OK", &body_for_mock));
        let mut case_client = McpClient::start(binary, &case_mock.url());
        case_client.init();
        let result = case_client.call_tool(
            "openxref_mount_file_history",
            json!({"snapshot_id": "gen-b", "path": special_workspace}),
        );
        assert_eq!(
            result["result"]["structuredContent"]["code"], "internal",
            "{result}"
        );
        assert_text_matches_structured(&result["result"]);
        assert_eq!(case_mock.requests().len(), 1);
        let _ = case_client.finish();
    }

    let mut mutated_cases: Vec<(&str, Value)> = Vec::new();
    let mut mutated = response.clone();
    mutated["workspace_path"] = json!(format!("{MOUNT_TWO}/{SPECIAL_PATH}"));
    mutated_cases.push(("workspace path mismatch", mutated));
    let mut mutated = response.clone();
    mutated["limit"] = json!(21);
    mutated_cases.push(("limit echo mismatch", mutated));
    let mut mutated = response.clone();
    mutated["complete"] = json!(false);
    mutated_cases.push(("complete without reason", mutated));
    let mut mutated = response.clone();
    mutated["output_bytes"] = json!(1);
    mutated_cases.push(("output bytes mismatch", mutated));
    let mut mutated = response.clone();
    mutated["root"] = json!("/host/root");
    mutated_cases.push(("extra root field", mutated));
    let mut mutated = response.clone();
    mutated["entries"][0]["author_name"] = json!("leaked");
    mutated["entries"][0]["extra"] = json!("x");
    mutated_cases.push(("entry extra field", mutated));
    for (label, payload) in mutated_cases {
        let respond = payload.clone();
        let case_mock = MockBackend::start(move |_request| mock_json(200, "OK", &respond));
        let mut case_client = McpClient::start(binary, &case_mock.url());
        case_client.init();
        let result = case_client.call_tool(
            "openxref_mount_file_history",
            json!({"snapshot_id": "gen-b", "path": special_workspace}),
        );
        assert_eq!(
            result["result"]["structuredContent"]["code"], "internal",
            "{label}: {result}"
        );
        assert_text_matches_structured(&result["result"]);
        let rendered = result.to_string();
        assert!(
            !rendered.contains(&special_workspace),
            "{label}: leaked workspace path: {rendered}"
        );
        assert!(
            !rendered.contains("shared/project"),
            "{label}: leaked project name: {rendered}"
        );
        assert_eq!(case_mock.requests().len(), 1, "{label}");
        let _ = case_client.finish();
    }
    let _ = client.finish();
}

#[test]
fn mcp_mount_file_history_shared_validator_parity_fixture() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../tools/fixtures/mount-file-history-validator-parity.json"
    ))
    .unwrap();
    assert_eq!(
        fixture["schema"],
        "openxref-mount-file-history-validator-parity-v1"
    );
    let fixture_text = fixture.to_string();
    assert!(fixture_text.contains("Fictional Author"));
    assert!(fixture_text.contains("fictional.author@example.test"));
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
        let mock = MockBackend::start(move |_request| mock_json(200, "OK", &respond));
        let mut client = McpClient::start(binary, &mock.url());
        client.init();
        let result = client.call_tool("openxref_mount_file_history", args);
        if accept {
            accepted += 1;
            let structured = assert_success(&result);
            assert_eq!(structured, &payload, "{name}: {result}");
        } else {
            rejected += 1;
            assert_eq!(result["result"]["isError"], true, "{name}: {result}");
            assert_eq!(
                result["result"]["structuredContent"]["code"], "internal",
                "{name}: {result}"
            );
            assert_text_matches_structured(&result["result"]);
        }
        assert_eq!(mock.requests().len(), 1, "{name}");
        let _ = client.finish();
    }
    assert_eq!((accepted, rejected), (10, 66));
}

const RESPONSE_KEYS: [&str; 18] = [
    "snapshot_id",
    "mount",
    "project_name",
    "recorded_commit",
    "workspace_path",
    "repo_relative_path",
    "limit",
    "max_commits_scanned",
    "max_output_bytes",
    "entries",
    "commits_scanned",
    "output_bytes",
    "complete",
    "truncated",
    "shallow",
    "renames_followed",
    "rename_boundary_note",
    "incomplete_reasons",
];

const ENTRY_KEYS: [&str; 7] = [
    "commit",
    "parents",
    "author_name",
    "author_email",
    "author_time",
    "committer_time",
    "subject",
];

fn assert_closed_response(body: &Value) {
    let object = body.as_object().expect("response object");
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let mut expected = RESPONSE_KEYS.to_vec();
    expected.sort_unstable();
    assert_eq!(keys, expected, "unexpected 18-field response: {body}");
    for forbidden in [
        "path",
        "root",
        "source_root",
        "source_revision",
        "workspace_repositories",
        "authorization",
        "repository",
        "fatal:",
        "not a git repository",
    ] {
        assert!(
            object.get(forbidden).is_none(),
            "unexpected/leaked field {forbidden}: {body}"
        );
    }
    let entries = body["entries"].as_array().expect("entries array");
    for entry in entries {
        let entry_object = entry.as_object().expect("entry object");
        let mut entry_keys: Vec<&str> = entry_object.keys().map(String::as_str).collect();
        let mut expected_entry = ENTRY_KEYS.to_vec();
        entry_keys.sort_unstable();
        expected_entry.sort_unstable();
        assert_eq!(
            entry_keys, expected_entry,
            "entry must be closed seven-field object: {entry}"
        );
        assert!(entry["author_email"]
            .as_str()
            .is_some_and(|email| email.ends_with("@example.test")));
        assert!(entry["author_name"]
            .as_str()
            .is_some_and(|name| name.starts_with("Fictional ")));
    }
}

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
struct OracleEntry {
    commit: String,
    parents: Vec<String>,
    author_name: String,
    author_email: String,
    author_time: i64,
    committer_time: i64,
    subject: String,
}

fn formatted_entry_bytes(entries: &[OracleEntry]) -> u64 {
    entries
        .iter()
        .map(|entry| serde_json::to_vec(entry).unwrap().len() as u64)
        .sum()
}

#[derive(Clone)]
struct OracleRow {
    touches: bool,
    entry: Option<OracleEntry>,
}

struct OracleBase {
    rows: Vec<OracleRow>,
    shallow: bool,
}

fn oracle_base(
    cache: &RefCell<HashMap<String, OracleBase>>,
    repo: &Path,
    recorded_commit: &str,
    repo_relative_path: &str,
) -> OracleBase {
    let key = format!("{}|{recorded_commit}|{repo_relative_path}", repo.display());
    if let Some(base) = cache.borrow().get(&key) {
        return OracleBase {
            rows: base.rows.clone(),
            shallow: base.shallow,
        };
    }
    let rev_list = git(repo, &["rev-list", recorded_commit]);
    let mut rows = Vec::new();
    for commit in rev_list
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let changed = git_output(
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
                repo_relative_path,
            ],
        );
        if changed.is_empty() {
            rows.push(OracleRow {
                touches: false,
                entry: None,
            });
            continue;
        }
        let raw = git_output(
            repo,
            &[
                "show",
                "-s",
                "--format=%H%x00%P%x00%an%x00%ae%x00%at%x00%ct%x00%s",
                commit,
            ],
        );
        let text = String::from_utf8_lossy(&raw)
            .trim_end_matches(['\r', '\n'])
            .to_string();
        let fields: Vec<&str> = text.split('\0').collect();
        assert_eq!(fields.len(), 7, "unexpected oracle fields: {fields:?}");
        rows.push(OracleRow {
            touches: true,
            entry: Some(OracleEntry {
                commit: fields[0].to_string(),
                parents: fields[1].split_whitespace().map(str::to_string).collect(),
                author_name: fields[2].to_string(),
                author_email: fields[3].to_string(),
                author_time: fields[4].parse().unwrap(),
                committer_time: fields[5].parse().unwrap(),
                subject: fields[6].to_string(),
            }),
        });
    }
    let base = OracleBase {
        rows,
        shallow: git(repo, &["rev-parse", "--is-shallow-repository"]) == "true",
    };
    let result = OracleBase {
        rows: base.rows.clone(),
        shallow: base.shallow,
    };
    cache.borrow_mut().insert(key, base);
    result
}

#[allow(clippy::too_many_arguments)]
fn oracle_history(
    cache: &RefCell<HashMap<String, OracleBase>>,
    snapshot_id: &str,
    mount: &str,
    project_name: &str,
    recorded_commit: &str,
    workspace_path: &str,
    repo_relative_path: &str,
    repo: &Path,
    limit: u64,
    max_commits_scanned: u64,
    max_output_bytes: u64,
    shallow: bool,
) -> Value {
    let base = oracle_base(cache, repo, recorded_commit, repo_relative_path);
    let has_more_ancestry = base.rows.len() as u64 > max_commits_scanned;
    let process_count = (base.rows.len() as u64).min(max_commits_scanned) as usize;
    let mut commits_scanned = 0u64;
    let mut selected: Vec<OracleEntry> = Vec::new();
    let mut limit_reached = false;
    for row in base.rows.iter().take(process_count) {
        commits_scanned += 1;
        if !row.touches {
            continue;
        }
        if selected.len() as u64 >= limit {
            limit_reached = true;
            break;
        }
        selected.push(
            row.entry
                .clone()
                .expect("touching oracle row must have entry"),
        );
    }
    let scan_cap_reached = !limit_reached && has_more_ancestry;
    let mut entries: Vec<OracleEntry> = Vec::new();
    let mut output_bytes = 0u64;
    let mut output_limit_reached = false;
    for entry in &selected {
        let size = serde_json::to_vec(entry).unwrap().len() as u64;
        if output_bytes.saturating_add(size) > max_output_bytes {
            output_limit_reached = true;
            break;
        }
        output_bytes += size;
        entries.push(entry.clone());
    }
    let mut reasons: Vec<&str> = Vec::new();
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
    let complete = reasons.is_empty();
    let truncated = limit_reached || scan_cap_reached || output_limit_reached;
    json!({
        "snapshot_id": snapshot_id,
        "mount": mount,
        "project_name": project_name,
        "recorded_commit": recorded_commit,
        "workspace_path": workspace_path,
        "repo_relative_path": repo_relative_path,
        "limit": limit,
        "max_commits_scanned": max_commits_scanned,
        "max_output_bytes": max_output_bytes,
        "entries": entries,
        "commits_scanned": commits_scanned,
        "output_bytes": output_bytes,
        "complete": complete,
        "truncated": truncated,
        "shallow": shallow,
        "renames_followed": false,
        "rename_boundary_note": MOUNT_HISTORY_RENAME_BOUNDARY_NOTE,
        "incomplete_reasons": reasons,
    })
}

struct Fixture {
    _tmp: tempfile::TempDir,
    workspace: PathBuf,
    index: PathBuf,
    mount_one: PathBuf,
    mount_two: PathBuf,
    mount_shallow: PathBuf,
    mount_missing: PathBuf,
    mount_unmapped: PathBuf,
    mount_same_a: PathBuf,
    mount_same_b: PathBuf,
    vendor: PathBuf,
    legacy_repo: PathBuf,
    legacy_index: PathBuf,
    dirty_workspace: PathBuf,
    dirty_index: PathBuf,
    gen_a: String,
    gen_b: String,
    one_b: String,
    two_b: String,
    one_merge: String,
    one_merge_parents: Vec<String>,
    one_rename: String,
    shallow_commit: String,
    same_commit: String,
    legacy_gen: String,
    dirty_gen: String,
}

impl Fixture {
    fn forbidden_paths(&self) -> Vec<PathBuf> {
        vec![
            self._tmp.path().to_path_buf(),
            self.workspace.clone(),
            self.index.clone(),
            self.mount_one.clone(),
            self.mount_two.clone(),
            self.mount_shallow.clone(),
            self.mount_missing.clone(),
            self.mount_unmapped.clone(),
            self.mount_same_a.clone(),
            self.mount_same_b.clone(),
            self.vendor.clone(),
            self.legacy_repo.clone(),
            self.legacy_index.clone(),
            self.dirty_workspace.clone(),
            self.dirty_index.clone(),
        ]
    }

    fn mapping_specs(&self) -> Vec<String> {
        [
            (&self.mount_one, MOUNT_ONE),
            (&self.mount_two, MOUNT_TWO),
            (&self.mount_shallow, MOUNT_SHALLOW),
            (&self.mount_missing, MOUNT_MISSING),
            (&self.mount_same_a, MOUNT_SAME_A),
            (&self.mount_same_b, MOUNT_SAME_B),
        ]
        .into_iter()
        .map(|(root, mount)| format!("{mount}={}", root.to_string_lossy()))
        .collect()
    }
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("workspace 空格=等号");
    let index = tmp.path().join("index 目录=索引 中文");
    fs::create_dir_all(&workspace).unwrap();
    write(
        &workspace,
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="mount-one" revision="declared/one"/>
             <project name="shared/project" path="mount-two" revision="declared/two"/>
             <project name="shallow/project" path="mount-shallow" revision="declared/shallow"/>
             <project name="missing/project" path="mount-missing" revision="declared/missing"/>
             <project name="unmapped/project" path="mount-unmapped" revision="declared/unmapped"/>
             <project name="same/oid" path="mount-same-a" revision="declared/same-a"/>
             <project name="same/oid" path="mount-same-b" revision="declared/same-b"/>
             <project name="vendor/project" path="vendor/non-git" revision="declared/vendor"/>
           </manifest>"#,
    );

    let mount_one = workspace.join(MOUNT_ONE);
    init_repo(&mount_one, "Fictional One", "one@example.test");
    write(
        &mount_one,
        SAME_PATH,
        "int shared(void) { return 1; }\nint alpha(void) { return 10; }\nint beta(void) { return 100; }\nint gamma(void) { return 1000; }\n",
    );
    write(
        &mount_one,
        SPECIAL_PATH,
        "int unicode(void) { return 1; }\nint 中文函数(void) { return 2; }\nint third(void) { return 3; }\n",
    );
    write(
        &mount_one,
        NFC_PATH,
        "int nfc(void) { return 1; }\nint nfc_second(void) { return 2; }\n",
    );
    write(
        &mount_one,
        NFD_PATH,
        "int nfd(void) { return 1; }\nint nfd_second(void) { return 2; }\n",
    );
    write(
        &mount_one,
        RENAME_OLD,
        "int renamed_kept(void) { return 1; }\nint renamed_edit(void) { return 2; }\n",
    );
    write(
        &mount_one,
        README_ONLY_PATH,
        "int readme_only(void) { return 1; }\n",
    );
    let _one_h1 = commit_all(&mount_one, "H1 fictional initial files");
    write(
        &mount_one,
        SAME_PATH,
        "int shared(void) { return 1; }\nint alpha(void) { return 11; }\nint beta(void) { return 100; }\nint gamma(void) { return 1000; }\n",
    );
    write(
        &mount_one,
        NFC_PATH,
        "int nfc(void) { return 1; }\nint nfc_second(void) { return 22; }\n",
    );
    let _one_h2 = commit_all(&mount_one, "H2 fictional same and nfc edit");
    let main_branch = git(&mount_one, &["symbolic-ref", "--short", "HEAD"]);
    git(&mount_one, &["checkout", "-q", "-b", "side"]);
    write(
        &mount_one,
        SAME_PATH,
        "int shared(void) { return 1; }\nint alpha(void) { return 12; }\nint beta(void) { return 100; }\nint gamma(void) { return 1000; }\n",
    );
    let one_side = commit_all(&mount_one, "S1 fictional side edit");
    git(&mount_one, &["checkout", "-q", &main_branch]);
    write(
        &mount_one,
        SAME_PATH,
        "int shared(void) { return 1; }\nint alpha(void) { return 11; }\nint beta(void) { return 100; }\nint gamma(void) { return 1001; }\n",
    );
    let one_main = commit_all(&mount_one, "M1 fictional main edit");
    git(
        &mount_one,
        &[
            "merge",
            "--no-ff",
            "side",
            "-m",
            "merge fictional side branch",
        ],
    );
    let one_merge = git(&mount_one, &["rev-parse", "HEAD"]);
    let one_merge_parents: Vec<String> = git(&mount_one, &["rev-parse", "HEAD^1", "HEAD^2"])
        .lines()
        .map(|line| line.trim().to_string())
        .collect();
    assert_eq!(one_merge_parents, vec![one_main.clone(), one_side.clone()]);
    write(
        &mount_one,
        SAME_PATH,
        "int shared(void) { return 2; }\nint alpha(void) { return 11; }\nint beta(void) { return 101; }\nint gamma(void) { return 1001; }\n",
    );
    write(
        &mount_one,
        NFD_PATH,
        "int nfd(void) { return 1; }\nint nfd_second(void) { return 33; }\n",
    );
    let _one_h3 = commit_all(&mount_one, "H3 fictional same and nfd edit");
    git(&mount_one, &["mv", RENAME_OLD, RENAME_NEW]);
    write(
        &mount_one,
        RENAME_NEW,
        "int renamed_kept(void) { return 1; }\nint renamed_edit(void) { return 3; }\n",
    );
    let one_rename = commit_all(&mount_one, "H4 fictional rename boundary");
    let one_a = one_rename.clone();

    let mount_two = workspace.join(MOUNT_TWO);
    init_repo(&mount_two, "Fictional Two", "two@example.test");
    write(
        &mount_two,
        SAME_PATH,
        "int shared(void) { return 20; }\nint alpha(void) { return 200; }\n",
    );
    write(
        &mount_two,
        SPECIAL_PATH,
        "int unicode(void) { return 9; }\nint 中文函数(void) { return 8; }\n",
    );
    let _two_h1 = commit_all(&mount_two, "mount-two fictional H1");
    write(
        &mount_two,
        SAME_PATH,
        "int shared(void) { return 21; }\nint alpha(void) { return 200; }\n",
    );
    let two_a = commit_all(&mount_two, "mount-two fictional H2");

    let mount_shallow = workspace.join(MOUNT_SHALLOW);
    init_repo(&mount_shallow, "Fictional Shallow", "shallow@example.test");
    write(
        &mount_shallow,
        SAME_PATH,
        "int shallow_one(void) { return 1; }\n",
    );
    let shallow_commit = commit_all(&mount_shallow, "shallow fictional A");

    let mount_missing = workspace.join(MOUNT_MISSING);
    init_repo(&mount_missing, "Fictional Missing", "missing@example.test");
    write(
        &mount_missing,
        SAME_PATH,
        "int missing_one(void) { return 1; }\n",
    );
    let missing_commit = commit_all(&mount_missing, "missing fictional A");

    let mount_unmapped = workspace.join(MOUNT_UNMAPPED);
    init_repo(
        &mount_unmapped,
        "Fictional Unmapped",
        "unmapped@example.test",
    );
    write(
        &mount_unmapped,
        SAME_PATH,
        "int unmapped_one(void) { return 1; }\n",
    );
    let _ = commit_all(&mount_unmapped, "unmapped fictional A");

    let same_source = tmp.path().join("same oid source 空格");
    init_repo(&same_source, "Fictional Same", "same@example.test");
    write(
        &same_source,
        SAME_PATH,
        "int same_oid(void) { return 7; }\n",
    );
    write(
        &same_source,
        SPECIAL_PATH,
        "int same_unicode(void) { return 7; }\n",
    );
    let _ = commit_all(&same_source, "same oid fictional initial");
    write(
        &same_source,
        SAME_PATH,
        "int same_oid(void) { return 8; }\n",
    );
    write(
        &same_source,
        SPECIAL_PATH,
        "int same_unicode(void) { return 8; }\n",
    );
    let same_commit = commit_all(&same_source, "same oid fictional second");
    let mount_same_a = workspace.join(MOUNT_SAME_A);
    let mount_same_b = workspace.join(MOUNT_SAME_B);
    for clone_root in [&mount_same_a, &mount_same_b] {
        let source_arg = same_source.to_string_lossy().into_owned();
        let target_arg = clone_root.to_string_lossy().into_owned();
        git(&workspace, &["clone", "-q", &source_arg, &target_arg]);
        git(clone_root, &["config", "core.autocrlf", "false"]);
        git(clone_root, &["config", "core.quotepath", "false"]);
        git(clone_root, &["config", "commit.gpgsign", "false"]);
        git(clone_root, &["reset", "--hard", "-q", "HEAD"]);
        assert_eq!(git(clone_root, &["rev-parse", "HEAD"]), same_commit);
        assert_eq!(git(clone_root, &["status", "--porcelain"]), "");
    }

    let vendor = workspace.join("vendor/non-git");
    write(&vendor, "src/vendor.c", "int vendor(void) { return 0; }\n");
    write(&workspace, LOOSE_PATH, "int loose(void) { return 0; }\n");

    let (gen_a, manifest_a) = build_generation(&workspace, &index);
    assert_eq!(mount_commit(&manifest_a, MOUNT_ONE), one_a);
    assert_eq!(mount_commit(&manifest_a, MOUNT_TWO), two_a);
    assert_eq!(mount_commit(&manifest_a, MOUNT_SHALLOW), shallow_commit);
    assert_eq!(mount_commit(&manifest_a, MOUNT_MISSING), missing_commit);
    assert_eq!(mount_commit(&manifest_a, MOUNT_SAME_A), same_commit);
    assert_eq!(mount_commit(&manifest_a, MOUNT_SAME_B), same_commit);

    write(
        &mount_one,
        SAME_PATH,
        "int shared(void) { return 3; }\nint alpha(void) { return 11; }\nint beta(void) { return 101; }\nint gamma(void) { return 1001; }\n",
    );
    let one_b = commit_all(&mount_one, "mount-one fictional B edit same");
    write(
        &mount_two,
        SAME_PATH,
        "int shared(void) { return 22; }\nint alpha(void) { return 200; }\n",
    );
    let two_b = commit_all(&mount_two, "mount-two fictional B edit same");

    let (gen_b, manifest_b) = build_generation(&workspace, &index);
    assert_ne!(gen_a, gen_b);
    assert_eq!(mount_commit(&manifest_b, MOUNT_ONE), one_b);
    assert_eq!(mount_commit(&manifest_b, MOUNT_TWO), two_b);

    fs::write(
        mount_shallow.join(".git").join("shallow"),
        format!("{shallow_commit}\n"),
    )
    .unwrap();

    let tree_oid = git(
        &mount_missing,
        &["rev-parse", &format!("{missing_commit}^{{tree}}")],
    );
    let object_path = mount_missing
        .join(".git")
        .join("objects")
        .join(&tree_oid[..2])
        .join(&tree_oid[2..]);
    assert!(object_path.is_file(), "missing tree object {object_path:?}");
    if fs::metadata(&object_path).unwrap().permissions().readonly() {
        let mut permissions = fs::metadata(&object_path).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(&object_path, permissions).unwrap();
    }
    fs::remove_file(&object_path).unwrap();

    write(
        &mount_one,
        SAME_PATH,
        "int shared(void) { return 4; }\nint alpha(void) { return 11; }\nint beta(void) { return 101; }\nint gamma(void) { return 1001; }\n",
    );
    let one_c = commit_all(&mount_one, "mount-one fictional C live");
    assert_ne!(one_c, one_b);
    write(&mount_one, SAME_PATH, "DIRTY LIVE ONE MUST NOT APPEAR\n");
    write(&mount_one, "untracked-live.c", "untracked\n");
    write(&mount_two, SAME_PATH, "DIRTY LIVE TWO MUST NOT APPEAR\n");

    let legacy_repo = tmp.path().join("legacy repo 空格");
    init_repo(&legacy_repo, "Fictional Legacy", "legacy@example.test");
    write(&legacy_repo, SAME_PATH, "int legacy(void) { return 1; }\n");
    let _ = commit_all(&legacy_repo, "legacy fictional commit");
    let legacy_index = tmp.path().join("legacy index 目录");
    let (legacy_gen, legacy_manifest) = build_generation(&legacy_repo, &legacy_index);
    assert!(legacy_manifest.get("workspace_repositories").is_none());

    let dirty_workspace = tmp.path().join("dirty workspace 空格");
    let dirty_index = tmp.path().join("dirty index 目录");
    fs::create_dir_all(&dirty_workspace).unwrap();
    write(
        &dirty_workspace,
        ".repo/manifest.xml",
        r#"<manifest><project name="dirty/project" path="mount-dirty" revision="declared/dirty"/></manifest>"#,
    );
    let dirty_mount = dirty_workspace.join("mount-dirty");
    init_repo(&dirty_mount, "Fictional Dirty", "dirty@example.test");
    write(
        &dirty_mount,
        SAME_PATH,
        "int dirty_fn(void) { return 1; }\n",
    );
    let _ = commit_all(&dirty_mount, "dirty fictional base");
    write(
        &dirty_mount,
        SAME_PATH,
        "int dirty_fn(void) { return 2; }\n",
    );
    let (dirty_gen, dirty_manifest) = build_generation(&dirty_workspace, &dirty_index);
    assert_eq!(
        dirty_manifest["workspace_repositories"]["repositories"][0]["source_revision"]["status"],
        "dirty"
    );

    Fixture {
        _tmp: tmp,
        workspace,
        index,
        mount_one,
        mount_two,
        mount_shallow,
        mount_missing,
        mount_unmapped,
        mount_same_a,
        mount_same_b,
        vendor,
        legacy_repo,
        legacy_index,
        dirty_workspace,
        dirty_index,
        gen_a,
        gen_b,
        one_b,
        two_b,
        one_merge,
        one_merge_parents,
        one_rename,
        shallow_commit,
        same_commit,
        legacy_gen,
        dirty_gen,
    }
}

#[test]
fn mcp_mount_file_history_real_multi_mount_http_parity_unicode_budgets_and_errors() {
    let _guard = SERVER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let forbidden = fx.forbidden_paths();
    let baseline_workspace = tree_fingerprint(&fx.workspace);
    let baseline_index = tree_fingerprint(&fx.index);
    let baseline_git_one = tree_fingerprint(&fx.mount_one.join(".git"));
    let baseline_git_two = tree_fingerprint(&fx.mount_two.join(".git"));

    let mut args = vec![
        "serve".to_string(),
        "-i".to_string(),
        fx.index.to_string_lossy().into_owned(),
        "--snapshot".to_string(),
        fx.gen_b.clone(),
    ];
    for spec in fx.mapping_specs() {
        args.push("--mount-history-root".to_string());
        args.push(spec);
    }
    let port = free_port();
    let (_server, _) = start_server(binary, &args, port, None);
    let proxy = RecordingProxy::start(port);
    let mut client = McpClient::start(binary, &proxy.url());
    let init = client.init();
    let instructions = init["result"]["instructions"].as_str().unwrap();
    for needle in [
        "openxref_mount_file_history",
        "GET /api/v1/file/mount-history",
        "closed 18-field",
        "partial",
        "no capability preflight",
        "never clamped",
        "root/repo/mount/project/commit/revision/cursor/Git argument",
    ] {
        assert!(
            instructions.contains(needle),
            "missing {needle}: {instructions}"
        );
    }
    let tools = client.request("tools/list", json!({}))["result"]["tools"].clone();
    let tool_list = tools.as_array().unwrap();
    assert_eq!(tool_list.len(), 27);
    let tool = tool_list
        .iter()
        .find(|tool| tool["name"] == "openxref_mount_file_history")
        .expect("openxref_mount_file_history schema");
    let schema = &tool["inputSchema"];
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["required"], json!(["snapshot_id", "path"]));
    assert_eq!(schema["properties"]["snapshot_id"]["minLength"], 1);
    assert_eq!(schema["properties"]["path"]["minLength"], 1);
    assert_eq!(schema["properties"]["path"]["maxLength"], 4096);
    for (name, maximum, default) in [
        ("limit", 100, 20),
        ("max_commits_scanned", 4096, 256),
        ("max_output_bytes", 1_048_576, 262_144),
    ] {
        assert_eq!(schema["properties"][name]["type"], "integer");
        assert_eq!(schema["properties"][name]["minimum"], 1);
        assert_eq!(schema["properties"][name]["maximum"], maximum);
        assert_eq!(schema["properties"][name]["default"], default);
    }
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    assert_eq!(tool["annotations"]["destructiveHint"], false);
    assert_eq!(tool["annotations"]["idempotentHint"], true);
    assert_eq!(tool["annotations"]["openWorldHint"], false);

    let oracle_cache = RefCell::new(HashMap::new());
    #[allow(clippy::too_many_arguments)]
    let call_positive = |client: &mut McpClient,
                         proxy: &RecordingProxy,
                         port: u16,
                         snapshot_id: &str,
                         path: &str,
                         limit: Option<u64>,
                         max_commits_scanned: Option<u64>,
                         max_output_bytes: Option<u64>,
                         repo: &Path,
                         commit: &str,
                         repo_relative_path: &str,
                         expected_mount: &str,
                         expected_project: &str,
                         shallow: bool|
     -> Value {
        let result = client.call_tool(
            "openxref_mount_file_history",
            mcp_mount_history_args(
                snapshot_id,
                path,
                limit,
                max_commits_scanned,
                max_output_bytes,
            ),
        );
        let structured = assert_success(&result).clone();
        let expected_path = history_mcp_path(
            snapshot_id,
            path,
            limit,
            max_commits_scanned,
            max_output_bytes,
        );
        assert_eq!(
            proxy.take_requests(),
            vec![format!("GET {expected_path} HTTP/1.1")]
        );
        let (status, _, direct) = get_json(port, &expected_path);
        assert_eq!(status, 200, "{direct}");
        assert_eq!(structured, direct);
        assert_closed_response(&structured);
        assert_no_path_or_stderr_leak(&structured, &forbidden);
        let rendered = structured.to_string();
        for needle in &forbidden {
            let needle = needle.to_string_lossy();
            assert!(
                !rendered.contains(needle.as_ref()),
                "success leaked {needle}: {rendered}"
            );
        }
        assert!(!rendered.contains("DIRTY LIVE"));
        let expected_limit = limit.unwrap_or(20);
        let expected_scan = max_commits_scanned.unwrap_or(256);
        let expected_output = max_output_bytes.unwrap_or(262_144);
        let oracle = oracle_history(
            &oracle_cache,
            snapshot_id,
            expected_mount,
            expected_project,
            commit,
            path,
            repo_relative_path,
            repo,
            expected_limit,
            expected_scan,
            expected_output,
            shallow,
        );
        assert_eq!(
                structured, oracle,
                "raw Git oracle mismatch for {path} options=({limit:?},{max_commits_scanned:?},{max_output_bytes:?})"
            );
        assert_eq!(structured["mount"], expected_mount);
        assert_eq!(structured["project_name"], expected_project);
        assert_eq!(structured["recorded_commit"], commit);
        assert_eq!(structured["workspace_path"], path);
        assert_eq!(structured["repo_relative_path"], repo_relative_path);
        assert_eq!(structured["limit"], expected_limit);
        assert_eq!(structured["max_commits_scanned"], expected_scan);
        assert_eq!(structured["max_output_bytes"], expected_output);
        assert_eq!(structured["renames_followed"], false);
        assert_eq!(
            structured["rename_boundary_note"],
            MOUNT_HISTORY_RENAME_BOUNDARY_NOTE
        );
        for entry in structured["entries"].as_array().unwrap() {
            let email = entry["author_email"].as_str().unwrap();
            let name = entry["author_name"].as_str().unwrap();
            assert!(email.ends_with("@example.test"), "{email}");
            assert!(name.starts_with("Fictional "), "{name}");
            for needle in &forbidden {
                let needle = needle.to_string_lossy();
                assert!(!email.contains(needle.as_ref()));
                assert!(!name.contains(needle.as_ref()));
            }
        }
        structured
    };

    #[allow(clippy::too_many_arguments)]
    let call_error = |client: &mut McpClient,
                      proxy: &RecordingProxy,
                      port: u16,
                      snapshot_id: &str,
                      path: &str,
                      limit: Option<u64>,
                      max_commits_scanned: Option<u64>,
                      max_output_bytes: Option<u64>,
                      expected_status: u16,
                      expected_code: &str|
     -> Value {
        let result = client.call_tool(
            "openxref_mount_file_history",
            mcp_mount_history_args(
                snapshot_id,
                path,
                limit,
                max_commits_scanned,
                max_output_bytes,
            ),
        );
        assert_eq!(result["result"]["isError"], true, "{result}");
        let payload = &result["result"]["structuredContent"];
        assert_eq!(payload["code"], expected_code, "{result}");
        assert_eq!(payload["retryable"], false, "{result}");
        assert_eq!(
            result["result"]["_meta"]["http_status"], expected_status,
            "{result}"
        );
        assert_text_matches_structured(&result["result"]);
        let expected_path = history_mcp_path(
            snapshot_id,
            path,
            limit,
            max_commits_scanned,
            max_output_bytes,
        );
        assert_eq!(
            proxy.take_requests(),
            vec![format!("GET {expected_path} HTTP/1.1")]
        );
        let (status, _, direct) = get_json(port, &expected_path);
        assert_eq!(status, expected_status, "{direct}");
        assert_eq!(payload, &direct);
        assert_no_path_or_stderr_leak(payload, &forbidden);
        if expected_code == "snapshot_mismatch" {
            assert!(result["result"]["_meta"]["hint"]
                .as_str()
                .unwrap()
                .contains("re-pin"));
        }
        let rendered = result.to_string();
        for needle in &forbidden {
            let needle = needle.to_string_lossy();
            assert!(
                !rendered.contains(needle.as_ref()),
                "error leaked {needle}: {rendered}"
            );
        }
        payload.clone()
    };

    let workspace_one = format!("{MOUNT_ONE}/{SAME_PATH}");
    let workspace_two = format!("{MOUNT_TWO}/{SAME_PATH}");

    // Same-name adjacent Git mounts A/B, different commits and identical
    // literal workspace-relative path; merge parents and fixed history.
    let one = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &workspace_one,
        None,
        None,
        None,
        &fx.mount_one,
        &fx.one_b,
        SAME_PATH,
        MOUNT_ONE,
        "shared/project",
        false,
    );
    assert_eq!(one["complete"], true);
    assert_eq!(one["truncated"], false);
    assert_eq!(one["shallow"], false);
    assert_eq!(one["commits_scanned"], 8);
    assert_eq!(one["entries"].as_array().unwrap().len(), 7);
    assert_eq!(one["entries"][0]["commit"], fx.one_b);
    let merge_entry = one["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["commit"] == fx.one_merge)
        .expect("merge commit entry in raw oracle history");
    assert_eq!(
        merge_entry["parents"],
        json!(fx.one_merge_parents),
        "merge commit must preserve both parents"
    );
    assert_eq!(merge_entry["author_name"], "Fictional One");
    assert_eq!(merge_entry["author_email"], "one@example.test");
    let two = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &workspace_two,
        None,
        None,
        None,
        &fx.mount_two,
        &fx.two_b,
        SAME_PATH,
        MOUNT_TWO,
        "shared/project",
        false,
    );
    assert_eq!(two["project_name"], one["project_name"]);
    assert_ne!(one["recorded_commit"], two["recorded_commit"]);
    assert_ne!(one["entries"], two["entries"]);
    assert_eq!(two["entries"].as_array().unwrap().len(), 3);
    for entry in two["entries"].as_array().unwrap() {
        assert_eq!(entry["author_name"], "Fictional Two");
        assert_eq!(entry["author_email"], "two@example.test");
    }

    // Literal Unicode/space/+% path encoded once.
    let special_workspace = format!("{MOUNT_ONE}/{SPECIAL_PATH}");
    let special = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &special_workspace,
        None,
        None,
        None,
        &fx.mount_one,
        &fx.one_b,
        SPECIAL_PATH,
        MOUNT_ONE,
        "shared/project",
        false,
    );
    assert_eq!(special["repo_relative_path"], SPECIAL_PATH);
    assert_eq!(special["entries"].as_array().unwrap().len(), 1);
    let special_path = history_mcp_path(&fx.gen_b, &special_workspace, None, None, None);
    assert!(special_path.contains("%E4%B8%AD%E6%96%87"));
    assert!(special_path.contains("%20"));
    assert!(special_path.contains("%2B"));
    assert!(special_path.contains("%252B"));

    // Literal NFC/NFD paths remain distinct byte sequences.
    let nfc_workspace = format!("{MOUNT_ONE}/{NFC_PATH}");
    let nfd_workspace = format!("{MOUNT_ONE}/{NFD_PATH}");
    let nfc = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &nfc_workspace,
        None,
        None,
        None,
        &fx.mount_one,
        &fx.one_b,
        NFC_PATH,
        MOUNT_ONE,
        "shared/project",
        false,
    );
    let nfd = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &nfd_workspace,
        None,
        None,
        None,
        &fx.mount_one,
        &fx.one_b,
        NFD_PATH,
        MOUNT_ONE,
        "shared/project",
        false,
    );
    assert_eq!(nfc["repo_relative_path"], NFC_PATH);
    assert_eq!(nfd["repo_relative_path"], NFD_PATH);
    assert_eq!(nfc["entries"].as_array().unwrap().len(), 2);
    assert_eq!(nfd["entries"].as_array().unwrap().len(), 2);
    assert_ne!(nfc["entries"], nfd["entries"]);
    let nfc_path = history_mcp_path(&fx.gen_b, &nfc_workspace, None, None, None);
    let nfd_path = history_mcp_path(&fx.gen_b, &nfd_workspace, None, None, None);
    assert!(nfc_path.contains("%C3%A9"));
    assert!(nfd_path.contains("%CC%81"));

    // Rename boundary: new literal path starts at the rename commit only and
    // never follows the earlier old-path history.
    let rename_workspace = format!("{MOUNT_ONE}/{RENAME_NEW}");
    let renamed = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &rename_workspace,
        None,
        None,
        None,
        &fx.mount_one,
        &fx.one_b,
        RENAME_NEW,
        MOUNT_ONE,
        "shared/project",
        false,
    );
    let rename_entries = renamed["entries"].as_array().unwrap();
    assert_eq!(rename_entries.len(), 1);
    assert_eq!(rename_entries[0]["commit"], fx.one_rename);

    // Exact limit cap K/K+1.
    let limited = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &workspace_one,
        Some(6),
        None,
        None,
        &fx.mount_one,
        &fx.one_b,
        SAME_PATH,
        MOUNT_ONE,
        "shared/project",
        false,
    );
    assert_eq!(limited["entries"].as_array().unwrap().len(), 6);
    assert_eq!(limited["complete"], false);
    assert_eq!(limited["truncated"], true);
    assert_eq!(limited["incomplete_reasons"], json!(["limit_reached"]));
    let full = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &workspace_one,
        Some(7),
        None,
        None,
        &fx.mount_one,
        &fx.one_b,
        SAME_PATH,
        MOUNT_ONE,
        "shared/project",
        false,
    );
    assert_eq!(full["entries"].as_array().unwrap().len(), 7);
    assert_eq!(full["complete"], true);
    assert_eq!(full["incomplete_reasons"], json!([]));

    // Empty bounded scan partial: latest commit does not touch path.
    let empty_partial = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &format!("{MOUNT_ONE}/{README_ONLY_PATH}"),
        None,
        Some(1),
        None,
        &fx.mount_one,
        &fx.one_b,
        README_ONLY_PATH,
        MOUNT_ONE,
        "shared/project",
        false,
    );
    assert_eq!(empty_partial["entries"], json!([]));
    assert_eq!(empty_partial["output_bytes"], 0);
    assert_eq!(empty_partial["complete"], false);
    assert_eq!(empty_partial["truncated"], true);
    assert_eq!(
        empty_partial["incomplete_reasons"],
        json!(["commit_scan_limit_reached"])
    );
    let scan_partial = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &workspace_one,
        None,
        Some(2),
        None,
        &fx.mount_one,
        &fx.one_b,
        SAME_PATH,
        MOUNT_ONE,
        "shared/project",
        false,
    );
    assert_eq!(scan_partial["entries"].as_array().unwrap().len(), 1);
    assert_eq!(scan_partial["commits_scanned"], 2);
    assert_eq!(scan_partial["complete"], false);
    assert_eq!(
        scan_partial["incomplete_reasons"],
        json!(["commit_scan_limit_reached"])
    );

    // Exact output budget boundary: cap one byte below first entry omits it;
    // cap exactly first entry bytes returns the complete record prefix.
    let first_entry: OracleEntry = serde_json::from_value(one["entries"][0].clone()).unwrap();
    let first_entry_bytes = serde_json::to_vec(&first_entry).unwrap().len() as u64;
    let output_none = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &workspace_one,
        None,
        None,
        Some(first_entry_bytes - 1),
        &fx.mount_one,
        &fx.one_b,
        SAME_PATH,
        MOUNT_ONE,
        "shared/project",
        false,
    );
    assert_eq!(output_none["entries"], json!([]));
    assert_eq!(output_none["output_bytes"], 0);
    assert_eq!(output_none["complete"], false);
    assert_eq!(output_none["truncated"], true);
    assert_eq!(
        output_none["incomplete_reasons"],
        json!(["output_byte_limit_reached"])
    );
    let output_one = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &workspace_one,
        None,
        None,
        Some(first_entry_bytes),
        &fx.mount_one,
        &fx.one_b,
        SAME_PATH,
        MOUNT_ONE,
        "shared/project",
        false,
    );
    assert_eq!(output_one["entries"].as_array().unwrap().len(), 1);
    assert_eq!(output_one["output_bytes"], first_entry_bytes);
    assert_eq!(output_one["complete"], false);
    assert_eq!(output_one["truncated"], true);
    assert_eq!(
        output_one["incomplete_reasons"],
        json!(["output_byte_limit_reached"])
    );
    // Explicit maximum option boundaries echo and stay complete.
    let max_options = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &workspace_one,
        Some(100),
        Some(4096),
        Some(1_048_576),
        &fx.mount_one,
        &fx.one_b,
        SAME_PATH,
        MOUNT_ONE,
        "shared/project",
        false,
    );
    assert_eq!(max_options["limit"], 100);
    assert_eq!(max_options["max_commits_scanned"], 4096);
    assert_eq!(max_options["max_output_bytes"], 1_048_576);
    assert_eq!(max_options["complete"], true);

    // Shallow repository explicit incomplete.
    let shallow = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &format!("{MOUNT_SHALLOW}/{SAME_PATH}"),
        None,
        None,
        None,
        &fx.mount_shallow,
        &fx.shallow_commit,
        SAME_PATH,
        MOUNT_SHALLOW,
        "shallow/project",
        true,
    );
    assert_eq!(shallow["shallow"], true);
    assert_eq!(shallow["complete"], false);
    assert_eq!(shallow["truncated"], false);
    assert_eq!(shallow["incomplete_reasons"], json!(["shallow_repository"]));
    assert_eq!(shallow["entries"].as_array().unwrap().len(), 1);

    // Same OID on two different authorized roots: both independent identities
    // succeed on the main server; later a wrong-root server must not borrow it.
    let same_a = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &format!("{MOUNT_SAME_A}/{SAME_PATH}"),
        None,
        None,
        None,
        &fx.mount_same_a,
        &fx.same_commit,
        SAME_PATH,
        MOUNT_SAME_A,
        "same/oid",
        false,
    );
    let same_b = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &format!("{MOUNT_SAME_B}/{SAME_PATH}"),
        None,
        None,
        None,
        &fx.mount_same_b,
        &fx.same_commit,
        SAME_PATH,
        MOUNT_SAME_B,
        "same/oid",
        false,
    );
    assert_eq!(same_a["recorded_commit"], same_b["recorded_commit"]);
    assert_eq!(same_a["entries"], same_b["entries"]);
    assert_ne!(same_a["mount"], same_b["mount"]);
    assert_ne!(same_a["workspace_path"], same_b["workspace_path"]);

    // Wrong/old/padded/CR/LF/CURRENT pins return backend typed 409 mismatch.
    for wrong_pin in [
        fx.gen_a.as_str(),
        "wrong",
        " gen-b",
        "gen-b ",
        "gen-b\n",
        "gen-b\r\n",
        "CURRENT",
    ] {
        let error = call_error(
            &mut client,
            &proxy,
            port,
            wrong_pin,
            &workspace_one,
            None,
            None,
            None,
            409,
            "snapshot_mismatch",
        );
        assert_eq!(error["code"], "snapshot_mismatch");
    }

    // Real path/ownership/authorization/provenance/missing-object errors.
    for (path, expected_status, expected_code) in [
        (
            format!("{MOUNT_ONE}/src/absent.c"),
            404u16,
            "mount_file_uncaptured",
        ),
        (
            format!("{MOUNT_ONE}/{RENAME_OLD}"),
            404,
            "mount_file_uncaptured",
        ),
        (LOOSE_PATH.to_string(), 404, "not_found"),
        (
            format!("{MOUNT_UNMAPPED}/{SAME_PATH}"),
            409,
            "mount_file_authorization_unavailable",
        ),
        (
            VENDOR_PATH.to_string(),
            409,
            "mount_file_provenance_unavailable",
        ),
        (
            format!("{MOUNT_MISSING}/{SAME_PATH}"),
            409,
            "history_object_missing",
        ),
    ] {
        call_error(
            &mut client,
            &proxy,
            port,
            &fx.gen_b,
            &path,
            None,
            None,
            None,
            expected_status,
            expected_code,
        );
    }

    // Local malformed calls send zero backend requests even on a real server.
    let real_local_bad = [
        json!({}),
        json!({"path": workspace_one}),
        json!({"snapshot_id": "", "path": workspace_one}),
        json!({"snapshot_id": "   ", "path": workspace_one}),
        json!({"snapshot_id": fx.gen_b, "path": "/abs/path.c"}),
        json!({"snapshot_id": fx.gen_b, "path": "mount-one/../x.c"}),
        json!({"snapshot_id": fx.gen_b, "path": workspace_one, "limit": 0}),
        json!({"snapshot_id": fx.gen_b, "path": workspace_one, "limit": 101}),
        json!({"snapshot_id": fx.gen_b, "path": workspace_one, "max_commits_scanned": 4097}),
        json!({"snapshot_id": fx.gen_b, "path": workspace_one, "max_output_bytes": 1_048_577}),
        json!({"snapshot_id": fx.gen_b, "path": workspace_one, "root": "/x"}),
        json!({"snapshot_id": fx.gen_b, "path": workspace_one, "commit": "1"}),
        json!({"snapshot_id": fx.gen_b, "path": workspace_one, "revision": "HEAD"}),
        json!({"snapshot_id": fx.gen_b, "path": workspace_one, "cursor": "x"}),
    ];
    for bad in real_local_bad {
        let result = client.call_tool("openxref_mount_file_history", bad.clone());
        assert_eq!(result["result"]["isError"], true, "{bad}: {result}");
        assert_eq!(
            result["result"]["structuredContent"]["code"], "bad_request",
            "{bad}: {result}"
        );
        assert_eq!(
            result["result"]["_meta"]["http_status"], 400,
            "{bad}: {result}"
        );
        assert_text_matches_structured(&result["result"]);
    }
    assert!(
        proxy.take_requests().is_empty(),
        "local malformed calls must send zero GET requests"
    );

    let (_, stderr) = client.finish();
    assert!(
        !stderr.to_ascii_lowercase().contains("panic"),
        "xref mcp stderr contained panic: {stderr}"
    );

    // Same OID on another root must not be borrowed: map mount-same-b to
    // mount-same-a's checkout, keep mount-same-a correct, and expect typed
    // authorization failure for mount-same-b even with identical OID/history.
    let nonborrow_port = free_port();
    let nonborrow_args = vec![
        "serve".to_string(),
        "-i".to_string(),
        fx.index.to_string_lossy().into_owned(),
        "--snapshot".to_string(),
        fx.gen_b.clone(),
        "--mount-history-root".to_string(),
        format!("{MOUNT_SAME_A}={}", fx.mount_same_a.to_string_lossy()),
        "--mount-history-root".to_string(),
        format!("{MOUNT_SAME_B}={}", fx.mount_same_a.to_string_lossy()),
    ];
    let (_nonborrow_server, _) = start_server(binary, &nonborrow_args, nonborrow_port, None);
    let nonborrow_proxy = RecordingProxy::start(nonborrow_port);
    let mut nonborrow_client = McpClient::start(binary, &nonborrow_proxy.url());
    nonborrow_client.init();
    let borrowed_error = call_error(
        &mut nonborrow_client,
        &nonborrow_proxy,
        nonborrow_port,
        &fx.gen_b,
        &format!("{MOUNT_SAME_B}/{SAME_PATH}"),
        None,
        None,
        None,
        409,
        "mount_file_authorization_unavailable",
    );
    assert_eq!(
        borrowed_error["code"],
        "mount_file_authorization_unavailable"
    );
    let own_result = nonborrow_client.call_tool(
        "openxref_mount_file_history",
        json!({
            "snapshot_id": fx.gen_b,
            "path": format!("{MOUNT_SAME_A}/{SAME_PATH}"),
        }),
    );
    let own = assert_success(&own_result);
    assert_eq!(own["mount"], MOUNT_SAME_A);
    assert_eq!(own["recorded_commit"], fx.same_commit);
    assert_eq!(
        nonborrow_proxy.take_requests(),
        vec![format!(
            "GET {} HTTP/1.1",
            history_mcp_path(
                &fx.gen_b,
                &format!("{MOUNT_SAME_A}/{SAME_PATH}"),
                None,
                None,
                None
            )
        )]
    );
    let _ = nonborrow_client.finish();

    // Default serve without --mount-history-root keeps the route unregistered:
    // one forwarded GET returns a typed failure, never a successful empty history.
    let disabled_port = free_port();
    let disabled_args = vec![
        "serve".to_string(),
        "-i".to_string(),
        fx.index.to_string_lossy().into_owned(),
        "--snapshot".to_string(),
        fx.gen_b.clone(),
    ];
    let (_disabled_server, _) = start_server(binary, &disabled_args, disabled_port, None);
    let disabled_path = history_mcp_path(&fx.gen_b, &workspace_one, None, None, None);
    let (disabled_status, _, _) = get_json(disabled_port, &disabled_path);
    assert_eq!(disabled_status, 404);
    let disabled_proxy = RecordingProxy::start(disabled_port);
    let mut disabled_client = McpClient::start(binary, &disabled_proxy.url());
    disabled_client.init();
    let disabled_result = disabled_client.call_tool(
        "openxref_mount_file_history",
        json!({"snapshot_id": fx.gen_b, "path": workspace_one}),
    );
    assert_eq!(
        disabled_result["result"]["isError"], true,
        "{disabled_result}"
    );
    assert!(disabled_result["result"]["structuredContent"]
        .get("entries")
        .is_none());
    assert_eq!(
        disabled_result["result"]["structuredContent"]["retryable"],
        false
    );
    assert_eq!(
        disabled_proxy.take_requests(),
        vec![format!("GET {disabled_path} HTTP/1.1")]
    );
    let rendered = disabled_result.to_string();
    for needle in &forbidden {
        let needle = needle.to_string_lossy();
        assert!(
            !rendered.contains(needle.as_ref()),
            "disabled error leaked {needle}: {rendered}"
        );
    }
    let _ = disabled_client.finish();

    // Legacy single-root snapshot without workspace provenance fails typed.
    let legacy_port = free_port();
    let legacy_args = vec![
        "serve".to_string(),
        "-i".to_string(),
        fx.legacy_index.to_string_lossy().into_owned(),
        "--snapshot".to_string(),
        fx.legacy_gen.clone(),
        "--mount-history-root".to_string(),
        format!("mount-one={}", fx.legacy_repo.to_string_lossy()),
    ];
    let (_legacy_server, _) = start_server(binary, &legacy_args, legacy_port, None);
    let legacy_proxy = RecordingProxy::start(legacy_port);
    let mut legacy_client = McpClient::start(binary, &legacy_proxy.url());
    legacy_client.init();
    call_error(
        &mut legacy_client,
        &legacy_proxy,
        legacy_port,
        &fx.legacy_gen,
        "mount-one/src/same.c",
        None,
        None,
        None,
        409,
        "mount_file_provenance_unavailable",
    );
    let _ = legacy_client.finish();

    // Captured dirty provenance fails typed and never becomes empty success.
    let dirty_port = free_port();
    let dirty_args = vec![
        "serve".to_string(),
        "-i".to_string(),
        fx.dirty_index.to_string_lossy().into_owned(),
        "--snapshot".to_string(),
        fx.dirty_gen.clone(),
        "--mount-history-root".to_string(),
        format!(
            "mount-dirty={}",
            fx.dirty_workspace.join("mount-dirty").to_string_lossy()
        ),
    ];
    let (_dirty_server, _) = start_server(binary, &dirty_args, dirty_port, None);
    let dirty_proxy = RecordingProxy::start(dirty_port);
    let mut dirty_client = McpClient::start(binary, &dirty_proxy.url());
    dirty_client.init();
    call_error(
        &mut dirty_client,
        &dirty_proxy,
        dirty_port,
        &fx.dirty_gen,
        "mount-dirty/src/same.c",
        None,
        None,
        None,
        409,
        "mount_file_provenance_unavailable",
    );
    let _ = dirty_client.finish();

    assert_eq!(tree_fingerprint(&fx.workspace), baseline_workspace);
    assert_eq!(tree_fingerprint(&fx.index), baseline_index);
    assert_eq!(
        tree_fingerprint(&fx.mount_one.join(".git")),
        baseline_git_one
    );
    assert_eq!(
        tree_fingerprint(&fx.mount_two.join(".git")),
        baseline_git_two
    );
    assert!(!fx.mount_one.join(".git").join("index.lock").exists());
    assert!(!fx.mount_two.join(".git").join("index.lock").exists());
}
