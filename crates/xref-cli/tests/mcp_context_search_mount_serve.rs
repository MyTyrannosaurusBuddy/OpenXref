//! 真实 `xref serve` + 原始 MCP stdio/记录 TCP HTTP 测试：`openxref_context`
//! search item 的 #312 显式 `mount` 首屏全文搜索与 #311 服务端 scope 证据绑定。
//!
//! 真实 `.repo` 多 mount Git fixture：父 mount `a`、嵌套 `a/tools`、相邻
//! `a2`、Unicode/空格/`+`/`%2B` NFC/NFD mount，全部使用同名 project；固定
//! A/B snapshot pin、子集索引、legacy 单仓无 catalog、live dirty 隔离与真实
//! 8 MiB 共享 source budget。recording TCP proxy 记录 MCP 子进程发出的原始
//! HTTP POST 字节，再把这些原始字节直发原 HTTP server 对拍 MCP response 与
//! 原始响应字节 `response_bytes`；local invalid 零 POST。

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use xref_index::pipeline::{build_index, IndexOptions};

static SERIAL_TEST_LOCK: Mutex<()> = Mutex::new(());

const FICTIONAL_AUTHOR: &str = "Fictional Context Mount Author";
const FICTIONAL_EMAIL: &str = "fictional.context.mount@example.test";

const MOUNT_PARENT: &str = "a";
const MOUNT_NESTED: &str = "a/tools";
const MOUNT_SIBLING: &str = "a2";
const MOUNT_NFC: &str = "z café+100% 空格";
const MOUNT_NFD: &str = "z cafe\u{0301}+50% 空格";
const MOUNT_BUDGET: &str = "budget";
const ALL_MOUNTS: [&str; 6] = [
    MOUNT_PARENT,
    MOUNT_NESTED,
    MOUNT_SIBLING,
    MOUNT_NFC,
    MOUNT_NFD,
    MOUNT_BUDGET,
];

const A_SAME: &str = "int mount_a(void) { return 11; } /* shared_needle */\nint mount_a_two(void) { return 12; } /* shared_needle */\nint mount_a_three(void) { return 13; } /* shared_needle */\nint mount_a_four(void) { return 14; } /* shared_needle */\n";
const NESTED_SAME: &str = "int mount_nested(void) { return 21; } /* shared_needle */\n";
const SIBLING_SAME: &str = "int mount_a2(void) { return 31; } /* shared_needle */\n";
const NFD_SAME: &str = "int mount_nfd(void) { return 71; } /* shared_needle */\n";
const TARGET_A_SAME: &str = "/* TARGET_A_MARKER shared_needle_alpha 1 */\nint target_a_one(void) { return 101; } /* shared_needle_beta 2 */\nint target_a_two(void) { return 102; } /* shared_needle_alpha 3 shared_needle_beta 4 */\nint target_a_three(void) { return 103; } /* shared_needle_gamma 5 */\nint target_a_four(void) { return 104; } /* shared_needle_omega 6 */\n";
const TARGET_A_CRLF: &str =
    "标题 😀 shared_needle 中文\r\n第二行 😀😀 shared_needle end\r\nſhared_needle tail\r\n";
const TARGET_B_SAME: &str = "/* TARGET_B_MARKER shared_needle_delta 7 */\nint target_b_one(void) { return 301; } /* shared_needle_epsilon 8 */\n";
const TARGET_B_ONLY: &str = "int target_b_only(void) { return 302; } /* shared_needle_zeta 9 */\n";
const TARGET_B_CRLF: &str =
    "标题 😀 shared_needle B 中文\r\n第二行 😀😀 shared_needle end B\r\nſhared_needle tail B\r\n";
const DENSE_FILE: &str = "densehit\n";

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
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

fn git_with_env(root: &Path, args: &[&str], env: &[(&str, &str)]) -> String {
    let mut command = Command::new("git");
    command.current_dir(root).args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} failed: {error}"));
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
    git(root, &["config", "user.name", FICTIONAL_AUTHOR]);
    git(root, &["config", "user.email", FICTIONAL_EMAIL]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.safecrlf", "false"]);
    git(root, &["config", "core.precomposeunicode", "false"]);
    git(root, &["config", "core.ignorecase", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all_at(root: &Path, message: &str, timestamp: u64) -> String {
    git(root, &["add", "-A"]);
    let date = format!("{timestamp} +0000");
    git_with_env(
        root,
        &["commit", "-q", "-m", message],
        &[("GIT_AUTHOR_DATE", &date), ("GIT_COMMITTER_DATE", &date)],
    );
    git(root, &["rev-parse", "HEAD"])
}

fn init_git_mount(
    root: &Path,
    mount: &str,
    branch: &str,
    timestamp: u64,
    files: &[(&str, &str)],
    message: &str,
) -> String {
    let mount_dir = root.join(mount);
    fs::create_dir_all(&mount_dir).unwrap();
    for (rel, content) in files {
        write(&mount_dir, rel, content);
    }
    git(&mount_dir, &["init", "-q"]);
    git(&mount_dir, &["config", "user.name", FICTIONAL_AUTHOR]);
    git(&mount_dir, &["config", "user.email", FICTIONAL_EMAIL]);
    git(&mount_dir, &["config", "core.autocrlf", "false"]);
    git(&mount_dir, &["config", "core.safecrlf", "false"]);
    git(&mount_dir, &["config", "core.precomposeunicode", "false"]);
    git(&mount_dir, &["config", "core.ignorecase", "false"]);
    git(&mount_dir, &["config", "core.quotepath", "false"]);
    git(&mount_dir, &["config", "commit.gpgsign", "false"]);
    git(
        &mount_dir,
        &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
    );
    git(&mount_dir, &["add", "."]);
    commit_all_at(&mount_dir, message, timestamp)
}

fn manifest_xml() -> String {
    let mut xml = String::from("<manifest>\n");
    for mount in ALL_MOUNTS {
        xml.push_str(&format!(
            "  <project name=\"shared/project\" path=\"{mount}\" revision=\"declared/{mount}\"/>\n"
        ));
    }
    xml.push_str("</manifest>\n");
    xml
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

fn budget_text(per_file: usize) -> String {
    let mut content = String::with_capacity(per_file);
    content.push_str("ab\n");
    let remaining = per_file - content.len();
    content.push_str(&"x".repeat(remaining));
    assert_eq!(content.len(), per_file);
    content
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

fn http_request_raw(port: u16, method: &str, path: &str, body: Option<&[u8]>) -> (u16, Vec<u8>) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let request = if let Some(bytes) = body {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            bytes.len()
        )
    } else {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
        )
    };
    stream.write_all(request.as_bytes()).unwrap();
    if let Some(bytes) = body {
        stream.write_all(bytes).unwrap();
    }
    stream.flush().unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let header_end = find_subsequence(&raw, b"\r\n\r\n").unwrap();
    let headers = String::from_utf8_lossy(&raw[..header_end]);
    let status = headers
        .split("\r\n")
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap();
    let mut chunked = false;
    let mut content_length = None;
    for line in headers.split("\r\n").skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim();
            if name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            } else if name == "content-length" {
                content_length = value.parse::<usize>().ok();
            }
        }
    }
    let mut body = raw[header_end + 4..].to_vec();
    if chunked {
        body = decode_chunked(&body);
    } else if let Some(length) = content_length {
        assert!(body.len() >= length, "truncated HTTP response");
        body.truncate(length);
    }
    (status, body)
}

fn http_get_raw(port: u16, path: &str) -> (u16, Vec<u8>, Value) {
    let (status, body) = http_request_raw(port, "GET", path, None);
    let value: Value = serde_json::from_slice(&body).unwrap();
    (status, body, value)
}

fn http_get(port: u16, path: &str) -> (u16, Value) {
    let (status, _, value) = http_get_raw(port, path);
    (status, value)
}

fn http_post_bytes(port: u16, path: &str, body: &[u8]) -> (u16, Vec<u8>, Value) {
    let (status, raw) = http_request_raw(port, "POST", path, Some(body));
    let value: Value = serde_json::from_slice(&raw).unwrap();
    (status, raw, value)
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

fn try_health_probe(port: u16) -> Option<(u16, Value)> {
    // Polling a newly spawned server can race before its listener is bound
    // (especially on Linux); treat connection refusal as not-ready instead of
    // panicking from http_get, then retry until the startup deadline.
    TcpStream::connect(("127.0.0.1", port)).ok()?;
    Some(http_get(port, "/api/v1/health"))
}

fn start_server(binary: &str, index: &Path, root: &Path, port: u16, snapshot_id: &str) -> Server {
    let child = Command::new(binary)
        .args(["serve", "-i"])
        .arg(index)
        .arg("-r")
        .arg(root)
        .args([
            "--snapshot",
            snapshot_id,
            "-p",
            &port.to_string(),
            "--bind",
            "127.0.0.1",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn xref serve");
    let mut server = Server(Some(child));
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(Some(status)) = server.0.as_mut().unwrap().try_wait() {
            panic!("xref serve exited early: {status}");
        }
        if let Some((status, body)) = try_health_probe(port) {
            if status == 200 && body["ready"] == true {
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

fn direct_search_path(args: &Value) -> String {
    let mut pairs: Vec<(&str, String)> = vec![
        (
            "snapshot_id",
            args["snapshot_id"].as_str().unwrap_or_default().to_string(),
        ),
        ("q", args["q"].as_str().unwrap_or_default().to_string()),
    ];
    if let Some(limit) = args.get("limit").and_then(Value::as_u64) {
        pairs.push(("limit", limit.to_string()));
    }
    if let Some(offset) = args.get("offset").and_then(Value::as_u64) {
        pairs.push(("offset", offset.to_string()));
    }
    if let Some(mount) = args.get("mount").and_then(Value::as_str) {
        pairs.push(("mount", mount.to_string()));
        pairs.push(("scope_evidence", "1".to_string()));
    }
    let query = pairs
        .iter()
        .map(|(key, value)| format!("{key}={}", percent_encode(value)))
        .collect::<Vec<_>>()
        .join("&");
    format!("/api/v1/search?{query}")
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
                "clientInfo": {"name": "mcp-context-search-mount-serve-test", "version": "1.0"}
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

/// Records complete raw HTTP requests (headers + body bytes) and forwards them
/// unchanged to the real loopback server, so tests can replay the exact bytes
/// emitted by the MCP adapter through a direct HTTP POST and compare raw
/// response evidence.
struct RecordingProxy {
    port: u16,
    requests: Arc<Mutex<Vec<Vec<u8>>>>,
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
                        client.set_read_timeout(Some(Duration::from_secs(30))).ok();
                        client.set_write_timeout(Some(Duration::from_secs(30))).ok();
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
                        let headers = String::from_utf8_lossy(&raw[..header_end]).to_string();
                        let content_length = headers
                            .lines()
                            .skip(1)
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                if name.trim().eq_ignore_ascii_case("content-length") {
                                    value.trim().parse::<usize>().ok()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(0);
                        let total = header_end + 4 + content_length;
                        while raw.len() < total {
                            match client.read(&mut buf) {
                                Ok(0) => break,
                                Ok(n) => raw.extend_from_slice(&buf[..n]),
                                Err(_) => break,
                            }
                        }
                        let forwarded = raw[..total.min(raw.len())].to_vec();
                        thread_requests.lock().unwrap().push(forwarded.clone());
                        let Ok(mut upstream) = TcpStream::connect(("127.0.0.1", target_port))
                        else {
                            continue;
                        };
                        upstream
                            .set_read_timeout(Some(Duration::from_secs(30)))
                            .ok();
                        upstream
                            .set_write_timeout(Some(Duration::from_secs(30)))
                            .ok();
                        if upstream.write_all(&forwarded).is_err() || upstream.flush().is_err() {
                            continue;
                        }
                        let mut response = Vec::new();
                        let mut rbuf = [0u8; 65536];
                        loop {
                            match upstream.read(&mut rbuf) {
                                Ok(0) => break,
                                Ok(n) => response.extend_from_slice(&rbuf[..n]),
                                Err(_) => break,
                            }
                        }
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

    fn requests(&self) -> Vec<Vec<u8>> {
        self.requests.lock().unwrap().clone()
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

struct CapturedRequest {
    method: String,
    target: String,
    headers: String,
    body: Vec<u8>,
    json: Value,
}

fn parse_captured_request(raw: &[u8]) -> CapturedRequest {
    let header_end = find_subsequence(raw, b"\r\n\r\n").expect("captured headers");
    let headers = String::from_utf8_lossy(&raw[..header_end]).to_string();
    let request_line = headers.lines().next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();
    let body = raw[header_end + 4..].to_vec();
    let content_length = headers
        .lines()
        .skip(1)
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.trim().eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    assert_eq!(content_length, body.len(), "captured body length");
    let json: Value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).expect("captured JSON body")
    };
    CapturedRequest {
        method,
        target,
        headers,
        body,
        json,
    }
}

fn mcp_context_call(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    args: &Value,
) -> (Value, CapturedRequest) {
    let before = proxy.requests().len();
    let result = client.call_tool("openxref_context", args.clone());
    let requests = proxy.requests();
    assert_eq!(
        requests.len(),
        before + 1,
        "each valid batch must send exactly one backend request: {}",
        requests.len() - before
    );
    let captured = parse_captured_request(requests.last().unwrap());
    assert_eq!(captured.method, "POST");
    assert_eq!(captured.target, "/api/v1/context");
    assert!(
        captured
            .headers
            .to_ascii_lowercase()
            .contains("content-type: application/json"),
        "POST must be application/json: {}",
        captured.headers
    );
    assert_eq!(captured.json, *args, "captured POST JSON field parity");
    let result = result["result"].clone();
    let content = result["content"].as_array().unwrap();
    assert_eq!(content.len(), 1, "{result}");
    let text_json: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        text_json, result["structuredContent"],
        "text/structured parity"
    );
    (result, captured)
}

fn assert_context_success_parity(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: u16,
    snapshot: &str,
    args: &Value,
) -> (Value, CapturedRequest) {
    let (result, captured) = mcp_context_call(client, proxy, args);
    assert_eq!(result["isError"], false, "{result}");
    let structured = result["structuredContent"].clone();
    assert_eq!(structured["snapshot_id"], snapshot);
    assert_eq!(structured["requested"]["items"], args["items"]);
    assert_eq!(
        structured["provenance"],
        json!({"endpoint": "/api/v1/context", "snapshot_id": snapshot})
    );
    // Replay the exact raw POST body the MCP adapter emitted through direct
    // HTTP; require field-for-field response parity and raw response_bytes
    // equality against the actual serialized HTTP response bytes.
    let (status, raw_response, direct) = http_post_bytes(port, "/api/v1/context", &captured.body);
    assert_eq!(status, 200, "{direct}");
    assert_eq!(
        serde_json::to_vec(&direct).unwrap(),
        raw_response,
        "direct response must equal canonical serialized JSON bytes"
    );
    assert_eq!(
        direct["response_bytes"].as_u64().unwrap() as usize,
        raw_response.len(),
        "response_bytes must equal real serialized HTTP response length"
    );
    assert_eq!(
        structured["response"], direct,
        "MCP context response must equal direct replay of captured POST bytes"
    );
    let work = &direct["work"];
    assert_eq!(
        structured["limits"],
        json!({
            "complete": direct["complete"],
            "partial_reason": direct["partial_reason"],
            "limit_status": direct["limit_status"],
            "response_bytes": direct["response_bytes"],
            "items_requested": work["items_requested"],
            "items_processed": work["items_processed"],
            "successful_items": work["successful_items"],
            "failed_items": work["failed_items"],
            "skipped_items": work["skipped_items"],
            "file_bytes_read": work["file_bytes_read"],
            "budget": work["budget"],
        })
    );
    (structured, captured)
}

fn assert_local_bad_request(client: &mut McpClient, proxy: &RecordingProxy, args: &Value) {
    let before = proxy.requests().len();
    let result = client.call_tool("openxref_context", args.clone());
    assert_eq!(
        proxy.requests().len(),
        before,
        "local invalid arguments must send zero backend requests: {args}"
    );
    let result = &result["result"];
    assert_eq!(result["isError"], true, "{args}: {result}");
    let error = &result["structuredContent"];
    assert_eq!(error["code"], "bad_request", "{args}: {result}");
    assert_eq!(error["retryable"], false, "{args}: {result}");
    assert!(error.get("response").is_none(), "{args}: {result}");
    assert_eq!(result["_meta"]["http_status"], 400, "{args}: {result}");
}

fn assert_search_item_direct_parity(port: u16, snapshot: &str, request_item: &Value, data: &Value) {
    let mount = request_item.get("mount").and_then(Value::as_str);
    let mut direct_args = json!({
        "snapshot_id": snapshot,
        "q": request_item["q"],
    });
    if let Some(limit) = request_item.get("limit") {
        direct_args["limit"] = limit.clone();
    }
    if let Some(mount) = mount {
        direct_args["mount"] = json!(mount);
    }
    let path = direct_search_path(&direct_args);
    let (status, direct) = http_get(port, &path);
    assert_eq!(status, 200, "{path}: {direct}");
    assert_eq!(data, &direct, "search item data vs direct GET {path}");
    let object = data.as_object().unwrap();
    match mount {
        Some(mount) => {
            assert_eq!(object.len(), 9, "{data}");
            assert_eq!(data["mount"], mount);
            assert_eq!(data["snapshot_id"], snapshot);
            for hit in data["hits"].as_array().unwrap() {
                let hit_path = hit["path"].as_str().unwrap();
                assert!(
                    hit_path == mount
                        || hit_path
                            .strip_prefix(mount)
                            .is_some_and(|rest| rest.starts_with('/')),
                    "hit path {hit_path:?} must be under mount {mount:?}"
                );
            }
        }
        None => {
            assert_eq!(object.len(), 8, "{data}");
            assert!(data.get("mount").is_none(), "{data}");
            assert_eq!(data["snapshot_id"], snapshot);
        }
    }
}

fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (index, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(index + 1);
        }
    }
    starts
}

fn hit_from_bytes(path: &str, content: &str, start: usize, end: usize) -> Value {
    let bytes = content.as_bytes();
    assert!(start < end && end <= bytes.len());
    assert!(content.is_char_boundary(start));
    assert!(content.is_char_boundary(end));
    let starts = line_starts(content);
    let line_idx = match starts.binary_search(&start) {
        Ok(index) => index,
        Err(index) => index.saturating_sub(1),
    };
    let line_start = starts[line_idx];
    let line_end = starts.get(line_idx + 1).copied().unwrap_or(content.len());
    let line_text = content[line_start..line_end].trim_end_matches(['\n', '\r']);
    let match_end_in_line = end
        .min(line_end)
        .saturating_sub(line_start)
        .min(line_text.len());
    let start_in_line = start - line_start;
    let start_character = content[line_start..start].encode_utf16().count() as u64;
    let end_character = content[line_start..end].encode_utf16().count() as u64;
    let highlight_start = line_text[..start_in_line].encode_utf16().count() as u64;
    let highlight_end = line_text[..match_end_in_line].encode_utf16().count() as u64;
    json!({
        "path": path,
        "kind": "match",
        "text": line_text,
        "start_byte": start as u64,
        "end_byte": end as u64,
        "start_line": line_idx as u64,
        "start_character": start_character,
        "end_line": line_idx as u64,
        "end_character": end_character,
        "highlight_start": highlight_start,
        "highlight_end": highlight_end,
    })
}

fn oracle_literal_hits(
    blobs: &[(String, String)],
    literal: &str,
    case_sensitive: bool,
    allowed: impl Fn(&str) -> bool,
) -> Vec<Value> {
    assert!(!literal.is_empty());
    let mut out = Vec::new();
    let needles: Vec<String> = if !case_sensitive && literal.strip_prefix('s').is_some() {
        vec![
            literal.to_string(),
            format!("ſ{}", literal.strip_prefix('s').unwrap_or("")),
        ]
    } else {
        vec![literal.to_string()]
    };
    for (path, content) in blobs {
        if !allowed(path) {
            continue;
        }
        let mut matches: Vec<(usize, usize)> = Vec::new();
        for needle in &needles {
            let mut from = 0usize;
            while let Some(relative) = content[from..].find(needle) {
                let start = from + relative;
                let end = start + needle.len();
                matches.push((start, end));
                from = end;
            }
        }
        matches.sort_unstable();
        matches.dedup();
        for (start, end) in matches {
            out.push(hit_from_bytes(path, content, start, end));
        }
    }
    out.sort_by(|a, b| {
        a["path"]
            .as_str()
            .cmp(&b["path"].as_str())
            .then(a["start_line"].as_u64().cmp(&b["start_line"].as_u64()))
            .then(
                a["start_character"]
                    .as_u64()
                    .cmp(&b["start_character"].as_u64()),
            )
    });
    out
}

struct Fixture {
    _base: tempfile::TempDir,
    root: PathBuf,
    idx: PathBuf,
    generation_a: String,
    generation_b: String,
    commits_a: BTreeMap<&'static str, String>,
    commits_b: BTreeMap<&'static str, String>,
}

impl Fixture {
    fn new() -> Self {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("workspace");
        let idx = base.path().join("index");
        fs::create_dir_all(&root).unwrap();
        write(&root, ".repo/manifest.xml", &manifest_xml());

        let parent_dir = root.join(MOUNT_PARENT);
        let _ = init_git_mount(
            &root,
            MOUNT_PARENT,
            "actual-a",
            1700000100,
            &[("src/same.c", A_SAME)],
            "parent initial",
        );
        let nested_a = init_git_mount(
            &root,
            MOUNT_NESTED,
            "actual-tools",
            1700000101,
            &[("src/same.c", NESTED_SAME)],
            "nested initial",
        );
        git(&parent_dir, &["add", "tools"]);
        let parent_a = commit_all_at(&parent_dir, "record nested tools gitlink", 1700000102);
        let sibling_a = init_git_mount(
            &root,
            MOUNT_SIBLING,
            "actual-a2",
            1700000103,
            &[("src/same.c", SIBLING_SAME)],
            "sibling initial",
        );
        let nfc_a = init_git_mount(
            &root,
            MOUNT_NFC,
            "actual-target",
            1700000105,
            &[
                ("src/same.c", TARGET_A_SAME),
                ("src/crlf_unicode.txt", TARGET_A_CRLF),
                ("src/dense.txt", &DENSE_FILE.repeat(501)),
            ],
            "target initial",
        );
        let nfd_a = init_git_mount(
            &root,
            MOUNT_NFD,
            "actual-nfd",
            1700000106,
            &[("src/nfd.c", NFD_SAME)],
            "nfd initial",
        );
        let one_mib = budget_text(1024 * 1024);
        let two_mib = budget_text(2 * 1024 * 1024);
        let budget_a = init_git_mount(
            &root,
            MOUNT_BUDGET,
            "actual-budget",
            1700000107,
            &[
                ("src/one.txt", &one_mib),
                ("src/big_a.txt", &two_mib),
                ("src/big_b.txt", &two_mib),
            ],
            "budget initial",
        );

        let report = build_index(&IndexOptions::new(&root, &idx)).unwrap();
        assert!(!report.noop);
        let generation_a = report.generation.clone();
        let mut commits_a = BTreeMap::new();
        commits_a.insert(MOUNT_PARENT, parent_a);
        commits_a.insert(MOUNT_NESTED, nested_a);
        commits_a.insert(MOUNT_SIBLING, sibling_a);
        commits_a.insert(MOUNT_NFC, nfc_a);
        commits_a.insert(MOUNT_NFD, nfd_a);
        commits_a.insert(MOUNT_BUDGET, budget_a);

        let target = root.join(MOUNT_NFC);
        write(&target, "src/same.c", TARGET_B_SAME);
        write(&target, "src/b_only.c", TARGET_B_ONLY);
        write(&target, "src/crlf_unicode.txt", TARGET_B_CRLF);
        let nfc_b = commit_all_at(&target, "target B", 1700000300);
        let report_b = build_index(&IndexOptions::new(&root, &idx)).unwrap();
        assert!(!report_b.noop);
        let generation_b = report_b.generation.clone();
        let mut commits_b = commits_a.clone();
        commits_b.insert(MOUNT_NFC, nfc_b);
        Self {
            _base: base,
            root,
            idx,
            generation_a,
            generation_b,
            commits_a,
            commits_b,
        }
    }

    fn mount_dir(&self, mount: &str) -> PathBuf {
        self.root.join(mount)
    }

    fn commit_for(&self, mount: &str, generation: &str) -> String {
        if generation == self.generation_a {
            self.commits_a.get(mount).unwrap().clone()
        } else {
            assert_eq!(generation, self.generation_b);
            self.commits_b.get(mount).unwrap().clone()
        }
    }

    fn blobs(&self, generation: &str) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let mounts: &[(&str, &[&str])] = &[
            (MOUNT_PARENT, &["src/same.c"]),
            (MOUNT_NESTED, &["src/same.c"]),
            (MOUNT_SIBLING, &["src/same.c"]),
            (
                MOUNT_NFC,
                &[
                    "src/same.c",
                    "src/b_only.c",
                    "src/crlf_unicode.txt",
                    "src/dense.txt",
                ],
            ),
            (MOUNT_NFD, &["src/nfd.c"]),
        ];
        for (mount, paths) in mounts {
            let commit = self.commit_for(mount, generation);
            let dir = self.mount_dir(mount);
            for rel in *paths {
                let spec = format!("{commit}:{rel}");
                let probe = Command::new("git")
                    .current_dir(&dir)
                    .args(["-c", "core.quotepath=false", "cat-file", "-e", &spec])
                    .output()
                    .unwrap();
                if !probe.status.success() {
                    continue;
                }
                let bytes = git_output(&dir, &["show", &spec]);
                let text = String::from_utf8(bytes).expect("fixture blobs are UTF-8");
                out.push((format!("{mount}/{rel}"), text));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }
}

fn owner_from_fixture_catalog(path: &str) -> Option<&'static str> {
    let mut mounts: Vec<&'static str> = ALL_MOUNTS.to_vec();
    mounts.sort_by_key(|mount| std::cmp::Reverse(mount.len()));
    mounts.into_iter().find(|mount| {
        path == *mount
            || path
                .strip_prefix(mount)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

fn assert_required_tools_and_context_schema(client: &mut McpClient) {
    let listed = client.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 29);
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec![
            "openxref_workspace",
            "openxref_file",
            "openxref_xref",
            "openxref_refs",
            "openxref_relationships",
            "openxref_search",
            "openxref_search_ast",
            "openxref_search_literal",
            "openxref_context",
            "openxref_symbols_qualified",
            "openxref_symbols_location",
            "openxref_symbols_prefix",
            "openxref_symbols_prefix_pages",
            "openxref_file_find",
            "openxref_file_blame",
            "openxref_file_history",
            "openxref_file_diff",
            "openxref_directory_history",
            "openxref_file_history_pages",
            "openxref_directory_history_pages",
            "openxref_include",
            "openxref_file_symbols",
            "openxref_symbols_substring",
            "openxref_files_basename",
            "openxref_symbol_details",
            "openxref_relationship_neighborhood",
            "openxref_mount_file_diff",
            "openxref_mount_file_history",
            "openxref_mount_file_blame",
        ]
    );
    let context_tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_context")
        .unwrap();
    let branches = context_tool["inputSchema"]["properties"]["items"]["items"]["oneOf"]
        .as_array()
        .unwrap();
    let kinds: Vec<&str> = branches
        .iter()
        .map(|branch| branch["properties"]["kind"]["const"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        vec![
            "file",
            "xref",
            "refs",
            "relationships",
            "search",
            "symbol_location",
            "relationship_neighborhood",
            "symbol_details",
        ]
    );
    let search_branch = branches
        .iter()
        .find(|branch| branch["properties"]["kind"]["const"] == "search")
        .unwrap();
    assert_eq!(search_branch["required"], json!(["kind", "q"]));
    assert_eq!(search_branch["additionalProperties"], false);
    let props = search_branch["properties"].as_object().unwrap();
    let mut prop_names: Vec<&str> = props.keys().map(String::as_str).collect();
    prop_names.sort_unstable();
    assert_eq!(prop_names, vec!["kind", "limit", "mount", "q"]);
    assert_eq!(props["mount"]["type"], "string");
    assert!(props["mount"].get("minLength").is_none());
    assert!(props["mount"].get("maxLength").is_none());
    let context_description = context_tool["description"].as_str().unwrap();
    for needle in [
        "optional omitted-only literal string mount",
        "strict legacy eight-field",
        "closed nine-field",
        "per request index/kind/pin",
        "zero backend request",
        "no second request",
    ] {
        assert!(
            context_description.contains(needle),
            "{needle}: {context_description}"
        );
    }
}

#[test]
fn mcp_context_search_mount_real_git_ab_stdio_tcp_proxy_budgets_and_errors() {
    let _serial = SERIAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let fx = Fixture::new();
    let gen_a = fx.generation_a.clone();
    let gen_b = fx.generation_b.clone();
    let blobs_a = fx.blobs(&gen_a);
    let blobs_b = fx.blobs(&gen_b);
    let oracle_a_nfc = oracle_literal_hits(&blobs_a, "shared_needle", false, |path| {
        owner_from_fixture_catalog(path) == Some(MOUNT_NFC)
    });
    let oracle_b_nfc = oracle_literal_hits(&blobs_b, "shared_needle", false, |path| {
        owner_from_fixture_catalog(path) == Some(MOUNT_NFC)
    });
    assert!(!oracle_a_nfc.is_empty());
    assert!(!oracle_b_nfc.is_empty());

    // 子集索引（仅选中嵌套 mount 与 NFC mount）以及 legacy 单仓索引。
    let subset_index = fx._base.path().join("index-subset");
    let mut subset_opts = IndexOptions::new(&fx.root, &subset_index);
    subset_opts.selected_mounts = Some(vec![MOUNT_NESTED.to_string(), MOUNT_NFC.to_string()]);
    let subset_gen = build_index(&subset_opts).unwrap().generation;

    let legacy_root = fx._base.path().join("legacy repo 空格");
    let legacy_index = fx._base.path().join("legacy index 目录");
    init_repo(&legacy_root);
    write(
        &legacy_root,
        "src/main.c",
        "int legacy(void) { return 1; } /* shared_needle */\n",
    );
    let _ = commit_all_at(&legacy_root, "legacy fictional", 1700000200);
    let legacy_gen = build_generation(&legacy_root, &legacy_index);

    // live dirty/untracked 内容写入索引 B 之后，固定快照不得泄漏。
    let nfc_dir = fx.mount_dir(MOUNT_NFC);
    write(
        &nfc_dir,
        "src/dirty_scope_only.txt",
        "dirty_scope_only shared_needle\n",
    );
    write(
        &nfc_dir,
        "src/b_only.c",
        "DIRTY_LIVE_MARKER int dirty_live(void) { return 999; } /* shared_needle */\n",
    );

    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let server_a = start_server(binary, &fx.idx, &fx.root, port_a, &gen_a);
    let proxy_a = RecordingProxy::start(port_a);
    let mut client_a = McpClient::start(binary, &proxy_a.url());
    let init_a = client_a.init();
    let instructions = init_a["result"]["instructions"].as_str().unwrap();
    for needle in [
        "openxref_context",
        "optional omitted-only literal string mount",
        "strict nine-field",
        "strict legacy eight-field",
        "per request index/kind/pin",
        "old server whole-batch 400",
    ] {
        assert!(instructions.contains(needle), "{needle}: {instructions}");
    }

    let port_b = free_port();
    let server_b = start_server(binary, &fx.idx, &fx.root, port_b, &gen_b);
    let proxy_b = RecordingProxy::start(port_b);
    let mut client_b = McpClient::start(binary, &proxy_b.url());
    client_b.init();

    let port_subset = free_port();
    let server_subset = start_server(binary, &subset_index, &fx.root, port_subset, &subset_gen);
    let proxy_subset = RecordingProxy::start(port_subset);
    let mut client_subset = McpClient::start(binary, &proxy_subset.url());
    client_subset.init();

    let port_legacy = free_port();
    let server_legacy = start_server(
        binary,
        &legacy_index,
        &legacy_root,
        port_legacy,
        &legacy_gen,
    );
    let proxy_legacy = RecordingProxy::start(port_legacy);
    let mut client_legacy = McpClient::start(binary, &proxy_legacy.url());
    client_legacy.init();

    assert_required_tools_and_context_schema(&mut client_a);

    // Local invalid search mount/extra fields: both normal and exact_path
    // raw-forwarding parsers reject identically as typed 400 with zero POST.
    let huge_limit: Value = serde_json::from_str("18446744073709551616").unwrap();
    let invalid_items = vec![
        json!({"kind": "search", "q": "shared_needle", "mount": null}),
        json!({"kind": "search", "q": "shared_needle", "mount": true}),
        json!({"kind": "search", "q": "shared_needle", "mount": 7}),
        json!({"kind": "search", "q": "shared_needle", "mount": 1.5}),
        json!({"kind": "search", "q": "shared_needle", "mount": []}),
        json!({"kind": "search", "q": "shared_needle", "mount": {}}),
        json!({"kind": "search", "q": "shared_needle", "mount": "a", "offset": 1}),
        json!({"kind": "search", "q": "shared_needle", "mount": "a", "cursor": "x"}),
        json!({"kind": "search", "q": "shared_needle", "mount": "a", "snapshot_id": gen_a}),
        json!({"kind": "search", "q": "shared_needle", "mount": "a", "root": "/tmp"}),
        json!({"kind": "search", "q": "shared_needle", "mount": "a", "pin": gen_a}),
        json!({"kind": "search", "q": "shared_needle", "mount": "a", "extra": 1}),
        json!({"kind": "search", "q": "shared_needle", "mount": "a", "limit": -1}),
        json!({"kind": "search", "q": "shared_needle", "mount": "a", "limit": huge_limit}),
    ];
    for invalid_item in &invalid_items {
        assert_local_bad_request(
            &mut client_a,
            &proxy_a,
            &json!({"snapshot_id": gen_a, "items": [invalid_item]}),
        );
        assert_local_bad_request(
            &mut client_a,
            &proxy_a,
            &json!({
                "snapshot_id": gen_a,
                "items": [
                    {"kind": "refs", "symbol_id": 1, "exact_path": "a/src/same.c", "cursor": "refs1:raw"},
                    invalid_item
                ]
            }),
        );
    }
    assert!(
        proxy_a.requests().is_empty(),
        "local invalid mounts/extra fields must send zero POSTs"
    );

    // Mixed scoped/unscoped batch on fixed B: one POST, raw mount literals
    // forwarded byte-for-byte, per-item data equals direct HTTP GET (and raw
    // Git blob oracle for NFC A/B), direct raw replay parity, no auto GET.
    let mixed_args = json!({
        "snapshot_id": gen_b,
        "items": [
            {"kind": "search", "q": "shared_needle", "limit": 2},
            {"kind": "search", "q": "shared_needle", "limit": 2, "mount": MOUNT_PARENT},
            {"kind": "search", "q": "shared_needle", "limit": 2, "mount": MOUNT_NESTED},
            {"kind": "search", "q": "shared_needle", "limit": 2, "mount": MOUNT_SIBLING},
            {"kind": "search", "q": "shared_needle", "limit": 2, "mount": MOUNT_NFC},
            {"kind": "search", "q": "shared_needle", "limit": 2, "mount": MOUNT_NFD},
            {"kind": "search", "q": "no_such_mount_needle_xyz", "limit": 5, "mount": MOUNT_NFC},
            {"kind": "search", "q": "dirty_scope_only", "limit": 5, "mount": MOUNT_NFC}
        ]
    });
    let (mixed, mixed_captured) =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &gen_b, &mixed_args);
    let mixed_body_text = std::str::from_utf8(&mixed_captured.body).unwrap();
    for literal in [
        MOUNT_PARENT,
        MOUNT_NESTED,
        MOUNT_SIBLING,
        MOUNT_NFC,
        MOUNT_NFD,
    ] {
        assert!(
            mixed_body_text.contains(&serde_json::to_string(literal).unwrap()),
            "mount literal {literal:?} must be forwarded unchanged: {mixed_body_text}"
        );
    }
    let mixed_out = mixed["response"]["items"].as_array().unwrap();
    assert_eq!(mixed_out.len(), 8);
    for (index, request_item) in mixed_args["items"].as_array().unwrap().iter().enumerate() {
        assert_eq!(mixed_out[index]["index"], index);
        assert_eq!(mixed_out[index]["kind"], "search");
        assert_eq!(mixed_out[index]["ok"], true, "{}", mixed_out[index]);
        assert_search_item_direct_parity(port_b, &gen_b, request_item, &mixed_out[index]["data"]);
    }
    assert_eq!(
        mixed_out[4]["data"]["hits"],
        json!(oracle_b_nfc[..2]),
        "NFC scoped hits must match raw Git blob oracle"
    );
    assert_eq!(mixed_out[4]["data"]["mount"], MOUNT_NFC);
    assert_eq!(
        mixed_out[5]["data"]["hits"][0]["path"],
        "z cafe\u{0301}+50% 空格/src/nfd.c"
    );
    for index in [6usize, 7] {
        assert_eq!(mixed_out[index]["data"]["hits"], json!([]));
        assert_eq!(mixed_out[index]["data"]["mount"], MOUNT_NFC);
        assert_eq!(mixed_out[index]["data"]["complete"], true);
    }
    assert_eq!(mixed["response"]["work"]["search_items_ok"], 8);
    assert_eq!(mixed["response"]["work"]["successful_items"], 8);
    assert_eq!(mixed["response"]["work"]["failed_items"], 0);
    assert_eq!(mixed["response"]["work"]["skipped_items"], 0);
    assert_eq!(mixed["response"]["complete"], true);
    assert!(
        proxy_b
            .requests()
            .last()
            .map(|raw| parse_captured_request(raw).target == "/api/v1/context")
            .unwrap(),
        "mixed batch must stay one POST with no auto GET/continuation"
    );

    // Generation A raw Git blob oracle parity for NFC mount (including UTF-16
    // CRLF line/character coordinates) and direct HTTP parity.
    let a_nfc_args = json!({
        "snapshot_id": gen_a,
        "items": [{"kind": "search", "q": "shared_needle", "limit": 100, "mount": MOUNT_NFC}]
    });
    let (a_nfc, _) =
        assert_context_success_parity(&mut client_a, &proxy_a, port_a, &gen_a, &a_nfc_args);
    assert_eq!(
        a_nfc["response"]["items"][0]["data"]["hits"],
        json!(oracle_a_nfc)
    );
    let crlf_hit = a_nfc["response"]["items"][0]["data"]["hits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|hit| {
            hit["path"] == format!("{MOUNT_NFC}/src/crlf_unicode.txt") && hit["start_line"] == 1
        })
        .expect("CRLF second-line hit");
    assert_eq!(crlf_hit["text"], "第二行 😀😀 shared_needle end");
    assert_eq!(crlf_hit["start_character"], 9);

    // Dense 500/501-hit file: context first page carries mount scope and
    // explicit next_offset, continuation stays explicit standalone
    // openxref_search GET (offset 400/500), and context never auto-pages.
    let dense_args = json!({
        "snapshot_id": gen_b,
        "items": [{
            "kind": "search",
            "q": "densehit",
            "limit": 200,
            "mount": MOUNT_NFC
        }]
    });
    let (dense, dense_captured) =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &gen_b, &dense_args);
    let dense_data = &dense["response"]["items"][0]["data"];
    assert_eq!(dense_data["hits"].as_array().unwrap().len(), 200);
    assert_eq!(dense_data["truncated"], true);
    assert_eq!(dense_data["complete"], false);
    assert_eq!(dense_data["next_offset"], 200);
    assert_eq!(dense_data["mount"], MOUNT_NFC);
    assert!(dense_data["hits"]
        .as_array()
        .unwrap()
        .iter()
        .all(|hit| hit["path"] == format!("{MOUNT_NFC}/src/dense.txt")));
    assert_eq!(dense_captured.target, "/api/v1/context");
    let dense_page1_args = json!({
        "snapshot_id": gen_b,
        "q": "densehit",
        "limit": 100,
        "offset": 400,
        "mount": MOUNT_NFC
    });
    let dense_page1_path = direct_search_path(&dense_page1_args);
    let before_dense_get = proxy_b.requests().len();
    let dense_page1 = client_b.call_tool("openxref_search", dense_page1_args);
    assert_eq!(dense_page1["result"]["isError"], false, "{dense_page1}");
    assert_eq!(proxy_b.requests().len(), before_dense_get + 1);
    let captured_get = parse_captured_request(proxy_b.requests().last().unwrap());
    assert_eq!(captured_get.method, "GET");
    assert_eq!(captured_get.target, dense_page1_path);
    let (dense_page1_status, dense_page1_direct) = http_get(port_b, &dense_page1_path);
    assert_eq!(dense_page1_status, 200, "{dense_page1_direct}");
    assert_eq!(
        dense_page1["result"]["structuredContent"]["response"],
        dense_page1_direct
    );
    assert_eq!(dense_page1_direct["hits"].as_array().unwrap().len(), 100);
    assert_eq!(dense_page1_direct["truncated"], true);
    assert_eq!(dense_page1_direct["complete"], false);
    assert_eq!(dense_page1_direct["next_offset"], Value::Null);
    assert_eq!(dense_page1_direct["mount"], MOUNT_NFC);
    let dense_tail_args = json!({
        "snapshot_id": gen_b,
        "q": "densehit",
        "limit": 100,
        "offset": 500,
        "mount": MOUNT_NFC
    });
    let dense_tail_path = direct_search_path(&dense_tail_args);
    let before_dense_tail = proxy_b.requests().len();
    let dense_tail = client_b.call_tool("openxref_search", dense_tail_args);
    assert_eq!(dense_tail["result"]["isError"], false, "{dense_tail}");
    assert_eq!(proxy_b.requests().len(), before_dense_tail + 1);
    let (dense_tail_status, dense_tail_direct) = http_get(port_b, &dense_tail_path);
    assert_eq!(dense_tail_status, 200, "{dense_tail_direct}");
    assert_eq!(
        dense_tail["result"]["structuredContent"]["response"],
        dense_tail_direct
    );
    assert_eq!(dense_tail_direct["hits"], json!([]));
    assert_eq!(dense_tail_direct["truncated"], true);
    assert_eq!(dense_tail_direct["complete"], false);
    assert_eq!(dense_tail_direct["next_offset"], Value::Null);
    assert_eq!(dense_tail_direct["mount"], MOUNT_NFC);

    // Unknown/empty/unselected/legacy/query/limit item-local errors preserve
    // legal siblings, response_bytes/work/search_items_ok and never fabricate
    // scope evidence for failed items.
    let item_error_args = json!({
        "snapshot_id": gen_b,
        "items": [
            {"kind": "search", "q": "shared_needle", "limit": 1, "mount": MOUNT_NFC},
            {"kind": "search", "q": "shared_needle", "mount": ""},
            {"kind": "search", "q": "shared_needle", "mount": "a/"},
            {"kind": "search", "q": "shared_needle", "mount": "missing"},
            {"kind": "search", "q": "shared_needle", "mount": "shared/project"},
            {"kind": "search", "q": "shared_needle", "mount": "z cafe\u{0301}+100% 空格"},
            {"kind": "search", "q": "shared_needle", "limit": 1},
            {"kind": "search", "q": "shared_needle", "limit": 1, "mount": MOUNT_NFC},
            {"kind": "search", "q": "", "mount": MOUNT_NFC},
            {"kind": "search", "q": "shared_needle", "limit": 0, "mount": MOUNT_NFC},
            {"kind": "search", "q": "shared_needle", "mount": "missing %2B+% 空格"}
        ]
    });
    let (item_errors, item_errors_captured) =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &gen_b, &item_error_args);
    assert!(
        std::str::from_utf8(&item_errors_captured.body)
            .unwrap()
            .contains("\"missing %2B+% 空格\""),
        "mount literal %2B+/+% must be forwarded byte-literally"
    );
    let err_out = item_errors["response"]["items"].as_array().unwrap();
    assert_eq!(err_out.len(), 11);
    for (index, expected_code) in [
        (1usize, "bad_request"),
        (2, "bad_request"),
        (3, "not_found"),
        (4, "not_found"),
        (5, "not_found"),
        (8, "bad_request"),
        (9, "bad_request"),
        (10, "not_found"),
    ] {
        assert_eq!(err_out[index]["ok"], false, "{index}: {}", err_out[index]);
        assert_eq!(
            err_out[index]["error"]["code"], expected_code,
            "{index}: {}",
            err_out[index]
        );
        assert_eq!(err_out[index]["error"]["retryable"], false);
        assert!(
            err_out[index].get("data").is_none(),
            "error item must not carry data: {}",
            err_out[index]
        );
    }
    for index in [0usize, 6, 7] {
        assert_eq!(err_out[index]["ok"], true, "{index}: {}", err_out[index]);
        assert_search_item_direct_parity(
            port_b,
            &gen_b,
            &item_error_args["items"][index],
            &err_out[index]["data"],
        );
    }
    assert_eq!(err_out[7]["data"]["hits"].as_array().unwrap().len(), 1);
    assert_eq!(err_out[7]["data"]["next_offset"], 1);
    assert_eq!(err_out[7]["data"]["complete"], false);
    assert_eq!(item_errors["response"]["work"]["search_items_ok"], 3);
    assert_eq!(item_errors["response"]["work"]["successful_items"], 3);
    assert_eq!(item_errors["response"]["work"]["failed_items"], 8);
    assert_eq!(item_errors["response"]["work"]["skipped_items"], 0);
    assert_eq!(item_errors["response"]["complete"], true);

    // Subset server: selected mount succeeds, unselected mount is item-local
    // 404 not_found preserving siblings; legacy single-repo server: explicit
    // mount is item-local 409 mount_search_catalog_unavailable preserving
    // unscoped old 8-field sibling.
    let subset_args = json!({
        "snapshot_id": subset_gen,
        "items": [
            {"kind": "search", "q": "shared_needle", "mount": MOUNT_NFC},
            {"kind": "search", "q": "shared_needle", "mount": MOUNT_PARENT}
        ]
    });
    let (subset_out, _) = assert_context_success_parity(
        &mut client_subset,
        &proxy_subset,
        port_subset,
        &subset_gen,
        &subset_args,
    );
    let subset_items = subset_out["response"]["items"].as_array().unwrap();
    assert_eq!(subset_items[0]["ok"], true);
    assert_eq!(subset_items[0]["data"]["mount"], MOUNT_NFC);
    assert_eq!(subset_items[1]["ok"], false);
    assert_eq!(subset_items[1]["error"]["code"], "not_found");
    assert!(subset_items[1].get("data").is_none());
    assert_eq!(subset_out["response"]["work"]["search_items_ok"], 1);
    let legacy_args = json!({
        "snapshot_id": legacy_gen,
        "items": [
            {"kind": "search", "q": "shared_needle", "mount": MOUNT_PARENT},
            {"kind": "search", "q": "shared_needle"}
        ]
    });
    let (legacy_out, _) = assert_context_success_parity(
        &mut client_legacy,
        &proxy_legacy,
        port_legacy,
        &legacy_gen,
        &legacy_args,
    );
    let legacy_items = legacy_out["response"]["items"].as_array().unwrap();
    assert_eq!(legacy_items[0]["ok"], false);
    assert_eq!(
        legacy_items[0]["error"]["code"],
        "mount_search_catalog_unavailable"
    );
    assert!(legacy_items[0].get("data").is_none());
    assert_eq!(legacy_items[1]["ok"], true);
    assert_eq!(legacy_items[1]["data"].as_object().unwrap().len(), 8);
    assert!(legacy_items[1]["data"].get("mount").is_none());
    assert_eq!(legacy_out["response"]["work"]["search_items_ok"], 1);

    // Batch-level wrong pin keeps typed 409 snapshot_mismatch with re-pin hint
    // and one POST; no downgrade/fallback.
    let wrong_pin_args = json!({
        "snapshot_id": gen_a,
        "items": [{"kind": "search", "q": "shared_needle", "mount": MOUNT_NFC}]
    });
    let before_wrong = proxy_b.requests().len();
    let wrong_pin = client_b.call_tool("openxref_context", wrong_pin_args.clone());
    assert_eq!(proxy_b.requests().len(), before_wrong + 1);
    let wrong_captured = parse_captured_request(proxy_b.requests().last().unwrap());
    let (wrong_status, _, wrong_direct) =
        http_post_bytes(port_b, "/api/v1/context", &wrong_captured.body);
    assert_eq!(wrong_status, 409, "{wrong_direct}");
    assert_eq!(wrong_pin["result"]["isError"], true, "{wrong_pin}");
    assert_eq!(wrong_pin["result"]["structuredContent"], wrong_direct);
    assert_eq!(wrong_direct["code"], "snapshot_mismatch");
    assert!(wrong_direct.get("items").is_none());
    assert_eq!(wrong_pin["result"]["_meta"]["http_status"], 409);
    assert!(wrong_pin["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));

    // Exact_path cursor + large signed i64 regression batch in the same single
    // POST as a scoped search item: raw cursor/i64 values forwarded unchanged,
    // search success and item-local siblings preserved, direct replay parity.
    let (sym_status, syms) = http_get(
        port_b,
        &format!(
            "/api/v1/symbols?name=mount_a&role=definition&snapshot_id={}",
            percent_encode(&gen_b)
        ),
    );
    assert_eq!(sym_status, 200, "{syms}");
    let symbol_id = syms["symbols"][0]["symbol_id"]
        .as_i64()
        .expect("mount_a symbol id");
    let big_negative = i64::MIN;
    let big_positive = i64::MAX;
    let exact_first_args = json!({
        "snapshot_id": gen_b,
        "items": [
            {
                "kind": "refs",
                "symbol_id": symbol_id,
                "exact_path": "a/src/same.c",
                "limit": 2
            },
            {"kind": "search", "q": "shared_needle", "limit": 1, "mount": MOUNT_NFC},
            {"kind": "symbol_location", "symbol_id": big_negative},
            {"kind": "symbol_location", "symbol_id": big_positive}
        ]
    });
    let (exact_first, exact_first_captured) =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &gen_b, &exact_first_args);
    let exact_first_body = std::str::from_utf8(&exact_first_captured.body).unwrap();
    for raw in [
        "-9223372036854775808",
        "9223372036854775807",
        "\"exact_path\":\"a/src/same.c\"",
    ] {
        assert!(exact_first_body.contains(raw), "{raw}: {exact_first_body}");
    }
    assert_eq!(
        exact_first["response"]["items"][1]["data"]["mount"],
        MOUNT_NFC
    );
    let continuation_cursor = exact_first["response"]["items"][0]["data"]
        .get("next_cursor")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| "refs1:raw-token".to_string());
    let exact_cursor_args = json!({
        "snapshot_id": gen_b,
        "items": [
            {
                "kind": "refs",
                "symbol_id": symbol_id,
                "exact_path": "a/src/same.c",
                "limit": 2,
                "cursor": continuation_cursor
            },
            {"kind": "search", "q": "shared_needle", "limit": 1, "mount": MOUNT_NFC},
            {"kind": "symbol_location", "symbol_id": big_positive}
        ]
    });
    let (exact_cursor, exact_cursor_captured) =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &gen_b, &exact_cursor_args);
    let exact_cursor_body = std::str::from_utf8(&exact_cursor_captured.body).unwrap();
    assert!(
        exact_cursor_body.contains(&serde_json::to_string(&continuation_cursor).unwrap()),
        "exact cursor must be forwarded unchanged: {exact_cursor_body}"
    );
    assert!(exact_cursor_body.contains("9223372036854775807"));
    assert_eq!(
        exact_cursor["response"]["items"][1]["data"]["mount"],
        MOUNT_NFC
    );

    // 8 MiB real shared budget batch A: 7 x 1 MiB scoped short-literal no-hit
    // scans (7 MiB) then a hit item scans 1 MiB to the exact 8 MiB cap; its
    // coordinate render read is rejected but the scan remains billed; tail
    // item is skipped and no automatic continuation/retry occurs.
    let mut budget_no_hit_items: Vec<Value> = (0..7)
        .map(|_| {
            json!({
                "kind": "search",
                "q": "file:one.txt zz",
                "mount": MOUNT_BUDGET
            })
        })
        .collect();
    budget_no_hit_items.push(json!({
        "kind": "search",
        "q": "file:one.txt ab",
        "mount": MOUNT_BUDGET
    }));
    budget_no_hit_items.push(json!({
        "kind": "search",
        "q": "file:one.txt ab",
        "mount": MOUNT_BUDGET
    }));
    let budget_args = json!({
        "snapshot_id": gen_b,
        "items": budget_no_hit_items
    });
    let (budget, _) =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &gen_b, &budget_args);
    let budget_response = &budget["response"];
    assert_eq!(budget_response["complete"], false, "{budget_response}");
    assert_eq!(
        budget_response["limit_status"]["kind"], "request_work_bytes",
        "{budget_response}"
    );
    assert_eq!(
        budget_response["limit_status"]["limit"],
        8 * 1024 * 1024,
        "{budget_response}"
    );
    assert_eq!(
        budget_response["limit_status"]["used"],
        8 * 1024 * 1024,
        "{budget_response}"
    );
    assert_eq!(
        budget_response["work"]["file_bytes_read"],
        8 * 1024 * 1024,
        "{budget_response}"
    );
    let budget_out = budget_response["items"].as_array().unwrap();
    assert_eq!(budget_out.len(), 9);
    for (index, item) in budget_out.iter().enumerate().take(7) {
        assert_eq!(item["ok"], true, "{index}: {item}");
        assert_eq!(item["data"]["hits"], json!([]), "{index}: {item}");
        assert_eq!(item["data"]["full_scan"], true, "{index}: {item}");
        assert_eq!(item["data"]["mount"], MOUNT_BUDGET, "{index}: {item}");
    }
    assert_eq!(budget_out[7]["ok"], false, "{}", budget_out[7]);
    assert!(budget_out[7].get("data").is_none(), "{}", budget_out[7]);
    assert_eq!(
        budget_out[7]["error"]["code"], "batch_limit_exceeded",
        "{}",
        budget_out[7]
    );
    assert_eq!(
        budget_out[7]["error"]["limit"]["kind"], "request_work_bytes",
        "{}",
        budget_out[7]
    );
    assert_eq!(
        budget_out[7]["error"]["limit"]["used"],
        8 * 1024 * 1024,
        "{}",
        budget_out[7]
    );
    assert_eq!(budget_out[8]["ok"], false, "{}", budget_out[8]);
    assert_eq!(
        budget_out[8]["error"]["code"], "batch_limit_exceeded",
        "{}",
        budget_out[8]
    );
    assert!(budget_out[8]["error"]["error"]
        .as_str()
        .unwrap()
        .contains("not processed"));
    assert_eq!(budget_response["work"]["search_items_ok"], 7);
    assert_eq!(budget_response["work"]["successful_items"], 7);
    assert_eq!(budget_response["work"]["failed_items"], 1);
    assert_eq!(budget_response["work"]["skipped_items"], 1);
    assert_eq!(budget_response["work"]["items_processed"], 8);
    assert!(proxy_b
        .requests()
        .last()
        .map(|raw| parse_captured_request(raw).method == "POST")
        .unwrap());

    // 8 MiB real shared budget batch B: two 2 MiB hit files scan+render charge
    // exactly 8 MiB; a zero-source relationships sibling still succeeds at the
    // exact cap; the next positive read is rejected typed batch_limit_exceeded
    // and the tail is skipped.
    let exact_budget_args = json!({
        "snapshot_id": gen_b,
        "items": [
            {
                "kind": "search",
                "q": "file:big_ ab",
                "limit": 10,
                "mount": MOUNT_BUDGET
            },
            {
                "kind": "relationships",
                "symbol_id": symbol_id,
                "direction": "outgoing"
            },
            {
                "kind": "search",
                "q": "file:one.txt zz",
                "mount": MOUNT_BUDGET
            },
            {
                "kind": "relationships",
                "symbol_id": symbol_id,
                "direction": "outgoing"
            }
        ]
    });
    let (exact_budget, _) =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &gen_b, &exact_budget_args);
    let exact_response = &exact_budget["response"];
    assert_eq!(exact_response["complete"], false, "{exact_response}");
    assert_eq!(
        exact_response["limit_status"]["kind"], "request_work_bytes",
        "{exact_response}"
    );
    assert_eq!(
        exact_response["limit_status"]["used"],
        8 * 1024 * 1024,
        "{exact_response}"
    );
    assert_eq!(
        exact_response["work"]["file_bytes_read"],
        8 * 1024 * 1024,
        "{exact_response}"
    );
    let exact_out = exact_response["items"].as_array().unwrap();
    assert_eq!(exact_out.len(), 4);
    assert_eq!(exact_out[0]["ok"], true, "{}", exact_out[0]);
    let exact_data = &exact_out[0]["data"];
    assert_eq!(exact_data["mount"], MOUNT_BUDGET);
    assert_eq!(exact_data["full_scan"], true);
    assert_eq!(exact_data["hits"].as_array().unwrap().len(), 2);
    assert_eq!(exact_data["scanned_files"], 2);
    assert_eq!(exact_data["complete"], true);
    assert_eq!(exact_out[1]["ok"], true, "{}", exact_out[1]);
    assert_eq!(exact_out[1]["kind"], "relationships");
    assert_eq!(exact_out[2]["ok"], false, "{}", exact_out[2]);
    assert!(exact_out[2].get("data").is_none(), "{}", exact_out[2]);
    assert_eq!(
        exact_out[2]["error"]["code"], "batch_limit_exceeded",
        "{}",
        exact_out[2]
    );
    assert_eq!(
        exact_out[2]["error"]["limit"]["kind"], "request_work_bytes",
        "{}",
        exact_out[2]
    );
    assert_eq!(
        exact_out[2]["error"]["limit"]["used"],
        8 * 1024 * 1024,
        "{}",
        exact_out[2]
    );
    assert_eq!(exact_out[3]["ok"], false, "{}", exact_out[3]);
    assert_eq!(
        exact_out[3]["error"]["code"], "batch_limit_exceeded",
        "{}",
        exact_out[3]
    );
    assert!(exact_out[3]["error"]["error"]
        .as_str()
        .unwrap()
        .contains("not processed"));
    assert_eq!(exact_response["work"]["search_items_ok"], 1);
    assert_eq!(exact_response["work"]["successful_items"], 2);
    assert_eq!(exact_response["work"]["failed_items"], 1);
    assert_eq!(exact_response["work"]["skipped_items"], 1);
    assert_eq!(exact_response["work"]["items_processed"], 3);

    for (client, label) in [
        (client_a, "a"),
        (client_b, "b"),
        (client_subset, "subset"),
        (client_legacy, "legacy"),
    ] {
        let (stdout, stderr) = client.finish();
        assert!(!stdout.is_empty(), "{label}");
        assert!(stderr.is_empty(), "{label} unexpected stderr: {stderr}");
    }
    drop(server_a);
    drop(server_b);
    drop(server_subset);
    drop(server_legacy);
    drop(proxy_a);
    drop(proxy_b);
    drop(proxy_subset);
    drop(proxy_legacy);
}
