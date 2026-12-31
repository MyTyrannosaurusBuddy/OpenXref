//! Real two-process reader lease lifecycle and GC diagnostic tests (#57).

use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::retention::ReaderLease;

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

fn start_pinned_reader(
    binary: &str,
    corpus: &Path,
    index: &Path,
    snapshot: &str,
    port: u16,
) -> Server {
    let child = Command::new(binary)
        .args([
            "serve",
            "-i",
            index.to_str().unwrap(),
            "-r",
            corpus.to_str().unwrap(),
            "--snapshot",
            snapshot,
            "-p",
            &port.to_string(),
            "--bind",
            "127.0.0.1",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn pinned xref serve");
    let mut server = Server(Some(child));
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(Some(status)) = server.0.as_mut().unwrap().try_wait() {
            panic!("pinned reader exited early: {status}");
        }
        if let Ok((200, health)) = http_get(port, "/api/v1/health") {
            if health["ready"] == true {
                return server;
            }
        }
        assert!(
            Instant::now() < deadline,
            "pinned reader did not become healthy"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn gc_plan(binary: &str, index: &Path) -> Value {
    let output = Command::new(binary)
        .args(["gc-plan", "-i", index.to_str().unwrap(), "--json"])
        .output()
        .expect("run gc-plan");
    assert!(
        output.status.success(),
        "gc-plan failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    serde_json::from_slice(&output.stdout).expect("gc-plan JSON")
}

fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &dst.join(entry.file_name()));
        } else {
            fs::copy(entry.path(), dst.join(entry.file_name())).unwrap();
        }
    }
}

#[test]
fn two_process_reader_lease_protects_old_generation_and_survives_b_publish() {
    let root = tempfile::tempdir().unwrap();
    let index = tempfile::tempdir().unwrap();
    fs::write(root.path().join("a.c"), "int a(void) { return 1; }\n").unwrap();
    fs::write(root.path().join("b.c"), "int b(void) { return 2; }\n").unwrap();
    build_index(&IndexOptions::new(root.path(), index.path())).unwrap();
    let gen_a = fs::read_to_string(index.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let mut reader = start_pinned_reader(binary, root.path(), index.path(), &gen_a, port);
    let (status, before_b) =
        http_get(port, &format!("/api/v1/file?path=a.c&snapshot_id={gen_a}")).unwrap();
    assert_eq!(status, 200, "{before_b}");
    assert!(before_b["lines"][0].as_str().unwrap().contains("return 1"));

    // Publish B while A reader process remains alive: CURRENT moves to B, but
    // A still serves its pinned old snapshot and keeps its lease.
    fs::write(root.path().join("a.c"), "int a(void) { return 9; }\n").unwrap();
    build_index(&IndexOptions::new(root.path(), index.path())).unwrap();
    let gen_b = fs::read_to_string(index.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(gen_a, gen_b);
    let current_before = fs::read(index.path().join("CURRENT")).unwrap();
    let (status, after_b) =
        http_get(port, &format!("/api/v1/file?path=a.c&snapshot_id={gen_a}")).unwrap();
    assert_eq!(status, 200, "{after_b}");
    assert!(
        after_b["lines"][0].as_str().unwrap().contains("return 1"),
        "A reader must keep reading its old snapshot after B publish: {after_b}"
    );

    // Create an otherwise-orphan generation copy so the diagnostic outcome for
    // an active lease and its normal release/stale crash is unambiguous.
    let orphan = "gen-reader-orphan".to_string();
    let orphan_dir = index.path().join("generations").join(&orphan);
    copy_dir(&index.path().join("generations").join(&gen_a), &orphan_dir);
    let manifest_path = orphan_dir.join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["generation"] = Value::String(orphan.clone());
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();

    // Second local reader lease (held by this test process) on the orphan.
    let orphan_lease = ReaderLease::acquire(index.path(), &orphan).unwrap();
    let plan = gc_plan(binary, index.path());
    assert_eq!(plan["current_generation"], gen_b.as_str());
    assert_eq!(plan["active_reader_information"]["available"], true);
    assert_eq!(
        plan["active_reader_information"]["coverage_complete"],
        false
    );
    assert_eq!(
        plan["active_reader_information"]["unregistered_readers_possible"],
        true
    );
    assert!(plan["blocked_reasons"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("reader_registry_coverage_incomplete")));
    assert_eq!(plan["active_reader_information"]["active_readers"], 2);
    let readers = plan["active_reader_information"]["readers"]
        .as_array()
        .unwrap();
    assert!(readers
        .iter()
        .any(|read| read["generation"] == gen_a.as_str()));
    assert!(readers
        .iter()
        .any(|read| read["generation"] == orphan.as_str()));
    let protected = plan["protected_generations"].as_array().unwrap();
    let a_protected = protected
        .iter()
        .find(|entry| entry["generation"] == gen_a.as_str())
        .unwrap();
    assert!(a_protected["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|reason| reason == "active_reader_lease"));
    let orphan_protected = protected
        .iter()
        .find(|entry| entry["generation"] == orphan.as_str())
        .expect("leased orphan must be protected");
    assert!(orphan_protected["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|reason| reason == "active_reader_lease"));
    assert!(plan["orphan_candidates"].as_array().unwrap().is_empty());
    assert_eq!(
        fs::read(index.path().join("CURRENT")).unwrap(),
        current_before
    );

    // Normal release of the second reader: only A's process lease remains and
    // the orphan becomes a diagnostic candidate again.
    drop(orphan_lease);
    let plan = gc_plan(binary, index.path());
    assert_eq!(plan["active_reader_information"]["active_readers"], 1);
    let orphan_entries = plan["orphan_candidates"].as_array().unwrap();
    let orphans: Vec<&str> = orphan_entries
        .iter()
        .map(|entry| entry["generation"].as_str().unwrap())
        .collect();
    assert_eq!(orphans, vec![orphan.as_str()]);
    assert_eq!(orphan_entries[0]["reclaimable"], false);
    assert_eq!(
        orphan_entries[0]["reason"],
        "not_observed_in_reader_registry; coverage incomplete, unregistered readers may still hold this generation"
    );

    // Abnormal process exit (kill without Drop): the stale lease file remains
    // but its OS lock is released, so diagnostics ignores it and never marks
    // the old generation as actively read.
    let mut child = reader.0.take().unwrap();
    child.kill().unwrap();
    let _ = child.wait();
    // Drop guard does nothing because child was already taken.
    let mut plan = gc_plan(binary, index.path());
    for _ in 0..50 {
        if plan["active_reader_information"]["active_readers"] == 0 {
            break;
        }
        thread::sleep(Duration::from_millis(20));
        plan = gc_plan(binary, index.path());
    }
    assert_eq!(plan["active_reader_information"]["active_readers"], 0);
    assert!(
        plan["active_reader_information"]["stale_leases_ignored"]
            .as_u64()
            .unwrap()
            >= 1
    );
    let orphans: Vec<&str> = plan["orphan_candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["generation"].as_str().unwrap())
        .collect();
    assert_eq!(orphans, vec![orphan.as_str()]);
    assert_eq!(
        fs::read(index.path().join("CURRENT")).unwrap(),
        current_before
    );
}
