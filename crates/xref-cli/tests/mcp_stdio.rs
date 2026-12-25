//! Real stdio MCP client + local loopback fixture parity tests for #42.
//!
//! These tests spawn the real `xref serve` backend and the real `xref mcp`
//! child process, speak newline-delimited JSON-RPC over pipes, and compare
//! each read tool's structured response with the corresponding HTTP v1 JSON.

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
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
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
}

impl Server {
    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

fn start_server(binary: &str, corpus: &Path, index: &Path, port: u16) -> Server {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let child = Command::new(binary)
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
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn xref serve");
        let mut server = Server { child: Some(child) };
        let healthy = loop {
            let child = server.child.as_mut().expect("server child");
            if let Ok(Some(status)) = child.try_wait() {
                if Instant::now() >= deadline {
                    panic!("xref serve exited before becoming healthy: {status}");
                }
                break false;
            }
            if let Ok((200, _)) = http_get(port, "/api/v1/health") {
                break true;
            }
            if Instant::now() >= deadline {
                panic!("xref serve did not become healthy on port {port}");
            }
            thread::sleep(Duration::from_millis(25));
        };
        if healthy {
            return server;
        }
        server.stop();
        if Instant::now() >= deadline {
            panic!("xref serve could not bind port {port}");
        }
        thread::sleep(Duration::from_millis(50));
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
    client.notify("notifications/initialized", json!({}));
    assert_eq!(client.request("ping", json!({}))["result"], json!({}));

    let listed = client.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(
        tools.len(),
        17,
        "only the seventeen read-only tools are exposed"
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
    assert!(names.contains(&"openxref_symbols_qualified"));
    assert!(names.contains(&"openxref_symbols_location"));
    assert!(names.contains(&"openxref_symbols_prefix"));
    assert!(names.contains(&"openxref_file_find"));
    assert!(names.contains(&"openxref_file_blame"));
    assert!(names.contains(&"openxref_file_history"));
    assert!(names.contains(&"openxref_file_diff"));
    assert!(names.contains(&"openxref_directory_history"));
    assert!(names.contains(&"openxref_file_history_pages"));
    assert!(names.contains(&"openxref_directory_history_pages"));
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
        } else if tool["name"] == "openxref_file_diff" {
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
        json!({"name": "openxref_search_ast", "arguments": {}}),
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
    assert_eq!(tools.len(), 17);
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
        "http://10.0.0.1:7890",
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
    assert_eq!(tools.len(), 17);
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
    assert_eq!(tools.len(), 17);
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
    assert_eq!(branches.len(), 4);
    let kinds: Vec<&str> = branches
        .iter()
        .map(|branch| {
            branch["properties"]["kind"]["const"]
                .as_str()
                .expect("item kind const")
        })
        .collect();
    assert_eq!(kinds, vec!["file", "xref", "refs", "relationships"]);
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
        "openxref_refs GET",
        "item-local",
    ] {
        assert!(
            context_exact_desc.contains(needle),
            "{needle}: {context_exact_desc}"
        );
    }
    let description = context_tool["description"].as_str().unwrap();
    for needle in [
        "1..=16 items",
        "256 KiB",
        "2 MiB",
        "8 MiB",
        "5000 ms",
        "limit <= 100",
        "POST /api/v1/context",
        "never switches",
        "exact_path",
        "openxref_refs GET",
        "item-local",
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

    for args in [
        json!({"items": [{"kind": "file", "path": "demo.c"}]}),
        json!({"snapshot_id": " ", "items": [{"kind": "file", "path": "demo.c"}]}),
        json!({"snapshot_id": snapshot}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "file", "path": "demo.c"}], "extra": true}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "search", "q": "x"}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "file", "path": "demo.c", "extra": true}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "xref", "path": "demo.c", "line": 0}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "refs", "symbol_id": source_id, "offset": 0}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "refs", "symbol_id": source_id, "limit": -1}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "refs", "symbol_id": source_id, "exact_path": "demo.c", "cursor": "x"}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "refs", "exact_path": "demo.c"}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "refs", "symbol_id": source_id, "exact_path": "demo.c", "origin": 7}]}),
        json!({"snapshot_id": snapshot, "items": [{"kind": "file", "path": "demo.c", "start_line": "0"}]}),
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
            {"kind": "file", "path": "demo.c", "start_line": 0, "end_line": 1}
        ]
    });
    let old = check_context_parity(&mut client, port, old_args);
    let old_items = old["response"]["items"].as_array().unwrap();
    assert_eq!(old_items.len(), 4);
    for (index, expected_idx) in [
        (0usize, "idx_relationships_source_origin"),
        (1, "idx_relationships_target_origin"),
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
    assert_eq!(tools.len(), 17);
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
        "openxref_context",
        "openxref_symbols_qualified",
        "openxref_symbols_location",
        "openxref_symbols_prefix",
        "openxref_file_find",
        "openxref_file_blame",
        "openxref_file_history",
        "openxref_file_diff",
        "openxref_directory_history",
        "openxref_file_history_pages",
        "openxref_directory_history_pages",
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
        17,
        "only the seventeen read-only tools are exposed"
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
