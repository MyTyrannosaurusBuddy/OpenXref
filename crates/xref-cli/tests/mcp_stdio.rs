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
use std::sync::mpsc;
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
    client.notify("notifications/initialized", json!({}));
    assert_eq!(client.request("ping", json!({}))["result"], json!({}));

    let listed = client.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 4, "only the four read-only tools are exposed");
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"openxref_file"));
    assert!(names.contains(&"openxref_xref"));
    assert!(names.contains(&"openxref_refs"));
    assert!(names.contains(&"openxref_relationships"));
    assert!(!names
        .iter()
        .any(|name| *name == "search" || *name == "graph"));
    for tool in tools {
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert_eq!(tool["annotations"]["destructiveHint"], false);
        assert_eq!(tool["annotations"]["openWorldHint"], false);
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        assert!(tool["inputSchema"]["required"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == "snapshot_id"));
    }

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
        json!({"name": "openxref_search", "arguments": {}}),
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
    assert_eq!(tools.len(), 4);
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
    assert_eq!(tools.len(), 4);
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
