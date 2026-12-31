//! Real MCP stdio + loopback TCP recording proxy + real Git A/B + two-origin
//! SCIP fixture acceptance for #269: the existing `openxref_context` tool
//! thinly maps the #267 explicit v2 cursor on exact_path refs items.
//!
//! Synthetic public fixture only. Every MCP call is captured at the proxy as a
//! single fixed loopback `POST /api/v1/context` and compared with the direct
//! same-pin HTTP response; continued pages are also compared with the direct
//! `GET /api/v1/refs?...&exact_path=...&cursor=...` oracle and independent raw
//! Git blob + SQLite occurrence-key oracles. No HTTP/GET/index/transport
//! production behavior is changed.

use std::collections::BTreeSet;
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

use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};
use xref_index::search::Searcher;
use xref_index::store::Store;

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

fn git_bytes(root: &Path, args: &[&str]) -> Vec<u8> {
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
    output.stdout
}

fn init_git(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(
        root,
        &["config", "user.email", "context-exact-mcp@example.test"],
    );
    git(root, &["config", "user.name", "Context Exact MCP Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn flip_cafe_normalization(path: &str) -> String {
    if path.contains("caf\u{00e9}") {
        path.replace("caf\u{00e9}", "cafe\u{0301}")
    } else {
        path.replace("cafe\u{0301}", "caf\u{00e9}")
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

fn byte_line_col(content: &str, offset: usize) -> (u32, u32) {
    let before = &content[..offset];
    let line = before.matches('\n').count() as u32;
    let col = before.rsplit('\n').next().unwrap_or("").len() as u32;
    (line, col)
}

type ScipOccRef = (u32, u32, u32, u32, &'static str, u32);

fn name_occurrences(
    content: &str,
    needle: &str,
    symbol: &'static str,
    definition_first: bool,
) -> Vec<ScipOccRef> {
    content
        .match_indices(needle)
        .enumerate()
        .map(|(index, (offset, _))| {
            let (line, col) = byte_line_col(content, offset);
            let roles = if definition_first && index == 0 { 1 } else { 0 };
            (line, col, line, col + needle.len() as u32, symbol, roles)
        })
        .collect()
}

fn foo_occurrences(content: &str, symbol: &'static str, definition_first: bool) -> Vec<ScipOccRef> {
    name_occurrences(content, "foo", symbol, definition_first)
}

fn call_foo_occurrences(
    content: &str,
    symbol: &'static str,
    definition_first: bool,
) -> Vec<ScipOccRef> {
    name_occurrences(content, "foo()", symbol, definition_first)
}

fn make_scip(
    root: &Path,
    scip_dir: &Path,
    idx: &Path,
    origin: &str,
    docs: &[(&str, Vec<ScipOccRef>)],
) {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};
    let documents = docs
        .iter()
        .map(|(relative, occurrences)| Document {
            relative_path: (*relative).into(),
            position_encoding: EnumOrUnknown::new(
                PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
            ),
            occurrences: occurrences
                .iter()
                .map(
                    |(start_line, start, end_line, end, symbol, roles)| Occurrence {
                        range: vec![
                            *start_line as i32,
                            *start as i32,
                            *end_line as i32,
                            *end as i32,
                        ],
                        symbol: (*symbol).into(),
                        symbol_roles: *roles as i32,
                        ..Default::default()
                    },
                )
                .collect(),
            ..Default::default()
        })
        .collect();
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.display()),
            ..Default::default()
        })
        .into(),
        documents,
        ..Default::default()
    };
    fs::create_dir_all(scip_dir).unwrap();
    let scip_path = scip_dir.join(format!("context-exact-mcp-{origin}.scip"));
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();
    import_scip(&ScipImportOptions {
        index_dir: idx.to_path_buf(),
        scip_path,
        origin: origin.into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();
}

fn db_path(idx: &Path) -> std::path::PathBuf {
    let current = fs::read_to_string(idx.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    idx.join("generations").join(current).join("index.sqlite")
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

struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

impl HttpResponse {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

fn http_request_raw(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> io::Result<HttpResponse> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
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
    stream.write_all(request.as_bytes())?;
    if let Some(bytes) = body {
        stream.write_all(bytes)?;
    }
    stream.flush()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let header_end = find_subsequence(&raw, b"\r\n\r\n").ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "missing HTTP response headers")
    })?;
    let headers_text = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid headers"))?;
    let status = headers_text
        .split("\r\n")
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid status line"))?;
    let mut chunked = false;
    let mut content_length = None;
    for line in headers_text.split("\r\n").skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim();
            if name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
            if name == "content-length" {
                content_length = value.parse::<usize>().ok();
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
    Ok(HttpResponse { status, body })
}

fn http_get(port: u16, path: &str) -> (u16, Value) {
    let res = http_request_raw(port, "GET", path, None).unwrap();
    (res.status, res.json())
}

fn http_post_raw(port: u16, path: &str, body: &Value) -> (u16, Value, usize) {
    let bytes = serde_json::to_vec(body).unwrap();
    let res = http_request_raw(port, "POST", path, Some(&bytes)).unwrap();
    let len = res.body.len();
    (res.status, res.json(), len)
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

fn start_server(binary: &str, corpus: &Path, index: &Path, port: u16) -> Server {
    let child = Command::new(binary)
        .args(["serve", "-i"])
        .arg(index)
        .arg("-r")
        .arg(corpus)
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
        if let Ok(res) = http_request_raw(port, "GET", "/api/v1/health", None) {
            if res.status == 200 {
                return server;
            }
        }
        assert!(
            Instant::now() < deadline,
            "xref serve did not become healthy on port {port}"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn snapshot_of(port: u16) -> String {
    let (status, stats) = http_get(port, "/api/v1/stats");
    assert_eq!(status, 200, "{stats}");
    stats["snapshot_id"].as_str().unwrap().to_string()
}

fn exact_uri(
    snapshot: &str,
    symbol_id: i64,
    path: &str,
    origin: Option<&str>,
    limit: Option<usize>,
    cursor: Option<&str>,
) -> String {
    let mut uri = format!(
        "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path={}",
        query_encode(snapshot),
        symbol_id,
        query_encode(path)
    );
    if let Some(limit) = limit {
        uri.push_str(&format!("&limit={limit}"));
    }
    if let Some(origin) = origin {
        uri.push_str(&format!("&origin={}", query_encode(origin)));
    }
    if let Some(cursor) = cursor {
        uri.push_str(&format!("&cursor={}", query_encode(cursor)));
    }
    uri
}

fn find_symbol_via_sql(store: &Store, sql: &str) -> i64 {
    store.conn().query_row(sql, [], |r| r.get(0)).unwrap()
}

fn decode_cursor(raw: &str) -> Value {
    let hex = raw.strip_prefix("refs1:").expect("refs1 prefix");
    assert!(hex.len().is_multiple_of(2), "cursor hex");
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    serde_json::from_slice(&bytes).unwrap()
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
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr = thread::spawn(move || {
            let mut text = String::new();
            let mut reader = BufReader::new(stderr);
            let _ = reader.read_to_string(&mut text);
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

    fn send_raw_expect_response(&mut self, line: &str) {
        self.expected_responses += 1;
        let stdin = self.stdin.as_mut().expect("mcp stdin open");
        writeln!(stdin, "{line}").expect("write MCP request");
        stdin.flush().expect("flush MCP request");
    }

    fn read_line(&mut self) -> String {
        let line = self
            .rx
            .recv_timeout(Duration::from_secs(20))
            .expect("timed out waiting for MCP stdout response");
        self.seen.push(line.clone());
        line
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let mut message = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
        });
        if !params.is_null() {
            message["params"] = params;
        }
        self.send_raw_expect_response(&serde_json::to_string(&message).unwrap());
        let line = self.read_line();
        let value: Value = serde_json::from_str(&line)
            .unwrap_or_else(|error| panic!("MCP stdout line is not JSON: {error}: {line:?}"));
        assert_eq!(value["jsonrpc"], "2.0", "non JSON-RPC stdout line: {line}");
        assert_eq!(value["id"], id, "response id mismatch: {line}");
        value
    }

    fn notify(&mut self, method: &str, params: Value) {
        let mut message = json!({
            "jsonrpc": "2.0",
            "method": method,
        });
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
                "clientInfo": {"name": "mcp-context-exact-cursor-test", "version": "1.0"}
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
        let mut status = None;
        while Instant::now() < deadline {
            if let Some(child) = self.child.as_mut() {
                if let Ok(Some(exited)) = child.try_wait() {
                    status = Some(exited);
                    break;
                }
            }
            thread::sleep(Duration::from_millis(25));
        }
        if status.is_none() {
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
        for line in &self.seen {
            let value: Value = serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("stdout contains non-JSON line {line:?}: {error}"));
            assert_eq!(
                value["jsonrpc"], "2.0",
                "stdout line is not JSON-RPC: {line}"
            );
            assert!(
                value.get("result").is_some() || value.get("error").is_some(),
                "stdout JSON is not a JSON-RPC response: {line}"
            );
        }
        assert_eq!(
            self.seen.len(),
            self.expected_responses,
            "stdout response count mismatch; stdout lines: {:?}",
            self.seen
        );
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
                        client.set_write_timeout(Some(Duration::from_secs(20))).ok();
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
                        thread_requests
                            .lock()
                            .unwrap()
                            .push(String::from_utf8_lossy(&raw).to_string());
                        let Ok(mut upstream) = TcpStream::connect(("127.0.0.1", target_port))
                        else {
                            continue;
                        };
                        upstream
                            .set_read_timeout(Some(Duration::from_secs(20)))
                            .ok();
                        upstream
                            .set_write_timeout(Some(Duration::from_secs(20)))
                            .ok();
                        let forwarded = &raw[..total.min(raw.len())];
                        if upstream.write_all(forwarded).is_err() || upstream.flush().is_err() {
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

    fn take_requests(&self) -> Vec<String> {
        let mut guard = self.requests.lock().unwrap();
        std::mem::take(&mut *guard)
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for RecordingProxy {
    fn drop(&mut self) {
        self.stop();
    }
}

fn parse_captured_post(raw: &str) -> (String, String, Value) {
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw, ""));
    assert!(
        head.to_ascii_lowercase()
            .contains("content-type: application/json"),
        "POST must use application/json: {head}"
    );
    let request_line = head.lines().next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();
    let payload = serde_json::from_str::<Value>(body)
        .unwrap_or_else(|error| panic!("captured POST body is not JSON: {error}: {body:?}"));
    (method, target, payload)
}

fn assert_mcp_text_matches_structured(result: &Value) {
    let content = result["content"].as_array().unwrap();
    assert_eq!(content.len(), 1, "{result}");
    assert_eq!(content[0]["type"], "text");
    let text_json: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text_json, result["structuredContent"]);
}

fn mcp_context_call(client: &mut McpClient, proxy: &RecordingProxy, args: &Value) -> Value {
    let result = client.call_tool("openxref_context", args.clone());
    let result = result["result"].clone();
    let requests = proxy.take_requests();
    assert_eq!(
        requests.len(),
        1,
        "each structurally valid batch must send exactly one POST: {requests:?}"
    );
    let (method, target, sent) = parse_captured_post(&requests[0]);
    assert_eq!(method, "POST");
    assert_eq!(target, "/api/v1/context");
    assert_eq!(
        sent, *args,
        "the single POST body must preserve raw arguments/cursor exactly"
    );
    assert_mcp_text_matches_structured(&result);
    result
}

fn assert_context_success_parity(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: u16,
    snapshot: &str,
    args: &Value,
) -> Value {
    let result = mcp_context_call(client, proxy, args);
    assert_eq!(result["isError"], false, "{result}");
    let structured = result["structuredContent"].clone();
    assert_eq!(structured["snapshot_id"], snapshot);
    assert_eq!(structured["requested"]["items"], args["items"]);
    assert_eq!(
        structured["provenance"],
        json!({"endpoint": "/api/v1/context", "snapshot_id": snapshot})
    );
    let (status, direct, len) = http_post_raw(port, "/api/v1/context", args);
    assert_eq!(status, 200, "{direct}");
    assert_eq!(
        direct["response_bytes"].as_u64().unwrap() as usize,
        len,
        "HTTP response_bytes must equal the real serialized response length"
    );
    assert_eq!(
        structured["response"], direct,
        "MCP context response must equal direct same-pin HTTP POST"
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
    assert_eq!(
        direct["work"]["budget"],
        json!({
            "items": 16,
            "request_bytes": 262144,
            "response_bytes": 2097152,
            "work_file_bytes": 8388608,
            "deadline_ms": 5000,
        })
    );
    structured
}

fn assert_local_bad_request(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    args: &Value,
    needle: Option<&str>,
) {
    let result = client.call_tool("openxref_context", args.clone());
    let requests = proxy.take_requests();
    assert!(
        requests.is_empty(),
        "locally rejected arguments must not reach the backend: {requests:?}"
    );
    let result = &result["result"];
    assert_eq!(result["isError"], true, "{args}: {result}");
    assert_mcp_text_matches_structured(result);
    let error = &result["structuredContent"];
    assert_eq!(error["code"], "bad_request", "{args}: {result}");
    assert_eq!(error["retryable"], false, "{args}: {result}");
    assert!(error.get("response").is_none(), "{args}: {result}");
    assert_eq!(result["_meta"]["http_status"], 400, "{args}: {result}");
    if let Some(needle) = needle {
        assert!(
            error["error"].as_str().unwrap().contains(needle),
            "{needle}: {error}"
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn assert_direct_exact_get_parity(
    port: u16,
    snapshot: &str,
    symbol_id: i64,
    path: &str,
    origin: Option<&str>,
    limit: Option<usize>,
    cursor: Option<&str>,
    actual_data: &Value,
) {
    let uri = exact_uri(snapshot, symbol_id, path, origin, limit, cursor);
    let (status, direct) = http_get(port, &uri);
    assert_eq!(status, 200, "{uri}: {direct}");
    assert_eq!(actual_data, &direct, "exact_path GET parity: {uri}");
}

fn assert_wrong_pin_409(client: &mut McpClient, proxy: &RecordingProxy, port: u16, args: &Value) {
    let result = mcp_context_call(client, proxy, args);
    assert_eq!(result["isError"], true, "{result}");
    let (status, direct, _) = http_post_raw(port, "/api/v1/context", args);
    assert_eq!(status, 409, "{direct}");
    assert_eq!(result["structuredContent"], direct);
    assert_eq!(result["structuredContent"]["code"], "snapshot_mismatch");
    assert_eq!(result["_meta"]["http_status"], 409);
    assert!(result["_meta"]["hint"].as_str().unwrap().contains("re-pin"));
    assert!(result["structuredContent"].get("response").is_none());
}

#[test]
fn mcp_context_exact_refs_cursor_real_stdio_proxy_git_scip_pages_errors_and_budgets() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let idx_a = tmp.path().join("index-a");
    let idx_b = tmp.path().join("index-b");
    let scip_dir = tmp.path().join("scip");
    init_git(&corpus);

    write(&corpus, "include/foo.h", "int foo(void);\n");
    write(
        &corpus,
        "src/foo_def.c",
        "#include \"../include/foo.h\"\nint foo(void) { return 0; }\n",
    );
    let call_a = "#include \"../include/foo.h\"\nint bar(void) { return foo(); }\nint baz(void) { return foo(); }\n";
    let call_one = "#include \"../include/foo.h\"\nint extra(void) { return foo(); }\n";
    let nested_two = "#include \"../../include/foo.h\"\nint nested1(void) { return foo(); }\nint nested2(void) { return foo(); }\n";
    write(&corpus, "src/a.c", call_a);
    write(
        &corpus,
        "src/pair.c",
        "#include \"../include/foo.h\"\nint pair_one(void) { return foo(); }\nint pair_two(void) { return foo(); }\n",
    );
    write(&corpus, "src/pair.c.extra.c", call_one);
    write(
        &corpus,
        "src/中文 空格+100%.c",
        "#include \"../include/foo.h\"\nint extra1(void) { return foo(); }\nint extra2(void) { return foo(); }\n",
    );
    write(&corpus, "src/nfc/caf\u{00e9}.c", nested_two);
    write(&corpus, "src/nfd/cafe\u{0301}.c", nested_two);
    write(&corpus, "src/Case.c", call_one);
    write(
        &corpus,
        "src/output.c",
        "int output_use(void) { return foo(); }\n",
    );
    write(
        &corpus,
        "src/l1_fallback.c",
        "int fallback_fn(void) { return 0; }\nint fallback_use(void) { return fallback_fn(); }\n",
    );
    let partial_content = "int foo(void) { return 0; }\nint p(void) { return foo(); }\n";
    write(&corpus, "src/partial.c", partial_content);
    let mut many = String::from("#include \"../include/foo.h\"\n");
    for i in 0..205 {
        many.push_str(&format!("int many_{i:03}(void) {{ return foo(); }}\n"));
    }
    write(&corpus, "src/many.c", &many);
    let big_comment = format!("/*{}*/", "x".repeat(600 * 1024));
    let big_content = format!(
        "{big_comment}\nint big_target(void) {{ return 0; }}\nint big_use1(void) {{ return big_target(); }}\nint big_use2(void) {{ return big_target(); }}\n"
    );
    write(&corpus, "src/big.c", &big_content);
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation A"]);
    build_index(&IndexOptions::new(&corpus, &idx_a)).unwrap();

    // Two SCIP origins on both generations: ctx-a has two occurrences on
    // src/a.c plus src/partial.c; ctx-b contributes one overlapping occurrence.
    let scip_foo = "cxx . src/a.c/ foo#";
    let doc_a = call_foo_occurrences(call_a, scip_foo, true);
    let doc_partial = foo_occurrences(partial_content, scip_foo, true);
    let scip_docs = vec![
        (
            "ctx-a",
            vec![("src/a.c", doc_a.clone()), ("src/partial.c", doc_partial)],
        ),
        ("ctx-b", vec![("src/a.c", vec![doc_a[1]])]),
    ];
    for (origin, docs) in &scip_docs {
        make_scip(&corpus, &scip_dir, &idx_a, origin, docs.as_slice());
    }

    write(
        &corpus,
        "src/foo_def.c",
        "#include \"../include/foo.h\"\nint foo(void) { return 1; }\n",
    );
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation B"]);
    build_index(&IndexOptions::new(&corpus, &idx_b)).unwrap();
    for (origin, docs) in &scip_docs {
        make_scip(&corpus, &scip_dir, &idx_b, origin, docs.as_slice());
    }

    let partial_symbol_id = {
        let mut store = Store::open_rw(&db_path(&idx_b)).unwrap();
        let conn = store.conn();
        let fid: i64 = conn
            .query_row("SELECT id FROM files WHERE path='src/partial.c'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let rid: i64 = conn
            .query_row(
                &format!("SELECT id FROM refs WHERE file_id={fid} AND origin='ctx-a' LIMIT 1"),
                [],
                |r| r.get(0),
            )
            .unwrap();
        let symbol_id: i64 = conn
            .query_row(
                &format!(
                    "SELECT symbol_id FROM ref_targets WHERE ref_id={rid} ORDER BY rank LIMIT 1"
                ),
                [],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute_batch(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<600)
             INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence)
             SELECT 'scip','partial-ev-'||x,NULL,'c','partial_ev_'||x,'function','ctx-a','heuristic' FROM n;",
        )
        .unwrap();
        conn.execute_batch(&format!(
            "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
             SELECT {rid}, id, 1, 'ctx-a', 'heuristic'
             FROM symbols WHERE scheme='scip' AND key LIKE 'partial-ev-%';"
        ))
        .unwrap();
        store.rebuild_ref_occurrence_keys().unwrap();
        symbol_id
    };

    let searcher = Searcher::open(&corpus, &idx_b).unwrap();
    let l1_foo = find_symbol_via_sql(
        searcher.store(),
        "SELECT s.id FROM symbols s JOIN symbol_locations l ON l.symbol_id=s.id
         JOIN files f ON f.id=l.file_id
         WHERE s.scheme='l1' AND s.name='foo' AND f.path='src/foo_def.c' LIMIT 1",
    );
    let scip_symbol = find_symbol_via_sql(
        searcher.store(),
        "SELECT t.symbol_id FROM refs r JOIN ref_targets t ON t.ref_id=r.id
         JOIN files f ON f.id=r.file_id
         WHERE f.path='src/a.c' AND r.origin='ctx-a' LIMIT 1",
    );
    let big_target = find_symbol_via_sql(
        searcher.store(),
        "SELECT s.id FROM symbols s JOIN symbol_locations l ON l.symbol_id=s.id
         JOIN files f ON f.id=l.file_id
         WHERE s.scheme='l1' AND s.name='big_target' AND f.path='src/big.c' LIMIT 1",
    );
    let actual_cafe_paths: Vec<String> = [
        "SELECT path FROM files WHERE path LIKE 'src/nfc/%' LIMIT 1",
        "SELECT path FROM files WHERE path LIKE 'src/nfd/%' LIMIT 1",
        "SELECT path FROM files WHERE path LIKE 'src/中文%' LIMIT 1",
    ]
    .iter()
    .map(|sql| {
        searcher
            .store()
            .conn()
            .query_row(sql, [], |r| r.get::<_, String>(0))
            .unwrap()
    })
    .collect();
    let nfc_path = actual_cafe_paths[0].clone();
    let nfd_path = actual_cafe_paths[1].clone();
    let literal_path = actual_cafe_paths[2].clone();
    let cafe_alias_nfc = flip_cafe_normalization(&nfc_path);
    let cafe_alias_nfd = flip_cafe_normalization(&nfd_path);
    drop(searcher);

    // Long-origin synthetic refs on src/output.c let real TCP cursor batches hit
    // the same shared 2 MiB response_bytes budget without changing existing paths.
    let long_origin = "o".repeat(2048);
    {
        let mut store = Store::open_rw(&db_path(&idx_b)).unwrap();
        {
            let conn = store.conn();
            let fid: i64 = conn
                .query_row("SELECT id FROM files WHERE path='src/output.c'", [], |r| {
                    r.get(0)
                })
                .unwrap();
            conn.execute(
                "WITH RECURSIVE n(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM n WHERE x<249)
                 INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,origin)
                 SELECT ?1, x*10, x*10+1, x+1, 1, x+1, 2,
                        'foo', 'function', 'resolved', ?2 FROM n",
                rusqlite::params![fid, long_origin],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT r.id, ?1, 0, 'l1', 'heuristic'
                 FROM refs r WHERE r.file_id=?2 AND r.origin=?3",
                rusqlite::params![l1_foo, fid, long_origin],
            )
            .unwrap();
        }
        store.rebuild_ref_occurrence_keys().unwrap();
    }

    let current_b_before = fs::read(idx_b.join("CURRENT")).unwrap();
    let db_b_before = fs::read(db_path(&idx_b)).unwrap();
    let many_source_before = fs::read(corpus.join("src/many.c")).unwrap();
    let literal_source_before = fs::read(corpus.join(&literal_path)).unwrap();
    let output_source_before = fs::read(corpus.join("src/output.c")).unwrap();
    let raw_many_git = git_bytes(&corpus, &["show", "HEAD:src/many.c"]);

    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let server_a = start_server(binary, &corpus, &idx_a, port_a);
    let snap_a = snapshot_of(port_a);
    let port_b = free_port();
    let server_b = start_server(binary, &corpus, &idx_b, port_b);
    let snap_b = snapshot_of(port_b);
    assert_ne!(snap_a, snap_b);

    let proxy_a = RecordingProxy::start(port_a);
    let proxy_b = RecordingProxy::start(port_b);
    let mut client_a = McpClient::start(binary, &proxy_a.url());
    let mut client_b = McpClient::start(binary, &proxy_b.url());
    let init_a = client_a.init();
    let init_b = client_b.init();
    assert_eq!(init_a["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(init_b["result"]["protocolVersion"], "2025-03-26");
    assert!(proxy_a.take_requests().is_empty());
    assert!(proxy_b.take_requests().is_empty());

    let listed = client_b.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 26);
    let context_tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_context")
        .expect("openxref_context tool");
    let branches = context_tool["inputSchema"]["properties"]["items"]["items"]["oneOf"]
        .as_array()
        .unwrap();
    let refs_branch = branches
        .iter()
        .find(|branch| branch["properties"]["kind"]["const"] == "refs")
        .unwrap();
    assert_eq!(refs_branch["properties"]["cursor"]["type"], "string");
    assert!(proxy_b.take_requests().is_empty());

    // ------------------------------------------------------------------
    // 1. Three real pages (60 + 75 + 70 = 205) with two explicit cursor
    //    continuations, changed limits, replay, terminal, raw Git/SQLite oracle.
    // ------------------------------------------------------------------
    let page1_args = json!({
        "snapshot_id": snap_b,
        "items": [
            {"kind": "refs", "symbol_id": l1_foo, "limit": 60, "exact_path": "src/many.c"}
        ]
    });
    let page1 =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &snap_b, &page1_args);
    let page1_data = &page1["response"]["items"][0]["data"];
    assert_eq!(page1_data["references"].as_array().unwrap().len(), 60);
    assert_eq!(page1_data["terminal"], false);
    assert_eq!(page1_data["complete"], false);
    assert!(!page1_data["next_cursor"].as_str().unwrap().is_empty());
    assert_direct_exact_get_parity(
        port_b,
        &snap_b,
        l1_foo,
        "src/many.c",
        None,
        Some(60),
        None,
        page1_data,
    );
    let cursor1 = page1_data["next_cursor"].as_str().unwrap().to_string();
    let payload1 = decode_cursor(&cursor1);
    assert_eq!(payload1["v"], 2);
    assert_eq!(payload1["snapshot_id"], snap_b);
    assert_eq!(payload1["symbol_id"], l1_foo);
    assert_eq!(payload1["exact_path"], "src/many.c");

    let page2_args = json!({
        "snapshot_id": snap_b,
        "items": [
            {
                "kind": "refs",
                "symbol_id": l1_foo,
                "limit": 75,
                "exact_path": "src/many.c",
                "cursor": cursor1
            },
            {"kind": "file", "path": "src/pair.c", "start_line": 0, "end_line": 1}
        ]
    });
    let page2 =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &snap_b, &page2_args);
    let items2 = page2["response"]["items"].as_array().unwrap();
    assert_eq!(items2[0]["ok"], true, "{}", items2[0]);
    assert_eq!(items2[1]["ok"], true, "{}", items2[1]);
    let page2_data = &items2[0]["data"];
    assert_eq!(page2_data["references"].as_array().unwrap().len(), 75);
    assert_eq!(page2_data["terminal"], false);
    assert_eq!(page2_data["complete"], false);
    assert_direct_exact_get_parity(
        port_b,
        &snap_b,
        l1_foo,
        "src/many.c",
        None,
        Some(75),
        Some(&cursor1),
        page2_data,
    );
    let cursor2 = page2_data["next_cursor"].as_str().unwrap().to_string();
    assert_ne!(cursor2, cursor1);
    assert_eq!(decode_cursor(&cursor2)["v"], 2);

    let page3_args = json!({
        "snapshot_id": snap_b,
        "items": [{
            "kind": "refs",
            "symbol_id": l1_foo,
            "limit": 200,
            "exact_path": "src/many.c",
            "cursor": cursor2
        }]
    });
    let page3 =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &snap_b, &page3_args);
    let page3_data = &page3["response"]["items"][0]["data"];
    assert_eq!(page3_data["references"].as_array().unwrap().len(), 70);
    assert_eq!(page3_data["terminal"], true);
    assert_eq!(page3_data["complete"], true);
    assert_eq!(page3_data["next_cursor"], Value::Null);
    assert_direct_exact_get_parity(
        port_b,
        &snap_b,
        l1_foo,
        "src/many.c",
        None,
        Some(200),
        Some(&cursor2),
        page3_data,
    );

    // Replaying cursor1 with the same changed limit returns identical page 2.
    let replay =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &snap_b, &page2_args);
    assert_eq!(replay["response"]["items"][0]["data"], *page2_data);

    let mut many_rows: Vec<Value> = Vec::new();
    for data in [page1_data, page2_data, page3_data] {
        many_rows.extend(data["references"].as_array().unwrap().iter().cloned());
    }
    assert_eq!(many_rows.len(), 205);
    let mut many_keys = BTreeSet::new();
    for row in &many_rows {
        let key = format!("{}:{}-{}", row["path"], row["start_byte"], row["end_byte"]);
        assert!(
            many_keys.insert(key),
            "duplicate row across MCP cursor pages"
        );
        assert_eq!(row["path"], "src/many.c");
    }
    assert_eq!(many_keys.len(), 205);

    // Independent raw Git blob oracle for byte/line/UTF-16 coordinates plus
    // actual SQLite occurrence-key order.
    let raw_many_str = std::str::from_utf8(&raw_many_git).unwrap();
    let expected_many_offsets: Vec<(u64, u64)> = raw_many_git
        .windows(5)
        .enumerate()
        .filter(|(_, window)| *window == b"foo()")
        .map(|(offset, _)| (offset as u64, (offset + 3) as u64))
        .collect();
    assert_eq!(expected_many_offsets.len(), 205);
    let got_many_offsets: Vec<(u64, u64)> = many_rows
        .iter()
        .map(|row| {
            (
                row["start_byte"].as_u64().unwrap(),
                row["end_byte"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(got_many_offsets, expected_many_offsets);
    for row in &many_rows {
        let start = row["start_byte"].as_u64().unwrap() as usize;
        let end = row["end_byte"].as_u64().unwrap() as usize;
        assert_eq!(&raw_many_git[start..end], b"foo");
        let (line, col) = byte_line_col(raw_many_str, start);
        assert_eq!(row["start_line"], line as u64, "{row}");
        assert_eq!(row["start_character"], col as u64, "{row}");
        let (end_line, end_col) = byte_line_col(raw_many_str, end);
        assert_eq!(row["end_line"], end_line as u64, "{row}");
        assert_eq!(row["end_character"], end_col as u64, "{row}");
    }
    let sqlite_rows: Vec<(String, u32, u32)> = {
        let conn = rusqlite::Connection::open_with_flags(
            db_path(&idx_b),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT path,start_byte,end_byte FROM ref_occurrence_keys
                 WHERE symbol_id=?1 AND path='src/many.c'
                 ORDER BY path,start_byte,end_byte",
            )
            .unwrap();
        let rows = stmt
            .query_map(rusqlite::params![l1_foo], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        rows
    };
    let got_sqlite_rows: Vec<(String, u32, u32)> = many_rows
        .iter()
        .map(|row| {
            (
                row["path"].as_str().unwrap().to_string(),
                row["start_byte"].as_u64().unwrap() as u32,
                row["end_byte"].as_u64().unwrap() as u32,
            )
        })
        .collect();
    assert_eq!(got_sqlite_rows, sqlite_rows);
    assert_eq!(sqlite_rows.len(), 205);

    // ------------------------------------------------------------------
    // 2. Literal space/+/%/CJK and NFC/NFD paths continue with explicit
    //    cursor pages without trimming/normalization/percent-decoding.
    // ------------------------------------------------------------------
    let literal_args = json!({
        "snapshot_id": snap_b,
        "items": [
            {"kind": "refs", "symbol_id": l1_foo, "limit": 1, "exact_path": literal_path}
        ]
    });
    let literal_page1 =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &snap_b, &literal_args);
    let literal_data1 = &literal_page1["response"]["items"][0]["data"];
    assert_eq!(literal_data1["terminal"], false);
    let literal_cursor = literal_data1["next_cursor"].as_str().unwrap().to_string();
    assert_eq!(decode_cursor(&literal_cursor)["exact_path"], literal_path);
    assert_direct_exact_get_parity(
        port_b,
        &snap_b,
        l1_foo,
        &literal_path,
        None,
        Some(1),
        None,
        literal_data1,
    );
    let literal_args2 = json!({
        "snapshot_id": snap_b,
        "items": [{
            "kind": "refs",
            "symbol_id": l1_foo,
            "limit": 1,
            "exact_path": literal_path,
            "cursor": literal_cursor
        }]
    });
    let literal_page2 =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &snap_b, &literal_args2);
    let literal_data2 = &literal_page2["response"]["items"][0]["data"];
    assert_eq!(literal_data2["terminal"], true);
    assert_eq!(literal_data2["complete"], true);
    assert_eq!(literal_data2["next_cursor"], Value::Null);
    assert_eq!(literal_data2["references"][0]["path"], literal_path);
    assert_direct_exact_get_parity(
        port_b,
        &snap_b,
        l1_foo,
        &literal_path,
        None,
        Some(1),
        Some(&literal_cursor),
        literal_data2,
    );
    assert_ne!(
        literal_data1["references"][0]["start_byte"],
        literal_data2["references"][0]["start_byte"]
    );

    for (path, alias) in [(&nfc_path, &cafe_alias_nfd), (&nfd_path, &cafe_alias_nfc)] {
        let first_args = json!({
            "snapshot_id": snap_b,
            "items": [{"kind": "refs", "symbol_id": l1_foo, "limit": 1, "exact_path": path}]
        });
        let first =
            assert_context_success_parity(&mut client_b, &proxy_b, port_b, &snap_b, &first_args);
        let first_data = &first["response"]["items"][0]["data"];
        assert_eq!(first_data["terminal"], false, "{path}");
        let cursor = first_data["next_cursor"].as_str().unwrap().to_string();
        assert_eq!(decode_cursor(&cursor)["exact_path"], path.as_str());
        assert_direct_exact_get_parity(
            port_b,
            &snap_b,
            l1_foo,
            path,
            None,
            Some(1),
            None,
            first_data,
        );
        let second_args = json!({
            "snapshot_id": snap_b,
            "items": [{
                "kind": "refs",
                "symbol_id": l1_foo,
                "limit": 1,
                "exact_path": path,
                "cursor": cursor
            }]
        });
        let second =
            assert_context_success_parity(&mut client_b, &proxy_b, port_b, &snap_b, &second_args);
        let second_data = &second["response"]["items"][0]["data"];
        assert_eq!(second_data["terminal"], true, "{path}");
        assert_eq!(second_data["references"][0]["path"], path.as_str());
        assert_direct_exact_get_parity(
            port_b,
            &snap_b,
            l1_foo,
            path,
            None,
            Some(1),
            Some(&cursor),
            second_data,
        );

        let alias_args = json!({
            "snapshot_id": snap_b,
            "items": [{"kind": "refs", "symbol_id": l1_foo, "limit": 10, "exact_path": alias}]
        });
        let alias_batch =
            assert_context_success_parity(&mut client_b, &proxy_b, port_b, &snap_b, &alias_args);
        let alias_data = &alias_batch["response"]["items"][0]["data"];
        assert_eq!(alias_data["references"], json!([]), "{path} alias {alias}");
        assert_eq!(alias_data["terminal"], true);
        assert_eq!(alias_data["complete"], true);
        assert_eq!(alias_data["next_cursor"], Value::Null);
    }

    // No-hit/leading-space terminal controls and partial returned-row evidence.
    let miss_args = json!({
        "snapshot_id": snap_b,
        "items": [
            {"kind": "refs", "symbol_id": l1_foo, "limit": 10, "exact_path": " src/pair.c"},
            {"kind": "refs", "symbol_id": l1_foo, "limit": 10, "exact_path": "src/missing.c"}
        ]
    });
    let miss = assert_context_success_parity(&mut client_b, &proxy_b, port_b, &snap_b, &miss_args);
    for index in 0..2 {
        let data = &miss["response"]["items"][index]["data"];
        assert_eq!(data["references"], json!([]), "index {index}");
        assert_eq!(data["terminal"], true, "index {index}");
        assert_eq!(data["complete"], true, "index {index}");
        assert_eq!(data["next_cursor"], Value::Null, "index {index}");
    }

    let partial_args = json!({
        "snapshot_id": snap_b,
        "items": [{
            "kind": "refs",
            "symbol_id": partial_symbol_id,
            "limit": 10,
            "origin": "ctx-a",
            "exact_path": "src/partial.c"
        }]
    });
    let partial =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &snap_b, &partial_args);
    let partial_data = &partial["response"]["items"][0]["data"];
    assert_eq!(partial_data["terminal"], true);
    assert_eq!(partial_data["complete"], true);
    assert_eq!(partial_data["next_cursor"], Value::Null);
    assert_eq!(partial_data["evidence_budget_reached"], true);
    assert_eq!(partial_data["evidence_complete"], false);
    assert_eq!(partial_data["references"][0]["evidence_partial"], true);
    assert_direct_exact_get_parity(
        port_b,
        &snap_b,
        partial_symbol_id,
        "src/partial.c",
        Some("ctx-a"),
        Some(10),
        None,
        partial_data,
    );

    // ------------------------------------------------------------------
    // 3. Two-origin SCIP + origin cursor ownership + same symbol across A/B.
    // ------------------------------------------------------------------
    let origin_first_args = json!({
        "snapshot_id": snap_b,
        "items": [{
            "kind": "refs",
            "symbol_id": l1_foo,
            "limit": 1,
            "origin": "l1",
            "exact_path": "src/pair.c"
        }]
    });
    let origin_first =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &snap_b, &origin_first_args);
    let origin_first_data = &origin_first["response"]["items"][0]["data"];
    assert_eq!(origin_first_data["terminal"], false);
    let origin_cursor = origin_first_data["next_cursor"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(decode_cursor(&origin_cursor)["origin"], "l1");
    assert_direct_exact_get_parity(
        port_b,
        &snap_b,
        l1_foo,
        "src/pair.c",
        Some("l1"),
        Some(1),
        None,
        origin_first_data,
    );
    let origin_second_args = json!({
        "snapshot_id": snap_b,
        "items": [{
            "kind": "refs",
            "symbol_id": l1_foo,
            "limit": 1,
            "origin": "l1",
            "exact_path": "src/pair.c",
            "cursor": origin_cursor
        }]
    });
    let origin_second = assert_context_success_parity(
        &mut client_b,
        &proxy_b,
        port_b,
        &snap_b,
        &origin_second_args,
    );
    let origin_second_data = &origin_second["response"]["items"][0]["data"];
    assert_eq!(origin_second_data["terminal"], true);
    assert_eq!(origin_second_data["references"][0]["path"], "src/pair.c");
    assert_direct_exact_get_parity(
        port_b,
        &snap_b,
        l1_foo,
        "src/pair.c",
        Some("l1"),
        Some(1),
        Some(&origin_cursor),
        origin_second_data,
    );

    // Two-origin SCIP exact refs are real on both A and B and compare with the
    // same-pin direct GET.
    for (client, proxy, port, snap) in [
        (&mut client_a, &proxy_a, port_a, &snap_a),
        (&mut client_b, &proxy_b, port_b, &snap_b),
    ] {
        for origin in [None, Some("ctx-a"), Some("ctx-b")] {
            let mut item = json!({
                "kind": "refs",
                "symbol_id": scip_symbol,
                "limit": 10,
                "exact_path": "src/a.c"
            });
            if let Some(origin) = origin {
                item["origin"] = json!(origin);
            }
            let args = json!({"snapshot_id": snap, "items": [item.clone()]});
            let structured = assert_context_success_parity(client, proxy, port, snap, &args);
            let data = &structured["response"]["items"][0]["data"];
            assert!(
                !data["references"].as_array().unwrap().is_empty(),
                "origin {origin:?} must return real SCIP refs: {data}"
            );
            assert_direct_exact_get_parity(
                port,
                snap,
                scip_symbol,
                "src/a.c",
                origin,
                Some(10),
                None,
                data,
            );
        }
    }

    // Generation A/B first pages, cross-generation cursor item-local errors,
    // and batch-level wrong pin 409 with re-pin hint.
    let a_first_args = json!({
        "snapshot_id": snap_a,
        "items": [
            {"kind": "refs", "symbol_id": l1_foo, "limit": 1, "exact_path": "src/pair.c"},
            {"kind": "file", "path": "src/foo_def.c", "start_line": 0, "end_line": 2}
        ]
    });
    let a_first =
        assert_context_success_parity(&mut client_a, &proxy_a, port_a, &snap_a, &a_first_args);
    let a_cursor = a_first["response"]["items"][0]["data"]["next_cursor"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        a_first["response"]["items"][1]["data"]["lines"][1],
        "int foo(void) { return 0; }"
    );
    let b_first_args = json!({
        "snapshot_id": snap_b,
        "items": [
            {"kind": "refs", "symbol_id": l1_foo, "limit": 1, "exact_path": "src/pair.c"},
            {"kind": "file", "path": "src/foo_def.c", "start_line": 0, "end_line": 2}
        ]
    });
    let b_first =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &snap_b, &b_first_args);
    let b_cursor = b_first["response"]["items"][0]["data"]["next_cursor"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        b_first["response"]["items"][1]["data"]["lines"][1],
        "int foo(void) { return 1; }"
    );
    assert_direct_exact_get_parity(
        port_a,
        &snap_a,
        l1_foo,
        "src/pair.c",
        None,
        Some(1),
        None,
        &a_first["response"]["items"][0]["data"],
    );
    assert_direct_exact_get_parity(
        port_b,
        &snap_b,
        l1_foo,
        "src/pair.c",
        None,
        Some(1),
        None,
        &b_first["response"]["items"][0]["data"],
    );

    for (client, proxy, port, snap, loaded_other, foreign_cursor) in [
        (&mut client_a, &proxy_a, port_a, &snap_a, &snap_b, &b_cursor),
        (&mut client_b, &proxy_b, port_b, &snap_b, &snap_a, &a_cursor),
    ] {
        let args = json!({
            "snapshot_id": snap,
            "items": [
                {"kind": "file", "path": "src/pair.c", "start_line": 0, "end_line": 1},
                {
                    "kind": "refs",
                    "symbol_id": l1_foo,
                    "limit": 1,
                    "exact_path": "src/pair.c",
                    "cursor": foreign_cursor
                }
            ]
        });
        let structured = assert_context_success_parity(client, proxy, port, snap, &args);
        let items = structured["response"]["items"].as_array().unwrap();
        assert_eq!(items[0]["ok"], true, "{}", items[0]);
        assert_eq!(items[1]["ok"], false, "{}", items[1]);
        assert_eq!(items[1]["error"]["code"], "snapshot_mismatch");
        assert!(items[1]["error"]["error"]
            .as_str()
            .unwrap()
            .contains(&format!("cursor represents snapshot {loaded_other}")));
        let uri = exact_uri(
            snap,
            l1_foo,
            "src/pair.c",
            None,
            Some(1),
            Some(foreign_cursor),
        );
        let (direct_status, direct) = http_get(port, &uri);
        assert_eq!(direct_status, 409, "{direct}");
        assert_eq!(items[1]["error"]["error"], direct["error"]);
    }

    for (client, proxy, port, wrong_snap) in [
        (&mut client_a, &proxy_a, port_a, &snap_b),
        (&mut client_b, &proxy_b, port_b, &snap_a),
    ] {
        let args = json!({
            "snapshot_id": wrong_snap,
            "items": [
                {
                    "kind": "refs",
                    "symbol_id": l1_foo,
                    "limit": 1,
                    "exact_path": "src/pair.c",
                    "cursor": null,
                    "offset": 1
                },
                {"kind": "file", "path": "src/pair.c"}
            ]
        });
        assert_wrong_pin_409(client, proxy, port, &args);
    }

    // ------------------------------------------------------------------
    // 4. Mixed cursor error matrix: null/false/number/array/object/blank/
    //    malformed/v1/wrong path|origin|symbol|snapshot + offset conflict and
    //    valid siblings. Every batch is exactly one POST with full HTTP parity.
    // ------------------------------------------------------------------
    let (legacy_status, legacy_page) = http_get(
        port_b,
        &format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&limit=1",
            query_encode(&snap_b),
            l1_foo
        ),
    );
    assert_eq!(legacy_status, 200, "{legacy_page}");
    let legacy_cursor = legacy_page["next_cursor"].as_str().unwrap().to_string();
    assert!(legacy_cursor.starts_with("refs1:"));
    let pair_first_args = json!({
        "snapshot_id": snap_b,
        "items": [{
            "kind": "refs",
            "symbol_id": l1_foo,
            "limit": 1,
            "exact_path": "src/pair.c"
        }]
    });
    let pair_first =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &snap_b, &pair_first_args);
    let pair_cursor = pair_first["response"]["items"][0]["data"]["next_cursor"]
        .as_str()
        .unwrap()
        .to_string();
    let pair_second_args = json!({
        "snapshot_id": snap_b,
        "items": [{
            "kind": "refs",
            "symbol_id": l1_foo,
            "limit": 1,
            "exact_path": "src/pair.c",
            "cursor": pair_cursor
        }]
    });
    let pair_second =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &snap_b, &pair_second_args);
    let pair_second_data = pair_second["response"]["items"][0]["data"].clone();

    let valid_cursor_item = json!({
        "kind": "refs",
        "symbol_id": l1_foo,
        "limit": 1,
        "exact_path": "src/pair.c",
        "cursor": pair_cursor
    });
    let error_items = vec![
        json!({"kind": "file", "path": "src/pair.c", "start_line": 0, "end_line": 1}),
        valid_cursor_item.clone(),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": 1, "exact_path": "src/pair.c", "cursor": null}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": 1, "exact_path": "src/pair.c", "cursor": false}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": 1, "exact_path": "src/pair.c", "cursor": 7}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": 1, "exact_path": "src/pair.c", "cursor": []}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": 1, "exact_path": "src/pair.c", "cursor": {}}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": 1, "exact_path": "src/pair.c", "cursor": ""}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": 1, "exact_path": "src/pair.c", "cursor": "  \t\n "}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": 1, "exact_path": "src/pair.c", "cursor": "refs1:zz"}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": 1, "exact_path": "src/pair.c", "cursor": "refs1:00"}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": 1, "exact_path": "src/pair.c", "cursor": legacy_cursor}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": 1, "exact_path": "src/pair.c.extra.c", "cursor": pair_cursor}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": 1, "origin": "ctx-a", "exact_path": "src/pair.c", "cursor": pair_cursor}),
        json!({"kind": "refs", "symbol_id": scip_symbol, "limit": 1, "exact_path": "src/pair.c", "cursor": pair_cursor}),
        json!({"kind": "file", "path": "src/pair.c.extra.c", "start_line": 0, "end_line": 1}),
    ];
    assert_eq!(error_items.len(), 16);
    let error_args = json!({"snapshot_id": snap_b, "items": error_items});
    let error_batch =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &snap_b, &error_args);
    let error_out = error_batch["response"]["items"].as_array().unwrap();
    assert_eq!(error_out.len(), 16);
    assert_eq!(error_out[0]["ok"], true);
    assert_eq!(error_out[1]["ok"], true);
    assert_eq!(error_out[1]["data"], pair_second_data);
    assert_eq!(error_out[15]["ok"], true);
    let expected_messages = [
        "cursor must be a string when provided; null or non-string values are not accepted",
        "cursor must be a string when provided; null or non-string values are not accepted",
        "cursor must be a string when provided; null or non-string values are not accepted",
        "cursor must be a string when provided; null or non-string values are not accepted",
        "cursor must be a string when provided; null or non-string values are not accepted",
        "invalid cursor",
        "invalid cursor",
        "invalid cursor",
        "invalid cursor payload",
        "cursor is not an exact_path cursor and cannot be used with exact_path",
        "cursor exact_path does not match the requested exact_path",
        "cursor does not belong to this symbol/origin query",
        "cursor does not belong to this symbol/origin query",
    ];
    assert_eq!(expected_messages.len(), 13);
    for (offset, expected) in expected_messages.iter().enumerate() {
        let item = &error_out[2 + offset];
        assert_eq!(item["index"], (2 + offset) as u64, "{item}");
        assert_eq!(item["kind"], "refs", "{item}");
        assert_eq!(item["ok"], false, "{item}");
        assert!(item.get("data").is_none(), "{item}");
        assert_eq!(item["error"]["code"], "bad_request", "{item}");
        assert_eq!(item["error"]["retryable"], false, "{item}");
        assert_eq!(item["error"]["error"], *expected, "{item}");
    }
    for (offset, symbol_id, path, origin, cursor) in [
        (5usize, l1_foo, "src/pair.c", None, ""),
        (6, l1_foo, "src/pair.c", None, "  \t\n "),
        (7, l1_foo, "src/pair.c", None, "refs1:zz"),
        (8, l1_foo, "src/pair.c", None, "refs1:00"),
        (9, l1_foo, "src/pair.c", None, legacy_cursor.as_str()),
        (10, l1_foo, "src/pair.c.extra.c", None, pair_cursor.as_str()),
        (
            11,
            l1_foo,
            "src/pair.c",
            Some("ctx-a"),
            pair_cursor.as_str(),
        ),
        (12, scip_symbol, "src/pair.c", None, pair_cursor.as_str()),
    ] {
        let (direct_status, direct) = http_get(
            port_b,
            &exact_uri(&snap_b, symbol_id, path, origin, Some(1), Some(cursor)),
        );
        assert_eq!(direct_status, 400, "offset {offset}: {direct}");
        assert_eq!(error_out[2 + offset]["error"]["error"], direct["error"]);
    }
    assert_eq!(error_batch["response"]["work"]["successful_items"], 3);
    assert_eq!(error_batch["response"]["work"]["failed_items"], 13);
    assert_eq!(error_batch["response"]["work"]["skipped_items"], 0);
    assert_eq!(error_batch["response"]["work"]["refs_items_ok"], 1);

    // Offset presence with a valid cursor is item-local with a valid sibling,
    // and the batch still sends exactly one POST.
    let offset_args = json!({
        "snapshot_id": snap_b,
        "items": [
            valid_cursor_item.clone(),
            {
                "kind": "refs",
                "symbol_id": l1_foo,
                "limit": 1,
                "exact_path": "src/pair.c",
                "cursor": pair_cursor,
                "offset": 1
            },
            {"kind": "file", "path": "src/pair.c", "start_line": 0, "end_line": 1}
        ]
    });
    let offset_batch =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &snap_b, &offset_args);
    let offset_out = offset_batch["response"]["items"].as_array().unwrap();
    assert_eq!(offset_out[0]["ok"], true);
    assert_eq!(offset_out[0]["data"], pair_second_data);
    assert_eq!(offset_out[1]["ok"], false);
    assert_eq!(offset_out[1]["error"]["code"], "bad_request");
    assert_eq!(
        offset_out[1]["error"]["error"],
        "offset is not supported with exact_path; use limit and the exact_path cursor"
    );
    assert_eq!(offset_out[2]["ok"], true);

    // Legacy v1 cursor in exact mode and exact v2 cursor in legacy mode remain
    // typed errors (the latter is rejected locally for context legacy refs).
    let (v2_legacy_status, v2_legacy) = http_get(
        port_b,
        &format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&limit=1&cursor={}",
            query_encode(&snap_b),
            l1_foo,
            query_encode(&pair_cursor)
        ),
    );
    assert_eq!(v2_legacy_status, 400, "{v2_legacy}");
    assert!(v2_legacy["error"]
        .as_str()
        .unwrap()
        .contains("exact_path cursor"));

    // ------------------------------------------------------------------
    // 5. Local structural rejection: legacy cursor (string/null/false/number/
    //    array/object) and other item cursors are local typed 400 with zero POST.
    // ------------------------------------------------------------------
    let mut local_bad_cases: Vec<Value> = Vec::new();
    for cursor in [
        json!("x"),
        Value::Null,
        json!(false),
        json!(7),
        json!([]),
        json!({}),
    ] {
        local_bad_cases.push(json!({
            "snapshot_id": snap_b,
            "items": [{"kind": "refs", "symbol_id": l1_foo, "cursor": cursor}]
        }));
    }
    local_bad_cases.extend([
        json!({
            "snapshot_id": snap_b,
            "items": [
                {"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c"},
                {"kind": "refs", "symbol_id": l1_foo, "cursor": "x"}
            ]
        }),
        json!({
            "snapshot_id": snap_b,
            "items": [
                {"kind": "refs", "symbol_id": l1_foo, "cursor": null},
                {"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c"}
            ]
        }),
        json!({"snapshot_id": snap_b, "items": [{"kind": "file", "path": "src/pair.c", "cursor": "x"}]}),
        json!({"snapshot_id": snap_b, "items": [{"kind": "xref", "path": "src/pair.c", "line": 0, "character": 0, "cursor": "x"}]}),
        json!({"snapshot_id": snap_b, "items": [{"kind": "relationships", "symbol_id": l1_foo, "direction": "outgoing", "cursor": "x"}]}),
        json!({"snapshot_id": snap_b, "items": [{"kind": "search", "q": "foo", "cursor": "x"}]}),
        json!({
            "snapshot_id": snap_b,
            "items": [{"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c", "cursor": "x", "extra": 1}]
        }),
        json!({
            "snapshot_id": snap_b,
            "items": [{"kind": "refs", "exact_path": "src/pair.c", "cursor": "x"}]
        }),
        json!({
            "snapshot_id": snap_b,
            "items": [{"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c", "cursor": "x", "origin": 7}]
        }),
        json!({"items": [{"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c", "cursor": "x"}]}),
        json!({"snapshot_id": " ", "items": [{"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c", "cursor": "x"}]}),
        json!({
            "snapshot_id": snap_b,
            "items": [{"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c", "cursor": "x"}],
            "deadline_ms": 1
        }),
    ]);
    for args in &local_bad_cases {
        assert_local_bad_request(&mut client_b, &proxy_b, args, None);
    }

    // The existing 16-item batch cap remains the HTTP source of truth: 17
    // cursor items are forwarded in exactly one POST and rejected at request
    // level before any item work, preserving direct HTTP 400 parity.
    let too_many_args = json!({
        "snapshot_id": snap_b,
        "items": (0..17)
            .map(|_| json!({
                "kind": "refs",
                "symbol_id": l1_foo,
                "exact_path": "src/pair.c",
                "cursor": "x"
            }))
            .collect::<Vec<_>>()
    });
    let too_many = mcp_context_call(&mut client_b, &proxy_b, &too_many_args);
    assert_eq!(too_many["isError"], true, "{too_many}");
    let (too_many_status, too_many_direct, _) =
        http_post_raw(port_b, "/api/v1/context", &too_many_args);
    assert_eq!(too_many_status, 400, "{too_many_direct}");
    assert_eq!(too_many["structuredContent"], too_many_direct);
    assert_eq!(too_many["structuredContent"]["code"], "bad_request");
    assert_eq!(too_many["_meta"]["http_status"], 400);
    assert!(too_many["structuredContent"].get("response").is_none());

    // ------------------------------------------------------------------
    // 6. Shared budgets remain in force for cursor items: 8 MiB source work,
    //    2 MiB output response_bytes, 16 items, fixed 5 s deadline.
    // ------------------------------------------------------------------
    let big_first_args = json!({
        "snapshot_id": snap_b,
        "items": [{
            "kind": "refs",
            "symbol_id": big_target,
            "limit": 1,
            "exact_path": "src/big.c"
        }]
    });
    let big_first =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &snap_b, &big_first_args);
    let big_first_data = &big_first["response"]["items"][0]["data"];
    assert_eq!(big_first_data["terminal"], false, "{big_first_data}");
    let big_cursor = big_first_data["next_cursor"].as_str().unwrap().to_string();
    assert_direct_exact_get_parity(
        port_b,
        &snap_b,
        big_target,
        "src/big.c",
        None,
        Some(1),
        None,
        big_first_data,
    );
    let (direct_big_status, direct_big_cursor_page) = http_get(
        port_b,
        &exact_uri(
            &snap_b,
            big_target,
            "src/big.c",
            None,
            Some(100),
            Some(&big_cursor),
        ),
    );
    assert_eq!(direct_big_status, 200, "{direct_big_cursor_page}");
    let cursor_work_items: Vec<Value> = (0..16)
        .map(|_| {
            json!({
                "kind": "refs",
                "symbol_id": big_target,
                "limit": 100,
                "exact_path": "src/big.c",
                "cursor": big_cursor
            })
        })
        .collect();
    let cursor_work_args = json!({"snapshot_id": snap_b, "items": cursor_work_items});
    let cursor_work =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &snap_b, &cursor_work_args);
    let cursor_work_response = &cursor_work["response"];
    assert_eq!(cursor_work_response["complete"], false);
    assert_eq!(cursor_work_response["limit_status"]["hit"], true);
    assert_eq!(
        cursor_work_response["limit_status"]["kind"],
        "request_work_bytes"
    );
    assert_eq!(
        cursor_work_response["limit_status"]["limit"],
        8 * 1024 * 1024
    );
    let cursor_work_out = cursor_work_response["items"].as_array().unwrap();
    assert_eq!(cursor_work_out.len(), 16);
    assert_eq!(cursor_work_out[0]["ok"], true, "{}", cursor_work_out[0]);
    assert_eq!(cursor_work_out[0]["data"], direct_big_cursor_page);
    let successes = cursor_work_response["work"]["successful_items"]
        .as_u64()
        .unwrap() as usize;
    let failed = cursor_work_response["work"]["failed_items"]
        .as_u64()
        .unwrap();
    let skipped = cursor_work_response["work"]["skipped_items"]
        .as_u64()
        .unwrap();
    assert!(successes >= 1, "{cursor_work_response}");
    assert!(failed >= 1, "{cursor_work_response}");
    assert!(skipped >= 1, "{cursor_work_response}");
    assert_eq!(successes as u64 + failed + skipped, 16);
    assert_eq!(
        cursor_work_response["work"]["refs_items_ok"],
        successes as u64
    );
    for item in &cursor_work_out[successes..] {
        assert_eq!(item["ok"], false, "{item}");
        assert_eq!(item["error"]["code"], "batch_limit_exceeded");
        assert_eq!(item["error"]["retryable"], false);
        assert_eq!(item["error"]["limit"]["kind"], "request_work_bytes");
    }
    let cursor_used = cursor_work_response["work"]["file_bytes_read"]
        .as_u64()
        .unwrap();
    assert!(cursor_used <= 8 * 1024 * 1024, "{cursor_used}");
    assert!(cursor_used > 7 * 1024 * 1024, "{cursor_used}");
    assert_eq!(
        cursor_used,
        (successes as u64) * big_content.len() as u64,
        "each processed cursor page must charge one big.c read"
    );

    let output_first_args = json!({
        "snapshot_id": snap_b,
        "items": [{
            "kind": "refs",
            "symbol_id": l1_foo,
            "limit": 1,
            "origin": long_origin,
            "exact_path": "src/output.c"
        }]
    });
    let output_first =
        assert_context_success_parity(&mut client_b, &proxy_b, port_b, &snap_b, &output_first_args);
    let output_first_data = &output_first["response"]["items"][0]["data"];
    assert_eq!(output_first_data["terminal"], false);
    let output_cursor = output_first_data["next_cursor"]
        .as_str()
        .unwrap()
        .to_string();
    let (direct_output_status, direct_output_cursor_page) = http_get(
        port_b,
        &exact_uri(
            &snap_b,
            l1_foo,
            "src/output.c",
            Some(&long_origin),
            Some(1000),
            Some(&output_cursor),
        ),
    );
    assert_eq!(direct_output_status, 200, "{direct_output_cursor_page}");
    let cursor_output_items: Vec<Value> = (0..6)
        .map(|_| {
            json!({
                "kind": "refs",
                "symbol_id": l1_foo,
                "limit": 1000,
                "origin": long_origin,
                "exact_path": "src/output.c",
                "cursor": output_cursor
            })
        })
        .collect();
    let cursor_output_args = json!({"snapshot_id": snap_b, "items": cursor_output_items});
    let cursor_output = assert_context_success_parity(
        &mut client_b,
        &proxy_b,
        port_b,
        &snap_b,
        &cursor_output_args,
    );
    let cursor_output_response = &cursor_output["response"];
    assert_eq!(cursor_output_response["complete"], false);
    assert_eq!(cursor_output_response["limit_status"]["hit"], true);
    assert_eq!(
        cursor_output_response["limit_status"]["kind"],
        "response_bytes"
    );
    assert_eq!(
        cursor_output_response["limit_status"]["limit"],
        2 * 1024 * 1024
    );
    assert!(cursor_output_response["response_bytes"].as_u64().unwrap() <= 2 * 1024 * 1024);
    let cursor_output_out = cursor_output_response["items"].as_array().unwrap();
    assert_eq!(cursor_output_out.len(), 6);
    assert_eq!(cursor_output_out[0]["ok"], true, "{}", cursor_output_out[0]);
    assert_eq!(cursor_output_out[0]["data"], direct_output_cursor_page);
    let output_successes = cursor_output_response["work"]["successful_items"]
        .as_u64()
        .unwrap() as usize;
    let output_failed = cursor_output_response["work"]["failed_items"]
        .as_u64()
        .unwrap();
    let output_skipped = cursor_output_response["work"]["skipped_items"]
        .as_u64()
        .unwrap();
    assert!(
        (1..6).contains(&output_successes),
        "{cursor_output_response}"
    );
    assert_eq!(
        cursor_output_response["work"]["refs_items_ok"],
        output_successes as u64
    );
    assert!(output_failed >= 1, "{cursor_output_response}");
    assert!(output_skipped >= 1, "{cursor_output_response}");
    assert_eq!(output_successes as u64 + output_failed + output_skipped, 6);
    for item in &cursor_output_out[output_successes..] {
        assert_eq!(item["ok"], false, "{item}");
        assert_eq!(item["error"]["code"], "batch_limit_exceeded");
        assert_eq!(item["error"]["retryable"], false);
        assert_eq!(item["error"]["limit"]["kind"], "response_bytes");
    }

    // Read-only guarantee: source files, fixed index DB and CURRENT unchanged.
    assert_eq!(fs::read(idx_b.join("CURRENT")).unwrap(), current_b_before);
    assert_eq!(fs::read(db_path(&idx_b)).unwrap(), db_b_before);
    assert_eq!(
        fs::read(corpus.join("src/many.c")).unwrap(),
        many_source_before
    );
    assert_eq!(
        fs::read(corpus.join(&literal_path)).unwrap(),
        literal_source_before
    );
    assert_eq!(
        fs::read(corpus.join("src/output.c")).unwrap(),
        output_source_before
    );

    let (stdout_a, stderr_a) = client_a.finish();
    let (stdout_b, stderr_b) = client_b.finish();
    assert!(!stdout_a.is_empty());
    assert!(!stdout_b.is_empty());
    assert!(stderr_a.is_empty(), "unexpected stderr: {stderr_a}");
    assert!(stderr_b.is_empty(), "unexpected stderr: {stderr_b}");
    drop(proxy_a);
    drop(proxy_b);
    drop(server_a);
    drop(server_b);
}
