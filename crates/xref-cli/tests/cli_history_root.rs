//! Actual CLI `xref serve` negative for missing authorized history root (#70).

use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use xref_index::pipeline::{build_index, IndexOptions};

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

struct Server(Option<Child>);
impl Drop for Server {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn start_server(binary: &str, index: &std::path::Path, port: u16) -> Server {
    let child = Command::new(binary)
        .args([
            "serve",
            "-i",
            index.to_str().unwrap(),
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
    let deadline = Instant::now() + Duration::from_secs(15);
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

#[test]
fn cli_serve_without_root_or_manifest_root_fails_history_closed_but_serves_other_routes() {
    let root = tempfile::tempdir().unwrap();
    let index = tempfile::tempdir().unwrap();
    fs::write(root.path().join("a.c"), "int a(void) { return 0; }\n").unwrap();
    build_index(&IndexOptions::new(root.path(), index.path())).unwrap();
    let generation = fs::read_to_string(index.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let manifest_path = index
        .path()
        .join("generations")
        .join(&generation)
        .join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest.as_object_mut().unwrap().remove("root");
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let port = free_port();
    let binary = env!("CARGO_BIN_EXE_xref");
    let _server = start_server(binary, index.path(), port);
    let snapshot = generation;

    // Non-history startup/serving remains compatible without any root.
    let (status, health) = http_get(port, "/api/v1/health").unwrap();
    assert_eq!(status, 200, "{health}");
    let (status, file) = http_get(
        port,
        &format!("/api/v1/file?path=a.c&snapshot_id={snapshot}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{file}");
    assert!(file["lines"][0].as_str().unwrap().contains("int a"));

    // No explicit --root and no manifest root: typed fail-closed, no "." default.
    let (status, error) = http_get(
        port,
        &format!("/api/v1/file/history?snapshot_id={snapshot}&path=a.c"),
    )
    .unwrap();
    assert_eq!(status, 409, "{error}");
    assert_eq!(error["code"], "history_repository_unavailable");
    assert_eq!(error["retryable"], false);
    assert!(error["error"]
        .as_str()
        .unwrap()
        .contains("fixed authorized local repository root"));
}

#[test]
fn cli_serve_does_not_use_old_generation_manifest_root_after_generation_switch() {
    let root = tempfile::tempdir().unwrap();
    let index = tempfile::tempdir().unwrap();
    fs::write(root.path().join("a.c"), "int a(void) { return 0; }\n").unwrap();
    build_index(&IndexOptions::new(root.path(), index.path())).unwrap();
    let gen_a = fs::read_to_string(index.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    // Make a real second generation B (content change) while keeping A's
    // manifest root intact.
    fs::write(root.path().join("a.c"), "int a(void) { return 1; }\n").unwrap();
    build_index(&IndexOptions::new(root.path(), index.path())).unwrap();
    let gen_b = fs::read_to_string(index.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(gen_a, gen_b);
    let manifest_a_path = index
        .path()
        .join("generations")
        .join(&gen_a)
        .join("manifest.json");
    let manifest_a: Value = serde_json::from_slice(&fs::read(&manifest_a_path).unwrap()).unwrap();
    assert!(manifest_a["root"]
        .as_str()
        .is_some_and(|value| !value.is_empty()));
    // Remove only B's manifest root: the loaded generation has no history
    // root even though the old retained generation still records one.
    let manifest_b_path = index
        .path()
        .join("generations")
        .join(&gen_b)
        .join("manifest.json");
    let mut manifest_b: Value =
        serde_json::from_slice(&fs::read(&manifest_b_path).unwrap()).unwrap();
    manifest_b.as_object_mut().unwrap().remove("root");
    fs::write(
        &manifest_b_path,
        serde_json::to_vec_pretty(&manifest_b).unwrap(),
    )
    .unwrap();

    let port = free_port();
    let binary = env!("CARGO_BIN_EXE_xref");
    let _server = start_server(binary, index.path(), port);
    // Loaded B has no root: must not borrow A's old manifest root to serve B.
    let (status, error) = http_get(
        port,
        &format!("/api/v1/file/history?snapshot_id={gen_b}&path=a.c"),
    )
    .unwrap();
    assert_eq!(status, 409, "{error}");
    assert_eq!(error["code"], "history_repository_unavailable");
    let (status, error) = http_get(
        port,
        &format!("/api/v1/file/history?snapshot_id={gen_a}&path=a.c"),
    )
    .unwrap();
    assert_eq!(status, 409, "{error}");
    assert_eq!(error["code"], "snapshot_mismatch");
}
