//! Real `xref serve` + raw MCP stdio tests for `openxref_file_history` (#167).
//!
//! The real-Git tests use a temporary repository with A/B/M/C generations, a
//! two-parent merge commit, modifications, a rename that is not followed,
//! literal NFC/NFD/Chinese/space/`+`/`%`/colon paths, a dirty worktree and
//! an unpinned future C generation. The last test uses a controlled mock
//! backend for 401/404/409/500, empty partial and response-shape validation and
//! is explicitly separate from the real Git tests.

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

const HISTORY_PATH: &str = "src/中文 空格+%_ file.c";
const NFC_PATH: &str = "src/nfc/caf\u{00e9}+%_ name.c";
const NFD_PATH: &str = "src/nfd/cafe\u{0301}+%_ name.c";
const RENAME_OLD: &str = "src/rename_me.c";
const RENAME_NEW: &str = "src/rename_new.c";
const OTHER_PATH: &str = "src/other.c";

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

fn history_uri(pin: &str, path: &str, limit: Option<usize>) -> String {
    let mut uri = format!(
        "/api/v1/file/history?snapshot_id={}&path={}",
        query_encode(pin),
        query_encode(path)
    );
    if let Some(limit) = limit {
        uri.push_str(&format!("&limit={limit}"));
    }
    uri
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

/// Independent raw-Git oracle for #70 history: commit order from `git rev-list`
/// and inclusion from `git diff-tree -r -m --name-only --root`, metadata from
/// `git cat-file commit` + `git show -s`. Never compares through OpenXref code.
fn git_history_oracle(repo: &Path, commit: &str, path: &str) -> Vec<Value> {
    let list = git(repo, &["rev-list", commit]);
    let mut entries = Vec::new();
    for selected in list.lines().filter(|line| !line.is_empty()) {
        let diff_tree = Command::new("git")
            .current_dir(repo)
            .args([
                "-c",
                "core.quotePath=false",
                "diff-tree",
                "--no-commit-id",
                "--name-only",
                "-r",
                "-m",
                "--root",
                "-z",
                selected,
                "--",
                path,
            ])
            .output()
            .unwrap_or_else(|error| panic!("git diff-tree failed to start: {error}"));
        assert!(
            diff_tree.status.success(),
            "git diff-tree failed: {}",
            String::from_utf8_lossy(&diff_tree.stderr)
        );
        if diff_tree.stdout.is_empty() {
            continue;
        }
        let raw_commit = Command::new("git")
            .current_dir(repo)
            .args(["cat-file", "commit", selected])
            .output()
            .unwrap();
        assert!(
            raw_commit.status.success(),
            "git cat-file commit failed: {}",
            String::from_utf8_lossy(&raw_commit.stderr)
        );
        let raw_commit = String::from_utf8_lossy(&raw_commit.stdout);
        let parents: Vec<String> = raw_commit
            .lines()
            .take_while(|line| !line.is_empty())
            .filter_map(|line| line.strip_prefix("parent ").map(str::to_string))
            .collect();
        let raw = Command::new("git")
            .current_dir(repo)
            .args([
                "show",
                "-s",
                "--format=%H%x00%an%x00%ae%x00%at%x00%ct%x00%s",
                selected,
            ])
            .output()
            .unwrap();
        assert!(
            raw.status.success(),
            "git show failed: {}",
            String::from_utf8_lossy(&raw.stderr)
        );
        let text = String::from_utf8_lossy(&raw.stdout);
        let text = text.trim_end_matches(['\r', '\n']);
        let fields: Vec<&str> = text.split('\0').collect();
        assert_eq!(fields.len(), 6, "unexpected oracle output: {text:?}");
        entries.push(json!({
            "commit": fields[0],
            "parents": parents,
            "author_name": fields[1],
            "author_email": fields[2],
            "author_time": fields[3].parse::<i64>().unwrap(),
            "committer_time": fields[4].parse::<i64>().unwrap(),
            "subject": fields[5],
        }));
    }
    entries
}

fn assert_history_response_shape(response: &Value, pin: &str, path: &str, limit: u64) {
    let object = response.as_object().expect("response object");
    let mut keys = object.keys().map(String::as_str).collect::<Vec<_>>();
    keys.sort();
    assert_eq!(
        keys,
        vec![
            "commits_scanned",
            "complete",
            "entries",
            "incomplete_reasons",
            "limit",
            "max_commits_scanned",
            "max_output_bytes",
            "output_bytes",
            "path",
            "recorded_commit",
            "rename_boundary_note",
            "renames_followed",
            "shallow",
            "snapshot_id",
            "truncated",
        ]
    );
    assert_eq!(response["snapshot_id"], pin);
    assert_eq!(response["path"], path);
    assert_eq!(response["limit"], limit);
    assert_eq!(response["max_commits_scanned"], 256);
    assert_eq!(response["max_output_bytes"], 262_144);
    assert!(response["recorded_commit"]
        .as_str()
        .is_some_and(|value| !value.is_empty()));
    assert!(response["commits_scanned"].is_u64());
    assert!(response["output_bytes"].is_u64());
    assert!(response["complete"].is_boolean());
    assert!(response["truncated"].is_boolean());
    assert!(response["shallow"].is_boolean());
    assert!(response["renames_followed"].is_boolean());
    assert!(response["rename_boundary_note"].is_string());
    let reasons = response["incomplete_reasons"].as_array().unwrap();
    assert!(reasons.iter().all(Value::is_string));
    assert_eq!(response["renames_followed"], false);
    assert!(response["rename_boundary_note"]
        .as_str()
        .unwrap()
        .contains("renames are not followed"));
    for entry in response["entries"].as_array().unwrap() {
        let keys = entry
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        for key in [
            "commit",
            "parents",
            "author_name",
            "author_email",
            "author_time",
            "committer_time",
            "subject",
        ] {
            assert!(keys.contains(&key), "entry missing {key}: {entry}");
        }
        assert_eq!(keys.len(), 7, "unexpected entry fields: {entry}");
        assert!(entry["commit"]
            .as_str()
            .is_some_and(|value| !value.is_empty()));
        assert!(entry["parents"]
            .as_array()
            .unwrap()
            .iter()
            .all(Value::is_string));
        assert!(entry["author_name"].is_string());
        assert!(entry["author_email"].is_string());
        assert!(entry["author_time"].is_i64());
        assert!(entry["committer_time"].is_i64());
        assert!(entry["subject"].is_string());
    }
}

fn assert_history_matches_oracle(
    response: &Value,
    pin: &str,
    path: &str,
    limit: Option<usize>,
    oracle: &[Value],
) {
    let expected_limit = limit.unwrap_or(20);
    assert_history_response_shape(response, pin, path, expected_limit as u64);
    let expected_entries = if oracle.len() > expected_limit {
        &oracle[..expected_limit]
    } else {
        oracle
    };
    assert_eq!(
        response["entries"],
        json!(expected_entries),
        "{path}: entries must match raw Git oracle in order"
    );
    let expected_output_bytes: usize = expected_entries
        .iter()
        .map(|entry| serde_json::to_vec(entry).unwrap().len())
        .sum();
    assert_eq!(
        response["output_bytes"], expected_output_bytes as u64,
        "{path}: output_bytes must equal serialized entry bytes"
    );
    let reasons = response["incomplete_reasons"].as_array().unwrap();
    assert_eq!(
        response["complete"],
        reasons.is_empty(),
        "{path}: complete must only be true when no incomplete reason remains"
    );
    let cap_reason = reasons.iter().any(|reason| {
        matches!(
            reason.as_str(),
            Some("limit_reached" | "commit_scan_limit_reached" | "output_byte_limit_reached")
        )
    });
    assert_eq!(
        response["truncated"], cap_reason,
        "{path}: truncated only reflects cap reasons, never shallow alone"
    );
    if oracle.len() > expected_limit {
        assert_eq!(response["truncated"], true);
        assert_eq!(response["complete"], false);
        assert!(reasons.iter().any(|reason| reason == "limit_reached"));
    }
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
                "clientInfo": {"name": "mcp-file-history-test", "version": "1.0"}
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

fn history_args(pin: &str, path: &str, limit: Option<usize>) -> Value {
    let mut args = json!({"snapshot_id": pin, "path": path});
    if let Some(limit) = limit {
        args["limit"] = json!(limit);
    }
    args
}

#[allow(clippy::too_many_arguments)]
fn mcp_history_call_success(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: Option<u16>,
    pin: &str,
    path: &str,
    limit: Option<usize>,
    label: &str,
) -> Value {
    let result = client.call_tool("openxref_file_history", history_args(pin, path, limit));
    let requests = proxy.take_requests();
    assert_eq!(requests.len(), 1, "{label}: {requests:?}");
    let (method, req_path, pairs) = parse_captured_get(&requests[0]);
    assert_eq!(method, "GET", "{label}");
    assert_eq!(req_path, "/api/v1/file/history", "{label}");
    assert_eq!(query_value(&pairs, "snapshot_id"), Some(pin), "{label}");
    assert_eq!(query_value(&pairs, "path"), Some(path), "{label}");
    assert_eq!(
        query_value(&pairs, "limit"),
        limit.map(|value| value.to_string()).as_deref(),
        "{label}"
    );
    let expected_pair_count = if limit.is_some() { 3 } else { 2 };
    assert_eq!(pairs.len(), expected_pair_count, "{label}: {pairs:?}");
    let expected_target = history_uri(pin, path, limit);
    let raw_target = requests[0].split_whitespace().nth(1).unwrap();
    assert_eq!(raw_target, expected_target, "{label}");
    assert!(
        !raw_target.contains('+'),
        "literal plus must be percent-encoded once: {raw_target}"
    );
    assert!(
        !raw_target.contains(' '),
        "literal space must be percent-encoded once: {raw_target}"
    );
    let outer = &result["result"];
    assert_eq!(outer["isError"], false, "{label}: {outer}");
    assert_mcp_text_matches_structured(outer);
    let structured = &outer["structuredContent"];
    assert_eq!(structured["snapshot_id"], pin, "{label}");
    assert_eq!(
        structured["requested"],
        json!({"path": path, "limit": limit.map(|value| json!(value)).unwrap_or(Value::Null)}),
        "{label}"
    );
    assert_eq!(
        structured["provenance"],
        json!({"endpoint": "/api/v1/file/history", "snapshot_id": pin}),
        "{label}"
    );
    let response = structured["response"].clone();
    assert_history_response_shape(&response, pin, path, limit.unwrap_or(20) as u64);
    if let Some(port) = port {
        let (status, direct) = http_get(port, &history_uri(pin, path, limit)).unwrap();
        assert_eq!(status, 200, "{label}: {direct}");
        assert_eq!(response, direct, "{label}");
    }
    response
}

#[allow(clippy::too_many_arguments)]
fn mcp_history_success(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: u16,
    pin: &str,
    path: &str,
    limit: Option<usize>,
    oracle: &[Value],
    compare_direct: bool,
    label: &str,
) -> Value {
    let response = mcp_history_call_success(
        client,
        proxy,
        if compare_direct { Some(port) } else { None },
        pin,
        path,
        limit,
        label,
    );
    assert_history_matches_oracle(&response, pin, path, limit, oracle);
    response
}

#[allow(clippy::too_many_arguments)]
fn mcp_history_error(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: Option<u16>,
    pin: &str,
    path: &str,
    limit: Option<usize>,
    expected_status: u16,
    expected_code: &str,
    expected_requests: usize,
    label: &str,
) -> Value {
    let args = history_args(pin, path, limit);
    let result = client.call_tool("openxref_file_history", args);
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
        let (method, req_path, pairs) = parse_captured_get(&requests[0]);
        assert_eq!(method, "GET", "{label}");
        assert_eq!(req_path, "/api/v1/file/history", "{label}");
        assert_eq!(query_value(&pairs, "snapshot_id"), Some(pin), "{label}");
        assert_eq!(query_value(&pairs, "path"), Some(path), "{label}");
        assert_eq!(
            requests[0].split_whitespace().nth(1).unwrap(),
            history_uri(pin, path, limit),
            "{label}"
        );
        if expected_status == 409 && expected_code == "snapshot_mismatch" {
            assert!(
                outer["_meta"]["hint"].as_str().unwrap().contains("re-pin"),
                "{label}"
            );
        }
    }
    if let Some(port) = port {
        if expected_requests == 1 {
            let (_, direct) = http_get(port, &history_uri(pin, path, limit)).unwrap();
            assert_eq!(
                outer["structuredContent"], direct,
                "{label}: backend error envelope must be authoritative"
            );
        }
    }
    outer["structuredContent"].clone()
}

fn mcp_history_error_zero(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    args: Value,
    label: &str,
) {
    let result = client.call_tool("openxref_file_history", args);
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
fn cli_serve_file_history_real_git_ab_merge_c_tcp_mcp_oracle_and_boundaries() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);

    write(&repo, HISTORY_PATH, "history v1\n");
    write(&repo, NFC_PATH, "nfc literal v1\n");
    write(&repo, NFD_PATH, "nfd literal v1\n");
    write(&repo, RENAME_OLD, "rename v1\n");
    write(&repo, OTHER_PATH, "other v1\n");
    let commit_a = commit_as(
        &repo,
        "Alice 作者",
        "alice@example.test",
        "generation A root",
    );
    let (gen_a, _manifest_a) = build_generation(&repo, &index);

    write(&repo, HISTORY_PATH, "history v2 B\n");
    write(&repo, NFC_PATH, "nfc literal v2 B\n");
    write(&repo, NFD_PATH, "nfd literal v2 B\n");
    write(&repo, OTHER_PATH, "other v2 B\n");
    git(&repo, &["mv", RENAME_OLD, RENAME_NEW]);
    write(&repo, RENAME_NEW, "rename v2 B\n");
    let commit_b = commit_as(
        &repo,
        "Bob 作者",
        "bob@example.test",
        "generation B mainline",
    );
    let (gen_b, _manifest_b) = build_generation(&repo, &index);

    git(&repo, &["checkout", "-q", "-b", "side", &commit_a]);
    write(&repo, "src/side.c", "side only\n");
    let commit_s = commit_as(
        &repo,
        "Side 作者",
        "side@example.test",
        "side branch add side.c",
    );

    git(&repo, &["checkout", "-q", &commit_b]);
    git(&repo, &["config", "user.name", "Merge 作者"]);
    git(&repo, &["config", "user.email", "merge@example.test"]);
    git(
        &repo,
        &[
            "merge",
            "--no-ff",
            "-q",
            "-m",
            "generation M merge side",
            "side",
        ],
    );
    let commit_m = git(&repo, &["rev-parse", "HEAD"]);
    assert_ne!(commit_m, commit_b);
    assert_ne!(commit_m, commit_s);
    let merge_parents = git(&repo, &["rev-list", "--parents", "-n", "1", &commit_m]);
    assert_eq!(
        merge_parents.split_whitespace().count(),
        3,
        "merge commit must have two parents: {merge_parents}"
    );
    let (gen_m, _manifest_m) = build_generation(&repo, &index);

    write(&repo, HISTORY_PATH, "history v3 C future\n");
    write(&repo, NFC_PATH, "nfc literal v3 C future\n");
    write(&repo, NFD_PATH, "nfd literal v3 C future\n");
    let commit_c = commit_as(
        &repo,
        "Carol 作者",
        "carol@example.test",
        "generation C unpinned future",
    );
    assert_ne!(commit_c, commit_m);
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
    let port_m = free_port();
    let _serve_m = start_server(binary, &index, &repo, port_m, &gen_m);

    let dirty_marker = "DIRTY LIVE WORKTREE MUST NOT LEAK\n";
    fs::write(repo.join(HISTORY_PATH), dirty_marker).unwrap();
    write(&repo, "src/untracked_dirty_only.c", "untracked dirty\n");
    let head_before = git(&repo, &["rev-parse", "HEAD"]);
    let status_before = git(&repo, &["status", "--porcelain"]);

    let oracle_a = git_history_oracle(&repo, &commit_a, HISTORY_PATH);
    let oracle_b = git_history_oracle(&repo, &commit_b, HISTORY_PATH);
    let oracle_m = git_history_oracle(&repo, &commit_m, HISTORY_PATH);
    assert_eq!(oracle_a.len(), 1);
    assert_eq!(oracle_b.len(), 2);
    assert_eq!(oracle_b[0]["commit"], commit_b);
    assert_eq!(oracle_b[1]["commit"], commit_a);
    assert_eq!(oracle_m.len(), 3, "{oracle_m:?}");
    assert_eq!(oracle_m[0]["commit"], commit_m);
    assert_eq!(
        oracle_m[0]["parents"],
        json!([commit_b, commit_s]),
        "merge entry must keep both parents in order"
    );
    assert_eq!(
        oracle_m
            .iter()
            .map(|entry| entry["commit"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec![commit_m.as_str(), commit_b.as_str(), commit_a.as_str()]
    );
    let oracle_rename_b = git_history_oracle(&repo, &commit_b, RENAME_NEW);
    assert_eq!(oracle_rename_b.len(), 1);
    assert_eq!(oracle_rename_b[0]["commit"], commit_b);
    let oracle_rename_a = git_history_oracle(&repo, &commit_a, RENAME_OLD);
    assert_eq!(oracle_rename_a.len(), 1);
    assert_eq!(oracle_rename_a[0]["commit"], commit_a);
    let oracle_nfc_b = git_history_oracle(&repo, &commit_b, NFC_PATH);
    let oracle_nfd_b = git_history_oracle(&repo, &commit_b, NFD_PATH);
    assert_eq!(oracle_nfc_b.len(), 2);
    assert_eq!(oracle_nfd_b.len(), 2);

    let proxy_a = RecordingProxy::start(port_a);
    let proxy_b = RecordingProxy::start(port_b);
    let proxy_m = RecordingProxy::start(port_m);
    let mut client_a = McpClient::start(binary, &proxy_a.url());
    let mut client_b = McpClient::start(binary, &proxy_b.url());
    let mut client_m = McpClient::start(binary, &proxy_m.url());
    let init_a = client_a.init();
    let _init_b = client_b.init();
    let _init_m = client_m.init();
    let listed = client_a.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 17);
    let tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_file_history")
        .expect("openxref_file_history tool");
    assert_eq!(
        tool["inputSchema"]["required"],
        json!(["snapshot_id", "path"])
    );
    assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    assert_eq!(tool["inputSchema"]["properties"]["path"]["minLength"], 1);
    assert_eq!(tool["inputSchema"]["properties"]["path"]["maxLength"], 4096);
    assert_eq!(tool["inputSchema"]["properties"]["limit"]["minimum"], 1);
    assert_eq!(tool["inputSchema"]["properties"]["limit"]["maximum"], 100);
    assert_eq!(tool["inputSchema"]["properties"]["limit"]["default"], 20);
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    assert_eq!(tool["annotations"]["destructiveHint"], false);
    assert_eq!(tool["annotations"]["idempotentHint"], true);
    assert_eq!(tool["annotations"]["openWorldHint"], false);
    assert!(init_a["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_file_history"));
    let desc = tool["description"].as_str().unwrap();
    for needle in [
        "GET /api/v1/file/history",
        "max_commits_scanned=256",
        "max_output_bytes=262144",
        "zero backend request",
        "409 snapshot_mismatch",
        "incomplete_reasons",
        "rename_boundary_note",
        "never clamped",
    ] {
        assert!(desc.contains(needle), "{needle}: {desc}");
    }

    // 1) A/B/M full-field parity, merge parents, order and metadata oracle.
    let a_single = mcp_history_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &gen_a,
        HISTORY_PATH,
        None,
        &oracle_a,
        true,
        "A default single entry",
    );
    assert_eq!(a_single["recorded_commit"], commit_a);
    assert_eq!(a_single["entries"].as_array().unwrap().len(), 1);
    assert_eq!(a_single["complete"], true);
    assert_eq!(a_single["truncated"], false);
    assert_eq!(a_single["incomplete_reasons"], json!([]));
    let b_single = mcp_history_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &gen_b,
        HISTORY_PATH,
        None,
        &oracle_b,
        true,
        "B default two entries",
    );
    assert_eq!(b_single["recorded_commit"], commit_b);
    assert_eq!(b_single["entries"], json!(oracle_b));
    assert_eq!(b_single["complete"], true);
    let m_single = mcp_history_success(
        &mut client_m,
        &proxy_m,
        port_m,
        &gen_m,
        HISTORY_PATH,
        None,
        &oracle_m,
        true,
        "M merge default history",
    );
    assert_eq!(m_single["recorded_commit"], commit_m);
    assert_eq!(m_single["entries"], json!(oracle_m));
    assert_eq!(
        m_single["entries"][0]["parents"],
        json!([commit_b, commit_s])
    );
    assert_eq!(m_single["complete"], true);
    assert!(!serde_json::to_string(&m_single)
        .unwrap()
        .contains(&commit_c));

    // 2) Single-entry / K / K+1 limit boundary semantics.
    let a_limit1 = mcp_history_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &gen_a,
        HISTORY_PATH,
        Some(1),
        &oracle_a,
        true,
        "A limit 1 exact",
    );
    assert_eq!(a_limit1["entries"], json!(oracle_a));
    assert_eq!(a_limit1["limit"], 1);
    assert_eq!(a_limit1["complete"], true);
    assert_eq!(a_limit1["truncated"], false);
    assert_eq!(a_limit1["incomplete_reasons"], json!([]));
    let b_limit1 = mcp_history_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &gen_b,
        HISTORY_PATH,
        Some(1),
        &oracle_b,
        true,
        "B limit 1 of 2 truncated",
    );
    assert_eq!(b_limit1["entries"].as_array().unwrap().len(), 1);
    assert_eq!(b_limit1["entries"][0]["commit"], commit_b);
    assert_eq!(b_limit1["complete"], false);
    assert_eq!(b_limit1["truncated"], true);
    assert_eq!(b_limit1["incomplete_reasons"], json!(["limit_reached"]));
    let b_limit2 = mcp_history_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &gen_b,
        HISTORY_PATH,
        Some(2),
        &oracle_b,
        false,
        "B limit 2 exact K",
    );
    assert_eq!(b_limit2["entries"], json!(oracle_b));
    assert_eq!(b_limit2["complete"], true);
    assert_eq!(b_limit2["truncated"], false);
    assert_eq!(b_limit2["incomplete_reasons"], json!([]));
    let b_limit100 = mcp_history_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &gen_b,
        HISTORY_PATH,
        Some(100),
        &oracle_b,
        false,
        "B limit 100 max boundary",
    );
    assert_eq!(b_limit100["limit"], 100);
    assert_eq!(b_limit100["entries"], json!(oracle_b));
    assert_eq!(b_limit100["complete"], true);

    // 3) Literal NFC/NFD/Chinese/space/+/% paths, distinct without folding.
    let nfc_b = mcp_history_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &gen_b,
        NFC_PATH,
        None,
        &oracle_nfc_b,
        true,
        "B NFC literal path",
    );
    assert_eq!(nfc_b["entries"].as_array().unwrap().len(), 2);
    let nfd_b = mcp_history_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &gen_b,
        NFD_PATH,
        None,
        &oracle_nfd_b,
        true,
        "B NFD literal path",
    );
    assert_eq!(nfd_b["entries"].as_array().unwrap().len(), 2);
    assert_ne!(NFC_PATH, NFD_PATH);

    // 4) Rename is not followed: new path sees only B, old path is 404 at B.
    let renamed_b = mcp_history_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &gen_b,
        RENAME_NEW,
        None,
        &oracle_rename_b,
        true,
        "B renamed path does not follow old name",
    );
    assert_eq!(renamed_b["entries"], json!(oracle_rename_b));
    assert_eq!(renamed_b["entries"][0]["commit"], commit_b);
    assert_ne!(renamed_b["entries"][0]["commit"], commit_a);
    assert_eq!(renamed_b["renames_followed"], false);
    let old_at_a = mcp_history_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &gen_a,
        RENAME_OLD,
        None,
        &oracle_rename_a,
        false,
        "A old path exists",
    );
    assert_eq!(old_at_a["entries"], json!(oracle_rename_a));
    mcp_history_error(
        &mut client_b,
        &proxy_b,
        Some(port_b),
        &gen_b,
        RENAME_OLD,
        None,
        404,
        "not_found",
        1,
        "renamed old path absent at B",
    );

    // 5) 4096/4097 UTF-8 path boundaries and colon literal forwarded once.
    let path_4096_ascii = format!("{}c", "a".repeat(4095));
    let path_4096_utf8 = "\u{00e9}".repeat(2048);
    let path_4097_ascii = format!("{}c", "a".repeat(4096));
    let path_4097_utf8 = format!("{}x", "\u{00e9}".repeat(2048));
    assert_eq!(path_4096_ascii.len(), 4096);
    assert_eq!(path_4096_utf8.len(), 4096);
    assert_eq!(path_4097_ascii.len(), 4097);
    assert_eq!(path_4097_utf8.len(), 4097);
    for path in [
        path_4096_ascii.as_str(),
        path_4096_utf8.as_str(),
        "src/colon:literal.c",
    ] {
        let result = client_a.call_tool("openxref_file_history", history_args(&gen_a, path, None));
        let requests = proxy_a.take_requests();
        assert_eq!(requests.len(), 1, "{path}");
        let raw_target = requests[0].split_whitespace().nth(1).unwrap();
        assert_eq!(raw_target, history_uri(&gen_a, path, None), "{path}");
        let outer = &result["result"];
        assert_eq!(outer["isError"], true, "{path}: {outer}");
        assert_mcp_text_matches_structured(outer);
        assert_eq!(
            outer["structuredContent"]["code"], "not_found",
            "{path}: {outer}"
        );
        assert_eq!(outer["_meta"]["http_status"], 404, "{path}");
        let (_, direct) = http_get(port_a, &history_uri(&gen_a, path, None)).unwrap();
        assert_eq!(outer["structuredContent"], direct, "{path}");
    }
    for path in [path_4097_ascii.as_str(), path_4097_utf8.as_str()] {
        mcp_history_error_zero(
            &mut client_a,
            &proxy_a,
            history_args(&gen_a, path, None),
            "4097-byte path",
        );
    }

    // 6) Structural/boundary-invalid arguments: local typed 400, zero backend,
    // including wrong-pin combinations and unknown budget/source/cursor fields.
    let base = |path: &str, limit: Option<Value>, extra: Option<(&str, Value)>| {
        let mut value = json!({
            "snapshot_id": gen_a,
            "path": path,
        });
        if let Some(limit) = limit {
            value["limit"] = limit;
        }
        if let Some((key, extra_value)) = extra {
            value[key] = extra_value;
        }
        value
    };
    let invalid_cases = vec![
        ("missing snapshot_id", json!({"path": HISTORY_PATH})),
        (
            "empty snapshot_id",
            json!({"snapshot_id": "", "path": HISTORY_PATH}),
        ),
        (
            "blank snapshot_id",
            json!({"snapshot_id": "   ", "path": HISTORY_PATH}),
        ),
        (
            "null snapshot_id",
            json!({"snapshot_id": null, "path": HISTORY_PATH}),
        ),
        (
            "numeric snapshot_id",
            json!({"snapshot_id": 12, "path": HISTORY_PATH}),
        ),
        ("missing path", json!({"snapshot_id": gen_a})),
        ("null path", json!({"snapshot_id": gen_a, "path": null})),
        ("number path", json!({"snapshot_id": gen_a, "path": 7})),
        ("empty path", base("", None, None)),
        ("NUL path", base("src/a\u{0000}b.c", None, None)),
        ("control path", base("src/a\tb.c", None, None)),
        ("newline path", base("src/a\nb.c", None, None)),
        ("backslash path", base("src\\a.c", None, None)),
        ("absolute path", base("/src/a.c", None, None)),
        ("dotdot path", base("src/../a.c", None, None)),
        ("dot path", base("src/./a.c", None, None)),
        ("empty component path", base("src//a.c", None, None)),
        ("trailing slash path", base("src/a/", None, None)),
        ("null limit", base(HISTORY_PATH, Some(Value::Null), None)),
        ("bool limit", base(HISTORY_PATH, Some(json!(true)), None)),
        ("float limit", base(HISTORY_PATH, Some(json!(1.5)), None)),
        (
            "float integer limit",
            base(HISTORY_PATH, Some(json!(2.0)), None),
        ),
        ("string limit", base(HISTORY_PATH, Some(json!("1")), None)),
        ("array limit", base(HISTORY_PATH, Some(json!([1])), None)),
        (
            "object limit",
            base(HISTORY_PATH, Some(json!({"value": 1})), None),
        ),
        ("negative limit", base(HISTORY_PATH, Some(json!(-1)), None)),
        ("zero limit", base(HISTORY_PATH, Some(json!(0)), None)),
        ("101 limit", base(HISTORY_PATH, Some(json!(101)), None)),
        (
            "huge limit",
            base(HISTORY_PATH, Some(json!(u64::MAX)), None),
        ),
        (
            "unknown repo",
            base(HISTORY_PATH, None, Some(("repo", json!("other")))),
        ),
        (
            "unknown root",
            base(HISTORY_PATH, None, Some(("root", json!("/tmp")))),
        ),
        (
            "unknown commit",
            base(HISTORY_PATH, None, Some(("commit", json!("HEAD")))),
        ),
        (
            "unknown revision",
            base(HISTORY_PATH, None, Some(("revision", json!("main")))),
        ),
        (
            "unknown cursor",
            base(HISTORY_PATH, None, Some(("cursor", json!("abc")))),
        ),
        (
            "unknown max_commits_scanned",
            base(HISTORY_PATH, None, Some(("max_commits_scanned", json!(1)))),
        ),
        (
            "unknown max_output_bytes",
            base(HISTORY_PATH, None, Some(("max_output_bytes", json!(1)))),
        ),
        (
            "unknown budget",
            base(HISTORY_PATH, None, Some(("budget", json!(1)))),
        ),
        (
            "unknown offset",
            base(HISTORY_PATH, None, Some(("offset", json!(1)))),
        ),
        (
            "unknown page_token",
            base(HISTORY_PATH, None, Some(("page_token", json!("p1")))),
        ),
        (
            "wrong pin + bad path",
            json!({"snapshot_id": "wrong-pin", "path": "../escape.c"}),
        ),
        (
            "wrong pin + zero limit",
            json!({"snapshot_id": "wrong-pin", "path": HISTORY_PATH, "limit": 0}),
        ),
        (
            "wrong pin + 101 limit",
            json!({"snapshot_id": "wrong-pin", "path": HISTORY_PATH, "limit": 101}),
        ),
        (
            "wrong pin + float limit",
            json!({"snapshot_id": "wrong-pin", "path": HISTORY_PATH, "limit": 1.0}),
        ),
        (
            "wrong pin + 4097 path",
            json!({"snapshot_id": "wrong-pin", "path": path_4097_ascii}),
        ),
        (
            "wrong pin + unknown max_commits_scanned",
            json!({"snapshot_id": "wrong-pin", "path": HISTORY_PATH, "max_commits_scanned": 1}),
        ),
        (
            "wrong pin + unknown cursor",
            json!({"snapshot_id": "wrong-pin", "path": HISTORY_PATH, "cursor": "abc"}),
        ),
        (
            "blank tab snapshot_id",
            json!({"snapshot_id": "\t", "path": HISTORY_PATH}),
        ),
    ];
    for (label, args) in invalid_cases {
        mcp_history_error_zero(&mut client_a, &proxy_a, args, label);
    }

    // 7) Valid wrong pin retains backend pin-priority 409 with re-pin hint;
    // missing path is 404; normal request recovers after every error.
    mcp_history_error(
        &mut client_a,
        &proxy_a,
        Some(port_a),
        "wrong-pin",
        HISTORY_PATH,
        None,
        409,
        "snapshot_mismatch",
        1,
        "valid wrong pin",
    );
    for wrapped in [
        format!(" {gen_a}"),
        format!("{gen_a} "),
        format!(" {gen_a} "),
        format!("\t{gen_a}\t"),
    ] {
        for path in [HISTORY_PATH, "src/no_such_file.c"] {
            mcp_history_error(
                &mut client_a,
                &proxy_a,
                Some(port_a),
                &wrapped,
                path,
                None,
                409,
                "snapshot_mismatch",
                1,
                "whitespace-wrapped exact pin is still a wrong pin",
            );
            mcp_history_error(
                &mut client_b,
                &proxy_b,
                Some(port_b),
                &wrapped,
                path,
                None,
                409,
                "snapshot_mismatch",
                1,
                "whitespace-wrapped pin on B reader is wrong pin",
            );
        }
    }
    // Cross-generation A pin on B reader, for both existing and missing paths,
    // must stay pin-priority 409 and never be trimmed into B's loaded pin.
    for path in [HISTORY_PATH, "src/no_such_file.c"] {
        mcp_history_error(
            &mut client_b,
            &proxy_b,
            Some(port_b),
            &gen_a,
            path,
            None,
            409,
            "snapshot_mismatch",
            1,
            "A pin on B reader",
        );
    }
    mcp_history_error(
        &mut client_a,
        &proxy_a,
        Some(port_a),
        &gen_a,
        "src/no_such_file.c",
        None,
        404,
        "not_found",
        1,
        "valid missing path",
    );
    let recovered = mcp_history_call_success(
        &mut client_a,
        &proxy_a,
        None,
        &gen_a,
        HISTORY_PATH,
        Some(1),
        "recovery after errors",
    );
    assert_eq!(recovered, a_limit1);

    // 8) Dirty live worktree and unpinned C never leak into pinned A/B/M and
    // source/worktree state stays read-only. These repeat already direct-HTTP
    // verified arguments, so exact full-response equality plus one GET per
    // call is sufficient without another direct backend query.
    let dirty_a = mcp_history_call_success(
        &mut client_a,
        &proxy_a,
        None,
        &gen_a,
        HISTORY_PATH,
        None,
        "A after dirty",
    );
    assert_eq!(dirty_a, a_single);
    let dirty_b = mcp_history_call_success(
        &mut client_b,
        &proxy_b,
        None,
        &gen_b,
        HISTORY_PATH,
        None,
        "B after dirty",
    );
    assert_eq!(dirty_b, b_single);
    let dirty_m = mcp_history_call_success(
        &mut client_m,
        &proxy_m,
        None,
        &gen_m,
        HISTORY_PATH,
        None,
        "M after dirty",
    );
    assert_eq!(dirty_m, m_single);
    assert!(!serde_json::to_string(&dirty_m)
        .unwrap()
        .contains("DIRTY LIVE WORKTREE"));
    assert!(!serde_json::to_string(&dirty_m).unwrap().contains(&commit_c));
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head_before);
    assert_eq!(git(&repo, &["status", "--porcelain"]), status_before);
    assert_eq!(
        fs::read_to_string(repo.join(HISTORY_PATH)).unwrap(),
        dirty_marker
    );
    assert!(!repo.join(".git").join("index.lock").exists());

    let _ = client_a.finish();
    let _ = client_b.finish();
    let _ = client_m.finish();
    assert!(proxy_a.take_requests().is_empty());
    assert!(proxy_b.take_requests().is_empty());
    assert!(proxy_m.take_requests().is_empty());
}

#[test]
fn mcp_stdio_file_history_real_dirty_non_git_legacy_partial_missing_shallow_and_caps() {
    let binary = env!("CARGO_BIN_EXE_xref");

    let call_and_compare_http =
        |client: &mut McpClient, port: u16, pin: &str, path: &str, expected_status: u16| {
            let args = history_args(pin, path, None);
            let result = client.call_tool("openxref_file_history", args);
            let outer = &result["result"];
            assert_mcp_text_matches_structured(outer);
            let (status, direct) = http_get(port, &history_uri(pin, path, None)).unwrap();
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
        write(&repo, "src/p.c", "one\ntwo\n");
        let _ = commit_as(&repo, "Dirty Base", "dirty@example.test", "base");
        write(&repo, "src/p.c", "dirty worktree bytes\n");
        let (generation, manifest) = build_generation(&repo, &index);
        assert_eq!(manifest["source_revision"]["status"], "dirty");
        let port = free_port();
        let _server = start_server(binary, &index, &repo, port, &generation);
        let mut client = McpClient::start(binary, &format!("http://127.0.0.1:{port}"));
        let _ = client.init();
        let result = client.call_tool(
            "openxref_file_history",
            history_args(&generation, "src/p.c", None),
        );
        let outer = &result["result"];
        assert_eq!(outer["isError"], true);
        assert_eq!(
            outer["structuredContent"]["code"],
            "snapshot_revision_unavailable"
        );
        assert_eq!(outer["_meta"]["http_status"], 409);
        assert_eq!(
            outer["structuredContent"],
            http_get(port, &history_uri(&generation, "src/p.c", None))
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
        let result = client.call_tool(
            "openxref_file_history",
            history_args(&generation, "src/p.c", None),
        );
        let outer = &result["result"];
        assert_eq!(outer["isError"], true);
        assert_eq!(
            outer["structuredContent"]["code"],
            "snapshot_revision_unavailable"
        );
        assert_eq!(
            outer["structuredContent"],
            http_get(port, &history_uri(&generation, "src/p.c", None))
                .unwrap()
                .1
        );
        let _ = client.finish();
    }

    // Legacy manifest missing source_revision: typed 409, not empty success.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("legacy-repo");
        let index = tmp.path().join("legacy-index");
        init_repo(&repo);
        write(&repo, "src/p.c", "one\ntwo\n");
        let _ = commit_as(&repo, "Legacy", "legacy@example.test", "base");
        let (generation, _) = build_generation(&repo, &index);
        let manifest_path = index
            .join("generations")
            .join(&generation)
            .join("manifest.json");
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        manifest.as_object_mut().unwrap().remove("source_revision");
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let port = free_port();
        let _server = start_server(binary, &index, &repo, port, &generation);
        let mut client = McpClient::start(binary, &format!("http://127.0.0.1:{port}"));
        let _ = client.init();
        let result = client.call_tool(
            "openxref_file_history",
            history_args(&generation, "src/p.c", None),
        );
        let outer = &result["result"];
        assert_eq!(outer["isError"], true);
        assert_eq!(
            outer["structuredContent"]["code"],
            "snapshot_revision_unavailable"
        );
        assert_eq!(outer["_meta"]["http_status"], 409);
        assert_eq!(
            outer["structuredContent"],
            http_get(port, &history_uri(&generation, "src/p.c", None))
                .unwrap()
                .1
        );
        let _ = client.finish();
    }

    // Partial/promisor marker after a clean capture: typed unsupported error.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("partial-repo");
        let index = tmp.path().join("partial-index");
        init_repo(&repo);
        write(&repo, "src/p.c", "one\ntwo\n");
        let _ = commit_as(&repo, "Partial", "partial@example.test", "base");
        let (generation, _) = build_generation(&repo, &index);
        git(&repo, &["config", "extensions.partialClone", "origin"]);
        let port = free_port();
        let _server = start_server(binary, &index, &repo, port, &generation);
        let mut client = McpClient::start(binary, &format!("http://127.0.0.1:{port}"));
        let _ = client.init();
        let result = client.call_tool(
            "openxref_file_history",
            history_args(&generation, "src/p.c", None),
        );
        let outer = &result["result"];
        assert_eq!(outer["isError"], true);
        assert_eq!(
            outer["structuredContent"]["code"],
            "history_repository_unsupported"
        );
        assert_eq!(outer["_meta"]["http_status"], 409);
        assert_eq!(
            outer["structuredContent"],
            http_get(port, &history_uri(&generation, "src/p.c", None))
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
        let result = client.call_tool(
            "openxref_file_history",
            history_args(&generation, "src/tree.c", None),
        );
        let outer = &result["result"];
        assert_eq!(outer["isError"], true);
        assert_eq!(outer["structuredContent"]["code"], "history_object_missing");
        assert_eq!(outer["_meta"]["http_status"], 409);
        assert_eq!(
            outer["structuredContent"],
            http_get(port, &history_uri(&generation, "src/tree.c", None))
                .unwrap()
                .1
        );
        let _ = client.finish();
    }

    // Shallow repository: real 200 partial with shallow=true, complete=false,
    // truncated=false, incomplete_reasons=["shallow_repository"], entries present.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("shallow-repo");
        let index = tmp.path().join("shallow-index");
        init_repo(&repo);
        write(&repo, "src/p.c", "one\ntwo\nthree\n");
        let _ = commit_as(&repo, "Shallow A", "a@example.test", "A");
        write(&repo, "src/p.c", "one\ntwo B\nthree\n");
        let commit_b = commit_as(&repo, "Shallow B", "b@example.test", "B");
        write(&repo, "src/q.c", "other\n");
        let commit_c = commit_as(&repo, "Shallow C", "c@example.test", "C");
        fs::write(repo.join(".git").join("shallow"), format!("{commit_b}\n")).unwrap();
        assert_eq!(
            git(&repo, &["rev-parse", "--is-shallow-repository"]),
            "true"
        );
        let (generation, manifest) = build_generation(&repo, &index);
        assert_eq!(manifest["source_revision"]["commit"], commit_c.as_str());
        let port = free_port();
        let _server = start_server(binary, &index, &repo, port, &generation);
        let mut client = McpClient::start(binary, &format!("http://127.0.0.1:{port}"));
        let _ = client.init();
        let response = call_and_compare_http(&mut client, port, &generation, "src/p.c", 200);
        let oracle = git_history_oracle(&repo, commit_c.as_str(), "src/p.c");
        assert_history_matches_oracle(&response, &generation, "src/p.c", None, &oracle);
        assert_eq!(response["shallow"], true);
        assert_eq!(response["complete"], false);
        assert_eq!(response["truncated"], false);
        assert_eq!(
            response["incomplete_reasons"],
            json!(["shallow_repository"])
        );
        assert_eq!(response["entries"].as_array().unwrap().len(), 1);
        assert_eq!(response["entries"][0]["commit"], commit_b);
        let _ = client.finish();
    }

    // Fixed 256 KiB output byte cap: real 200 partial without budget overrides.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("big-repo");
        let index = tmp.path().join("big-index");
        init_repo(&repo);
        git(&repo, &["config", "user.name", "Big Subject"]);
        git(&repo, &["config", "user.email", "big@example.test"]);
        let commit_count = 2usize;
        let long_subject = "x".repeat(150_000);
        let message_path = tmp.path().join("commit-message.txt");
        for index_in_repo in 0..commit_count {
            write(&repo, "src/big.c", &format!("big line {index_in_repo}\n"));
            let message = format!("big {index_in_repo} {long_subject}\n");
            fs::write(&message_path, message).unwrap();
            git(&repo, &["add", "-A"]);
            let output = Command::new("git")
                .current_dir(&repo)
                .args(["commit", "-q", "-F"])
                .arg(&message_path)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git commit -F failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let commit_tip = git(&repo, &["rev-parse", "HEAD"]);
        let (generation, manifest) = build_generation(&repo, &index);
        assert_eq!(manifest["source_revision"]["commit"], commit_tip.as_str());
        let port = free_port();
        let _server = start_server(binary, &index, &repo, port, &generation);
        let mut client = McpClient::start(binary, &format!("http://127.0.0.1:{port}"));
        let _ = client.init();
        let response = call_and_compare_http(&mut client, port, &generation, "src/big.c", 200);
        assert_history_response_shape(&response, &generation, "src/big.c", 20);
        assert_eq!(response["complete"], false);
        assert_eq!(response["truncated"], true);
        assert_eq!(response["shallow"], false);
        assert_eq!(response["commits_scanned"], commit_count as u64);
        assert_eq!(
            response["incomplete_reasons"],
            json!(["output_byte_limit_reached"])
        );
        let entries = response["entries"].as_array().unwrap();
        assert!(!entries.is_empty() && entries.len() < commit_count);
        assert!(response["output_bytes"].as_u64().unwrap() > 0);
        assert!(response["output_bytes"].as_u64().unwrap() <= 262_144);
        let oracle = git_history_oracle(&repo, &commit_tip, "src/big.c");
        assert_eq!(oracle.len(), commit_count);
        assert_eq!(
            entries,
            &oracle[..entries.len()],
            "output cap must keep a newest-first prefix"
        );
        assert!(response.get("next_cursor").is_none());
        assert!(response.get("next_offset").is_none());
        let _ = client.finish();
    }

    // A real 256-commit scan-cap fixture requires 256 sequential Git
    // `diff-tree` processes inside the fixed 256 scan budget. On Windows debug
    // hosts that exceeds the adapter's fixed 30s absolute backend transport, so
    // the real fixed 256 KiB output cap is covered here and the explicit mock
    // backend covers `commit_scan_limit_reached` partial passthrough; the
    // existing #70 server tests cover HTTP commit-scan semantics.
}

// ---------------------------------------------------------------------------
// Controlled mock backend test: explicitly NOT a real Git fixture. Used only to
// exercise typed 401/404/409/500 passthrough, empty-partial preservation and
// response shape/identity/budget/type validation.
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
                        let limit = query_value(&pairs, "limit")
                            .map(|value| value.parse::<u64>().unwrap())
                            .unwrap_or(20);
                        let partial_response = json!({
                            "snapshot_id": pin,
                            "recorded_commit": "b".repeat(40),
                            "path": path,
                            "limit": limit,
                            "max_commits_scanned": 256,
                            "max_output_bytes": 262144,
                            "entries": [],
                            "commits_scanned": 0,
                            "output_bytes": 0,
                            "complete": false,
                            "truncated": false,
                            "shallow": true,
                            "renames_followed": false,
                            "rename_boundary_note": "mock",
                            "incomplete_reasons": ["shallow_repository"]
                        });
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
                            "mismatch.c" => {
                                let mut response = partial_response.clone();
                                response["snapshot_id"] = json!("other-pin");
                                response["complete"] = json!(true);
                                response["shallow"] = json!(false);
                                response["incomplete_reasons"] = json!([]);
                                (200, "OK", response)
                            }
                            "partial.c" => (200, "OK", partial_response),
                            "scancap.c" => {
                                let mut response = partial_response.clone();
                                response["entries"] = json!([{
                                    "commit": "1".repeat(40),
                                    "parents": ["2".repeat(40)],
                                    "author_name": "Mock Scan Author",
                                    "author_email": "scan-mock@example.test",
                                    "author_time": 1700000003,
                                    "committer_time": 1700000004,
                                    "subject": "mock scan cap entry"
                                }]);
                                response["commits_scanned"] = json!(256);
                                response["output_bytes"] = json!(123);
                                response["complete"] = json!(false);
                                response["truncated"] = json!(true);
                                response["shallow"] = json!(false);
                                response["incomplete_reasons"] =
                                    json!(["commit_scan_limit_reached"]);
                                (200, "OK", response)
                            }
                            "otherlimit.c" => {
                                let mut response = partial_response.clone();
                                response["limit"] = json!(99);
                                (200, "OK", response)
                            }
                            "wrongbudget.c" => {
                                let mut response = partial_response.clone();
                                response["max_commits_scanned"] = json!(255);
                                (200, "OK", response)
                            }
                            "wrongentry.c" => {
                                let mut response = partial_response.clone();
                                response["entries"] = json!([{
                                    "commit": 7,
                                    "parents": [],
                                    "author_name": "Mock",
                                    "author_email": "mock@example.test",
                                    "author_time": 1700000001,
                                    "committer_time": 1700000002,
                                    "subject": "bad commit type"
                                }]);
                                (200, "OK", response)
                            }
                            _ => (
                                200,
                                "OK",
                                json!({
                                    "snapshot_id": pin,
                                    "recorded_commit": "c".repeat(40),
                                    "path": path,
                                    "limit": limit,
                                    "max_commits_scanned": 256,
                                    "max_output_bytes": 262144,
                                    "entries": [{
                                        "commit": "d".repeat(40),
                                        "parents": ["e".repeat(40), "f".repeat(40)],
                                        "author_name": "Mock Author",
                                        "author_email": "mock@example.test",
                                        "author_time": 1700000001,
                                        "committer_time": 1700000002,
                                        "subject": "mock controlled backend"
                                    }],
                                    "commits_scanned": 1,
                                    "output_bytes": 321,
                                    "complete": true,
                                    "truncated": false,
                                    "shallow": false,
                                    "renames_followed": false,
                                    "rename_boundary_note": "mock",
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
fn mcp_stdio_file_history_controlled_mock_backend_401_404_409_500_empty_partial_and_validation() {
    let binary = env!("CARGO_BIN_EXE_xref");
    let mock = MockBackend::start();
    let mut client = McpClient::start(binary, &mock.url());
    let _ = client.init();

    for (path, status, code) in [
        ("auth.c", 401, "unauthorized"),
        ("missing.c", 404, "not_found"),
        ("unavail.c", 409, "snapshot_revision_unavailable"),
        ("boom.c", 500, "internal"),
    ] {
        let result = client.call_tool(
            "openxref_file_history",
            history_args("mock-pin", path, None),
        );
        assert_eq!(mock.take_requests().len(), 1, "{path}");
        let outer = &result["result"];
        assert_eq!(outer["isError"], true, "{path}: {outer}");
        assert_mcp_text_matches_structured(outer);
        assert_eq!(outer["structuredContent"]["code"], code, "{path}");
        assert_eq!(outer["_meta"]["http_status"], status, "{path}");
        assert!(outer["structuredContent"].get("response").is_none());
    }

    let partial = client.call_tool(
        "openxref_file_history",
        history_args("mock-pin", "partial.c", None),
    );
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
    assert_eq!(response["entries"], json!([]));

    // Explicitly mock-only fixed-budget commit scan partial: never flattened
    // to empty complete success and clearly not claimed as a real Git fixture.
    let scancap = client.call_tool(
        "openxref_file_history",
        history_args("mock-pin", "scancap.c", None),
    );
    assert_eq!(mock.take_requests().len(), 1);
    let outer = &scancap["result"];
    assert_eq!(outer["isError"], false, "{scancap}");
    assert_mcp_text_matches_structured(outer);
    let response = &outer["structuredContent"]["response"];
    assert_eq!(response["commits_scanned"], 256);
    assert_eq!(response["complete"], false);
    assert_eq!(response["truncated"], true);
    assert_eq!(response["shallow"], false);
    assert_eq!(
        response["incomplete_reasons"],
        json!(["commit_scan_limit_reached"])
    );
    assert_eq!(response["entries"].as_array().unwrap().len(), 1);

    let mismatch = client.call_tool(
        "openxref_file_history",
        history_args("mock-pin", "mismatch.c", None),
    );
    assert_eq!(mock.take_requests().len(), 1);
    let outer = &mismatch["result"];
    assert_eq!(outer["isError"], true, "{mismatch}");
    assert_mcp_text_matches_structured(outer);
    assert_eq!(outer["structuredContent"]["code"], "snapshot_mismatch");
    assert_eq!(outer["_meta"]["http_status"], 409);
    assert!(outer["_meta"]["hint"].as_str().unwrap().contains("re-pin"));
    assert!(outer["structuredContent"].get("response").is_none());

    for (path, label) in [
        ("otherlimit.c", "limit mismatch"),
        ("wrongbudget.c", "fixed budget mismatch"),
        ("wrongentry.c", "entry type mismatch"),
    ] {
        let result = client.call_tool(
            "openxref_file_history",
            history_args("mock-pin", path, None),
        );
        assert_eq!(mock.take_requests().len(), 1, "{label}");
        let outer = &result["result"];
        assert_eq!(outer["isError"], true, "{label}: {outer}");
        assert_mcp_text_matches_structured(outer);
        assert_eq!(
            outer["structuredContent"]["code"], "internal",
            "{label}: {outer}"
        );
        assert!(outer["structuredContent"].get("response").is_none());
    }

    let ok = client.call_tool(
        "openxref_file_history",
        history_args("mock-pin", "slice.c", None),
    );
    assert_eq!(mock.take_requests().len(), 1);
    let outer = &ok["result"];
    assert_eq!(outer["isError"], false, "{ok}");
    assert_mcp_text_matches_structured(outer);
    let response = &outer["structuredContent"]["response"];
    assert_eq!(response["limit"], 20);
    assert_eq!(response["max_commits_scanned"], 256);
    assert_eq!(response["max_output_bytes"], 262144);
    assert_eq!(response["entries"][0]["commit"], "d".repeat(40));
    assert_eq!(
        response["entries"][0]["parents"],
        json!(["e".repeat(40), "f".repeat(40)])
    );
    assert_eq!(
        outer["structuredContent"]["requested"]["limit"],
        Value::Null
    );
    assert_eq!(outer["structuredContent"]["requested"]["path"], "slice.c");

    let limited = client.call_tool(
        "openxref_file_history",
        history_args("mock-pin", "slice.c", Some(5)),
    );
    assert_eq!(mock.take_requests().len(), 1);
    let outer = &limited["result"];
    assert_eq!(outer["isError"], false, "{limited}");
    assert_mcp_text_matches_structured(outer);
    assert_eq!(outer["structuredContent"]["response"]["limit"], 5);
    assert_eq!(outer["structuredContent"]["requested"]["limit"], 5);

    // Local invalid calls must not issue any mock HTTP request, and a valid
    // request afterwards must recover.
    let invalid = client.call_tool(
        "openxref_file_history",
        json!({"snapshot_id": "mock-pin", "path": "slice.c", "limit": 101}),
    );
    assert!(mock.take_requests().is_empty());
    assert_eq!(
        invalid["result"]["structuredContent"]["code"],
        "bad_request"
    );
    let recovered = client.call_tool(
        "openxref_file_history",
        history_args("mock-pin", "slice.c", None),
    );
    assert_eq!(mock.take_requests().len(), 1);
    assert_eq!(recovered["result"]["isError"], false);
    let _ = client.finish();
    assert!(mock.take_requests().is_empty());
}
