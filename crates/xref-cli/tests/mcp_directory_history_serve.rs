//! Real `xref serve` + raw MCP stdio tests for `openxref_directory_history`
//! (#174), a thin adapter over `GET /api/v1/directory/history` (#93).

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

const DIR_CN: &str = "src/中文 空格+%[1] 目录";
const DIR_NFC: &str = "src/caf\u{00e9}+%[1] nfc";
const DIR_NFD: &str = "src/cafe\u{0301}+%[1] nfd";
const DIR_CN_EXTRA: &str = "src/中文 空格+%[1] 目录_extra";
const DIR_FILE: &str = "src/中文 空格+%[1] 目录/deep/file.txt";
const SIMPLE_DIR: &str = "src/area";
const SIMPLE_FILE: &str = "src/area/a.txt";
const MISSING_DIR: &str = "src/no-such-directory";

// Each test spawns real Git-heavy server processes; serialize them in-process
// so the fixed 30s MCP backend wall deadline is not squeezed by sibling tests
// competing for Git subprocess startup on slow Windows debug hosts.
static SERIAL_TEST_LOCK: Mutex<()> = Mutex::new(());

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
    git(
        root,
        &["config", "user.email", "mcp-directory-history@example.test"],
    );
    git(root, &["config", "user.name", "MCP Directory History Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    // Keep literal NFC/NFD fixture directory paths byte-exact on macOS too.
    git(root, &["config", "core.precomposeunicode", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn fast_import_commits(root: &Path, count: usize, subject: Option<&str>) -> String {
    let branch = git(root, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let base = git(root, &["rev-parse", "HEAD"]);
    let mut stream = String::new();
    for index in 0..count {
        let mark = index + 1;
        let message = match subject {
            Some(prefix) => format!("{prefix} {index}"),
            None => format!("fast-import empty commit {index}"),
        };
        stream.push_str(&format!(
            "commit refs/heads/{branch}\nmark :{mark}\nauthor Fast Import <fast@example.test> {} +0000\ncommitter Fast Import <fast@example.test> {} +0000\ndata {}\n{}\n",
            1_700_000_000u64 + index as u64,
            1_700_000_000u64 + index as u64,
            message.len(),
            message
        ));
        if index == 0 {
            stream.push_str(&format!("from {base}\n"));
        } else {
            stream.push_str(&format!("from :{index}\n"));
        }
        if subject.is_some() {
            let content = format!("v{index}\n");
            stream.push_str(&format!(
                "M 100644 inline {SIMPLE_FILE}\ndata {}\n{}",
                content.len(),
                content
            ));
        }
    }
    stream.push_str("done\n");
    let mut child = Command::new("git")
        .current_dir(root)
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn git fast-import");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stream.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "git fast-import failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    git(root, &["reset", "--hard", "-q", &branch]);
    git(root, &["rev-parse", "HEAD"])
}

fn build_generation(root: &Path, index: &Path) -> String {
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop, "test fixture expects a new generation");
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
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

fn decode_chunked(mut data: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = find_subsequence(data, b"\r\n")
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing chunk line"))?;
        let line = std::str::from_utf8(&data[..line_end])
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad chunk line"))?;
        let size = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad chunk size"))?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        let total = size
            .checked_add(2)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "chunk overflow"))?;
        if data.len() < total || &data[size..total] != b"\r\n" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated chunk body",
            ));
        }
        out.extend_from_slice(&data[..size]);
        data = &data[total..];
    }
}

fn http_get(port: u16, path: &str) -> io::Result<(u16, Value)> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(150)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes())?;
    stream.flush()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let header_end = find_subsequence(&raw, b"\r\n\r\n").ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "missing HTTP response headers")
    })?;
    let headers = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid headers"))?;
    let status = headers
        .split("\r\n")
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid status line"))?;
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
        body = decode_chunked(&body)?;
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
    Ok((status, value))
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

fn start_server_with_env(
    binary: &str,
    index: &Path,
    repo: &Path,
    port: u16,
    extra_args: &[&str],
    envs: &[(&str, &str)],
) -> Server {
    let mut command = Command::new(binary);
    command.args(["serve", "-i"]).arg(index).arg("-r").arg(repo);
    command.args(extra_args);
    for (key, value) in envs {
        command.env(key, value);
    }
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
        if let Ok((200, _)) = http_get(port, "/api/v1/health") {
            return server;
        }
        assert!(
            Instant::now() < deadline,
            "xref serve did not become healthy"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn start_server(binary: &str, index: &Path, repo: &Path, port: u16, extra_args: &[&str]) -> Server {
    start_server_with_env(binary, index, repo, port, extra_args, &[])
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

fn directory_uri(pin: &str, path: &str) -> String {
    format!(
        "/api/v1/directory/history?snapshot_id={}&path={}",
        percent_encode(pin),
        percent_encode(path)
    )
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
                "clientInfo": {"name": "mcp-directory-history-test", "version": "1.0"}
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
                        client.set_read_timeout(Some(Duration::from_secs(120))).ok();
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
                            .set_read_timeout(Some(Duration::from_secs(120)))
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

fn assert_mcp_text_matches_structured(result: &Value) {
    let content = result["content"].as_array().unwrap();
    assert_eq!(content.len(), 1, "{result}");
    assert_eq!(content[0]["type"], "text");
    let text_json: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text_json, result["structuredContent"]);
}

fn oracle_tree_oid(repo: &Path, commit: &str, path: &str) -> Option<String> {
    let output = Command::new("git")
        .current_dir(repo)
        .args(["ls-tree", "-z", commit, "--", path])
        .output()
        .unwrap();
    if !output.status.success() {
        return None;
    }
    for record in output.stdout.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let tab = record.iter().position(|byte| *byte == b'\t').unwrap();
        if &record[tab + 1..] != path.as_bytes() {
            continue;
        }
        let meta = String::from_utf8_lossy(&record[..tab]);
        let mut fields = meta.split_whitespace();
        let _mode = fields.next().unwrap();
        let kind = fields.next().unwrap();
        let oid = fields.next().unwrap();
        if kind == "tree" {
            return Some(oid.to_string());
        }
        return None;
    }
    None
}

fn oracle_commit_entry(repo: &Path, commit: &str) -> Value {
    let raw_commit = git(repo, &["cat-file", "commit", commit]);
    let parents: Vec<String> = raw_commit
        .lines()
        .filter_map(|line| line.strip_prefix("parent ").map(str::to_string))
        .collect();
    let raw = git(
        repo,
        &[
            "show",
            "-s",
            "--format=%H%x00%an%x00%ae%x00%at%x00%ct%x00%s",
            commit,
        ],
    );
    let fields: Vec<&str> = raw.split('\0').collect();
    assert_eq!(fields.len(), 6, "unexpected show output: {raw:?}");
    json!({
        "commit": fields[0],
        "parents": parents,
        "author_name": fields[1],
        "author_email": fields[2],
        "author_time": fields[3].parse::<i64>().unwrap(),
        "committer_time": fields[4].parse::<i64>().unwrap(),
        "subject": fields[5],
    })
}

fn oracle_first_parent_tree_entries(repo: &Path, anchor: &str, path: &str) -> Vec<Value> {
    let sequence = git(repo, &["rev-list", "--first-parent", anchor]);
    let commits: Vec<&str> = sequence
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let mut entries = Vec::new();
    for (index, commit) in commits.iter().enumerate() {
        let current = oracle_tree_oid(repo, commit, path);
        let parent = if index + 1 < commits.len() {
            oracle_tree_oid(repo, commits[index + 1], path)
        } else {
            None
        };
        if current != parent {
            entries.push(oracle_commit_entry(repo, commit));
        }
    }
    entries
}

fn entry_commits(body: &Value) -> Vec<String> {
    body["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["commit"].as_str().unwrap().to_string())
        .collect()
}

fn assert_directory_response_shape(body: &Value, pin: &str, path: &str) {
    let object = body.as_object().expect("response object");
    let keys: std::collections::BTreeSet<&str> = object.keys().map(String::as_str).collect();
    let expected: std::collections::BTreeSet<&str> = [
        "snapshot_id",
        "recorded_commit",
        "path",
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
    ]
    .into_iter()
    .collect();
    assert_eq!(keys, expected, "{body}");
    assert_eq!(body["snapshot_id"], pin);
    assert_eq!(body["path"], path);
    assert_eq!(body["max_commits_scanned"], 256);
    assert_eq!(body["max_output_bytes"], 262_144);
    assert!(body["recorded_commit"]
        .as_str()
        .is_some_and(|v| !v.is_empty()));
    assert!(body["commits_scanned"].as_u64().is_some());
    assert!(body["output_bytes"].as_u64().is_some());
    assert!(body["has_next"].is_boolean());
    assert!(body["range_exhausted"].is_boolean());
    assert!(body["complete"].is_boolean());
    assert!(body["truncated"].is_boolean());
    assert!(body["shallow"].is_boolean());
    assert_eq!(body["renames_followed"], false);
    assert!(body["rename_boundary_note"].is_string());
    assert!(body["incomplete_reasons"]
        .as_array()
        .unwrap()
        .iter()
        .all(Value::is_string));
    for entry in body["entries"].as_array().unwrap() {
        let keys: std::collections::BTreeSet<&str> = entry
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let expected: std::collections::BTreeSet<&str> = [
            "commit",
            "parents",
            "author_name",
            "author_email",
            "author_time",
            "committer_time",
            "subject",
        ]
        .into_iter()
        .collect();
        assert_eq!(keys, expected, "{entry}");
        assert!(entry["commit"].as_str().is_some_and(|v| !v.is_empty()));
        assert!(entry["parents"]
            .as_array()
            .unwrap()
            .iter()
            .all(Value::is_string));
        assert!(entry["author_name"].is_string());
        assert!(entry["author_email"].is_string());
        assert!(entry["author_time"].as_i64().is_some());
        assert!(entry["committer_time"].as_i64().is_some());
        assert!(entry["subject"].is_string());
    }
    for forbidden in ["root", "repo", "next_page_token", "cursor", "next_cursor"] {
        assert!(
            body.get(forbidden).is_none(),
            "unexpected {forbidden}: {body}"
        );
    }
}

fn directory_args(pin: &str, path: &str) -> Value {
    json!({"snapshot_id": pin, "path": path})
}

fn directory_mcp_success(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: Option<u16>,
    pin: &str,
    path: &str,
    label: &str,
) -> Value {
    let result = client.call_tool("openxref_directory_history", directory_args(pin, path));
    let requests = proxy.take_requests();
    assert_eq!(requests.len(), 1, "{label}: {requests:?}");
    let (method, req_path, pairs) = parse_captured_get(&requests[0]);
    assert_eq!(method, "GET", "{label}");
    assert_eq!(req_path, "/api/v1/directory/history", "{label}");
    assert_eq!(pairs.len(), 2, "{label}: {pairs:?}");
    assert_eq!(pairs[0].0, "snapshot_id", "{label}");
    assert_eq!(pairs[1].0, "path", "{label}");
    assert_eq!(query_value(&pairs, "snapshot_id"), Some(pin), "{label}");
    assert_eq!(query_value(&pairs, "path"), Some(path), "{label}");
    let raw_target = requests[0].split_whitespace().nth(1).unwrap();
    assert_eq!(raw_target, directory_uri(pin, path), "{label}");
    assert!(!raw_target.contains('+'), "{label}: {raw_target}");
    assert!(!raw_target.contains(' '), "{label}: {raw_target}");
    if path.contains('%') {
        assert!(!raw_target.contains("%2525"), "{label}: single encoding");
    }
    if path.contains('+') && path.contains('%') {
        assert!(
            raw_target.contains("%2B%25"),
            "{label}: literal +/% encoded once: {raw_target}"
        );
    }
    let outer = &result["result"];
    assert_eq!(outer["isError"], false, "{label}: {outer}");
    assert_mcp_text_matches_structured(outer);
    let structured = &outer["structuredContent"];
    assert_eq!(structured["snapshot_id"], pin, "{label}");
    assert_eq!(structured["requested"], json!({"path": path}), "{label}");
    assert_eq!(
        structured["provenance"],
        json!({"endpoint": "/api/v1/directory/history", "snapshot_id": pin}),
        "{label}"
    );
    assert!(structured.get("limits").is_none(), "{label}");
    let response = structured["response"].clone();
    assert_directory_response_shape(&response, pin, path);
    if let Some(port) = port {
        let (status, direct) = http_get(port, &directory_uri(pin, path)).unwrap();
        assert_eq!(status, 200, "{label}: {direct}");
        assert_eq!(response, direct, "{label}");
    }
    response
}

#[allow(clippy::too_many_arguments)]
fn directory_mcp_error(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: Option<u16>,
    pin: &str,
    path: &str,
    expected_status: u16,
    expected_code: &str,
    expected_requests: usize,
    label: &str,
) -> Value {
    let result = client.call_tool("openxref_directory_history", directory_args(pin, path));
    let requests = proxy.take_requests();
    assert_eq!(requests.len(), expected_requests, "{label}: {requests:?}");
    let outer = &result["result"];
    assert_eq!(outer["isError"], true, "{label}: {outer}");
    assert_mcp_text_matches_structured(outer);
    assert!(
        outer["structuredContent"].get("response").is_none(),
        "{label}"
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
        assert_eq!(req_path, "/api/v1/directory/history", "{label}");
        assert_eq!(query_value(&pairs, "snapshot_id"), Some(pin), "{label}");
        assert_eq!(query_value(&pairs, "path"), Some(path), "{label}");
        assert_eq!(
            requests[0].split_whitespace().nth(1).unwrap(),
            directory_uri(pin, path),
            "{label}"
        );
        if expected_status == 409 && expected_code == "snapshot_mismatch" {
            assert!(
                outer["_meta"]["hint"].as_str().unwrap().contains("re-pin"),
                "{label}: {outer}"
            );
        }
    }
    if let Some(port) = port {
        if expected_requests == 1 {
            let (status, direct) = http_get(port, &directory_uri(pin, path)).unwrap();
            assert_eq!(status, expected_status, "{label}: {direct}");
            assert_eq!(
                outer["structuredContent"], direct,
                "{label}: backend error envelope must be authoritative"
            );
        }
    }
    outer["structuredContent"].clone()
}

fn directory_mcp_error_zero(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    args: Value,
    label: &str,
) {
    let result = client.call_tool("openxref_directory_history", args);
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

struct MainFixture {
    _tmp: tempfile::TempDir,
    repo: std::path::PathBuf,
    index: std::path::PathBuf,
    gen_a: String,
    gen_b: String,
    gen_c: String,
    commit_a: String,
    commit_b: String,
    commit_c: String,
    delete_commit: String,
    recreate_commit: String,
    merge_commit: String,
    side_commit: String,
}

fn build_main_fixture() -> MainFixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, DIR_FILE, "cn v0\n");
    write(&repo, &format!("{DIR_NFC}/file.txt"), "nfc v0\n");
    write(&repo, &format!("{DIR_NFD}/file.txt"), "nfd v0\n");
    write(&repo, &format!("{DIR_CN_EXTRA}/noise.txt"), "noise0\n");
    write(&repo, "other.txt", "other0\n");
    let _root = commit_all(&repo, "root add literal directories");
    write(&repo, DIR_FILE, "cn v1\n");
    write(&repo, &format!("{DIR_NFC}/file.txt"), "nfc v1\n");
    write(&repo, &format!("{DIR_NFD}/file.txt"), "nfd v1\n");
    write(&repo, &format!("{DIR_CN_EXTRA}/noise.txt"), "noise1\n");
    let commit_a = commit_all(&repo, "A: edit literal target directories");
    let gen_a = build_generation(&repo, &index);

    write(&repo, &format!("{DIR_CN_EXTRA}/noise.txt"), "noise2\n");
    let _sibling_only = commit_all(&repo, "sibling prefix edit must not hit target");
    let main_branch = git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    git(&repo, &["checkout", "-q", "-b", "feature_dir"]);
    write(
        &repo,
        &format!("{DIR_CN}/side.txt"),
        "side branch target file\n",
    );
    let side_commit = commit_all(&repo, "side branch adds target file");
    git(&repo, &["checkout", "-q", &main_branch]);
    write(&repo, "other.txt", "main edited\n");
    let _main_before_merge = commit_all(&repo, "main edits unrelated");
    git(
        &repo,
        &[
            "merge",
            "--no-ff",
            "-q",
            "feature_dir",
            "-m",
            "merge side target change",
        ],
    );
    let merge_commit = git(&repo, &["rev-parse", "HEAD"]);
    let commit_b = merge_commit.clone();
    let gen_b = build_generation(&repo, &index);

    git(&repo, &["rm", "-r", "-q", "--", DIR_CN]);
    let delete_commit = commit_all(&repo, "delete target directory");
    write(&repo, &format!("{DIR_CN}/recreated.txt"), "recreated\n");
    let recreate_commit = commit_all(&repo, "recreate target directory");
    write(&repo, "other.txt", "c edited\n");
    let commit_c = commit_all(&repo, "C: unrelated edit after recreate");
    let gen_c = build_generation(&repo, &index);
    assert_ne!(gen_a, gen_b);
    assert_ne!(gen_b, gen_c);
    assert_ne!(commit_a, commit_b);
    assert_ne!(commit_b, commit_c);
    assert_ne!(side_commit, merge_commit);
    MainFixture {
        _tmp: tmp,
        repo,
        index,
        gen_a,
        gen_b,
        gen_c,
        commit_a,
        commit_b,
        commit_c,
        delete_commit,
        recreate_commit,
        merge_commit,
        side_commit,
    }
}

#[test]
fn mcp_stdio_directory_history_real_git_abc_oracle_literal_paths_and_current_isolation() {
    let _serial = SERIAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let fx = build_main_fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let port_b = free_port();
    let port_c = free_port();
    let _serve_a = start_server(
        binary,
        &fx.index,
        &fx.repo,
        port_a,
        &["--snapshot", &fx.gen_a],
    );
    let _serve_b = start_server(
        binary,
        &fx.index,
        &fx.repo,
        port_b,
        &["--snapshot", &fx.gen_b],
    );
    let _serve_c = start_server(
        binary,
        &fx.index,
        &fx.repo,
        port_c,
        &["--snapshot", &fx.gen_c],
    );

    // Advance the worktree/index to D and dirty it after A/B/C servers loaded.
    write(&fx.repo, "other.txt", "D after servers\n");
    let commit_d = commit_all(&fx.repo, "D after pinned servers started");
    let gen_d = build_generation(&fx.repo, &fx.index);
    assert_ne!(fx.gen_c, gen_d);
    assert_eq!(commit_d, git(&fx.repo, &["rev-parse", "HEAD"]));
    write(&fx.repo, "other.txt", "DIRTY LIVE ONLY\n");
    write(
        &fx.repo,
        &format!("{DIR_CN}/dirty_untracked.txt"),
        "dirty\n",
    );

    let proxy_a = RecordingProxy::start(port_a);
    let proxy_b = RecordingProxy::start(port_b);
    let proxy_c = RecordingProxy::start(port_c);
    let mut client_a = McpClient::start(binary, &proxy_a.url());
    let mut client_b = McpClient::start(binary, &proxy_b.url());
    let mut client_c = McpClient::start(binary, &proxy_c.url());
    let init = client_a.init();
    let _ = client_b.init();
    let _ = client_c.init();
    let instructions = init["result"]["instructions"].as_str().unwrap();
    for needle in [
        "openxref_directory_history",
        "GET /api/v1/directory/history",
        "snapshot_mismatch",
        "no cursor",
    ] {
        assert!(
            instructions.contains(needle),
            "missing {needle}: {instructions}"
        );
    }
    let listed = client_a.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 17);
    let tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_directory_history")
        .expect("openxref_directory_history tool");
    assert_eq!(
        tool["inputSchema"]["required"],
        json!(["snapshot_id", "path"])
    );
    assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    let props = tool["inputSchema"]["properties"].as_object().unwrap();
    assert_eq!(props.len(), 2);
    assert_eq!(props["snapshot_id"]["type"], "string");
    assert_eq!(props["snapshot_id"]["minLength"], 1);
    assert_eq!(props["path"]["type"], "string");
    assert_eq!(props["path"]["minLength"], 1);
    assert_eq!(props["path"]["maxLength"], 4096);
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    assert_eq!(tool["annotations"]["destructiveHint"], false);
    assert_eq!(tool["annotations"]["idempotentHint"], true);
    assert_eq!(tool["annotations"]["openWorldHint"], false);
    let desc = tool["description"].as_str().unwrap();
    for needle in [
        "GET /api/v1/directory/history",
        "max_commits_scanned=256",
        "max_output_bytes=262144",
        "zero backend request",
        "409 snapshot_mismatch",
        "has_next",
        "range_exhausted",
        "incomplete_reasons",
        "never flattened",
    ] {
        assert!(desc.contains(needle), "missing {needle}: {desc}");
    }

    // A/B/C full field parity with direct HTTP and an independent raw Git
    // first-parent tree-OID + commit-metadata oracle for all literal dirs.
    for (label, client, proxy, port, pin, commit, paths) in [
        (
            "A",
            &mut client_a,
            &proxy_a,
            port_a,
            &fx.gen_a,
            &fx.commit_a,
            vec![DIR_CN],
        ),
        (
            "B",
            &mut client_b,
            &proxy_b,
            port_b,
            &fx.gen_b,
            &fx.commit_b,
            vec![DIR_CN, DIR_NFC, DIR_NFD],
        ),
        (
            "C",
            &mut client_c,
            &proxy_c,
            port_c,
            &fx.gen_c,
            &fx.commit_c,
            vec![DIR_CN],
        ),
    ] {
        for path in paths {
            let response = directory_mcp_success(client, proxy, Some(port), pin, path, label);
            assert_eq!(response["recorded_commit"], commit.as_str());
            assert_eq!(response["max_commits_scanned"], 256);
            assert_eq!(response["max_output_bytes"], 262_144);
            assert_eq!(response["complete"], true);
            assert_eq!(response["truncated"], false);
            assert_eq!(response["shallow"], false);
            assert_eq!(response["has_next"], false);
            assert_eq!(response["range_exhausted"], true);
            assert_eq!(response["renames_followed"], false);
            assert_eq!(response["incomplete_reasons"], json!([]));
            let oracle = oracle_first_parent_tree_entries(&fx.repo, commit, path);
            assert_eq!(
                response["entries"],
                json!(oracle),
                "{label} {path} raw Git oracle mismatch"
            );
            let commits = entry_commits(&response);
            assert!(
                !commits.contains(&fx.side_commit),
                "non-first-parent side commit must not enter: {path}"
            );
            if label == "B" && path == DIR_CN {
                assert!(commits.contains(&fx.merge_commit));
            }
            if label == "C" && path == DIR_CN {
                assert!(commits.contains(&fx.delete_commit));
                assert!(commits.contains(&fx.recreate_commit));
                assert!(!commits.contains(&fx.commit_c));
            }
            if label == "B" && path != DIR_CN {
                assert!(!commits.contains(&fx.merge_commit));
            }
        }
    }
    // Merge entry retains both parents in order.
    let b_cn_before_dirty = directory_mcp_success(
        &mut client_b,
        &proxy_b,
        None,
        &fx.gen_b,
        DIR_CN,
        "B CN after CURRENT advanced and dirty",
    );
    let merge_entry = b_cn_before_dirty["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["commit"] == fx.merge_commit.as_str())
        .expect("merge entry");
    assert_eq!(merge_entry["parents"].as_array().unwrap().len(), 2);
    assert_eq!(merge_entry["parents"][1], fx.side_commit.as_str());
    assert_eq!(b_cn_before_dirty["recorded_commit"], fx.commit_b.as_str());

    // Old pins never silently switch to the advanced CURRENT/D generations.
    let _ = directory_mcp_error(
        &mut client_b,
        &proxy_b,
        None,
        &fx.gen_c,
        DIR_CN,
        409,
        "snapshot_mismatch",
        1,
        "pinned B rejects C pin",
    );
    let _ = directory_mcp_error(
        &mut client_c,
        &proxy_c,
        None,
        &gen_d,
        DIR_CN,
        409,
        "snapshot_mismatch",
        1,
        "pinned C rejects D pin",
    );

    let _ = client_a.finish();
    let _ = client_b.finish();
    let _ = client_c.finish();
    let _ = proxy_a.take_requests();
    let _ = proxy_b.take_requests();
    let _ = proxy_c.take_requests();
}

#[test]
fn mcp_stdio_directory_history_local_boundaries_wrong_pin_and_http_errors() {
    let _serial = SERIAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, SIMPLE_FILE, "v1\n");
    write(&repo, "other.txt", "o1\n");
    let _commit_a = commit_all(&repo, "A add area");
    let gen_a = build_generation(&repo, &index);
    write(&repo, SIMPLE_FILE, "v2\n");
    let commit_b = commit_all(&repo, "B edit area");
    let gen_b = build_generation(&repo, &index);
    assert_ne!(gen_a, gen_b);
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let _serve = start_server(binary, &index, &repo, port, &["--snapshot", &gen_b]);
    let proxy = RecordingProxy::start(port);
    let mut client = McpClient::start(binary, &proxy.url());
    let _ = client.init();

    let path_4097_ascii = "a".repeat(4097);
    let path_4097_utf8 = format!("{}ab", "\u{4e2d}".repeat(1365));
    assert_eq!(path_4097_utf8.len(), 4097);
    let path_4097_e = format!("{}x", "\u{00e9}".repeat(2048));
    assert_eq!(path_4097_e.len(), 4097);
    let mut local_cases = vec![
        json!({"path": SIMPLE_DIR}),
        json!({"snapshot_id": "", "path": SIMPLE_DIR}),
        json!({"snapshot_id": " ", "path": SIMPLE_DIR}),
        json!({"snapshot_id": "\t", "path": SIMPLE_DIR}),
        json!({"snapshot_id": "\u{00a0}", "path": SIMPLE_DIR}),
        json!({"snapshot_id": " \t ", "path": SIMPLE_DIR}),
        json!({"snapshot_id": Value::Null, "path": SIMPLE_DIR}),
        json!({"snapshot_id": 7, "path": SIMPLE_DIR}),
        json!({"snapshot_id": true, "path": SIMPLE_DIR}),
        json!({"snapshot_id": [], "path": SIMPLE_DIR}),
        json!({"snapshot_id": {}, "path": SIMPLE_DIR}),
        json!({"snapshot_id": gen_b}),
        json!({"snapshot_id": gen_b, "path": Value::Null}),
        json!({"snapshot_id": gen_b, "path": 7}),
        json!({"snapshot_id": gen_b, "path": true}),
        json!({"snapshot_id": gen_b, "path": []}),
        json!({"snapshot_id": gen_b, "path": {}}),
        json!({"snapshot_id": gen_b, "path": ""}),
        json!({"snapshot_id": gen_b, "path": "."}),
        json!({"snapshot_id": gen_b, "path": ".."}),
        json!({"snapshot_id": gen_b, "path": "/"}),
        json!({"snapshot_id": gen_b, "path": "/abs"}),
        json!({"snapshot_id": gen_b, "path": "src//area"}),
        json!({"snapshot_id": gen_b, "path": "src/area/"}),
        json!({"snapshot_id": gen_b, "path": "./area"}),
        json!({"snapshot_id": gen_b, "path": "src/./area"}),
        json!({"snapshot_id": gen_b, "path": "../area"}),
        json!({"snapshot_id": gen_b, "path": "src/../area"}),
        json!({"snapshot_id": gen_b, "path": "src\\area"}),
        json!({"snapshot_id": gen_b, "path": "src/a\u{0000}b"}),
        json!({"snapshot_id": gen_b, "path": "src/a\tb"}),
        json!({"snapshot_id": gen_b, "path": "src/a\nb"}),
        json!({"snapshot_id": gen_b, "path": "src/a\rb"}),
        json!({"snapshot_id": gen_b, "path": path_4097_ascii}),
        json!({"snapshot_id": gen_b, "path": path_4097_utf8}),
        json!({"snapshot_id": gen_b, "path": path_4097_e}),
        json!({"snapshot_id": "wrong-pin", "path": "../escape"}),
        json!({"snapshot_id": "wrong-pin", "path": path_4097_ascii}),
        json!({"snapshot_id": "wrong-pin", "path": SIMPLE_DIR, "repo": "x"}),
        json!({"snapshot_id": "wrong-pin", "path": SIMPLE_DIR, "limit": 1}),
        json!({"snapshot_id": "\t", "path": SIMPLE_FILE}),
    ];
    for field in [
        "repo",
        "root",
        "commit",
        "revision",
        "limit",
        "cursor",
        "next_cursor",
        "page_token",
        "max_commits_scanned",
        "max_output_bytes",
        "budget",
        "offset",
        "since",
        "ref",
        "git",
    ] {
        let mut args = directory_args(&gen_b, SIMPLE_DIR);
        args[field] = json!(1);
        local_cases.push(args);
    }
    for (index, args) in local_cases.iter().enumerate() {
        directory_mcp_error_zero(
            &mut client,
            &proxy,
            args.clone(),
            &format!("local invalid case {index}: {args}"),
        );
    }

    // Wrong non-empty pin remains pin-priority 409 for existing and missing
    // directories, forwarded byte-literally once.
    for path in [SIMPLE_DIR, MISSING_DIR] {
        let _ = directory_mcp_error(
            &mut client,
            &proxy,
            Some(port),
            &gen_a,
            path,
            409,
            "snapshot_mismatch",
            1,
            "wrong pin existing/missing directory",
        );
    }
    // Padded/wrapped exact loaded pins are never trimmed into a match.
    let mut wrapped_cases = 0usize;
    for wrapped in [
        format!(" {gen_b}"),
        format!("{gen_b} "),
        format!(" {gen_b} "),
        format!("\t{gen_b}\t"),
        format!("\u{00a0}{gen_b}\u{00a0}"),
    ] {
        for path in [SIMPLE_DIR, MISSING_DIR] {
            let _ = directory_mcp_error(
                &mut client,
                &proxy,
                Some(port),
                &wrapped,
                path,
                409,
                "snapshot_mismatch",
                1,
                "wrapped pin existing/missing directory",
            );
            wrapped_cases += 1;
        }
    }
    assert_eq!(wrapped_cases, 10);

    // Exact 4096-byte ASCII/CJK paths are locally valid and forwarded once;
    // missing/non-tree/regular-file paths are typed 404 not_found.
    let path_4096_ascii = "a".repeat(4096);
    let path_4096_cjk = format!("{}a", "\u{4e2d}".repeat(1365));
    assert_eq!(path_4096_cjk.len(), 4096);
    for (path, label) in [
        (path_4096_ascii.as_str(), "4096 ascii"),
        (path_4096_cjk.as_str(), "4096 cjk"),
        (MISSING_DIR, "missing directory"),
        (SIMPLE_FILE, "regular file is not a tree"),
    ] {
        let error = directory_mcp_error(
            &mut client,
            &proxy,
            Some(port),
            &gen_b,
            path,
            404,
            "not_found",
            1,
            label,
        );
        if path == SIMPLE_FILE {
            assert!(
                error["error"].as_str().unwrap().contains("not a tree"),
                "{error}"
            );
        }
    }
    let initial = directory_mcp_success(
        &mut client,
        &proxy,
        Some(port),
        &gen_b,
        SIMPLE_DIR,
        "initial recovery baseline",
    );
    assert_eq!(initial["recorded_commit"], commit_b.as_str());
    let recovered = directory_mcp_success(
        &mut client,
        &proxy,
        None,
        &gen_b,
        SIMPLE_DIR,
        "recovery after errors",
    );
    assert_eq!(recovered, initial);
    let _ = client.finish();
    let _ = proxy.take_requests();
}

#[test]
fn mcp_stdio_directory_history_real_git_trace_zero_growth_and_positive_control() {
    let _serial = SERIAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, SIMPLE_FILE, "v1\n");
    let _commit = commit_all(&repo, "add area");
    let gen = build_generation(&repo, &index);
    let before_git = tree_snapshot(&repo.join(".git"));
    let before_repo = tree_snapshot(&repo);
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let trace = tmp.path().join("git-trace.log");
    fs::write(&trace, b"").unwrap();
    let trace_text = trace.to_str().unwrap().to_string();
    let _serve = start_server_with_env(
        binary,
        &index,
        &repo,
        port,
        &["--snapshot", &gen],
        &[("GIT_TRACE", &trace_text)],
    );
    let proxy = RecordingProxy::start(port);
    let mut client = McpClient::start(binary, &proxy.url());
    let _ = client.init();
    assert_eq!(fs::metadata(&trace).unwrap().len(), 0);

    let mut negative_pins = vec!["gen-wrong".to_string()];
    for wrapped in [
        format!(" {gen}"),
        format!("{gen} "),
        format!(" {gen} "),
        format!("\t{gen}\t"),
        format!("\u{00a0}{gen}\u{00a0}"),
    ] {
        negative_pins.push(wrapped);
    }
    for pin in &negative_pins {
        for path in [SIMPLE_DIR, MISSING_DIR] {
            let before = fs::metadata(&trace).unwrap().len();
            let _ = directory_mcp_error(
                &mut client,
                &proxy,
                Some(port),
                pin,
                path,
                409,
                "snapshot_mismatch",
                1,
                "GIT_TRACE negative control",
            );
            assert_eq!(
                fs::metadata(&trace).unwrap().len(),
                before,
                "wrong/padded pin must cause zero Git trace growth: {pin:?} {path}"
            );
        }
    }
    assert_eq!(fs::metadata(&trace).unwrap().len(), 0);

    // Correct pin + missing directory is a positive control that reaches Git
    // and returns typed 404; a valid directory grows the trace further.
    let before_positive = fs::metadata(&trace).unwrap().len();
    let _ = directory_mcp_error(
        &mut client,
        &proxy,
        Some(port),
        &gen,
        MISSING_DIR,
        404,
        "not_found",
        1,
        "GIT_TRACE positive missing directory",
    );
    let after_missing = fs::metadata(&trace).unwrap().len();
    assert!(
        after_missing > before_positive,
        "correct pin + missing directory positive control must cause Git trace growth"
    );
    let _ = directory_mcp_success(
        &mut client,
        &proxy,
        None,
        &gen,
        SIMPLE_DIR,
        "GIT_TRACE positive existing directory",
    );
    let after_existing = fs::metadata(&trace).unwrap().len();
    assert!(after_existing > after_missing);
    let trace_contents = fs::read_to_string(&trace).unwrap();
    let lower = trace_contents.to_ascii_lowercase();
    assert!(!lower.contains("fetch"));
    assert!(!lower.contains("git-remote"));
    assert!(!lower.contains("checkout"));
    assert_eq!(tree_snapshot(&repo.join(".git")), before_git);
    assert_eq!(tree_snapshot(&repo), before_repo);
    assert!(!repo.join(".git").join("index.lock").exists());
    let _ = client.finish();
    let _ = proxy.take_requests();
}

fn tree_snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let file_type = entry.file_type().unwrap();
            assert!(!file_type.is_symlink(), "unexpected symlink: {path:?}");
            let rel = path.strip_prefix(root).unwrap().to_string_lossy();
            let rel = rel.replace('\\', "/");
            if file_type.is_dir() {
                out.insert(format!("{rel}/"), Vec::new());
                walk(root, &path, out);
            } else {
                out.insert(rel, fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

#[test]
fn mcp_stdio_directory_history_real_scan_output_caps_shallow_and_missing_object() {
    let _serial = SERIAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let binary = env!("CARGO_BIN_EXE_xref");

    // 1) Real 256-commit scan cap with an empty partial result.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("scan-repo");
        let index = tmp.path().join("scan-index");
        init_repo(&repo);
        write(&repo, SIMPLE_FILE, "unchanged target\n");
        let _root = commit_all(&repo, "root add target");
        let head = fast_import_commits(&repo, 260, None);
        let gen = build_generation(&repo, &index);
        let port = free_port();
        let _serve = start_server(binary, &index, &repo, port, &["--snapshot", &gen]);
        // Direct real TCP HTTP: scanning 256 first-parent commits invokes 256
        // real Git ls-tree subprocesses, which exceeds the MCP adapter's fixed
        // 30s wall deadline on a slow Windows debug host, so the real 256-scan
        // backend bound is verified directly over TCP here; MCP parser/proxy
        // paths are covered by the other real HTTP/raw MCP cases in this file.
        let (status, response) = http_get(port, &directory_uri(&gen, SIMPLE_DIR)).unwrap();
        assert_eq!(status, 200, "{response}");
        assert_directory_response_shape(&response, &gen, SIMPLE_DIR);
        assert_eq!(response["recorded_commit"], head.as_str());
        assert_eq!(response["entries"], json!([]));
        assert_eq!(response["commits_scanned"], 256);
        assert_eq!(response["output_bytes"], 0);
        assert_eq!(response["has_next"], false);
        assert_eq!(response["range_exhausted"], false);
        assert_eq!(response["complete"], false);
        assert_eq!(response["truncated"], true);
        assert_eq!(response["shallow"], false);
        assert_eq!(
            response["incomplete_reasons"],
            json!(["commit_scan_limit_reached"])
        );
    }

    // 2) Real fixed 262144-byte output cap partial before the scan cap.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("byte-repo");
        let index = tmp.path().join("byte-index");
        init_repo(&repo);
        write(&repo, SIMPLE_FILE, "v0\n");
        let _root = commit_all(&repo, "root add area");
        let subject = format!("bytecap {}", "s".repeat(16000));
        let head = fast_import_commits(&repo, 30, Some(&subject));
        let gen = build_generation(&repo, &index);
        let port = free_port();
        let _serve = start_server(binary, &index, &repo, port, &["--snapshot", &gen]);
        let proxy = RecordingProxy::start(port);
        let mut client = McpClient::start(binary, &proxy.url());
        let _ = client.init();
        let response = directory_mcp_success(
            &mut client,
            &proxy,
            Some(port),
            &gen,
            SIMPLE_DIR,
            "real output byte cap partial",
        );
        assert_eq!(response["recorded_commit"], head.as_str());
        assert_eq!(response["complete"], false);
        assert_eq!(response["truncated"], true);
        assert_eq!(response["has_next"], true);
        assert_eq!(response["range_exhausted"], false);
        assert_eq!(response["shallow"], false);
        assert_eq!(
            response["incomplete_reasons"],
            json!(["output_byte_limit_reached"])
        );
        assert!(response["output_bytes"].as_u64().unwrap() <= 262_144);
        assert!(!response["entries"].as_array().unwrap().is_empty());
        assert!(
            response["commits_scanned"].as_u64().unwrap()
                > response["entries"].as_array().unwrap().len() as u64
        );
        let _ = client.finish();
        let _ = proxy.take_requests();
    }

    // 3) Real shallow boundary is explicit empty partial, never complete/404.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("shallow-repo");
        let index = tmp.path().join("shallow-index");
        init_repo(&repo);
        write(&repo, SIMPLE_FILE, "v1\n");
        let _root = commit_all(&repo, "shallow root");
        write(&repo, SIMPLE_FILE, "v2\n");
        let boundary = commit_all(&repo, "shallow boundary");
        fs::write(repo.join(".git").join("shallow"), format!("{boundary}\n")).unwrap();
        assert_eq!(
            git(&repo, &["rev-parse", "--is-shallow-repository"]),
            "true"
        );
        let gen = build_generation(&repo, &index);
        let port = free_port();
        let _serve = start_server(binary, &index, &repo, port, &["--snapshot", &gen]);
        let proxy = RecordingProxy::start(port);
        let mut client = McpClient::start(binary, &proxy.url());
        let _ = client.init();
        let response = directory_mcp_success(
            &mut client,
            &proxy,
            None,
            &gen,
            SIMPLE_DIR,
            "real shallow partial",
        );
        assert_eq!(response["shallow"], true);
        assert_eq!(response["complete"], false);
        assert_eq!(response["truncated"], false);
        assert_eq!(
            response["incomplete_reasons"],
            json!(["shallow_repository"])
        );
        assert_eq!(response["entries"], json!([]));
        let _ = client.finish();
        let _ = proxy.take_requests();
    }

    // 4) Real missing anchor target tree object -> typed history_object_missing.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("missing-tree-repo");
        let index = tmp.path().join("missing-tree-index");
        init_repo(&repo);
        write(&repo, SIMPLE_FILE, "v1\n");
        let _root = commit_all(&repo, "missing root");
        write(&repo, SIMPLE_FILE, "v2\n");
        let head = commit_all(&repo, "missing head");
        let gen = build_generation(&repo, &index);
        let tree_oid = git(&repo, &["rev-parse", &format!("{head}:{SIMPLE_DIR}")]);
        let tree_object = repo
            .join(".git")
            .join("objects")
            .join(&tree_oid[..2])
            .join(&tree_oid[2..]);
        assert!(tree_object.is_file(), "expected loose tree object");
        fs::remove_file(&tree_object).unwrap();
        let port = free_port();
        let _serve = start_server(binary, &index, &repo, port, &["--snapshot", &gen]);
        let proxy = RecordingProxy::start(port);
        let mut client = McpClient::start(binary, &proxy.url());
        let _ = client.init();
        let _ = directory_mcp_error(
            &mut client,
            &proxy,
            None,
            &gen,
            SIMPLE_DIR,
            409,
            "history_object_missing",
            1,
            "real missing target tree object",
        );
        let _ = client.finish();
        let _ = proxy.take_requests();
    }
}

fn assert_provenance_error(
    binary: &str,
    index: &Path,
    repo: &Path,
    gen: &str,
    path: &str,
    expected_code: &str,
    label: &str,
) {
    let port = free_port();
    let _serve = start_server(binary, index, repo, port, &["--snapshot", gen]);
    let proxy = RecordingProxy::start(port);
    let mut client = McpClient::start(binary, &proxy.url());
    let _ = client.init();
    let _ = directory_mcp_error(
        &mut client,
        &proxy,
        Some(port),
        gen,
        path,
        409,
        expected_code,
        1,
        label,
    );
    let _ = client.finish();
    let _ = proxy.take_requests();
}

#[test]
fn mcp_stdio_directory_history_real_dirty_legacy_non_git_partial_and_root_errors() {
    let _serial = SERIAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let binary = env!("CARGO_BIN_EXE_xref");

    // Dirty serving snapshot -> 409 snapshot_revision_unavailable.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("dirty-repo");
        let index = tmp.path().join("dirty-index");
        init_repo(&repo);
        write(&repo, SIMPLE_FILE, "v1\n");
        let _clean = commit_all(&repo, "clean base");
        let gen_a = build_generation(&repo, &index);
        assert!(!gen_a.is_empty());
        write(&repo, SIMPLE_FILE, "dirty worktree bytes\n");
        let gen_dirty = build_generation(&repo, &index);
        assert_provenance_error(
            binary,
            &index,
            &repo,
            &gen_dirty,
            SIMPLE_DIR,
            "snapshot_revision_unavailable",
            "real dirty snapshot",
        );
    }

    // Legacy manifest missing source_revision -> 409 snapshot_revision_unavailable.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("legacy-repo");
        let index = tmp.path().join("legacy-index");
        init_repo(&repo);
        write(&repo, SIMPLE_FILE, "v1\n");
        let _root = commit_all(&repo, "legacy root");
        let gen = build_generation(&repo, &index);
        let manifest_path = index.join("generations").join(&gen).join("manifest.json");
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        manifest.as_object_mut().unwrap().remove("source_revision");
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        assert_provenance_error(
            binary,
            &index,
            &repo,
            &gen,
            SIMPLE_DIR,
            "snapshot_revision_unavailable",
            "real legacy manifest",
        );
    }

    // Non-Git directory snapshot -> 409 snapshot_revision_unavailable.
    {
        let tmp = tempfile::tempdir().unwrap();
        let plain = tmp.path().join("plain");
        let index = tmp.path().join("plain-index");
        write(&plain, SIMPLE_FILE, "v1\n");
        let gen = build_generation(&plain, &index);
        assert_provenance_error(
            binary,
            &index,
            &plain,
            &gen,
            SIMPLE_DIR,
            "snapshot_revision_unavailable",
            "real non-Git snapshot",
        );
    }

    // Partial/promisor marker -> 409 history_repository_unsupported.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("partial-repo");
        let index = tmp.path().join("partial-index");
        init_repo(&repo);
        write(&repo, SIMPLE_FILE, "v1\n");
        let _root = commit_all(&repo, "partial root");
        let gen = build_generation(&repo, &index);
        git(&repo, &["config", "extensions.partialClone", "origin"]);
        assert_provenance_error(
            binary,
            &index,
            &repo,
            &gen,
            SIMPLE_DIR,
            "history_repository_unsupported",
            "real partial clone marker",
        );
    }

    // Explicit authorized root that is not a Git worktree -> 409
    // history_repository_unavailable (no fallback to manifest root).
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("valid-repo");
        let index = tmp.path().join("valid-index");
        init_repo(&repo);
        write(&repo, SIMPLE_FILE, "v1\n");
        let _root = commit_all(&repo, "valid root");
        let gen = build_generation(&repo, &index);
        let non_git = tmp.path().join("not-a-repo");
        fs::create_dir_all(&non_git).unwrap();
        assert_provenance_error(
            binary,
            &index,
            &non_git,
            &gen,
            SIMPLE_DIR,
            "history_repository_unavailable",
            "real non-Git authorized root",
        );
    }
}
