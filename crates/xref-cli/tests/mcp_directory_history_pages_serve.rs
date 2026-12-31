//! Real `xref serve` + raw MCP stdio tests for `openxref_directory_history_pages`
//! (#178), a thin adapter over the operator-opt-in paged directory-history route
//! `GET /api/v1/directory/history/pages` (#96).

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::SearcherPool;
use xref_server::DirectoryHistoryPagesOptions;

const TARGET: &str = "src/中文 空格+%[1] 目录";
const TARGET_FILE: &str = "src/中文 空格+%[1] 目录/deep/file.txt";
const TARGET_OTHER: &str = "src/other-area";
const TARGET_NFC: &str = "src/caf\u{00e9}+%[1] nfc";
const TARGET_NFD: &str = "src/cafe\u{0301}+%[1] nfd";
const TARGET_A: &str = "src/page-a";
const TARGET_B: &str = "src/page-b";
const TARGET_SIBLING: &str = "src/中文 空格+%[1] 目录_extra";
const TARGET_COLON: &str = "src/colon:literal+%[1]";
const MISSING_FILE: &str = "src/no-such-directory";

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
        &[
            "config",
            "user.email",
            "mcp-directory-history-pages@example.test",
        ],
    );
    git(
        root,
        &["config", "user.name", "MCP Directory History Pages Test"],
    );
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.precomposeunicode", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn fast_import_commits(root: &Path, count: usize, subject: Option<&str>, path: &str) -> String {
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
                "M 100644 inline {path}\ndata {}\n{}",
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

fn initial_uri(pin: &str, path: &str, page_size: Option<u64>) -> String {
    let mut uri = format!(
        "/api/v1/directory/history/pages?snapshot_id={}&path={}",
        percent_encode(pin),
        percent_encode(path)
    );
    if let Some(page_size) = page_size {
        uri.push_str(&format!("&page_size={page_size}"));
    }
    uri
}

fn token_uri(token: &str) -> String {
    format!(
        "/api/v1/directory/history/pages?page_token={}",
        percent_encode(token)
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
                "clientInfo": {"name": "mcp-directory-history-pages-test", "version": "1.0"}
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

fn oracle_directory_history_entries(repo: &Path, anchor: &str, path: &str) -> Vec<Value> {
    let sequence = git(repo, &["rev-list", "--first-parent", anchor]);
    let commits: Vec<&str> = sequence
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let tree_oids: Vec<Option<String>> = commits
        .iter()
        .map(|commit| oracle_tree_oid(repo, commit, path))
        .collect();
    let mut entries = Vec::new();
    for (index, commit) in commits.iter().enumerate() {
        let current = &tree_oids[index];
        let entry = oracle_commit_entry(repo, commit);
        let parents = entry["parents"].as_array().unwrap();
        let changed = if index + 1 < commits.len() {
            current != &tree_oids[index + 1]
        } else {
            // A true Git root with no parents records creation when present;
            // a shallow boundary still lists its unavailable parent and must
            // not be fabricated as a root addition.
            parents.is_empty() && current.is_some()
        };
        if changed {
            entries.push(entry);
        }
    }
    entries
}

fn expected_keys_18() -> std::collections::BTreeSet<&'static str> {
    [
        "snapshot_id",
        "recorded_commit",
        "path",
        "page_size",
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
        "next_page_token",
    ]
    .into_iter()
    .collect()
}

fn assert_directory_history_page_shape(body: &Value) {
    let object = body.as_object().expect("response object");
    let keys: std::collections::BTreeSet<&str> = object.keys().map(String::as_str).collect();
    assert_eq!(keys, expected_keys_18(), "{body}");
    assert!(body["snapshot_id"].as_str().is_some_and(|v| !v.is_empty()));
    assert!(body["recorded_commit"]
        .as_str()
        .is_some_and(|v| !v.is_empty()));
    assert!(body["path"].as_str().is_some_and(|v| !v.is_empty()));
    assert!((1..=100).contains(&body["page_size"].as_u64().unwrap()));
    assert!(body["max_commits_scanned"].as_u64().is_some());
    assert!(body["max_output_bytes"].as_u64().is_some());
    assert!(body["commits_scanned"].as_u64().is_some());
    assert!(body["output_bytes"].as_u64().is_some());
    for key in [
        "has_next",
        "range_exhausted",
        "complete",
        "truncated",
        "shallow",
        "renames_followed",
    ] {
        assert!(body[key].is_boolean(), "{key}: {body}");
    }
    assert_eq!(body["renames_followed"], false);
    assert!(body["rename_boundary_note"].is_string());
    assert!(body["incomplete_reasons"]
        .as_array()
        .unwrap()
        .iter()
        .all(Value::is_string));
    let has_next = body["has_next"].as_bool().unwrap();
    match &body["next_page_token"] {
        Value::Null => assert!(!has_next, "{body}"),
        Value::String(token) => {
            assert!(has_next, "{body}");
            assert!(!token.is_empty());
        }
        other => panic!("unexpected next_page_token: {other}"),
    }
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
}

fn assert_page_parity_except_token(mcp_response: &Value, direct_response: &Value, label: &str) {
    let keys = expected_keys_18();
    for key in &keys {
        assert!(mcp_response.get(*key).is_some(), "{label}: missing {key}");
        assert!(
            direct_response.get(*key).is_some(),
            "{label}: direct missing {key}"
        );
        if *key == "next_page_token" {
            assert_eq!(
                mcp_response[*key].is_null(),
                direct_response[*key].is_null(),
                "{label}: token null parity"
            );
            assert_eq!(
                mcp_response[*key].is_string(),
                direct_response[*key].is_string(),
                "{label}: token presence parity"
            );
        } else {
            assert_eq!(
                mcp_response[*key], direct_response[*key],
                "{label}: field {key} parity"
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn initial_mcp_success(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: Option<u16>,
    pin: &str,
    path: &str,
    page_size: Option<u64>,
    label: &str,
) -> Value {
    let mut args = json!({"snapshot_id": pin, "path": path});
    if let Some(size) = page_size {
        args["page_size"] = json!(size);
    }
    let result = client.call_tool("openxref_directory_history_pages", args);
    let requests = proxy.take_requests();
    assert_eq!(requests.len(), 1, "{label}: {requests:?}");
    let (method, req_path, pairs) = parse_captured_get(&requests[0]);
    assert_eq!(method, "GET", "{label}");
    assert_eq!(req_path, "/api/v1/directory/history/pages", "{label}");
    let expected_count = if page_size.is_some() { 3 } else { 2 };
    assert_eq!(pairs.len(), expected_count, "{label}: {pairs:?}");
    assert_eq!(pairs[0].0, "snapshot_id", "{label}");
    assert_eq!(pairs[1].0, "path", "{label}");
    assert_eq!(query_value(&pairs, "snapshot_id"), Some(pin), "{label}");
    assert_eq!(query_value(&pairs, "path"), Some(path), "{label}");
    if let Some(size) = page_size {
        assert_eq!(pairs[2].0, "page_size", "{label}");
        assert_eq!(
            query_value(&pairs, "page_size"),
            Some(size.to_string().as_str()),
            "{label}"
        );
    } else {
        assert_eq!(query_value(&pairs, "page_size"), None, "{label}");
    }
    let raw_target = requests[0].split_whitespace().nth(1).unwrap();
    assert_eq!(
        raw_target,
        initial_uri(pin, path, page_size),
        "{label}: query encoded once"
    );
    assert!(
        !raw_target.contains('+'),
        "{label}: literal space must be %20: {raw_target}"
    );
    assert!(!raw_target.contains(' '), "{label}: {raw_target}");
    if path.contains('%') {
        assert!(!raw_target.contains("%2525"), "{label}: double encoding");
    }
    if path.contains('+') && path.contains('%') {
        assert!(
            raw_target.contains("%2B%25"),
            "{label}: literal +/% encoded once"
        );
    }
    let outer = &result["result"];
    assert_eq!(outer["isError"], false, "{label}: {outer}");
    assert_mcp_text_matches_structured(outer);
    let structured = &outer["structuredContent"];
    assert_eq!(structured["snapshot_id"], pin, "{label}");
    assert_eq!(
        structured["requested"],
        json!({
            "path": path,
            "page_size": page_size.map(Value::from).unwrap_or(Value::Null),
        }),
        "{label}"
    );
    assert_eq!(
        structured["provenance"],
        json!({"endpoint": "/api/v1/directory/history/pages", "snapshot_id": pin}),
        "{label}"
    );
    assert!(structured.get("limits").is_none(), "{label}");
    let response = structured["response"].clone();
    assert_directory_history_page_shape(&response);
    assert_eq!(response["snapshot_id"], pin, "{label}");
    assert_eq!(response["path"], path, "{label}");
    let expected_page_size = page_size.unwrap_or(20);
    assert_eq!(response["page_size"], expected_page_size, "{label}");
    if let Some(port) = port {
        let (status, direct) = http_get(port, &initial_uri(pin, path, page_size)).unwrap();
        assert_eq!(status, 200, "{label}: direct {direct}");
        assert_directory_history_page_shape(&direct);
        assert_page_parity_except_token(&response, &direct, label);
    }
    response
}

fn continue_mcp_success(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: Option<u16>,
    token: &str,
    label: &str,
) -> Value {
    let result = client.call_tool(
        "openxref_directory_history_pages",
        json!({"page_token": token}),
    );
    let requests = proxy.take_requests();
    assert_eq!(requests.len(), 1, "{label}: {requests:?}");
    let (method, req_path, pairs) = parse_captured_get(&requests[0]);
    assert_eq!(method, "GET", "{label}");
    assert_eq!(req_path, "/api/v1/directory/history/pages", "{label}");
    assert_eq!(pairs.len(), 1, "{label}: {pairs:?}");
    assert_eq!(pairs[0].0, "page_token", "{label}");
    assert_eq!(query_value(&pairs, "page_token"), Some(token), "{label}");
    assert_eq!(
        requests[0].split_whitespace().nth(1).unwrap(),
        token_uri(token),
        "{label}: token encoded once"
    );
    let outer = &result["result"];
    assert_eq!(outer["isError"], false, "{label}: {outer}");
    assert_mcp_text_matches_structured(outer);
    let structured = &outer["structuredContent"];
    let response = structured["response"].clone();
    assert_directory_history_page_shape(&response);
    assert_eq!(
        structured["snapshot_id"], response["snapshot_id"],
        "{label}"
    );
    assert_eq!(
        structured["requested"],
        json!({"page_token": token}),
        "{label}"
    );
    assert_eq!(
        structured["provenance"],
        json!({
            "endpoint": "/api/v1/directory/history/pages",
            "snapshot_id": response["snapshot_id"].as_str().unwrap(),
        }),
        "{label}"
    );
    let _ = port;
    response
}

#[allow(clippy::too_many_arguments)]
fn mcp_error(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: Option<u16>,
    args: Value,
    expected_status: u16,
    expected_code: &str,
    expected_requests: usize,
    label: &str,
) -> Value {
    let result = client.call_tool("openxref_directory_history_pages", args);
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
    if expected_status == 409 && expected_code == "snapshot_mismatch" {
        assert!(
            outer["_meta"]["hint"].as_str().unwrap().contains("re-pin"),
            "{label}: {outer}"
        );
    }
    if expected_requests == 1 {
        let (method, req_path, _) = parse_captured_get(&requests[0]);
        assert_eq!(method, "GET", "{label}");
        assert_eq!(req_path, "/api/v1/directory/history/pages", "{label}");
        if let Some(port) = port {
            let target = requests[0].split_whitespace().nth(1).unwrap();
            let (status, direct) = http_get(port, target).unwrap();
            assert_eq!(status, expected_status, "{label}: {direct}");
            assert_eq!(
                outer["structuredContent"], direct,
                "{label}: backend error envelope must be authoritative"
            );
        }
    }
    outer["structuredContent"].clone()
}

fn mcp_local_error_zero(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    args: Value,
    expected_code: &str,
    label: &str,
) {
    let result = client.call_tool("openxref_directory_history_pages", args);
    assert!(
        proxy.take_requests().is_empty(),
        "{label}: local invalid request must not reach backend"
    );
    let outer = &result["result"];
    assert_eq!(outer["isError"], true, "{label}: {outer}");
    assert_mcp_text_matches_structured(outer);
    assert_eq!(
        outer["structuredContent"]["code"], expected_code,
        "{label}: {outer}"
    );
    assert_eq!(outer["structuredContent"]["retryable"], false, "{label}");
    assert_eq!(outer["_meta"]["http_status"], 400, "{label}: {outer}");
    assert!(
        outer["structuredContent"].get("response").is_none(),
        "{label}"
    );
}

struct RouterServer {
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    join: Option<thread::JoinHandle<()>>,
}

impl Drop for RouterServer {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn start_router_server(
    index: &Path,
    repo: &Path,
    generation: &str,
    options: DirectoryHistoryPagesOptions,
) -> (RouterServer, String, u16) {
    let pool = SearcherPool::open_generation(index, generation, 2).unwrap();
    let snap = pool.snapshot_id().to_string();
    let app = xref_server::router_with_workers_and_paged_histories(
        pool,
        None,
        2,
        Vec::new(),
        Some(repo.to_path_buf()),
        None,
        Some(options),
    );
    let port = free_port();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let join = thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
                .await
                .unwrap();
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });
    });
    let server = RouterServer {
        shutdown: Some(tx),
        join: Some(join),
    };
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok((200, _)) = http_get(port, "/api/v1/health") {
            return (server, snap, port);
        }
        assert!(
            Instant::now() < deadline,
            "test router did not become healthy"
        );
        thread::sleep(Duration::from_millis(25));
    }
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
    merge_commit: String,
    side_commit: String,
    sibling_commit: String,
    unrelated_commit: String,
}

fn build_main_fixture() -> MainFixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, "src/other.txt", "other0\n");
    write(&repo, &format!("{TARGET_OTHER}/noise.txt"), "area0\n");
    write(&repo, &format!("{TARGET_SIBLING}/noise.txt"), "noise0\n");
    write(&repo, TARGET_FILE, "cn v0\n");
    write(&repo, &format!("{TARGET_NFC}/file.txt"), "nfc v0\n");
    write(&repo, &format!("{TARGET_NFD}/file.txt"), "nfd v0\n");
    let _root = commit_all(&repo, "root add literal directories");
    write(&repo, TARGET_FILE, "cn v1\n");
    write(&repo, &format!("{TARGET_NFC}/file.txt"), "nfc v1\n");
    write(&repo, &format!("{TARGET_NFD}/file.txt"), "nfd v1\n");
    let commit_a1 = commit_all(&repo, "A1 edit literal target directories");

    write(&repo, &format!("{TARGET_SIBLING}/noise.txt"), "noise1\n");
    write(&repo, &format!("{TARGET_OTHER}/noise.txt"), "area1\n");
    let sibling_commit = commit_all(&repo, "unrelated sibling prefix and other subtree edit");

    write(&repo, TARGET_FILE, "cn v2\n");
    write(&repo, &format!("{TARGET}/extra.txt"), "extra\n");
    let commit_a = commit_all(&repo, "A2 edit target directory again");
    let gen_a = build_generation(&repo, &index);
    assert_ne!(commit_a, commit_a1);

    let main_branch = git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    git(&repo, &["checkout", "-q", "-b", "feature_dir_pages"]);
    write(&repo, TARGET_FILE, "cn v2-side\n");
    let side_commit = commit_all(&repo, "side branch direct target subtree change");
    git(&repo, &["checkout", "-q", &main_branch]);
    write(&repo, &format!("{TARGET_OTHER}/noise.txt"), "area-main\n");
    let unrelated_commit = commit_all(&repo, "main unrelated first-parent edit");
    git(
        &repo,
        &[
            "merge",
            "--no-ff",
            "-q",
            "feature_dir_pages",
            "-m",
            "merge feature direct target subtree change",
        ],
    );
    let merge_commit = git(&repo, &["rev-parse", "HEAD"]);
    write(&repo, TARGET_FILE, "cn v3-after-merge\n");
    let commit_b = commit_all(&repo, "B edit target after merge");
    let gen_b = build_generation(&repo, &index);

    write(&repo, TARGET_FILE, "cn v4\n");
    write(&repo, &format!("{TARGET_OTHER}/noise.txt"), "area-c\n");
    let commit_c = commit_all(&repo, "C edit target and unrelated area");
    let gen_c = build_generation(&repo, &index);
    assert_ne!(gen_a, gen_b);
    assert_ne!(gen_b, gen_c);
    assert_ne!(commit_a, commit_b);
    assert_ne!(commit_b, commit_c);
    assert_ne!(side_commit, merge_commit);
    assert_ne!(sibling_commit, unrelated_commit);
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
        merge_commit,
        side_commit,
        sibling_commit,
        unrelated_commit,
    }
}

fn initial_direct(port: u16, pin: &str, path: &str, page_size: Option<u64>) -> Value {
    let uri = initial_uri(pin, path, page_size);
    let (status, body) = http_get(port, &uri).unwrap();
    assert_eq!(status, 200, "direct {uri}: {body}");
    assert_directory_history_page_shape(&body);
    body
}

fn continue_direct(port: u16, token: &str) -> Value {
    let uri = token_uri(token);
    let (status, body) = http_get(port, &uri).unwrap();
    assert_eq!(status, 200, "direct continuation: {body}");
    assert_directory_history_page_shape(&body);
    body
}

fn assert_tool_inventory_and_schema(init: &Value, listed: &Value) {
    let instructions = init["result"]["instructions"].as_str().unwrap();
    for needle in [
        "openxref_directory_history_pages",
        "GET /api/v1/directory/history/pages",
        "page_token",
        "page_size",
        "snapshot_mismatch",
        "directory_history_pages_unavailable",
        "invalid_page_token",
        "next_page_token",
        "lost continuation response must not be blindly retried",
        "idempotentHint=false",
    ] {
        assert!(
            instructions.contains(needle),
            "instructions missing {needle}"
        );
    }
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 23, "exactly twenty-three read-only tools");
    let mut non_idempotent = 0usize;
    for tool in tools {
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert_eq!(tool["annotations"]["destructiveHint"], false);
        assert_eq!(tool["annotations"]["openWorldHint"], false);
        let expected_idempotent = !matches!(
            tool["name"].as_str(),
            Some("openxref_file_history_pages" | "openxref_directory_history_pages")
        );
        assert_eq!(
            tool["annotations"]["idempotentHint"], expected_idempotent,
            "{}",
            tool["name"]
        );
        if !expected_idempotent {
            non_idempotent += 1;
        }
    }
    assert_eq!(
        non_idempotent, 2,
        "only the two single-use pagination tools are non-idempotent"
    );
    let tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_directory_history_pages")
        .expect("openxref_directory_history_pages tool");
    let schema = &tool["inputSchema"];
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["additionalProperties"], false);
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(
        props
            .keys()
            .map(String::as_str)
            .collect::<std::collections::BTreeSet<_>>(),
        ["snapshot_id", "path", "page_size", "page_token"]
            .into_iter()
            .collect()
    );
    assert_eq!(props["snapshot_id"]["type"], "string");
    assert_eq!(props["snapshot_id"]["minLength"], 1);
    assert_eq!(props["path"]["type"], "string");
    assert_eq!(props["path"]["minLength"], 1);
    assert_eq!(props["path"]["maxLength"], 4096);
    assert_eq!(props["page_size"]["type"], "integer");
    assert_eq!(props["page_size"]["minimum"], 1);
    assert_eq!(props["page_size"]["maximum"], 100);
    assert_eq!(props["page_size"]["default"], 20);
    assert_eq!(props["page_token"]["type"], "string");
    assert_eq!(props["page_token"]["minLength"], 1);
    let branches = schema["oneOf"].as_array().unwrap();
    assert_eq!(branches.len(), 2);
    for branch in branches {
        assert_eq!(branch["type"], "object");
        assert_eq!(branch["additionalProperties"], false);
    }
    let initial = branches
        .iter()
        .find(|branch| branch["required"] == json!(["snapshot_id", "path"]))
        .expect("initial schema branch");
    let initial_props = initial["properties"].as_object().unwrap();
    assert_eq!(
        initial_props
            .keys()
            .map(String::as_str)
            .collect::<std::collections::BTreeSet<_>>(),
        ["snapshot_id", "path", "page_size"].into_iter().collect()
    );
    let continuation = branches
        .iter()
        .find(|branch| branch["required"] == json!(["page_token"]))
        .expect("continuation schema branch");
    let continuation_props = continuation["properties"].as_object().unwrap();
    assert_eq!(
        continuation_props
            .keys()
            .map(String::as_str)
            .collect::<std::collections::BTreeSet<_>>(),
        ["page_token"].into_iter().collect()
    );
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    assert_eq!(tool["annotations"]["destructiveHint"], false);
    assert_eq!(tool["annotations"]["idempotentHint"], false);
    assert_eq!(tool["annotations"]["openWorldHint"], false);
    let desc = tool["description"].as_str().unwrap();
    for needle in [
        "GET /api/v1/directory/history/pages",
        "max_commits_scanned=256",
        "max_output_bytes=262144",
        "default 20",
        "never clamped",
        "zero backend request",
        "409 snapshot_mismatch",
        "directory_history_pages_unavailable",
        "invalid_page_token",
        "18 fields",
        "next_page_token",
        "terminal null",
        "No capability preflight GET",
        "No automatic pagination",
        "lost continuation response must not be blindly retried",
        "idempotentHint annotation is false",
        "whitespace-only path is a legal literal",
        "literal NFC/NFD/space/`+`/`%`/glob-like/colon",
    ] {
        assert!(
            desc.contains(needle),
            "tool description missing {needle}: {desc}"
        );
    }
}

#[test]
fn mcp_stdio_directory_history_pages_disabled_opt_in_real_abc_pagination_oracle() {
    let _serial = SERIAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let fx = build_main_fixture();
    let binary = env!("CARGO_BIN_EXE_xref");

    // Disabled by default: typed 409 directory_history_pages_unavailable
    // passes through unchanged (never an empty page/404), while local invalid
    // shape is still rejected locally with zero backend GET.
    let port_disabled = free_port();
    let _serve_disabled = start_server(
        binary,
        &fx.index,
        &fx.repo,
        port_disabled,
        &["--snapshot", &fx.gen_a],
    );
    let proxy_disabled = RecordingProxy::start(port_disabled);
    let mut client_disabled = McpClient::start(binary, &proxy_disabled.url());
    let init_disabled = client_disabled.init();
    let listed_disabled = client_disabled.request("tools/list", json!({}));
    assert_tool_inventory_and_schema(&init_disabled, &listed_disabled);
    let disabled = mcp_error(
        &mut client_disabled,
        &proxy_disabled,
        Some(port_disabled),
        json!({"snapshot_id": fx.gen_a, "path": TARGET}),
        409,
        "directory_history_pages_unavailable",
        1,
        "disabled default server",
    );
    assert_eq!(disabled["retryable"], false);
    assert!(disabled.get("entries").is_none());
    mcp_local_error_zero(
        &mut client_disabled,
        &proxy_disabled,
        json!({"snapshot_id": fx.gen_a, "path": TARGET, "page_token": "opaque"}),
        "bad_request",
        "disabled server still validates locally first",
    );
    let _ = client_disabled.finish();
    let _ = proxy_disabled.take_requests();
    drop(_serve_disabled);

    // Real A/B/C pinned servers explicitly enable the paged directory route.
    let port_a = free_port();
    let port_b = free_port();
    let port_c = free_port();
    let _serve_a = start_server(
        binary,
        &fx.index,
        &fx.repo,
        port_a,
        &["--directory-history-pages", "--snapshot", &fx.gen_a],
    );
    let _serve_b = start_server(
        binary,
        &fx.index,
        &fx.repo,
        port_b,
        &["--directory-history-pages", "--snapshot", &fx.gen_b],
    );
    let _serve_c = start_server(
        binary,
        &fx.index,
        &fx.repo,
        port_c,
        &["--directory-history-pages", "--snapshot", &fx.gen_c],
    );
    let (status, caps) = http_get(port_b, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["directory_history_pages"], true);
    assert_eq!(
        caps["limits"]["directory_history_pages_page_size_default"],
        20
    );
    assert_eq!(caps["limits"]["directory_history_pages_page_size_max"], 100);
    assert_eq!(
        caps["limits"]["directory_history_pages_commit_scan_limit"],
        256
    );
    assert_eq!(
        caps["limits"]["directory_history_pages_output_bytes_limit"],
        262_144
    );
    assert_eq!(
        caps["limits"]["directory_history_pages_max_active_sessions"],
        32
    );
    assert_eq!(
        caps["limits"]["directory_history_pages_idle_timeout_ms"],
        300_000
    );
    assert_eq!(
        caps["limits"]["directory_history_pages_max_lifetime_ms"],
        1_800_000
    );
    let proxy_a = RecordingProxy::start(port_a);
    let proxy_b = RecordingProxy::start(port_b);
    let proxy_c = RecordingProxy::start(port_c);
    let mut client_a = McpClient::start(binary, &proxy_a.url());
    let mut client_b = McpClient::start(binary, &proxy_b.url());
    let mut client_c = McpClient::start(binary, &proxy_c.url());
    let init_a = client_a.init();
    let _ = client_b.init();
    let _ = client_c.init();
    let listed_a = client_a.request("tools/list", json!({}));
    assert_tool_inventory_and_schema(&init_a, &listed_a);

    // A default page_size (omitted -> server default 20), exact terminal null,
    // 18 fields parity with direct HTTP and independent raw Git oracle.
    let default_page = initial_mcp_success(
        &mut client_a,
        &proxy_a,
        Some(port_a),
        &fx.gen_a,
        TARGET,
        None,
        "A default page",
    );
    assert_eq!(default_page["page_size"], 20);
    assert_eq!(default_page["recorded_commit"], fx.commit_a.as_str());
    assert_eq!(default_page["max_commits_scanned"], 256);
    assert_eq!(default_page["max_output_bytes"], 262_144);
    assert_eq!(default_page["complete"], true);
    assert_eq!(default_page["truncated"], false);
    assert_eq!(default_page["shallow"], false);
    assert_eq!(default_page["has_next"], false);
    assert_eq!(default_page["range_exhausted"], true);
    assert_eq!(default_page["renames_followed"], false);
    assert_eq!(default_page["incomplete_reasons"], json!([]));
    assert_eq!(default_page["next_page_token"], Value::Null);
    let oracle_a = oracle_directory_history_entries(&fx.repo, &fx.commit_a, TARGET);
    assert_eq!(oracle_a.len(), 3);
    assert_eq!(default_page["entries"], json!(oracle_a));
    for entry in oracle_a.iter() {
        assert_ne!(entry["commit"], fx.sibling_commit.as_str());
        assert_ne!(entry["commit"], fx.unrelated_commit.as_str());
        assert_ne!(entry["commit"], fx.side_commit.as_str());
    }
    let (status, one_shot_a) = http_get(
        port_a,
        &format!(
            "/api/v1/directory/history?snapshot_id={}&path={}",
            fx.gen_a,
            percent_encode(TARGET)
        ),
    )
    .unwrap();
    assert_eq!(status, 200, "{one_shot_a}");
    assert_eq!(default_page["entries"], one_shot_a["entries"]);

    // Literal NFC/NFD/Chinese/space/+/%/glob-like paths are encoded once and
    // preserved. Literal colon (not creatable on Windows) is forwarded once
    // and reaches Git as typed 404 rather than local rejection.
    for path in [TARGET_NFC, TARGET_NFD] {
        let page = initial_mcp_success(
            &mut client_a,
            &proxy_a,
            Some(port_a),
            &fx.gen_a,
            path,
            None,
            "A literal NFC/NFD path",
        );
        assert_eq!(page["path"], path);
        assert_eq!(
            page["entries"],
            json!(oracle_directory_history_entries(
                &fx.repo,
                &fx.commit_a,
                path
            ))
        );
    }
    let _ = mcp_error(
        &mut client_a,
        &proxy_a,
        Some(port_a),
        json!({"snapshot_id": fx.gen_a, "path": TARGET_COLON}),
        404,
        "not_found",
        1,
        "literal colon directory forwarded to Git",
    );

    // Two independent HTTP/MCP sessions over A with page_size=2: every page
    // has identical 18-field content except each session's own independent
    // opaque token; both concatenate to the raw Git oracle. Future C/D and
    // dirty worktree state never enter the pinned A session or fresh page.
    let mcp_page1 = initial_mcp_success(
        &mut client_a,
        &proxy_a,
        Some(port_a),
        &fx.gen_a,
        TARGET,
        Some(2),
        "A page_size=2 MCP session page1",
    );
    assert_eq!(mcp_page1["has_next"], true);
    assert_eq!(mcp_page1["complete"], false);
    assert_eq!(mcp_page1["range_exhausted"], false);
    let mcp_token1 = mcp_page1["next_page_token"]
        .as_str()
        .expect("MCP session token")
        .to_string();
    assert!(mcp_token1.starts_with("dhp1:"));
    let http_page1 = initial_direct(port_a, &fx.gen_a, TARGET, Some(2));
    assert_eq!(http_page1["has_next"], true);
    assert_page_parity_except_token(&mcp_page1, &http_page1, "A two-session page1");
    let http_token1 = http_page1["next_page_token"]
        .as_str()
        .expect("HTTP session token")
        .to_string();
    assert!(http_token1.starts_with("dhp1:"));
    assert_ne!(
        mcp_token1, http_token1,
        "independent sessions must issue independent opaque tokens"
    );

    // Future D commit, CURRENT advance and dirty worktree after both sessions
    // opened: neither session may observe them; original tokens stay bound to
    // the pinned A snapshot/path/position.
    write(&fx.repo, TARGET_FILE, "cn v5 future D\n");
    let commit_d = commit_all(&fx.repo, "D after pinned sessions opened");
    let gen_d = build_generation(&fx.repo, &fx.index);
    assert_ne!(gen_d, fx.gen_c);
    assert_eq!(commit_d, git(&fx.repo, &["rev-parse", "HEAD"]));
    write(&fx.repo, TARGET_FILE, "DIRTY LIVE WORKTREE\n");
    write(&fx.repo, "dirty-untracked.txt", "dirty\n");
    let mcp_page2 = continue_mcp_success(
        &mut client_a,
        &proxy_a,
        None,
        &mcp_token1,
        "A page_size=2 MCP session page2 after D and dirty",
    );
    assert_eq!(mcp_page2["snapshot_id"], fx.gen_a.as_str());
    assert_eq!(mcp_page2["recorded_commit"], fx.commit_a.as_str());
    assert_eq!(mcp_page2["has_next"], false);
    assert_eq!(mcp_page2["complete"], true);
    assert_eq!(mcp_page2["next_page_token"], Value::Null);
    let http_page2 = continue_direct(port_a, &http_token1);
    assert_page_parity_except_token(&mcp_page2, &http_page2, "A two-session page2 terminal");
    assert_eq!(http_page2["snapshot_id"], fx.gen_a.as_str());
    assert_eq!(http_page2["recorded_commit"], fx.commit_a.as_str());
    assert_eq!(http_page2["next_page_token"], Value::Null);
    let mut a_entries = mcp_page1["entries"].as_array().unwrap().clone();
    a_entries.extend(mcp_page2["entries"].as_array().unwrap().iter().cloned());
    assert_eq!(Value::Array(a_entries), json!(oracle_a));
    let a_recovered = initial_mcp_success(
        &mut client_a,
        &proxy_a,
        Some(port_a),
        &fx.gen_a,
        TARGET,
        Some(100),
        "A fixed pin recovery after D and dirty",
    );
    assert_eq!(a_recovered["recorded_commit"], fx.commit_a.as_str());
    assert_eq!(a_recovered["entries"], json!(oracle_a));
    assert_eq!(a_recovered["complete"], true);
    assert_eq!(a_recovered["next_page_token"], Value::Null);

    // B multi-page page_size=1 through raw MCP: one GET per page, no
    // automatic pagination, first-parent merge parents preserved, entries
    // concatenate to independent raw Git oracle and one-shot HTTP entries.
    let oracle_b = oracle_directory_history_entries(&fx.repo, &fx.commit_b, TARGET);
    assert_eq!(oracle_b.len(), 5);
    assert!(oracle_b
        .iter()
        .any(|entry| entry["commit"] == fx.merge_commit.as_str()));
    assert!(!oracle_b
        .iter()
        .any(|entry| entry["commit"] == fx.sibling_commit.as_str()));
    assert!(!oracle_b
        .iter()
        .any(|entry| entry["commit"] == fx.unrelated_commit.as_str()));
    assert!(!oracle_b
        .iter()
        .any(|entry| entry["commit"] == fx.side_commit.as_str()));
    let b_page1 = initial_mcp_success(
        &mut client_b,
        &proxy_b,
        Some(port_b),
        &fx.gen_b,
        TARGET,
        Some(1),
        "B page_size=1 page1",
    );
    assert_eq!(b_page1["recorded_commit"], fx.commit_b.as_str());
    assert_eq!(b_page1["page_size"], 1);
    assert_eq!(b_page1["has_next"], true);
    let mut b_entries = b_page1["entries"].as_array().unwrap().clone();
    let mut b_token = b_page1["next_page_token"].as_str().unwrap().to_string();
    let mut b_pages = 1usize;
    loop {
        let page = continue_mcp_success(
            &mut client_b,
            &proxy_b,
            None,
            &b_token,
            "B continuation page",
        );
        assert_eq!(page["snapshot_id"], fx.gen_b.as_str());
        assert_eq!(page["recorded_commit"], fx.commit_b.as_str());
        assert_eq!(page["page_size"], 1);
        b_entries.extend(page["entries"].as_array().unwrap().iter().cloned());
        b_pages += 1;
        match page["next_page_token"].as_str() {
            Some(token) => {
                assert_eq!(page["has_next"], true);
                b_token = token.to_string();
            }
            None => {
                assert_eq!(page["has_next"], false);
                assert_eq!(page["complete"], true);
                assert_eq!(page["next_page_token"], Value::Null);
                break;
            }
        }
        assert!(b_pages < 20, "unexpected pagination loop");
    }
    assert_eq!(b_pages, oracle_b.len());
    assert_eq!(Value::Array(b_entries), json!(oracle_b));
    let merge_entry = oracle_b
        .iter()
        .find(|entry| entry["commit"] == fx.merge_commit.as_str())
        .expect("merge entry in B oracle");
    assert_eq!(merge_entry["parents"].as_array().unwrap().len(), 2);
    assert_eq!(merge_entry["parents"][1], fx.side_commit.as_str());
    let b_all = initial_mcp_success(
        &mut client_b,
        &proxy_b,
        Some(port_b),
        &fx.gen_b,
        TARGET,
        Some(100),
        "B page_size=100 terminal",
    );
    assert_eq!(b_all["entries"], json!(oracle_b));
    assert_eq!(b_all["complete"], true);
    assert_eq!(b_all["next_page_token"], Value::Null);
    let (status, one_shot_b) = http_get(
        port_b,
        &format!(
            "/api/v1/directory/history?snapshot_id={}&path={}",
            fx.gen_b,
            percent_encode(TARGET)
        ),
    )
    .unwrap();
    assert_eq!(status, 200, "{one_shot_b}");
    assert_eq!(b_all["entries"], one_shot_b["entries"]);

    // C pinned terminal page includes C commit, excludes dirty worktree, and
    // wrong-pin priority holds across A/B/C/D including missing directory.
    let c_all = initial_mcp_success(
        &mut client_c,
        &proxy_c,
        Some(port_c),
        &fx.gen_c,
        TARGET,
        Some(100),
        "C page_size=100 terminal",
    );
    let c_oracle = oracle_directory_history_entries(&fx.repo, &fx.commit_c, TARGET);
    assert_eq!(c_all["recorded_commit"], fx.commit_c.as_str());
    assert_eq!(c_all["entries"], json!(c_oracle));
    assert!(c_oracle
        .iter()
        .any(|entry| entry["commit"] == fx.commit_c.as_str()));
    assert!(!c_oracle
        .iter()
        .any(|entry| entry["commit"] == commit_d.as_str()));
    for (label, client, proxy, port, pin, path) in [
        (
            "A rejects B pin",
            &mut client_a,
            &proxy_a,
            port_a,
            fx.gen_b.as_str(),
            TARGET,
        ),
        (
            "B rejects D pin",
            &mut client_b,
            &proxy_b,
            port_b,
            gen_d.as_str(),
            MISSING_FILE,
        ),
        (
            "C rejects D pin",
            &mut client_c,
            &proxy_c,
            port_c,
            gen_d.as_str(),
            TARGET,
        ),
    ] {
        let error = mcp_error(
            client,
            proxy,
            Some(port),
            json!({"snapshot_id": pin, "path": path}),
            409,
            "snapshot_mismatch",
            1,
            label,
        );
        assert_eq!(error["retryable"], false);
        assert!(error.get("entries").is_none());
    }
    let _ = mcp_error(
        &mut client_c,
        &proxy_c,
        Some(port_c),
        json!({"snapshot_id": fx.gen_a, "path": TARGET}),
        409,
        "snapshot_mismatch",
        1,
        "C rejects A pin",
    );
    let _ = mcp_error(
        &mut client_c,
        &proxy_c,
        Some(port_c),
        json!({"snapshot_id": fx.gen_c, "path": "   "}),
        404,
        "not_found",
        1,
        "whitespace-only literal directory path reaches Git",
    );

    let _ = client_a.finish();
    let _ = client_b.finish();
    let _ = client_c.finish();
    let _ = proxy_a.take_requests();
    let _ = proxy_b.take_requests();
    let _ = proxy_c.take_requests();
}

fn start_server_with_stderr_file(
    binary: &str,
    index: &Path,
    repo: &Path,
    port: u16,
    extra_args: &[&str],
    stderr_path: &Path,
) -> Server {
    let stderr_file = fs::File::create(stderr_path).unwrap();
    let child = Command::new(binary)
        .args(["serve", "-i"])
        .arg(index)
        .arg("-r")
        .arg(repo)
        .args(extra_args)
        .args(["-p", &port.to_string(), "--bind", "127.0.0.1"])
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr_file))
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

struct TokenFixture {
    _tmp: tempfile::TempDir,
    repo: std::path::PathBuf,
    index: std::path::PathBuf,
    gen: String,
    oracle_a: Vec<Value>,
    oracle_b: Vec<Value>,
}

fn build_token_fixture() -> TokenFixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, &format!("{TARGET_OTHER}/noise.txt"), "area0\n");
    write(&repo, &format!("{TARGET_A}/page-a.txt"), "a0\n");
    write(&repo, &format!("{TARGET_B}/page-b.txt"), "b0\n");
    write(&repo, "src/file-route.txt", "file0\n");
    let _root = commit_all(&repo, "root add page directories and file route");
    write(&repo, &format!("{TARGET_A}/page-a.txt"), "a1\n");
    write(&repo, "src/file-route.txt", "file1\n");
    let _c1 = commit_all(&repo, "A1 edits target A and file route");
    write(&repo, &format!("{TARGET_B}/page-b.txt"), "b1\n");
    let _c2 = commit_all(&repo, "B1 edits target B");
    write(&repo, &format!("{TARGET_A}/page-a.txt"), "a2\n");
    let _c3 = commit_all(&repo, "A2 edits target A");
    write(&repo, &format!("{TARGET_A}/page-a.txt"), "a3\n");
    let head = commit_all(&repo, "A3 edits target A");
    let gen = build_generation(&repo, &index);
    let oracle_a = oracle_directory_history_entries(&repo, &head, TARGET_A);
    let oracle_b = oracle_directory_history_entries(&repo, &head, TARGET_B);
    assert_eq!(oracle_a.len(), 4);
    assert_eq!(oracle_b.len(), 2);
    TokenFixture {
        _tmp: tmp,
        repo,
        index,
        gen,
        oracle_a,
        oracle_b,
    }
}

fn flip_last_hex(token: &str) -> String {
    let mut chars: Vec<char> = token.chars().collect();
    let last = chars.last_mut().unwrap();
    *last = if *last == '0' { '1' } else { '0' };
    chars.into_iter().collect()
}

#[test]
fn mcp_stdio_directory_history_pages_token_single_consumption_concurrency_cross_route_and_restart()
{
    let _serial = SERIAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let fx = build_token_fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let server_log = fx._tmp.path().join("serve-token.log");
    let _serve = start_server_with_stderr_file(
        binary,
        &fx.index,
        &fx.repo,
        port,
        &[
            "--directory-history-pages",
            "--file-history-pages",
            "--snapshot",
            &fx.gen,
        ],
        &server_log,
    );
    let proxy_a = RecordingProxy::start(port);
    let proxy_b = RecordingProxy::start(port);
    let mut client_a = McpClient::start(binary, &proxy_a.url());
    let mut client_b = McpClient::start(binary, &proxy_b.url());
    let _ = client_a.init();
    let _ = client_b.init();

    let page1 = initial_mcp_success(
        &mut client_a,
        &proxy_a,
        Some(port),
        &fx.gen,
        TARGET_A,
        Some(1),
        "token page1",
    );
    assert_eq!(page1["has_next"], true);
    let mut a_token = page1["next_page_token"].as_str().unwrap().to_string();
    let mut a_entries = page1["entries"].as_array().unwrap().clone();
    let first_issued_token = a_token.clone();

    // Tampered and non-token opaque values are forwarded once, never parsed
    // locally, and must not consume the valid token or open/advance a page.
    let tampered = flip_last_hex(&a_token);
    let tampered_error = mcp_error(
        &mut client_a,
        &proxy_a,
        Some(port),
        json!({"page_token": tampered}),
        409,
        "directory_history_page_mismatch",
        1,
        "tampered token",
    );
    assert!(!tampered_error.to_string().contains(&a_token));
    let padded_token = format!(" {a_token} ");
    let padded = mcp_error(
        &mut client_a,
        &proxy_a,
        Some(port),
        json!({"page_token": padded_token}),
        400,
        "invalid_page_token",
        1,
        "padded token forwarded raw, never trimmed",
    );
    assert!(!padded.to_string().contains(&a_token));
    let _ = mcp_error(
        &mut client_a,
        &proxy_a,
        Some(port),
        json!({"page_token": "not-a-token"}),
        400,
        "invalid_page_token",
        1,
        "malformed opaque token forwarded to backend",
    );

    // An actual fhp1 file-route token presented to the directory route is a
    // typed 409 mismatch and must not be accepted or consumed; the file route
    // can still consume it afterwards for its own next page.
    let file_uri = format!(
        "/api/v1/file/history/pages?snapshot_id={}&path={}&page_size=1",
        percent_encode(&fx.gen),
        percent_encode("src/file-route.txt")
    );
    let (status, file_page1) = http_get(port, &file_uri).unwrap();
    assert_eq!(status, 200, "{file_page1}");
    assert_eq!(file_page1["has_next"], true);
    let file_token = file_page1["next_page_token"].as_str().unwrap().to_string();
    assert!(file_token.starts_with("fhp1:"));
    let _ = mcp_error(
        &mut client_a,
        &proxy_a,
        Some(port),
        json!({"page_token": file_token.clone()}),
        409,
        "directory_history_page_mismatch",
        1,
        "fhp1 token rejected on directory route",
    );
    let (status, file_page2) = http_get(
        port,
        &format!(
            "/api/v1/file/history/pages?page_token={}",
            percent_encode(&file_token)
        ),
    )
    .unwrap();
    assert_eq!(
        status, 200,
        "fhp1 token was not consumed by directory route: {file_page2}"
    );
    assert_eq!(file_page2["path"], "src/file-route.txt");
    assert_eq!(file_page2["next_page_token"], Value::Null);

    // A token from another directory session binds its original path
    // server-side: passing it alone continues that other directory, never the
    // current one.
    let b_page1 = initial_mcp_success(
        &mut client_b,
        &proxy_b,
        Some(port),
        &fx.gen,
        TARGET_B,
        Some(1),
        "B token page1",
    );
    assert_eq!(b_page1["has_next"], true);
    let b_token1 = b_page1["next_page_token"].as_str().unwrap().to_string();
    let b_page2 = continue_mcp_success(
        &mut client_a,
        &proxy_a,
        None,
        &b_token1,
        "B token used from independent MCP session continues B",
    );
    assert_eq!(b_page2["path"], TARGET_B);
    assert_eq!(b_page2["has_next"], false);
    assert_eq!(b_page2["next_page_token"], Value::Null);
    let mut b_entries = b_page1["entries"].as_array().unwrap().clone();
    b_entries.extend(b_page2["entries"].as_array().unwrap().iter().cloned());
    assert_eq!(Value::Array(b_entries), json!(fx.oracle_b));

    // Two independent MCP sessions concurrently present the same position
    // token: at most one page succeeds, the loser gets typed 409 conflict.
    let token_for_race = a_token.clone();
    let handle_a = {
        let token = token_for_race.clone();
        thread::spawn(move || {
            let result = client_b.call_tool(
                "openxref_directory_history_pages",
                json!({"page_token": token}),
            );
            (result, client_b)
        })
    };
    let handle_b = {
        let token = token_for_race.clone();
        thread::spawn(move || {
            let result = client_a.call_tool(
                "openxref_directory_history_pages",
                json!({"page_token": token}),
            );
            (result, client_a)
        })
    };
    let (race_one, client_b) = handle_a.join().unwrap();
    let (race_two, client_a) = handle_b.join().unwrap();
    let mut client_a = client_a;
    let mut client_b = client_b;
    let race_requests_a = proxy_a.take_requests();
    let race_requests_b = proxy_b.take_requests();
    assert_eq!(
        race_requests_a.len() + race_requests_b.len(),
        2,
        "each concurrent MCP continuation must issue exactly one GET"
    );
    let mut winner: Option<Value> = None;
    let mut loser_error: Option<Value> = None;
    for result in [race_one, race_two] {
        let outer = &result["result"];
        assert_mcp_text_matches_structured(outer);
        if outer["isError"] == false {
            assert!(winner.is_none(), "both concurrent sessions succeeded");
            winner = Some(outer["structuredContent"]["response"].clone());
        } else {
            assert_eq!(
                outer["structuredContent"]["code"], "directory_history_page_conflict",
                "{outer}"
            );
            assert_eq!(outer["_meta"]["http_status"], 409, "{outer}");
            assert!(loser_error.is_none());
            loser_error = Some(outer["structuredContent"].clone());
        }
    }
    let winning_page = winner.expect("exactly one concurrent continuation must succeed");
    assert!(
        loser_error.is_some(),
        "exactly one concurrent continuation must conflict"
    );
    assert_directory_history_page_shape(&winning_page);
    assert_eq!(winning_page["snapshot_id"], fx.gen.as_str());
    assert_eq!(winning_page["path"], TARGET_A);
    assert_eq!(winning_page["has_next"], true);
    a_entries.extend(winning_page["entries"].as_array().unwrap().iter().cloned());
    a_token = winning_page["next_page_token"]
        .as_str()
        .unwrap()
        .to_string();

    // Replay of the consumed token is a conflict and does not consume the
    // next position; the winning token still advances normally.
    let _ = mcp_error(
        &mut client_b,
        &proxy_b,
        Some(port),
        json!({"page_token": token_for_race}),
        409,
        "directory_history_page_conflict",
        1,
        "replayed consumed token",
    );
    let page3 = continue_mcp_success(
        &mut client_b,
        &proxy_b,
        None,
        &a_token,
        "winning token advances after replay conflict",
    );
    assert_eq!(page3["path"], TARGET_A);
    a_entries.extend(page3["entries"].as_array().unwrap().iter().cloned());
    let token3 = page3["next_page_token"].as_str().unwrap().to_string();
    let page4 = continue_mcp_success(&mut client_a, &proxy_a, None, &token3, "terminal page");
    assert_eq!(page4["path"], TARGET_A);
    assert_eq!(page4["has_next"], false);
    assert_eq!(page4["complete"], true);
    assert_eq!(page4["range_exhausted"], true);
    assert_eq!(page4["next_page_token"], Value::Null);
    a_entries.extend(page4["entries"].as_array().unwrap().iter().cloned());
    assert_eq!(Value::Array(a_entries), json!(fx.oracle_a));
    // Terminal token was consumed and the session cleaned: replay is 410.
    let _ = mcp_error(
        &mut client_a,
        &proxy_a,
        Some(port),
        json!({"page_token": token3}),
        410,
        "directory_history_page_unavailable",
        1,
        "terminal token replay",
    );
    let _ = mcp_error(
        &mut client_a,
        &proxy_a,
        Some(port),
        json!({"page_token": token_for_race}),
        410,
        "directory_history_page_unavailable",
        1,
        "pre-terminal token replay after session cleanup",
    );

    // Restart: an active pre-restart token becomes typed 410 unavailable,
    // never reopened/re-pinned; a fresh initial session recovers cleanly.
    let active = initial_mcp_success(
        &mut client_a,
        &proxy_a,
        Some(port),
        &fx.gen,
        TARGET_A,
        Some(1),
        "active session before restart",
    );
    assert_eq!(active["has_next"], true);
    let active_token = active["next_page_token"].as_str().unwrap().to_string();
    assert!(active_token.starts_with("dhp1:"));
    drop(_serve);
    let server_log_restart = fx._tmp.path().join("serve-token-restart.log");
    let _serve_restarted = start_server_with_stderr_file(
        binary,
        &fx.index,
        &fx.repo,
        port,
        &["--directory-history-pages", "--snapshot", &fx.gen],
        &server_log_restart,
    );
    let _ = mcp_error(
        &mut client_a,
        &proxy_a,
        Some(port),
        json!({"page_token": active_token}),
        410,
        "directory_history_page_unavailable",
        1,
        "pre-restart active token",
    );
    let recovered = initial_mcp_success(
        &mut client_a,
        &proxy_a,
        Some(port),
        &fx.gen,
        TARGET_A,
        Some(100),
        "fresh recovery after restart",
    );
    assert_eq!(recovered["entries"], json!(fx.oracle_a));
    assert_eq!(recovered["complete"], true);
    assert_eq!(recovered["next_page_token"], Value::Null);

    let (_, stderr_a) = client_a.finish();
    let (_, stderr_b) = client_b.finish();
    for text in [stderr_a, stderr_b] {
        for needle in ["dhp1:", "fhp1:", "dhp1%3A", "fhp1%3A", &first_issued_token] {
            assert!(
                !text.contains(needle),
                "MCP stderr leaked page token {needle}: {text}"
            );
        }
    }
    drop(_serve_restarted);
    for log in [server_log, server_log_restart] {
        let text = fs::read_to_string(&log).unwrap_or_default();
        for needle in [
            "dhp1:",
            "fhp1:",
            "dhp1%3A",
            "fhp1%3A",
            &first_issued_token,
            &file_token,
        ] {
            assert!(
                !text.contains(needle),
                "server log leaked page token {needle}: {text}"
            );
        }
    }
    let _ = proxy_a.take_requests();
    let _ = proxy_b.take_requests();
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
fn mcp_stdio_directory_history_pages_local_boundaries_wrong_pin_raw_compare_and_git_trace() {
    let _serial = SERIAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, &format!("{TARGET_OTHER}/noise.txt"), "o0\n");
    write(&repo, &format!("{TARGET}/file.txt"), "v0\n");
    let _root = commit_all(&repo, "root add target directory");
    write(&repo, &format!("{TARGET}/file.txt"), "v1\n");
    let commit_head = commit_all(&repo, "edit target directory");
    let gen = build_generation(&repo, &index);
    let oracle = oracle_directory_history_entries(&repo, &commit_head, TARGET);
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
        &["--directory-history-pages", "--snapshot", &gen],
        &[("GIT_TRACE", &trace_text)],
    );
    let proxy = RecordingProxy::start(port);
    let mut client = McpClient::start(binary, &proxy.url());
    let _ = client.init();
    assert_eq!(fs::metadata(&trace).unwrap().len(), 0);

    let path_4097_ascii = "a".repeat(4097);
    let path_4097_utf8 = format!("{}ab", "\u{4e2d}".repeat(1365));
    assert_eq!(path_4097_utf8.len(), 4097);
    let path_4097_e = format!("{}x", "\u{00e9}".repeat(2048));
    assert_eq!(path_4097_e.len(), 4097);
    let mut local_bad_request = vec![
        json!(null),
        json!([]),
        json!("x"),
        json!(1),
        json!({}),
        json!({"path": TARGET}),
        json!({"snapshot_id": gen}),
        json!({"path": TARGET}),
        json!({"snapshot_id": Value::Null, "path": TARGET}),
        json!({"snapshot_id": 7, "path": TARGET}),
        json!({"snapshot_id": true, "path": TARGET}),
        json!({"snapshot_id": [], "path": TARGET}),
        json!({"snapshot_id": {}, "path": TARGET}),
        json!({"snapshot_id": "", "path": TARGET}),
        json!({"snapshot_id": " ", "path": TARGET}),
        json!({"snapshot_id": "\t", "path": TARGET}),
        json!({"snapshot_id": "\u{00a0}", "path": TARGET}),
        json!({"snapshot_id": " \t ", "path": TARGET}),
        json!({"snapshot_id": gen, "path": Value::Null}),
        json!({"snapshot_id": gen, "path": 7}),
        json!({"snapshot_id": gen, "path": true}),
        json!({"snapshot_id": gen, "path": []}),
        json!({"snapshot_id": gen, "path": {}}),
        json!({"snapshot_id": gen, "path": ""}),
        json!({"snapshot_id": gen, "path": "."}),
        json!({"snapshot_id": gen, "path": ".."}),
        json!({"snapshot_id": gen, "path": "/"}),
        json!({"snapshot_id": gen, "path": "/abs"}),
        json!({"snapshot_id": gen, "path": "src//area"}),
        json!({"snapshot_id": gen, "path": "src/area/"}),
        json!({"snapshot_id": gen, "path": "./area"}),
        json!({"snapshot_id": gen, "path": "src/./area"}),
        json!({"snapshot_id": gen, "path": "../area"}),
        json!({"snapshot_id": gen, "path": "src/../area"}),
        json!({"snapshot_id": gen, "path": "src\\area"}),
        json!({"snapshot_id": gen, "path": "src/a\u{0000}b"}),
        json!({"snapshot_id": gen, "path": "src/a\tb"}),
        json!({"snapshot_id": gen, "path": "src/a\nb"}),
        json!({"snapshot_id": gen, "path": "src/a\rb"}),
        json!({"snapshot_id": gen, "path": path_4097_ascii}),
        json!({"snapshot_id": gen, "path": path_4097_utf8}),
        json!({"snapshot_id": gen, "path": path_4097_e}),
        json!({"snapshot_id": "wrong-pin", "path": "../escape"}),
        json!({"snapshot_id": "wrong-pin", "path": path_4097_ascii}),
        json!({"snapshot_id": "wrong-pin", "path": TARGET, "repo": "x"}),
        json!({"snapshot_id": "wrong-pin", "path": TARGET, "page_size": 0}),
        json!({"snapshot_id": gen, "path": TARGET, "page_size": 0}),
        json!({"snapshot_id": gen, "path": TARGET, "page_size": 101}),
        json!({"snapshot_id": gen, "path": TARGET, "page_size": -1}),
        json!({"snapshot_id": gen, "path": TARGET, "page_size": 1.0}),
        json!({"snapshot_id": gen, "path": TARGET, "page_size": "1"}),
        json!({"snapshot_id": gen, "path": TARGET, "page_size": Value::Null}),
        json!({"snapshot_id": gen, "path": TARGET, "page_size": true}),
        json!({"snapshot_id": gen, "path": TARGET, "page_size": [1]}),
        json!({"snapshot_id": gen, "path": TARGET, "page_size": {"x": 1}}),
        json!({"snapshot_id": gen, "path": TARGET, "page_size": 18446744073709551615u64}),
        json!({"snapshot_id": gen, "path": TARGET, "page_token": "opaque"}),
        json!({"snapshot_id": gen, "page_token": "opaque"}),
        json!({"path": TARGET, "page_token": "opaque"}),
        json!({"page_size": 1, "page_token": "opaque"}),
        json!({"snapshot_id": gen, "path": TARGET, "page_size": 1, "page_token": "opaque"}),
        json!({"page_token": "opaque", "extra": 1}),
    ];
    for field in [
        "repo",
        "root",
        "commit",
        "revision",
        "limit",
        "cursor",
        "next_cursor",
        "max_commits_scanned",
        "max_output_bytes",
        "budget",
        "offset",
        "since",
        "ref",
        "git",
        "next_page_token",
        "page_size_limit",
    ] {
        let mut args = json!({"snapshot_id": gen, "path": TARGET});
        args[field] = json!(1);
        local_bad_request.push(args);
    }
    for (index, args) in local_bad_request.iter().enumerate() {
        mcp_local_error_zero(
            &mut client,
            &proxy,
            args.clone(),
            "bad_request",
            &format!("local bad_request case {index}: {args}"),
        );
    }
    let local_invalid_token = vec![
        json!({"page_token": ""}),
        json!({"page_token": " "}),
        json!({"page_token": "\t"}),
        json!({"page_token": "\u{00a0}"}),
        json!({"page_token": " \t "}),
        json!({"page_token": Value::Null}),
        json!({"page_token": 7}),
        json!({"page_token": true}),
        json!({"page_token": []}),
        json!({"page_token": {}}),
    ];
    for (index, args) in local_invalid_token.iter().enumerate() {
        mcp_local_error_zero(
            &mut client,
            &proxy,
            args.clone(),
            "invalid_page_token",
            &format!("local invalid token case {index}: {args}"),
        );
    }
    assert_eq!(
        fs::metadata(&trace).unwrap().len(),
        0,
        "local rejects must not reach Git"
    );

    // Wrong/padded pins compared byte-literally before root/Git: zero trace
    // growth for existing and missing paths and whitespace-only literal path.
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
        for path in [TARGET, MISSING_FILE, "   "] {
            let before = fs::metadata(&trace).unwrap().len();
            let _ = mcp_error(
                &mut client,
                &proxy,
                Some(port),
                json!({"snapshot_id": pin, "path": path}),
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

    // Positive control: exact pin + missing file reaches Git and returns 404;
    // a whitespace-only path is a legal literal (not local bad_request) and a
    // 4096-byte ASCII/CJK path is also locally valid and forwarded once.
    let before_positive = fs::metadata(&trace).unwrap().len();
    let _ = mcp_error(
        &mut client,
        &proxy,
        Some(port),
        json!({"snapshot_id": gen, "path": MISSING_FILE}),
        404,
        "not_found",
        1,
        "GIT_TRACE positive missing file",
    );
    let after_missing = fs::metadata(&trace).unwrap().len();
    assert!(
        after_missing > before_positive,
        "correct pin + missing file positive control must grow GIT_TRACE"
    );
    let _ = mcp_error(
        &mut client,
        &proxy,
        Some(port),
        json!({"snapshot_id": gen, "path": "   "}),
        404,
        "not_found",
        1,
        "whitespace-only path is a legal literal",
    );
    let after_space_path = fs::metadata(&trace).unwrap().len();
    assert!(after_space_path > after_missing);
    let path_4096_ascii = "a".repeat(4096);
    let path_4096_cjk = format!("{}a", "\u{4e2d}".repeat(1365));
    assert_eq!(path_4096_cjk.len(), 4096);
    for (path, label) in [
        (path_4096_ascii.as_str(), "4096 ascii path"),
        (path_4096_cjk.as_str(), "4096 cjk path"),
    ] {
        let _ = mcp_error(
            &mut client,
            &proxy,
            Some(port),
            json!({"snapshot_id": gen, "path": path}),
            404,
            "not_found",
            1,
            label,
        );
    }
    let recovered = initial_mcp_success(
        &mut client,
        &proxy,
        Some(port),
        &gen,
        TARGET,
        Some(2),
        "recovery after local/negative errors",
    );
    assert_eq!(recovered["entries"], json!(oracle));
    assert_eq!(recovered["complete"], true);
    assert_eq!(recovered["next_page_token"], Value::Null);
    assert!(fs::metadata(&trace).unwrap().len() > after_space_path);
    let trace_contents = fs::read_to_string(&trace).unwrap();
    let lower = trace_contents.to_ascii_lowercase();
    assert!(!lower.contains("fetch"));
    assert!(!lower.contains("checkout"));
    assert!(!lower.contains("git-remote"));
    assert_eq!(tree_snapshot(&repo.join(".git")), before_git);
    assert_eq!(tree_snapshot(&repo), before_repo);
    assert!(!repo.join(".git").join("index.lock").exists());
    let _ = client.finish();
    let _ = proxy.take_requests();
}

#[test]
fn mcp_stdio_directory_history_pages_real_output_cap_scan_cap_shallow_and_missing_object() {
    let _serial = SERIAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let binary = env!("CARGO_BIN_EXE_xref");

    // 1) Real production default 262144-byte output cap partial.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("byte-repo");
        let index = tmp.path().join("byte-index");
        init_repo(&repo);
        let target_file = format!("{TARGET_A}/page-a.txt");
        write(&repo, &target_file, "v0\n");
        let _root = commit_all(&repo, "root add page directory");
        let subject = format!("bytecap {}", "s".repeat(16000));
        let head = fast_import_commits(&repo, 30, Some(&subject), &target_file);
        let gen = build_generation(&repo, &index);
        let port = free_port();
        let _serve = start_server(
            binary,
            &index,
            &repo,
            port,
            &["--directory-history-pages", "--snapshot", &gen],
        );
        let proxy = RecordingProxy::start(port);
        let mut client = McpClient::start(binary, &proxy.url());
        let _ = client.init();
        let response = initial_mcp_success(
            &mut client,
            &proxy,
            Some(port),
            &gen,
            TARGET_A,
            None,
            "real 262144-byte output cap partial",
        );
        assert_eq!(response["recorded_commit"], head.as_str());
        assert_eq!(response["page_size"], 20);
        assert_eq!(response["max_commits_scanned"], 256);
        assert_eq!(response["max_output_bytes"], 262_144);
        assert_eq!(response["complete"], false);
        assert_eq!(response["truncated"], true);
        assert_eq!(response["has_next"], false);
        assert_eq!(response["range_exhausted"], false);
        assert_eq!(response["shallow"], false);
        assert_eq!(
            response["incomplete_reasons"],
            json!(["output_byte_limit_reached"])
        );
        assert_eq!(response["next_page_token"], Value::Null);
        assert!(response["output_bytes"].as_u64().unwrap() <= 262_144);
        let entries = response["entries"].as_array().unwrap();
        assert!(!entries.is_empty());
        assert!(entries.len() < 20);
        assert!(
            response["commits_scanned"].as_u64().unwrap() > entries.len() as u64,
            "output cap keeps scan count including rejected entry"
        );
        let _ = client.finish();
        let _ = proxy.take_requests();
    }

    // 2) Real production default 256-commit scan cap: 301 first-parent
    // commits all changing the directory, paged with page_size=100; terminal
    // page is explicit partial with null token and exactly the newest 256
    // entries from the raw Git oracle.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("scan-repo");
        let index = tmp.path().join("scan-index");
        init_repo(&repo);
        let target_file = format!("{TARGET_A}/scan.txt");
        write(&repo, &target_file, "root\n");
        let _root = commit_all(&repo, "root add scan directory");
        let head = fast_import_commits(&repo, 300, Some("scan"), &target_file);
        let gen = build_generation(&repo, &index);
        let expected_commits: Vec<String> = git(
            &repo,
            &["rev-list", "--first-parent", "--max-count=256", &head],
        )
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect();
        assert_eq!(expected_commits.len(), 256);
        let port = free_port();
        let _serve = start_server(
            binary,
            &index,
            &repo,
            port,
            &["--directory-history-pages", "--snapshot", &gen],
        );
        let proxy = RecordingProxy::start(port);
        let mut client = McpClient::start(binary, &proxy.url());
        let _ = client.init();
        let page1 = initial_mcp_success(
            &mut client,
            &proxy,
            Some(port),
            &gen,
            TARGET_A,
            Some(20),
            "real 256 scan cap page1",
        );
        assert_eq!(page1["max_commits_scanned"], 256);
        assert_eq!(page1["page_size"], 20);
        assert_eq!(page1["has_next"], true);
        let mut token = page1["next_page_token"].as_str().unwrap().to_string();
        let mut entries = page1["entries"].as_array().unwrap().clone();
        let mut pages = 1usize;
        loop {
            let page = continue_mcp_success(
                &mut client,
                &proxy,
                None,
                &token,
                "real 256 scan cap continuation",
            );
            entries.extend(page["entries"].as_array().unwrap().iter().cloned());
            pages += 1;
            match page["next_page_token"].as_str() {
                Some(next) => {
                    assert_eq!(page["has_next"], true);
                    token = next.to_string();
                }
                None => {
                    assert_eq!(page["has_next"], false);
                    assert_eq!(page["range_exhausted"], false);
                    assert_eq!(page["complete"], false);
                    assert_eq!(page["truncated"], true);
                    assert_eq!(
                        page["incomplete_reasons"],
                        json!(["commit_scan_limit_reached"])
                    );
                    assert_eq!(page["commits_scanned"], 256);
                    assert_eq!(page["next_page_token"], Value::Null);
                    break;
                }
            }
            assert!(pages < 20);
        }
        assert_eq!(pages, 13);
        let actual_commits: Vec<String> = entries
            .iter()
            .map(|entry| entry["commit"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(actual_commits, expected_commits);
        let _ = client.finish();
        let _ = proxy.take_requests();
    }

    // 3) Real shallow boundary is explicit partial, never complete/404/flattened.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("shallow-repo");
        let index = tmp.path().join("shallow-index");
        init_repo(&repo);
        let target_file = format!("{TARGET_A}/shallow.txt");
        write(&repo, &target_file, "v1\n");
        let _c1 = commit_all(&repo, "shallow root");
        write(&repo, &target_file, "v2\n");
        let boundary = commit_all(&repo, "shallow boundary");
        write(&repo, &target_file, "v3\n");
        let head = commit_all(&repo, "shallow head");
        fs::write(repo.join(".git").join("shallow"), format!("{boundary}\n")).unwrap();
        assert_eq!(
            git(&repo, &["rev-parse", "--is-shallow-repository"]),
            "true"
        );
        let gen = build_generation(&repo, &index);
        let oracle = oracle_directory_history_entries(&repo, &head, TARGET_A);
        assert_eq!(
            oracle.len(),
            1,
            "shallow boundary commit with unavailable parent is not fabricated as root"
        );
        let port = free_port();
        let _serve = start_server(
            binary,
            &index,
            &repo,
            port,
            &["--directory-history-pages", "--snapshot", &gen],
        );
        let proxy = RecordingProxy::start(port);
        let mut client = McpClient::start(binary, &proxy.url());
        let _ = client.init();
        let page1 = initial_mcp_success(
            &mut client,
            &proxy,
            None,
            &gen,
            TARGET_A,
            Some(1),
            "real shallow page1",
        );
        assert_eq!(page1["shallow"], true);
        assert_eq!(page1["complete"], false);
        assert_eq!(page1["truncated"], false);
        assert_eq!(page1["incomplete_reasons"], json!(["shallow_repository"]));
        let mut entries = page1["entries"].as_array().unwrap().clone();
        let mut token = page1["next_page_token"].as_str().map(str::to_string);
        let mut pages = 1usize;
        while let Some(current) = token.take() {
            let page = continue_mcp_success(
                &mut client,
                &proxy,
                None,
                &current,
                "real shallow continuation",
            );
            assert_eq!(page["shallow"], true);
            assert_eq!(page["complete"], false);
            assert_eq!(page["truncated"], false);
            assert_eq!(page["incomplete_reasons"], json!(["shallow_repository"]));
            entries.extend(page["entries"].as_array().unwrap().iter().cloned());
            token = page["next_page_token"].as_str().map(str::to_string);
            pages += 1;
            assert!(pages < 20);
        }
        assert_eq!(Value::Array(entries), json!(oracle));
        let _ = client.finish();
        let _ = proxy.take_requests();
    }

    // 4) Real missing object mid-session -> typed 409 history_object_missing,
    // no empty success/complete, session cleaned and replay -> 410.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("missing-repo");
        let index = tmp.path().join("missing-index");
        init_repo(&repo);
        let target_file = format!("{TARGET_A}/missing.txt");
        write(&repo, &target_file, "v1\n");
        let c1 = commit_all(&repo, "missing c1 target");
        write(&repo, &target_file, "v2\n");
        let _c2 = commit_all(&repo, "missing c2 target");
        write(&repo, &target_file, "v3\n");
        let _c3 = commit_all(&repo, "missing c3 target");
        let gen = build_generation(&repo, &index);
        let port = free_port();
        let _serve = start_server(
            binary,
            &index,
            &repo,
            port,
            &["--directory-history-pages", "--snapshot", &gen],
        );
        let proxy = RecordingProxy::start(port);
        let mut client = McpClient::start(binary, &proxy.url());
        let _ = client.init();
        let page1 = initial_mcp_success(
            &mut client,
            &proxy,
            None,
            &gen,
            TARGET_A,
            Some(2),
            "missing object page1",
        );
        assert_eq!(page1["has_next"], true);
        let token = page1["next_page_token"].as_str().unwrap().to_string();
        let object = repo
            .join(".git")
            .join("objects")
            .join(&c1[..2])
            .join(&c1[2..]);
        assert!(object.is_file(), "expected loose oldest commit object");
        fs::remove_file(&object).unwrap();
        let error = mcp_error(
            &mut client,
            &proxy,
            None,
            json!({"page_token": token}),
            409,
            "history_object_missing",
            1,
            "real missing object continuation",
        );
        assert!(error.get("entries").is_none());
        assert!(error.get("complete").is_none());
        let _ = mcp_error(
            &mut client,
            &proxy,
            None,
            json!({"page_token": token}),
            410,
            "directory_history_page_unavailable",
            1,
            "replay after missing object cleanup",
        );
        let _ = client.finish();
        let _ = proxy.take_requests();
    }
}

#[test]
fn mcp_stdio_directory_history_pages_router_ttl_capacity_scan_and_output_bounds() {
    let _serial = SERIAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    let target_file = format!("{TARGET_A}/router.txt");
    write(&repo, &format!("{TARGET_OTHER}/noise.txt"), "other0\n");
    write(&repo, &target_file, "v0\n");
    let _root = commit_all(&repo, "router root");
    for index in 1..=3 {
        write(&repo, &target_file, &format!("v{index}\n"));
        let _ = commit_all(&repo, &format!("router edit {index}"));
    }
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let gen = build_generation(&repo, &index);
    let oracle = oracle_directory_history_entries(&repo, &head, TARGET_A);
    assert_eq!(oracle.len(), 4);
    let binary = env!("CARGO_BIN_EXE_xref");

    // 1) Capacity: low max_active_sessions=1 deterministic router boundary;
    // production default is 32 sessions (verified in #84 server tests and
    // capabilities above). 429 typed rejection passes through with one GET.
    {
        let options = DirectoryHistoryPagesOptions {
            max_active_sessions: 1,
            ..Default::default()
        };
        let (server, snap, port) = start_router_server(&index, &repo, &gen, options);
        assert_eq!(snap, gen);
        let proxy = RecordingProxy::start(port);
        let mut client = McpClient::start(binary, &proxy.url());
        let _ = client.init();
        // Padded/wrong pin is compared byte-literally before capacity
        // reservation: it must not consume the single session slot.
        let _ = mcp_error(
            &mut client,
            &proxy,
            Some(port),
            json!({
                "snapshot_id": format!(" {snap} "),
                "path": TARGET_A,
                "page_size": 1
            }),
            409,
            "snapshot_mismatch",
            1,
            "padded pin does not consume capacity",
        );
        let page1 = initial_mcp_success(
            &mut client,
            &proxy,
            None,
            &snap,
            TARGET_A,
            Some(1),
            "capacity router page1",
        );
        assert_eq!(page1["has_next"], true);
        let mut token = page1["next_page_token"].as_str().unwrap().to_string();
        let capacity_error = mcp_error(
            &mut client,
            &proxy,
            Some(port),
            json!({"snapshot_id": snap, "path": TARGET_A, "page_size": 1}),
            429,
            "directory_history_pages_capacity_reached",
            1,
            "capacity 429 passthrough",
        );
        assert_eq!(capacity_error["retryable"], false);
        assert!(capacity_error.get("entries").is_none());
        let mut entries = page1["entries"].as_array().unwrap().clone();
        let mut pages = 1usize;
        loop {
            let page =
                continue_mcp_success(&mut client, &proxy, None, &token, "capacity drain page");
            entries.extend(page["entries"].as_array().unwrap().iter().cloned());
            pages += 1;
            match page["next_page_token"].as_str() {
                Some(next) => {
                    assert!(page["has_next"].as_bool().unwrap());
                    token = next.to_string();
                }
                None => {
                    assert_eq!(page["complete"], true);
                    assert_eq!(page["next_page_token"], Value::Null);
                    break;
                }
            }
            assert!(pages < 10);
        }
        assert_eq!(Value::Array(entries), json!(oracle));
        // Repeating the consumed terminal/last token returns 410 and does not
        // create an implicit new session or consume the freed capacity.
        let _ = mcp_error(
            &mut client,
            &proxy,
            Some(port),
            json!({"page_token": token}),
            410,
            "directory_history_page_unavailable",
            1,
            "terminal replay does not create implicit session",
        );
        let fresh = initial_mcp_success(
            &mut client,
            &proxy,
            Some(port),
            &snap,
            TARGET_A,
            Some(100),
            "terminal cleanup freed capacity",
        );
        assert_eq!(fresh["complete"], true);
        assert_eq!(fresh["next_page_token"], Value::Null);
        let _ = client.finish();
        let _ = proxy.take_requests();
        drop(server);
    }

    // 2) TTL: short idle/max-lifetime with injected deterministic clock; the
    // production defaults are 300000ms/1800000ms as reported by capabilities.
    {
        let clock = Arc::new(AtomicU64::new(1000));
        let clock_for_options = Arc::clone(&clock);
        let options = DirectoryHistoryPagesOptions {
            max_active_sessions: 2,
            idle_timeout_ms: 100,
            max_lifetime_ms: 180,
            now_ms: Some(Arc::new(move || clock_for_options.load(Ordering::SeqCst))),
            ..Default::default()
        };
        let (server, snap, port) = start_router_server(&index, &repo, &gen, options);
        let proxy = RecordingProxy::start(port);
        let mut client = McpClient::start(binary, &proxy.url());
        let _ = client.init();
        let page1 = initial_mcp_success(
            &mut client,
            &proxy,
            None,
            &snap,
            TARGET_A,
            Some(1),
            "ttl router page1",
        );
        let token1 = page1["next_page_token"].as_str().unwrap().to_string();
        clock.store(1100, Ordering::SeqCst);
        let expired = mcp_error(
            &mut client,
            &proxy,
            None,
            json!({"page_token": token1}),
            410,
            "directory_history_page_unavailable",
            1,
            "idle timeout 410 passthrough",
        );
        assert_eq!(expired["retryable"], false);
        let fresh = initial_mcp_success(
            &mut client,
            &proxy,
            None,
            &snap,
            TARGET_A,
            Some(1),
            "fresh ttl session after expiry",
        );
        let token2 = fresh["next_page_token"].as_str().unwrap().to_string();
        clock.store(1300, Ordering::SeqCst);
        let _ = mcp_error(
            &mut client,
            &proxy,
            None,
            json!({"page_token": token2}),
            410,
            "directory_history_page_unavailable",
            1,
            "max lifetime 410 passthrough",
        );
        let _ = client.finish();
        let _ = proxy.take_requests();
        drop(server);
    }

    // 3) Scan cap boundary using a low max_commits_scanned=3 deterministic
    // router (production default 256 verified by #84 server tests and
    // capabilities). Terminal page is explicit partial with null token.
    {
        let options = DirectoryHistoryPagesOptions {
            max_commits_scanned: 3,
            ..Default::default()
        };
        let (server, snap, port) = start_router_server(&index, &repo, &gen, options);
        let proxy = RecordingProxy::start(port);
        let mut client = McpClient::start(binary, &proxy.url());
        let _ = client.init();
        let page1 = initial_mcp_success(
            &mut client,
            &proxy,
            None,
            &snap,
            TARGET_A,
            Some(1),
            "scan cap page1",
        );
        assert_eq!(page1["max_commits_scanned"], 3);
        assert_eq!(page1["has_next"], true);
        let mut token = page1["next_page_token"].as_str().unwrap().to_string();
        let mut entries = page1["entries"].as_array().unwrap().clone();
        let mut pages = 1usize;
        loop {
            let page =
                continue_mcp_success(&mut client, &proxy, None, &token, "scan cap continuation");
            entries.extend(page["entries"].as_array().unwrap().iter().cloned());
            pages += 1;
            match page["next_page_token"].as_str() {
                Some(next) => {
                    assert_eq!(page["has_next"], true);
                    token = next.to_string();
                }
                None => {
                    assert_eq!(page["has_next"], false);
                    assert_eq!(page["range_exhausted"], false);
                    assert_eq!(page["complete"], false);
                    assert_eq!(page["truncated"], true);
                    assert_eq!(
                        page["incomplete_reasons"],
                        json!(["commit_scan_limit_reached"])
                    );
                    assert_eq!(page["next_page_token"], Value::Null);
                    assert_eq!(page["commits_scanned"], 3);
                    break;
                }
            }
            assert!(pages < 10);
        }
        assert_eq!(entries, oracle[..3].to_vec());
        let _ = client.finish();
        let _ = proxy.take_requests();
        drop(server);
    }

    // 4) Output cap boundary with max_output_bytes=1 deterministic router;
    // production default 262144 is covered by the real output cap test above.
    {
        let options = DirectoryHistoryPagesOptions {
            max_output_bytes: 1,
            ..Default::default()
        };
        let (server, snap, port) = start_router_server(&index, &repo, &gen, options);
        let proxy = RecordingProxy::start(port);
        let mut client = McpClient::start(binary, &proxy.url());
        let _ = client.init();
        let page = initial_mcp_success(
            &mut client,
            &proxy,
            Some(port),
            &snap,
            TARGET_A,
            Some(1),
            "output cap empty partial",
        );
        assert_eq!(page["max_output_bytes"], 1);
        assert_eq!(page["entries"], json!([]));
        assert_eq!(page["output_bytes"], 0);
        assert_eq!(page["commits_scanned"], 1);
        assert_eq!(page["has_next"], false);
        assert_eq!(page["range_exhausted"], false);
        assert_eq!(page["complete"], false);
        assert_eq!(page["truncated"], true);
        assert_eq!(page["shallow"], false);
        assert_eq!(
            page["incomplete_reasons"],
            json!(["output_byte_limit_reached"])
        );
        assert_eq!(page["next_page_token"], Value::Null);
        let _ = client.finish();
        let _ = proxy.take_requests();
        drop(server);
    }
}

#[test]
fn mcp_stdio_directory_history_pages_controlled_mock_passthrough_for_rare_errors() {
    let _serial = SERIAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Controlled mock backend only for rare typed statuses (500/401) and a
    // malformed 200 shape that the real Git fixture cannot trigger on demand.
    // All normal/negative Git, token, TTL/capacity/scan/output behavior above
    // uses the real xref server/router, not this mock.
    let binary = env!("CARGO_BIN_EXE_xref");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mock_port = listener.local_addr().unwrap().port();
    let responses = vec![
        (
            500,
            "Internal Server Error",
            json!({"error": "mock internal failure", "code": "internal", "retryable": false})
                .to_string(),
        ),
        (
            401,
            "Unauthorized",
            json!({"error": "mock unauthorized", "code": "unauthorized", "retryable": false})
                .to_string(),
        ),
        (
            200,
            "OK",
            json!({
                "snapshot_id": "pin-mock",
                "recorded_commit": "a".repeat(40),
                "path": "src/mock.txt",
                "page_size": 20,
                "max_commits_scanned": 256,
                "max_output_bytes": 262144,
                "entries": [],
                "commits_scanned": 0,
                "output_bytes": 0,
                "has_next": false,
                "range_exhausted": true,
                "complete": true,
                "truncated": false,
                "shallow": false,
                "renames_followed": false,
                "rename_boundary_note": "note",
                "incomplete_reasons": []
            })
            .to_string(),
        ),
    ];
    let handle = thread::spawn(move || {
        for (status, reason, body) in responses {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
            stream.flush().unwrap();
        }
    });
    let proxy = RecordingProxy::start(mock_port);
    let mut client = McpClient::start(binary, &proxy.url());
    let _ = client.init();
    let args = json!({"snapshot_id": "pin-mock", "path": "src/mock.txt"});
    let _ = mcp_error(
        &mut client,
        &proxy,
        None,
        args.clone(),
        500,
        "internal",
        1,
        "mock 500 passthrough",
    );
    let _ = mcp_error(
        &mut client,
        &proxy,
        None,
        args.clone(),
        401,
        "unauthorized",
        1,
        "mock 401 passthrough",
    );
    let result = client.call_tool("openxref_directory_history_pages", args);
    assert_eq!(proxy.take_requests().len(), 1);
    let outer = &result["result"];
    assert_eq!(outer["isError"], true, "{outer}");
    assert_mcp_text_matches_structured(outer);
    assert_eq!(outer["structuredContent"]["code"], "internal");
    assert!(
        outer["structuredContent"].get("response").is_none(),
        "malformed 200 must not be flattened into success: {outer}"
    );
    let _ = client.finish();
    handle.join().unwrap();
    let _ = proxy.take_requests();
}
