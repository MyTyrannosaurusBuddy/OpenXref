//! Real stdio MCP client + local loopback fixture parity tests for #42.
//!
//! These tests spawn the real `xref serve` backend and the real `xref mcp`
//! child process, speak newline-delimited JSON-RPC over pipes, and compare
//! each read tool's structured response with the corresponding HTTP v1 JSON.

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};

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

fn remaining_until(deadline: Instant, phase: &str) -> io::Result<Duration> {
    match deadline.checked_duration_since(Instant::now()) {
        Some(remaining) if !remaining.is_zero() => Ok(remaining),
        _ => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("{phase}: readiness deadline exceeded"),
        )),
    }
}

fn is_timeout_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

/// Single bounded HTTP GET whose connect, request write and response reads all
/// share one absolute deadline (each blocking syscall is given only the
/// remaining budget and the deadline is re-checked before returning). Used by
/// the test-server readiness gate; ordinary tests use `http_get`.
fn http_get_until(port: u16, path: &str, deadline: Instant) -> io::Result<(u16, Value)> {
    let remaining = remaining_until(deadline, "connect to stats endpoint")?;
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, remaining).map_err(|error| {
        if is_timeout_error(&error) {
            io::Error::new(
                io::ErrorKind::TimedOut,
                format!("connect to stats endpoint timed out after {remaining:?}: {error}"),
            )
        } else {
            error
        }
    })?;
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    let bytes = request.as_bytes();
    let mut written = 0usize;
    while written < bytes.len() {
        let remaining = remaining_until(deadline, "write stats request")?;
        stream.set_write_timeout(Some(remaining))?;
        match stream.write(&bytes[written..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "write stats request: zero bytes written",
                ));
            }
            Ok(count) => written += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if is_timeout_error(&error) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("write stats request timed out after {remaining:?}: {error}"),
                ));
            }
            Err(error) => return Err(error),
        }
    }
    let mut raw = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let remaining = remaining_until(deadline, "read stats response")?;
        stream.set_read_timeout(Some(remaining))?;
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => raw.extend_from_slice(&buffer[..count]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if is_timeout_error(&error) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("read stats response timed out after {remaining:?}: {error}"),
                ));
            }
            Err(error) => return Err(error),
        }
    }
    remaining_until(deadline, "parse stats response")?;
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
    remaining_until(deadline, "return stats response")?;
    Ok((status, value))
}

fn http_get(port: u16, path: &str) -> io::Result<(u16, Value)> {
    http_get_until(port, path, Instant::now() + Duration::from_secs(10))
}

fn http_post_with_declared_length(
    port: u16,
    path: &str,
    declared_length: usize,
) -> io::Result<(u16, Value)> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(20)))?;
    stream.set_write_timeout(Some(Duration::from_secs(20)))?;
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nContent-Type: application/json\r\nContent-Length: {declared_length}\r\nConnection: close\r\n\r\n"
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
    let value: Value = serde_json::from_slice(&raw[header_end + 4..])
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    Ok((status, value))
}

fn http_post(port: u16, path: &str, body: &Value) -> io::Result<(u16, Value)> {
    let body_bytes = serde_json::to_vec(body).unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(20)))?;
    stream.set_write_timeout(Some(Duration::from_secs(20)))?;
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body_bytes.len()
    );
    stream.write_all(request.as_bytes())?;
    stream.write_all(&body_bytes)?;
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

struct Server {
    child: Option<Child>,
    stdout_lines: Arc<Mutex<Vec<String>>>,
    stderr_lines: Arc<Mutex<Vec<String>>>,
    stdout_join: Option<thread::JoinHandle<()>>,
    stderr_join: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(handle) = self.stdout_join.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr_join.take() {
            let _ = handle.join();
        }
    }

    fn diagnostics(&self) -> String {
        let stdout = self
            .stdout_lines
            .lock()
            .map(|lines| lines.join(" | "))
            .unwrap_or_default();
        let stderr = self
            .stderr_lines
            .lock()
            .map(|lines| lines.join(" | "))
            .unwrap_or_default();
        format!("stdout=[{stdout}] stderr=[{stderr}]")
    }

    fn has_listening_marker(&self, port: u16) -> bool {
        let needle = format!("OpenXref listening on http://127.0.0.1:{port}");
        self.stdout_lines
            .lock()
            .map(|lines| lines.iter().any(|line| line.contains(&needle)))
            .unwrap_or(false)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

fn spawn_server_process(binary: &str, corpus: &Path, index: &Path, port: u16) -> Server {
    let mut child = Command::new(binary)
        .args([
            "serve",
            "-i",
            index.to_str().unwrap(),
            "-r",
            corpus.to_str().unwrap(),
            "-p",
            &port.to_string(),
            "--bind",
            "127.0.0.1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn xref serve");
    let stdout = child.stdout.take().expect("xref serve stdout pipe");
    let stderr = child.stderr.take().expect("xref serve stderr pipe");
    let stdout_lines = Arc::new(Mutex::new(Vec::new()));
    let stderr_lines = Arc::new(Mutex::new(Vec::new()));
    let stdout_sink = Arc::clone(&stdout_lines);
    let stdout_join = thread::spawn(move || {
        // Continuously drain stdout after startup so the child can never block
        // on a full pipe buffer; retain lines for startup diagnostics.
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if let Ok(mut lines) = stdout_sink.lock() {
                        lines.push(line.trim_end_matches(['\r', '\n']).to_string());
                    }
                }
            }
        }
    });
    let stderr_sink = Arc::clone(&stderr_lines);
    let stderr_join = thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if let Ok(mut lines) = stderr_sink.lock() {
                        lines.push(line.trim_end_matches(['\r', '\n']).to_string());
                    }
                }
            }
        }
    });
    Server {
        child: Some(child),
        stdout_lines,
        stderr_lines,
        stdout_join: Some(stdout_join),
        stderr_join: Some(stderr_join),
    }
}

fn expected_snapshot_for_index(index: &Path) -> String {
    fs::read_to_string(index.join("CURRENT"))
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|snapshot| !snapshot.is_empty())
        .unwrap_or_else(|| {
            panic!(
                "test fixture index {} has no CURRENT snapshot",
                index.display()
            )
        })
}

struct StartFailure {
    message: String,
    /// Only an early child exit (e.g. a bind race before the child owned the
    /// port) is retried by `start_server`; a child that bound the port but
    /// failed the bounded stats/identity gate is reported directly instead of
    /// being killed and respawned in a loop.
    retryable: bool,
}

fn fail_start(server: &mut Server, retryable: bool, message: String) -> StartFailure {
    server.stop();
    StartFailure { message, retryable }
}

/// Bounded single startup attempt. Success requires ALL of: (1) a listening
/// marker written to this spawned child's own stdout after its bind succeeded,
/// (2) the stats endpoint on that port reporting the expected CURRENT
/// snapshot id, (3) that stats probe (connect, write, read) finishing inside
/// the same absolute `timeout` deadline, and (4) the child still alive and the
/// deadline still satisfied at the moment ownership is returned. A healthy
/// listener owned by another process (including another index with the same
/// snapshot label) is never accepted as this child.
fn try_start_server_once(
    binary: &str,
    corpus: &Path,
    index: &Path,
    port: u16,
    timeout: Duration,
) -> Result<Server, StartFailure> {
    let expected_snapshot = expected_snapshot_for_index(index);
    let mut server = spawn_server_process(binary, corpus, index, port);
    let deadline = Instant::now() + timeout;
    let mut last_probe: Option<String> = None;
    loop {
        match server.child.as_mut().expect("server child").try_wait() {
            Ok(Some(status)) => {
                let diagnostics = server.diagnostics();
                let message = format!(
                    "xref serve for expected snapshot {expected_snapshot} exited before owning port {port}: {status}; {diagnostics}"
                );
                return Err(fail_start(&mut server, true, message));
            }
            Ok(None) => {}
            Err(error) => {
                let diagnostics = server.diagnostics();
                let message =
                    format!("xref serve wait failed for port {port}: {error}; {diagnostics}");
                return Err(fail_start(&mut server, false, message));
            }
        }
        if server.has_listening_marker(port) {
            match http_get_until(port, "/api/v1/stats", deadline) {
                Ok((200, stats)) => {
                    let actual = stats["snapshot_id"].as_str().unwrap_or("");
                    if actual != expected_snapshot {
                        let diagnostics = server.diagnostics();
                        let message = format!(
                            "xref serve listening marker on port {port} but stats snapshot {actual:?} != expected {expected_snapshot}; {diagnostics}"
                        );
                        return Err(fail_start(&mut server, false, message));
                    }
                    if Instant::now() >= deadline {
                        let diagnostics = server.diagnostics();
                        let message = format!(
                            "xref serve for expected snapshot {expected_snapshot} proved port {port} only after the {timeout:?} deadline; {diagnostics}"
                        );
                        return Err(fail_start(&mut server, false, message));
                    }
                    match server.child.as_mut().expect("server child").try_wait() {
                        Ok(None) => return Ok(server),
                        Ok(Some(status)) => {
                            let diagnostics = server.diagnostics();
                            let message = format!(
                                "xref serve for expected snapshot {expected_snapshot} exited after marker on port {port}: {status}; {diagnostics}"
                            );
                            return Err(fail_start(&mut server, false, message));
                        }
                        Err(error) => {
                            let diagnostics = server.diagnostics();
                            let message = format!(
                                "xref serve wait failed after marker for port {port}: {error}; {diagnostics}"
                            );
                            return Err(fail_start(&mut server, false, message));
                        }
                    }
                }
                Ok((status, _)) => {
                    last_probe = Some(format!("stats endpoint returned HTTP {status}"));
                }
                Err(error) => {
                    last_probe = Some(error.to_string());
                }
            }
        }
        if Instant::now() >= deadline {
            let marker_seen = server.has_listening_marker(port);
            let diagnostics = server.diagnostics();
            let probe = last_probe.unwrap_or_else(|| "no stats probe completed".to_string());
            let message = format!(
                "xref serve for expected snapshot {expected_snapshot} did not prove ownership of port {port} within {timeout:?} (marker_seen={marker_seen}, last_probe={probe}); {diagnostics}"
            );
            return Err(fail_start(&mut server, false, message));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        thread::sleep(Duration::from_millis(20).min(remaining));
    }
}

fn try_start_server(
    binary: &str,
    corpus: &Path,
    index: &Path,
    port: u16,
    timeout: Duration,
) -> Result<Server, String> {
    try_start_server_once(binary, corpus, index, port, timeout).map_err(|failure| failure.message)
}

fn start_server(binary: &str, corpus: &Path, index: &Path, port: u16) -> Server {
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut last_error = String::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!("xref serve could not prove ownership of port {port} within 15s: {last_error}");
        }
        match try_start_server_once(binary, corpus, index, port, remaining) {
            Ok(server) => return server,
            Err(failure) if failure.retryable => {
                last_error = failure.message;
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    panic!(
                        "xref serve could not prove ownership of port {port} within 15s: {last_error}"
                    );
                }
                thread::sleep(Duration::from_millis(50).min(remaining));
            }
            Err(failure) => {
                panic!(
                    "xref serve failed to prove ownership of port {port}: {}",
                    failure.message
                );
            }
        }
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
            .recv_timeout(Duration::from_secs(10))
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
        // stdout must contain only JSON-RPC protocol lines and exactly one
        // response per request; any stray log line breaks this assertion.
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

fn write_file(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn copy_dir_for_test(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == ".reader-leases" {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        if entry.file_type().unwrap().is_dir() {
            copy_dir_for_test(&from, &to);
        } else {
            fs::copy(&from, &to).unwrap();
        }
    }
}

fn build_fixture(root: &Path, index: &Path) {
    write_file(root, "a.h", "int helper(void);\n");
    write_file(
        root,
        "a.c",
        "#include \"a.h\"\nint helper(void) { return 1; }\nint caller(void) { return helper() + missing_name; }\n",
    );
    write_file(
        root,
        "utf16.c",
        "/* 😀 */ int alpha(void) { return 1; }\nint beta(void) { return alpha(); }\n",
    );
    build_index(&IndexOptions::new(root, index)).unwrap();
}

fn stats_snapshot(port: u16) -> String {
    let (status, stats) = http_get(port, "/api/v1/stats").expect("GET /stats");
    assert_eq!(status, 200, "{stats}");
    stats["snapshot_id"].as_str().unwrap().to_string()
}

#[test]
fn mcp_stdio_discovery_file_xref_parity_provenance_errors_and_stdout_purity() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let index = tmp.path().join("index");
    build_fixture(&corpus, &index);
    let port = free_port();
    let mut server = start_server(env!("CARGO_BIN_EXE_xref"), &corpus, &index, port);
    let snapshot = stats_snapshot(port);

    let binary = env!("CARGO_BIN_EXE_xref");
    let mut client = McpClient::start(binary, &format!("http://127.0.0.1:{port}"));
    let init = client.request(
        "initialize",
        json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "mcp-stdio-test", "version": "1.0"}
        }),
    );
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(init["result"]["serverInfo"]["name"], "openxref");
    assert!(init["result"]["capabilities"]["tools"].is_object());
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("snapshot_id"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_relationships"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_context"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_search"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_search_ast"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_workspace"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_symbols_qualified"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_symbols_location"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_symbols_prefix"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_symbols_substring"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_files_basename"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_symbol_details"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_relationship_neighborhood"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_mount_file_diff"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_mount_file_blame"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_mount_file_history"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_file_find"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_file_blame"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_file_history"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_file_diff"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_directory_history"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_file_history_pages"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_directory_history_pages"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_include"));
    client.notify("notifications/initialized", json!({}));
    assert_eq!(client.request("ping", json!({}))["result"], json!({}));

    let listed = client.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(
        tools.len(),
        29,
        "only the twenty-nine read-only tools are exposed"
    );
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"openxref_workspace"));
    assert!(names.contains(&"openxref_file"));
    assert!(names.contains(&"openxref_xref"));
    assert!(names.contains(&"openxref_refs"));
    assert!(names.contains(&"openxref_relationships"));
    assert!(names.contains(&"openxref_context"));
    assert!(names.contains(&"openxref_search"));
    assert!(names.contains(&"openxref_search_ast"));
    assert!(names.contains(&"openxref_symbols_qualified"));
    assert!(names.contains(&"openxref_symbols_location"));
    assert!(names.contains(&"openxref_symbols_prefix"));
    assert!(names.contains(&"openxref_symbols_substring"));
    assert!(names.contains(&"openxref_files_basename"));
    assert!(names.contains(&"openxref_symbol_details"));
    assert!(names.contains(&"openxref_relationship_neighborhood"));
    assert!(names.contains(&"openxref_mount_file_diff"));
    assert!(names.contains(&"openxref_mount_file_blame"));
    assert!(names.contains(&"openxref_mount_file_history"));
    assert!(names.contains(&"openxref_file_find"));
    assert!(names.contains(&"openxref_file_blame"));
    assert!(names.contains(&"openxref_file_history"));
    assert!(names.contains(&"openxref_file_diff"));
    assert!(names.contains(&"openxref_directory_history"));
    assert!(names.contains(&"openxref_file_history_pages"));
    assert!(names.contains(&"openxref_directory_history_pages"));
    assert!(names.contains(&"openxref_include"));
    assert!(!names
        .iter()
        .any(|name| *name == "search" || *name == "graph"));
    let mut non_idempotent = 0usize;
    for tool in tools {
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert_eq!(tool["annotations"]["destructiveHint"], false);
        assert_eq!(tool["annotations"]["openWorldHint"], false);
        let expected_idempotent = !matches!(
            tool["name"].as_str(),
            Some("openxref_file_history_pages" | "openxref_directory_history_pages")
        );
        assert_eq!(tool["annotations"]["idempotentHint"], expected_idempotent);
        if !expected_idempotent {
            non_idempotent += 1;
        }
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        if tool["name"] == "openxref_workspace" {
            assert_eq!(tool["inputSchema"]["required"], json!(["mode"]));
        } else if matches!(
            tool["name"].as_str(),
            Some("openxref_file_diff" | "openxref_mount_file_diff")
        ) {
            assert_eq!(
                tool["inputSchema"]["required"],
                json!(["old_snapshot_id", "new_snapshot_id", "path"])
            );
            assert!(tool["inputSchema"]["properties"]
                .as_object()
                .unwrap()
                .get("snapshot_id")
                .is_none());
        } else if matches!(
            tool["name"].as_str(),
            Some("openxref_file_history_pages" | "openxref_directory_history_pages")
        ) {
            let branches = tool["inputSchema"]["oneOf"].as_array().unwrap();
            assert_eq!(branches.len(), 2);
            assert!(branches
                .iter()
                .all(|branch| branch["additionalProperties"] == json!(false)));
            assert!(branches
                .iter()
                .any(|branch| branch["required"] == json!(["snapshot_id", "path"])));
            assert!(branches
                .iter()
                .any(|branch| branch["required"] == json!(["page_token"])));
        } else {
            assert!(tool["inputSchema"]["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|value| value == "snapshot_id"));
        }
    }
    assert_eq!(
        non_idempotent, 2,
        "only the two single-use pagination tools are non-idempotent"
    );

    // File window: requested range is preserved and truncated/complete is
    // conservative; response is field-equal to direct HTTP v1 JSON.
    let file_args = json!({
        "snapshot_id": snapshot,
        "path": "a.c",
        "start_line": 0,
        "end_line": 1
    });
    let file_result = client.call_tool("openxref_file", file_args.clone());
    assert_eq!(file_result["result"]["isError"], false);
    let structured = &file_result["result"]["structuredContent"];
    let direct_path =
        format!("/api/v1/file?path=a.c&start_line=0&end_line=1&snapshot_id={snapshot}");
    let (direct_status, direct_file) = http_get(port, &direct_path).unwrap();
    assert_eq!(direct_status, 200);
    assert_eq!(structured["response"], direct_file);
    assert_eq!(structured["snapshot_id"], snapshot);
    assert_eq!(structured["provenance"]["endpoint"], "/api/v1/file");
    assert_eq!(structured["provenance"]["snapshot_id"], snapshot);
    assert_eq!(
        structured["requested"],
        json!({"path": "a.c", "start_line": 0, "end_line": 1})
    );
    assert_eq!(structured["limits"]["truncated"], true);
    assert_eq!(structured["limits"]["complete"], false);
    assert_eq!(structured["limits"]["returned_end_line"], 1);
    assert!(structured["limits"]["total_lines"].as_u64().unwrap() > 1);
    assert_eq!(file_result["result"]["content"][0]["type"], "text");
    assert_eq!(
        serde_json::from_str::<Value>(
            file_result["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
        )
        .unwrap(),
        *structured
    );

    // Complete window: response bounds reach total_lines and are marked
    // complete; omitted start_line is reported as null in requested.
    let complete_args = json!({
        "snapshot_id": snapshot,
        "path": "a.c",
        "end_line": 10
    });
    let complete_result = client.call_tool("openxref_file", complete_args);
    let complete_structured = &complete_result["result"]["structuredContent"];
    let (status, direct_complete) = http_get(
        port,
        &format!("/api/v1/file?path=a.c&end_line=10&snapshot_id={snapshot}"),
    )
    .unwrap();
    assert_eq!(status, 200);
    assert_eq!(complete_structured["response"], direct_complete);
    assert_eq!(complete_structured["requested"]["start_line"], Value::Null);
    assert_eq!(complete_structured["requested"]["end_line"], 10);
    assert_eq!(complete_structured["limits"]["truncated"], false);
    assert_eq!(complete_structured["limits"]["complete"], true);

    // UTF-16 point xref: use a 0-based UTF-16 character after the emoji.
    let utf16_line = "/* 😀 */ int alpha(void) { return 1; }";
    let alpha_byte = utf16_line.find("alpha").unwrap();
    let alpha_char = utf16_line[..alpha_byte].encode_utf16().count();
    assert_eq!(alpha_char, 13, "emoji counts as two UTF-16 units");
    let xref_args = json!({
        "snapshot_id": snapshot,
        "path": "utf16.c",
        "line": 0,
        "character": alpha_char
    });
    let xref_result = client.call_tool("openxref_xref", xref_args);
    assert_eq!(xref_result["result"]["isError"], false);
    let xref_structured = &xref_result["result"]["structuredContent"];
    let (status, direct_xref) = http_get(
        port,
        &format!("/api/v1/xref?path=utf16.c&line=0&character={alpha_char}&snapshot_id={snapshot}"),
    )
    .unwrap();
    assert_eq!(status, 200);
    assert_eq!(xref_structured["response"], direct_xref);
    assert_eq!(xref_structured["snapshot_id"], snapshot);
    assert_eq!(xref_structured["provenance"]["endpoint"], "/api/v1/xref");
    assert_eq!(
        xref_structured["requested"],
        json!({
            "path": "utf16.c",
            "line": 0,
            "character": alpha_char,
            "origin": null
        })
    );
    assert_eq!(xref_structured["limits"]["truncated"], false);
    assert_eq!(xref_structured["limits"]["complete"], true);
    assert_eq!(xref_structured["response"]["status"], "resolved");
    assert!(!xref_structured["response"]["targets"]
        .as_array()
        .unwrap()
        .is_empty());

    // No-hit point (trailing empty line) still returns a complete v1 response
    // with no fabricated targets, field-equal to direct HTTP.
    let no_hit_args = json!({
        "snapshot_id": snapshot,
        "path": "a.c",
        "line": 3,
        "character": 0
    });
    let no_hit_result = client.call_tool("openxref_xref", no_hit_args);
    let no_hit_structured = &no_hit_result["result"]["structuredContent"];
    let (status, direct_no_hit) = http_get(
        port,
        &format!("/api/v1/xref?path=a.c&line=3&character=0&snapshot_id={snapshot}"),
    )
    .unwrap();
    assert_eq!(status, 200);
    assert_eq!(no_hit_structured["response"], direct_no_hit);
    assert_ne!(no_hit_structured["response"]["status"], "resolved");
    assert_eq!(no_hit_structured["limits"]["truncated"], false);
    assert_eq!(no_hit_structured["limits"]["complete"], true);

    // Missing pin is rejected locally with a typed v1 error envelope.
    let missing_pin = client.call_tool("openxref_file", json!({"path": "a.c"}));
    assert_eq!(missing_pin["result"]["isError"], true);
    assert_eq!(
        missing_pin["result"]["structuredContent"]["code"],
        "bad_request"
    );
    assert_eq!(
        missing_pin["result"]["structuredContent"]["retryable"],
        false
    );
    assert!(missing_pin["result"]["structuredContent"]["error"]
        .as_str()
        .unwrap()
        .contains("snapshot_id"));
    assert_eq!(missing_pin["result"]["_meta"]["http_status"], 400);

    // Backend 404 error envelope is preserved byte-for-JSON with direct HTTP.
    let missing_file = client.call_tool(
        "openxref_file",
        json!({"snapshot_id": snapshot, "path": "missing.c"}),
    );
    assert_eq!(missing_file["result"]["isError"], true);
    let (status, direct_missing) = http_get(
        port,
        &format!("/api/v1/file?path=missing.c&snapshot_id={snapshot}"),
    )
    .unwrap();
    assert_eq!(status, 404);
    assert_eq!(missing_file["result"]["structuredContent"], direct_missing);
    assert_eq!(missing_file["result"]["_meta"]["http_status"], 404);

    // Unknown argument, unknown tool, unsupported method and malformed JSON
    // all remain protocol-clean and typed.
    let invalid_args = client.call_tool(
        "openxref_file",
        json!({"snapshot_id": snapshot, "path": "a.c", "extra": true}),
    );
    assert_eq!(invalid_args["result"]["isError"], true);
    assert_eq!(
        invalid_args["result"]["structuredContent"]["code"],
        "bad_request"
    );
    let unknown_tool = client.request(
        "tools/call",
        json!({"name": "openxref_unknown_tool", "arguments": {}}),
    );
    assert_eq!(unknown_tool["error"]["code"], -32602);
    assert!(unknown_tool.get("result").is_none());
    let unsupported_method = client.request("resources/list", json!({}));
    assert_eq!(unsupported_method["error"]["code"], -32601);

    client.send_raw_expect_response("{not-json");
    let parse_error_line = client.read_line();
    let parse_error: Value = serde_json::from_str(&parse_error_line).unwrap();
    assert_eq!(parse_error["jsonrpc"], "2.0");
    assert_eq!(parse_error["error"]["code"], -32700);
    assert!(parse_error["id"].is_null());

    // Closing stdin finishes the adapter; finish() asserts every stdout line
    // is a protocol response and no log line leaked into stdout.
    let (stdout_lines, _stderr) = client.finish();
    assert!(stdout_lines.len() >= 10);

    server.stop();
}

#[test]
fn mcp_stdio_stale_pin_after_backend_generation_change_is_typed_snapshot_mismatch() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let index = tmp.path().join("index");
    build_fixture(&corpus, &index);
    let port = free_port();
    let binary = env!("CARGO_BIN_EXE_xref");
    let mut server = start_server(binary, &corpus, &index, port);
    let old_snapshot = stats_snapshot(port);

    let mut client = McpClient::start(binary, &format!("http://127.0.0.1:{port}"));
    client.request(
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "stale-pin-test", "version": "1.0"}
        }),
    );
    client.notify("notifications/initialized", json!({}));
    let initial = client.call_tool(
        "openxref_file",
        json!({"snapshot_id": old_snapshot, "path": "a.c"}),
    );
    assert_eq!(initial["result"]["isError"], false);

    // Publish a new generation while the MCP session is alive; restart the
    // backend on the same operator-configured loopback URL.
    write_file(
        &corpus,
        "a.c",
        "#include \"a.h\"\nint helper(void) { return 2; }\nint caller(void) { return helper(); }\n",
    );
    let report = build_index(&IndexOptions::new(&corpus, &index)).unwrap();
    let new_snapshot = report.generation;
    assert_ne!(new_snapshot, old_snapshot);
    server.stop();
    let mut server = start_server(binary, &corpus, &index, port);
    assert_eq!(stats_snapshot(port), new_snapshot);

    let stale_file = client.call_tool(
        "openxref_file",
        json!({"snapshot_id": old_snapshot, "path": "a.c"}),
    );
    assert_eq!(stale_file["result"]["isError"], true);
    assert_eq!(
        stale_file["result"]["structuredContent"]["code"],
        "snapshot_mismatch"
    );
    let (stale_status, direct_stale_file) = http_get(
        port,
        &format!("/api/v1/file?path=a.c&snapshot_id={old_snapshot}"),
    )
    .unwrap();
    assert_eq!(stale_status, 409);
    assert_eq!(stale_file["result"]["structuredContent"], direct_stale_file);
    assert_eq!(stale_file["result"]["_meta"]["http_status"], 409);
    assert!(stale_file["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));
    assert!(stale_file["result"]["structuredContent"]
        .get("response")
        .is_none());

    let stale_xref = client.call_tool(
        "openxref_xref",
        json!({"snapshot_id": old_snapshot, "path": "a.c", "line": 1, "character": 4}),
    );
    assert_eq!(stale_xref["result"]["isError"], true);
    assert_eq!(
        stale_xref["result"]["structuredContent"]["code"],
        "snapshot_mismatch"
    );
    let (stale_status, direct_stale_xref) = http_get(
        port,
        &format!("/api/v1/xref?path=a.c&line=1&character=4&snapshot_id={old_snapshot}"),
    )
    .unwrap();
    assert_eq!(stale_status, 409);
    assert_eq!(stale_xref["result"]["structuredContent"], direct_stale_xref);
    assert_eq!(stale_xref["result"]["_meta"]["http_status"], 409);
    assert!(stale_xref["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));

    // Re-pinning to the newly loaded generation works without silently
    // switching; the response carries the explicitly requested generation.
    let fresh = client.call_tool(
        "openxref_file",
        json!({"snapshot_id": new_snapshot, "path": "a.c"}),
    );
    assert_eq!(fresh["result"]["isError"], false);
    assert_eq!(
        fresh["result"]["structuredContent"]["snapshot_id"],
        new_snapshot
    );
    assert_eq!(
        fresh["result"]["structuredContent"]["response"]["snapshot_id"],
        new_snapshot
    );

    let (stdout_lines, _stderr) = client.finish();
    assert_eq!(stdout_lines.len(), 5);
    server.stop();
}

fn find_symbol_id(port: u16, name: &str, path: &str) -> i64 {
    let (status, body) = http_get(
        port,
        &format!("/api/v1/symbols?name={name}&role=definition&limit=100"),
    )
    .unwrap();
    assert_eq!(status, 200, "{body}");
    body["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .find(|symbol| symbol["name"] == name && symbol["path"] == path)
        .unwrap_or_else(|| panic!("symbol {name} at {path} not found: {body}"))["symbol_id"]
        .as_i64()
        .unwrap()
}

#[test]
fn mcp_stdio_refs_pages_errors_cursor_ownership_and_generation_parity() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let index = tmp.path().join("index");
    write_file(
        &corpus,
        "refs.c",
        "int leaf(void) { return 0; }\n\
         int leaf2(void) { return 0; }\n\
         int use1(void) { return leaf(); }\n\
         int use2(void) { return leaf(); }\n\
         int use3(void) { return leaf2(); }\n",
    );
    build_index(&IndexOptions::new(&corpus, &index)).unwrap();
    let port = free_port();
    let binary = env!("CARGO_BIN_EXE_xref");
    let mut server = start_server(binary, &corpus, &index, port);
    let snapshot = stats_snapshot(port);
    let leaf_id = find_symbol_id(port, "leaf", "refs.c");
    let leaf2_id = find_symbol_id(port, "leaf2", "refs.c");

    let mut client = McpClient::start(binary, &format!("http://127.0.0.1:{port}"));
    client.request(
        "initialize",
        json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "mcp-refs-test", "version": "1.0"}
        }),
    );
    client.notify("notifications/initialized", json!({}));
    let listed = client.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 29);
    let refs_tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_refs")
        .expect("openxref_refs tool definition");
    assert_eq!(
        refs_tool["inputSchema"]["required"],
        json!(["snapshot_id", "symbol_id"])
    );
    assert_eq!(refs_tool["inputSchema"]["additionalProperties"], false);
    assert_eq!(refs_tool["annotations"]["readOnlyHint"], true);
    assert_eq!(refs_tool["annotations"]["destructiveHint"], false);

    // Page 1: one reference, continuation cursor returned, exact HTTP parity.
    let page1 = client.call_tool(
        "openxref_refs",
        json!({"snapshot_id": snapshot, "symbol_id": leaf_id, "limit": 1}),
    );
    assert_eq!(page1["result"]["isError"], false, "{page1}");
    let s1 = &page1["result"]["structuredContent"];
    let (status, direct1) = http_get(
        port,
        &format!("/api/v1/refs?symbol_id={leaf_id}&limit=1&snapshot_id={snapshot}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{direct1}");
    assert_eq!(s1["response"], direct1);
    assert_eq!(s1["snapshot_id"], snapshot);
    assert_eq!(s1["provenance"]["endpoint"], "/api/v1/refs");
    assert_eq!(s1["provenance"]["snapshot_id"], snapshot);
    assert_eq!(
        s1["requested"],
        json!({
            "symbol_id": leaf_id,
            "limit": 1,
            "offset": null,
            "cursor": null,
            "origin": null
        })
    );
    assert_eq!(s1["limits"]["complete"], false);
    assert_eq!(s1["limits"]["truncated"], true);
    assert_eq!(s1["limits"]["returned_references"], 1);
    assert_eq!(s1["limits"]["next_cursor"], direct1["next_cursor"]);
    assert_eq!(s1["limits"]["next_offset"], direct1["next_offset"]);
    assert_eq!(
        s1["limits"]["evidence_complete"],
        direct1["evidence_complete"]
    );
    assert_eq!(
        s1["limits"]["evidence_budget_reached"],
        direct1["evidence_budget_reached"]
    );
    assert_eq!(s1["limits"]["partial_reason"], direct1["partial_reason"]);
    let cursor1 = s1["limits"]["next_cursor"]
        .as_str()
        .expect("page 1 next_cursor")
        .to_string();
    assert_eq!(
        s1["response"]["references"].as_array().unwrap().len(),
        1,
        "one stdio call maps to one bounded page, never aggregates"
    );

    // Page 2: use the returned cursor; compare against the same pinned HTTP
    // query and ensure the two pages are distinct.
    let page2 = client.call_tool(
        "openxref_refs",
        json!({
            "snapshot_id": snapshot,
            "symbol_id": leaf_id,
            "limit": 1,
            "cursor": cursor1
        }),
    );
    assert_eq!(page2["result"]["isError"], false, "{page2}");
    let s2 = &page2["result"]["structuredContent"];
    let (status, direct2) = http_get(
        port,
        &format!(
            "/api/v1/refs?symbol_id={leaf_id}&limit=1&cursor={cursor1}&snapshot_id={snapshot}"
        ),
    )
    .unwrap();
    assert_eq!(status, 200, "{direct2}");
    assert_eq!(s2["response"], direct2);
    assert_eq!(s2["requested"]["cursor"], cursor1);
    assert_eq!(s2["limits"]["returned_references"], 1);
    assert_eq!(s2["limits"]["complete"], direct2["complete"]);
    assert_eq!(
        s2["limits"]["truncated"],
        !direct2["complete"].as_bool().unwrap()
    );
    assert_ne!(
        s1["response"]["references"][0], s2["response"]["references"][0],
        "cursor continuation must advance to a distinct reference"
    );

    // Cursor ownership: a cursor from leaf must not be accepted for leaf2;
    // preserve the backend's exact typed 400 error and no `response`.
    let wrong_symbol = client.call_tool(
        "openxref_refs",
        json!({
            "snapshot_id": snapshot,
            "symbol_id": leaf2_id,
            "limit": 1,
            "cursor": cursor1
        }),
    );
    assert_eq!(wrong_symbol["result"]["isError"], true);
    let (status, direct_wrong_symbol) = http_get(
        port,
        &format!(
            "/api/v1/refs?symbol_id={leaf2_id}&limit=1&cursor={cursor1}&snapshot_id={snapshot}"
        ),
    )
    .unwrap();
    assert_eq!(status, 400, "{direct_wrong_symbol}");
    assert_eq!(
        wrong_symbol["result"]["structuredContent"],
        direct_wrong_symbol
    );
    assert_eq!(wrong_symbol["result"]["_meta"]["http_status"], 400);
    assert!(wrong_symbol["result"]["structuredContent"]
        .get("response")
        .is_none());

    // Cursor origin ownership: a cursor created with origin=l1 must be
    // rejected when reused on the unfiltered query.
    let origin_page = client.call_tool(
        "openxref_refs",
        json!({
            "snapshot_id": snapshot,
            "symbol_id": leaf_id,
            "limit": 1,
            "origin": "l1"
        }),
    );
    assert_eq!(origin_page["result"]["isError"], false, "{origin_page}");
    let origin_cursor = origin_page["result"]["structuredContent"]["limits"]["next_cursor"]
        .as_str()
        .expect("origin cursor")
        .to_string();
    let wrong_origin = client.call_tool(
        "openxref_refs",
        json!({
            "snapshot_id": snapshot,
            "symbol_id": leaf_id,
            "limit": 1,
            "cursor": origin_cursor
        }),
    );
    assert_eq!(wrong_origin["result"]["isError"], true);
    let (status, direct_wrong_origin) = http_get(
        port,
        &format!(
            "/api/v1/refs?symbol_id={leaf_id}&limit=1&cursor={origin_cursor}&snapshot_id={snapshot}"
        ),
    )
    .unwrap();
    assert_eq!(status, 400, "{direct_wrong_origin}");
    assert_eq!(
        wrong_origin["result"]["structuredContent"],
        direct_wrong_origin
    );
    assert_eq!(wrong_origin["result"]["_meta"]["http_status"], 400);

    // Missing/empty pin and unknown fields are local typed bad_request errors.
    let missing_pin = client.call_tool("openxref_refs", json!({"symbol_id": leaf_id}));
    assert_eq!(missing_pin["result"]["isError"], true);
    assert_eq!(
        missing_pin["result"]["structuredContent"]["code"],
        "bad_request"
    );
    assert_eq!(missing_pin["result"]["_meta"]["http_status"], 400);
    assert!(missing_pin["result"]["structuredContent"]["error"]
        .as_str()
        .unwrap()
        .contains("snapshot_id"));
    let empty_pin = client.call_tool(
        "openxref_refs",
        json!({"snapshot_id": " ", "symbol_id": leaf_id}),
    );
    assert_eq!(empty_pin["result"]["isError"], true);
    assert_eq!(
        empty_pin["result"]["structuredContent"]["code"],
        "bad_request"
    );
    let unknown_arg = client.call_tool(
        "openxref_refs",
        json!({"snapshot_id": snapshot, "symbol_id": leaf_id, "extra": true}),
    );
    assert_eq!(unknown_arg["result"]["isError"], true);
    assert_eq!(
        unknown_arg["result"]["structuredContent"]["code"],
        "bad_request"
    );

    // Wrong generation: rebuild and restart on the new generation; old pin
    // stays a typed 409 snapshot_mismatch with re-pin hint and no auto-switch.
    write_file(
        &corpus,
        "refs.c",
        "int leaf(void) { return 0; }\n\
         int leaf2(void) { return 0; }\n\
         int use1(void) { return leaf(); }\n\
         int use2(void) { return leaf(); }\n\
         int use3(void) { return leaf2(); }\n// changed\n",
    );
    let report = build_index(&IndexOptions::new(&corpus, &index)).unwrap();
    let new_snapshot = report.generation;
    assert_ne!(new_snapshot, snapshot);
    server.stop();
    let mut server = start_server(binary, &corpus, &index, port);
    assert_eq!(stats_snapshot(port), new_snapshot);
    let stale = client.call_tool(
        "openxref_refs",
        json!({"snapshot_id": snapshot, "symbol_id": leaf_id, "limit": 1}),
    );
    assert_eq!(stale["result"]["isError"], true);
    let (status, direct_stale) = http_get(
        port,
        &format!("/api/v1/refs?symbol_id={leaf_id}&limit=1&snapshot_id={snapshot}"),
    )
    .unwrap();
    assert_eq!(status, 409, "{direct_stale}");
    assert_eq!(stale["result"]["structuredContent"], direct_stale);
    assert_eq!(
        stale["result"]["structuredContent"]["code"],
        "snapshot_mismatch"
    );
    assert_eq!(stale["result"]["_meta"]["http_status"], 409);
    assert!(stale["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));
    assert!(stale["result"]["structuredContent"]
        .get("response")
        .is_none());
    let fresh_leaf_id = find_symbol_id(port, "leaf", "refs.c");
    let fresh = client.call_tool(
        "openxref_refs",
        json!({"snapshot_id": new_snapshot, "symbol_id": fresh_leaf_id, "limit": 1}),
    );
    assert_eq!(fresh["result"]["isError"], false, "{fresh}");
    let (status, direct_fresh) = http_get(
        port,
        &format!("/api/v1/refs?symbol_id={fresh_leaf_id}&limit=1&snapshot_id={new_snapshot}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{direct_fresh}");
    assert_eq!(
        fresh["result"]["structuredContent"]["response"],
        direct_fresh
    );
    assert_eq!(
        fresh["result"]["structuredContent"]["snapshot_id"],
        new_snapshot
    );

    let (stdout_lines, _stderr) = client.finish();
    assert!(stdout_lines.len() >= 12);
    server.stop();
}

#[test]
fn mcp_stdio_refs_budget_partial_preserves_flags_and_http_parity() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let index = tmp.path().join("index");
    write_file(
        &corpus,
        "refs.c",
        "int leaf(void) { return 0; }\nint use1(void) { return leaf(); }\n",
    );
    build_index(&IndexOptions::new(&corpus, &index)).unwrap();
    let generation = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let db_path = index
        .join("generations")
        .join(&generation)
        .join("index.sqlite");
    let (file_id, symbol_id) = {
        let store = xref_index::Store::open_rw(&db_path).unwrap();
        let file_id: i64 = store
            .conn()
            .query_row("SELECT id FROM files WHERE path='refs.c'", [], |r| r.get(0))
            .unwrap();
        let symbol_id: i64 = store
            .conn()
            .query_row(
                "SELECT id FROM symbols WHERE scheme='l1' AND name='leaf' \
                 AND kind='function' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        // Add extra evidence endpoints and enough repeated call occurrences
        // to exceed REFS_PAGE_EVIDENCE_BUDGET (4096 tuples) on a single page.
        store
            .conn()
            .execute_batch(&format!(
                "WITH RECURSIVE n(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM n WHERE x<7)
                 INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence)
                 SELECT 'scip','ev-'||x,'ev-'||x,'c','ev-'||x,'function','ctx','heuristic'
                 FROM n;
                 WITH RECURSIVE n(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM n WHERE x<499)
                 INSERT INTO refs(file_id,start_byte,end_byte,line,col,end_line,end_col,
                                  name,kind,resolution_status,origin)
                 SELECT {file_id}, 10000+x*10, 10004+x*10, 100+x, 1, 100+x, 5,
                        'leaf', 'call', 'resolved', 'l1' FROM n;
                 INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT r.id, {symbol_id}, 0, 'l1', 'heuristic'
                 FROM refs r WHERE r.name='leaf' AND r.start_byte>=10000;
                 INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
                 SELECT rid, sid, 1, 'l1', 'heuristic'
                 FROM (
                   SELECT r.id AS rid, s.id AS sid,
                          ROW_NUMBER() OVER (PARTITION BY r.id ORDER BY s.id) AS rn
                   FROM refs r JOIN symbols s ON s.key LIKE 'ev-%'
                   WHERE r.name='leaf' AND r.start_byte>=10000
                 ) WHERE rn <= 8;
                 UPDATE meta SET value='0'
                 WHERE key IN ('ref_occurrence_keys','ref_origin_occurrence_keys');
                 PRAGMA wal_checkpoint(TRUNCATE);"
            ))
            .unwrap();
        (file_id, symbol_id)
    };
    assert!(file_id > 0 && symbol_id > 0);

    let port = free_port();
    let binary = env!("CARGO_BIN_EXE_xref");
    let mut server = start_server(binary, &corpus, &index, port);
    let snapshot = stats_snapshot(port);
    let (status, direct) = http_get(
        port,
        &format!("/api/v1/refs?symbol_id={symbol_id}&limit=1000&snapshot_id={snapshot}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{direct}");
    assert_eq!(direct["complete"], false, "{direct}");
    assert_eq!(direct["evidence_budget_reached"], true, "{direct}");
    assert!(
        direct["next_cursor"].is_string(),
        "partial page must carry a cursor: {direct}"
    );
    assert!(
        direct["partial_reason"].is_string(),
        "partial page must carry a reason: {direct}"
    );
    assert!(!direct["references"].as_array().unwrap().is_empty());

    let mut client = McpClient::start(binary, &format!("http://127.0.0.1:{port}"));
    client.request(
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "mcp-refs-budget-test", "version": "1.0"}
        }),
    );
    client.notify("notifications/initialized", json!({}));
    let result = client.call_tool(
        "openxref_refs",
        json!({"snapshot_id": snapshot, "symbol_id": symbol_id, "limit": 1000}),
    );
    assert_eq!(result["result"]["isError"], false, "{result}");
    let structured = &result["result"]["structuredContent"];
    assert_eq!(structured["response"], direct);
    assert_eq!(structured["limits"]["complete"], direct["complete"]);
    assert_eq!(structured["limits"]["truncated"], true);
    assert_eq!(
        structured["limits"]["evidence_budget_reached"],
        direct["evidence_budget_reached"]
    );
    assert_eq!(
        structured["limits"]["evidence_complete"],
        direct["evidence_complete"]
    );
    assert_eq!(structured["limits"]["next_cursor"], direct["next_cursor"]);
    assert_eq!(
        structured["limits"]["partial_reason"],
        direct["partial_reason"]
    );
    assert_eq!(structured["requested"]["limit"], 1000);
    assert_eq!(
        structured["limits"]["returned_references"],
        direct["references"].as_array().unwrap().len()
    );
    let (stdout_lines, _stderr) = client.finish();
    assert_eq!(stdout_lines.len(), 2);
    server.stop();
}

#[test]
fn mcp_cli_rejects_non_loopback_or_path_backend_urls() {
    for bad in [
        "http://example.com:7890",
        "https://127.0.0.1:7890",
        "http://127.0.0.1:7890/api",
        "http://192.0.2.1:7890",
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_xref"))
            .args(["mcp", "--backend", bad])
            .stdin(Stdio::null())
            .output()
            .expect("run xref mcp");
        assert!(
            !output.status.success(),
            "backend {bad} should be rejected at startup"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("loopback") || stderr.contains("path"),
            "unexpected stderr for {bad}: {stderr}"
        );
        assert!(
            output.stdout.is_empty(),
            "invalid backend must not write to stdout: {:?}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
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

fn init_relationship_git(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(
        root,
        &["config", "user.email", "mcp-relationships@example.test"],
    );
    git(root, &["config", "user.name", "MCP Relationships Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn import_relationship_scip(root: &Path, scip_dir: &Path, idx: &Path, origin: &str) {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{
        Document, Index, Metadata, Occurrence, PositionEncoding, Relationship, SymbolInformation,
    };

    let doc = Document {
        relative_path: "demo.c".into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![Occurrence {
            range: vec![0, 0, 0, 7],
            symbol: "cxx . demo/ Source#".into(),
            symbol_roles: 1,
            ..Default::default()
        }],
        symbols: vec![SymbolInformation {
            symbol: "cxx . demo/ Source#".into(),
            relationships: vec![
                Relationship {
                    symbol: "cxx . demo/ Target#".into(),
                    is_reference: true,
                    ..Default::default()
                },
                Relationship {
                    symbol: "cxx . demo/ Other#".into(),
                    is_type_definition: true,
                    ..Default::default()
                },
                Relationship {
                    symbol: "local 0".into(),
                    is_type_definition: true,
                    ..Default::default()
                },
                Relationship {
                    symbol: "cxx . external/ Missing#".into(),
                    is_reference: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    fs::create_dir_all(scip_dir).unwrap();
    let scip_path = scip_dir.join(format!("relationships-{origin}.scip"));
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

fn relationship_ids(root: &Path, idx: &Path) -> (String, i64, i64, i64, i64) {
    let searcher = xref_index::search::Searcher::open(root, idx).unwrap();
    let snapshot = searcher.snapshot_id().to_string();
    let rows_a = searcher.store().scip_relationships(Some("A")).unwrap();
    let rows_b = searcher.store().scip_relationships(Some("B")).unwrap();
    let row_a = rows_a
        .iter()
        .find(|row| row.target_symbol == "local 0")
        .expect("origin A local edge");
    let row_b = rows_b
        .iter()
        .find(|row| row.target_symbol == "local 0")
        .expect("origin B local edge");
    let target_id = rows_a
        .iter()
        .find(|row| row.target_symbol == "cxx . demo/ Target#")
        .expect("target edge")
        .target_symbol_id;
    assert_eq!(row_a.source_symbol_id, row_b.source_symbol_id);
    assert_ne!(row_a.target_symbol_id, row_b.target_symbol_id);
    (
        snapshot,
        row_a.source_symbol_id,
        target_id,
        row_a.target_symbol_id,
        row_b.target_symbol_id,
    )
}

const CONTEXT_NB_GRAPH: &str = "int root_sym(void) { return 0; }\nint m1(void) { return 1; }\nint m2(void) { return 2; }\nint target_sym(void) { return 3; }\n";
const CONTEXT_NB_ROOT: &str = "cxx . src/graph.c/ root_sym#";
const CONTEXT_NB_M1: &str = "local 0";
const CONTEXT_NB_M2: &str = "local 1";
const CONTEXT_NB_TARGET: &str = "local 2";
const CONTEXT_NB_EXTERNAL: &str = "cxx . external/ 中文 + %2B#";

fn import_context_neighborhood_scip(root: &Path, scip_dir: &Path, idx: &Path, origin: &str) {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{
        Document, Index, Metadata, Occurrence, PositionEncoding, Relationship, SymbolInformation,
    };
    let rel = |symbol: &str,
               is_reference: bool,
               is_implementation: bool,
               is_type_definition: bool|
     -> Relationship {
        Relationship {
            symbol: symbol.into(),
            is_reference,
            is_implementation,
            is_type_definition,
            ..Default::default()
        }
    };
    let (root_rels, m1_rels, m2_rels, target_rels) = if origin == "A" {
        (
            vec![
                rel(CONTEXT_NB_M1, true, false, false),
                rel(CONTEXT_NB_M1, false, true, false),
                rel(CONTEXT_NB_M2, true, false, false),
                rel(CONTEXT_NB_EXTERNAL, true, false, false),
            ],
            vec![
                rel(CONTEXT_NB_TARGET, true, false, false),
                rel(CONTEXT_NB_TARGET, false, false, true),
                rel(CONTEXT_NB_M1, true, false, false),
            ],
            vec![rel(CONTEXT_NB_TARGET, true, false, false)],
            vec![rel(CONTEXT_NB_M1, true, false, false)],
        )
    } else {
        (
            vec![
                rel(CONTEXT_NB_M1, true, false, false),
                rel(CONTEXT_NB_M2, true, false, false),
                rel(CONTEXT_NB_TARGET, false, false, true),
            ],
            vec![rel(CONTEXT_NB_TARGET, false, true, false)],
            vec![rel(CONTEXT_NB_TARGET, true, false, false)],
            vec![rel(CONTEXT_NB_M2, true, false, false)],
        )
    };
    let symbols = vec![
        SymbolInformation {
            symbol: CONTEXT_NB_ROOT.into(),
            relationships: root_rels,
            ..Default::default()
        },
        SymbolInformation {
            symbol: CONTEXT_NB_M1.into(),
            relationships: m1_rels,
            ..Default::default()
        },
        SymbolInformation {
            symbol: CONTEXT_NB_M2.into(),
            relationships: m2_rels,
            ..Default::default()
        },
        SymbolInformation {
            symbol: CONTEXT_NB_TARGET.into(),
            relationships: target_rels,
            ..Default::default()
        },
    ];
    let occurrences = vec![
        Occurrence {
            range: vec![0, 4, 0, 12],
            symbol: CONTEXT_NB_ROOT.into(),
            symbol_roles: 1,
            ..Default::default()
        },
        Occurrence {
            range: vec![1, 4, 1, 6],
            symbol: CONTEXT_NB_M1.into(),
            symbol_roles: 1,
            ..Default::default()
        },
        Occurrence {
            range: vec![2, 4, 2, 6],
            symbol: CONTEXT_NB_M2.into(),
            symbol_roles: 1,
            ..Default::default()
        },
        Occurrence {
            range: vec![3, 4, 3, 14],
            symbol: CONTEXT_NB_TARGET.into(),
            symbol_roles: 1,
            ..Default::default()
        },
    ];
    let doc = Document {
        relative_path: "src/graph.c".into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences,
        symbols,
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    fs::create_dir_all(scip_dir).unwrap();
    let scip_path = scip_dir.join(format!("context-nb-{origin}.scip"));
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

fn context_neighborhood_ids(root: &Path, idx: &Path) -> (String, i64, i64, i64, i64) {
    let searcher = xref_index::search::Searcher::open(root, idx).unwrap();
    let snapshot = searcher.snapshot_id().to_string();
    let rows_a = searcher.store().scip_relationships(Some("A")).unwrap();
    let rows_b = searcher.store().scip_relationships(Some("B")).unwrap();
    let root_a = rows_a
        .iter()
        .find(|row| row.source_symbol == CONTEXT_NB_ROOT)
        .expect("origin A root row")
        .source_symbol_id;
    let root_b = rows_b
        .iter()
        .find(|row| row.source_symbol == CONTEXT_NB_ROOT)
        .expect("origin B root row")
        .source_symbol_id;
    let m1_a = rows_a
        .iter()
        .find(|row| row.source_symbol == CONTEXT_NB_ROOT && row.target_symbol == CONTEXT_NB_M1)
        .expect("origin A m1 row")
        .target_symbol_id;
    let target_a = rows_a
        .iter()
        .find(|row| row.source_symbol == CONTEXT_NB_M1 && row.target_symbol == CONTEXT_NB_TARGET)
        .expect("origin A target row")
        .target_symbol_id;
    (snapshot, root_a, root_b, m1_a, target_a)
}

#[allow(clippy::too_many_arguments)]
fn context_neighborhood_get(
    port: u16,
    snapshot: &str,
    symbol_id: i64,
    origin: &str,
    direction: &str,
    depth: Option<usize>,
    max_nodes: Option<usize>,
    max_edges: Option<usize>,
    max_output_bytes: Option<usize>,
) -> Value {
    let mut query = vec![
        ("snapshot_id".to_string(), snapshot.to_string()),
        ("symbol_id".to_string(), symbol_id.to_string()),
        ("origin".to_string(), origin.to_string()),
        ("direction".to_string(), direction.to_string()),
    ];
    for (key, value) in [
        ("depth", depth),
        ("max_nodes", max_nodes),
        ("max_edges", max_edges),
        ("max_output_bytes", max_output_bytes),
    ] {
        if let Some(value) = value {
            query.push((key.to_string(), value.to_string()));
        }
    }
    let encoded = query
        .iter()
        .map(|(key, value)| format!("{key}={}", encode_search_component(value)))
        .collect::<Vec<_>>()
        .join("&");
    let (status, body) = http_get(
        port,
        &format!("/api/v1/symbols/relationship-neighborhood?{encoded}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{body}");
    body
}

fn init_relationship_client(binary: &str, port: u16, client_name: &str) -> McpClient {
    let mut client = McpClient::start(binary, &format!("http://127.0.0.1:{port}"));
    let init = client.request(
        "initialize",
        json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": client_name, "version": "1.0"}
        }),
    );
    let instructions = init["result"]["instructions"].as_str().unwrap();
    assert!(instructions.contains("openxref_file"));
    assert!(instructions.contains("openxref_xref"));
    assert!(instructions.contains("openxref_refs"));
    assert!(instructions.contains("openxref_relationships"));
    assert!(instructions.contains("openxref_context"));
    assert!(instructions.contains("openxref_search"));
    assert!(instructions.contains("openxref_workspace"));
    assert!(instructions.contains("openxref_symbols_qualified"));
    assert!(instructions.contains("openxref_symbols_location"));
    assert!(instructions.contains("openxref_symbols_prefix"));
    assert!(instructions.contains("openxref_file_blame"));
    assert!(instructions.contains("openxref_file_history"));
    assert!(instructions.contains("openxref_file_diff"));
    assert!(instructions.contains("openxref_directory_history"));
    assert!(instructions.contains("openxref_file_history_pages"));
    assert!(instructions.contains("openxref_directory_history_pages"));
    assert!(instructions.contains("openxref_include"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("openxref_include"));
    client.notify("notifications/initialized", json!({}));
    client
}

fn relationship_uri(
    snapshot: &str,
    symbol_id: i64,
    direction: &str,
    origin: Option<&str>,
    limit: Option<usize>,
) -> String {
    let mut uri = format!(
        "/api/v1/relationships?snapshot_id={snapshot}&symbol_id={symbol_id}&direction={direction}"
    );
    if let Some(origin) = origin {
        uri.push_str(&format!("&origin={origin}"));
    }
    if let Some(limit) = limit {
        uri.push_str(&format!("&limit={limit}"));
    }
    uri
}

fn check_relationship_parity(
    client: &mut McpClient,
    port: u16,
    args: Value,
    uri: &str,
    expect_error: bool,
    expect_status: u16,
) -> Value {
    let result = client.call_tool("openxref_relationships", args);
    assert_eq!(result["result"]["isError"], expect_error, "{uri}: {result}");
    let (status, direct) = http_get(port, uri).unwrap();
    assert_eq!(status, expect_status, "{uri}: {direct}");
    let structured = &result["result"]["structuredContent"];
    if expect_error {
        assert_eq!(structured, &direct, "MCP/HTTP parity: {uri}");
        assert!(structured.get("response").is_none(), "{uri}: {structured}");
        assert!(structured.get("edges").is_none(), "{uri}: {structured}");
        assert_eq!(
            result["result"]["_meta"]["http_status"], expect_status as u64,
            "{uri}: {result}"
        );
    } else {
        assert_eq!(structured["response"], direct, "{uri}");
        assert_eq!(
            structured["provenance"]["endpoint"],
            "/api/v1/relationships"
        );
        assert_eq!(
            structured["provenance"]["snapshot_id"],
            direct["snapshot_id"]
        );
        assert_eq!(
            structured["limits"]["returned_edges"],
            direct["edges"].as_array().unwrap().len()
        );
        assert_eq!(structured["limits"]["truncated"], direct["truncated"]);
        assert_eq!(
            structured["limits"]["complete"],
            !direct["truncated"].as_bool().unwrap()
        );
    }
    structured.clone()
}

#[test]
fn mcp_stdio_relationships_one_hop_parity_flags_origins_limits_and_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let idx_a = tmp.path().join("index-a");
    let idx_b = tmp.path().join("index-b");
    let scip_dir = tmp.path().join("scip");
    init_relationship_git(&corpus);
    write_file(&corpus, "demo.c", "int src(void) { return 0; }\n");
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation A"]);
    build_index(&IndexOptions::new(&corpus, &idx_a)).unwrap();
    import_relationship_scip(&corpus, &scip_dir, &idx_a, "A");
    import_relationship_scip(&corpus, &scip_dir, &idx_a, "B");
    // Make one origin-A edge join to a missing source file so source_file is null.
    let current_a = fs::read_to_string(idx_a.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let db_a = idx_a
        .join("generations")
        .join(&current_a)
        .join("index.sqlite");
    {
        let store = xref_index::Store::open_rw(&db_a).unwrap();
        store
            .conn()
            .execute_batch(
                "PRAGMA foreign_keys=OFF;
                 UPDATE symbol_relationships SET source_file_id=999999
                 WHERE origin='A' AND target_raw_symbol='cxx . external/ Missing#';
                 PRAGMA foreign_keys=ON;
                 PRAGMA wal_checkpoint(TRUNCATE);",
            )
            .unwrap();
        let changed: i64 = store
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM symbol_relationships \
                 WHERE origin='A' AND source_file_id=999999",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(changed, 1, "expected one modified source_file_id row");
    }
    // Real Git generation B from a new commit.
    write_file(&corpus, "demo.c", "int src(void) { return 1; }\n");
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation B"]);
    build_index(&IndexOptions::new(&corpus, &idx_b)).unwrap();
    import_relationship_scip(&corpus, &scip_dir, &idx_b, "A");
    import_relationship_scip(&corpus, &scip_dir, &idx_b, "B");

    let (snap_a_expected, source_a, target_a, local_a, local_b) = relationship_ids(&corpus, &idx_a);
    let (snap_b_expected, source_b, _target_b, _local_b_a, _local_b_b) =
        relationship_ids(&corpus, &idx_b);
    assert_ne!(snap_a_expected, snap_b_expected);

    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let mut server_a = start_server(binary, &corpus, &idx_a, port_a);
    let snap_a = stats_snapshot(port_a);
    assert_eq!(snap_a, snap_a_expected);
    let port_b = free_port();
    let mut server_b = start_server(binary, &corpus, &idx_b, port_b);
    let snap_b = stats_snapshot(port_b);
    assert_eq!(snap_b, snap_b_expected);

    let mut client = init_relationship_client(binary, port_a, "mcp-relationships-a");
    let listed = client.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 29);
    let tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_relationships")
        .expect("openxref_relationships tool definition");
    assert_eq!(
        tool["inputSchema"]["required"],
        json!(["snapshot_id", "symbol_id", "direction"])
    );
    assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    assert_eq!(
        tool["inputSchema"]["properties"]["direction"]["enum"],
        json!(["incoming", "outgoing"])
    );
    assert_eq!(tool["inputSchema"]["properties"]["limit"]["minimum"], 1);
    assert_eq!(tool["inputSchema"]["properties"]["limit"]["maximum"], 100);
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    assert_eq!(tool["annotations"]["destructiveHint"], false);
    assert_eq!(tool["annotations"]["idempotentHint"], true);
    assert_eq!(tool["annotations"]["openWorldHint"], false);

    // Truncated origin-filtered outgoing page: exact HTTP parity, order/flags/raw identity.
    let full_a = check_relationship_parity(
        &mut client,
        port_a,
        json!({"snapshot_id": snap_a, "symbol_id": source_a, "direction": "outgoing", "origin": "A"}),
        &relationship_uri(&snap_a, source_a, "outgoing", Some("A"), None),
        false,
        200,
    );
    assert_eq!(full_a["response"]["limit"], 20);
    assert_eq!(full_a["response"]["truncated"], false);
    let edges_a = full_a["response"]["edges"].as_array().unwrap();
    assert_eq!(edges_a.len(), 4);
    assert!(edges_a.iter().all(|edge| edge["origin"] == "A"));
    let target_edge = edges_a
        .iter()
        .find(|edge| edge["target_symbol"] == "cxx . demo/ Target#")
        .expect("raw target edge");
    assert_eq!(target_edge["source_symbol"], "cxx . demo/ Source#");
    assert_eq!(target_edge["target_symbol_id"], target_a);
    assert_eq!(target_edge["is_reference"], true);
    assert_eq!(target_edge["is_implementation"], false);
    assert_eq!(target_edge["is_type_definition"], false);
    assert_eq!(target_edge["is_definition"], false);
    assert_eq!(target_edge["source_file"], "demo.c");
    let other_edge = edges_a
        .iter()
        .find(|edge| edge["target_symbol"] == "cxx . demo/ Other#")
        .unwrap();
    assert_eq!(other_edge["is_type_definition"], true);
    assert_eq!(other_edge["is_reference"], false);
    let local_edge = edges_a
        .iter()
        .find(|edge| edge["target_symbol"] == "local 0")
        .unwrap();
    assert_eq!(local_edge["target_symbol_id"], local_a);
    let missing_source_file_edge = edges_a
        .iter()
        .find(|edge| edge["target_symbol"] == "cxx . external/ Missing#")
        .expect("missing source file edge");
    assert_eq!(missing_source_file_edge["source_file_id"], 999999);
    assert!(missing_source_file_edge["source_file"].is_null());

    let page_a = check_relationship_parity(
        &mut client,
        port_a,
        json!({"snapshot_id": snap_a, "symbol_id": source_a, "direction": "outgoing", "origin": "A", "limit": 2}),
        &relationship_uri(&snap_a, source_a, "outgoing", Some("A"), Some(2)),
        false,
        200,
    );
    assert_eq!(page_a["requested"]["limit"], 2);
    assert_eq!(page_a["limits"]["truncated"], true);
    assert_eq!(page_a["limits"]["complete"], false);
    assert_eq!(page_a["limits"]["returned_edges"], 2);
    assert_eq!(page_a["response"]["truncated"], true);
    assert_eq!(page_a["response"]["edges"].as_array().unwrap().len(), 2);
    assert_eq!(page_a["response"]["limit"], 2);
    let page_a_repeat = client.call_tool(
        "openxref_relationships",
        json!({"snapshot_id": snap_a, "symbol_id": source_a, "direction": "outgoing", "origin": "A", "limit": 2}),
    );
    assert_eq!(
        page_a_repeat["result"]["structuredContent"], page_a,
        "repeated call must be stable"
    );

    let page_b_origin = check_relationship_parity(
        &mut client,
        port_a,
        json!({"snapshot_id": snap_a, "symbol_id": source_a, "direction": "outgoing", "origin": "B", "limit": 2}),
        &relationship_uri(&snap_a, source_a, "outgoing", Some("B"), Some(2)),
        false,
        200,
    );
    assert_eq!(page_b_origin["response"]["truncated"], true);
    assert!(page_b_origin["response"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .all(|edge| edge["origin"] == "B"));
    assert_ne!(local_a, local_b);

    let all_origins = check_relationship_parity(
        &mut client,
        port_a,
        json!({"snapshot_id": snap_a, "symbol_id": source_a, "direction": "outgoing"}),
        &relationship_uri(&snap_a, source_a, "outgoing", None, None),
        false,
        200,
    );
    let all_edges = all_origins["response"]["edges"].as_array().unwrap();
    assert_eq!(all_edges.len(), 8);
    assert!(all_edges.iter().any(|edge| edge["origin"] == "A"));
    assert!(all_edges.iter().any(|edge| edge["origin"] == "B"));

    let incoming_a = check_relationship_parity(
        &mut client,
        port_a,
        json!({"snapshot_id": snap_a, "symbol_id": local_a, "direction": "incoming", "origin": "A"}),
        &relationship_uri(&snap_a, local_a, "incoming", Some("A"), None),
        false,
        200,
    );
    assert_eq!(incoming_a["response"]["edges"].as_array().unwrap().len(), 1);

    // Empty result is a confirmed empty success, not a missing-handle error.
    let empty = check_relationship_parity(
        &mut client,
        port_a,
        json!({"snapshot_id": snap_a, "symbol_id": local_a, "direction": "incoming", "origin": "B"}),
        &relationship_uri(&snap_a, local_a, "incoming", Some("B"), None),
        false,
        200,
    );
    assert_eq!(empty["response"]["edges"], json!([]));
    assert_eq!(empty["response"]["truncated"], false);
    assert_eq!(empty["limits"]["complete"], true);
    assert_eq!(empty["limits"]["returned_edges"], 0);

    let incoming_target = check_relationship_parity(
        &mut client,
        port_a,
        json!({"snapshot_id": snap_a, "symbol_id": target_a, "direction": "incoming"}),
        &relationship_uri(&snap_a, target_a, "incoming", None, None),
        false,
        200,
    );
    assert_eq!(
        incoming_target["response"]["edges"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Typed backend errors are preserved byte-for-JSON with direct HTTP.
    let wrong_pin = check_relationship_parity(
        &mut client,
        port_a,
        json!({"snapshot_id": snap_b, "symbol_id": source_a, "direction": "outgoing", "origin": "A"}),
        &relationship_uri(&snap_b, source_a, "outgoing", Some("A"), None),
        true,
        409,
    );
    assert_eq!(wrong_pin["code"], "snapshot_mismatch");
    let wrong_pin_meta = client.call_tool(
        "openxref_relationships",
        json!({"snapshot_id": snap_b, "symbol_id": source_a, "direction": "outgoing", "origin": "A"}),
    );
    assert_eq!(wrong_pin_meta["result"]["_meta"]["http_status"], 409);
    assert!(wrong_pin_meta["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));
    assert!(wrong_pin_meta["result"]["structuredContent"]
        .get("response")
        .is_none());

    let missing_handle = check_relationship_parity(
        &mut client,
        port_a,
        json!({"snapshot_id": snap_a, "symbol_id": 999999999, "direction": "outgoing"}),
        &relationship_uri(&snap_a, 999999999, "outgoing", None, None),
        true,
        404,
    );
    assert_eq!(missing_handle["code"], "not_found");

    let bad_direction = check_relationship_parity(
        &mut client,
        port_a,
        json!({"snapshot_id": snap_a, "symbol_id": source_a, "direction": "sideways"}),
        &relationship_uri(&snap_a, source_a, "sideways", None, None),
        true,
        400,
    );
    assert_eq!(bad_direction["code"], "bad_request");
    for limit in [0usize, 101] {
        let over_limit = check_relationship_parity(
            &mut client,
            port_a,
            json!({"snapshot_id": snap_a, "symbol_id": source_a, "direction": "outgoing", "limit": limit}),
            &relationship_uri(&snap_a, source_a, "outgoing", None, Some(limit)),
            true,
            400,
        );
        assert_eq!(over_limit["code"], "bad_request");
    }

    // Local validation: missing pin, missing direction, and unknown arguments.
    for args in [
        json!({"symbol_id": source_a, "direction": "outgoing"}),
        json!({"snapshot_id": snap_a, "symbol_id": source_a}),
        json!({"snapshot_id": snap_a, "symbol_id": source_a, "direction": "outgoing", "unexpected": true}),
    ] {
        let result = client.call_tool("openxref_relationships", args);
        assert_eq!(result["result"]["isError"], true, "{result}");
        let error = &result["result"]["structuredContent"];
        assert_eq!(error["code"], "bad_request", "{result}");
        assert_eq!(error["retryable"], false, "{result}");
        assert!(error.get("response").is_none(), "{result}");
        assert_eq!(result["result"]["_meta"]["http_status"], 400, "{result}");
    }

    let (stdout_lines_a, stderr_a) = client.finish();
    assert!(!stdout_lines_a.is_empty());
    assert!(stderr_a.is_empty(), "unexpected stderr: {stderr_a}");

    // Real Git generation B: MCP parity against the B server/pin as well.
    let mut client_b = init_relationship_client(binary, port_b, "mcp-relationships-b");
    let b_page = check_relationship_parity(
        &mut client_b,
        port_b,
        json!({"snapshot_id": snap_b, "symbol_id": source_b, "direction": "outgoing", "origin": "A", "limit": 2}),
        &relationship_uri(&snap_b, source_b, "outgoing", Some("A"), Some(2)),
        false,
        200,
    );
    assert_eq!(b_page["response"]["snapshot_id"], snap_b);
    assert_eq!(b_page["response"]["truncated"], true);
    let (stdout_lines_b, stderr_b) = client_b.finish();
    assert!(!stdout_lines_b.is_empty());
    assert!(stderr_b.is_empty(), "unexpected stderr: {stderr_b}");
    server_a.stop();
    server_b.stop();
}

#[test]
fn mcp_stdio_relationships_missing_origin_index_is_typed_409() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let index = tmp.path().join("index");
    let scip_dir = tmp.path().join("scip");
    init_relationship_git(&corpus);
    write_file(&corpus, "demo.c", "int src(void) { return 0; }\n");
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation A"]);
    build_index(&IndexOptions::new(&corpus, &index)).unwrap();
    import_relationship_scip(&corpus, &scip_dir, &index, "A");
    import_relationship_scip(&corpus, &scip_dir, &index, "B");
    let (snapshot_expected, source_id, target_id, _local_a, _local_b) =
        relationship_ids(&corpus, &index);
    let db_path = index
        .join("generations")
        .join(&snapshot_expected)
        .join("index.sqlite");
    {
        let store = xref_index::Store::open_rw(&db_path).unwrap();
        store
            .conn()
            .execute_batch(
                "DROP INDEX idx_relationships_source_origin;
                 DROP INDEX idx_relationships_target_origin;
                 PRAGMA wal_checkpoint(TRUNCATE);",
            )
            .unwrap();
    }
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let mut server = start_server(binary, &corpus, &index, port);
    let snapshot = stats_snapshot(port);
    assert_eq!(snapshot, snapshot_expected);
    let mut client = init_relationship_client(binary, port, "mcp-relationships-legacy");
    for (direction, symbol_id, expected_index) in [
        ("outgoing", source_id, "idx_relationships_source_origin"),
        ("incoming", target_id, "idx_relationships_target_origin"),
    ] {
        let error = check_relationship_parity(
            &mut client,
            port,
            json!({"snapshot_id": snapshot, "symbol_id": symbol_id, "direction": direction, "origin": "A"}),
            &relationship_uri(&snapshot, symbol_id, direction, Some("A"), None),
            true,
            409,
        );
        assert_eq!(error["code"], "relationship_origin_index_missing");
        assert_eq!(error["retryable"], false);
        let message = error["error"].as_str().unwrap();
        assert!(message.contains(expected_index), "{message}");
        assert!(message.contains("fresh index"), "{message}");
        assert!(message.contains("re-import SCIP"), "{message}");
    }
    // Unfiltered queries still work on the old snapshot (no slow fallback for origin).
    let unfiltered = check_relationship_parity(
        &mut client,
        port,
        json!({"snapshot_id": snapshot, "symbol_id": source_id, "direction": "outgoing"}),
        &relationship_uri(&snapshot, source_id, "outgoing", None, None),
        false,
        200,
    );
    assert_eq!(unfiltered["response"]["edges"].as_array().unwrap().len(), 8);
    assert_eq!(unfiltered["response"]["truncated"], false);
    let (stdout_lines, stderr) = client.finish();
    assert!(!stdout_lines.is_empty());
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    server.stop();
}

fn check_context_parity(client: &mut McpClient, port: u16, args: Value) -> Value {
    let result = client.call_tool("openxref_context", args.clone());
    assert_eq!(result["result"]["isError"], false, "{result}");
    let structured = &result["result"]["structuredContent"];
    let (status, direct) = http_post(port, "/api/v1/context", &args).unwrap();
    assert_eq!(status, 200, "{direct}");
    assert_eq!(
        structured["response"], direct,
        "MCP context response must equal one direct POST /context"
    );
    assert_eq!(structured["snapshot_id"], direct["snapshot_id"]);
    assert_eq!(
        structured["provenance"],
        json!({
            "endpoint": "/api/v1/context",
            "snapshot_id": direct["snapshot_id"],
        })
    );
    assert_eq!(structured["requested"]["items"], args["items"]);
    assert_eq!(structured["limits"]["complete"], direct["complete"]);
    assert_eq!(
        structured["limits"]["partial_reason"],
        direct["partial_reason"]
    );
    assert_eq!(structured["limits"]["limit_status"], direct["limit_status"]);
    assert_eq!(
        structured["limits"]["response_bytes"],
        direct["response_bytes"]
    );
    for key in [
        "items_requested",
        "items_processed",
        "successful_items",
        "failed_items",
        "skipped_items",
        "file_bytes_read",
    ] {
        assert_eq!(
            structured["limits"][key], direct["work"][key],
            "limits.{key} must mirror context work.{key}"
        );
    }
    assert_eq!(structured["limits"]["budget"], direct["work"]["budget"]);
    assert_eq!(result["result"]["content"][0]["type"], "text");
    let text = result["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(text).unwrap(),
        *structured,
        "decoded MCP text JSON must equal structuredContent"
    );
    structured.clone()
}

fn check_context_error_parity(
    client: &mut McpClient,
    port: u16,
    args: Value,
    expected_status: u16,
) -> Value {
    let result = client.call_tool("openxref_context", args.clone());
    assert_eq!(result["result"]["isError"], true, "{result}");
    let (status, direct) = http_post(port, "/api/v1/context", &args).unwrap();
    assert_eq!(status, expected_status, "{direct}");
    let structured = &result["result"]["structuredContent"];
    assert_eq!(structured, &direct, "MCP/HTTP batch error parity");
    assert!(structured.get("response").is_none(), "{structured}");
    assert_eq!(structured["retryable"], false, "{structured}");
    assert_eq!(
        result["result"]["_meta"]["http_status"], expected_status as u64,
        "{result}"
    );
    if direct["code"] == "snapshot_mismatch" {
        assert!(result["result"]["_meta"]["hint"]
            .as_str()
            .unwrap()
            .contains("re-pin"));
    }
    structured.clone()
}

fn build_dense_context_index(root: &Path, idx: &Path) -> i64 {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{
        Document, Index, Metadata, Occurrence, PositionEncoding, Relationship, SymbolInformation,
    };

    write_file(root, "demo.c", "int src(void) { return 0; }\n");
    build_index(&IndexOptions::new(root, idx)).unwrap();
    let source = format!("cxx . demo/ Source_{}#", "s".repeat(2500));
    let target_prefix = format!("cxx . demo/ Target_{}_", "t".repeat(2500));
    let relationships: Vec<Relationship> = (0..105)
        .map(|index| Relationship {
            symbol: format!("{target_prefix}{index:03}"),
            is_reference: true,
            ..Default::default()
        })
        .collect();
    let doc = Document {
        relative_path: "demo.c".into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![Occurrence {
            range: vec![0, 0, 0, 7],
            symbol: source.clone(),
            symbol_roles: 1,
            ..Default::default()
        }],
        symbols: vec![SymbolInformation {
            symbol: source,
            relationships,
            ..Default::default()
        }],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    let scip_path = root.join("dense-context.scip");
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();
    import_scip(&ScipImportOptions {
        index_dir: idx.to_path_buf(),
        scip_path,
        origin: "A".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();
    let searcher = xref_index::search::Searcher::open(root, idx).unwrap();
    let rows = searcher.store().scip_relationships(Some("A")).unwrap();
    rows.first()
        .expect("dense relationship row")
        .source_symbol_id
}

#[derive(Clone, Debug)]
struct MockRequest {
    method: String,
    target: String,
    headers: String,
    body: Vec<u8>,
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
                        if let Some(request) = read_mock_request(&mut stream) {
                            thread_requests.lock().unwrap().push(request.clone());
                            let response = responder(&request);
                            let _ = stream.write_all(&response);
                            let _ = stream.flush();
                        }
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

fn read_mock_request(stream: &mut TcpStream) -> Option<MockRequest> {
    // Accepted sockets may inherit the listener's nonblocking state on some
    // platforms (notably Windows); force blocking I/O for one request.
    stream.set_nonblocking(false).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let header_end = loop {
        let read = stream.read(&mut buf).ok()?;
        if read == 0 {
            return None;
        }
        raw.extend_from_slice(&buf[..read]);
        if let Some(pos) = find_subsequence(&raw, b"\r\n\r\n") {
            break pos;
        }
    };
    let headers = String::from_utf8_lossy(&raw[..header_end]).to_string();
    let request_line = headers.split("\r\n").next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let mut content_length = 0usize;
    for line in headers.split("\r\n").skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().ok()?;
            }
        }
    }
    let body_start = header_end + 4;
    while raw.len() < body_start + content_length {
        let read = stream.read(&mut buf).ok()?;
        if read == 0 {
            return None;
        }
        raw.extend_from_slice(&buf[..read]);
    }
    Some(MockRequest {
        method,
        target,
        headers,
        body: raw[body_start..body_start + content_length].to_vec(),
    })
}

fn mock_json_response(status: u16, reason: &str, body: &Value) -> Vec<u8> {
    let bytes = serde_json::to_vec(body).unwrap();
    let mut response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    )
    .into_bytes();
    response.extend_from_slice(&bytes);
    response
}

fn mock_context_response(snapshot: &str) -> Value {
    json!({
        "schema_version": 1,
        "snapshot_id": snapshot,
        "complete": true,
        "partial_reason": null,
        "limit_status": {"hit": false, "kind": null, "limit": null, "used": null},
        "response_bytes": 512,
        "work": {
            "items_requested": 2,
            "items_processed": 2,
            "successful_items": 1,
            "failed_items": 1,
            "skipped_items": 0,
            "file_items_ok": 1,
            "xref_items_ok": 0,
            "refs_items_ok": 0,
            "relationships_items_ok": 0,
            "file_bytes_read": 12,
            "budget": {
                "items": 16,
                "request_bytes": 262144,
                "response_bytes": 2097152,
                "work_file_bytes": 8388608,
                "deadline_ms": 5000
            }
        },
        "items": [
            {
                "index": 0,
                "kind": "file",
                "ok": true,
                "data": {"snapshot_id": snapshot, "path": "src/中文 空格.c", "lines": ["int x;"]}
            },
            {
                "index": 1,
                "kind": "relationships",
                "ok": false,
                "error": {"error": "bad request", "code": "bad_request", "retryable": false}
            }
        ]
    })
}

#[test]
fn mcp_stdio_context_batch_parity_mixed_ab_two_origins_local_errors_and_pins() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let idx_a = tmp.path().join("index-a");
    let idx_b = tmp.path().join("index-b");
    let scip_dir = tmp.path().join("scip");
    init_relationship_git(&corpus);
    let unicode_path = "src/中文 空格.c";
    write_file(
        &corpus,
        "demo.c",
        "int src(void) { return 0; }\nint use_src(void) { return src(); }\n",
    );
    write_file(
        &corpus,
        unicode_path,
        "int unicode_file(void) { return 42; }\n",
    );
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation A"]);
    build_index(&IndexOptions::new(&corpus, &idx_a)).unwrap();
    import_relationship_scip(&corpus, &scip_dir, &idx_a, "A");
    import_relationship_scip(&corpus, &scip_dir, &idx_a, "B");
    write_file(
        &corpus,
        "demo.c",
        "int src(void) { return 1; }\nint use_src(void) { return src(); }\n",
    );
    write_file(
        &corpus,
        unicode_path,
        "int unicode_file(void) { return 43; }\n",
    );
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation B"]);
    build_index(&IndexOptions::new(&corpus, &idx_b)).unwrap();
    import_relationship_scip(&corpus, &scip_dir, &idx_b, "A");
    import_relationship_scip(&corpus, &scip_dir, &idx_b, "B");

    let (snap_a_expected, source_a, target_a, local_a, _local_b) =
        relationship_ids(&corpus, &idx_a);
    let (snap_b_expected, source_b, target_b, _local_b_a, _local_b_b) =
        relationship_ids(&corpus, &idx_b);
    assert_ne!(snap_a_expected, snap_b_expected);
    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let mut server_a = start_server(binary, &corpus, &idx_a, port_a);
    let snap_a = stats_snapshot(port_a);
    assert_eq!(snap_a, snap_a_expected);
    let port_b = free_port();
    let mut server_b = start_server(binary, &corpus, &idx_b, port_b);
    let snap_b = stats_snapshot(port_b);
    assert_eq!(snap_b, snap_b_expected);

    let mut client_a = init_relationship_client(binary, port_a, "mcp-context-a");
    let listed = client_a.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 29);
    let context_tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_context")
        .expect("openxref_context tool definition");
    assert_eq!(
        context_tool["inputSchema"]["required"],
        json!(["snapshot_id", "items"])
    );
    assert_eq!(context_tool["inputSchema"]["additionalProperties"], false);
    assert_eq!(
        context_tool["inputSchema"]["properties"]["items"]["minItems"],
        1
    );
    assert_eq!(
        context_tool["inputSchema"]["properties"]["items"]["maxItems"],
        16
    );
    let branches = context_tool["inputSchema"]["properties"]["items"]["items"]["oneOf"]
        .as_array()
        .unwrap();
    assert_eq!(branches.len(), 8);
    let kinds: Vec<&str> = branches
        .iter()
        .map(|branch| {
            branch["properties"]["kind"]["const"]
                .as_str()
                .expect("item kind const")
        })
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
            "symbol_details"
        ]
    );
    for branch in branches {
        assert_eq!(branch["type"], "object");
        assert_eq!(branch["additionalProperties"], false);
        assert!(branch["required"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == "kind"));
    }
    let relationships_branch = branches
        .iter()
        .find(|branch| branch["properties"]["kind"]["const"] == "relationships")
        .unwrap();
    assert_eq!(
        relationships_branch["properties"]["direction"]["enum"],
        json!(["incoming", "outgoing"])
    );
    assert_eq!(relationships_branch["properties"]["limit"]["maximum"], 100);
    let refs_branch = branches
        .iter()
        .find(|branch| branch["properties"]["kind"]["const"] == "refs")
        .unwrap();
    let context_exact_path = &refs_branch["properties"]["exact_path"];
    assert_eq!(context_exact_path["type"], "string");
    assert_eq!(context_exact_path["minLength"], 1);
    assert_eq!(context_exact_path["maxLength"], 4096);
    let context_exact_desc = context_exact_path["description"].as_str().unwrap();
    for needle in [
        "literal",
        "first page only",
        "cursor",
        "automatic",
        "openxref_refs GET",
        "item-local",
    ] {
        assert!(
            context_exact_desc.contains(needle),
            "{needle}: {context_exact_desc}"
        );
    }
    let context_cursor = &refs_branch["properties"]["cursor"];
    assert_eq!(context_cursor["type"], "string");
    let context_cursor_desc = context_cursor["description"].as_str().unwrap();
    for needle in [
        "optional",
        "exact_path",
        "legacy",
        "item-local",
        "automatic",
        "openxref_refs GET",
        "exact v2",
    ] {
        assert!(
            context_cursor_desc.contains(needle),
            "{needle}: {context_cursor_desc}"
        );
    }
    let refs_required = refs_branch["required"].as_array().unwrap();
    assert!(
        !refs_required.iter().any(|value| value == "cursor"),
        "cursor must stay optional: {refs_branch}"
    );
    let refs_all_of = refs_branch["allOf"].as_array().unwrap();
    assert!(
        refs_all_of.iter().any(|condition| {
            condition["if"]["not"]["required"] == json!(["exact_path"])
                && condition["then"] == json!({"not": {"required": ["cursor"]}})
        }),
        "legacy refs branch without exact_path must forbid cursor: {refs_branch}"
    );
    let search_branch = branches
        .iter()
        .find(|branch| branch["properties"]["kind"]["const"] == "search")
        .unwrap();
    assert_eq!(search_branch["type"], "object");
    assert_eq!(search_branch["additionalProperties"], false);
    assert_eq!(search_branch["required"], json!(["kind", "q"]));
    let search_props = search_branch["properties"].as_object().unwrap();
    assert_eq!(search_props.len(), 4);
    assert!(search_props.contains_key("kind"));
    assert!(search_props.contains_key("q"));
    assert!(search_props.contains_key("limit"));
    assert!(search_props.contains_key("mount"));
    for forbidden in ["snapshot_id", "root", "offset", "cursor", "pin"] {
        assert!(
            !search_props.contains_key(forbidden),
            "search branch must not accept item-level {forbidden}"
        );
    }
    assert_eq!(search_props["q"]["type"], "string");
    assert_eq!(search_props["limit"]["type"], "integer");
    assert_eq!(search_props["limit"]["minimum"], 1);
    assert_eq!(search_props["limit"]["maximum"], 200);
    assert_eq!(search_props["limit"]["default"], 100);
    assert_eq!(search_props["mount"]["type"], "string");
    assert!(search_props["mount"].get("minLength").is_none());
    assert!(search_props["mount"].get("maxLength").is_none());
    let mount_desc = search_props["mount"]["description"].as_str().unwrap();
    for needle in [
        "omitted-only",
        "literal",
        "zero backend request",
        "400 bad_request",
        "no trim",
        "nine-field",
        "eight-field",
        "index/kind/pin",
        "no retry",
        "openxref_search GET",
        "scope_evidence=1",
    ] {
        assert!(mount_desc.contains(needle), "{needle}: {mount_desc}");
    }
    let search_desc = format!(
        "{} {} {}",
        search_props["q"]["description"].as_str().unwrap(),
        search_props["limit"]["description"].as_str().unwrap(),
        mount_desc
    );
    for needle in [
        "first-page",
        "never clamped",
        "item-local",
        "openxref_search GET",
        "automatic",
        "snapshot_id",
        "offset",
    ] {
        assert!(search_desc.contains(needle), "{needle}: {search_desc}");
    }
    let symbol_location_branch = branches
        .iter()
        .find(|branch| branch["properties"]["kind"]["const"] == "symbol_location")
        .unwrap();
    assert_eq!(symbol_location_branch["type"], "object");
    assert_eq!(symbol_location_branch["additionalProperties"], false);
    assert_eq!(
        symbol_location_branch["required"],
        json!(["kind", "symbol_id"])
    );
    let symbol_location_props = symbol_location_branch["properties"].as_object().unwrap();
    assert_eq!(symbol_location_props.len(), 2);
    assert!(symbol_location_props.contains_key("kind"));
    assert!(symbol_location_props.contains_key("symbol_id"));
    for forbidden in ["snapshot_id", "root", "path", "origin", "offset", "cursor"] {
        assert!(
            !symbol_location_props.contains_key(forbidden),
            "symbol_location branch must not accept item-level {forbidden}"
        );
    }
    assert_eq!(symbol_location_props["symbol_id"]["type"], "integer");
    assert_eq!(
        symbol_location_props["symbol_id"]["minimum"],
        json!(i64::MIN)
    );
    assert_eq!(
        symbol_location_props["symbol_id"]["maximum"],
        json!(i64::MAX)
    );
    let symbol_location_desc = symbol_location_props["symbol_id"]["description"]
        .as_str()
        .unwrap();
    for needle in [
        "signed i64",
        "never",
        "clamp",
        "string",
        "round",
        "bad_request",
        "zero backend",
        "item-local",
        "snapshot_id",
        "no_readable_location",
        "symbol_location_limit_exceeded",
        "UTF-8",
    ] {
        assert!(
            symbol_location_desc.contains(needle),
            "{needle}: {symbol_location_desc}"
        );
    }
    let relationship_neighborhood_branch = branches
        .iter()
        .find(|branch| branch["properties"]["kind"]["const"] == "relationship_neighborhood")
        .unwrap();
    assert_eq!(relationship_neighborhood_branch["type"], "object");
    assert_eq!(
        relationship_neighborhood_branch["additionalProperties"],
        false
    );
    assert_eq!(
        relationship_neighborhood_branch["required"],
        json!(["kind", "symbol_id", "origin", "direction"])
    );
    let relationship_neighborhood_props = relationship_neighborhood_branch["properties"]
        .as_object()
        .unwrap();
    assert_eq!(relationship_neighborhood_props.len(), 8);
    for key in [
        "kind",
        "symbol_id",
        "origin",
        "direction",
        "depth",
        "max_nodes",
        "max_edges",
        "max_output_bytes",
    ] {
        assert!(
            relationship_neighborhood_props.contains_key(key),
            "relationship_neighborhood branch missing {key}"
        );
    }
    for forbidden in [
        "snapshot_id",
        "root",
        "cursor",
        "pin",
        "path",
        "offset",
        "extra",
    ] {
        assert!(
            !relationship_neighborhood_props.contains_key(forbidden),
            "relationship_neighborhood branch must not accept item-level {forbidden}"
        );
    }
    assert_eq!(
        relationship_neighborhood_props["kind"]["const"],
        "relationship_neighborhood"
    );
    assert_eq!(
        relationship_neighborhood_props["symbol_id"]["type"],
        "integer"
    );
    assert_eq!(
        relationship_neighborhood_props["symbol_id"]["minimum"],
        json!(i64::MIN)
    );
    assert_eq!(
        relationship_neighborhood_props["symbol_id"]["maximum"],
        json!(i64::MAX)
    );
    assert_eq!(relationship_neighborhood_props["origin"]["type"], "string");
    assert!(relationship_neighborhood_props["origin"]
        .get("minLength")
        .is_none());
    assert_eq!(
        relationship_neighborhood_props["direction"]["type"],
        "string"
    );
    assert!(relationship_neighborhood_props["direction"]
        .get("enum")
        .is_none());
    for (field, default) in [
        ("depth", 1u64),
        ("max_nodes", 64),
        ("max_edges", 100),
        ("max_output_bytes", 262144),
    ] {
        assert_eq!(
            relationship_neighborhood_props[field]["type"], "integer",
            "{field}"
        );
        assert_eq!(
            relationship_neighborhood_props[field]["minimum"], 0,
            "{field}"
        );
        assert_eq!(
            relationship_neighborhood_props[field]["maximum"],
            json!(u64::MAX),
            "{field}"
        );
        assert_eq!(
            relationship_neighborhood_props[field]["default"], default,
            "{field}"
        );
        let desc = relationship_neighborhood_props[field]["description"]
            .as_str()
            .unwrap();
        for needle in [
            "omitted-only",
            "never clamped",
            "zero backend request",
            "item-local",
            "bad_request",
        ] {
            assert!(desc.contains(needle), "{field}: {needle}: {desc}");
        }
    }
    let relationship_neighborhood_desc = relationship_neighborhood_props["symbol_id"]
        ["description"]
        .as_str()
        .unwrap();
    for needle in [
        "signed i64",
        "2^53",
        "never clamped",
        "stringified",
        "zero backend request",
        "item-local",
        "bad_request",
        "not_found",
    ] {
        assert!(
            relationship_neighborhood_desc.contains(needle),
            "{needle}: {relationship_neighborhood_desc}"
        );
    }
    let description = context_tool["description"].as_str().unwrap();
    for needle in [
        "relationship_neighborhood",
        "seventh",
        "13-field",
        "zero source work",
        "root-only",
        "1..=16 items",
        "256 KiB",
        "2 MiB",
        "8 MiB",
        "5000 ms",
        "limit <= 100",
        "POST /api/v1/context",
        "never switches",
        "exact_path",
        "cursor",
        "legacy",
        "automatic",
        "openxref_refs GET",
        "item-local",
        "search",
        "1..=200",
        "default 100",
        "next_offset",
        "openxref_search GET",
        "single source of truth",
        "symbol_location",
        "signed i64",
        "sixth",
        "no_readable_location",
        "symbol_location_limit_exceeded",
    ] {
        assert!(description.contains(needle), "{needle}: {description}");
    }
    assert_eq!(context_tool["annotations"]["readOnlyHint"], true);
    assert_eq!(context_tool["annotations"]["destructiveHint"], false);
    assert_eq!(context_tool["annotations"]["idempotentHint"], true);
    assert_eq!(context_tool["annotations"]["openWorldHint"], false);

    let items_a = vec![
        json!({"kind": "file", "path": unicode_path, "start_line": 0, "end_line": 2}),
        json!({"kind": "xref", "path": unicode_path, "line": 0, "character": 4}),
        json!({"kind": "refs", "symbol_id": source_a, "limit": 20}),
        json!({"kind": "relationships", "symbol_id": source_a, "direction": "outgoing", "origin": "A", "limit": 2}),
        json!({"kind": "relationships", "symbol_id": source_a, "direction": "outgoing", "origin": "B", "limit": 2}),
        json!({"kind": "relationships", "symbol_id": source_a, "direction": "outgoing"}),
        json!({"kind": "relationships", "symbol_id": target_a, "direction": "incoming"}),
        json!({"kind": "relationships", "symbol_id": local_a, "direction": "incoming", "origin": "B"}),
        json!({"kind": "file", "path": "../outside.c"}),
        json!({"kind": "relationships", "symbol_id": 999_999_999i64, "direction": "outgoing"}),
        json!({"kind": "relationships", "symbol_id": source_a, "direction": "sideways"}),
        json!({"kind": "relationships", "symbol_id": source_a, "direction": "outgoing", "limit": 0}),
        json!({"kind": "relationships", "symbol_id": source_a, "direction": "outgoing", "limit": 101}),
        json!({"kind": "relationships", "symbol_id": source_a, "direction": "outgoing", "origin": "A", "limit": 1}),
        json!({"kind": "file", "path": "demo.c", "start_line": 0, "end_line": 2}),
        json!({"kind": "xref", "path": "demo.c", "line": 0, "character": 4, "origin": "A"}),
    ];
    assert_eq!(items_a.len(), 16);
    let args_a = json!({"snapshot_id": snap_a, "items": items_a});
    let batch_a = check_context_parity(&mut client_a, port_a, args_a.clone());
    let direct_items = batch_a["response"]["items"].as_array().unwrap();
    assert_eq!(direct_items.len(), 16);
    for index in [0, 1, 2, 3, 4, 5, 6, 7, 13, 14, 15] {
        assert_eq!(direct_items[index]["ok"], true, "{}", direct_items[index]);
    }
    for (index, code) in [
        (8usize, "not_found"),
        (9, "not_found"),
        (10, "bad_request"),
        (11, "bad_request"),
        (12, "bad_request"),
    ] {
        let item = &direct_items[index];
        assert_eq!(item["ok"], false, "{item}");
        assert!(item.get("data").is_none(), "{item}");
        assert_eq!(item["error"]["code"], code, "{item}");
        assert_eq!(item["error"]["retryable"], false, "{item}");
    }
    assert_eq!(direct_items[0]["data"]["path"], unicode_path);
    assert_eq!(
        direct_items[0]["data"]["lines"][0],
        "int unicode_file(void) { return 42; }"
    );
    assert_eq!(batch_a["response"]["work"]["items_requested"], 16);
    assert_eq!(batch_a["response"]["work"]["successful_items"], 11);
    assert_eq!(batch_a["response"]["work"]["failed_items"], 5);
    assert_eq!(batch_a["response"]["work"]["skipped_items"], 0);
    assert!(
        batch_a["response"]["work"]["file_bytes_read"]
            .as_u64()
            .unwrap()
            > 0
    );
    let repeat = client_a.call_tool("openxref_context", args_a.clone());
    assert_eq!(
        repeat["result"]["structuredContent"]["response"],
        batch_a["response"]
    );

    let wrong_a = check_context_error_parity(
        &mut client_a,
        port_a,
        json!({"snapshot_id": snap_b, "items": [{"kind": "file", "path": "demo.c"}]}),
        409,
    );
    assert_eq!(wrong_a["code"], "snapshot_mismatch");
    let missing_item = check_context_parity(
        &mut client_a,
        port_a,
        json!({"snapshot_id": snap_a, "items": [{"kind": "file", "path": "missing.c"}]}),
    );
    assert_eq!(
        missing_item["response"]["items"][0]["error"]["code"],
        "not_found"
    );
    let (stdout_a, stderr_a) = client_a.finish();
    assert!(!stdout_a.is_empty());
    assert!(stderr_a.is_empty(), "unexpected stderr: {stderr_a}");

    let mut client_b = init_relationship_client(binary, port_b, "mcp-context-b");
    let args_b = json!({
        "snapshot_id": snap_b,
        "items": [
            {"kind": "file", "path": unicode_path, "start_line": 0, "end_line": 2},
            {"kind": "xref", "path": "demo.c", "line": 0, "character": 4},
            {"kind": "refs", "symbol_id": source_b, "limit": 20},
            {"kind": "relationships", "symbol_id": source_b, "direction": "outgoing", "origin": "A", "limit": 2},
            {"kind": "relationships", "symbol_id": target_b, "direction": "incoming", "origin": "B"}
        ]
    });
    let batch_b = check_context_parity(&mut client_b, port_b, args_b);
    assert_eq!(
        batch_b["response"]["items"][0]["data"]["lines"][0],
        "int unicode_file(void) { return 43; }"
    );
    assert_ne!(
        batch_b["response"]["items"][0]["data"]["lines"],
        batch_a["response"]["items"][0]["data"]["lines"]
    );
    let old_pin_b = check_context_error_parity(
        &mut client_b,
        port_b,
        json!({"snapshot_id": snap_a, "items": [{"kind": "file", "path": "demo.c"}]}),
        409,
    );
    assert_eq!(old_pin_b["code"], "snapshot_mismatch");
    let (stdout_b, stderr_b) = client_b.finish();
    assert!(!stdout_b.is_empty());
    assert!(stderr_b.is_empty(), "unexpected stderr: {stderr_b}");
    server_a.stop();
    server_b.stop();
}

#[test]
fn mcp_stdio_context_relationship_neighborhood_real_git_scip_ab_parity_caps_and_pins() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let idx_a = tmp.path().join("index-a");
    let idx_b = tmp.path().join("index-b");
    let scip_dir = tmp.path().join("scip");
    init_relationship_git(&corpus);
    write_file(&corpus, "src/graph.c", CONTEXT_NB_GRAPH);
    write_file(&corpus, "extra.txt", "generation A\n");
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation A"]);
    build_index(&IndexOptions::new(&corpus, &idx_a)).unwrap();
    import_context_neighborhood_scip(&corpus, &scip_dir, &idx_a, "A");
    import_context_neighborhood_scip(&corpus, &scip_dir, &idx_a, "B");
    let (snap_a_expected, root_a, root_b_a, m1_a, target_a) =
        context_neighborhood_ids(&corpus, &idx_a);

    write_file(&corpus, "extra.txt", "generation B\n");
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation B"]);
    build_index(&IndexOptions::new(&corpus, &idx_b)).unwrap();
    import_context_neighborhood_scip(&corpus, &scip_dir, &idx_b, "A");
    import_context_neighborhood_scip(&corpus, &scip_dir, &idx_b, "B");
    let (snap_b_expected, root_b_gen_b, _, _m1_b, target_b) =
        context_neighborhood_ids(&corpus, &idx_b);
    assert_ne!(snap_a_expected, snap_b_expected);

    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let mut server_a = start_server(binary, &corpus, &idx_a, port_a);
    let snap_a = stats_snapshot(port_a);
    assert_eq!(snap_a, snap_a_expected);
    let port_b = free_port();
    let mut server_b = start_server(binary, &corpus, &idx_b, port_b);
    let snap_b = stats_snapshot(port_b);
    assert_eq!(snap_b, snap_b_expected);
    let mut client_a = init_relationship_client(binary, port_a, "mcp-context-nb-a");
    let mut client_b = init_relationship_client(binary, port_b, "mcp-context-nb-b");

    let listed = client_a.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 29);
    let tool_names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        &tool_names[tool_names.len() - 3..],
        &[
            "openxref_mount_file_diff",
            "openxref_mount_file_history",
            "openxref_mount_file_blame"
        ]
    );
    let context_tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_context")
        .unwrap();
    let branches = context_tool["inputSchema"]["properties"]["items"]["items"]["oneOf"]
        .as_array()
        .unwrap();
    assert_eq!(branches.len(), 8);
    assert!(branches.iter().any(|branch| {
        branch["properties"]["kind"]["const"] == "relationship_neighborhood"
            && branch["additionalProperties"] == false
            && branch["required"] == json!(["kind", "symbol_id", "origin", "direction"])
    }));
    assert!(branches.iter().any(|branch| {
        branch["properties"]["kind"]["const"] == "symbol_details"
            && branch["additionalProperties"] == false
            && branch["required"] == json!(["kind", "symbol_id"])
    }));

    let unknown_origin = "未知 origin +%2B / ? & = @9";
    let mixed_items = json!([
        {"kind": "file", "path": "src/graph.c", "start_line": 0, "end_line": 2},
        {"kind": "xref", "path": "src/graph.c", "line": 0, "character": 4},
        {"kind": "refs", "symbol_id": root_a, "limit": 20},
        {"kind": "relationships", "symbol_id": root_a, "direction": "outgoing", "origin": "A", "limit": 20},
        {"kind": "search", "q": "root_sym", "limit": 5},
        {"kind": "symbol_location", "symbol_id": root_a},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing"},
        {"kind": "relationship_neighborhood", "symbol_id": target_a, "origin": "A", "direction": "incoming"},
        {"kind": "relationship_neighborhood", "symbol_id": target_a, "origin": "A", "direction": "outgoing", "depth": 2, "max_nodes": 6, "max_edges": 8, "max_output_bytes": 4096},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": unknown_origin, "direction": "outgoing", "max_output_bytes": 4096},
        {"kind": "relationship_neighborhood", "symbol_id": root_b_a, "origin": "B", "direction": "outgoing"},
        {"kind": "relationship_neighborhood", "symbol_id": 9007199254740993i64, "origin": "A", "direction": "outgoing"},
        {"kind": "relationship_neighborhood", "symbol_id": 9007199254740992i64, "origin": "A", "direction": "outgoing"},
        {"kind": "relationship_neighborhood", "symbol_id": 0, "origin": "A", "direction": "outgoing"},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "", "direction": "outgoing"},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "sideways"}
    ]);
    let mixed_args = json!({"snapshot_id": snap_a, "items": mixed_items});
    let mixed = check_context_parity(&mut client_a, port_a, mixed_args);
    let mixed_out = mixed["response"]["items"].as_array().unwrap();
    assert_eq!(mixed_out.len(), 16);
    for item in &mixed_out[..=10] {
        assert_eq!(item["ok"], true, "{item}");
    }
    for index in [11usize, 12] {
        assert_eq!(mixed_out[index]["ok"], false, "{}", mixed_out[index]);
        assert_eq!(mixed_out[index]["error"]["code"], "not_found");
        assert_eq!(mixed_out[index]["error"]["retryable"], false);
        assert!(mixed_out[index].get("data").is_none());
    }
    for index in [13usize, 14, 15] {
        assert_eq!(mixed_out[index]["ok"], false, "{}", mixed_out[index]);
        assert_eq!(mixed_out[index]["error"]["code"], "bad_request");
        assert_eq!(mixed_out[index]["error"]["retryable"], false);
        assert!(mixed_out[index].get("data").is_none());
    }
    assert_eq!(
        mixed["response"]["work"]["relationship_neighborhood_items_ok"],
        5
    );
    assert_eq!(mixed["response"]["work"]["file_items_ok"], 1);
    assert_eq!(mixed["response"]["work"]["search_items_ok"], 1);
    assert_eq!(mixed["response"]["work"]["symbol_location_items_ok"], 1);
    assert!(
        mixed["response"]["work"]["file_bytes_read"]
            .as_u64()
            .unwrap()
            > 0,
        "mixed batch source bytes must come from actual source-reading sibling items"
    );

    let direct_get_default = context_neighborhood_get(
        port_a, &snap_a, root_a, "A", "outgoing", None, None, None, None,
    );
    assert_eq!(mixed_out[6]["data"], direct_get_default);
    assert_eq!(direct_get_default["depth"], 1);
    assert_eq!(direct_get_default["max_nodes"], 64);
    assert_eq!(direct_get_default["max_edges"], 100);
    assert_eq!(direct_get_default["max_output_bytes"], 262144);
    let default_edges = direct_get_default["edges"].as_array().unwrap();
    assert!(default_edges.len() >= 4, "{direct_get_default}");
    assert!(default_edges.iter().all(|edge| edge["origin"] == "A"));
    assert!(default_edges
        .iter()
        .any(|edge| edge["target_symbol"] == "local 0"));
    assert!(default_edges
        .iter()
        .any(|edge| edge["target_symbol"] == CONTEXT_NB_EXTERNAL));
    assert_eq!(
        default_edges
            .iter()
            .filter(|edge| edge["target_symbol_id"] == json!(m1_a))
            .count(),
        2,
        "parallel raw edges must be preserved"
    );

    let incoming_get = context_neighborhood_get(
        port_a, &snap_a, target_a, "A", "incoming", None, None, None, None,
    );
    assert_eq!(mixed_out[7]["data"], incoming_get);
    let incoming_edges = incoming_get["edges"].as_array().unwrap();
    assert!(incoming_edges.len() >= 3, "{incoming_get}");
    assert!(incoming_edges.iter().all(|edge| edge["origin"] == "A"));
    assert_eq!(
        incoming_edges
            .iter()
            .filter(|edge| edge["target_symbol_id"] == json!(target_a))
            .count(),
        3,
        "parallel/diamond incoming edges must be preserved: {incoming_get}"
    );

    let depth2_get = context_neighborhood_get(
        port_a,
        &snap_a,
        target_a,
        "A",
        "outgoing",
        Some(2),
        Some(6),
        Some(8),
        Some(4096),
    );
    assert_eq!(mixed_out[8]["data"], depth2_get);
    assert_eq!(depth2_get["depth"], 2);
    assert_eq!(depth2_get["max_nodes"], 6);
    assert_eq!(depth2_get["max_edges"], 8);
    assert_eq!(depth2_get["max_output_bytes"], 4096);
    assert!(depth2_get["nodes"].as_array().unwrap().len() <= 6);
    assert!(depth2_get["edges"].as_array().unwrap().len() <= 8);

    let unknown_get = context_neighborhood_get(
        port_a,
        &snap_a,
        root_a,
        unknown_origin,
        "outgoing",
        None,
        None,
        None,
        Some(4096),
    );
    assert_eq!(mixed_out[9]["data"], unknown_get);
    assert_eq!(unknown_get["origin"], unknown_origin);
    assert_eq!(
        unknown_get["nodes"],
        json!([{"symbol_id": root_a, "depth": 0}])
    );
    assert_eq!(unknown_get["edges"], json!([]));
    assert_eq!(unknown_get["partial"], Value::Null);
    assert_eq!(unknown_get["work"]["expanded_nodes"], 1);
    assert_eq!(unknown_get["work"]["candidate_rows_read"], 0);
    assert_eq!(unknown_get["work"]["candidate_rows_evaluated"], 0);

    let origin_b_get = context_neighborhood_get(
        port_a, &snap_a, root_b_a, "B", "outgoing", None, None, None, None,
    );
    assert_eq!(mixed_out[10]["data"], origin_b_get);
    let origin_b_edges = origin_b_get["edges"].as_array().unwrap();
    assert!(!origin_b_edges.is_empty(), "{origin_b_get}");
    assert!(origin_b_edges.iter().all(|edge| edge["origin"] == "B"));
    assert_ne!(origin_b_get, direct_get_default);

    // Neighborhood-only batch: zero source work, exact signed i64 range,
    // semantic-invalid values stay HTTP item-local, unknown origin root-only.
    let nb_only_items = json!([
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing"},
        {"kind": "relationship_neighborhood", "symbol_id": target_a, "origin": "A", "direction": "incoming", "depth": 2, "max_nodes": 6, "max_edges": 8, "max_output_bytes": 4096},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": unknown_origin, "direction": "outgoing", "max_output_bytes": 4096},
        {"kind": "relationship_neighborhood", "symbol_id": i64::MIN, "origin": "A", "direction": "outgoing"},
        {"kind": "relationship_neighborhood", "symbol_id": 0, "origin": "A", "direction": "outgoing"},
        {"kind": "relationship_neighborhood", "symbol_id": -1, "origin": "A", "direction": "outgoing"},
        {"kind": "relationship_neighborhood", "symbol_id": 9007199254740992i64, "origin": "A", "direction": "outgoing"},
        {"kind": "relationship_neighborhood", "symbol_id": 9007199254740993i64, "origin": "A", "direction": "outgoing"},
        {"kind": "relationship_neighborhood", "symbol_id": i64::MAX, "origin": "A", "direction": "outgoing"},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "", "direction": "outgoing"},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "bad\u{0}origin", "direction": "outgoing"},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "sideways"},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing", "depth": 0},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing", "depth": 3},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing", "max_nodes": 65},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing", "max_edges": 101}
    ]);
    let nb_only_args = json!({"snapshot_id": snap_a, "items": nb_only_items});
    let nb_only = check_context_parity(&mut client_a, port_a, nb_only_args);
    let nb_out = nb_only["response"]["items"].as_array().unwrap();
    assert_eq!(nb_out.len(), 16);
    for item in &nb_out[..=2] {
        assert_eq!(item["ok"], true, "{item}");
    }
    assert_eq!(nb_out[0]["data"], direct_get_default);
    assert_eq!(nb_out[2]["data"], unknown_get);
    for index in [3usize, 4, 5, 9, 10, 11, 12, 13, 14, 15] {
        assert_eq!(nb_out[index]["ok"], false, "{}", nb_out[index]);
        assert_eq!(nb_out[index]["error"]["code"], "bad_request");
        assert!(nb_out[index].get("data").is_none());
    }
    for index in [6usize, 7, 8] {
        assert_eq!(nb_out[index]["ok"], false, "{}", nb_out[index]);
        assert_eq!(nb_out[index]["error"]["code"], "not_found");
        assert!(nb_out[index].get("data").is_none());
    }
    assert_eq!(
        nb_only["response"]["work"]["relationship_neighborhood_items_ok"],
        3
    );
    assert_eq!(nb_only["response"]["work"]["file_bytes_read"], 0);

    let range_items = json!([
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing", "depth": 0},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing", "depth": 3},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing", "max_nodes": 0},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing", "max_nodes": 65},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing", "max_edges": 0},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing", "max_edges": 101},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing", "max_output_bytes": 0},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing", "max_output_bytes": 262145},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing"}
    ]);
    let range = check_context_parity(
        &mut client_a,
        port_a,
        json!({"snapshot_id": snap_a, "items": range_items}),
    );
    let range_out = range["response"]["items"].as_array().unwrap();
    for item in &range_out[..8] {
        assert_eq!(item["ok"], false, "{item}");
        assert_eq!(item["error"]["code"], "bad_request");
        assert_eq!(item["error"]["retryable"], false);
        assert!(item.get("data").is_none());
    }
    assert_eq!(range_out[8]["ok"], true, "{}", range_out[8]);
    assert_eq!(
        range["response"]["work"]["relationship_neighborhood_items_ok"],
        1
    );
    assert_eq!(range["response"]["work"]["file_bytes_read"], 0);

    // K/K+1 caps and byte caps compared with the same-pin standalone GET.
    let root_only_get = context_neighborhood_get(
        port_a,
        &snap_a,
        root_a,
        "byte-budget-probe",
        "outgoing",
        None,
        None,
        None,
        None,
    );
    assert_eq!(
        root_only_get["nodes"],
        json!([{"symbol_id": root_a, "depth": 0}])
    );
    let root_bytes = root_only_get["output_bytes"].as_u64().unwrap();
    let cap_items = json!([
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing", "max_nodes": 3},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing", "max_nodes": 4},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing", "max_edges": 1},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing", "max_edges": 4},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing", "max_output_bytes": (root_bytes - 1) as usize},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing", "max_output_bytes": root_bytes as usize},
        {"kind": "relationship_neighborhood", "symbol_id": target_a, "origin": "A", "direction": "outgoing", "depth": 2, "max_nodes": 6, "max_edges": 8, "max_output_bytes": 4096},
        {"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing", "depth": 2, "max_nodes": 6, "max_edges": 8, "max_output_bytes": 4096}
    ]);
    let caps = check_context_parity(
        &mut client_a,
        port_a,
        json!({"snapshot_id": snap_a, "items": cap_items}),
    );
    let cap_out = caps["response"]["items"].as_array().unwrap();
    let cap_get = |depth, max_nodes, max_edges, max_output_bytes| {
        context_neighborhood_get(
            port_a,
            &snap_a,
            root_a,
            "A",
            "outgoing",
            depth,
            max_nodes,
            max_edges,
            max_output_bytes,
        )
    };
    let nodes3 = cap_get(None, Some(3), None, None);
    assert_eq!(cap_out[0]["data"], nodes3);
    assert_eq!(nodes3["nodes"].as_array().unwrap().len(), 3);
    assert_eq!(nodes3["partial"]["reason"], "node_budget");
    let nodes4 = cap_get(None, Some(4), None, None);
    assert_eq!(cap_out[1]["data"], nodes4);
    assert_eq!(nodes4["nodes"].as_array().unwrap().len(), 4);
    assert_eq!(nodes4["partial"], Value::Null);
    let edges1 = cap_get(None, None, Some(1), None);
    assert_eq!(cap_out[2]["data"], edges1);
    assert_eq!(edges1["edges"].as_array().unwrap().len(), 1);
    assert_eq!(edges1["partial"]["reason"], "edge_budget");
    let edges4 = cap_get(None, None, Some(4), None);
    assert_eq!(cap_out[3]["data"], edges4);
    assert_eq!(edges4["edges"].as_array().unwrap().len(), 4);
    assert_eq!(edges4["partial"], Value::Null);
    assert_eq!(cap_out[4]["ok"], false, "{}", cap_out[4]);
    assert_eq!(cap_out[4]["error"]["code"], "bad_request");
    assert!(cap_out[4].get("data").is_none());
    let root_cap = cap_get(None, None, None, Some(root_bytes as usize));
    assert_eq!(cap_out[5]["data"], root_cap);
    assert_eq!(root_cap["output_bytes"].as_u64().unwrap(), root_bytes);
    assert_eq!(root_cap["partial"]["reason"], "output_byte_budget");
    let combined = context_neighborhood_get(
        port_a,
        &snap_a,
        target_a,
        "A",
        "outgoing",
        Some(2),
        Some(6),
        Some(8),
        Some(4096),
    );
    assert_eq!(cap_out[6]["data"], combined);
    let combined_edges = combined["edges"].as_array().unwrap();
    assert!(
        combined_edges.iter().any(|edge| {
            edge["source_symbol_id"] == json!(target_a) && edge["target_symbol_id"] == json!(m1_a)
        }),
        "cycle target->m1 must remain raw: {combined}"
    );
    assert!(
        combined_edges.iter().any(|edge| {
            edge["source_symbol_id"] == json!(m1_a) && edge["target_symbol_id"] == json!(target_a)
        }),
        "cycle m1->target must remain raw: {combined}"
    );
    let root_depth2 = context_neighborhood_get(
        port_a,
        &snap_a,
        root_a,
        "A",
        "outgoing",
        Some(2),
        Some(6),
        Some(8),
        Some(4096),
    );
    assert_eq!(cap_out[7]["data"], root_depth2);
    let root_depth2_nodes = root_depth2["nodes"].as_array().unwrap();
    let root_depth2_edges = root_depth2["edges"].as_array().unwrap();
    assert!(root_depth2_nodes
        .iter()
        .any(|node| node["symbol_id"] == json!(target_a)));
    assert_eq!(
        root_depth2_edges
            .iter()
            .filter(|edge| {
                edge["source_symbol_id"] == json!(root_a) && edge["target_symbol_id"] == json!(m1_a)
            })
            .count(),
        2,
        "parallel raw root->m1 edges must be preserved"
    );
    assert_eq!(
        root_depth2_edges
            .iter()
            .filter(|edge| edge["target_symbol_id"] == json!(target_a))
            .count(),
        3,
        "diamond raw edges m1/m2->target must be preserved"
    );
    assert!(
        root_depth2_edges.iter().any(|edge| {
            edge["source_symbol_id"] == json!(m1_a) && edge["target_symbol_id"] == json!(m1_a)
        }),
        "self-loop m1->m1 must remain raw: {root_depth2}"
    );
    assert_eq!(
        caps["response"]["work"]["relationship_neighborhood_items_ok"],
        7
    );
    assert_eq!(caps["response"]["work"]["file_bytes_read"], 0);

    // Fixed generation B serves its own graph/pin; A cannot serve B and wrong
    // pin is a typed 409 snapshot_mismatch with re-pin hint and no fallback.
    let b_nb_args = json!({
        "snapshot_id": snap_b,
        "items": [
            {"kind": "relationship_neighborhood", "symbol_id": root_b_gen_b, "origin": "B", "direction": "outgoing"},
            {"kind": "relationship_neighborhood", "symbol_id": target_b, "origin": "A", "direction": "incoming"}
        ]
    });
    let b_batch = check_context_parity(&mut client_b, port_b, b_nb_args);
    assert_eq!(
        b_batch["response"]["work"]["relationship_neighborhood_items_ok"],
        2
    );
    assert_eq!(b_batch["response"]["work"]["file_bytes_read"], 0);
    assert_eq!(
        b_batch["response"]["items"][0]["data"],
        context_neighborhood_get(
            port_b,
            &snap_b,
            root_b_gen_b,
            "B",
            "outgoing",
            None,
            None,
            None,
            None
        )
    );
    let wrong_args = json!({
        "snapshot_id": snap_b,
        "items": [{"kind": "relationship_neighborhood", "symbol_id": root_a, "origin": "A", "direction": "outgoing"}]
    });
    let wrong = client_a.call_tool("openxref_context", wrong_args.clone());
    assert_eq!(wrong["result"]["isError"], true, "{wrong}");
    let (wrong_status, wrong_direct) = http_post(port_a, "/api/v1/context", &wrong_args).unwrap();
    assert_eq!(wrong_status, 409, "{wrong_direct}");
    assert_eq!(wrong["result"]["structuredContent"], wrong_direct);
    assert_eq!(wrong_direct["code"], "snapshot_mismatch");
    assert_eq!(wrong_direct["retryable"], false);
    assert!(wrong["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));
    assert_eq!(wrong["result"]["_meta"]["http_status"], 409);

    let (stdout_a, stderr_a) = client_a.finish();
    assert!(!stdout_a.is_empty());
    assert!(stderr_a.is_empty(), "unexpected stderr: {stderr_a}");
    let (stdout_b, stderr_b) = client_b.finish();
    assert!(!stdout_b.is_empty());
    assert!(stderr_b.is_empty(), "unexpected stderr: {stderr_b}");
    server_a.stop();
    server_b.stop();
}

#[test]
fn mcp_stdio_context_batch_dense_budget_and_source_work_limits_stay_structured() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let index = tmp.path().join("index");
    let source_id = build_dense_context_index(&corpus, &index);
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let mut server = start_server(binary, &corpus, &index, port);
    let snapshot = stats_snapshot(port);
    let mut client = init_relationship_client(binary, port, "mcp-context-dense");
    let dense_args = json!({
        "snapshot_id": snapshot,
        "items": (0..5)
            .map(|_| json!({
                "kind": "relationships",
                "symbol_id": source_id,
                "direction": "outgoing",
                "origin": "A",
                "limit": 100
            }))
            .collect::<Vec<_>>()
    });
    let dense = check_context_parity(&mut client, port, dense_args);
    let response = &dense["response"];
    assert_eq!(response["complete"], false, "{response}");
    assert_eq!(response["limit_status"]["hit"], true);
    assert_eq!(response["limit_status"]["kind"], "response_bytes");
    assert_eq!(response["limit_status"]["limit"], 2 * 1024 * 1024);
    assert!(response["response_bytes"].as_u64().unwrap() <= 2 * 1024 * 1024);
    let items = response["items"].as_array().unwrap();
    assert_eq!(items.len(), 5);
    let successes = items.iter().filter(|item| item["ok"] == true).count();
    assert!(successes >= 1, "{response}");
    let limited = items
        .iter()
        .find(|item| item["ok"] == false && item["error"]["code"] == "batch_limit_exceeded")
        .expect("typed response_bytes batch limit item");
    assert!(limited.get("data").is_none(), "{limited}");
    assert_eq!(limited["error"]["limit"]["kind"], "response_bytes");
    assert_eq!(limited["error"]["limit"]["limit"], 2 * 1024 * 1024);
    assert_eq!(response["work"]["successful_items"], successes as u64);
    assert!(response["work"]["failed_items"].as_u64().unwrap() >= 1);
    assert!(response["work"]["skipped_items"].as_u64().unwrap() >= 1);
    assert_eq!(dense["limits"]["complete"], false);
    assert_eq!(dense["limits"]["limit_status"], response["limit_status"]);
    let (stdout, stderr) = client.finish();
    assert!(!stdout.is_empty());
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    server.stop();

    let work_tmp = tempfile::tempdir().unwrap();
    let work_corpus = work_tmp.path().join("corpus");
    let work_index = work_tmp.path().join("index");
    let big_comment = format!("/*{}*/", "x".repeat(600 * 1024));
    let content = format!(
        "{big_comment}\nint target(void) {{ return 0; }}\nint use1(void) {{ return target(); }}\nint use2(void) {{ return target(); }}\n"
    );
    write_file(&work_corpus, "big.c", &content);
    build_index(&IndexOptions::new(&work_corpus, &work_index)).unwrap();
    let work_port = free_port();
    let mut work_server = start_server(binary, &work_corpus, &work_index, work_port);
    let work_snapshot = stats_snapshot(work_port);
    let (status, syms) = http_get(
        work_port,
        &format!("/api/v1/symbols?name=target&role=definition&snapshot_id={work_snapshot}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{syms}");
    let target_id = syms["symbols"][0]["symbol_id"].as_i64().unwrap();
    let mut work_client = init_relationship_client(binary, work_port, "mcp-context-work");
    let work_items: Vec<Value> = (0..16)
        .map(|_| json!({"kind": "refs", "symbol_id": target_id, "limit": 100}))
        .collect();
    let work_batch = check_context_parity(
        &mut work_client,
        work_port,
        json!({"snapshot_id": work_snapshot, "items": work_items}),
    );
    let work_response = &work_batch["response"];
    assert_eq!(work_response["complete"], false, "{work_response}");
    assert_eq!(work_response["limit_status"]["hit"], true);
    assert_eq!(work_response["limit_status"]["kind"], "request_work_bytes");
    assert_eq!(work_response["limit_status"]["limit"], 8 * 1024 * 1024);
    let used = work_response["work"]["file_bytes_read"].as_u64().unwrap();
    assert!(used <= 8 * 1024 * 1024, "{used}");
    assert!(
        used > 7 * 1024 * 1024,
        "refs source reads must charge shared work: {used}"
    );
    let listed = work_response["items"].as_array().unwrap();
    assert_eq!(listed.len(), 16);
    let first_limit = listed
        .iter()
        .position(|item| item["ok"] == false)
        .expect("typed work-budget item");
    assert!(first_limit > 0, "{work_response}");
    for item in &listed[first_limit..] {
        assert_eq!(item["error"]["code"], "batch_limit_exceeded", "{item}");
        assert_eq!(
            item["error"]["limit"]["kind"], "request_work_bytes",
            "{item}"
        );
        assert!(item.get("data").is_none(), "{item}");
    }
    let (stdout_work, stderr_work) = work_client.finish();
    assert!(!stdout_work.is_empty());
    assert!(stderr_work.is_empty(), "unexpected stderr: {stderr_work}");
    work_server.stop();
}

#[test]
fn mcp_stdio_context_relationship_neighborhood_response_cap_file_order_and_zero_source_work() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let index = tmp.path().join("index");
    let source_id = build_dense_context_index(&corpus, &index);
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let mut server = start_server(binary, &corpus, &index, port);
    let snapshot = stats_snapshot(port);
    let mut client = init_relationship_client(binary, port, "mcp-context-nb-cap");
    let file_bytes = fs::read(corpus.join("demo.c")).unwrap().len() as u64;
    let nb_items: Vec<Value> = (0..15)
        .map(|_| {
            json!({
                "kind": "relationship_neighborhood",
                "symbol_id": source_id,
                "origin": "A",
                "direction": "outgoing"
            })
        })
        .collect();

    let mut file_first = vec![json!({
        "kind": "file",
        "path": "demo.c",
        "start_line": 0,
        "end_line": 1
    })];
    file_first.extend(nb_items.clone());
    assert_eq!(file_first.len(), 16);
    let first = check_context_parity(
        &mut client,
        port,
        json!({"snapshot_id": snapshot, "items": file_first}),
    );
    let first_response = &first["response"];
    assert_eq!(first_response["complete"], false, "{first_response}");
    assert_eq!(first_response["limit_status"]["hit"], true);
    assert_eq!(first_response["limit_status"]["kind"], "response_bytes");
    assert_eq!(first_response["limit_status"]["limit"], 2 * 1024 * 1024);
    assert!(first_response["response_bytes"].as_u64().unwrap() <= 2 * 1024 * 1024);
    let first_work = &first_response["work"];
    assert_eq!(first_work["file_items_ok"], 1, "{first_work}");
    let first_nb_ok = first_work["relationship_neighborhood_items_ok"]
        .as_u64()
        .unwrap();
    assert!(
        (1..15).contains(&first_nb_ok),
        "large-field neighborhood items must hit the shared cumulative response cap: {first_work}"
    );
    assert_eq!(
        first_work["file_bytes_read"], file_bytes,
        "file-first source work must equal actual source bytes; raw neighborhood metadata adds zero source work"
    );
    assert_eq!(first_work["successful_items"], first_nb_ok + 1);
    let first_items = first_response["items"].as_array().unwrap();
    assert_eq!(first_items.len(), 16);
    assert_eq!(first_items[0]["kind"], "file");
    assert_eq!(first_items[0]["ok"], true);
    assert!(first_items[0].get("data").is_some());
    let first_limit = first_items
        .iter()
        .position(|item| {
            item["ok"] == false
                && item["error"]["code"] == "batch_limit_exceeded"
                && item["error"]["limit"]["kind"] == "response_bytes"
        })
        .expect("typed cumulative response_bytes limit item");
    assert!(first_limit >= 2, "{first_items:?}");
    for item in &first_items[..first_limit] {
        assert_eq!(item["ok"], true, "{item}");
    }
    for item in &first_items[first_limit..] {
        assert_eq!(item["ok"], false, "{item}");
        assert_eq!(item["error"]["code"], "batch_limit_exceeded", "{item}");
        assert!(item.get("data").is_none(), "{item}");
    }
    let successful_neighborhoods = first_items[..first_limit]
        .iter()
        .filter(|item| item["kind"] == "relationship_neighborhood" && item["ok"] == true)
        .count() as u64;
    assert_eq!(successful_neighborhoods, first_nb_ok);
    let first_success_data = first_items[..first_limit]
        .iter()
        .find(|item| item["kind"] == "relationship_neighborhood" && item["ok"] == true)
        .expect("successful neighborhood item before limit");
    assert!(
        first_success_data["data"]["output_bytes"].as_u64().unwrap() > 0,
        "{first_success_data}"
    );
    assert_eq!(
        first_success_data["data"]["work"]["algorithm"],
        "sqlite_symbol_relationships_origin_index_bfs"
    );

    let mut file_last = nb_items;
    file_last.push(json!({
        "kind": "file",
        "path": "demo.c",
        "start_line": 0,
        "end_line": 1
    }));
    assert_eq!(file_last.len(), 16);
    let last = check_context_parity(
        &mut client,
        port,
        json!({"snapshot_id": snapshot, "items": file_last}),
    );
    let last_response = &last["response"];
    assert_eq!(last_response["complete"], false, "{last_response}");
    assert_eq!(last_response["limit_status"]["kind"], "response_bytes");
    assert!(last_response["response_bytes"].as_u64().unwrap() <= 2 * 1024 * 1024);
    let last_work = &last_response["work"];
    assert_eq!(last_work["file_items_ok"], 0, "{last_work}");
    assert_eq!(last_work["file_bytes_read"], 0, "{last_work}");
    assert!(
        last_work["relationship_neighborhood_items_ok"]
            .as_u64()
            .unwrap()
            >= 1,
        "{last_work}"
    );
    let last_items = last_response["items"].as_array().unwrap();
    assert_eq!(last_items.len(), 16);
    let last_file = &last_items[15];
    assert_eq!(last_file["kind"], "file");
    assert_eq!(last_file["ok"], false, "{last_file}");
    assert!(last_file.get("data").is_none(), "{last_file}");
    assert_eq!(
        last_file["error"]["code"], "batch_limit_exceeded",
        "{last_file}"
    );
    assert_eq!(
        last_work["successful_items"],
        last_work["relationship_neighborhood_items_ok"]
    );

    let (stdout, stderr) = client.finish();
    assert!(!stdout.is_empty());
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    server.stop();
}

#[test]
fn mcp_stdio_context_batch_item_request_limits_local_schema_and_old_origin_index() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let index = tmp.path().join("index");
    let scip_dir = tmp.path().join("scip");
    init_relationship_git(&corpus);
    write_file(&corpus, "demo.c", "int src(void) { return 0; }\n");
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation A"]);
    build_index(&IndexOptions::new(&corpus, &index)).unwrap();
    import_relationship_scip(&corpus, &scip_dir, &index, "A");
    import_relationship_scip(&corpus, &scip_dir, &index, "B");
    let (snapshot_expected, source_id, target_id, _local_a, _local_b) =
        relationship_ids(&corpus, &index);
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let mut server = start_server(binary, &corpus, &index, port);
    let snapshot = stats_snapshot(port);
    assert_eq!(snapshot, snapshot_expected);
    let mut client = init_relationship_client(binary, port, "mcp-context-limits");

    let empty = check_context_error_parity(
        &mut client,
        port,
        json!({"snapshot_id": snapshot, "items": []}),
        400,
    );
    assert_eq!(empty["code"], "bad_request");
    let too_many_items: Vec<Value> = (0..17)
        .map(|_| json!({"kind": "file", "path": "demo.c"}))
        .collect();
    let too_many = check_context_error_parity(
        &mut client,
        port,
        json!({"snapshot_id": snapshot, "items": too_many_items}),
        400,
    );
    assert_eq!(too_many["code"], "bad_request");
    assert!(too_many["error"].as_str().unwrap().contains("16"));

    let oversized_path = "x".repeat(260 * 1024);
    let oversized_args = json!({
        "snapshot_id": snapshot,
        "items": [{"kind": "file", "path": oversized_path}]
    });
    assert!(serde_json::to_vec(&oversized_args).unwrap().len() > 256 * 1024);
    let oversized = client.call_tool("openxref_context", oversized_args);
    assert_eq!(oversized["result"]["isError"], true, "{oversized}");
    assert_eq!(
        oversized["result"]["structuredContent"],
        json!({
            "error": "context request body exceeds 262144 bytes; no items were read",
            "code": "request_too_large",
            "retryable": false
        })
    );
    assert_eq!(oversized["result"]["_meta"]["http_status"], 413);
    // The real TCP server has the same typed 413 contract before reading items
    // (headers-only oversized declaration avoids a client early-close race).
    let (direct_oversized_status, direct_oversized) =
        http_post_with_declared_length(port, "/api/v1/context", 256 * 1024 + 1).unwrap();
    assert_eq!(direct_oversized_status, 413, "{direct_oversized}");
    assert_eq!(direct_oversized, oversized["result"]["structuredContent"]);

    let huge_limit: Value = serde_json::from_str("18446744073709551616").unwrap();
    for args in [
        json!({"items": [{"kind": "file", "path": "demo.c"}]}),
        json!({"snapshot_id": " ", "items": [{"kind": "file", "path": "demo.c"}]}),
        json!({"snapshot_id": snapshot}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "file", "path": "demo.c"}], "extra": true}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "file", "path": "demo.c", "extra": true}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "xref", "path": "demo.c", "line": 0}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "refs", "symbol_id": source_id, "offset": 0}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "refs", "symbol_id": source_id, "limit": -1}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "refs", "symbol_id": source_id, "cursor": "x"}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "refs", "symbol_id": source_id, "cursor": null}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "refs", "symbol_id": source_id, "cursor": false}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "refs", "symbol_id": source_id, "cursor": 7}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "refs", "exact_path": "demo.c"}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "file", "path": "demo.c", "cursor": "x"}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "relationships", "symbol_id": source_id, "direction": "outgoing", "cursor": "x"}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "refs", "symbol_id": source_id, "exact_path": "demo.c", "origin": 7}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "file", "path": "demo.c", "start_line": "0"}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "search"}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "search", "q": null}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "search", "q": 1}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "search", "q": true}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "search", "q": ["needle"]}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "search", "q": {"x": "y"}}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "search", "q": "needle", "limit": -1}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "search", "q": "needle", "limit": 1.5}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "search", "q": "needle", "limit": "10"}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "search", "q": "needle", "limit": true}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "search", "q": "needle", "limit": []}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "search", "q": "needle", "limit": {}}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "search", "q": "needle", "limit": huge_limit}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "search", "q": "needle", "snapshot_id": snapshot}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "search", "q": "needle", "root": "/tmp"}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "search", "q": "needle", "offset": 1}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "search", "q": "needle", "cursor": "x"}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "search", "q": "needle", "origin": "A"}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "search", "q": "needle", "extra": 1}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "search_v2", "q": "needle"}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "symbol_location"}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "symbol_location", "symbol_id": "1"}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "symbol_location", "symbol_id": 1.5}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "symbol_location", "symbol_id": 1.0}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "symbol_location", "symbol_id": true}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "symbol_location", "symbol_id": null}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "symbol_location", "symbol_id": [1]}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "symbol_location", "symbol_id": {"id": 1}}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "symbol_location", "symbol_id": 9223372036854775808u64}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "symbol_location", "symbol_id": serde_json::from_str::<Value>("-9223372036854775809").unwrap()}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "symbol_location", "symbol_id": 1, "snapshot_id": snapshot}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "symbol_location", "symbol_id": 1, "root": "/tmp"}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "symbol_location", "symbol_id": 1, "path": "demo.c"}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "symbol_location", "symbol_id": 1, "origin": "A"}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "symbol_location", "symbol_id": 1, "offset": 0}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "symbol_location", "symbol_id": 1, "cursor": "x"}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "symbol_location", "symbol_id": 1, "extra": 1}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "symbol_location_v2", "symbol_id": 1}]}),
    ] {
        let result = client.call_tool("openxref_context", args);
        assert_eq!(result["result"]["isError"], true, "{result}");
        let error = &result["result"]["structuredContent"];
        assert_eq!(error["code"], "bad_request", "{result}");
        assert_eq!(error["retryable"], false, "{result}");
        assert!(error.get("response").is_none(), "{result}");
        assert_eq!(result["result"]["_meta"]["http_status"], 400, "{result}");
    }

    server.stop();
    let db_path = index
        .join("generations")
        .join(&snapshot_expected)
        .join("index.sqlite");
    {
        let store = xref_index::Store::open_rw(&db_path).unwrap();
        store
            .conn()
            .execute_batch(
                "DROP INDEX idx_relationships_source_origin;
                 DROP INDEX idx_relationships_target_origin;
                 PRAGMA wal_checkpoint(TRUNCATE);",
            )
            .unwrap();
    }
    let mut server = start_server(binary, &corpus, &index, port);
    assert_eq!(stats_snapshot(port), snapshot);
    let old_args = json!({
        "snapshot_id": snapshot,
        "items": [
            {"kind": "relationships", "symbol_id": source_id, "direction": "outgoing", "origin": "A"},
            {"kind": "relationships", "symbol_id": target_id, "direction": "incoming", "origin": "A"},
            {"kind": "relationships", "symbol_id": source_id, "direction": "outgoing"},
            {"kind": "file", "path": "demo.c", "start_line": 0, "end_line": 1},
            {"kind": "relationship_neighborhood", "symbol_id": source_id, "origin": "A", "direction": "outgoing"}
        ]
    });
    let old = check_context_parity(&mut client, port, old_args);
    let old_items = old["response"]["items"].as_array().unwrap();
    assert_eq!(old_items.len(), 5);
    for (index, expected_idx) in [
        (0usize, "idx_relationships_source_origin"),
        (1, "idx_relationships_target_origin"),
        (4, "idx_relationships_source_origin"),
    ] {
        let item = &old_items[index];
        assert_eq!(item["ok"], false, "{item}");
        assert_eq!(item["error"]["code"], "relationship_origin_index_missing");
        assert_eq!(item["error"]["retryable"], false);
        assert!(item.get("data").is_none(), "{item}");
        let message = item["error"]["error"].as_str().unwrap();
        assert!(message.contains(expected_idx), "{message}");
        assert!(message.contains("fresh index"), "{message}");
        assert!(message.contains("re-import SCIP"), "{message}");
    }
    assert_eq!(old_items[2]["ok"], true, "{}", old_items[2]);
    assert!(!old_items[2]["data"]["edges"].as_array().unwrap().is_empty());
    assert_eq!(old_items[3]["ok"], true, "{}", old_items[3]);
    assert_eq!(
        old["response"]["work"]["relationship_neighborhood_items_ok"],
        0
    );
    let (stdout, stderr) = client.finish();
    assert!(!stdout.is_empty());
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    server.stop();
}

#[test]
fn mcp_stdio_context_batch_is_single_post_with_typed_schema_and_no_retry() {
    let mock = MockBackend::start(|request| {
        let body = serde_json::from_slice::<Value>(&request.body).unwrap();
        let snapshot = body["snapshot_id"].as_str().unwrap();
        mock_json_response(200, "OK", &mock_context_response(snapshot))
    });
    let binary = env!("CARGO_BIN_EXE_xref");
    let args = json!({
        "snapshot_id": "mock-pin",
        "items": [
            {"kind": "file", "path": "src/中文 空格.c", "start_line": 0, "end_line": 2},
            {"kind": "relationships", "symbol_id": 42, "direction": "empty", "origin": "A & 空格"}
        ]
    });
    let mut client = McpClient::start(binary, &mock.url());
    client.request(
        "initialize",
        json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "mcp-context-mock", "version": "1.0"}
        }),
    );
    client.notify("notifications/initialized", json!({}));
    let result = client.call_tool("openxref_context", args.clone());
    assert_eq!(result["result"]["isError"], false, "{result}");
    let structured = &result["result"]["structuredContent"];
    let expected_response = mock_context_response("mock-pin");
    assert_eq!(structured["response"], expected_response);
    assert_eq!(structured["requested"]["items"], args["items"]);
    assert_eq!(structured["provenance"]["endpoint"], "/api/v1/context");
    assert_eq!(structured["provenance"]["snapshot_id"], "mock-pin");
    assert_eq!(structured["limits"]["complete"], true);
    assert_eq!(
        structured["limits"]["limit_status"],
        expected_response["limit_status"]
    );
    assert_eq!(structured["limits"]["file_bytes_read"], 12);
    let text = result["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(text).unwrap(), *structured);
    thread::sleep(Duration::from_millis(100));
    let recorded = mock.requests();
    assert_eq!(recorded.len(), 1, "one batch call must be one POST only");
    let request = &recorded[0];
    assert_eq!(request.method, "POST");
    assert_eq!(request.target, "/api/v1/context");
    assert!(request
        .headers
        .to_ascii_lowercase()
        .contains("content-type: application/json"));
    let body_text = std::str::from_utf8(&request.body).unwrap();
    assert!(body_text.contains("src/中文 空格.c"), "{body_text}");
    assert!(body_text.contains("A & 空格"), "{body_text}");
    let content_length = request
        .headers
        .split("\r\n")
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.trim().eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .expect("Content-Length header");
    assert_eq!(content_length, request.body.len());
    let sent: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(
        sent,
        json!({"snapshot_id": "mock-pin", "items": args["items"]})
    );
    let (stdout, stderr) = client.finish();
    assert!(!stdout.is_empty());
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    drop(mock);

    let deny = MockBackend::start(|_| {
        mock_json_response(
            409,
            "Conflict",
            &json!({
                "error": "snapshot mismatch: mock-pin is not loaded",
                "code": "snapshot_mismatch",
                "retryable": false
            }),
        )
    });
    let mut client = McpClient::start(binary, &deny.url());
    client.request(
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "mcp-context-deny", "version": "1.0"}
        }),
    );
    client.notify("notifications/initialized", json!({}));
    let failed = client.call_tool(
        "openxref_context",
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "file", "path": "a.c"}]}),
    );
    assert_eq!(failed["result"]["isError"], true, "{failed}");
    assert_eq!(
        failed["result"]["structuredContent"],
        json!({
            "error": "snapshot mismatch: mock-pin is not loaded",
            "code": "snapshot_mismatch",
            "retryable": false
        })
    );
    assert_eq!(failed["result"]["_meta"]["http_status"], 409);
    assert!(failed["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));
    thread::sleep(Duration::from_millis(100));
    let recorded = deny.requests();
    assert_eq!(recorded.len(), 1, "non-200 batch error must not retry");
    assert_eq!(recorded[0].method, "POST");
    assert_eq!(recorded[0].target, "/api/v1/context");
    let (stdout, stderr) = client.finish();
    assert!(!stdout.is_empty());
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    drop(deny);

    let huge = MockBackend::start(|_| {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            2 * 1024 * 1024 + 1
        )
        .into_bytes()
    });
    let mut client = McpClient::start(binary, &huge.url());
    client.request(
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "mcp-context-huge", "version": "1.0"}
        }),
    );
    client.notify("notifications/initialized", json!({}));
    let oversized = client.call_tool(
        "openxref_context",
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "file", "path": "a.c"}]}),
    );
    assert_eq!(oversized["result"]["isError"], true, "{oversized}");
    let error = &oversized["result"]["structuredContent"];
    assert_eq!(error["code"], "response_too_large", "{oversized}");
    assert_eq!(error["retryable"], false, "{oversized}");
    assert!(error["error"].as_str().unwrap().contains("2097152"));
    assert_eq!(oversized["result"]["_meta"]["http_status"], 413);
    let (stdout, stderr) = client.finish();
    assert!(!stdout.is_empty());
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    drop(huge);
}

#[test]
fn mcp_stdio_context_search_single_post_no_follow_local_schema_and_http_truth() {
    let mock = MockBackend::start(|request| {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let snapshot = body["snapshot_id"].as_str().unwrap_or("");
        if snapshot == "blocked-pin" {
            return mock_json_response(
                409,
                "Conflict",
                &json!({
                    "error": "snapshot mismatch: blocked-pin is not loaded",
                    "code": "snapshot_mismatch",
                    "retryable": false
                }),
            );
        }
        let items = body["items"].as_array().cloned().unwrap_or_default();
        let response_items: Vec<Value> = if snapshot == "partial-pin" {
            vec![
                json!({
                    "index": 0,
                    "kind": "search",
                    "ok": true,
                    "data": {
                        "snapshot_id": snapshot,
                        "hits": [{
                            "path": "src/a.c",
                            "kind": "match",
                            "text": "needle",
                            "start_byte": 0,
                            "end_byte": 6,
                            "start_line": 0,
                            "start_character": 0,
                            "end_line": 0,
                            "end_character": 6,
                            "highlight_start": 0,
                            "highlight_end": 6
                        }],
                        "next_offset": 1,
                        "complete": false,
                        "truncated": true,
                        "candidate_files": 1,
                        "scanned_files": 1,
                        "full_scan": true
                    }
                }),
                json!({
                    "index": 1,
                    "kind": "search",
                    "ok": false,
                    "error": {
                        "error": "context batch deadline exceeded",
                        "code": "batch_deadline_exceeded",
                        "retryable": true,
                        "limit": {"kind": "deadline", "limit": 5000, "used": 5000}
                    }
                }),
            ]
        } else {
            items
                .iter()
                .enumerate()
                .map(|(index, item)| {
                    let data = if item["kind"] == "search" {
                        json!({
                            "snapshot_id": snapshot,
                            "hits": [],
                            "next_offset": null,
                            "complete": true,
                            "truncated": false,
                            "candidate_files": 0,
                            "scanned_files": 0,
                            "full_scan": true
                        })
                    } else {
                        json!({"stub": true})
                    };
                    json!({
                        "index": index,
                        "kind": item["kind"],
                        "ok": true,
                        "data": data
                    })
                })
                .collect()
        };
        let requested = items.len();
        let failed = response_items
            .iter()
            .filter(|item| item["ok"] == false)
            .count();
        let successful = requested - failed;
        let complete = snapshot != "partial-pin";
        let partial_reason = if complete {
            Value::Null
        } else {
            json!("deadline")
        };
        let limit_status = if complete {
            json!({"hit": false, "kind": null, "limit": null, "used": null})
        } else {
            json!({"hit": true, "kind": "deadline", "limit": 5000, "used": 5000})
        };
        let response = json!({
            "schema_version": 1,
            "snapshot_id": snapshot,
            "items": response_items,
            "complete": complete,
            "partial_reason": partial_reason,
            "limit_status": limit_status,
            "response_bytes": 512,
            "work": {
                "items_requested": requested,
                "items_processed": requested,
                "successful_items": successful,
                "failed_items": failed,
                "skipped_items": 0,
                "file_items_ok": 0,
                "xref_items_ok": 0,
                "refs_items_ok": 0,
                "relationships_items_ok": 0,
                "search_items_ok": successful,
                "file_bytes_read": 0,
                "budget": {
                    "items": 16,
                    "request_bytes": 262144,
                    "response_bytes": 2097152,
                    "work_file_bytes": 8388608,
                    "deadline_ms": 5000
                }
            }
        });
        mock_json_response(200, "OK", &response)
    });
    let binary = env!("CARGO_BIN_EXE_xref");
    let mut client = McpClient::start(binary, &mock.url());
    client.request(
        "initialize",
        json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "mcp-context-search-recorder", "version": "1.0"}
        }),
    );
    client.notify("notifications/initialized", json!({}));

    // Mixed five-kind batch with raw JSON UTF-8 query spaces/controls/Unicode:
    // exactly one POST, no GET /api/v1/search, query/limit forwarded unchanged.
    let raw_q = "  raw A&B+中文😀 %2B\n\tq";
    let mixed_items = vec![
        json!({"kind": "search", "q": raw_q, "limit": 7}),
        json!({"kind": "search", "q": "partial"}),
        json!({"kind": "file", "path": "demo.c"}),
        json!({"kind": "xref", "path": "demo.c", "line": 0, "character": 0}),
        json!({"kind": "refs", "symbol_id": 1, "limit": 2}),
        json!({"kind": "relationships", "symbol_id": 1, "direction": "outgoing"}),
    ];
    let mixed_args = json!({"snapshot_id": "mock-pin", "items": mixed_items});
    let mixed = client.call_tool("openxref_context", mixed_args.clone());
    assert_eq!(mixed["result"]["isError"], false, "{mixed}");
    let structured = &mixed["result"]["structuredContent"];
    assert_eq!(structured["requested"]["items"], mixed_args["items"]);
    assert_eq!(structured["provenance"]["endpoint"], "/api/v1/context");
    assert_eq!(
        structured["response"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["kind"].clone())
            .collect::<Vec<_>>(),
        vec![
            json!("search"),
            json!("search"),
            json!("file"),
            json!("xref"),
            json!("refs"),
            json!("relationships")
        ]
    );
    let text = mixed["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(text).unwrap(), *structured);
    let recorded = mock.requests();
    assert_eq!(recorded.len(), 1, "one batch call must be one POST only");
    assert_eq!(recorded[0].method, "POST");
    assert_eq!(recorded[0].target, "/api/v1/context");
    assert!(recorded[0]
        .headers
        .to_ascii_lowercase()
        .contains("content-type: application/json"));
    let sent: Value = serde_json::from_slice(&recorded[0].body).unwrap();
    assert_eq!(
        sent,
        json!({"snapshot_id": "mock-pin", "items": mixed_args["items"]})
    );
    let body_text = std::str::from_utf8(&recorded[0].body).unwrap();
    assert!(
        body_text.contains(&serde_json::to_string(raw_q).unwrap()),
        "raw q bytes must be forwarded as JSON UTF-8: {body_text}"
    );
    assert!(!body_text.contains("/api/v1/search"));
    assert_eq!(sent["items"][0]["q"], raw_q);
    assert_eq!(sent["items"][0]["limit"], 7);

    // Exact-path refs mode still parses/forwards sibling search items through
    // the same single POST.
    let exact_args = json!({
        "snapshot_id": "mock-pin",
        "items": [
            {"kind": "refs", "symbol_id": 1, "exact_path": "demo.c", "limit": 1},
            {"kind": "search", "q": "exact mix 中文", "limit": 2}
        ]
    });
    let exact = client.call_tool("openxref_context", exact_args.clone());
    assert_eq!(exact["result"]["isError"], false, "{exact}");
    assert_eq!(
        exact["result"]["structuredContent"]["requested"]["items"],
        exact_args["items"]
    );
    let recorded = mock.requests();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[1].method, "POST");
    assert_eq!(recorded[1].target, "/api/v1/context");
    let sent_exact: Value = serde_json::from_slice(&recorded[1].body).unwrap();
    assert_eq!(sent_exact, exact_args);

    // Typed HTTP 200 partial/deadline response passes through one POST: the
    // explicit search next_offset/complete=false and batch deadline error are
    // preserved and never trigger an automatic GET or retry.
    let partial_args = json!({
        "snapshot_id": "partial-pin",
        "items": [
            {"kind": "search", "q": "partial", "limit": 1},
            {"kind": "search", "q": "deadline", "limit": 1}
        ]
    });
    let partial = client.call_tool("openxref_context", partial_args);
    assert_eq!(partial["result"]["isError"], false, "{partial}");
    let partial_structured = &partial["result"]["structuredContent"];
    assert_eq!(partial_structured["response"]["complete"], false);
    assert_eq!(partial_structured["response"]["partial_reason"], "deadline");
    assert_eq!(
        partial_structured["response"]["limit_status"]["kind"],
        "deadline"
    );
    assert_eq!(
        partial_structured["response"]["items"][0]["data"]["next_offset"],
        1
    );
    assert_eq!(
        partial_structured["response"]["items"][0]["data"]["complete"],
        false
    );
    assert_eq!(
        partial_structured["response"]["items"][1]["error"]["code"],
        "batch_deadline_exceeded"
    );
    assert_eq!(
        partial_structured["response"]["items"][1]["error"]["limit"]["kind"],
        "deadline"
    );
    assert_eq!(partial_structured["limits"]["complete"], false);
    assert_eq!(partial_structured["limits"]["budget"]["deadline_ms"], 5000);
    let recorded = mock.requests();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[2].method, "POST");
    assert_eq!(recorded[2].target, "/api/v1/context");
    assert!(recorded
        .iter()
        .all(|request| request.method == "POST" && request.target == "/api/v1/context"));

    // Wrong pin is forwarded once and preserved as batch-level typed 409 with
    // re-pin hint; no retry and no fallback GET.
    let blocked_args = json!({
        "snapshot_id": "blocked-pin",
        "items": [{"kind": "search", "q": "needle", "limit": 1}]
    });
    let blocked = client.call_tool("openxref_context", blocked_args);
    assert_eq!(blocked["result"]["isError"], true, "{blocked}");
    assert_eq!(
        blocked["result"]["structuredContent"],
        json!({
            "error": "snapshot mismatch: blocked-pin is not loaded",
            "code": "snapshot_mismatch",
            "retryable": false
        })
    );
    assert_eq!(blocked["result"]["_meta"]["http_status"], 409);
    assert!(blocked["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));
    let recorded = mock.requests();
    assert_eq!(recorded.len(), 4);
    assert_eq!(recorded[3].method, "POST");
    assert_eq!(recorded[3].target, "/api/v1/context");

    // 256 KiB request cap: oversized search q is rejected locally with the
    // same typed 413 envelope as HTTP before opening a backend connection.
    let oversized_args = json!({
        "snapshot_id": "mock-pin",
        "items": [{"kind": "search", "q": "x".repeat(260 * 1024)}]
    });
    assert!(serde_json::to_vec(&oversized_args).unwrap().len() > 256 * 1024);
    let oversized = client.call_tool("openxref_context", oversized_args);
    assert_eq!(oversized["result"]["isError"], true, "{oversized}");
    assert_eq!(
        oversized["result"]["structuredContent"],
        json!({
            "error": "context request body exceeds 262144 bytes; no items were read",
            "code": "request_too_large",
            "retryable": false
        })
    );
    assert_eq!(oversized["result"]["_meta"]["http_status"], 413);
    assert_eq!(mock.requests().len(), 4, "oversized body must not be sent");

    // Local schema/serde structural errors reject the whole batch with typed
    // 400 before any backend request; integer 0/>200 and empty/invalid q stay
    // HTTP 200 item-local errors (covered by real TCP tests).
    let huge_limit: Value = serde_json::from_str("18446744073709551616").unwrap();
    for invalid in [
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "search"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "search", "q": null}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "search", "q": 1}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "search", "q": true}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "search", "q": ["needle"]}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "search", "q": {"x": "y"}}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "search", "q": "needle", "limit": -1}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "search", "q": "needle", "limit": 1.5}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "search", "q": "needle", "limit": "10"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "search", "q": "needle", "limit": true}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "search", "q": "needle", "limit": []}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "search", "q": "needle", "limit": {}}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "search", "q": "needle", "limit": huge_limit}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "search", "q": "needle", "snapshot_id": "mock-pin"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "search", "q": "needle", "root": "/tmp"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "search", "q": "needle", "offset": 1}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "search", "q": "needle", "cursor": "x"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "search", "q": "needle", "origin": "A"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "search", "q": "needle", "extra": 1}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "search", "q": "needle", "start_line": 0}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"q": "needle"}]}),
    ] {
        let result = client.call_tool("openxref_context", invalid.clone());
        assert_eq!(result["result"]["isError"], true, "{invalid}: {result}");
        let error = &result["result"]["structuredContent"];
        assert_eq!(error["code"], "bad_request", "{invalid}: {result}");
        assert_eq!(error["retryable"], false, "{invalid}: {result}");
        assert!(error.get("response").is_none(), "{invalid}: {result}");
        assert_eq!(
            result["result"]["_meta"]["http_status"], 400,
            "{invalid}: {result}"
        );
    }
    assert_eq!(
        mock.requests().len(),
        4,
        "local schema errors must not reach the backend"
    );
    let (stdout, stderr) = client.finish();
    assert!(!stdout.is_empty());
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    drop(mock);
}

fn mock_context_search_hit(path: &str) -> Value {
    json!({
        "path": path,
        "kind": "match",
        "text": "needle",
        "start_byte": 0,
        "end_byte": 6,
        "start_line": 0,
        "start_character": 0,
        "end_line": 0,
        "end_character": 6,
        "highlight_start": 0,
        "highlight_end": 6,
    })
}

#[test]
fn mcp_stdio_context_search_mount_schema_binding_parsers_and_errors() {
    let mock = MockBackend::start(|request| {
        assert_eq!(request.method, "POST");
        assert_eq!(request.target, "/api/v1/context");
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let snapshot = body["snapshot_id"].as_str().unwrap_or("");
        if snapshot == "old-server-pin" {
            return mock_json_response(
                400,
                "Bad Request",
                &json!({
                    "error": "unknown field `mount`",
                    "code": "bad_request",
                    "retryable": false
                }),
            );
        }
        if snapshot == "blocked-pin" {
            return mock_json_response(
                409,
                "Conflict",
                &json!({
                    "error": "snapshot mismatch: blocked-pin is not loaded",
                    "code": "snapshot_mismatch",
                    "retryable": false
                }),
            );
        }
        let items = body["items"].as_array().cloned().unwrap_or_default();
        let mut response_items = Vec::with_capacity(items.len());
        let mut search_items_ok = 0u64;
        let mut skipped_items = 0u64;
        let mut batch_limit_hit = false;
        let mut batch_deadline_hit = false;
        for (index, item) in items.iter().enumerate() {
            let kind = item["kind"].as_str().unwrap_or("");
            if kind != "search" {
                if kind == "file"
                    && matches!(
                        item["path"].as_str(),
                        Some("reverse_unrequested_hit" | "reverse_unrequested_empty")
                    )
                {
                    let mut data = mock_scoped_search_response(snapshot, "a");
                    if item["path"].as_str() == Some("reverse_unrequested_empty") {
                        data["hits"] = json!([]);
                        data["candidate_files"] = json!(0);
                        data["scanned_files"] = json!(0);
                        data["full_scan"] = json!(true);
                    }
                    response_items.push(json!({
                        "index": index,
                        "kind": "search",
                        "ok": true,
                        "data": data
                    }));
                    continue;
                }
                response_items.push(json!({
                    "index": index,
                    "kind": kind,
                    "ok": true,
                    "data": {"stub": true}
                }));
                continue;
            }
            let q = item["q"].as_str().unwrap_or("");
            let mount = item.get("mount").and_then(Value::as_str);
            let malformed_error = match q {
                "error_empty_object" => Some(json!({})),
                "error_missing_error" => Some(json!({"code": "bad_request", "retryable": false})),
                "error_missing_code" => Some(json!({"error": "x", "retryable": false})),
                "error_missing_retryable" => Some(json!({"error": "x", "code": "bad_request"})),
                "error_wrong_error_type" => {
                    Some(json!({"error": 1, "code": "bad_request", "retryable": false}))
                }
                "error_bad_code" => {
                    Some(json!({"error": "x", "code": "unknown_code", "retryable": false}))
                }
                "error_bad_retryable" => {
                    Some(json!({"error": "x", "code": "bad_request", "retryable": "false"}))
                }
                "error_extra_field" => Some(
                    json!({"error": "x", "code": "bad_request", "retryable": false, "extra": 1}),
                ),
                "error_limit_wrong_type" => Some(
                    json!({"error": "x", "code": "bad_request", "retryable": false, "limit": []}),
                ),
                "error_limit_missing_fields" => Some(json!({
                    "error": "x",
                    "code": "batch_limit_exceeded",
                    "retryable": false,
                    "limit": {"kind": "request_work_bytes"}
                })),
                "error_limit_extra_field" => Some(json!({
                    "error": "x",
                    "code": "batch_limit_exceeded",
                    "retryable": false,
                    "limit": {"kind": "request_work_bytes", "limit": 1, "used": 0, "extra": 1}
                })),
                "error_limit_wrong_kind" => Some(json!({
                    "error": "x",
                    "code": "batch_limit_exceeded",
                    "retryable": false,
                    "limit": {"kind": "deadline", "limit": 5000, "used": 0}
                })),
                "error_limit_retryable" => Some(json!({
                    "error": "x",
                    "code": "batch_limit_exceeded",
                    "retryable": true,
                    "limit": {"kind": "request_work_bytes", "limit": 1, "used": 0}
                })),
                "error_limit_missing" => {
                    Some(json!({"error": "x", "code": "batch_limit_exceeded", "retryable": false}))
                }
                "error_limit_negative" => Some(json!({
                    "error": "x",
                    "code": "bad_request",
                    "retryable": false,
                    "limit": {"kind": "deadline", "limit": -1, "used": 0}
                })),
                "error_limit_float" => Some(json!({
                    "error": "x",
                    "code": "bad_request",
                    "retryable": false,
                    "limit": {"kind": "deadline", "limit": 1.5, "used": 0}
                })),
                "error_deadline_retryable" => Some(json!({
                    "error": "x",
                    "code": "batch_deadline_exceeded",
                    "retryable": false,
                    "limit": {"kind": "deadline", "limit": 5000, "used": 0}
                })),
                "error_deadline_wrong_kind" => Some(json!({
                    "error": "x",
                    "code": "batch_deadline_exceeded",
                    "retryable": true,
                    "limit": {"kind": "request_work_bytes", "limit": 5000, "used": 0}
                })),
                "error_deadline_limit_zero" => Some(json!({
                    "error": "x",
                    "code": "batch_deadline_exceeded",
                    "retryable": true,
                    "limit": {"kind": "deadline", "limit": 0, "used": 0}
                })),
                "error_deadline_missing_limit" => Some(
                    json!({"error": "x", "code": "batch_deadline_exceeded", "retryable": true}),
                ),
                _ => None,
            };
            if let Some(error) = malformed_error {
                response_items.push(json!({
                    "index": index,
                    "kind": "search",
                    "ok": false,
                    "error": error
                }));
                continue;
            }
            if q == "item_error" {
                let code = match mount {
                    Some("") => "bad_request",
                    Some("unknown") => "not_found",
                    _ => "mount_search_catalog_unavailable",
                };
                response_items.push(json!({
                    "index": index,
                    "kind": "search",
                    "ok": false,
                    "error": {
                        "error": "item-local search mount/query error",
                        "code": code,
                        "retryable": false
                    }
                }));
                continue;
            }
            if q == "deadline_error" {
                batch_deadline_hit = true;
                response_items.push(json!({
                    "index": index,
                    "kind": "search",
                    "ok": false,
                    "error": {
                        "error": "context batch deadline exceeded",
                        "code": "batch_deadline_exceeded",
                        "retryable": true,
                        "limit": {"kind": "deadline", "limit": 5000, "used": 5000}
                    }
                }));
                continue;
            }
            if q == "batch_limit_error" {
                batch_limit_hit = true;
                response_items.push(json!({
                    "index": index,
                    "kind": "search",
                    "ok": false,
                    "error": {
                        "error": "cumulative actual source-file read work budget exceeded before reading a required file",
                        "code": "batch_limit_exceeded",
                        "retryable": false,
                        "limit": {"kind": "request_work_bytes", "limit": 8388608, "used": 8388608}
                    }
                }));
                continue;
            }
            if q == "skipped" {
                skipped_items += 1;
                batch_limit_hit = true;
                response_items.push(json!({
                    "index": index,
                    "kind": "search",
                    "ok": false,
                    "error": {
                        "error": "item was not processed because an earlier item exhausted the shared batch budget",
                        "code": "batch_limit_exceeded",
                        "retryable": false,
                        "limit": {"kind": "request_work_bytes", "limit": 8388608, "used": 8388608}
                    }
                }));
                continue;
            }
            if q == "error_with_data" {
                response_items.push(json!({
                    "index": index,
                    "kind": "search",
                    "ok": false,
                    "data": {"snapshot_id": snapshot},
                    "error": {
                        "error": "item error",
                        "code": "bad_request",
                        "retryable": false
                    }
                }));
                continue;
            }
            let empty = q == "empty" || q.starts_with("empty") || q.contains("_empty");
            let hit_path = match mount {
                Some(mount) => format!("{mount}/src/a.c"),
                None => "src/a.c".to_string(),
            };
            let hit = mock_context_search_hit(&hit_path);
            let mut data = json!({
                "snapshot_id": snapshot,
                "hits": if empty { json!([]) } else { json!([hit.clone()]) },
                "next_offset": Value::Null,
                "complete": true,
                "truncated": false,
                "candidate_files": if empty { 0 } else { 1 },
                "scanned_files": if empty { 0 } else { 1 },
                "full_scan": false
            });
            if let Some(mount) = mount {
                data["mount"] = json!(mount);
            }
            match q {
                "old8_hit" | "old8_empty" | "missing_mount_hit" | "missing_mount_empty" => {
                    data.as_object_mut().unwrap().remove("mount");
                }
                "null_mount_hit" | "null_mount_empty" => {
                    data["mount"] = Value::Null;
                }
                "wrong_mount_hit" | "wrong_mount_empty" => {
                    data["mount"] = json!("b");
                }
                "wrong_pin_hit"
                | "wrong_pin_empty"
                | "unscoped_wrong_pin_hit"
                | "unscoped_wrong_pin_empty" => {
                    data["snapshot_id"] = json!("other-pin");
                }
                "extra_top_hit"
                | "extra_top_empty"
                | "unscoped_extra_hit"
                | "unscoped_extra_empty" => {
                    data["extra"] = json!(true);
                }
                "missing_field_hit" | "missing_field_empty" => {
                    data.as_object_mut().unwrap().remove("full_scan");
                }
                "unscoped_scoped9_hit" | "unscoped_scoped9_empty" => {
                    data["mount"] = json!("a");
                }
                "hits_not_array" => {
                    data["hits"] = json!({});
                }
                "hit_extra_hit" => {
                    data["hits"][0]["extra"] = json!(true);
                }
                "hit_missing_hit" => {
                    data["hits"][0]
                        .as_object_mut()
                        .unwrap()
                        .remove("highlight_start");
                }
                "hit_bad_path" => {
                    data["hits"][0]["path"] = json!(7);
                }
                "hit_bad_kind" => {
                    data["hits"][0]["kind"] = Value::Null;
                }
                "hit_bad_text" => {
                    data["hits"][0]["text"] = json!([]);
                }
                "hit_bad_coord_negative" => {
                    data["hits"][0]["start_byte"] = json!(-1);
                }
                "hit_bad_coord_float" => {
                    data["hits"][0]["end_byte"] = json!(7.5);
                }
                "hit_bad_coord_string" => {
                    data["hits"][0]["start_line"] = json!("0");
                }
                "hit_bad_coord_null" => {
                    data["hits"][0]["start_character"] = Value::Null;
                }
                "hit_bad_highlight_negative" => {
                    data["hits"][0]["highlight_start"] = json!(-1);
                }
                "hit_bad_highlight_string" => {
                    data["hits"][0]["highlight_end"] = json!("7");
                }
                "neighbor_path" => {
                    let mount = mount.unwrap_or("a");
                    data["hits"] = json!([mock_context_search_hit(&format!("{mount}2/src/a.c"))]);
                }
                "hits_over_limit" => {
                    data["hits"] = json!([hit, mock_context_search_hit(&hit_path)]);
                }
                "complete_true_truncated_true" => {
                    data["truncated"] = json!(true);
                }
                "complete_true_next_numeric" => {
                    data["next_offset"] = json!(1);
                }
                "next_wrong_value" => {
                    data["complete"] = json!(false);
                    data["truncated"] = json!(false);
                    data["next_offset"] = json!(2);
                }
                "empty_numeric_next" => {
                    data["complete"] = json!(false);
                    data["truncated"] = json!(false);
                    data["next_offset"] = json!(0);
                }
                "scanned_gt_candidate" => {
                    data["candidate_files"] = json!(1);
                    data["scanned_files"] = json!(2);
                }
                "hits_scanned_zero" => {
                    data["candidate_files"] = json!(1);
                    data["scanned_files"] = json!(0);
                }
                "candidate_negative" => {
                    data["candidate_files"] = json!(-1);
                }
                "full_scan_not_bool" => {
                    data["full_scan"] = json!("false");
                }
                "next_type_bad" => {
                    data["next_offset"] = json!("1");
                }
                "complete_not_bool" => {
                    data["complete"] = json!("true");
                }
                "truncated_not_bool" => {
                    data["truncated"] = json!(0);
                }
                "partial_scoped" => {
                    data["hits"] = json!([mock_context_search_hit(&hit_path)]);
                    data["complete"] = json!(false);
                    data["truncated"] = json!(true);
                    data["next_offset"] = json!(1);
                    data["candidate_files"] = json!(1);
                    data["scanned_files"] = json!(1);
                }
                _ => {}
            }
            match q {
                "wrong_index" => {
                    response_items.push(json!({
                        "index": index + 1,
                        "kind": "search",
                        "ok": true,
                        "data": data
                    }));
                    continue;
                }
                "wrong_kind" => {
                    response_items.push(json!({
                        "index": index,
                        "kind": "file",
                        "ok": true,
                        "data": data
                    }));
                    continue;
                }
                "ok_missing" => {
                    response_items.push(json!({
                        "index": index,
                        "kind": "search",
                        "data": data
                    }));
                    continue;
                }
                "ok_wrong_type" => {
                    response_items.push(json!({
                        "index": index,
                        "kind": "search",
                        "ok": "true",
                        "data": data
                    }));
                    continue;
                }
                "data_not_object" => {
                    response_items.push(json!({
                        "index": index,
                        "kind": "search",
                        "ok": true,
                        "data": Value::Null
                    }));
                    continue;
                }
                _ => {}
            }
            search_items_ok += 1;
            response_items.push(json!({
                "index": index,
                "kind": "search",
                "ok": true,
                "data": data
            }));
        }
        let requested = items.len() as u64;
        let failed = response_items
            .iter()
            .filter(|item| item["ok"] == false)
            .count() as u64;
        let successful = requested - failed;
        let complete = !batch_limit_hit && !batch_deadline_hit;
        let partial_reason = if batch_deadline_hit {
            json!("deadline")
        } else if batch_limit_hit {
            json!("request_work_bytes")
        } else {
            Value::Null
        };
        let limit_status = if batch_deadline_hit {
            json!({"hit": true, "kind": "deadline", "limit": 5000, "used": 5000})
        } else if batch_limit_hit {
            json!({"hit": true, "kind": "request_work_bytes", "limit": 8388608, "used": 8388608})
        } else {
            json!({"hit": false, "kind": null, "limit": null, "used": null})
        };
        let response = json!({
            "schema_version": 1,
            "snapshot_id": snapshot,
            "items": response_items,
            "complete": complete,
            "partial_reason": partial_reason,
            "limit_status": limit_status,
            "response_bytes": 512,
            "work": {
                "items_requested": requested,
                "items_processed": requested - skipped_items,
                "successful_items": successful,
                "failed_items": failed,
                "skipped_items": skipped_items,
                "file_items_ok": 0,
                "xref_items_ok": 0,
                "refs_items_ok": 0,
                "relationships_items_ok": 0,
                "search_items_ok": search_items_ok,
                "file_bytes_read": 12345,
                "budget": {
                    "items": 16,
                    "request_bytes": 262144,
                    "response_bytes": 2097152,
                    "work_file_bytes": 8388608,
                    "deadline_ms": 5000
                }
            }
        });
        mock_json_response(200, "OK", &response)
    });
    let binary = env!("CARGO_BIN_EXE_xref");
    let mut client = McpClient::start(binary, &mock.url());
    let init = client.request(
        "initialize",
        json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "mcp-context-search-mount-mock", "version": "1.0"}
        }),
    );
    let instructions = init["result"]["instructions"].as_str().unwrap();
    for needle in [
        "openxref_context",
        "optional omitted-only literal string mount",
        "strict nine-field",
        "strict legacy eight-field",
        "index/kind/pin",
        "old server whole-batch 400",
    ] {
        assert!(instructions.contains(needle), "{needle}: {instructions}");
    }
    client.notify("notifications/initialized", json!({}));

    let listed = client.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 29);
    let context_tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_context")
        .unwrap();
    let branches = context_tool["inputSchema"]["properties"]["items"]["items"]["oneOf"]
        .as_array()
        .unwrap();
    assert_eq!(branches.len(), 8);
    let search_branch = branches
        .iter()
        .find(|branch| branch["properties"]["kind"]["const"] == "search")
        .unwrap();
    assert_eq!(search_branch["required"], json!(["kind", "q"]));
    assert_eq!(search_branch["additionalProperties"], false);
    assert_eq!(search_branch["properties"]["mount"]["type"], "string");
    assert!(search_branch["properties"]["mount"]
        .get("minLength")
        .is_none());
    assert!(search_branch["properties"]["mount"]
        .get("maxLength")
        .is_none());
    let context_description = context_tool["description"].as_str().unwrap();
    for needle in [
        "optional omitted-only literal string mount",
        "strict legacy eight-field",
        "closed nine-field",
        "index/kind/pin",
        "zero backend request",
        "no second request",
    ] {
        assert!(
            context_description.contains(needle),
            "{needle}: {context_description}"
        );
    }

    // Local structural errors are identical for the normal strict parser and
    // the exact_path raw-forwarding parser, always typed 400 with zero POSTs.
    let huge_limit: Value = serde_json::from_str("18446744073709551616").unwrap();
    let invalid_search_items = [
        json!({"kind": "search", "q": "needle", "mount": null}),
        json!({"kind": "search", "q": "needle", "mount": true}),
        json!({"kind": "search", "q": "needle", "mount": 7}),
        json!({"kind": "search", "q": "needle", "mount": 1.5}),
        json!({"kind": "search", "q": "needle", "mount": []}),
        json!({"kind": "search", "q": "needle", "mount": {}}),
        json!({"kind": "search", "q": "needle", "mount": "a", "offset": 1}),
        json!({"kind": "search", "q": "needle", "mount": "a", "cursor": "x"}),
        json!({"kind": "search", "q": "needle", "mount": "a", "snapshot_id": "mock-pin"}),
        json!({"kind": "search", "q": "needle", "mount": "a", "root": "/tmp"}),
        json!({"kind": "search", "q": "needle", "mount": "a", "pin": "mock-pin"}),
        json!({"kind": "search", "q": "needle", "mount": "a", "extra": 1}),
        json!({"kind": "search", "q": "needle", "mount": "a", "limit": -1}),
        json!({"kind": "search", "q": "needle", "mount": "a", "limit": huge_limit}),
        json!({"kind": "search", "q": null, "mount": "a"}),
    ];
    for invalid_item in &invalid_search_items {
        for batch in [
            json!({"snapshot_id": "mock-pin", "items": [invalid_item]}),
            json!({
                "snapshot_id": "mock-pin",
                "items": [
                    {"kind": "refs", "symbol_id": 1, "exact_path": "src/a.c", "cursor": "refs1:raw"},
                    invalid_item
                ]
            }),
        ] {
            let result = client.call_tool("openxref_context", batch.clone());
            assert_eq!(result["result"]["isError"], true, "{batch}: {result}");
            let error = &result["result"]["structuredContent"];
            assert_eq!(error["code"], "bad_request", "{batch}: {result}");
            assert_eq!(error["retryable"], false, "{batch}: {result}");
            assert!(error.get("response").is_none(), "{batch}: {result}");
            assert_eq!(
                result["result"]["_meta"]["http_status"], 400,
                "{batch}: {result}"
            );
        }
    }
    assert!(
        mock.requests().is_empty(),
        "local structural mount errors must send zero POSTs"
    );

    // Valid mixed scoped/unscoped batch: one POST, raw mount strings forwarded
    // byte-literally (NFC/NFD/space/+/%2B/%/empty), item-local errors preserve
    // siblings, empty/partial scoped success validated, work/budget preserved.
    let special_nfc = "z café+100% 空格";
    let special_nfd = "z cafe\u{0301}+50% 空格";
    let special_encoded = "z %2B+ 空格";
    let mixed_args = json!({
        "snapshot_id": "mock-pin",
        "items": [
            {"kind": "search", "q": "valid_unscoped_hit", "limit": 2},
            {"kind": "search", "q": "valid_scoped_hit", "limit": 2, "mount": "a"},
            {"kind": "search", "q": "empty", "mount": special_nfc},
            {"kind": "search", "q": "empty", "mount": special_nfd},
            {"kind": "search", "q": "item_error", "mount": ""},
            {"kind": "search", "q": "item_error", "mount": "unknown"},
            {"kind": "search", "q": "partial_scoped", "limit": 1, "mount": "a"},
            {"kind": "file", "path": "src/a.c"},
            {"kind": "search", "q": "empty", "mount": special_encoded}
        ]
    });
    let mixed = client.call_tool("openxref_context", mixed_args.clone());
    assert_eq!(mixed["result"]["isError"], false, "{mixed}");
    let requests = mock.requests();
    assert_eq!(requests.len(), 1, "valid batch must be exactly one POST");
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].target, "/api/v1/context");
    assert!(requests[0]
        .headers
        .to_ascii_lowercase()
        .contains("content-type: application/json"));
    let content_length = requests[0]
        .headers
        .split("\r\n")
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.trim().eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap();
    assert_eq!(content_length, requests[0].body.len());
    assert_eq!(
        serde_json::from_slice::<Value>(&requests[0].body).unwrap(),
        mixed_args
    );
    let body_text = std::str::from_utf8(&requests[0].body).unwrap();
    for literal in [special_nfc, special_nfd, special_encoded] {
        assert!(
            body_text.contains(&serde_json::to_string(literal).unwrap()),
            "{literal}: {body_text}"
        );
    }
    assert!(body_text.contains(r#""mount":"""#), "{body_text}");
    let structured = &mixed["result"]["structuredContent"];
    assert_eq!(structured["requested"]["items"], mixed_args["items"]);
    assert_eq!(structured["provenance"]["endpoint"], "/api/v1/context");
    assert_eq!(structured["provenance"]["snapshot_id"], "mock-pin");
    assert_eq!(structured["limits"]["complete"], true);
    assert_eq!(structured["limits"]["file_bytes_read"], 12345);
    assert_eq!(
        structured["limits"]["budget"]["work_file_bytes"],
        8 * 1024 * 1024
    );
    let out = structured["response"]["items"].as_array().unwrap();
    assert_eq!(out.len(), 9);
    assert_eq!(out[0]["data"].as_object().unwrap().len(), 8);
    assert!(out[0]["data"].get("mount").is_none());
    assert_eq!(out[1]["data"].as_object().unwrap().len(), 9);
    assert_eq!(out[1]["data"]["mount"], "a");
    assert_eq!(out[2]["data"]["hits"], json!([]));
    assert_eq!(out[2]["data"]["mount"], special_nfc);
    assert_eq!(out[3]["data"]["hits"], json!([]));
    assert_eq!(out[3]["data"]["mount"], special_nfd);
    assert_eq!(out[4]["ok"], false);
    assert_eq!(out[4]["error"]["code"], "bad_request");
    assert!(out[4].get("data").is_none());
    assert_eq!(out[5]["ok"], false);
    assert_eq!(out[5]["error"]["code"], "not_found");
    assert!(out[5].get("data").is_none());
    assert_eq!(out[6]["data"]["complete"], false);
    assert_eq!(out[6]["data"]["truncated"], true);
    assert_eq!(out[6]["data"]["next_offset"], 1);
    assert_eq!(out[6]["data"]["mount"], "a");
    assert_eq!(out[8]["data"]["mount"], special_encoded);
    assert_eq!(structured["response"]["work"]["search_items_ok"], 6);
    assert_eq!(structured["limits"]["successful_items"], 7);
    assert_eq!(structured["limits"]["failed_items"], 2);
    assert_eq!(structured["limits"]["items_requested"], 9);
    assert_eq!(structured["limits"]["response_bytes"], 512);
    let text = mixed["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(text).unwrap(), *structured);

    // Exact_path raw-forwarding parser accepts valid scoped/unscoped search
    // items, existing exact cursor and large signed i64 siblings in one POST.
    let big_positive = 9_007_199_254_740_993i64;
    let exact_args = json!({
        "snapshot_id": "mock-pin",
        "items": [
            {
                "kind": "refs",
                "symbol_id": big_positive,
                "exact_path": "src/a.c",
                "limit": 1,
                "cursor": "refs1:raw-token"
            },
            {"kind": "search", "q": "valid_scoped_hit", "limit": 2, "mount": special_nfd},
            {"kind": "search", "q": "valid_unscoped_hit"},
            {"kind": "symbol_location", "symbol_id": i64::MIN},
            {"kind": "symbol_location", "symbol_id": i64::MAX}
        ]
    });
    let before = mock.requests().len();
    let exact = client.call_tool("openxref_context", exact_args.clone());
    assert_eq!(exact["result"]["isError"], false, "{exact}");
    let requests = mock.requests();
    assert_eq!(requests.len(), before + 1);
    assert_eq!(requests.last().unwrap().method, "POST");
    assert_eq!(requests.last().unwrap().target, "/api/v1/context");
    assert_eq!(
        serde_json::from_slice::<Value>(&requests.last().unwrap().body).unwrap(),
        exact_args
    );
    let exact_body = std::str::from_utf8(&requests.last().unwrap().body).unwrap();
    for raw in [
        "\"cursor\":\"refs1:raw-token\"",
        "-9223372036854775808",
        "9223372036854775807",
    ] {
        assert!(exact_body.contains(raw), "{raw}: {exact_body}");
    }
    assert_eq!(
        exact["result"]["structuredContent"]["requested"]["items"],
        exact_args["items"]
    );

    // Synthetic response shape negatives for both normal hit and empty hit:
    // request/response index/kind/pin/mount/shape must bind fail-closed with
    // exactly one POST and no retry/fallback.
    for (q, expected_code, expected_status) in [
        ("old8_hit", "internal", None),
        ("old8_empty", "internal", None),
        ("missing_mount_hit", "internal", None),
        ("missing_mount_empty", "internal", None),
        ("null_mount_hit", "internal", None),
        ("null_mount_empty", "internal", None),
        ("wrong_mount_hit", "internal", None),
        ("wrong_mount_empty", "internal", None),
        ("wrong_pin_hit", "snapshot_mismatch", Some(409)),
        ("wrong_pin_empty", "snapshot_mismatch", Some(409)),
        ("extra_top_hit", "internal", None),
        ("extra_top_empty", "internal", None),
        ("missing_field_hit", "internal", None),
        ("missing_field_empty", "internal", None),
        ("hits_not_array", "internal", None),
        ("hit_extra_hit", "internal", None),
        ("hit_missing_hit", "internal", None),
        ("hit_bad_path", "internal", None),
        ("hit_bad_kind", "internal", None),
        ("hit_bad_text", "internal", None),
        ("hit_bad_coord_negative", "internal", None),
        ("hit_bad_coord_float", "internal", None),
        ("hit_bad_coord_string", "internal", None),
        ("hit_bad_coord_null", "internal", None),
        ("hit_bad_highlight_negative", "internal", None),
        ("hit_bad_highlight_string", "internal", None),
        ("neighbor_path", "internal", None),
        ("hits_over_limit", "internal", None),
        ("complete_true_truncated_true", "internal", None),
        ("complete_true_next_numeric", "internal", None),
        ("next_wrong_value", "internal", None),
        ("empty_numeric_next", "internal", None),
        ("scanned_gt_candidate", "internal", None),
        ("hits_scanned_zero", "internal", None),
        ("candidate_negative", "internal", None),
        ("full_scan_not_bool", "internal", None),
        ("next_type_bad", "internal", None),
        ("complete_not_bool", "internal", None),
        ("truncated_not_bool", "internal", None),
        ("wrong_index", "internal", None),
        ("wrong_kind", "internal", None),
        ("ok_missing", "internal", None),
        ("ok_wrong_type", "internal", None),
        ("data_not_object", "internal", None),
        ("error_with_data", "internal", None),
    ] {
        let args = json!({
            "snapshot_id": "mock-pin",
            "items": [{
                "kind": "search",
                "q": q,
                "limit": 1,
                "mount": "a"
            }]
        });
        let before = mock.requests().len();
        let result = client.call_tool("openxref_context", args);
        assert_eq!(result["result"]["isError"], true, "{q}: {result}");
        assert_eq!(
            mock.requests().len(),
            before + 1,
            "{q}: exactly one POST and no retry"
        );
        let error = &result["result"]["structuredContent"];
        assert_eq!(error["code"], expected_code, "{q}: {result}");
        assert_eq!(error["retryable"], false, "{q}: {result}");
        assert!(error.get("response").is_none(), "{q}: {result}");
        if let Some(status) = expected_status {
            assert_eq!(
                result["result"]["_meta"]["http_status"], status,
                "{q}: {result}"
            );
        }
        if expected_code == "snapshot_mismatch" {
            assert!(result["result"]["_meta"]["hint"]
                .as_str()
                .unwrap()
                .contains("re-pin"));
        }
        let message = error["error"].as_str().unwrap();
        assert!(
            !message.contains("/src/") && !message.contains("src/a.c"),
            "{q}: internal error must not echo response paths: {result}"
        );
    }

    // P2a symmetric search-involvement binding: a response search success at a
    // requested non-search slot (normal hit and empty hit, normal parser and
    // exact_path raw-forwarding parser) must fail closed as typed internal with
    // exactly one POST and no fallback; other-kind sibling pairs stay untouched.
    for path in ["reverse_unrequested_hit", "reverse_unrequested_empty"] {
        for items in [
            json!([
                {"kind": "search", "q": "valid_scoped_hit", "mount": "a"},
                {"kind": "file", "path": path}
            ]),
            json!([
                {"kind": "refs", "symbol_id": 1, "exact_path": "src/a.c"},
                {"kind": "file", "path": path}
            ]),
        ] {
            let before = mock.requests().len();
            let result = client.call_tool(
                "openxref_context",
                json!({"snapshot_id": "mock-pin", "items": items}),
            );
            assert_eq!(result["result"]["isError"], true, "{path}: {result}");
            assert_eq!(mock.requests().len(), before + 1, "{path}");
            let error = &result["result"]["structuredContent"];
            assert_eq!(error["code"], "internal", "{path}: {result}");
            assert_eq!(error["retryable"], false, "{path}: {result}");
            assert!(error.get("response").is_none(), "{path}: {result}");
        }
    }

    // P2b closed search item-error envelope validation: every malformed error
    // shape/type/code/limit/conditional combination fails closed as typed
    // internal with one POST; valid item-local errors and budget/deadline
    // errors remain pass-through and are exercised below.
    for q in [
        "error_empty_object",
        "error_missing_error",
        "error_missing_code",
        "error_missing_retryable",
        "error_wrong_error_type",
        "error_bad_code",
        "error_bad_retryable",
        "error_extra_field",
        "error_limit_wrong_type",
        "error_limit_missing_fields",
        "error_limit_extra_field",
        "error_limit_wrong_kind",
        "error_limit_retryable",
        "error_limit_missing",
        "error_limit_negative",
        "error_limit_float",
        "error_deadline_retryable",
        "error_deadline_wrong_kind",
        "error_deadline_limit_zero",
        "error_deadline_missing_limit",
    ] {
        let before = mock.requests().len();
        let result = client.call_tool(
            "openxref_context",
            json!({
                "snapshot_id": "mock-pin",
                "items": [{"kind": "search", "q": q, "mount": "a"}]
            }),
        );
        assert_eq!(result["result"]["isError"], true, "{q}: {result}");
        assert_eq!(mock.requests().len(), before + 1, "{q}");
        let error = &result["result"]["structuredContent"];
        assert_eq!(error["code"], "internal", "{q}: {result}");
        assert_eq!(error["retryable"], false, "{q}: {result}");
        assert!(error.get("response").is_none(), "{q}: {result}");
    }

    // Reverse trap and unscoped fails closed for both normal hit and empty hit:
    // a request without mount must require strict old eight-field data and can
    // never be upgraded to scoped success by a returned legal mount.
    for (q, expected_code, expected_status) in [
        ("unscoped_scoped9_hit", "internal", None),
        ("unscoped_scoped9_empty", "internal", None),
        ("unscoped_extra_hit", "internal", None),
        ("unscoped_extra_empty", "internal", None),
        ("unscoped_wrong_pin_hit", "snapshot_mismatch", Some(409)),
        ("unscoped_wrong_pin_empty", "snapshot_mismatch", Some(409)),
    ] {
        let args = json!({
            "snapshot_id": "mock-pin",
            "items": [{"kind": "search", "q": q, "limit": 2}]
        });
        let before = mock.requests().len();
        let result = client.call_tool("openxref_context", args);
        assert_eq!(result["result"]["isError"], true, "{q}: {result}");
        assert_eq!(mock.requests().len(), before + 1, "{q}");
        let error = &result["result"]["structuredContent"];
        assert_eq!(error["code"], expected_code, "{q}: {result}");
        assert_eq!(error["retryable"], false, "{q}: {result}");
        assert!(error.get("response").is_none(), "{q}: {result}");
        if let Some(status) = expected_status {
            assert_eq!(
                result["result"]["_meta"]["http_status"], status,
                "{q}: {result}"
            );
        }
    }

    // Structurally valid item-local errors (no data) and batch budget/skipped
    // partial envelope/work/response_bytes/search_items_ok pass through.
    let partial_args = json!({
        "snapshot_id": "mock-pin",
        "items": [
            {"kind": "search", "q": "valid_scoped_hit", "mount": "a"},
            {"kind": "search", "q": "batch_limit_error", "mount": "a"},
            {"kind": "search", "q": "skipped", "mount": "a"}
        ]
    });
    let before = mock.requests().len();
    let partial = client.call_tool("openxref_context", partial_args.clone());
    assert_eq!(partial["result"]["isError"], false, "{partial}");
    assert_eq!(mock.requests().len(), before + 1);
    let partial_structured = &partial["result"]["structuredContent"];
    let partial_response = &partial_structured["response"];
    assert_eq!(partial_response["complete"], false);
    assert_eq!(partial_response["partial_reason"], "request_work_bytes");
    assert_eq!(partial_response["limit_status"]["hit"], true);
    assert_eq!(
        partial_response["limit_status"]["kind"],
        "request_work_bytes"
    );
    assert_eq!(partial_response["response_bytes"], 512);
    assert_eq!(partial_response["items"][0]["ok"], true);
    assert_eq!(partial_response["items"][0]["data"]["mount"], "a");
    assert_eq!(partial_response["items"][1]["ok"], false);
    assert_eq!(
        partial_response["items"][1]["error"]["code"],
        "batch_limit_exceeded"
    );
    assert_eq!(
        partial_response["items"][1]["error"]["limit"]["used"],
        8 * 1024 * 1024
    );
    assert!(partial_response["items"][1].get("data").is_none());
    assert_eq!(partial_response["items"][2]["ok"], false);
    assert_eq!(
        partial_response["items"][2]["error"]["code"],
        "batch_limit_exceeded"
    );
    assert!(partial_response["items"][2]["error"]["error"]
        .as_str()
        .unwrap()
        .contains("not processed"));
    assert_eq!(partial_response["work"]["search_items_ok"], 1);
    assert_eq!(partial_response["work"]["skipped_items"], 1);
    assert_eq!(partial_response["work"]["successful_items"], 1);
    assert_eq!(partial_response["work"]["failed_items"], 2);
    assert_eq!(partial_structured["limits"]["complete"], false);
    assert_eq!(
        partial_structured["limits"]["limit_status"],
        partial_response["limit_status"]
    );
    assert_eq!(partial_structured["limits"]["file_bytes_read"], 12345);
    assert_eq!(
        partial_structured["limits"]["budget"],
        partial_response["work"]["budget"]
    );

    // Old server receiving the new scoped request returns a whole-batch typed
    // 400; preserve it directly with one POST and no downgrade/fallback.
    let before = mock.requests().len();
    let old_server = client.call_tool(
        "openxref_context",
        json!({
            "snapshot_id": "old-server-pin",
            "items": [{"kind": "search", "q": "needle", "mount": "a"}]
        }),
    );
    assert_eq!(mock.requests().len(), before + 1);
    assert_eq!(old_server["result"]["isError"], true, "{old_server}");
    assert_eq!(
        old_server["result"]["structuredContent"],
        json!({
            "error": "unknown field `mount`",
            "code": "bad_request",
            "retryable": false
        })
    );
    assert_eq!(old_server["result"]["_meta"]["http_status"], 400);
    assert_eq!(mock.requests().len(), before + 1);

    // Batch-level wrong pin remains typed 409 with re-pin hint and one POST.
    let before = mock.requests().len();
    let blocked = client.call_tool(
        "openxref_context",
        json!({
            "snapshot_id": "blocked-pin",
            "items": [{"kind": "search", "q": "needle", "mount": "a"}]
        }),
    );
    assert_eq!(mock.requests().len(), before + 1);
    assert_eq!(blocked["result"]["isError"], true, "{blocked}");
    assert_eq!(
        blocked["result"]["structuredContent"]["code"],
        "snapshot_mismatch"
    );
    assert_eq!(blocked["result"]["_meta"]["http_status"], 409);
    assert!(blocked["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));

    let (stdout, stderr) = client.finish();
    assert!(!stdout.is_empty());
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    drop(mock);
}

#[test]
fn mcp_stdio_context_symbol_location_mock_single_post_raw_signed_i64_and_local_zero_requests() {
    let mock = MockBackend::start(|request| {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let snapshot = body["snapshot_id"].as_str().unwrap_or("");
        if snapshot == "blocked-pin" {
            return mock_json_response(
                409,
                "Conflict",
                &json!({
                    "error": "snapshot mismatch: blocked-pin is not loaded",
                    "code": "snapshot_mismatch",
                    "retryable": false
                }),
            );
        }
        let items = body["items"].as_array().cloned().unwrap_or_default();
        let partial = snapshot == "partial-pin";
        let mut response_items = Vec::new();
        let mut symbol_location_ok = 0u64;
        for (index, item) in items.iter().enumerate() {
            let kind = item["kind"].as_str().unwrap_or("");
            if partial && index == 1 {
                response_items.push(json!({
                    "index": index,
                    "kind": kind,
                    "ok": false,
                    "error": {
                        "error": "context batch deadline exceeded",
                        "code": "batch_deadline_exceeded",
                        "retryable": true,
                        "limit": {"kind": "deadline", "limit": 5000, "used": 5000}
                    }
                }));
                continue;
            }
            match kind {
                "symbol_location" => {
                    let symbol_id = item["symbol_id"].as_i64().unwrap_or(0);
                    if symbol_id <= 0 {
                        response_items.push(json!({
                            "index": index,
                            "kind": kind,
                            "ok": false,
                            "error": {
                                "error": "symbol_id must be positive",
                                "code": "bad_request",
                                "retryable": false
                            }
                        }));
                    } else if symbol_id == i64::MAX {
                        response_items.push(json!({
                            "index": index,
                            "kind": kind,
                            "ok": false,
                            "error": {
                                "error": "symbol not found",
                                "code": "not_found",
                                "retryable": false
                            }
                        }));
                    } else {
                        symbol_location_ok += 1;
                        response_items.push(json!({
                            "index": index,
                            "kind": kind,
                            "ok": true,
                            "data": {
                                "snapshot_id": snapshot,
                                "symbol_id": symbol_id,
                                "name": format!("sym_{symbol_id}"),
                                "scheme": "l1",
                                "kind": "function",
                                "lang": "c",
                                "container": null,
                                "status": "located",
                                "location": {
                                    "location_id": 1,
                                    "path": "src/mock.c",
                                    "role": "definition",
                                    "start_byte": 10,
                                    "end_byte": 20,
                                    "line": 2,
                                    "col": 5,
                                    "end_line": 2,
                                    "end_col": 15
                                }
                            }
                        }));
                    }
                }
                other => {
                    let data = if other == "search" {
                        json!({
                            "snapshot_id": snapshot,
                            "hits": [],
                            "next_offset": null,
                            "complete": true,
                            "truncated": false,
                            "candidate_files": 0,
                            "scanned_files": 0,
                            "full_scan": true
                        })
                    } else {
                        json!({"stub": other})
                    };
                    response_items.push(json!({
                        "index": index,
                        "kind": other,
                        "ok": true,
                        "data": data
                    }));
                }
            }
        }
        let requested = items.len();
        let failed = response_items
            .iter()
            .filter(|item| item["ok"] == false)
            .count();
        let successful = requested - failed;
        let response = json!({
            "schema_version": 1,
            "snapshot_id": snapshot,
            "items": response_items,
            "complete": !partial,
            "partial_reason": if partial { json!("deadline") } else { Value::Null },
            "limit_status": if partial {
                json!({"hit": true, "kind": "deadline", "limit": 5000, "used": 5000})
            } else {
                json!({"hit": false, "kind": null, "limit": null, "used": null})
            },
            "response_bytes": 777,
            "work": {
                "items_requested": requested,
                "items_processed": requested,
                "successful_items": successful,
                "failed_items": failed,
                "skipped_items": 0,
                "file_items_ok": 0,
                "xref_items_ok": 0,
                "refs_items_ok": 0,
                "relationships_items_ok": 0,
                "search_items_ok": 0,
                "symbol_location_items_ok": symbol_location_ok,
                "file_bytes_read": 42,
                "budget": {
                    "items": 16,
                    "request_bytes": 262144,
                    "response_bytes": 2097152,
                    "work_file_bytes": 8388608,
                    "deadline_ms": 5000
                }
            }
        });
        mock_json_response(200, "OK", &response)
    });
    let binary = env!("CARGO_BIN_EXE_xref");
    let mut client = McpClient::start(binary, &mock.url());
    client.request(
        "initialize",
        json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "mcp-context-symbol-location-mock", "version": "1.0"}
        }),
    );
    client.notify("notifications/initialized", json!({}));
    assert!(
        mock.requests().is_empty(),
        "initialize must not touch backend"
    );

    let big_positive = 9_007_199_254_740_993i64;
    let big_negative = -9_007_199_254_740_993i64;
    let args = json!({
        "snapshot_id": "mock-pin",
        "items": [
            {"kind": "symbol_location", "symbol_id": i64::MIN},
            {"kind": "symbol_location", "symbol_id": -1},
            {"kind": "symbol_location", "symbol_id": 0},
            {"kind": "symbol_location", "symbol_id": 1},
            {"kind": "symbol_location", "symbol_id": big_positive},
            {"kind": "symbol_location", "symbol_id": i64::MAX},
            {"kind": "symbol_location", "symbol_id": big_negative},
            {"kind": "search", "q": "sibling", "limit": 3}
        ]
    });
    let result = client.call_tool("openxref_context", args.clone());
    assert_eq!(result["result"]["isError"], false, "{result}");
    let structured = &result["result"]["structuredContent"];
    assert_eq!(structured["requested"]["items"], args["items"]);
    assert_eq!(structured["provenance"]["endpoint"], "/api/v1/context");
    assert_eq!(structured["provenance"]["snapshot_id"], "mock-pin");
    assert_eq!(structured["limits"]["response_bytes"], 777);
    assert_eq!(structured["limits"]["file_bytes_read"], 42);
    assert_eq!(structured["limits"]["budget"]["deadline_ms"], 5000);
    let response_items = structured["response"]["items"].as_array().unwrap();
    assert_eq!(response_items.len(), 8);
    for index in [0usize, 1, 2, 6] {
        assert_eq!(response_items[index]["ok"], false);
        assert_eq!(response_items[index]["error"]["code"], "bad_request");
        assert_eq!(response_items[index]["error"]["retryable"], false);
        assert!(response_items[index].get("data").is_none());
    }
    for index in [3usize, 4, 7] {
        assert_eq!(
            response_items[index]["ok"], true,
            "{}",
            response_items[index]
        );
    }
    assert_eq!(response_items[3]["data"]["symbol_id"].as_i64(), Some(1));
    assert_eq!(
        response_items[4]["data"]["symbol_id"].as_i64(),
        Some(big_positive)
    );
    assert_eq!(
        response_items[5]["error"]["code"], "not_found",
        "{}",
        response_items[5]
    );
    assert_eq!(
        structured["response"]["work"]["symbol_location_items_ok"],
        2
    );
    assert_eq!(structured["response"]["work"]["successful_items"], 3);
    assert_eq!(structured["response"]["work"]["failed_items"], 5);
    let text = result["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(text).unwrap(), *structured);

    let recorded = mock.requests();
    assert_eq!(recorded.len(), 1, "valid batch must be one POST only");
    assert_eq!(recorded[0].method, "POST");
    assert_eq!(recorded[0].target, "/api/v1/context");
    assert!(recorded[0]
        .headers
        .to_ascii_lowercase()
        .contains("content-type: application/json"));
    let sent: Value = serde_json::from_slice(&recorded[0].body).unwrap();
    assert_eq!(sent, args);
    let body_text = std::str::from_utf8(&recorded[0].body).unwrap();
    for raw in [
        "-9223372036854775808",
        "-9007199254740993",
        "9007199254740993",
        "9223372036854775807",
    ] {
        assert!(
            body_text.contains(&format!("\"symbol_id\":{raw}")),
            "signed i64 {raw} must be forwarded as an exact JSON integer, not string/clamped/rounded: {body_text}"
        );
    }
    assert!(!body_text.contains("-9223372036854775808\""), "{body_text}");

    // Repeated workflow remains deterministic and always one POST per call.
    let repeat = client.call_tool("openxref_context", args.clone());
    assert_eq!(repeat["result"]["structuredContent"], *structured);
    let recorded = mock.requests();
    assert_eq!(recorded.len(), 2, "repeat must be exactly one new POST");
    assert_eq!(recorded[1].method, "POST");
    assert_eq!(recorded[1].target, "/api/v1/context");
    assert_eq!(
        serde_json::from_slice::<Value>(&recorded[1].body).unwrap(),
        args
    );

    // Existing exact_path refs special raw-forwarding branch also accepts the
    // sixth symbol_location item in the same single POST.
    let exact_args = json!({
        "snapshot_id": "mock-pin",
        "items": [
            {
                "kind": "refs",
                "symbol_id": big_positive,
                "exact_path": "src/mock.c",
                "limit": 1,
                "cursor": "refs1:raw-token"
            },
            {"kind": "symbol_location", "symbol_id": i64::MIN},
            {"kind": "symbol_location", "symbol_id": big_positive},
            {"kind": "search", "q": "exact 中文", "limit": 2}
        ]
    });
    let exact = client.call_tool("openxref_context", exact_args.clone());
    assert_eq!(exact["result"]["isError"], false, "{exact}");
    assert_eq!(
        exact["result"]["structuredContent"]["requested"]["items"],
        exact_args["items"]
    );
    let recorded = mock.requests();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[2].method, "POST");
    assert_eq!(recorded[2].target, "/api/v1/context");
    let sent_exact: Value = serde_json::from_slice(&recorded[2].body).unwrap();
    assert_eq!(sent_exact, exact_args);
    let exact_body = std::str::from_utf8(&recorded[2].body).unwrap();
    for raw in [
        "-9223372036854775808",
        "9007199254740993",
        "\"cursor\":\"refs1:raw-token\"",
    ] {
        assert!(
            exact_body.contains(raw),
            "{raw} must be forwarded verbatim: {exact_body}"
        );
    }

    // Typed deadline partial response is passed through with no retry/GET.
    let partial_args = json!({
        "snapshot_id": "partial-pin",
        "items": [
            {"kind": "symbol_location", "symbol_id": big_positive},
            {"kind": "symbol_location", "symbol_id": big_positive}
        ]
    });
    let partial = client.call_tool("openxref_context", partial_args);
    assert_eq!(partial["result"]["isError"], false, "{partial}");
    let partial_structured = &partial["result"]["structuredContent"];
    assert_eq!(partial_structured["response"]["complete"], false);
    assert_eq!(partial_structured["response"]["partial_reason"], "deadline");
    assert_eq!(
        partial_structured["response"]["items"][1]["error"]["code"],
        "batch_deadline_exceeded"
    );
    assert_eq!(
        partial_structured["response"]["items"][1]["error"]["limit"]["kind"],
        "deadline"
    );
    assert_eq!(partial_structured["limits"]["complete"], false);
    assert_eq!(
        partial_structured["limits"]["limit_status"]["kind"],
        "deadline"
    );
    assert_eq!(partial_structured["limits"]["response_bytes"], 777);
    let recorded = mock.requests();
    assert_eq!(recorded.len(), 4);
    assert_eq!(recorded[3].method, "POST");
    assert_eq!(recorded[3].target, "/api/v1/context");

    // Wrong pin: one POST, typed 409 snapshot_mismatch with re-pin hint, no retry.
    let blocked = client.call_tool(
        "openxref_context",
        json!({
            "snapshot_id": "blocked-pin",
            "items": [{"kind": "symbol_location", "symbol_id": i64::MAX}]
        }),
    );
    assert_eq!(blocked["result"]["isError"], true, "{blocked}");
    assert_eq!(
        blocked["result"]["structuredContent"],
        json!({
            "error": "snapshot mismatch: blocked-pin is not loaded",
            "code": "snapshot_mismatch",
            "retryable": false
        })
    );
    assert_eq!(blocked["result"]["_meta"]["http_status"], 409);
    assert!(blocked["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));
    let recorded = mock.requests();
    assert_eq!(recorded.len(), 5);
    assert_eq!(recorded[4].method, "POST");
    assert_eq!(recorded[4].target, "/api/v1/context");

    // Local closed schema/serde structural errors: typed 400 bad_request,
    // zero backend requests, no partial/fake success, and no sibling POST even
    // when mixed with exact_path refs.
    let raw_i64 = |raw: &str| -> Value { serde_json::from_str(raw).unwrap() };
    let local_cases = vec![
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_location"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_location", "symbol_id": "1"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_location", "symbol_id": 1.5}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_location", "symbol_id": 1.0}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_location", "symbol_id": true}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_location", "symbol_id": null}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_location", "symbol_id": [1]}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_location", "symbol_id": {"id": 1}}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_location", "symbol_id": raw_i64("9223372036854775808")}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_location", "symbol_id": raw_i64("-9223372036854775809")}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_location", "symbol_id": raw_i64("1e2")}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_location", "symbol_id": 1, "snapshot_id": "mock-pin"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_location", "symbol_id": 1, "root": "/tmp"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_location", "symbol_id": 1, "path": "a.c"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_location", "symbol_id": 1, "origin": "A"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_location", "symbol_id": 1, "offset": 0}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_location", "symbol_id": 1, "cursor": "x"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_location", "symbol_id": 1, "extra": 1}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_location_v2", "symbol_id": 1}]}),
        json!({"snapshot_id": "mock-pin", "items": [
            {"kind": "refs", "symbol_id": 1, "exact_path": "a.c", "cursor": "refs1:raw"},
            {"kind": "symbol_location"}
        ]}),
        json!({"snapshot_id": "mock-pin", "items": [
            {"kind": "symbol_location", "symbol_id": raw_i64("9223372036854775808")},
            {"kind": "file", "path": "a.c"}
        ]}),
    ];
    for invalid in local_cases {
        let result = client.call_tool("openxref_context", invalid.clone());
        assert_eq!(result["result"]["isError"], true, "{invalid}: {result}");
        let error = &result["result"]["structuredContent"];
        assert_eq!(error["code"], "bad_request", "{invalid}: {result}");
        assert_eq!(error["retryable"], false, "{invalid}: {result}");
        assert!(error.get("response").is_none(), "{invalid}: {result}");
        assert_eq!(
            result["result"]["_meta"]["http_status"], 400,
            "{invalid}: {result}"
        );
        let text = result["result"]["content"][0]["text"].as_str().unwrap();
        assert_eq!(serde_json::from_str::<Value>(text).unwrap(), *error);
    }
    // Raw exponent/underflow/overflow lexemes over the real JSON-RPC wire must
    // also be rejected locally with zero requests.
    for (raw_symbol, label) in [
        ("1e2", "exponent"),
        ("-9223372036854775809", "under i64"),
        ("9223372036854775808", "over i64"),
    ] {
        client.next_id += 1;
        let id = client.next_id;
        let line = format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"openxref_context","arguments":{{"snapshot_id":"mock-pin","items":[{{"kind":"symbol_location","symbol_id":{raw_symbol}}}]}}}}}}"#
        );
        client.send_raw_expect_response(&line);
        let response: Value = serde_json::from_str(&client.read_line()).unwrap();
        assert_eq!(response["id"], id);
        let error = &response["result"]["structuredContent"];
        assert_eq!(error["code"], "bad_request", "{label}: {response}");
        assert_eq!(error["retryable"], false, "{label}: {response}");
        assert_eq!(response["result"]["isError"], true, "{label}: {response}");
        assert_eq!(response["result"]["_meta"]["http_status"], 400);
    }
    assert_eq!(
        mock.requests().len(),
        5,
        "local structural errors must make zero backend requests"
    );
    let (stdout, stderr) = client.finish();
    assert!(!stdout.is_empty());
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    drop(mock);
}

#[test]
fn mcp_stdio_context_relationship_neighborhood_mock_single_post_raw_options_and_old_responses() {
    let mock = MockBackend::start(|request| {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let snapshot = body["snapshot_id"].as_str().unwrap_or("");
        if snapshot == "blocked-pin" {
            return mock_json_response(
                409,
                "Conflict",
                &json!({
                    "error": "snapshot mismatch: blocked-pin is not loaded",
                    "code": "snapshot_mismatch",
                    "retryable": false
                }),
            );
        }
        let items = body["items"].as_array().cloned().unwrap_or_default();
        let partial = snapshot == "partial-pin";
        let mut response_items = Vec::new();
        let mut file_ok = 0u64;
        let mut search_ok = 0u64;
        let mut relationship_neighborhood_ok = 0u64;
        for (index, item) in items.iter().enumerate() {
            let kind = item["kind"].as_str().unwrap_or("");
            if partial && index == 1 {
                response_items.push(json!({
                    "index": index,
                    "kind": kind,
                    "ok": false,
                    "error": {
                        "error": "context batch deadline exceeded",
                        "code": "batch_deadline_exceeded",
                        "retryable": true,
                        "limit": {"kind": "deadline", "limit": 5000, "used": 5000}
                    }
                }));
                continue;
            }
            match kind {
                "relationship_neighborhood" => {
                    let symbol_id = item["symbol_id"].as_i64().unwrap_or(0);
                    let origin = item["origin"].as_str().unwrap_or("");
                    let direction = item["direction"].as_str().unwrap_or("");
                    let depth = item.get("depth").and_then(Value::as_u64).unwrap_or(1);
                    let max_nodes = item.get("max_nodes").and_then(Value::as_u64).unwrap_or(64);
                    let max_edges = item.get("max_edges").and_then(Value::as_u64).unwrap_or(100);
                    let max_output_bytes = item
                        .get("max_output_bytes")
                        .and_then(Value::as_u64)
                        .unwrap_or(262144);
                    let valid = symbol_id > 0
                        && !origin.is_empty()
                        && !origin.contains('\0')
                        && (direction == "incoming" || direction == "outgoing")
                        && (1..=2u64).contains(&depth)
                        && (1..=64u64).contains(&max_nodes)
                        && (1..=100u64).contains(&max_edges)
                        && (1..=262144u64).contains(&max_output_bytes);
                    if valid {
                        relationship_neighborhood_ok += 1;
                        response_items.push(json!({
                            "index": index,
                            "kind": kind,
                            "ok": true,
                            "data": {
                                "snapshot_id": snapshot,
                                "root_symbol_id": symbol_id,
                                "origin": origin,
                                "direction": direction,
                                "depth": depth,
                                "max_nodes": max_nodes,
                                "max_edges": max_edges,
                                "max_output_bytes": max_output_bytes,
                                "nodes": [{"symbol_id": symbol_id, "depth": 0}],
                                "edges": [],
                                "output_bytes": 66,
                                "partial": null,
                                "work": {
                                    "algorithm": "sqlite_symbol_relationships_origin_index_bfs",
                                    "expanded_nodes": 1,
                                    "unexpanded_nodes": 0,
                                    "adjacency_queries": 1,
                                    "candidate_rows_read": 0,
                                    "candidate_rows_evaluated": 0,
                                    "sqlite_vm_steps": 1
                                }
                            }
                        }));
                    } else {
                        response_items.push(json!({
                            "index": index,
                            "kind": kind,
                            "ok": false,
                            "error": {
                                "error": "item-local relationship neighborhood error",
                                "code": "bad_request",
                                "retryable": false
                            }
                        }));
                    }
                }
                "file" => {
                    file_ok += 1;
                    response_items.push(json!({
                        "index": index,
                        "kind": kind,
                        "ok": true,
                        "data": {
                            "snapshot_id": snapshot,
                            "path": item["path"],
                            "lines": ["int x;"]
                        }
                    }));
                }
                "search" => {
                    search_ok += 1;
                    response_items.push(json!({
                        "index": index,
                        "kind": kind,
                        "ok": true,
                        "data": {
                            "snapshot_id": snapshot,
                            "hits": [],
                            "next_offset": null,
                            "complete": true,
                            "truncated": false,
                            "candidate_files": 0,
                            "scanned_files": 0,
                            "full_scan": true
                        }
                    }));
                }
                other => {
                    response_items.push(json!({
                        "index": index,
                        "kind": other,
                        "ok": true,
                        "data": {"stub": other}
                    }));
                }
            }
        }
        let requested = items.len();
        let failed = response_items
            .iter()
            .filter(|item| item["ok"] == false)
            .count();
        let successful = requested - failed;
        let response = json!({
            "schema_version": 1,
            "snapshot_id": snapshot,
            "items": response_items,
            "complete": !partial,
            "partial_reason": if partial { json!("deadline") } else { Value::Null },
            "limit_status": if partial {
                json!({"hit": true, "kind": "deadline", "limit": 5000, "used": 5000})
            } else {
                json!({"hit": false, "kind": null, "limit": null, "used": null})
            },
            "response_bytes": 999,
            "work": {
                "items_requested": requested,
                "items_processed": requested,
                "successful_items": successful,
                "failed_items": failed,
                "skipped_items": 0,
                "file_items_ok": file_ok,
                "xref_items_ok": 0,
                "refs_items_ok": 0,
                "relationships_items_ok": 0,
                "search_items_ok": search_ok,
                "symbol_location_items_ok": 0,
                "relationship_neighborhood_items_ok": relationship_neighborhood_ok,
                "file_bytes_read": 17,
                "budget": {
                    "items": 16,
                    "request_bytes": 262144,
                    "response_bytes": 2097152,
                    "work_file_bytes": 8388608,
                    "deadline_ms": 5000
                }
            }
        });
        mock_json_response(200, "OK", &response)
    });
    let binary = env!("CARGO_BIN_EXE_xref");
    let mut client = McpClient::start(binary, &mock.url());
    client.request(
        "initialize",
        json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "mcp-context-relationship-neighborhood-mock", "version": "1.0"}
        }),
    );
    client.notify("notifications/initialized", json!({}));
    assert!(
        mock.requests().is_empty(),
        "initialize must not touch backend"
    );

    let big_positive = 9_007_199_254_740_993i64;
    let args = json!({
        "snapshot_id": "mock-pin",
        "items": [
            {"kind": "relationship_neighborhood", "symbol_id": i64::MIN, "origin": "A", "direction": "outgoing"},
            {"kind": "relationship_neighborhood", "symbol_id": 0, "origin": "A", "direction": "outgoing"},
            {"kind": "relationship_neighborhood", "symbol_id": -1, "origin": "A", "direction": "outgoing"},
            {"kind": "relationship_neighborhood", "symbol_id": big_positive, "origin": "未知 +%2B", "direction": "incoming"},
            {"kind": "relationship_neighborhood", "symbol_id": i64::MAX, "origin": "A", "direction": "outgoing"},
            {"kind": "relationship_neighborhood", "symbol_id": 7, "origin": "A", "direction": "outgoing"},
            {"kind": "relationship_neighborhood", "symbol_id": 7, "origin": "", "direction": "outgoing"},
            {"kind": "relationship_neighborhood", "symbol_id": 7, "origin": "bad\u{0}origin", "direction": "outgoing"},
            {"kind": "relationship_neighborhood", "symbol_id": 7, "origin": "A", "direction": "sideways"},
            {"kind": "relationship_neighborhood", "symbol_id": 7, "origin": "A", "direction": "outgoing", "depth": 0},
            {"kind": "relationship_neighborhood", "symbol_id": 7, "origin": "A", "direction": "outgoing", "max_nodes": 65},
            {"kind": "relationship_neighborhood", "symbol_id": 7, "origin": "A", "direction": "outgoing", "max_edges": 101},
            {"kind": "relationship_neighborhood", "symbol_id": 7, "origin": "A", "direction": "outgoing", "max_output_bytes": 262145},
            {"kind": "relationship_neighborhood", "symbol_id": 8, "origin": "A", "direction": "incoming", "depth": 2, "max_nodes": 1, "max_edges": 2, "max_output_bytes": 4096},
            {"kind": "search", "q": "needle", "limit": 2},
            {"kind": "relationship_neighborhood", "symbol_id": 9, "origin": "unknown +%2B 中文", "direction": "outgoing", "max_output_bytes": 4096}
        ]
    });
    let result = client.call_tool("openxref_context", args.clone());
    assert_eq!(result["result"]["isError"], false, "{result}");
    let structured = &result["result"]["structuredContent"];
    assert_eq!(structured["requested"]["items"], args["items"]);
    assert_eq!(structured["provenance"]["endpoint"], "/api/v1/context");
    assert_eq!(structured["limits"]["response_bytes"], 999);
    assert_eq!(structured["limits"]["file_bytes_read"], 17);
    let response_items = structured["response"]["items"].as_array().unwrap();
    assert_eq!(response_items.len(), 16);
    for index in [0usize, 1, 2, 6, 7, 8, 9, 10, 11, 12] {
        assert_eq!(
            response_items[index]["ok"], false,
            "{}",
            response_items[index]
        );
        assert_eq!(response_items[index]["error"]["code"], "bad_request");
        assert!(response_items[index].get("data").is_none());
    }
    for index in [3usize, 4, 5, 13, 14, 15] {
        assert_eq!(
            response_items[index]["ok"], true,
            "{}",
            response_items[index]
        );
    }
    assert_eq!(
        structured["response"]["work"]["relationship_neighborhood_items_ok"],
        5
    );
    assert_eq!(structured["response"]["work"]["search_items_ok"], 1);
    assert_eq!(structured["response"]["work"]["successful_items"], 6);
    assert_eq!(structured["response"]["work"]["failed_items"], 10);
    let text = result["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(text).unwrap(), *structured);

    let recorded = mock.requests();
    assert_eq!(recorded.len(), 1, "valid batch must be one POST only");
    assert_eq!(recorded[0].method, "POST");
    assert_eq!(recorded[0].target, "/api/v1/context");
    let sent: Value = serde_json::from_slice(&recorded[0].body).unwrap();
    assert_eq!(sent, args);
    let body_text = std::str::from_utf8(&recorded[0].body).unwrap();
    for raw in [
        "-9223372036854775808",
        "9007199254740993",
        "9223372036854775807",
    ] {
        assert!(
            body_text.contains(&format!("\"symbol_id\":{raw}")),
            "signed i64 {raw} must be forwarded as an exact JSON integer: {body_text}"
        );
    }
    let omitted_item = sent["items"][5].as_object().unwrap();
    for key in ["depth", "max_nodes", "max_edges", "max_output_bytes"] {
        assert!(
            !omitted_item.contains_key(key),
            "omitted option {key} must stay absent: {body_text}"
        );
    }
    let explicit_item = sent["items"][13].as_object().unwrap();
    assert_eq!(explicit_item["depth"], 2);
    assert_eq!(explicit_item["max_nodes"], 1);
    assert_eq!(explicit_item["max_edges"], 2);
    assert_eq!(explicit_item["max_output_bytes"], 4096);

    // Repeated workflow remains deterministic and always one POST per call.
    let repeat = client.call_tool("openxref_context", args.clone());
    assert_eq!(repeat["result"]["structuredContent"], *structured);
    assert_eq!(
        mock.requests().len(),
        2,
        "repeat must be exactly one new POST"
    );

    // Existing exact_path refs raw-forwarding branch also accepts the seventh
    // relationship_neighborhood item in the same single POST.
    let exact_args = json!({
        "snapshot_id": "mock-pin",
        "items": [
            {
                "kind": "refs",
                "symbol_id": big_positive,
                "exact_path": "src/mock.c",
                "limit": 1,
                "cursor": "refs1:raw-token"
            },
            {"kind": "relationship_neighborhood", "symbol_id": big_positive, "origin": "A", "direction": "outgoing"},
            {"kind": "relationship_neighborhood", "symbol_id": 8, "origin": "A & 空格", "direction": "incoming", "depth": 2, "max_nodes": 64, "max_edges": 100, "max_output_bytes": 262144}
        ]
    });
    let exact = client.call_tool("openxref_context", exact_args.clone());
    assert_eq!(exact["result"]["isError"], false, "{exact}");
    assert_eq!(
        exact["result"]["structuredContent"]["requested"]["items"],
        exact_args["items"]
    );
    let recorded = mock.requests();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[2].method, "POST");
    assert_eq!(recorded[2].target, "/api/v1/context");
    assert_eq!(
        serde_json::from_slice::<Value>(&recorded[2].body).unwrap(),
        exact_args
    );

    // Typed deadline partial response is passed through with no retry/GET.
    let partial = client.call_tool(
        "openxref_context",
        json!({
            "snapshot_id": "partial-pin",
            "items": [
                {"kind": "relationship_neighborhood", "symbol_id": 8, "origin": "A", "direction": "outgoing"},
                {"kind": "relationship_neighborhood", "symbol_id": big_positive, "origin": "A", "direction": "outgoing"}
            ]
        }),
    );
    assert_eq!(partial["result"]["isError"], false, "{partial}");
    let partial_structured = &partial["result"]["structuredContent"];
    assert_eq!(partial_structured["response"]["complete"], false);
    assert_eq!(partial_structured["response"]["partial_reason"], "deadline");
    assert_eq!(
        partial_structured["response"]["items"][1]["error"]["code"],
        "batch_deadline_exceeded"
    );
    assert_eq!(
        partial_structured["limits"]["limit_status"]["kind"],
        "deadline"
    );
    assert_eq!(mock.requests().len(), 4);

    // Wrong pin: one POST, typed 409 snapshot_mismatch with re-pin hint, no retry.
    let blocked = client.call_tool(
        "openxref_context",
        json!({
            "snapshot_id": "blocked-pin",
            "items": [
                {"kind": "relationship_neighborhood", "symbol_id": 0, "origin": "", "direction": "bad"}
            ]
        }),
    );
    assert_eq!(blocked["result"]["isError"], true, "{blocked}");
    assert_eq!(
        blocked["result"]["structuredContent"]["code"],
        "snapshot_mismatch"
    );
    assert_eq!(blocked["result"]["_meta"]["http_status"], 409);
    assert!(blocked["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));
    assert_eq!(mock.requests().len(), 5);

    let raw_value = |raw: &str| -> Value { serde_json::from_str(raw).unwrap() };
    let local_cases = vec![
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "A"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "direction": "outgoing"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "origin": "A", "direction": "outgoing"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": "1", "origin": "A", "direction": "outgoing"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1.5, "origin": "A", "direction": "outgoing"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1.0, "origin": "A", "direction": "outgoing"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": true, "origin": "A", "direction": "outgoing"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": null, "origin": "A", "direction": "outgoing"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": [1], "origin": "A", "direction": "outgoing"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": {"id": 1}, "origin": "A", "direction": "outgoing"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": raw_value("9223372036854775808"), "origin": "A", "direction": "outgoing"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": raw_value("-9223372036854775809"), "origin": "A", "direction": "outgoing"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "origin": null, "direction": "outgoing"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "origin": 1, "direction": "outgoing"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "A", "direction": null}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "A", "direction": 1}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "A", "direction": "outgoing", "depth": null}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "A", "direction": "outgoing", "depth": -1}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "A", "direction": "outgoing", "depth": 1.0}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "A", "direction": "outgoing", "depth": "1"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "A", "direction": "outgoing", "depth": true}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "A", "direction": "outgoing", "max_nodes": raw_value("18446744073709551616")}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "A", "direction": "outgoing", "max_edges": null}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "A", "direction": "outgoing", "max_edges": -1}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "A", "direction": "outgoing", "max_output_bytes": []}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "A", "direction": "outgoing", "max_output_bytes": {}}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "A", "direction": "outgoing", "snapshot_id": "mock-pin"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "A", "direction": "outgoing", "root": "/tmp"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "A", "direction": "outgoing", "cursor": "x"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "A", "direction": "outgoing", "pin": "mock-pin"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "A", "direction": "outgoing", "path": "a.c"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "A", "direction": "outgoing", "extra": 1}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "relationship_neighborhood_v2", "symbol_id": 1, "origin": "A", "direction": "outgoing"}]}),
        json!({"snapshot_id": "mock-pin", "items": [
            {"kind": "refs", "symbol_id": 1, "exact_path": "a.c", "cursor": "refs1:raw"},
            {"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "A", "direction": "outgoing", "depth": null}
        ]}),
        json!({"snapshot_id": "mock-pin", "items": [
            {"kind": "file", "path": "a.c"},
            {"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "A", "direction": "outgoing", "max_output_bytes": "1"}
        ]}),
    ];
    let requests_before_local = mock.requests().len();
    for invalid in local_cases {
        let result = client.call_tool("openxref_context", invalid.clone());
        assert_eq!(result["result"]["isError"], true, "{invalid}: {result}");
        let error = &result["result"]["structuredContent"];
        assert_eq!(error["code"], "bad_request", "{invalid}: {result}");
        assert_eq!(error["retryable"], false, "{invalid}: {result}");
        assert!(error.get("response").is_none(), "{invalid}: {result}");
        assert_eq!(
            result["result"]["_meta"]["http_status"], 400,
            "{invalid}: {result}"
        );
        let text = result["result"]["content"][0]["text"].as_str().unwrap();
        assert_eq!(serde_json::from_str::<Value>(text).unwrap(), *error);
    }
    // Raw lexemes over the real JSON-RPC wire must reject locally with zero POST.
    for (raw_field, label) in [
        (r#""depth":1e2"#, "depth exponent"),
        (r#""max_nodes":1.0"#, "max_nodes float"),
        (r#""max_edges":-1"#, "max_edges negative"),
        (
            r#""max_output_bytes":18446744073709551616"#,
            "max_output_bytes overflow",
        ),
    ] {
        client.next_id += 1;
        let id = client.next_id;
        let line = format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"openxref_context","arguments":{{"snapshot_id":"mock-pin","items":[{{"kind":"relationship_neighborhood","symbol_id":1,"origin":"A","direction":"outgoing",{raw_field}}}]}}}}}}"#
        );
        client.send_raw_expect_response(&line);
        let response: Value = serde_json::from_str(&client.read_line()).unwrap();
        assert_eq!(response["id"], id);
        let error = &response["result"]["structuredContent"];
        assert_eq!(error["code"], "bad_request", "{label}: {response}");
        assert_eq!(error["retryable"], false, "{label}: {response}");
        assert_eq!(response["result"]["isError"], true, "{label}: {response}");
        assert_eq!(response["result"]["_meta"]["http_status"], 400);
    }
    assert_eq!(
        mock.requests().len(),
        requests_before_local,
        "local structural errors must make zero backend requests"
    );
    let (stdout, stderr) = client.finish();
    assert!(!stdout.is_empty());
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    drop(mock);

    // Old archive/mock response without the additive new work field passes
    // through for old-kind requests, but cannot pretend a new-kind request
    // succeeded.
    let old_response = json!({
        "schema_version": 1,
        "snapshot_id": "old-pin",
        "items": [{
            "index": 0,
            "kind": "file",
            "ok": true,
            "data": {"snapshot_id": "old-pin", "path": "a.c", "lines": ["int x;"]}
        }],
        "complete": true,
        "partial_reason": null,
        "limit_status": {"hit": false, "kind": null, "limit": null, "used": null},
        "response_bytes": 256,
        "work": {
            "items_requested": 1,
            "items_processed": 1,
            "successful_items": 1,
            "failed_items": 0,
            "skipped_items": 0,
            "file_items_ok": 1,
            "xref_items_ok": 0,
            "refs_items_ok": 0,
            "relationships_items_ok": 0,
            "file_bytes_read": 12,
            "budget": {
                "items": 16,
                "request_bytes": 262144,
                "response_bytes": 2097152,
                "work_file_bytes": 8388608,
                "deadline_ms": 5000
            }
        }
    });
    let old_mock = MockBackend::start(move |_| mock_json_response(200, "OK", &old_response));
    let mut old_client = McpClient::start(binary, &old_mock.url());
    old_client.request(
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "mcp-context-old-response", "version": "1.0"}
        }),
    );
    old_client.notify("notifications/initialized", json!({}));
    let old_only = old_client.call_tool(
        "openxref_context",
        json!({"snapshot_id": "old-pin", "items": [{"kind": "file", "path": "a.c"}]}),
    );
    assert_eq!(old_only["result"]["isError"], false, "{old_only}");
    assert_eq!(
        old_only["result"]["structuredContent"]["response"]["work"]
            .get("relationship_neighborhood_items_ok"),
        None,
        "old archive/mock response must stay untouched for old-kind requests"
    );
    let new_kind_old_response = old_client.call_tool(
        "openxref_context",
        json!({
            "snapshot_id": "old-pin",
            "items": [{"kind": "relationship_neighborhood", "symbol_id": 1, "origin": "A", "direction": "outgoing"}]
        }),
    );
    assert_eq!(
        new_kind_old_response["result"]["isError"], true,
        "{new_kind_old_response}"
    );
    let error = &new_kind_old_response["result"]["structuredContent"];
    assert_eq!(error["code"], "internal", "{new_kind_old_response}");
    assert_eq!(error["retryable"], false, "{new_kind_old_response}");
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("relationship_neighborhood_items_ok"),
        "{new_kind_old_response}"
    );
    assert!(error.get("response").is_none());
    assert_eq!(
        old_mock.requests().len(),
        2,
        "each old-response call must make exactly one POST and no retry"
    );
    let (stdout, stderr) = old_client.finish();
    assert!(!stdout.is_empty());
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    drop(old_mock);
}

#[test]
fn mcp_stdio_context_symbol_details_mock_single_post_raw_options_and_old_responses() {
    let mock = MockBackend::start(|request| {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let snapshot = body["snapshot_id"].as_str().unwrap_or("");
        if snapshot == "blocked-pin" {
            return mock_json_response(
                409,
                "Conflict",
                &json!({
                    "error": "snapshot mismatch: blocked-pin is not loaded",
                    "code": "snapshot_mismatch",
                    "retryable": false
                }),
            );
        }
        let items = body["items"].as_array().cloned().unwrap_or_default();
        let partial = snapshot == "partial-pin";
        let mut response_items = Vec::new();
        let mut file_ok = 0u64;
        let mut search_ok = 0u64;
        let mut symbol_details_ok = 0u64;
        for (index, item) in items.iter().enumerate() {
            let kind = item["kind"].as_str().unwrap_or("");
            if partial && index == 1 {
                response_items.push(json!({
                    "index": index,
                    "kind": kind,
                    "ok": false,
                    "error": {
                        "error": "context batch deadline exceeded",
                        "code": "batch_deadline_exceeded",
                        "retryable": true,
                        "limit": {"kind": "deadline", "limit": 5000, "used": 5000}
                    }
                }));
                continue;
            }
            match kind {
                "symbol_details" => {
                    let symbol_id = item["symbol_id"].as_i64().unwrap_or(0);
                    let location_limit = item
                        .get("location_limit")
                        .and_then(Value::as_u64)
                        .unwrap_or(20);
                    let max_output_bytes = item
                        .get("max_output_bytes")
                        .and_then(Value::as_u64)
                        .unwrap_or(262144);
                    let max_source_read_bytes = item
                        .get("max_source_read_bytes")
                        .and_then(Value::as_u64)
                        .unwrap_or(8388608);
                    let options_valid = (1..=100u64).contains(&location_limit)
                        && (1..=262144u64).contains(&max_output_bytes)
                        && (1..=67108864u64).contains(&max_source_read_bytes);
                    if symbol_id <= 0 || !options_valid {
                        response_items.push(json!({
                            "index": index,
                            "kind": kind,
                            "ok": false,
                            "error": {
                                "error": "item-local symbol details error",
                                "code": "bad_request",
                                "retryable": false
                            }
                        }));
                    } else if symbol_id == 999 {
                        response_items.push(json!({
                            "index": index,
                            "kind": kind,
                            "ok": false,
                            "error": {
                                "error": "symbol 999 does not exist in this snapshot",
                                "code": "not_found",
                                "retryable": false
                            }
                        }));
                    } else {
                        symbol_details_ok += 1;
                        response_items.push(json!({
                            "index": index,
                            "kind": kind,
                            "ok": true,
                            "data": {
                                "snapshot_id": snapshot,
                                "symbol_id": symbol_id,
                                "scheme": "scip",
                                "key": "mock::symbol",
                                "raw_symbol": null,
                                "lang": "c",
                                "name": "mock_symbol",
                                "kind": "function",
                                "container": null,
                                "signature": null,
                                "params": null,
                                "scope": null,
                                "origin": "mock",
                                "confidence": "heuristic",
                                "is_local": false,
                                "internal_linkage": false,
                                "locations": [],
                                "locations_status": "no_stored_locations",
                                "partial": null,
                                "work": {
                                    "algorithm": "sqlite_symbol_details_locations_index",
                                    "symbol_rows_accessed": 1,
                                    "location_rows_accessed": 0,
                                    "candidate_rows_read": 0,
                                    "invalid_location_rows_skipped": 0,
                                    "locations_returned": 0,
                                    "has_more_location_rows": false,
                                    "line_indexes_built": 0,
                                    "line_index_bytes_scanned": 0,
                                    "sqlite_vm_steps": 1,
                                    "output_bytes": 1
                                },
                                "output_bytes": 1,
                                "location_limit": location_limit,
                                "max_output_bytes": max_output_bytes,
                                "max_source_read_bytes": max_source_read_bytes
                            }
                        }));
                    }
                }
                "file" => {
                    file_ok += 1;
                    response_items.push(json!({
                        "index": index,
                        "kind": kind,
                        "ok": true,
                        "data": {
                            "snapshot_id": snapshot,
                            "path": item["path"],
                            "lines": ["int x;"]
                        }
                    }));
                }
                "search" => {
                    search_ok += 1;
                    response_items.push(json!({
                        "index": index,
                        "kind": kind,
                        "ok": true,
                        "data": {
                            "snapshot_id": snapshot,
                            "hits": [],
                            "next_offset": null,
                            "complete": true,
                            "truncated": false,
                            "candidate_files": 0,
                            "scanned_files": 0,
                            "full_scan": true
                        }
                    }));
                }
                other => {
                    response_items.push(json!({
                        "index": index,
                        "kind": other,
                        "ok": true,
                        "data": {"stub": other}
                    }));
                }
            }
        }
        let requested = items.len();
        let failed = response_items
            .iter()
            .filter(|item| item["ok"] == false)
            .count();
        let successful = requested - failed;
        let response = json!({
            "schema_version": 1,
            "snapshot_id": snapshot,
            "items": response_items,
            "complete": !partial,
            "partial_reason": if partial { json!("deadline") } else { Value::Null },
            "limit_status": if partial {
                json!({"hit": true, "kind": "deadline", "limit": 5000, "used": 5000})
            } else {
                json!({"hit": false, "kind": null, "limit": null, "used": null})
            },
            "response_bytes": 999,
            "work": {
                "items_requested": requested,
                "items_processed": requested,
                "successful_items": successful,
                "failed_items": failed,
                "skipped_items": 0,
                "file_items_ok": file_ok,
                "xref_items_ok": 0,
                "refs_items_ok": 0,
                "relationships_items_ok": 0,
                "search_items_ok": search_ok,
                "symbol_location_items_ok": 0,
                "relationship_neighborhood_items_ok": 0,
                "symbol_details_items_ok": symbol_details_ok,
                "file_bytes_read": 17,
                "budget": {
                    "items": 16,
                    "request_bytes": 262144,
                    "response_bytes": 2097152,
                    "work_file_bytes": 8388608,
                    "deadline_ms": 5000
                }
            }
        });
        mock_json_response(200, "OK", &response)
    });
    let binary = env!("CARGO_BIN_EXE_xref");
    let mut client = McpClient::start(binary, &mock.url());
    client.request(
        "initialize",
        json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "mcp-context-symbol-details-mock", "version": "1.0"}
        }),
    );
    client.notify("notifications/initialized", json!({}));
    assert!(
        mock.requests().is_empty(),
        "initialize must not touch backend"
    );

    let big_positive = 9_007_199_254_740_993i64;
    let args = json!({
        "snapshot_id": "mock-pin",
        "items": [
            {"kind": "symbol_details", "symbol_id": i64::MIN},
            {"kind": "symbol_details", "symbol_id": -1},
            {"kind": "symbol_details", "symbol_id": 0},
            {"kind": "symbol_details", "symbol_id": big_positive},
            {"kind": "symbol_details", "symbol_id": i64::MAX},
            {"kind": "symbol_details", "symbol_id": 7},
            {"kind": "symbol_details", "symbol_id": 7, "location_limit": 0},
            {"kind": "symbol_details", "symbol_id": 7, "max_output_bytes": 0},
            {"kind": "symbol_details", "symbol_id": 7, "max_source_read_bytes": 0},
            {"kind": "symbol_details", "symbol_id": 7, "location_limit": 101},
            {"kind": "symbol_details", "symbol_id": 7, "max_output_bytes": 262145},
            {"kind": "symbol_details", "symbol_id": 7, "max_source_read_bytes": 67108865},
            {"kind": "symbol_details", "symbol_id": 8, "location_limit": 100, "max_output_bytes": 262144, "max_source_read_bytes": 67108864},
            {"kind": "symbol_details", "symbol_id": 999},
            {"kind": "search", "q": "needle", "limit": 2},
            {"kind": "symbol_details", "symbol_id": 9, "location_limit": 1, "max_output_bytes": 4096, "max_source_read_bytes": 1024}
        ]
    });
    let result = client.call_tool("openxref_context", args.clone());
    assert_eq!(result["result"]["isError"], false, "{result}");
    let structured = &result["result"]["structuredContent"];
    assert_eq!(structured["requested"]["items"], args["items"]);
    assert_eq!(structured["provenance"]["endpoint"], "/api/v1/context");
    assert_eq!(structured["limits"]["response_bytes"], 999);
    assert_eq!(structured["limits"]["file_bytes_read"], 17);
    let response_items = structured["response"]["items"].as_array().unwrap();
    assert_eq!(response_items.len(), 16);
    for index in [0usize, 1, 2, 6, 7, 8, 9, 10, 11] {
        assert_eq!(
            response_items[index]["ok"], false,
            "{}",
            response_items[index]
        );
        assert_eq!(response_items[index]["error"]["code"], "bad_request");
        assert!(response_items[index].get("data").is_none());
    }
    assert_eq!(response_items[13]["ok"], false);
    assert_eq!(response_items[13]["error"]["code"], "not_found");
    assert!(response_items[13].get("data").is_none());
    for index in [3usize, 4, 5, 12, 14, 15] {
        assert_eq!(
            response_items[index]["ok"], true,
            "{}",
            response_items[index]
        );
    }
    assert_eq!(structured["response"]["work"]["symbol_details_items_ok"], 5);
    assert_eq!(structured["response"]["work"]["search_items_ok"], 1);
    assert_eq!(structured["response"]["work"]["successful_items"], 6);
    assert_eq!(structured["response"]["work"]["failed_items"], 10);
    let text = result["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(text).unwrap(), *structured);

    let recorded = mock.requests();
    assert_eq!(recorded.len(), 1, "valid batch must be one POST only");
    assert_eq!(recorded[0].method, "POST");
    assert_eq!(recorded[0].target, "/api/v1/context");
    let sent: Value = serde_json::from_slice(&recorded[0].body).unwrap();
    assert_eq!(sent, args);
    let body_text = std::str::from_utf8(&recorded[0].body).unwrap();
    for raw in [
        "-9223372036854775808",
        "9007199254740993",
        "9223372036854775807",
    ] {
        assert!(
            body_text.contains(&format!("\"symbol_id\":{raw}")),
            "signed i64 {raw} must be forwarded as an exact JSON integer: {body_text}"
        );
    }
    let omitted_item = sent["items"][5].as_object().unwrap();
    for key in [
        "location_limit",
        "max_output_bytes",
        "max_source_read_bytes",
    ] {
        assert!(
            !omitted_item.contains_key(key),
            "omitted option {key} must stay absent: {body_text}"
        );
    }
    let explicit_item = sent["items"][12].as_object().unwrap();
    assert_eq!(explicit_item["location_limit"], 100);
    assert_eq!(explicit_item["max_output_bytes"], 262144);
    assert_eq!(explicit_item["max_source_read_bytes"], 67108864);

    // Repeated workflow remains deterministic and always one POST per call.
    let repeat = client.call_tool("openxref_context", args.clone());
    assert_eq!(repeat["result"]["structuredContent"], *structured);
    assert_eq!(
        mock.requests().len(),
        2,
        "repeat must be exactly one new POST"
    );

    // Existing exact_path refs raw-forwarding branch also accepts the eighth
    // symbol_details item in the same single POST.
    let exact_args = json!({
        "snapshot_id": "mock-pin",
        "items": [
            {
                "kind": "refs",
                "symbol_id": big_positive,
                "exact_path": "src/mock.c",
                "limit": 1,
                "cursor": "refs1:raw-token"
            },
            {"kind": "symbol_details", "symbol_id": big_positive},
            {"kind": "symbol_details", "symbol_id": 8, "location_limit": 100, "max_output_bytes": 262144, "max_source_read_bytes": 67108864}
        ]
    });
    let exact = client.call_tool("openxref_context", exact_args.clone());
    assert_eq!(exact["result"]["isError"], false, "{exact}");
    assert_eq!(
        exact["result"]["structuredContent"]["requested"]["items"],
        exact_args["items"]
    );
    let recorded = mock.requests();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[2].method, "POST");
    assert_eq!(recorded[2].target, "/api/v1/context");
    assert_eq!(
        serde_json::from_slice::<Value>(&recorded[2].body).unwrap(),
        exact_args
    );

    // Typed deadline partial response is passed through with no retry/GET.
    let partial = client.call_tool(
        "openxref_context",
        json!({
            "snapshot_id": "partial-pin",
            "items": [
                {"kind": "symbol_details", "symbol_id": 8},
                {"kind": "symbol_details", "symbol_id": big_positive}
            ]
        }),
    );
    assert_eq!(partial["result"]["isError"], false, "{partial}");
    let partial_structured = &partial["result"]["structuredContent"];
    assert_eq!(partial_structured["response"]["complete"], false);
    assert_eq!(partial_structured["response"]["partial_reason"], "deadline");
    assert_eq!(
        partial_structured["response"]["items"][1]["error"]["code"],
        "batch_deadline_exceeded"
    );
    assert_eq!(
        partial_structured["limits"]["limit_status"]["kind"],
        "deadline"
    );
    assert_eq!(mock.requests().len(), 4);

    // Wrong pin: one POST, typed 409 snapshot_mismatch with re-pin hint, no retry.
    let blocked = client.call_tool(
        "openxref_context",
        json!({
            "snapshot_id": "blocked-pin",
            "items": [
                {"kind": "symbol_details", "symbol_id": 0}
            ]
        }),
    );
    assert_eq!(blocked["result"]["isError"], true, "{blocked}");
    assert_eq!(
        blocked["result"]["structuredContent"]["code"],
        "snapshot_mismatch"
    );
    assert_eq!(blocked["result"]["_meta"]["http_status"], 409);
    assert!(blocked["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));
    assert_eq!(mock.requests().len(), 5);

    let raw_value = |raw: &str| -> Value { serde_json::from_str(raw).unwrap() };
    let local_cases = vec![
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": "1"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": 1.5}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": 1.0}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": true}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": null}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": [1]}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": {"id": 1}}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": raw_value("9223372036854775808")}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": raw_value("-9223372036854775809")}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": 1, "location_limit": null}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": 1, "location_limit": -1}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": 1, "location_limit": 1.0}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": 1, "location_limit": "1"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": 1, "location_limit": true}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": 1, "location_limit": raw_value("18446744073709551616")}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": 1, "max_output_bytes": null}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": 1, "max_output_bytes": []}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": 1, "max_source_read_bytes": {}}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": 1, "snapshot_id": "mock-pin"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": 1, "root": "/tmp"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": 1, "path": "a.c"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": 1, "origin": "A"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": 1, "cursor": "x"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": 1, "pin": "mock-pin"}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details", "symbol_id": 1, "extra": 1}]}),
        json!({"snapshot_id": "mock-pin", "items": [{"kind": "symbol_details_v2", "symbol_id": 1}]}),
        json!({"snapshot_id": "mock-pin", "items": [
            {"kind": "refs", "symbol_id": 1, "exact_path": "a.c", "cursor": "refs1:raw"},
            {"kind": "symbol_details", "symbol_id": 1, "location_limit": null}
        ]}),
        json!({"snapshot_id": "mock-pin", "items": [
            {"kind": "file", "path": "a.c"},
            {"kind": "symbol_details", "symbol_id": 1, "max_source_read_bytes": "1"}
        ]}),
    ];
    let requests_before_local = mock.requests().len();
    for invalid in local_cases {
        let result = client.call_tool("openxref_context", invalid.clone());
        assert_eq!(result["result"]["isError"], true, "{invalid}: {result}");
        let error = &result["result"]["structuredContent"];
        assert_eq!(error["code"], "bad_request", "{invalid}: {result}");
        assert_eq!(error["retryable"], false, "{invalid}: {result}");
        assert!(error.get("response").is_none(), "{invalid}: {result}");
        assert_eq!(
            result["result"]["_meta"]["http_status"], 400,
            "{invalid}: {result}"
        );
        let text = result["result"]["content"][0]["text"].as_str().unwrap();
        assert_eq!(serde_json::from_str::<Value>(text).unwrap(), *error);
    }
    // Raw lexemes over the real JSON-RPC wire must reject locally with zero POST.
    for (raw_item, label) in [
        (
            r#"{"kind":"symbol_details","symbol_id":1.0}"#,
            "symbol_id float",
        ),
        (
            r#"{"kind":"symbol_details","symbol_id":1e0}"#,
            "symbol_id exponent",
        ),
        (
            r#"{"kind":"symbol_details","symbol_id":1,"location_limit":1e2}"#,
            "location_limit exponent",
        ),
        (
            r#"{"kind":"symbol_details","symbol_id":1,"max_output_bytes":1.0}"#,
            "max_output_bytes float",
        ),
        (
            r#"{"kind":"symbol_details","symbol_id":1,"max_source_read_bytes":-1}"#,
            "max_source_read_bytes negative",
        ),
        (
            r#"{"kind":"symbol_details","symbol_id":1,"max_source_read_bytes":18446744073709551616}"#,
            "max_source_read_bytes overflow",
        ),
    ] {
        client.next_id += 1;
        let id = client.next_id;
        let line = format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"openxref_context","arguments":{{"snapshot_id":"mock-pin","items":[{raw_item}]}}}}}}"#
        );
        client.send_raw_expect_response(&line);
        let response: Value = serde_json::from_str(&client.read_line()).unwrap();
        assert_eq!(response["id"], id);
        let error = &response["result"]["structuredContent"];
        assert_eq!(error["code"], "bad_request", "{label}: {response}");
        assert_eq!(error["retryable"], false, "{label}: {response}");
        assert_eq!(response["result"]["isError"], true, "{label}: {response}");
        assert_eq!(response["result"]["_meta"]["http_status"], 400);
    }
    assert_eq!(
        mock.requests().len(),
        requests_before_local,
        "local structural errors must make zero backend requests"
    );
    let (stdout, stderr) = client.finish();
    assert!(!stdout.is_empty());
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    drop(mock);

    // Old archive/mock response without the additive new work field passes
    // through for old-kind requests, but cannot pretend a new-kind request
    // succeeded (request or response kind triggers fail-closed).
    let old_response = json!({
        "schema_version": 1,
        "snapshot_id": "old-pin",
        "items": [{
            "index": 0,
            "kind": "file",
            "ok": true,
            "data": {"snapshot_id": "old-pin", "path": "a.c", "lines": ["int x;"]}
        }],
        "complete": true,
        "partial_reason": null,
        "limit_status": {"hit": false, "kind": null, "limit": null, "used": null},
        "response_bytes": 256,
        "work": {
            "items_requested": 1,
            "items_processed": 1,
            "successful_items": 1,
            "failed_items": 0,
            "skipped_items": 0,
            "file_items_ok": 1,
            "xref_items_ok": 0,
            "refs_items_ok": 0,
            "relationships_items_ok": 0,
            "file_bytes_read": 12,
            "budget": {
                "items": 16,
                "request_bytes": 262144,
                "response_bytes": 2097152,
                "work_file_bytes": 8388608,
                "deadline_ms": 5000
            }
        }
    });
    let old_mock = MockBackend::start(move |_| mock_json_response(200, "OK", &old_response));
    let mut old_client = McpClient::start(binary, &old_mock.url());
    old_client.request(
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "mcp-context-old-response", "version": "1.0"}
        }),
    );
    old_client.notify("notifications/initialized", json!({}));
    let old_only = old_client.call_tool(
        "openxref_context",
        json!({"snapshot_id": "old-pin", "items": [{"kind": "file", "path": "a.c"}]}),
    );
    assert_eq!(old_only["result"]["isError"], false, "{old_only}");
    assert_eq!(
        old_only["result"]["structuredContent"]["response"]["work"].get("symbol_details_items_ok"),
        None,
        "old archive/mock response must stay untouched for old-kind requests"
    );
    let new_kind_old_response = old_client.call_tool(
        "openxref_context",
        json!({
            "snapshot_id": "old-pin",
            "items": [{"kind": "symbol_details", "symbol_id": 1}]
        }),
    );
    assert_eq!(
        new_kind_old_response["result"]["isError"], true,
        "{new_kind_old_response}"
    );
    let error = &new_kind_old_response["result"]["structuredContent"];
    assert_eq!(error["code"], "internal", "{new_kind_old_response}");
    assert_eq!(error["retryable"], false, "{new_kind_old_response}");
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("symbol_details_items_ok"),
        "{new_kind_old_response}"
    );
    assert!(error.get("response").is_none());
    assert_eq!(
        old_mock.requests().len(),
        2,
        "each old-response call must make exactly one POST and no retry"
    );
    let (stdout, stderr) = old_client.finish();
    assert!(!stdout.is_empty());
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    drop(old_mock);
}

fn context_search_utf16_position(raw: &[u8], byte_offset: usize) -> (u32, u32) {
    let text = std::str::from_utf8(raw).unwrap();
    let prefix = &text[..byte_offset];
    let line = prefix.bytes().filter(|byte| *byte == b'\n').count() as u32;
    let line_start = prefix.rfind('\n').map(|index| index + 1).unwrap_or(0);
    let character = text[line_start..byte_offset].encode_utf16().count() as u32;
    (line, character)
}

#[test]
fn mcp_stdio_context_search_real_git_tcp_stdio_parity_blob_utf16_and_pins() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let idx_a = tmp.path().join("index-a");
    let idx_b = tmp.path().join("index-b");
    let scip_dir = tmp.path().join("scip");
    init_relationship_git(&corpus);
    let demo_a = "int src(void) { return 0; }\nint use_src(void) { return src(); }\n";
    let demo_b = "int src(void) { return 1; }\nint use_src(void) { return src(); }\n";
    let unicode = "first\r\n中x😀 needle\r\nlast needle\r\n";
    let mut many = String::new();
    for index in 0..205 {
        many.push_str(&format!("needle row {index}\n"));
    }
    write_file(&corpus, "demo.c", demo_a);
    write_file(&corpus, "u.txt", unicode);
    write_file(&corpus, "many.txt", &many);
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation A"]);
    build_index(&IndexOptions::new(&corpus, &idx_a)).unwrap();
    import_relationship_scip(&corpus, &scip_dir, &idx_a, "A");
    import_relationship_scip(&corpus, &scip_dir, &idx_a, "B");
    write_file(&corpus, "demo.c", demo_b);
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation B"]);
    build_index(&IndexOptions::new(&corpus, &idx_b)).unwrap();
    import_relationship_scip(&corpus, &scip_dir, &idx_b, "A");
    import_relationship_scip(&corpus, &scip_dir, &idx_b, "B");
    let (snap_a_expected, _source_a, _target_a, _local_a, _local_b) =
        relationship_ids(&corpus, &idx_a);
    let (snap_b_expected, source_b, _target_b, _local_b_a, _local_b_b) =
        relationship_ids(&corpus, &idx_b);
    assert_ne!(snap_a_expected, snap_b_expected);

    // Dirty/untracked state after fixed B build must never be searched/read.
    write_file(
        &corpus,
        "demo.c",
        "int dirty_only_marker(void) { return 99; }\n",
    );
    write_file(&corpus, "u.txt", "dirty needle marker in worktree 😀\n");
    write_file(
        &corpus,
        "dirty_only.c",
        "int dirty_other_marker(void) { return 98; }\n",
    );

    let head_unicode = Command::new("git")
        .current_dir(&corpus)
        .args(["show", "HEAD:u.txt"])
        .output()
        .unwrap();
    assert!(head_unicode.status.success());
    let raw_unicode = head_unicode.stdout;
    assert_eq!(raw_unicode, unicode.as_bytes());
    let needle_positions: Vec<usize> = raw_unicode
        .windows(b"needle".len())
        .enumerate()
        .filter(|(_, window)| *window == b"needle")
        .map(|(index, _)| index)
        .collect();
    assert_eq!(needle_positions.len(), 2);

    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let mut server_a = start_server(binary, &corpus, &idx_a, port_a);
    let snap_a = stats_snapshot(port_a);
    assert_eq!(snap_a, snap_a_expected);
    let port_b = free_port();
    let mut server_b = start_server(binary, &corpus, &idx_b, port_b);
    let snap_b = stats_snapshot(port_b);
    assert_eq!(snap_b, snap_b_expected);
    let mut client_b = init_relationship_client(binary, port_b, "mcp-context-search-real");
    let listed = client_b.request("tools/list", json!({}));
    assert_eq!(listed["result"]["tools"].as_array().unwrap().len(), 29);

    let items_b = vec![
        json!({"kind": "file", "path": "demo.c", "start_line": 0, "end_line": 2}),
        json!({"kind": "xref", "path": "demo.c", "line": 0, "character": 4}),
        json!({"kind": "refs", "symbol_id": source_b, "limit": 20}),
        json!({"kind": "relationships", "symbol_id": source_b, "direction": "outgoing", "origin": "A", "limit": 2}),
        json!({"kind": "relationships", "symbol_id": source_b, "direction": "outgoing", "origin": "B", "limit": 2}),
        json!({"kind": "search", "q": "needle"}),
        json!({"kind": "search", "q": "needle", "limit": 200}),
        json!({"kind": "search", "q": "needle", "limit": 1}),
        json!({"kind": "search", "q": "needle", "limit": 1}),
        json!({"kind": "search", "q": "needle file:u.txt", "limit": 2}),
        json!({"kind": "search", "q": "😀"}),
        json!({"kind": "search", "q": "needle file:many.txt", "limit": 1}),
        json!({"kind": "search", "q": "dirty_only_marker"}),
        json!({"kind": "search", "q": ""}),
        json!({"kind": "search", "q": "needle", "limit": 0}),
        json!({"kind": "search", "q": "needle", "limit": 201}),
    ];
    assert_eq!(items_b.len(), 16);
    let args_b = json!({"snapshot_id": snap_b, "items": items_b});
    let batch_b = check_context_parity(&mut client_b, port_b, args_b.clone());
    let response = &batch_b["response"];
    assert_eq!(response["complete"], true, "{response}");
    assert_eq!(response["limit_status"]["hit"], false, "{response}");
    let out = response["items"].as_array().unwrap();
    assert_eq!(out.len(), 16);
    for (index, item) in out.iter().enumerate().take(13) {
        assert_eq!(item["ok"], true, "{index}: {item}");
    }
    for (index, code) in [
        (13usize, "bad_request"),
        (14, "bad_request"),
        (15, "bad_request"),
    ] {
        assert_eq!(out[index]["ok"], false, "{index}: {}", out[index]);
        assert_eq!(out[index]["error"]["code"], code, "{index}: {}", out[index]);
        assert_eq!(
            out[index]["error"]["retryable"], false,
            "{index}: {}",
            out[index]
        );
        assert!(out[index].get("data").is_none(), "{index}: {}", out[index]);
    }
    assert_eq!(response["work"]["search_items_ok"], 8);
    assert_eq!(response["work"]["file_items_ok"], 1);
    assert_eq!(response["work"]["xref_items_ok"], 1);
    assert_eq!(response["work"]["refs_items_ok"], 1);
    assert_eq!(response["work"]["relationships_items_ok"], 2);
    assert_eq!(response["work"]["successful_items"], 13);
    assert_eq!(response["work"]["failed_items"], 3);
    assert_eq!(response["work"]["skipped_items"], 0);
    assert_eq!(response["work"]["budget"]["deadline_ms"], 5000);
    assert_eq!(
        response["work"]["budget"]["work_file_bytes"],
        8 * 1024 * 1024
    );
    assert!(response["work"]["file_bytes_read"].as_u64().unwrap() > 0);

    // Each successful search item data is field-equal to the direct fixed-pin
    // GET /api/v1/search first page (offset=0), including repeated/no-hit/
    // partial pages; continuation is explicit only and never auto-fetched.
    let direct_needle = http_get(
        port_b,
        &direct_search_path(&json!({"snapshot_id": snap_b, "q": "needle"})),
    )
    .unwrap();
    assert_eq!(direct_needle.0, 200, "{}", direct_needle.1);
    let direct_needle = direct_needle.1;
    assert_eq!(direct_needle["hits"].as_array().unwrap().len(), 100);
    assert_eq!(direct_needle["next_offset"], 100);
    assert_eq!(direct_needle["complete"], false);
    let direct_needle_200 = http_get(
        port_b,
        &direct_search_path(&json!({"snapshot_id": snap_b, "q": "needle", "limit": 200})),
    )
    .unwrap();
    assert_eq!(direct_needle_200.0, 200, "{}", direct_needle_200.1);
    let direct_needle_200 = direct_needle_200.1;
    assert_eq!(direct_needle_200["hits"].as_array().unwrap().len(), 200);
    assert_eq!(direct_needle_200["next_offset"], 200);
    assert_eq!(direct_needle_200["complete"], false);
    let direct_limit_1 = http_get(
        port_b,
        &direct_search_path(&json!({"snapshot_id": snap_b, "q": "needle", "limit": 1})),
    )
    .unwrap();
    assert_eq!(direct_limit_1.0, 200, "{}", direct_limit_1.1);
    let direct_limit_1 = direct_limit_1.1;
    let direct_u = http_get(
        port_b,
        &direct_search_path(&json!({
            "snapshot_id": snap_b,
            "q": "needle file:u.txt",
            "limit": 2
        })),
    )
    .unwrap();
    assert_eq!(direct_u.0, 200, "{}", direct_u.1);
    let direct_u = direct_u.1;
    let hits = direct_u["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 2);
    for (hit, byte_start) in hits.iter().zip(needle_positions.iter()) {
        let (start_line, start_char) = context_search_utf16_position(&raw_unicode, *byte_start);
        let (end_line, end_char) =
            context_search_utf16_position(&raw_unicode, byte_start + b"needle".len());
        assert_eq!(hit["path"], "u.txt");
        assert_eq!(hit["start_byte"], *byte_start as u64);
        assert_eq!(hit["end_byte"], (*byte_start + b"needle".len()) as u64);
        assert_eq!(hit["start_line"], start_line);
        assert_eq!(hit["start_character"], start_char);
        assert_eq!(hit["end_line"], end_line);
        assert_eq!(hit["end_character"], end_char);
        assert_eq!(
            &raw_unicode[*byte_start..*byte_start + b"needle".len()],
            b"needle"
        );
    }
    let direct_emoji = http_get(
        port_b,
        &direct_search_path(&json!({"snapshot_id": snap_b, "q": "😀"})),
    )
    .unwrap();
    assert_eq!(direct_emoji.0, 200, "{}", direct_emoji.1);
    let direct_emoji = direct_emoji.1;
    let emoji_hit = &direct_emoji["hits"][0];
    let emoji_byte = raw_unicode
        .windows("😀".len())
        .position(|window| window == "😀".as_bytes())
        .unwrap();
    let (emoji_line, emoji_char) = context_search_utf16_position(&raw_unicode, emoji_byte);
    assert_eq!(emoji_hit["start_byte"], emoji_byte as u64);
    assert_eq!(emoji_hit["start_line"], emoji_line);
    assert_eq!(emoji_hit["start_character"], emoji_char);
    assert_eq!(emoji_hit["end_character"], emoji_char + 2);
    let direct_many_1 = http_get(
        port_b,
        &direct_search_path(&json!({
            "snapshot_id": snap_b,
            "q": "needle file:many.txt",
            "limit": 1
        })),
    )
    .unwrap();
    assert_eq!(direct_many_1.0, 200, "{}", direct_many_1.1);
    let direct_many_1 = direct_many_1.1;
    let direct_dirty = http_get(
        port_b,
        &direct_search_path(&json!({"snapshot_id": snap_b, "q": "dirty_only_marker"})),
    )
    .unwrap();
    assert_eq!(direct_dirty.0, 200, "{}", direct_dirty.1);
    let direct_dirty = direct_dirty.1;
    assert!(direct_dirty["hits"].as_array().unwrap().is_empty());
    assert_eq!(direct_dirty["complete"], true);

    assert_eq!(out[5]["data"], direct_needle);
    assert_eq!(out[6]["data"], direct_needle_200);
    assert_eq!(out[7]["data"], direct_limit_1);
    assert_eq!(out[8]["data"], direct_limit_1);
    assert_eq!(out[9]["data"], direct_u);
    assert_eq!(out[10]["data"], direct_emoji);
    assert_eq!(out[11]["data"], direct_many_1);
    assert_eq!(out[12]["data"], direct_dirty);

    // Old GET limit clamp behavior is unchanged; empty q is top-level GET 400
    // while context isolates it as an item-local 200 error (asserted above).
    let get_limit0 = http_get(
        port_b,
        &direct_search_path(&json!({"snapshot_id": snap_b, "q": "needle", "limit": 0})),
    )
    .unwrap();
    assert_eq!(get_limit0.0, 200, "{}", get_limit0.1);
    assert_eq!(get_limit0.1, direct_limit_1);
    let get_limit999 = http_get(
        port_b,
        &direct_search_path(&json!({"snapshot_id": snap_b, "q": "needle", "limit": 999})),
    )
    .unwrap();
    assert_eq!(get_limit999.0, 200, "{}", get_limit999.1);
    assert_eq!(get_limit999.1, direct_needle_200);
    let get_empty = http_get(
        port_b,
        &direct_search_path(&json!({"snapshot_id": snap_b, "q": ""})),
    )
    .unwrap();
    assert_eq!(get_empty.0, 400, "{}", get_empty.1);
    assert_eq!(get_empty.1["code"], "bad_request");

    // Wrong pin remains a batch-level typed 409 with re-pin hint and pin
    // priority over item-local semantic validation; no retry/repin/fallback.
    let wrong = check_context_error_parity(
        &mut client_b,
        port_b,
        json!({"snapshot_id": snap_a, "items": [{"kind": "search", "q": "needle"}]}),
        409,
    );
    assert_eq!(wrong["code"], "snapshot_mismatch");
    assert!(wrong.get("items").is_none(), "{wrong}");
    let wrong_priority = check_context_error_parity(
        &mut client_b,
        port_b,
        json!({
            "snapshot_id": snap_a,
            "items": [
                {"kind": "search", "q": "needle", "limit": 0},
                {"kind": "file", "path": "demo.c"}
            ]
        }),
        409,
    );
    assert_eq!(wrong_priority["code"], "snapshot_mismatch");
    assert!(wrong_priority.get("items").is_none(), "{wrong_priority}");

    let (stdout, stderr) = client_b.finish();
    assert!(!stdout.is_empty());
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    server_a.stop();
    server_b.stop();
}

fn context_search_budget_file(per_file: usize) -> String {
    let mut content = String::with_capacity(per_file + 64);
    content.push_str("ab\n");
    while content.len() < per_file {
        content.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n");
    }
    content.truncate(per_file);
    content
}

#[test]
fn mcp_stdio_context_search_real_tcp_shared_work_and_output_budgets() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let idx = tmp.path().join("index");
    init_relationship_git(&corpus);
    let per_file = 600 * 1024usize;
    for (name, data) in [
        ("a.txt", context_search_budget_file(per_file)),
        ("b.txt", context_search_budget_file(per_file)),
        ("c.txt", context_search_budget_file(per_file)),
    ] {
        write_file(&corpus, name, &data);
    }
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "budget fixture"]);
    build_index(&IndexOptions::new(&corpus, &idx)).unwrap();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let mut server = start_server(binary, &corpus, &idx, port);
    let snap = stats_snapshot(port);
    let mut client = init_relationship_client(binary, port, "mcp-context-search-work");

    let (status, direct) = http_get(
        port,
        &direct_search_path(&json!({"snapshot_id": snap, "q": "ab"})),
    )
    .unwrap();
    assert_eq!(status, 200, "{direct}");
    assert_eq!(direct["full_scan"], true);
    assert_eq!(direct["candidate_files"], 3);
    assert_eq!(direct["scanned_files"], 3);
    assert_eq!(direct["hits"].as_array().unwrap().len(), 3);

    let single = check_context_parity(
        &mut client,
        port,
        json!({"snapshot_id": snap, "items": [{"kind": "search", "q": "ab"}]}),
    );
    assert_eq!(single["response"]["complete"], true, "{single}");
    assert_eq!(single["response"]["items"][0]["data"], direct);
    assert_eq!(
        single["response"]["work"]["file_bytes_read"],
        (6 * per_file) as u64,
        "{single}"
    );

    let repeated_items: Vec<Value> = (0..16)
        .map(|_| json!({"kind": "search", "q": "ab"}))
        .collect();
    let body = json!({"snapshot_id": snap, "items": repeated_items});
    let batch = check_context_parity(&mut client, port, body.clone());
    let response = &batch["response"];
    assert_eq!(response["complete"], false, "{response}");
    assert_eq!(
        response["limit_status"]["kind"], "request_work_bytes",
        "{response}"
    );
    assert_eq!(
        response["limit_status"]["limit"],
        8 * 1024 * 1024,
        "{response}"
    );
    let expected_used = (13 * per_file) as u64;
    assert_eq!(
        response["work"]["file_bytes_read"], expected_used,
        "{response}"
    );
    assert_eq!(
        response["limit_status"]["used"], expected_used,
        "{response}"
    );
    assert!(8 * 1024 * 1024 - expected_used < per_file as u64);
    let out = response["items"].as_array().unwrap();
    assert_eq!(out.len(), 16);
    assert_eq!(out[0]["ok"], true, "{}", out[0]);
    assert_eq!(out[1]["ok"], true, "{}", out[1]);
    assert_eq!(out[0]["data"], direct);
    assert_eq!(out[1]["data"], direct);
    assert_eq!(out[2]["ok"], false, "{}", out[2]);
    assert!(out[2].get("data").is_none(), "{}", out[2]);
    assert_eq!(out[2]["error"]["code"], "batch_limit_exceeded");
    assert_eq!(
        out[2]["error"]["limit"]["kind"], "request_work_bytes",
        "{}",
        out[2]
    );
    assert_eq!(out[2]["error"]["limit"]["used"], expected_used);
    for item in &out[3..] {
        assert_eq!(item["error"]["code"], "batch_limit_exceeded", "{item}");
        assert!(item["error"]["error"]
            .as_str()
            .unwrap()
            .contains("not processed"));
        assert!(item.get("data").is_none(), "{item}");
    }
    assert_eq!(response["work"]["search_items_ok"], 2);
    assert_eq!(response["work"]["items_processed"], 3);
    assert_eq!(response["work"]["successful_items"], 2);
    assert_eq!(response["work"]["failed_items"], 1);
    assert_eq!(response["work"]["skipped_items"], 13);
    assert!(response["response_bytes"].as_u64().unwrap() <= 2 * 1024 * 1024);
    assert_eq!(response["work"]["budget"]["deadline_ms"], 5000);
    assert_eq!(batch["limits"]["budget"], response["work"]["budget"]);

    // Repeated request is deterministic, carries no budget state, and the old
    // GET /api/v1/search still works normally.
    let repeat = check_context_parity(&mut client, port, body);
    assert_eq!(repeat["response"], *response);
    let (status, get_again) = http_get(
        port,
        &direct_search_path(&json!({"snapshot_id": snap, "q": "ab"})),
    )
    .unwrap();
    assert_eq!(status, 200);
    assert_eq!(get_again, direct);
    let (stdout_work, stderr_work) = client.finish();
    assert!(!stdout_work.is_empty());
    assert!(stderr_work.is_empty(), "unexpected stderr: {stderr_work}");
    server.stop();

    // 2 MiB output cap with search items on real TCP/stdio.
    let tmp2 = tempfile::tempdir().unwrap();
    let corpus2 = tmp2.path().join("corpus");
    let idx2 = tmp2.path().join("index");
    init_relationship_git(&corpus2);
    let long_path = format!("{}.txt", "p".repeat(170));
    let noise = "\"\\".repeat(50);
    let noisy = format!("{noise}needle{noise}");
    let mut content = String::new();
    for _ in 0..200 {
        content.push_str(&noisy);
        content.push('\n');
    }
    write_file(&corpus2, &long_path, &content);
    git(&corpus2, &["add", "-A"]);
    git(&corpus2, &["commit", "-q", "-m", "output fixture"]);
    build_index(&IndexOptions::new(&corpus2, &idx2)).unwrap();
    let port2 = free_port();
    let mut server2 = start_server(binary, &corpus2, &idx2, port2);
    let snap2 = stats_snapshot(port2);
    let mut client2 = init_relationship_client(binary, port2, "mcp-context-search-output");
    let (status, direct2) = http_get(
        port2,
        &direct_search_path(&json!({
            "snapshot_id": snap2,
            "q": "needle",
            "limit": 200
        })),
    )
    .unwrap();
    assert_eq!(status, 200, "{direct2}");
    assert_eq!(direct2["hits"].as_array().unwrap().len(), 200);
    let items2: Vec<Value> = (0..16)
        .map(|_| json!({"kind": "search", "q": "needle", "limit": 200}))
        .collect();
    let cap = check_context_parity(
        &mut client2,
        port2,
        json!({"snapshot_id": snap2, "items": items2}),
    );
    let cap_response = &cap["response"];
    assert_eq!(cap_response["complete"], false, "{cap_response}");
    assert_eq!(
        cap_response["limit_status"]["kind"], "response_bytes",
        "{cap_response}"
    );
    assert_eq!(
        cap_response["limit_status"]["limit"],
        2 * 1024 * 1024,
        "{cap_response}"
    );
    assert!(cap_response["response_bytes"].as_u64().unwrap() <= 2 * 1024 * 1024);
    let out2 = cap_response["items"].as_array().unwrap();
    assert_eq!(out2.len(), 16);
    let first_limit = out2
        .iter()
        .position(|item| item["ok"] == false)
        .expect("output limit must trigger");
    assert!(first_limit > 0, "{cap_response}");
    for item in &out2[..first_limit] {
        assert_eq!(item["ok"], true, "{item}");
        assert_eq!(item["data"], direct2);
    }
    assert!(
        out2[first_limit].get("data").is_none(),
        "{}",
        out2[first_limit]
    );
    assert_eq!(
        out2[first_limit]["error"]["code"], "batch_limit_exceeded",
        "{}",
        out2[first_limit]
    );
    assert_eq!(
        out2[first_limit]["error"]["limit"]["kind"], "response_bytes",
        "{}",
        out2[first_limit]
    );
    for item in &out2[first_limit + 1..] {
        assert_eq!(item["error"]["code"], "batch_limit_exceeded", "{item}");
        assert!(item["error"]["error"]
            .as_str()
            .unwrap()
            .contains("not processed"));
    }
    assert_eq!(cap_response["work"]["search_items_ok"], first_limit as u64);
    let (stdout_output, stderr_output) = client2.finish();
    assert!(!stdout_output.is_empty());
    assert!(
        stderr_output.is_empty(),
        "unexpected stderr: {stderr_output}"
    );
    server2.stop();
}

fn encode_search_component(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

fn direct_search_path(args: &Value) -> String {
    let mut pairs = vec![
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
    format!(
        "/api/v1/search?{}",
        pairs
            .iter()
            .map(|(key, value)| format!("{key}={}", encode_search_component(value)))
            .collect::<Vec<_>>()
            .join("&")
    )
}

fn check_search_parity(client: &mut McpClient, port: u16, args: Value) -> Value {
    let result = client.call_tool("openxref_search", args.clone());
    assert_eq!(result["result"]["isError"], false, "{result}");
    let structured = &result["result"]["structuredContent"];
    let (status, direct) = http_get(port, &direct_search_path(&args)).unwrap();
    assert_eq!(status, 200, "{direct}");
    assert_eq!(
        structured["response"], direct,
        "MCP search response must equal one direct GET /api/v1/search"
    );
    assert_eq!(structured["snapshot_id"], direct["snapshot_id"]);
    assert_eq!(
        structured["provenance"],
        json!({
            "endpoint": "/api/v1/search",
            "snapshot_id": direct["snapshot_id"],
        })
    );
    assert_eq!(
        structured["requested"],
        json!({
            "q": args["q"],
            "limit": args.get("limit").cloned().unwrap_or(Value::Null),
            "offset": args.get("offset").cloned().unwrap_or(Value::Null),
        })
    );
    assert_eq!(structured["limits"]["complete"], direct["complete"]);
    assert_eq!(structured["limits"]["truncated"], direct["truncated"]);
    assert_eq!(structured["limits"]["next_offset"], direct["next_offset"]);
    assert_eq!(
        structured["limits"]["returned_hits"],
        direct["hits"].as_array().unwrap().len()
    );
    assert_eq!(
        structured["limits"]["candidate_files"],
        direct["candidate_files"]
    );
    assert_eq!(
        structured["limits"]["scanned_files"],
        direct["scanned_files"]
    );
    assert_eq!(structured["limits"]["full_scan"], direct["full_scan"]);
    let text = result["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(text).unwrap(), *structured);
    structured.clone()
}

fn check_search_error_parity(
    client: &mut McpClient,
    port: u16,
    args: Value,
    expected_status: u16,
) -> Value {
    let result = client.call_tool("openxref_search", args.clone());
    assert_eq!(result["result"]["isError"], true, "{result}");
    let (status, direct) = http_get(port, &direct_search_path(&args)).unwrap();
    assert_eq!(status, expected_status, "{direct}");
    let structured = &result["result"]["structuredContent"];
    assert_eq!(structured, &direct, "MCP/HTTP search error parity");
    assert!(structured.get("response").is_none(), "{structured}");
    assert_eq!(
        result["result"]["_meta"]["http_status"], expected_status as u64,
        "{result}"
    );
    if direct["code"] == "snapshot_mismatch" {
        assert!(result["result"]["_meta"]["hint"]
            .as_str()
            .unwrap()
            .contains("re-pin"));
    }
    structured.clone()
}

#[test]
fn mcp_stdio_search_parity_ab_git_dirty_paging_encoding_filters_and_truncation() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let idx_a = tmp.path().join("index-a");
    let idx_b = tmp.path().join("index-b");
    init_relationship_git(&corpus);
    write_file(
        &corpus,
        "src/a.c",
        "int needle_alpha(void) { return 1; } // A+B literal\n\
         // NEEDLE line 2 phrase\n",
    );
    write_file(
        &corpus,
        "src/中文 space+%&.c",
        "int unicode_token(void) { return 0; } /* 中文 😀 A+B A B A%2BB & */\n",
    );
    write_file(
        &corpus,
        "src/page.txt",
        "pagetoken one\npagetoken two\npagetoken three\n",
    );
    write_file(
        &corpus,
        "src/zz_page.txt",
        "pagetoken four\npagetoken five\n",
    );
    write_file(
        &corpus,
        "src/same.c",
        "int same_a(void) { return 0; } // GEN_A_MARKER shared_token\n",
    );
    write_file(
        &corpus,
        "src/dense.txt",
        &(0..501).map(|_| "densehit\n").collect::<String>(),
    );
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation A"]);
    build_index(&IndexOptions::new(&corpus, &idx_a)).unwrap();
    write_file(
        &corpus,
        "src/same.c",
        "int same_b(void) { return 1; } // GEN_B_MARKER shared_token\n",
    );
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation B"]);
    build_index(&IndexOptions::new(&corpus, &idx_b)).unwrap();
    // Live worktree is dirty after both snapshots were built; neither fixed
    // server may leak it and old retained A remains readable through server A.
    write_file(
        &corpus,
        "src/same.c",
        "int dirty(void) { return 2; } // DIRTY_LIVE_MARKER shared_token\n",
    );

    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let mut server_a = start_server(binary, &corpus, &idx_a, port_a);
    let snap_a = stats_snapshot(port_a);
    let port_b = free_port();
    let mut server_b = start_server(binary, &corpus, &idx_b, port_b);
    let snap_b = stats_snapshot(port_b);
    assert_ne!(snap_a, snap_b);
    let mut client_a = init_relationship_client(binary, port_a, "mcp-search-a");
    let listed = client_a.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 29);
    let search_tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_search")
        .expect("openxref_search tool definition");
    assert_eq!(
        search_tool["inputSchema"]["required"],
        json!(["snapshot_id", "q"])
    );
    assert_eq!(search_tool["inputSchema"]["additionalProperties"], false);
    assert_eq!(
        search_tool["inputSchema"]["properties"]["snapshot_id"]["minLength"],
        1
    );
    assert_eq!(
        search_tool["inputSchema"]["properties"]["q"]["type"],
        "string"
    );
    assert_eq!(
        search_tool["inputSchema"]["properties"]["limit"]["minimum"],
        1
    );
    assert_eq!(
        search_tool["inputSchema"]["properties"]["limit"]["maximum"],
        200
    );
    assert_eq!(
        search_tool["inputSchema"]["properties"]["limit"]["default"],
        100
    );
    assert_eq!(
        search_tool["inputSchema"]["properties"]["offset"]["minimum"],
        0
    );
    assert_eq!(
        search_tool["inputSchema"]["properties"]["offset"]["maximum"],
        10_000
    );
    assert_eq!(
        search_tool["inputSchema"]["properties"]["offset"]["default"],
        0
    );
    let search_props = search_tool["inputSchema"]["properties"]
        .as_object()
        .unwrap();
    assert_eq!(search_props.len(), 5);
    assert_eq!(search_props["mount"]["type"], "string");
    assert!(search_props["mount"].get("minLength").is_none());
    assert!(search_props["mount"].get("maxLength").is_none());
    let mount_description = search_props["mount"]["description"].as_str().unwrap();
    for needle in [
        "literal explicit mount selector",
        "scope_evidence=1",
        "400 bad_request",
        "zero backend request",
        "no trim",
        "nine-field",
        "requested.mount",
        "provenance.mount",
        "direct HTTP field parity",
    ] {
        assert!(
            mount_description.contains(needle),
            "{needle}: {mount_description}"
        );
    }
    let search_description = search_tool["description"].as_str().unwrap();
    for needle in [
        "GET /api/v1/search",
        "1..=200",
        "0..=10000",
        "no trim",
        "encoded once",
        "auto-paginates",
        "retries",
        "switches generations",
        "optional literal string mount",
        "scope_evidence=1",
        "zero backend request",
        "closed nine-field",
        "segment boundary",
        "requested.mount",
        "provenance.mount",
        "old eight-field",
        "400/404/409/503/504",
    ] {
        assert!(
            search_description.contains(needle),
            "{needle}: {search_description}"
        );
    }
    assert_eq!(search_tool["annotations"]["readOnlyHint"], true);
    assert_eq!(search_tool["annotations"]["destructiveHint"], false);
    assert_eq!(search_tool["annotations"]["idempotentHint"], true);
    assert_eq!(search_tool["annotations"]["openWorldHint"], false);

    // Literal/space/+/%/&/Unicode/emoji, phrase, regex and lang/path/case
    // filters are forwarded as raw query text and match direct HTTP exactly.
    let query_cases = [
        "A+B",
        "A B",
        "A%2BB",
        "中文 😀",
        "&",
        "\"NEEDLE line 2\"",
        "/needle_alpha\\(void\\)/",
        "case:yes NEEDLE lang:c path:src/",
        "file:中文 lang:c 中文",
    ];
    for q in query_cases {
        let args = json!({
            "snapshot_id": snap_a,
            "q": q,
            "limit": 50,
            "offset": 0
        });
        let structured = check_search_parity(&mut client_a, port_a, args);
        assert_eq!(structured["requested"]["q"], q);
        assert!(
            !structured["response"]["hits"]
                .as_array()
                .unwrap()
                .is_empty(),
            "query {q:?} must hit fixture: {structured}"
        );
    }

    // Defaults omit limit/offset and use the HTTP defaults; explicit offset
    // paging uses only returned next_offset and merges to HTTP full order.
    let default_args = json!({"snapshot_id": snap_a, "q": "pagetoken"});
    let default_response = check_search_parity(&mut client_a, port_a, default_args);
    assert_eq!(default_response["requested"]["limit"], Value::Null);
    assert_eq!(default_response["requested"]["offset"], Value::Null);
    let all_hits = default_response["response"]["hits"].clone();
    assert_eq!(all_hits.as_array().unwrap().len(), 5);
    let mut merged = Vec::new();
    let mut offset: Option<u64> = Some(0);
    let mut pages = 0usize;
    while let Some(current_offset) = offset {
        let page = check_search_parity(
            &mut client_a,
            port_a,
            json!({
                "snapshot_id": snap_a,
                "q": "pagetoken",
                "limit": 2,
                "offset": current_offset
            }),
        );
        let hits = page["response"]["hits"].as_array().unwrap();
        assert!(hits.len() <= 2, "{page}");
        merged.extend(hits.iter().cloned());
        offset = page["response"]["next_offset"].as_u64();
        pages += 1;
        assert!(pages <= 10);
    }
    assert_eq!(pages, 3);
    assert_eq!(Value::Array(merged), all_hits);
    let last_page = check_search_parity(
        &mut client_a,
        port_a,
        json!({"snapshot_id": snap_a, "q": "pagetoken", "limit": 2, "offset": 4}),
    );
    assert_eq!(last_page["response"]["complete"], true);
    assert_eq!(last_page["response"]["next_offset"], Value::Null);

    // Dense single-file retained-hit cap: partial page and empty incomplete
    // tail are distinct from a genuinely complete empty result.
    let dense_first = check_search_parity(
        &mut client_a,
        port_a,
        json!({"snapshot_id": snap_a, "q": "densehit", "limit": 100, "offset": 0}),
    );
    assert_eq!(
        dense_first["response"]["hits"].as_array().unwrap().len(),
        100
    );
    assert_eq!(dense_first["response"]["truncated"], true);
    assert_eq!(dense_first["response"]["complete"], false);
    assert_eq!(dense_first["response"]["next_offset"], 100);
    let dense_tail = check_search_parity(
        &mut client_a,
        port_a,
        json!({"snapshot_id": snap_a, "q": "densehit", "limit": 100, "offset": 400}),
    );
    assert_eq!(
        dense_tail["response"]["hits"].as_array().unwrap().len(),
        100
    );
    assert_eq!(dense_tail["response"]["truncated"], true);
    assert_eq!(dense_tail["response"]["complete"], false);
    assert_eq!(dense_tail["response"]["next_offset"], Value::Null);
    let dense_empty_incomplete = check_search_parity(
        &mut client_a,
        port_a,
        json!({"snapshot_id": snap_a, "q": "densehit", "limit": 100, "offset": 500}),
    );
    assert_eq!(dense_empty_incomplete["response"]["hits"], json!([]));
    assert_eq!(dense_empty_incomplete["response"]["truncated"], true);
    assert_eq!(dense_empty_incomplete["response"]["complete"], false);
    assert_eq!(
        dense_empty_incomplete["response"]["next_offset"],
        Value::Null
    );
    let zero = check_search_parity(
        &mut client_a,
        port_a,
        json!({"snapshot_id": snap_a, "q": "zzzz_no_such_token_9f3a"}),
    );
    assert_eq!(zero["response"]["hits"], json!([]));
    assert_eq!(zero["response"]["complete"], true);
    assert_eq!(zero["response"]["truncated"], false);
    assert_eq!(zero["response"]["next_offset"], Value::Null);
    assert_eq!(zero["limits"]["complete"], true);
    assert_eq!(zero["limits"]["returned_hits"], 0);

    // Explicitly invalid offset reaches the real HTTP typed error; invalid
    // limit is rejected locally before any backend call.
    let bad_offset = check_search_error_parity(
        &mut client_a,
        port_a,
        json!({"snapshot_id": snap_a, "q": "needle", "offset": 10_001}),
        400,
    );
    assert_eq!(bad_offset["code"], "bad_request");
    for bad_limit in [0usize, 201] {
        let result = client_a.call_tool(
            "openxref_search",
            json!({"snapshot_id": snap_a, "q": "needle", "limit": bad_limit}),
        );
        assert_eq!(result["result"]["isError"], true, "{result}");
        let error = &result["result"]["structuredContent"];
        assert_eq!(error["code"], "bad_request", "{result}");
        assert_eq!(error["retryable"], false, "{result}");
        assert!(error.get("response").is_none(), "{result}");
        assert_eq!(result["result"]["_meta"]["http_status"], 400, "{result}");
    }
    let same_a = check_search_parity(
        &mut client_a,
        port_a,
        json!({"snapshot_id": snap_a, "q": "shared_token"}),
    );
    let hit_text_a = same_a["response"]["hits"][0]["text"].as_str().unwrap();
    assert!(hit_text_a.contains("GEN_A_MARKER"), "{same_a}");
    assert!(!hit_text_a.contains("GEN_B_MARKER"), "{same_a}");
    assert!(!hit_text_a.contains("DIRTY_LIVE_MARKER"), "{same_a}");
    let dirty_a = check_search_parity(
        &mut client_a,
        port_a,
        json!({"snapshot_id": snap_a, "q": "DIRTY_LIVE_MARKER"}),
    );
    assert_eq!(dirty_a["response"]["hits"], json!([]));
    let (stdout_a, stderr_a) = client_a.finish();
    assert!(!stdout_a.is_empty());
    assert!(stderr_a.is_empty(), "unexpected stderr: {stderr_a}");

    // Generation B has different content at the same relative path, while
    // dirty worktree content is invisible on both A and B servers.
    let mut client_b = init_relationship_client(binary, port_b, "mcp-search-b");
    let same_b = check_search_parity(
        &mut client_b,
        port_b,
        json!({"snapshot_id": snap_b, "q": "shared_token"}),
    );
    let hit_text = same_b["response"]["hits"][0]["text"].as_str().unwrap();
    assert!(hit_text.contains("GEN_B_MARKER"), "{same_b}");
    assert!(!hit_text.contains("GEN_A_MARKER"), "{same_b}");
    assert!(!hit_text.contains("DIRTY_LIVE_MARKER"), "{same_b}");
    let a_only_b = check_search_parity(
        &mut client_b,
        port_b,
        json!({"snapshot_id": snap_b, "q": "GEN_A_MARKER"}),
    );
    assert_eq!(a_only_b["response"]["hits"], json!([]));
    assert_eq!(a_only_b["response"]["complete"], true);
    let dirty_b = check_search_parity(
        &mut client_b,
        port_b,
        json!({"snapshot_id": snap_b, "q": "DIRTY_LIVE_MARKER"}),
    );
    assert_eq!(dirty_b["response"]["hits"], json!([]));
    let old_pin_b = check_search_error_parity(
        &mut client_b,
        port_b,
        json!({"snapshot_id": snap_a, "q": "needle"}),
        409,
    );
    assert_eq!(old_pin_b["code"], "snapshot_mismatch");
    let wrong_pin_b = check_search_error_parity(
        &mut client_b,
        port_b,
        json!({"snapshot_id": snap_a, "q": "pagedtoken"}),
        409,
    );
    assert_eq!(wrong_pin_b["code"], "snapshot_mismatch");
    let (stdout_b, stderr_b) = client_b.finish();
    assert!(!stdout_b.is_empty());
    assert!(stderr_b.is_empty(), "unexpected stderr: {stderr_b}");
    server_a.stop();
    server_b.stop();
}

fn mock_search_response(snapshot: &str) -> Value {
    json!({
        "snapshot_id": snapshot,
        "hits": [
            {
                "path": "src/a.c",
                "kind": "match",
                "text": "A+B %2BB & 中文 😀",
                "start_byte": 4,
                "end_byte": 7,
                "start_line": 0,
                "start_character": 4,
                "end_line": 0,
                "end_character": 7,
                "highlight_start": 4,
                "highlight_end": 7
            }
        ],
        "next_offset": null,
        "complete": true,
        "truncated": false,
        "candidate_files": 1,
        "scanned_files": 1,
        "full_scan": false
    })
}

#[test]
fn mcp_stdio_search_single_get_encoding_schema_local_validation_and_typed_errors() {
    let mock = MockBackend::start(|request| {
        let target = &request.target;
        if target.contains("q=deadline") {
            return mock_json_response(
                504,
                "Gateway Timeout",
                &json!({
                    "error": "search deadline exceeded during evaluation",
                    "code": "search_deadline_exceeded",
                    "retryable": false
                }),
            );
        }
        if target.contains("q=busy") {
            return mock_json_response(
                503,
                "Service Unavailable",
                &json!({
                    "error": "query queue exceeded 10000 ms",
                    "code": "busy",
                    "retryable": true
                }),
            );
        }
        if target.contains("q=huge") {
            return format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                32 * 1024 * 1024 + 1
            )
            .into_bytes();
        }
        if target.contains("q=wrongpin") {
            return mock_json_response(200, "OK", &mock_search_response("other-pin"));
        }
        mock_json_response(200, "OK", &mock_search_response("mock-pin"))
    });
    let binary = env!("CARGO_BIN_EXE_xref");
    let mut client = McpClient::start(binary, &mock.url());
    client.request(
        "initialize",
        json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "mcp-search-mock", "version": "1.0"}
        }),
    );
    client.notify("notifications/initialized", json!({}));

    let special_q = "A+B %2BB & 中文 😀";
    let args = json!({
        "snapshot_id": "mock-pin",
        "q": special_q,
        "limit": 7,
        "offset": 3
    });
    let result = client.call_tool("openxref_search", args.clone());
    assert_eq!(result["result"]["isError"], false, "{result}");
    let structured = &result["result"]["structuredContent"];
    let expected_response = mock_search_response("mock-pin");
    assert_eq!(structured["response"], expected_response);
    assert_eq!(
        structured["requested"],
        json!({"q": special_q, "limit": 7, "offset": 3})
    );
    assert_eq!(structured["provenance"]["endpoint"], "/api/v1/search");
    assert_eq!(structured["provenance"]["snapshot_id"], "mock-pin");
    assert_eq!(structured["limits"]["complete"], true);
    assert_eq!(structured["limits"]["returned_hits"], 1);
    assert_eq!(structured["limits"]["next_offset"], Value::Null);
    assert_eq!(structured["limits"]["candidate_files"], 1);
    assert_eq!(structured["limits"]["scanned_files"], 1);
    assert_eq!(structured["limits"]["full_scan"], false);
    let text = result["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(text).unwrap(), *structured);
    thread::sleep(Duration::from_millis(100));
    let recorded = mock.requests();
    assert_eq!(recorded.len(), 1, "one call must be one GET only");
    let request = &recorded[0];
    assert_eq!(request.method, "GET");
    assert_eq!(
        request.target,
        format!(
            "/api/v1/search?snapshot_id=mock-pin&q={}&limit=7&offset=3",
            encode_search_component(special_q)
        )
    );
    assert!(request
        .target
        .contains("q=A%2BB%20%252BB%20%26%20%E4%B8%AD%E6%96%87%20%F0%9F%98%80"));
    assert!(!request.target.contains("q=A+B"));

    // Missing optional limit/offset stay absent so HTTP defaults apply; the
    // wrapper reports null requested values and full response parity.
    let default_result = client.call_tool(
        "openxref_search",
        json!({"snapshot_id": "mock-pin", "q": "A B"}),
    );
    assert_eq!(
        default_result["result"]["isError"], false,
        "{default_result}"
    );
    let default_structured = &default_result["result"]["structuredContent"];
    assert_eq!(
        default_structured["requested"],
        json!({"q": "A B", "limit": null, "offset": null})
    );
    thread::sleep(Duration::from_millis(100));
    let recorded = mock.requests();
    assert_eq!(recorded.len(), 2);
    assert_eq!(
        recorded[1].target,
        "/api/v1/search?snapshot_id=mock-pin&q=A%20B"
    );

    // Local schema/range validation never sends a backend request.
    for invalid in [
        json!({"q": "needle"}),
        json!({"snapshot_id": " ", "q": "needle"}),
        json!({"snapshot_id": "mock-pin"}),
        json!({"snapshot_id": "mock-pin", "q": "needle", "extra": true}),
        json!({"snapshot_id": "mock-pin", "q": "needle", "limit": 0}),
        json!({"snapshot_id": "mock-pin", "q": "needle", "limit": 201}),
        json!({"snapshot_id": "mock-pin", "q": "needle", "limit": -1}),
        json!({"snapshot_id": "mock-pin", "q": "needle", "offset": -1}),
        json!({"snapshot_id": "mock-pin", "q": "needle", "limit": "1"}),
        json!({"snapshot_id": null, "q": "needle"}),
    ] {
        let result = client.call_tool("openxref_search", invalid.clone());
        assert_eq!(result["result"]["isError"], true, "{invalid}: {result}");
        let error = &result["result"]["structuredContent"];
        assert_eq!(error["code"], "bad_request", "{invalid}: {result}");
        assert_eq!(error["retryable"], false, "{invalid}: {result}");
        assert!(error.get("response").is_none(), "{invalid}: {result}");
        assert_eq!(
            result["result"]["_meta"]["http_status"], 400,
            "{invalid}: {result}"
        );
    }
    thread::sleep(Duration::from_millis(100));
    assert_eq!(
        mock.requests().len(),
        2,
        "invalid local arguments must not touch the backend"
    );

    // Real HTTP typed 504 deadline and 503 busy are single-request errors,
    // never fake empty success and never retried by the adapter.
    let deadline = client.call_tool(
        "openxref_search",
        json!({"snapshot_id": "mock-pin", "q": "deadline"}),
    );
    assert_eq!(deadline["result"]["isError"], true, "{deadline}");
    assert_eq!(
        deadline["result"]["structuredContent"],
        json!({
            "error": "search deadline exceeded during evaluation",
            "code": "search_deadline_exceeded",
            "retryable": false
        })
    );
    assert!(deadline["result"]["structuredContent"]
        .get("response")
        .is_none());
    assert_eq!(deadline["result"]["_meta"]["http_status"], 504);
    thread::sleep(Duration::from_millis(80));
    assert_eq!(mock.requests().len(), 3, "504 deadline must not retry");

    let busy = client.call_tool(
        "openxref_search",
        json!({"snapshot_id": "mock-pin", "q": "busy"}),
    );
    assert_eq!(busy["result"]["isError"], true, "{busy}");
    assert_eq!(
        busy["result"]["structuredContent"],
        json!({
            "error": "query queue exceeded 10000 ms",
            "code": "busy",
            "retryable": true
        })
    );
    assert!(busy["result"]["structuredContent"]
        .get("response")
        .is_none());
    assert_eq!(busy["result"]["_meta"]["http_status"], 503);
    thread::sleep(Duration::from_millis(80));
    assert_eq!(mock.requests().len(), 4, "503 busy must not retry");

    // Existing GET transport 32 MiB cap stays bounded/deterministic.
    let huge = client.call_tool(
        "openxref_search",
        json!({"snapshot_id": "mock-pin", "q": "huge"}),
    );
    assert_eq!(huge["result"]["isError"], true, "{huge}");
    let huge_error = &huge["result"]["structuredContent"];
    assert_eq!(huge_error["code"], "response_too_large", "{huge}");
    assert_eq!(huge_error["retryable"], false, "{huge}");
    assert!(huge_error["error"].as_str().unwrap().contains("33554432"));
    assert_eq!(huge["result"]["_meta"]["http_status"], 413);
    thread::sleep(Duration::from_millis(80));
    assert_eq!(
        mock.requests().len(),
        5,
        "oversized response must not retry"
    );

    // 200 response with a different snapshot_id is a typed snapshot mismatch
    // and is never accepted as success or followed by CURRENT fallback.
    let wrong_pin = client.call_tool(
        "openxref_search",
        json!({"snapshot_id": "mock-pin", "q": "wrongpin"}),
    );
    assert_eq!(wrong_pin["result"]["isError"], true, "{wrong_pin}");
    let error = &wrong_pin["result"]["structuredContent"];
    assert_eq!(error["code"], "snapshot_mismatch", "{wrong_pin}");
    assert_eq!(error["retryable"], false, "{wrong_pin}");
    assert!(error["error"].as_str().unwrap().contains("mock-pin"));
    assert!(error.get("response").is_none(), "{wrong_pin}");
    assert_eq!(wrong_pin["result"]["_meta"]["http_status"], 409);
    assert!(wrong_pin["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));
    thread::sleep(Duration::from_millis(80));
    assert_eq!(mock.requests().len(), 6, "wrong 200 pin must not retry");

    let (stdout, stderr) = client.finish();
    assert!(!stdout.is_empty());
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    drop(mock);
}

fn decode_search_component(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap();
                out.push(u8::from_str_radix(hex, 16).unwrap());
                index += 3;
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(out).unwrap()
}

fn mock_query_value(target: &str, key: &str) -> Option<String> {
    let (_, query) = target.split_once('?')?;
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .find_map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            (name == key).then(|| decode_search_component(value))
        })
}

fn mock_scoped_hit(path: &str) -> Value {
    json!({
        "path": path,
        "kind": "match",
        "text": "A+B %2BB & 中文 😀",
        "start_byte": 4,
        "end_byte": 7,
        "start_line": 0,
        "start_character": 4,
        "end_line": 0,
        "end_character": 7,
        "highlight_start": 4,
        "highlight_end": 7
    })
}

fn mock_scoped_search_response(snapshot: &str, mount: &str) -> Value {
    json!({
        "snapshot_id": snapshot,
        "mount": mount,
        "hits": [mock_scoped_hit(&format!("{mount}/src/a.c"))],
        "next_offset": null,
        "complete": true,
        "truncated": false,
        "candidate_files": 1,
        "scanned_files": 1,
        "full_scan": false
    })
}

#[test]
fn mcp_stdio_search_scoped_mount_contract_schema_validation_and_errors() {
    let mock = MockBackend::start(|request| {
        assert_eq!(request.method, "GET");
        if !request.target.starts_with("/api/v1/search?") {
            return mock_json_response(
                500,
                "Internal Server Error",
                &json!({"error": "unexpected route", "code": "internal", "retryable": false}),
            );
        }
        let q = mock_query_value(&request.target, "q").unwrap_or_default();
        let mount = mock_query_value(&request.target, "mount");
        let offset =
            mock_query_value(&request.target, "offset").and_then(|value| value.parse().ok());
        if mount.is_none() {
            return mock_json_response(200, "OK", &mock_search_response("mock-pin"));
        }
        let mount = mount.unwrap_or_default();
        if mount.is_empty()
            || matches!(
                mount.as_str(),
                "/abs" | "a//b" | "a/../b" | "a\\b" | "a:b" | "a/"
            )
        {
            return mock_json_response(
                400,
                "Bad Request",
                &json!({
                    "error": "invalid mount selector",
                    "code": "bad_request",
                    "retryable": false
                }),
            );
        }
        if mount == "unknown-mount" {
            return mock_json_response(
                404,
                "Not Found",
                &json!({
                    "error": "mount selector is not present in this snapshot's workspace mount catalog",
                    "code": "not_found",
                    "retryable": false
                }),
            );
        }
        match q.as_str() {
            "deadline" => {
                return mock_json_response(
                    504,
                    "Gateway Timeout",
                    &json!({
                        "error": "search deadline exceeded during evaluation",
                        "code": "search_deadline_exceeded",
                        "retryable": false
                    }),
                )
            }
            "busy" => {
                return mock_json_response(
                    503,
                    "Service Unavailable",
                    &json!({
                        "error": "query queue exceeded 10000 ms",
                        "code": "busy",
                        "retryable": true
                    }),
                )
            }
            "badreq" => {
                return mock_json_response(
                    400,
                    "Bad Request",
                    &json!({
                        "error": "bad request",
                        "code": "bad_request",
                        "retryable": false
                    }),
                )
            }
            "notfound" => {
                return mock_json_response(
                    404,
                    "Not Found",
                    &json!({
                        "error": "not found",
                        "code": "not_found",
                        "retryable": false
                    }),
                )
            }
            "backend_pin_mismatch" => {
                return mock_json_response(
                    409,
                    "Conflict",
                    &json!({
                        "error": "snapshot mismatch",
                        "code": "snapshot_mismatch",
                        "retryable": false
                    }),
                )
            }
            // Controlled old server that ignores the explicit mount and returns
            // the unscoped old eight-field response: the new MCP must fail
            // closed as typed internal exactly like an old 8-field response,
            // without confusing it with the real old binary that applies #273
            // mount filtering but still lacks #309 evidence.
            "old8_ignored_mount" => {
                return mock_json_response(200, "OK", &mock_search_response("mock-pin"));
            }
            _ => {}
        }
        let mut body = mock_scoped_search_response("mock-pin", &mount);
        let hit_path = format!("{mount}/src/a.c");
        let hit = mock_scoped_hit(&hit_path);
        match q.as_str() {
            "empty_hits" => {
                body["hits"] = json!([]);
                body["candidate_files"] = json!(0);
                body["scanned_files"] = json!(0);
                body["full_scan"] = json!(true);
            }
            "complete_false_null" => {
                body["complete"] = json!(false);
                body["truncated"] = json!(true);
            }
            "complete_false_truncated_false_null" => {
                body["complete"] = json!(false);
            }
            "numeric_next_ok" => {
                let requested_offset = offset.unwrap_or(0);
                body["hits"] = json!([hit.clone(), hit.clone()]);
                body["next_offset"] = json!(requested_offset + 2);
                body["complete"] = json!(false);
                body["truncated"] = json!(false);
                body["candidate_files"] = json!(2);
                body["scanned_files"] = json!(2);
            }
            "hits_at_default_limit" => {
                body["hits"] = Value::Array(vec![hit.clone(); 100]);
                body["candidate_files"] = json!(1);
                body["scanned_files"] = json!(1);
            }
            "nested_path" => {
                body["hits"] = json!([mock_scoped_hit(&format!("{mount}/tools/src/x.c"))]);
            }
            "path_equal_mount" => {
                body["hits"] = json!([mock_scoped_hit(&mount)]);
            }
            "highlight_null" => {
                body["hits"][0]["highlight_start"] = Value::Null;
                body["hits"][0]["highlight_end"] = Value::Null;
            }
            "wrongpin200" => {
                body["snapshot_id"] = json!("other-pin");
            }
            "wrongpin_bad_mount" => {
                body["snapshot_id"] = json!("other-pin");
                body["mount"] = Value::Null;
            }
            "old8" => {
                body.as_object_mut().unwrap().remove("mount");
            }
            "old8_empty" => {
                body.as_object_mut().unwrap().remove("mount");
                body["hits"] = json!([]);
            }
            "missing_mount" => {
                body.as_object_mut().unwrap().remove("mount");
            }
            "null_mount" => {
                body["mount"] = Value::Null;
            }
            "empty_null_mount" => {
                body["hits"] = json!([]);
                body["mount"] = Value::Null;
            }
            "wrong_mount" => {
                body["mount"] = json!("other");
            }
            "wrong_mount_nested" => {
                body["mount"] = json!(format!("{mount}/tools"));
            }
            "extra_top" => {
                body["extra"] = json!(true);
            }
            "missing_field" => {
                body.as_object_mut().unwrap().remove("full_scan");
            }
            "hits_not_array" => {
                body["hits"] = json!({});
            }
            "hit_extra" => {
                body["hits"][0]["extra"] = json!(true);
            }
            "hit_missing" => {
                body["hits"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("highlight_start");
            }
            "hit_bad_path" => {
                body["hits"][0]["path"] = json!(7);
            }
            "hit_bad_kind" => {
                body["hits"][0]["kind"] = Value::Null;
            }
            "hit_bad_text" => {
                body["hits"][0]["text"] = json!([]);
            }
            "hit_bad_coord_negative" => {
                body["hits"][0]["start_byte"] = json!(-1);
            }
            "hit_bad_coord_float" => {
                body["hits"][0]["end_byte"] = json!(7.5);
            }
            "hit_bad_coord_string" => {
                body["hits"][0]["start_line"] = json!("0");
            }
            "hit_bad_coord_null" => {
                body["hits"][0]["start_character"] = Value::Null;
            }
            "hit_bad_highlight_negative" => {
                body["hits"][0]["highlight_start"] = json!(-1);
            }
            "hit_bad_highlight_string" => {
                body["hits"][0]["highlight_end"] = json!("7");
            }
            "hit_bad_highlight_bool" => {
                body["hits"][0]["highlight_start"] = json!(true);
            }
            "neighbor_path" => {
                body["hits"] = json!([mock_scoped_hit(&format!("{mount}2/src/a.c"))]);
            }
            "neighbor_prefix_path" => {
                body["hits"] = json!([mock_scoped_hit(&format!("{mount}b/src/a.c"))]);
            }
            "hits_over_limit" => {
                body["hits"] = json!([hit.clone(), hit.clone()]);
            }
            "hits_over_default_limit" => {
                body["hits"] = Value::Array(vec![hit.clone(); 101]);
            }
            "complete_true_truncated_true" => {
                body["truncated"] = json!(true);
            }
            "complete_true_next_numeric" => {
                body["next_offset"] = json!(1);
            }
            "next_too_large" => {
                body["complete"] = json!(false);
                body["next_offset"] = json!(10_001);
            }
            "next_wrong_value" => {
                body["complete"] = json!(false);
                body["next_offset"] = json!(2);
            }
            "empty_numeric_next" => {
                let requested_offset = offset.unwrap_or(0);
                body["hits"] = json!([]);
                body["complete"] = json!(false);
                body["truncated"] = json!(false);
                body["next_offset"] = json!(requested_offset);
            }
            "scanned_gt_candidate" => {
                body["candidate_files"] = json!(1);
                body["scanned_files"] = json!(2);
            }
            "hits_scanned_zero" => {
                body["candidate_files"] = json!(1);
                body["scanned_files"] = json!(0);
            }
            "candidate_negative" => {
                body["candidate_files"] = json!(-1);
            }
            "candidate_float" => {
                body["candidate_files"] = json!(1.0);
            }
            "scanned_float" => {
                body["scanned_files"] = json!(1.5);
            }
            "full_scan_not_bool" => {
                body["full_scan"] = json!("false");
            }
            "next_type_bad" => {
                body["next_offset"] = json!("1");
            }
            "complete_not_bool" => {
                body["complete"] = json!("true");
            }
            "truncated_not_bool" => {
                body["truncated"] = json!(0);
            }
            "noncanonical_mount" => {}
            _ => {}
        }
        mock_json_response(200, "OK", &body)
    });
    let binary = env!("CARGO_BIN_EXE_xref");
    let mut client = McpClient::start(binary, &mock.url());
    let init = client.request(
        "initialize",
        json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "mcp-search-mount-mock", "version": "1.0"}
        }),
    );
    let instructions = init["result"]["instructions"].as_str().unwrap();
    for needle in [
        "openxref_search",
        "scope_evidence=1",
        "requested.mount",
        "provenance.mount",
        "closed nine-field",
        "eight-field",
    ] {
        assert!(instructions.contains(needle), "{needle}: {instructions}");
    }
    client.notify("notifications/initialized", json!({}));

    // Tools inventory keeps the existing 28 tools in their original relative order plus
    // the appended symbols_prefix_pages tool (29 total);
    // only openxref_search gains the optional literal string mount property.
    let listed = client.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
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
    let search_tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_search")
        .expect("openxref_search tool definition");
    assert_eq!(
        search_tool["inputSchema"]["required"],
        json!(["snapshot_id", "q"])
    );
    assert_eq!(search_tool["inputSchema"]["additionalProperties"], false);
    let search_props = search_tool["inputSchema"]["properties"]
        .as_object()
        .unwrap();
    let mut search_prop_names: Vec<&str> = search_props.keys().map(String::as_str).collect();
    search_prop_names.sort_unstable();
    assert_eq!(
        search_prop_names,
        ["limit", "mount", "offset", "q", "snapshot_id"]
    );
    assert_eq!(search_props["mount"]["type"], "string");
    assert!(search_props["mount"].get("minLength").is_none());
    assert!(search_props["mount"].get("maxLength").is_none());
    let mount_description = search_props["mount"]["description"].as_str().unwrap();
    for needle in [
        "literal explicit mount selector",
        "scope_evidence=1",
        "400 bad_request",
        "zero backend request",
        "no trim",
        "nine-field",
        "requested.mount",
        "provenance.mount",
        "direct HTTP field parity",
    ] {
        assert!(
            mount_description.contains(needle),
            "{needle}: {mount_description}"
        );
    }
    let search_description = search_tool["description"].as_str().unwrap();
    for needle in [
        "optional literal string mount",
        "scope_evidence=1",
        "zero backend request",
        "closed nine-field",
        "segment boundary",
        "requested.mount",
        "provenance.mount",
        "old eight-field",
        "400/404/409/503/504",
    ] {
        assert!(
            search_description.contains(needle),
            "{needle}: {search_description}"
        );
    }

    // Unscoped requests keep the exact original query/order/wrapper/response
    // with no mount or scope_evidence and no mount wrapper keys.
    let before = mock.requests().len();
    let unscoped = client.call_tool(
        "openxref_search",
        json!({"snapshot_id": "mock-pin", "q": "A B"}),
    );
    assert_eq!(unscoped["result"]["isError"], false, "{unscoped}");
    let requests = mock.requests();
    assert_eq!(requests.len(), before + 1);
    let unscoped_request = requests.last().unwrap();
    assert_eq!(unscoped_request.method, "GET");
    assert_eq!(
        unscoped_request.target,
        "/api/v1/search?snapshot_id=mock-pin&q=A%20B"
    );
    assert!(!unscoped_request.target.contains("mount="));
    assert!(!unscoped_request.target.contains("scope_evidence="));
    let unscoped_structured = &unscoped["result"]["structuredContent"];
    assert_eq!(
        unscoped_structured["requested"],
        json!({"q": "A B", "limit": null, "offset": null})
    );
    assert_eq!(
        unscoped_structured["provenance"],
        json!({"endpoint": "/api/v1/search", "snapshot_id": "mock-pin"})
    );
    assert!(unscoped_structured["requested"].get("mount").is_none());
    assert!(unscoped_structured["provenance"].get("mount").is_none());
    assert_eq!(
        unscoped_structured["response"],
        mock_search_response("mock-pin")
    );
    let unscoped_text = unscoped["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(unscoped_text).unwrap(),
        *unscoped_structured
    );

    // Local structural mount validation rejects non-string JSON values with
    // typed 400 bad_request and zero backend GETs.
    let before_local = mock.requests().len();
    for invalid in [
        json!({"snapshot_id": "mock-pin", "q": "needle", "mount": null}),
        json!({"snapshot_id": "mock-pin", "q": "needle", "mount": true}),
        json!({"snapshot_id": "mock-pin", "q": "needle", "mount": 7}),
        json!({"snapshot_id": "mock-pin", "q": "needle", "mount": 1.5}),
        json!({"snapshot_id": "mock-pin", "q": "needle", "mount": []}),
        json!({"snapshot_id": "mock-pin", "q": "needle", "mount": {}}),
        json!({"snapshot_id": "mock-pin", "q": "needle", "mount": "a", "extra": true}),
    ] {
        let result = client.call_tool("openxref_search", invalid.clone());
        assert_eq!(result["result"]["isError"], true, "{invalid}: {result}");
        let error = &result["result"]["structuredContent"];
        assert_eq!(error["code"], "bad_request", "{invalid}: {result}");
        assert_eq!(error["retryable"], false, "{invalid}: {result}");
        assert!(error.get("response").is_none(), "{invalid}: {result}");
        assert_eq!(
            result["result"]["_meta"]["http_status"], 400,
            "{invalid}: {result}"
        );
    }
    assert_eq!(
        mock.requests().len(),
        before_local,
        "local mount structural errors must send zero backend requests"
    );

    // Scoped request exact query order/once encoding with omitted limit/offset
    // absent and Unicode/NFC/multi-byte/space/+/% literal mount preserved.
    let special_q = "A+B %2BB & 中文 😀";
    let special_mount = "z café+100% 空格";
    let before = mock.requests().len();
    let scoped = client.call_tool(
        "openxref_search",
        json!({"snapshot_id": "mock-pin", "q": special_q, "mount": special_mount}),
    );
    assert_eq!(scoped["result"]["isError"], false, "{scoped}");
    let requests = mock.requests();
    assert_eq!(requests.len(), before + 1);
    let scoped_request = requests.last().unwrap();
    assert_eq!(
        scoped_request.target,
        format!(
            "/api/v1/search?snapshot_id=mock-pin&q={}&mount={}&scope_evidence=1",
            encode_search_component(special_q),
            encode_search_component(special_mount)
        )
    );
    assert!(scoped_request
        .target
        .contains("q=A%2BB%20%252BB%20%26%20%E4%B8%AD%E6%96%87%20%F0%9F%98%80"));
    assert!(scoped_request
        .target
        .contains("mount=z%20caf%C3%A9%2B100%25%20%E7%A9%BA%E6%A0%BC"));
    assert!(!scoped_request.target.contains("limit="));
    assert!(!scoped_request.target.contains("offset="));
    let expected_response = mock_scoped_search_response("mock-pin", special_mount);
    let structured = &scoped["result"]["structuredContent"];
    assert_eq!(structured["snapshot_id"], "mock-pin");
    assert_eq!(
        structured["requested"],
        json!({
            "q": special_q,
            "limit": null,
            "offset": null,
            "mount": special_mount,
        })
    );
    assert_eq!(
        structured["provenance"],
        json!({
            "endpoint": "/api/v1/search",
            "snapshot_id": "mock-pin",
            "mount": special_mount,
        })
    );
    assert_eq!(
        structured["limits"],
        json!({
            "complete": true,
            "truncated": false,
            "returned_hits": 1,
            "next_offset": null,
            "candidate_files": 1,
            "scanned_files": 1,
            "full_scan": false,
        })
    );
    assert_eq!(structured["response"], expected_response);
    let text = scoped["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(text).unwrap(), *structured);

    // Explicit limit/offset stay in original positions before mount and
    // scope_evidence; NFD mount literal is forwarded byte-for-byte.
    let nfd_mount = "z cafe\u{0301}+50% 空格";
    let before = mock.requests().len();
    let paged = client.call_tool(
        "openxref_search",
        json!({
            "snapshot_id": "mock-pin",
            "q": special_q,
            "limit": 7,
            "offset": 3,
            "mount": nfd_mount,
        }),
    );
    assert_eq!(paged["result"]["isError"], false, "{paged}");
    let requests = mock.requests();
    assert_eq!(requests.len(), before + 1);
    assert_eq!(
        requests.last().unwrap().target,
        format!(
            "/api/v1/search?snapshot_id=mock-pin&q={}&limit=7&offset=3&mount={}&scope_evidence=1",
            encode_search_component(special_q),
            encode_search_component(nfd_mount)
        )
    );
    let paged_structured = &paged["result"]["structuredContent"];
    assert_eq!(paged_structured["requested"]["limit"], 7);
    assert_eq!(paged_structured["requested"]["offset"], 3);
    assert_eq!(paged_structured["requested"]["mount"], nfd_mount);
    assert_eq!(paged_structured["provenance"]["mount"], nfd_mount);
    assert_eq!(
        paged_structured["response"],
        mock_scoped_search_response("mock-pin", nfd_mount)
    );

    // Empty selector/unknown/non-canonical strings are structurally valid and
    // forwarded raw once-encoded (including empty `mount=`) so backend typed
    // 400/404 remain authoritative.
    for (selector, expected_status, expected_code, expected_error) in [
        ("", 400u64, "bad_request", "invalid mount selector"),
        (
            "unknown-mount",
            404,
            "not_found",
            "mount selector is not present in this snapshot's workspace mount catalog",
        ),
        ("/abs", 400, "bad_request", "invalid mount selector"),
        ("a//b", 400, "bad_request", "invalid mount selector"),
        ("a/../b", 400, "bad_request", "invalid mount selector"),
        ("a\\b", 400, "bad_request", "invalid mount selector"),
        ("a:b", 400, "bad_request", "invalid mount selector"),
        ("a/", 400, "bad_request", "invalid mount selector"),
    ] {
        let before = mock.requests().len();
        let result = client.call_tool(
            "openxref_search",
            json!({"snapshot_id": "mock-pin", "q": "needle", "mount": selector}),
        );
        assert_eq!(result["result"]["isError"], true, "{selector}: {result}");
        let requests = mock.requests();
        assert_eq!(requests.len(), before + 1, "{selector}: exactly one GET");
        assert_eq!(
            requests.last().unwrap().target,
            format!(
                "/api/v1/search?snapshot_id=mock-pin&q=needle&mount={}&scope_evidence=1",
                encode_search_component(selector)
            ),
            "{selector}"
        );
        let error = &result["result"]["structuredContent"];
        assert_eq!(error["code"], expected_code, "{selector}: {result}");
        assert_eq!(error["error"], expected_error, "{selector}: {result}");
        assert_eq!(error["retryable"], false, "{selector}: {result}");
        assert!(error.get("response").is_none(), "{selector}: {result}");
        assert_eq!(
            result["result"]["_meta"]["http_status"], expected_status,
            "{selector}: {result}"
        );
    }

    // Backend typed errors pass through unchanged with one GET, no retry and
    // no fake scoped success.
    for (q, expected_status, expected_code, expected_retryable) in [
        ("badreq", 400u64, "bad_request", false),
        ("notfound", 404, "not_found", false),
        ("backend_pin_mismatch", 409, "snapshot_mismatch", false),
        ("deadline", 504, "search_deadline_exceeded", false),
        ("busy", 503, "busy", true),
    ] {
        let before = mock.requests().len();
        let result = client.call_tool(
            "openxref_search",
            json!({"snapshot_id": "mock-pin", "q": q, "mount": "a", "limit": 3, "offset": 2}),
        );
        assert_eq!(result["result"]["isError"], true, "{q}: {result}");
        let requests = mock.requests();
        assert_eq!(requests.len(), before + 1, "{q}: exactly one GET");
        assert_eq!(
            requests.last().unwrap().target,
            "/api/v1/search?snapshot_id=mock-pin&q=a&limit=3&offset=2&mount=a&scope_evidence=1"
                .replace("&q=a&", &format!("&q={q}&"))
        );
        let error = &result["result"]["structuredContent"];
        assert_eq!(error["code"], expected_code, "{q}: {result}");
        assert_eq!(error["retryable"], expected_retryable, "{q}: {result}");
        assert!(error.get("response").is_none(), "{q}: {result}");
        assert_eq!(
            result["result"]["_meta"]["http_status"], expected_status,
            "{q}: {result}"
        );
        if expected_code == "snapshot_mismatch" {
            assert!(result["result"]["_meta"]["hint"]
                .as_str()
                .unwrap()
                .contains("re-pin"));
        }
    }

    // Valid scoped responses: empty hits still carry mount evidence,
    // complete=false/next_offset=null stays accepted, nested paths under the
    // echoed mount are allowed, nullable highlights are allowed and explicit
    // offset continuation checks next_offset equality.
    let success_cases = [
        (
            "empty_hits",
            json!({"snapshot_id": "mock-pin", "q": "empty_hits", "mount": "a"}),
            true,
            false,
            false,
            Value::Null,
        ),
        (
            "complete_false_null",
            json!({"snapshot_id": "mock-pin", "q": "complete_false_null", "mount": "a"}),
            false,
            true,
            false,
            Value::Null,
        ),
        (
            "complete_false_truncated_false_null",
            json!({"snapshot_id": "mock-pin", "q": "complete_false_truncated_false_null", "mount": "a"}),
            false,
            false,
            false,
            Value::Null,
        ),
        (
            "nested_path",
            json!({"snapshot_id": "mock-pin", "q": "nested_path", "mount": "a"}),
            true,
            false,
            false,
            Value::Null,
        ),
        (
            "path_equal_mount",
            json!({"snapshot_id": "mock-pin", "q": "path_equal_mount", "mount": "a"}),
            true,
            false,
            false,
            Value::Null,
        ),
        (
            "highlight_null",
            json!({"snapshot_id": "mock-pin", "q": "highlight_null", "mount": "a"}),
            true,
            false,
            false,
            Value::Null,
        ),
        (
            "numeric_next_ok",
            json!({"snapshot_id": "mock-pin", "q": "numeric_next_ok", "mount": "a", "limit": 2, "offset": 4}),
            false,
            false,
            false,
            json!(6),
        ),
        (
            "hits_at_default_limit",
            json!({"snapshot_id": "mock-pin", "q": "hits_at_default_limit", "mount": "a"}),
            true,
            false,
            false,
            Value::Null,
        ),
    ];
    for (q, args, complete, truncated, _unused, next_offset) in success_cases {
        let before = mock.requests().len();
        let result = client.call_tool("openxref_search", args.clone());
        assert_eq!(result["result"]["isError"], false, "{q}: {result}");
        let requests = mock.requests();
        assert_eq!(requests.len(), before + 1, "{q}: exactly one GET");
        let structured = &result["result"]["structuredContent"];
        assert_eq!(structured["requested"]["mount"], "a", "{q}");
        assert_eq!(structured["provenance"]["mount"], "a", "{q}");
        let response = &structured["response"];
        assert_eq!(response["mount"], "a", "{q}");
        assert_eq!(response["complete"], complete, "{q}");
        assert_eq!(response["truncated"], truncated, "{q}");
        assert_eq!(response["next_offset"], next_offset, "{q}");
        assert_eq!(
            structured["limits"]["returned_hits"],
            response["hits"].as_array().unwrap().len(),
            "{q}"
        );
        let text = result["result"]["content"][0]["text"].as_str().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap(),
            *structured,
            "{q}"
        );
    }

    // 200 response with wrong pin keeps original 409 snapshot_mismatch priority
    // even when the mount field is also malformed.
    for q in ["wrongpin200", "wrongpin_bad_mount"] {
        let before = mock.requests().len();
        let result = client.call_tool(
            "openxref_search",
            json!({"snapshot_id": "mock-pin", "q": q, "mount": "a"}),
        );
        assert_eq!(result["result"]["isError"], true, "{q}: {result}");
        assert_eq!(mock.requests().len(), before + 1, "{q}");
        let error = &result["result"]["structuredContent"];
        assert_eq!(error["code"], "snapshot_mismatch", "{q}: {result}");
        assert_eq!(error["retryable"], false, "{q}: {result}");
        assert!(error.get("response").is_none(), "{q}: {result}");
        assert_eq!(
            result["result"]["_meta"]["http_status"], 409,
            "{q}: {result}"
        );
        assert!(result["result"]["_meta"]["hint"]
            .as_str()
            .unwrap()
            .contains("re-pin"));
    }

    // Fail-closed scoped 200 validation: old 8-field/missing/wrong/null/bad
    // mount, open shapes, bad hit fields, neighbor vs nested paths,
    // complete/truncated/next_offset and candidate/scanned contradictions all
    // return typed internal (never success, never fallback/retry).
    let invalid_cases: Vec<(&str, Value)> = vec![
        (
            "old8",
            json!({"snapshot_id": "mock-pin", "q": "old8", "mount": "a"}),
        ),
        (
            "old8_empty",
            json!({"snapshot_id": "mock-pin", "q": "old8_empty", "mount": "a"}),
        ),
        (
            "old8_ignored_mount",
            json!({"snapshot_id": "mock-pin", "q": "old8_ignored_mount", "mount": "a"}),
        ),
        (
            "missing_mount",
            json!({"snapshot_id": "mock-pin", "q": "missing_mount", "mount": "a"}),
        ),
        (
            "null_mount",
            json!({"snapshot_id": "mock-pin", "q": "null_mount", "mount": "a"}),
        ),
        (
            "empty_null_mount",
            json!({"snapshot_id": "mock-pin", "q": "empty_null_mount", "mount": "a"}),
        ),
        (
            "wrong_mount",
            json!({"snapshot_id": "mock-pin", "q": "wrong_mount", "mount": "a"}),
        ),
        (
            "wrong_mount_nested",
            json!({"snapshot_id": "mock-pin", "q": "wrong_mount_nested", "mount": "a"}),
        ),
        (
            "noncanonical_mount_dot",
            json!({"snapshot_id": "mock-pin", "q": "noncanonical_mount", "mount": "a/."}),
        ),
        (
            "noncanonical_mount_dotdot",
            json!({"snapshot_id": "mock-pin", "q": "noncanonical_mount", "mount": "a/.."}),
        ),
        (
            "noncanonical_mount_control",
            json!({"snapshot_id": "mock-pin", "q": "noncanonical_mount", "mount": "a\u{0007}"}),
        ),
        (
            "extra_top",
            json!({"snapshot_id": "mock-pin", "q": "extra_top", "mount": "a"}),
        ),
        (
            "missing_field",
            json!({"snapshot_id": "mock-pin", "q": "missing_field", "mount": "a"}),
        ),
        (
            "hits_not_array",
            json!({"snapshot_id": "mock-pin", "q": "hits_not_array", "mount": "a"}),
        ),
        (
            "hit_extra",
            json!({"snapshot_id": "mock-pin", "q": "hit_extra", "mount": "a"}),
        ),
        (
            "hit_missing",
            json!({"snapshot_id": "mock-pin", "q": "hit_missing", "mount": "a"}),
        ),
        (
            "hit_bad_path",
            json!({"snapshot_id": "mock-pin", "q": "hit_bad_path", "mount": "a"}),
        ),
        (
            "hit_bad_kind",
            json!({"snapshot_id": "mock-pin", "q": "hit_bad_kind", "mount": "a"}),
        ),
        (
            "hit_bad_text",
            json!({"snapshot_id": "mock-pin", "q": "hit_bad_text", "mount": "a"}),
        ),
        (
            "hit_bad_coord_negative",
            json!({"snapshot_id": "mock-pin", "q": "hit_bad_coord_negative", "mount": "a"}),
        ),
        (
            "hit_bad_coord_float",
            json!({"snapshot_id": "mock-pin", "q": "hit_bad_coord_float", "mount": "a"}),
        ),
        (
            "hit_bad_coord_string",
            json!({"snapshot_id": "mock-pin", "q": "hit_bad_coord_string", "mount": "a"}),
        ),
        (
            "hit_bad_coord_null",
            json!({"snapshot_id": "mock-pin", "q": "hit_bad_coord_null", "mount": "a"}),
        ),
        (
            "hit_bad_highlight_negative",
            json!({"snapshot_id": "mock-pin", "q": "hit_bad_highlight_negative", "mount": "a"}),
        ),
        (
            "hit_bad_highlight_string",
            json!({"snapshot_id": "mock-pin", "q": "hit_bad_highlight_string", "mount": "a"}),
        ),
        (
            "hit_bad_highlight_bool",
            json!({"snapshot_id": "mock-pin", "q": "hit_bad_highlight_bool", "mount": "a"}),
        ),
        (
            "neighbor_path",
            json!({"snapshot_id": "mock-pin", "q": "neighbor_path", "mount": "a"}),
        ),
        (
            "neighbor_prefix_path",
            json!({"snapshot_id": "mock-pin", "q": "neighbor_prefix_path", "mount": "a"}),
        ),
        (
            "hits_over_limit",
            json!({"snapshot_id": "mock-pin", "q": "hits_over_limit", "mount": "a", "limit": 1}),
        ),
        (
            "hits_over_default_limit",
            json!({"snapshot_id": "mock-pin", "q": "hits_over_default_limit", "mount": "a"}),
        ),
        (
            "complete_true_truncated_true",
            json!({"snapshot_id": "mock-pin", "q": "complete_true_truncated_true", "mount": "a"}),
        ),
        (
            "complete_true_next_numeric",
            json!({"snapshot_id": "mock-pin", "q": "complete_true_next_numeric", "mount": "a"}),
        ),
        (
            "next_too_large",
            json!({"snapshot_id": "mock-pin", "q": "next_too_large", "mount": "a"}),
        ),
        (
            "next_wrong_value",
            json!({"snapshot_id": "mock-pin", "q": "next_wrong_value", "mount": "a"}),
        ),
        (
            "empty_numeric_next",
            json!({"snapshot_id": "mock-pin", "q": "empty_numeric_next", "mount": "a", "offset": 3}),
        ),
        (
            "scanned_gt_candidate",
            json!({"snapshot_id": "mock-pin", "q": "scanned_gt_candidate", "mount": "a"}),
        ),
        (
            "hits_scanned_zero",
            json!({"snapshot_id": "mock-pin", "q": "hits_scanned_zero", "mount": "a"}),
        ),
        (
            "candidate_negative",
            json!({"snapshot_id": "mock-pin", "q": "candidate_negative", "mount": "a"}),
        ),
        (
            "candidate_float",
            json!({"snapshot_id": "mock-pin", "q": "candidate_float", "mount": "a"}),
        ),
        (
            "scanned_float",
            json!({"snapshot_id": "mock-pin", "q": "scanned_float", "mount": "a"}),
        ),
        (
            "full_scan_not_bool",
            json!({"snapshot_id": "mock-pin", "q": "full_scan_not_bool", "mount": "a"}),
        ),
        (
            "next_type_bad",
            json!({"snapshot_id": "mock-pin", "q": "next_type_bad", "mount": "a"}),
        ),
        (
            "complete_not_bool",
            json!({"snapshot_id": "mock-pin", "q": "complete_not_bool", "mount": "a"}),
        ),
        (
            "truncated_not_bool",
            json!({"snapshot_id": "mock-pin", "q": "truncated_not_bool", "mount": "a"}),
        ),
    ];
    for (label, args) in invalid_cases {
        let before = mock.requests().len();
        let result = client.call_tool("openxref_search", args);
        assert_eq!(result["result"]["isError"], true, "{label}: {result}");
        assert_eq!(
            mock.requests().len(),
            before + 1,
            "{label}: exactly one GET and no retry/fallback"
        );
        let error = &result["result"]["structuredContent"];
        assert_eq!(error["code"], "internal", "{label}: {result}");
        assert_eq!(error["retryable"], false, "{label}: {result}");
        assert!(error.get("response").is_none(), "{label}: {result}");
        let message = error["error"].as_str().unwrap();
        assert!(
            !message.contains("/src/") && !message.contains("src/a.c"),
            "{label}: internal error must not echo response paths: {result}"
        );
        let text = result["result"]["content"][0]["text"].as_str().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap(),
            *error,
            "{label}"
        );
    }

    let (stdout, stderr) = client.finish();
    assert!(!stdout.is_empty());
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    drop(mock);
}

fn mock_workspace_response(snapshot: &str) -> Value {
    json!({
        "snapshot_id": snapshot,
        "generation": snapshot,
        "repositories": [
            {
                "name": "shared/project",
                "mount": "mount-a",
                "files": 2,
                "revision": "1111111111111111111111111111111111111111",
                "revision_status": "clean",
                "observed_head": "1111111111111111111111111111111111111111",
                "dirty": false,
                "reason": null,
                "revision_override": {
                    "source": "local_manifest",
                    "form": "extend_project",
                    "declared_revision": "declared/a"
                },
                "source_revision": {
                    "schema_version": 1,
                    "kind": "git",
                    "status": "clean",
                    "commit": "1111111111111111111111111111111111111111",
                    "observed_head": "1111111111111111111111111111111111111111",
                    "dirty": false,
                    "reason": null,
                    "capture": {"files": 2}
                }
            },
            {
                "name": "shared/project",
                "mount": "mount-b",
                "files": 1,
                "revision": "2222222222222222222222222222222222222222",
                "revision_status": "clean",
                "observed_head": "2222222222222222222222222222222222222222",
                "dirty": false,
                "reason": null,
                "revision_override": null,
                "source_revision": {
                    "schema_version": 1,
                    "kind": "git",
                    "status": "clean",
                    "commit": "2222222222222222222222222222222222222222",
                    "observed_head": "2222222222222222222222222222222222222222",
                    "dirty": false,
                    "reason": null,
                    "capture": {"files": 1}
                }
            }
        ],
        "selection": {
            "schema_version": 1,
            "kind": "openxref-manifest-mount-subset",
            "mode": "explicit_mounts",
            "selected_mounts": ["mount-a", "mount-b"],
            "captured_files": 3
        },
        "source_revision": {
            "schema_version": 1,
            "kind": "git",
            "status": "dirty",
            "commit": null,
            "observed_head": "3333333333333333333333333333333333333333",
            "dirty": true,
            "reason": "worktree has uncommitted changes"
        },
        "runtime_build": {
            "version": "0.1.0",
            "commit": "runtime-build-sha",
            "dirty": false,
            "index_format": 22
        }
    })
}

fn assert_decoded_text_matches_structured(result: &Value) {
    let structured = &result["result"]["structuredContent"];
    let text = result["result"]["content"][0]["text"].as_str().unwrap();
    let decoded: Value = serde_json::from_str(text).unwrap();
    assert_eq!(&decoded, structured);
}

fn direct_workspace_path(args: &Value) -> String {
    match args.get("mode").and_then(Value::as_str) {
        Some("pinned") => format!(
            "/api/v1/workspace?snapshot_id={}",
            encode_search_component(args["snapshot_id"].as_str().unwrap_or_default())
        ),
        _ => "/api/v1/workspace".to_string(),
    }
}

fn check_workspace_parity(client: &mut McpClient, port: u16, args: Value) -> Value {
    let result = client.call_tool("openxref_workspace", args.clone());
    assert_eq!(result["result"]["isError"], false, "{result}");
    assert_decoded_text_matches_structured(&result);
    let structured = &result["result"]["structuredContent"];
    let (status, direct) = http_get(port, &direct_workspace_path(&args)).unwrap();
    assert_eq!(status, 200, "{direct}");
    assert_eq!(structured["response"], direct);
    assert_eq!(direct["snapshot_id"], structured["snapshot_id"]);
    if args["mode"] == "discover" {
        assert_eq!(structured["mode"], "discover");
        assert_eq!(
            structured["requested"],
            json!({"mode": "discover", "snapshot_id": null})
        );
    } else {
        assert_eq!(structured["mode"], "pinned");
        assert_eq!(structured["requested"]["mode"], "pinned");
        assert_eq!(structured["requested"]["snapshot_id"], args["snapshot_id"]);
        assert_eq!(structured["snapshot_id"], args["snapshot_id"]);
    }
    assert_eq!(structured["provenance"]["endpoint"], "/api/v1/workspace");
    assert_eq!(
        structured["provenance"]["snapshot_id"],
        structured["snapshot_id"]
    );
    structured.clone()
}

#[test]
fn mcp_stdio_workspace_discover_pinned_schema_local_validation_encoding_and_typed_errors() {
    let special_pin = "A+B %2BB & 中文 😀";
    let special_target = format!(
        "/api/v1/workspace?snapshot_id={}",
        encode_search_component(special_pin)
    );
    let mock = MockBackend::start(move |request| {
        let target = request.target.as_str();
        if request.method != "GET" {
            return mock_json_response(
                405,
                "Method Not Allowed",
                &json!({"error": "method not allowed", "code": "method_not_allowed", "retryable": false}),
            );
        }
        if target == "/api/v1/workspace" {
            return mock_json_response(200, "OK", &mock_workspace_response("loaded-pin"));
        }
        if target == special_target.as_str() {
            return mock_json_response(200, "OK", &mock_workspace_response(special_pin));
        }
        if target == "/api/v1/workspace?snapshot_id=wrong-pin" {
            return mock_json_response(
                409,
                "Conflict",
                &json!({
                    "error": "snapshot mismatch",
                    "code": "snapshot_mismatch",
                    "retryable": false
                }),
            );
        }
        if target == "/api/v1/workspace?snapshot_id=reply-wrong" {
            return mock_json_response(200, "OK", &mock_workspace_response("loaded-pin"));
        }
        if target == "/api/v1/workspace?snapshot_id=busy-pin" {
            return mock_json_response(
                503,
                "Service Unavailable",
                &json!({
                    "error": "query queue exceeded",
                    "code": "busy",
                    "retryable": true
                }),
            );
        }
        if target == "/api/v1/workspace?snapshot_id=huge-pin" {
            return format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                32 * 1024 * 1024 + 1
            )
            .into_bytes();
        }
        mock_json_response(
            500,
            "Internal Server Error",
            &json!({"error": "unexpected target", "code": "internal", "retryable": false}),
        )
    });
    let binary = env!("CARGO_BIN_EXE_xref");
    let mut client = McpClient::start(binary, &mock.url());
    let init = client.request(
        "initialize",
        json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "mcp-workspace-mock", "version": "1.0"}
        }),
    );
    let instructions = init["result"]["instructions"].as_str().unwrap();
    for needle in [
        "openxref_workspace",
        "mode=discover",
        "CURRENT",
        "implicit pin",
        "snapshot_mismatch",
        "re-pin",
        "openxref_search",
        "openxref_search_ast",
        "openxref_search_literal",
        "openxref_context",
        "openxref_symbols_qualified",
        "openxref_symbols_location",
        "openxref_symbols_prefix",
        "openxref_symbols_prefix_pages",
        "openxref_symbols_substring",
        "openxref_files_basename",
        "openxref_symbol_details",
        "openxref_relationship_neighborhood",
        "openxref_mount_file_diff",
        "openxref_mount_file_blame",
        "openxref_mount_file_history",
        "openxref_file_find",
        "openxref_file_blame",
        "openxref_file_history",
        "openxref_file_diff",
        "openxref_directory_history",
        "openxref_file_history_pages",
        "openxref_directory_history_pages",
        "openxref_include",
    ] {
        assert!(
            instructions.contains(needle),
            "missing {needle}: {instructions}"
        );
    }
    client.notify("notifications/initialized", json!({}));

    let listed = client.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(
        tools.len(),
        29,
        "only the twenty-nine read-only tools are exposed"
    );
    let workspace_tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_workspace")
        .expect("openxref_workspace tool definition");
    assert_eq!(workspace_tool["inputSchema"]["required"], json!(["mode"]));
    assert_eq!(workspace_tool["inputSchema"]["additionalProperties"], false);
    assert_eq!(
        workspace_tool["inputSchema"]["properties"]["mode"]["enum"],
        json!(["discover", "pinned"])
    );
    assert_eq!(
        workspace_tool["inputSchema"]["properties"]["snapshot_id"]["type"],
        "string"
    );
    assert_eq!(
        workspace_tool["inputSchema"]["properties"]["snapshot_id"]["minLength"],
        1
    );
    let description = workspace_tool["description"].as_str().unwrap();
    for needle in [
        "GET /api/v1/workspace",
        "mode=discover",
        "mode=pinned",
        "CURRENT",
        "no retry or automatic re-pin",
        "implicit pin",
    ] {
        assert!(description.contains(needle), "{needle}: {description}");
    }
    assert_eq!(workspace_tool["annotations"]["readOnlyHint"], true);
    assert_eq!(workspace_tool["annotations"]["destructiveHint"], false);
    assert_eq!(workspace_tool["annotations"]["idempotentHint"], true);
    assert_eq!(workspace_tool["annotations"]["openWorldHint"], false);

    // Discover: exactly one GET /api/v1/workspace with no query string and
    // full workspace response parity.
    let discover_result = client.call_tool("openxref_workspace", json!({"mode": "discover"}));
    assert_eq!(
        discover_result["result"]["isError"], false,
        "{discover_result}"
    );
    assert_decoded_text_matches_structured(&discover_result);
    let discover = &discover_result["result"]["structuredContent"];
    assert_eq!(discover["mode"], "discover");
    assert_eq!(discover["snapshot_id"], "loaded-pin");
    assert_eq!(
        discover["requested"],
        json!({"mode": "discover", "snapshot_id": null})
    );
    assert_eq!(
        discover["provenance"],
        json!({"endpoint": "/api/v1/workspace", "snapshot_id": "loaded-pin"})
    );
    assert_eq!(discover["response"], mock_workspace_response("loaded-pin"));
    assert_eq!(
        discover["response"]["repositories"][0]["revision_override"]["form"],
        "extend_project"
    );
    assert_eq!(discover["response"]["source_revision"]["status"], "dirty");
    assert_eq!(discover["response"]["runtime_build"]["index_format"], 22);
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].target, "/api/v1/workspace");
    assert!(!requests[0].target.contains("snapshot_id"));

    // Discover result is never cached as an implicit pin: other tools without
    // snapshot_id remain local typed 400 and send no backend request.
    for (tool, args) in [
        ("openxref_file", json!({"path": "a.c"})),
        ("openxref_search", json!({"q": "needle"})),
    ] {
        let missing = client.call_tool(tool, args);
        assert_eq!(missing["result"]["isError"], true, "{missing}");
        let error = &missing["result"]["structuredContent"];
        assert_eq!(error["code"], "bad_request", "{missing}");
        assert_eq!(error["retryable"], false, "{missing}");
        assert!(error.get("response").is_none(), "{missing}");
        assert_eq!(missing["result"]["_meta"]["http_status"], 400, "{missing}");
    }
    assert_eq!(
        mock.requests().len(),
        1,
        "local errors must not send requests"
    );

    // Pinned: exact once-encoded snapshot_id, full response/provenance parity.
    let pinned_result = client.call_tool(
        "openxref_workspace",
        json!({"mode": "pinned", "snapshot_id": special_pin}),
    );
    assert_eq!(pinned_result["result"]["isError"], false, "{pinned_result}");
    assert_decoded_text_matches_structured(&pinned_result);
    let pinned = &pinned_result["result"]["structuredContent"];
    assert_eq!(pinned["mode"], "pinned");
    assert_eq!(pinned["snapshot_id"], special_pin);
    assert_eq!(
        pinned["requested"],
        json!({"mode": "pinned", "snapshot_id": special_pin})
    );
    assert_eq!(
        pinned["provenance"],
        json!({"endpoint": "/api/v1/workspace", "snapshot_id": special_pin})
    );
    assert_eq!(pinned["response"], mock_workspace_response(special_pin));
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[1].target,
        format!(
            "/api/v1/workspace?snapshot_id={}",
            encode_search_component(special_pin)
        )
    );
    assert!(requests[1]
        .target
        .contains("snapshot_id=A%2BB%20%252BB%20%26%20%E4%B8%AD%E6%96%87%20%F0%9F%98%80"));
    assert!(!requests[1].target.contains("snapshot_id=A+B"));

    // Backend 409 wrong pin: typed error parity, re-pin hint, no retry.
    let wrong_pin = client.call_tool(
        "openxref_workspace",
        json!({"mode": "pinned", "snapshot_id": "wrong-pin"}),
    );
    assert_eq!(wrong_pin["result"]["isError"], true, "{wrong_pin}");
    assert_eq!(
        wrong_pin["result"]["structuredContent"],
        json!({
            "error": "snapshot mismatch",
            "code": "snapshot_mismatch",
            "retryable": false
        })
    );
    assert!(wrong_pin["result"]["structuredContent"]
        .get("response")
        .is_none());
    assert_eq!(wrong_pin["result"]["_meta"]["http_status"], 409);
    assert!(wrong_pin["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));
    assert_eq!(mock.requests().len(), 3, "wrong pin must not retry");

    // 200 response with a different snapshot_id is rejected locally as typed
    // 409 snapshot_mismatch with the same re-pin hint, no retry.
    let reply_wrong = client.call_tool(
        "openxref_workspace",
        json!({"mode": "pinned", "snapshot_id": "reply-wrong"}),
    );
    assert_eq!(reply_wrong["result"]["isError"], true, "{reply_wrong}");
    let mismatch = &reply_wrong["result"]["structuredContent"];
    assert_eq!(mismatch["code"], "snapshot_mismatch");
    assert_eq!(mismatch["retryable"], false);
    assert!(mismatch.get("response").is_none());
    assert_eq!(reply_wrong["result"]["_meta"]["http_status"], 409);
    assert!(reply_wrong["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));
    assert_eq!(mock.requests().len(), 4, "200 wrong pin must not retry");

    // Typed backend error (busy) is passed through unchanged with one request.
    let busy = client.call_tool(
        "openxref_workspace",
        json!({"mode": "pinned", "snapshot_id": "busy-pin"}),
    );
    assert_eq!(busy["result"]["isError"], true, "{busy}");
    assert_eq!(
        busy["result"]["structuredContent"],
        json!({"error": "query queue exceeded", "code": "busy", "retryable": true})
    );
    assert_eq!(busy["result"]["_meta"]["http_status"], 503);
    assert_eq!(mock.requests().len(), 5);

    // Existing GET 32 MiB transport cap remains bounded/deterministic.
    let huge = client.call_tool(
        "openxref_workspace",
        json!({"mode": "pinned", "snapshot_id": "huge-pin"}),
    );
    assert_eq!(huge["result"]["isError"], true, "{huge}");
    let huge_error = &huge["result"]["structuredContent"];
    assert_eq!(huge_error["code"], "response_too_large");
    assert_eq!(huge_error["retryable"], false);
    assert!(huge_error["error"].as_str().unwrap().contains("33554432"));
    assert_eq!(huge["result"]["_meta"]["http_status"], 413);
    assert_eq!(mock.requests().len(), 6);

    // Local schema/mode/conflict validation never sends a backend request.
    for invalid in [
        json!({}),
        json!({"mode": "bogus"}),
        json!({"mode": ""}),
        json!({"mode": " discover "}),
        json!({"mode": 7}),
        json!({"mode": "discover", "snapshot_id": "loaded-pin"}),
        json!({"mode": "discover", "snapshot_id": ""}),
        json!({"mode": "discover", "snapshot_id": null}),
        json!({"mode": "discover", "snapshot_id": 1}),
        json!({"mode": "discover", "extra": true}),
        json!({"mode": "pinned"}),
        json!({"mode": "pinned", "snapshot_id": null}),
        json!({"mode": "pinned", "snapshot_id": ""}),
        json!({"mode": "pinned", "snapshot_id": "   "}),
        json!({"mode": "pinned", "snapshot_id": 1}),
        json!({"mode": "pinned", "snapshot_id": "loaded-pin", "extra": true}),
    ] {
        let result = client.call_tool("openxref_workspace", invalid.clone());
        assert_eq!(result["result"]["isError"], true, "{invalid}: {result}");
        let error = &result["result"]["structuredContent"];
        assert_eq!(error["code"], "bad_request", "{invalid}: {result}");
        assert_eq!(error["retryable"], false, "{invalid}: {result}");
        assert!(error.get("response").is_none(), "{invalid}: {result}");
        assert_eq!(
            result["result"]["_meta"]["http_status"], 400,
            "{invalid}: {result}"
        );
    }
    assert_eq!(
        mock.requests().len(),
        6,
        "invalid arguments must not reach the backend"
    );
    let (stdout, stderr) = client.finish();
    assert!(!stdout.is_empty());
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
}

#[test]
fn mcp_stdio_workspace_real_ab_dirty_mount_subset_and_legacy_manifest() {
    let tmp = tempfile::tempdir().unwrap();
    let binary = env!("CARGO_BIN_EXE_xref");

    // ---- Single-repo generation A/B, old loaded server vs published B,
    // dirty worktree isolation and clean/dirty captured identity.
    let corpus = tmp.path().join("corpus");
    let index = tmp.path().join("index");
    init_relationship_git(&corpus);
    write_file(
        &corpus,
        "a.c",
        "int workspace_a(void) { return 1; } // NEEDLE_A\n",
    );
    write_file(&corpus, "b.h", "int workspace_b(void);\n");
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation A"]);
    let commit_a = git(&corpus, &["rev-parse", "HEAD"]);
    let report_a = build_index(&IndexOptions::new(&corpus, &index)).unwrap();
    let snap_a = report_a.generation;
    let port_a = free_port();
    let mut server_a = start_server(binary, &corpus, &index, port_a);
    assert_eq!(stats_snapshot(port_a), snap_a);
    let mut client_a = init_relationship_client(binary, port_a, "mcp-workspace-a");

    let discover_a = check_workspace_parity(&mut client_a, port_a, json!({"mode": "discover"}));
    assert_eq!(discover_a["snapshot_id"], snap_a);
    assert_eq!(discover_a["response"]["generation"], snap_a);
    assert_eq!(discover_a["response"]["selection"], Value::Null);
    assert_eq!(discover_a["response"]["source_revision"]["kind"], "git");
    assert_eq!(discover_a["response"]["source_revision"]["status"], "clean");
    assert_eq!(
        discover_a["response"]["source_revision"]["commit"],
        commit_a
    );
    assert_eq!(
        discover_a["response"]["source_revision"]["observed_head"],
        commit_a
    );
    assert_eq!(discover_a["response"]["source_revision"]["dirty"], false);
    assert_eq!(
        discover_a["response"]["runtime_build"]["version"],
        env!("CARGO_PKG_VERSION")
    );
    let pinned_a = check_workspace_parity(
        &mut client_a,
        port_a,
        json!({"mode": "pinned", "snapshot_id": snap_a}),
    );
    assert_eq!(pinned_a["response"], discover_a["response"]);

    // Wrong pin: real HTTP typed 409 + re-pin hint, no response payload.
    let wrong_args = json!({"mode": "pinned", "snapshot_id": "wrong-pin-135"});
    let wrong = client_a.call_tool("openxref_workspace", wrong_args.clone());
    assert_eq!(wrong["result"]["isError"], true, "{wrong}");
    let (wrong_status, direct_wrong) =
        http_get(port_a, &direct_workspace_path(&wrong_args)).unwrap();
    assert_eq!(wrong_status, 409);
    assert_eq!(wrong["result"]["structuredContent"], direct_wrong);
    assert_eq!(
        wrong["result"]["structuredContent"]["code"],
        "snapshot_mismatch"
    );
    assert!(wrong["result"]["structuredContent"]
        .get("response")
        .is_none());
    assert_eq!(wrong["result"]["_meta"]["http_status"], 409);
    assert!(wrong["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));

    // Publish generation B into the same index directory while server A keeps
    // its already-loaded generation A.
    write_file(
        &corpus,
        "a.c",
        "int workspace_a(void) { return 2; } // NEEDLE_B\n",
    );
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation B"]);
    let commit_b = git(&corpus, &["rev-parse", "HEAD"]);
    let report_b = build_index(&IndexOptions::new(&corpus, &index)).unwrap();
    let snap_b = report_b.generation;
    assert_ne!(snap_a, snap_b);

    let old_a_discover = check_workspace_parity(&mut client_a, port_a, json!({"mode": "discover"}));
    assert_eq!(old_a_discover["snapshot_id"], snap_a);
    assert_eq!(
        old_a_discover["response"]["source_revision"]["commit"],
        commit_a
    );

    let port_b = free_port();
    let mut server_b = start_server(binary, &corpus, &index, port_b);
    assert_eq!(stats_snapshot(port_b), snap_b);
    let mut client_b = init_relationship_client(binary, port_b, "mcp-workspace-b");
    let discover_b = check_workspace_parity(&mut client_b, port_b, json!({"mode": "discover"}));
    assert_eq!(discover_b["snapshot_id"], snap_b);
    assert_eq!(
        discover_b["response"]["source_revision"]["commit"],
        commit_b
    );
    let pinned_b = check_workspace_parity(
        &mut client_b,
        port_b,
        json!({"mode": "pinned", "snapshot_id": snap_b}),
    );
    assert_eq!(pinned_b["response"], discover_b["response"]);

    // Cross pinned requests reject old A on B and expose the typed error.
    let cross_args = json!({"mode": "pinned", "snapshot_id": snap_a});
    let cross = client_b.call_tool("openxref_workspace", cross_args.clone());
    assert_eq!(cross["result"]["isError"], true, "{cross}");
    let (cross_status, direct_cross) =
        http_get(port_b, &direct_workspace_path(&cross_args)).unwrap();
    assert_eq!(cross_status, 409);
    assert_eq!(cross["result"]["structuredContent"], direct_cross);
    assert_eq!(
        cross["result"]["structuredContent"]["code"],
        "snapshot_mismatch"
    );
    assert!(cross["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));

    // Dirty live worktree after both captures: fixed snapshots A/B do not
    // change identity or leak dirty bytes.
    write_file(
        &corpus,
        "a.c",
        "int workspace_a(void) { return 999; } // DIRTY_LIVE_MARKER\n",
    );
    let discover_a_after =
        check_workspace_parity(&mut client_a, port_a, json!({"mode": "discover"}));
    assert_eq!(discover_a_after["response"], discover_a["response"]);
    let discover_b_after =
        check_workspace_parity(&mut client_b, port_b, json!({"mode": "discover"}));
    assert_eq!(discover_b_after["response"], discover_b["response"]);
    assert_eq!(
        discover_b_after["response"]["source_revision"]["status"],
        "clean"
    );

    // Subsequent real search/file reads use ONLY the explicitly discovered
    // pin, never an implicit cached pin; missing pin stays local typed 400.
    let search_b = client_b.call_tool(
        "openxref_search",
        json!({"snapshot_id": snap_b, "q": "NEEDLE_B"}),
    );
    assert_eq!(search_b["result"]["isError"], false, "{search_b}");
    let (s_status, direct_search) = http_get(
        port_b,
        &format!("/api/v1/search?snapshot_id={snap_b}&q=NEEDLE_B"),
    )
    .unwrap();
    assert_eq!(s_status, 200);
    assert_eq!(
        search_b["result"]["structuredContent"]["response"],
        direct_search
    );
    assert_eq!(
        search_b["result"]["structuredContent"]["response"]["hits"][0]["path"],
        "a.c"
    );
    assert!(
        search_b["result"]["structuredContent"]["response"]["hits"][0]["text"]
            .as_str()
            .unwrap()
            .contains("NEEDLE_B")
    );
    let file_b = client_b.call_tool(
        "openxref_file",
        json!({"snapshot_id": snap_b, "path": "a.c"}),
    );
    assert_eq!(file_b["result"]["isError"], false, "{file_b}");
    let (f_status, direct_file) = http_get(
        port_b,
        &format!("/api/v1/file?path=a.c&snapshot_id={snap_b}"),
    )
    .unwrap();
    assert_eq!(f_status, 200);
    assert_eq!(
        file_b["result"]["structuredContent"]["response"],
        direct_file
    );
    assert!(file_b["result"]["structuredContent"]["response"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .any(|line| line.as_str().unwrap().contains("NEEDLE_B")));
    assert!(!file_b["result"]["structuredContent"]["response"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .any(|line| line.as_str().unwrap().contains("DIRTY_LIVE_MARKER")));
    for (tool, args) in [
        ("openxref_search", json!({"q": "NEEDLE_B"})),
        ("openxref_file", json!({"path": "a.c"})),
    ] {
        let missing = client_b.call_tool(tool, args);
        assert_eq!(missing["result"]["isError"], true, "{missing}");
        assert_eq!(
            missing["result"]["structuredContent"]["code"],
            "bad_request"
        );
        assert_eq!(missing["result"]["_meta"]["http_status"], 400);
    }
    let old_tool_on_b = client_b.call_tool(
        "openxref_search",
        json!({"snapshot_id": snap_a, "q": "NEEDLE_A"}),
    );
    assert_eq!(old_tool_on_b["result"]["isError"], true, "{old_tool_on_b}");
    assert_eq!(
        old_tool_on_b["result"]["structuredContent"]["code"],
        "snapshot_mismatch"
    );
    assert_eq!(old_tool_on_b["result"]["_meta"]["http_status"], 409);

    // A snapshot captured while the worktree is dirty records dirty/unknown
    // commit explicitly and stays fixed if the worktree changes again.
    let index_dirty = tmp.path().join("index-dirty");
    let report_dirty = build_index(&IndexOptions::new(&corpus, &index_dirty)).unwrap();
    let snap_dirty = report_dirty.generation;
    let port_dirty = free_port();
    let mut server_dirty = start_server(binary, &corpus, &index_dirty, port_dirty);
    assert_eq!(stats_snapshot(port_dirty), snap_dirty);
    let mut client_dirty = init_relationship_client(binary, port_dirty, "mcp-workspace-dirty");
    let dirty_discover =
        check_workspace_parity(&mut client_dirty, port_dirty, json!({"mode": "discover"}));
    assert_eq!(dirty_discover["snapshot_id"], snap_dirty);
    let dirty_sr = &dirty_discover["response"]["source_revision"];
    assert_eq!(dirty_sr["status"], "dirty");
    assert_eq!(dirty_sr["dirty"], true);
    assert!(dirty_sr["commit"].is_null());
    assert_eq!(dirty_sr["observed_head"], commit_b);
    write_file(
        &corpus,
        "a.c",
        "int workspace_a(void) { return 1000; } // DIRTY_LIVE_MARKER_2\n",
    );
    let dirty_discover_again =
        check_workspace_parity(&mut client_dirty, port_dirty, json!({"mode": "discover"}));
    assert_eq!(dirty_discover_again["response"], dirty_discover["response"]);
    let _ = client_a.finish();
    let _ = client_b.finish();
    let _ = client_dirty.finish();
    server_a.stop();
    server_b.stop();
    server_dirty.stop();

    // ---- Manifest subset with two same-name mounts, unselected exclusion
    // and legacy manifest unknown/null without fabrication.
    let ws_root = tmp.path().join("workspace");
    write_file(
        &ws_root,
        ".repo/manifest.xml",
        r#"<manifest><include name="default.xml"/></manifest>"#,
    );
    write_file(
        &ws_root,
        ".repo/manifests/default.xml",
        r#"<manifest>
             <project name="shared/project" path="mount-a" revision="declared/a"/>
             <project name="shared/project" path="mount-b" revision="declared/b"/>
             <project name="other/project" path="mount-c" revision="declared/c"/>
           </manifest>"#,
    );
    init_relationship_git(&ws_root.join("mount-a"));
    write_file(
        &ws_root.join("mount-a"),
        "src/same.c",
        "int sentinel_alpha(void) { return 101; }\n",
    );
    git(&ws_root.join("mount-a"), &["add", "-A"]);
    git(&ws_root.join("mount-a"), &["commit", "-q", "-m", "mount a"]);
    let commit_mount_a = git(&ws_root.join("mount-a"), &["rev-parse", "HEAD"]);
    init_relationship_git(&ws_root.join("mount-b"));
    write_file(
        &ws_root.join("mount-b"),
        "src/same.c",
        "int sentinel_beta(void) { return 202; }\n",
    );
    git(&ws_root.join("mount-b"), &["add", "-A"]);
    git(&ws_root.join("mount-b"), &["commit", "-q", "-m", "mount b"]);
    let commit_mount_b = git(&ws_root.join("mount-b"), &["rev-parse", "HEAD"]);
    init_relationship_git(&ws_root.join("mount-c"));
    write_file(
        &ws_root.join("mount-c"),
        "src/same.c",
        "int sentinel_gamma(void) { return 303; }\n",
    );
    git(&ws_root.join("mount-c"), &["add", "-A"]);
    git(&ws_root.join("mount-c"), &["commit", "-q", "-m", "mount c"]);
    let index_sub = tmp.path().join("index-subset");
    let mut opts = IndexOptions::new(&ws_root, &index_sub);
    opts.selected_mounts = Some(vec!["mount-a".to_string(), "mount-b".to_string()]);
    let report_sub = build_index(&opts).unwrap();
    let snap_sub = report_sub.generation;
    assert_eq!(
        report_sub.selection.as_ref().unwrap()["selected_mounts"],
        json!(["mount-a", "mount-b"])
    );
    let port_sub = free_port();
    let mut server_sub = start_server(binary, &ws_root, &index_sub, port_sub);
    let mut client_sub = init_relationship_client(binary, port_sub, "mcp-workspace-subset");
    let discover_sub =
        check_workspace_parity(&mut client_sub, port_sub, json!({"mode": "discover"}));
    assert_eq!(discover_sub["snapshot_id"], snap_sub);
    assert_eq!(
        discover_sub["response"]["selection"],
        report_sub.selection.as_ref().unwrap().clone()
    );
    assert_eq!(
        discover_sub["response"]["selection"]["kind"],
        "openxref-manifest-mount-subset"
    );
    assert_eq!(
        discover_sub["response"]["selection"]["mode"],
        "explicit_mounts"
    );
    assert_eq!(
        discover_sub["response"]["selection"]["selected_mounts"],
        json!(["mount-a", "mount-b"])
    );
    assert_eq!(discover_sub["response"]["selection"]["captured_files"], 2);
    let repos = discover_sub["response"]["repositories"].as_array().unwrap();
    assert_eq!(repos.len(), 2);
    assert!(repos.iter().all(|repo| repo["name"] == "shared/project"));
    let repo_a = repos
        .iter()
        .find(|repo| repo["mount"] == "mount-a")
        .unwrap();
    let repo_b = repos
        .iter()
        .find(|repo| repo["mount"] == "mount-b")
        .unwrap();
    assert_eq!(repo_a["revision"], commit_mount_a);
    assert_eq!(repo_b["revision"], commit_mount_b);
    assert_ne!(repo_a["revision"], repo_b["revision"]);
    assert_eq!(repo_a["observed_head"], commit_mount_a);
    assert_eq!(repo_b["observed_head"], commit_mount_b);
    assert_eq!(repo_a["revision_status"], "clean");
    assert_eq!(repo_b["revision_status"], "clean");
    assert_eq!(repo_a["dirty"], false);
    assert_eq!(repo_b["dirty"], false);
    assert!(repo_a["revision_override"].is_null());
    assert!(repo_b["revision_override"].is_null());
    assert_eq!(repo_a["source_revision"]["commit"], commit_mount_a);
    assert_eq!(repo_b["source_revision"]["commit"], commit_mount_b);
    assert!(repos.iter().all(|repo| repo["mount"] != "mount-c"));
    let pinned_sub = check_workspace_parity(
        &mut client_sub,
        port_sub,
        json!({"mode": "pinned", "snapshot_id": snap_sub}),
    );
    assert_eq!(pinned_sub["response"], discover_sub["response"]);
    let file_a = client_sub.call_tool(
        "openxref_file",
        json!({"snapshot_id": snap_sub, "path": "mount-a/src/same.c"}),
    );
    assert_eq!(file_a["result"]["isError"], false, "{file_a}");
    assert!(file_a["result"]["structuredContent"]["response"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .any(|line| line.as_str().unwrap().contains("sentinel_alpha")));
    let hidden_file = client_sub.call_tool(
        "openxref_file",
        json!({"snapshot_id": snap_sub, "path": "mount-c/src/same.c"}),
    );
    assert_eq!(hidden_file["result"]["isError"], true, "{hidden_file}");
    assert_eq!(
        hidden_file["result"]["structuredContent"]["code"],
        "not_found"
    );
    let hidden_search = client_sub.call_tool(
        "openxref_search",
        json!({"snapshot_id": snap_sub, "q": "sentinel_gamma"}),
    );
    assert_eq!(hidden_search["result"]["isError"], false, "{hidden_search}");
    assert_eq!(
        hidden_search["result"]["structuredContent"]["response"]["hits"],
        json!([])
    );
    let selected_search = client_sub.call_tool(
        "openxref_search",
        json!({"snapshot_id": snap_sub, "q": "sentinel_alpha"}),
    );
    assert_eq!(
        selected_search["result"]["isError"], false,
        "{selected_search}"
    );
    assert_eq!(
        selected_search["result"]["structuredContent"]["response"]["hits"][0]["path"],
        "mount-a/src/same.c"
    );
    let _ = client_sub.finish();
    server_sub.stop();

    // Strip modern provenance blocks from the generation manifest: workspace
    // discovery must expose explicit unknown/null legacy fallbacks, never a
    // fabricated commit or live Git read, while still matching direct HTTP.
    let manifest_path = index_sub
        .join("generations")
        .join(&snap_sub)
        .join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest.as_object_mut().unwrap().remove("source_revision");
    manifest
        .as_object_mut()
        .unwrap()
        .remove("workspace_repositories");
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    fs::write(index_sub.join("CURRENT"), &snap_sub).unwrap();
    let port_legacy = free_port();
    let mut server_legacy = start_server(binary, &ws_root, &index_sub, port_legacy);
    assert_eq!(stats_snapshot(port_legacy), snap_sub);
    let mut client_legacy = init_relationship_client(binary, port_legacy, "mcp-workspace-legacy");
    let legacy =
        check_workspace_parity(&mut client_legacy, port_legacy, json!({"mode": "discover"}));
    assert_eq!(legacy["snapshot_id"], snap_sub);
    assert_eq!(legacy["response"]["selection"], Value::Null);
    assert_eq!(legacy["response"]["source_revision"]["kind"], "unknown");
    assert_eq!(legacy["response"]["source_revision"]["status"], "unknown");
    assert!(legacy["response"]["source_revision"]["commit"].is_null());
    assert!(legacy["response"]["source_revision"]["observed_head"].is_null());
    assert!(legacy["response"]["source_revision"]["dirty"].is_null());
    assert!(legacy["response"]["source_revision"]["reason"]
        .as_str()
        .unwrap()
        .contains("legacy"));
    let legacy_repos = legacy["response"]["repositories"].as_array().unwrap();
    assert!(!legacy_repos.is_empty());
    for repo in legacy_repos {
        assert!(repo["mount"].is_null(), "{repo}");
        assert_eq!(repo["revision"], "unknown");
        assert_eq!(repo["revision_status"], "unknown");
        assert!(repo["observed_head"].is_null());
        assert!(repo["dirty"].is_null());
        assert!(repo["revision_override"].is_null());
        assert_eq!(repo["source_revision"]["kind"], "unknown");
        assert_eq!(repo["source_revision"]["status"], "unknown");
        assert!(repo["source_revision"]["commit"].is_null());
        assert!(repo["source_revision"]["reason"]
            .as_str()
            .unwrap()
            .contains("legacy"));
    }
    let legacy_pinned = check_workspace_parity(
        &mut client_legacy,
        port_legacy,
        json!({"mode": "pinned", "snapshot_id": snap_sub}),
    );
    assert_eq!(legacy_pinned["response"], legacy["response"]);
    let _ = client_legacy.finish();
    server_legacy.stop();
}

#[test]
fn mcp_stdio_test_server_rejects_occupied_port_and_repins_after_true_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let index = tmp.path().join("index");
    write_file(
        &corpus,
        "refs.c",
        "int leaf(void) { return 0; }\n\
         int leaf2(void) { return 0; }\n\
         int use1(void) { return leaf(); }\n\
         int use2(void) { return leaf(); }\n\
         int use3(void) { return leaf2(); }\n",
    );
    build_index(&IndexOptions::new(&corpus, &index)).unwrap();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let mut server_a = start_server(binary, &corpus, &index, port);
    let snapshot_a = stats_snapshot(port);
    let leaf_a = find_symbol_id(port, "leaf", "refs.c");

    let mut client = McpClient::start(binary, &format!("http://127.0.0.1:{port}"));
    client.request(
        "initialize",
        json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "mcp-occupied-port-test", "version": "1.0"}
        }),
    );
    client.notify("notifications/initialized", json!({}));
    let before = client.call_tool(
        "openxref_refs",
        json!({"snapshot_id": snapshot_a, "symbol_id": leaf_a, "limit": 1}),
    );
    assert_eq!(before["result"]["isError"], false, "{before}");

    // Build a new generation B in the same index while A keeps serving the
    // old snapshot on the same fixed port.
    write_file(
        &corpus,
        "refs.c",
        "int leaf(void) { return 0; }\n\
         int leaf2(void) { return 0; }\n\
         int use1(void) { return leaf(); }\n\
         int use2(void) { return leaf(); }\n\
         int use3(void) { return leaf2(); }\n// changed\n",
    );
    let report = build_index(&IndexOptions::new(&corpus, &index)).unwrap();
    let snapshot_b = report.generation;
    assert_ne!(snapshot_b, snapshot_a);

    // Occupied listener negative control: B cannot bind while A owns the port;
    // the readiness helper MUST fail bounded instead of accepting A's healthy
    // 200 response, must clean B, and must leave A serving untouched.
    let started = Instant::now();
    let error = try_start_server(binary, &corpus, &index, port, Duration::from_secs(2))
        .err()
        .expect("occupied listener must not be reported as B ready");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "occupied-listener failure must be bounded, took {elapsed:?}: {error}"
    );
    assert!(error.contains("xref serve"), "{error}");
    assert_eq!(
        stats_snapshot(port),
        snapshot_a,
        "A must remain the serving owner after B startup failure"
    );
    let still_a = client.call_tool(
        "openxref_refs",
        json!({"snapshot_id": snapshot_a, "symbol_id": leaf_a, "limit": 1}),
    );
    assert_eq!(still_a["result"]["isError"], false, "{still_a}");

    // Release A's port and start the real B; stats must be B, old A pin must
    // stay typed 409 snapshot_mismatch with re-pin hint, and MCP works with B.
    server_a.stop();
    let mut server_b = start_server(binary, &corpus, &index, port);
    assert_eq!(stats_snapshot(port), snapshot_b);
    let stale = client.call_tool(
        "openxref_refs",
        json!({"snapshot_id": snapshot_a, "symbol_id": leaf_a, "limit": 1}),
    );
    assert_eq!(stale["result"]["isError"], true, "{stale}");
    assert_eq!(
        stale["result"]["structuredContent"]["code"],
        "snapshot_mismatch"
    );
    assert_eq!(stale["result"]["_meta"]["http_status"], 409);
    assert!(stale["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));
    let fresh_leaf_id = find_symbol_id(port, "leaf", "refs.c");
    let fresh = client.call_tool(
        "openxref_refs",
        json!({"snapshot_id": snapshot_b, "symbol_id": fresh_leaf_id, "limit": 1}),
    );
    assert_eq!(fresh["result"]["isError"], false, "{fresh}");
    assert_eq!(
        fresh["result"]["structuredContent"]["snapshot_id"],
        snapshot_b
    );
    let (stdout_lines, _stderr) = client.finish();
    assert!(stdout_lines.len() >= 3, "{stdout_lines:?}");
    server_b.stop();
}

#[test]
fn mcp_stdio_test_server_rejects_same_snapshot_label_from_other_index() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let index_a = tmp.path().join("index_a");
    let index_b = tmp.path().join("index_b");
    write_file(
        &corpus,
        "a.c",
        "int helper(void) { return 1; }\nint caller(void) { return helper(); }\n",
    );
    build_index(&IndexOptions::new(&corpus, &index_a)).unwrap();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let mut server_a = start_server(binary, &corpus, &index_a, port);
    let snapshot = stats_snapshot(port);
    copy_dir_for_test(&index_a, &index_b);
    assert_eq!(
        fs::read_to_string(index_b.join("CURRENT")).unwrap().trim(),
        snapshot,
        "other index fixture must carry the same snapshot label"
    );

    // Even though the expected snapshot label is identical and A answers 200
    // with that label on the port, B's own child never printed its listening
    // marker (bind failed), so the ownership gate must reject it bounded.
    let started = Instant::now();
    let error = try_start_server(binary, &corpus, &index_b, port, Duration::from_secs(2))
        .err()
        .expect("another index with the same snapshot label must not be accepted as B");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "same-label collision failure must be bounded, took {elapsed:?}: {error}"
    );
    assert!(error.contains("xref serve"), "{error}");
    assert_eq!(stats_snapshot(port), snapshot);
    server_a.stop();

    let mut server_b = start_server(binary, &corpus, &index_b, port);
    assert_eq!(stats_snapshot(port), snapshot);
    server_b.stop();
}

const MOCK_SLOW_SERVE_SOURCE: &str = r#"
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut index = String::new();
    let mut root = String::new();
    let mut port: u16 = 0;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-i" if i + 1 < args.len() => {
                index = args[i + 1].clone();
                i += 2;
            }
            "-r" if i + 1 < args.len() => {
                root = args[i + 1].clone();
                i += 2;
            }
            "-p" if i + 1 < args.len() => {
                port = args[i + 1].parse().expect("port");
                i += 2;
            }
            _ => i += 1,
        }
    }
    let snapshot = std::fs::read_to_string(format!("{index}/CURRENT"))
        .expect("CURRENT")
        .trim()
        .to_string();
    let delay_ms: u64 = std::fs::read_to_string(format!("{root}/mock_stats_delay_ms"))
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0);
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind mock port");
    println!("OpenXref listening on http://127.0.0.1:{port}");
    std::io::stdout().flush().expect("flush marker");
    loop {
        let (mut stream, _) = match listener.accept() {
            Ok(pair) => pair,
            Err(_) => break,
        };
        let mut request = Vec::new();
        let mut buffer = [0u8; 1024];
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        loop {
            match stream.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(count) => {
                    request.extend_from_slice(&buffer[..count]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
            }
        }
        let text = String::from_utf8_lossy(&request);
        if text.starts_with("GET /api/v1/stats ") {
            if delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            let body = format!("{{\"snapshot_id\":\"{snapshot}\"}}");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        } else {
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    }
}
"#;

fn compile_mock_server(dir: &Path) -> String {
    fs::create_dir_all(dir).unwrap();
    let source = dir.join("mock_slow_serve.rs");
    let binary = dir.join(if cfg!(windows) {
        "mock_slow_serve.exe"
    } else {
        "mock_slow_serve"
    });
    fs::write(&source, MOCK_SLOW_SERVE_SOURCE).unwrap();
    let output = Command::new("rustc")
        .args([
            "--edition=2021",
            "-A",
            "warnings",
            source.to_str().unwrap(),
            "-o",
            binary.to_str().unwrap(),
        ])
        .output()
        .expect("spawn rustc for mock readiness child");
    assert!(
        output.status.success(),
        "rustc mock readiness child failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    binary.to_string_lossy().into_owned()
}

fn port_accepts(port: u16) -> bool {
    TcpStream::connect_timeout(
        &SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(100),
    )
    .is_ok()
}

fn wait_port_closed(port: u16, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !port_accepts(port) {
            return true;
        }
        thread::sleep(Duration::from_millis(20));
    }
    !port_accepts(port)
}

#[test]
fn mcp_stdio_test_server_bounds_slow_stats_reply_to_caller_deadline_and_cleans_child() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let index = tmp.path().join("index");
    write_file(&corpus, "a.c", "int helper(void) { return 1; }\n");
    build_index(&IndexOptions::new(&corpus, &index)).unwrap();
    let mock = compile_mock_server(&tmp.path().join("mock_slow"));
    let port = free_port();

    // The mock child binds the port and prints its own listening marker, then
    // delays the stats reply for 5s. The caller allows only 300ms: the probe
    // must give each socket operation the remaining budget of that one absolute
    // deadline and fail/clean the child well before the old hard-coded 10s
    // socket timeout (or the 5s reply).
    fs::write(corpus.join("mock_stats_delay_ms"), "5000").unwrap();
    let started = Instant::now();
    let error = try_start_server(&mock, &corpus, &index, port, Duration::from_millis(300))
        .err()
        .expect("late stats reply must not be accepted after the readiness deadline");
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(250),
        "slow stats probe returned unrealistically early: {elapsed:?}: {error}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "slow stats probe was not bounded by the caller deadline: took {elapsed:?}: {error}"
    );
    assert!(error.contains("xref serve"), "{error}");
    assert!(error.contains("marker_seen=true"), "{error}");
    assert!(
        error.contains("timed out")
            || error.contains("deadline")
            || error.contains("did not prove"),
        "{error}"
    );
    assert!(
        wait_port_closed(port, Duration::from_secs(3)),
        "mock child still listening after bounded failure: {error}"
    );
}

#[test]
fn mcp_stdio_test_server_accepts_slow_stats_within_budget_and_times_out_without_reply() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let index = tmp.path().join("index");
    write_file(&corpus, "a.c", "int helper(void) { return 1; }\n");
    build_index(&IndexOptions::new(&corpus, &index)).unwrap();
    let mock = compile_mock_server(&tmp.path().join("mock_slow"));

    // Positive control: a slow-but-legal stats reply (700ms) is accepted when
    // it finishes inside the caller's 3s budget.
    let accept_port = free_port();
    fs::write(corpus.join("mock_stats_delay_ms"), "700").unwrap();
    let started = Instant::now();
    let mut server = try_start_server(&mock, &corpus, &index, accept_port, Duration::from_secs(3))
        .unwrap_or_else(|error| panic!("in-budget slow stats reply must be accepted: {error}"));
    assert!(started.elapsed() >= Duration::from_millis(600));
    server.stop();
    assert!(wait_port_closed(accept_port, Duration::from_secs(3)));

    // No-reply variant: the child binds and prints its marker, accepts the
    // stats connection, then never replies (30s). The 300ms readiness budget
    // must still fail bounded and clean the child.
    let hang_port = free_port();
    fs::write(corpus.join("mock_stats_delay_ms"), "30000").unwrap();
    let started = Instant::now();
    let error = try_start_server(
        &mock,
        &corpus,
        &index,
        hang_port,
        Duration::from_millis(300),
    )
    .err()
    .expect("a stats endpoint that never replies must time out");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "no-reply stats probe was not bounded by the caller deadline: took {elapsed:?}: {error}"
    );
    assert!(error.contains("xref serve"), "{error}");
    assert!(error.contains("marker_seen=true"), "{error}");
    assert!(
        wait_port_closed(hang_port, Duration::from_secs(3)),
        "no-reply mock child still listening after bounded failure: {error}"
    );
}
