//! Real `xref serve` startup + HTTP tests for the operator-configured fixed
//! file-diff snapshot pair (#81).

use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use xref_index::pipeline::{build_index, IndexOptions};

const PINNED_PATH: &str = "src/中文 空格 file.c";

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
    git(root, &["config", "user.email", "cli-diff@example.test"]);
    git(root, &["config", "user.name", "CLI Diff Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn build_generation(root: &Path, index: &Path) -> String {
    build_index(&IndexOptions::new(root, index)).unwrap();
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

fn start_server(binary: &str, index: &Path, repo: &Path, port: u16, extra_args: &[&str]) -> Server {
    let mut command = Command::new(binary);
    command.args(["serve", "-i"]).arg(index).arg("-r").arg(repo);
    command.args(extra_args);
    let child = command
        .args(["-p", &port.to_string(), "--bind", "127.0.0.1"])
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

fn gc_plan(binary: &str, index: &Path) -> Value {
    let output = Command::new(binary)
        .args(["gc-plan", "-i"])
        .arg(index)
        .arg("--json")
        .output()
        .expect("run gc-plan");
    assert!(
        output.status.success(),
        "gc-plan failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "gc-plan stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("gc-plan JSON")
}

fn active_reader_generations(plan: &Value) -> Vec<String> {
    plan["active_reader_information"]["readers"]
        .as_array()
        .map(|readers| {
            readers
                .iter()
                .map(|reader| {
                    reader["generation"]
                        .as_str()
                        .expect("active reader generation")
                        .to_string()
                })
                .collect()
        })
        .unwrap_or_default()
}

fn wait_active_readers(binary: &str, index: &Path, expected: usize) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let plan = gc_plan(binary, index);
        if plan["active_reader_information"]["available"] == true
            && plan["active_reader_information"]["active_readers"] == expected
        {
            return plan;
        }
        assert!(
            Instant::now() < deadline,
            "expected {expected} active readers, got {plan}"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn assert_serve_startup_fails(
    binary: &str,
    index: &Path,
    repo: &Path,
    extra_args: &[&str],
    expected_stderr: &str,
) {
    let port = free_port();
    let mut command = Command::new(binary);
    command.args(["serve", "-i"]).arg(index).arg("-r").arg(repo);
    command.args(extra_args);
    let mut child = command
        .args(["-p", &port.to_string(), "--bind", "127.0.0.1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn xref serve");
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        match child.try_wait().unwrap() {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("xref serve did not fail startup as expected");
            }
            None => thread::sleep(Duration::from_millis(25)),
        }
    };
    assert!(!status.success(), "startup must fail: {extra_args:?}");
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(expected_stderr),
        "expected stderr containing {expected_stderr:?}, got: {stderr}"
    );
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

fn fixture() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
    String,
    String,
    String,
    String,
) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(
        &repo,
        PINNED_PATH,
        "line1 alpha\nline2 bravo\nline3 charlie\nline4 delta\nline5 echo\n",
    );
    let commit_a = commit_all(&repo, "A");
    let gen_a = build_generation(&repo, &index);
    write(
        &repo,
        PINNED_PATH,
        "line1 alpha\nline2 bravo B\nline3 charlie\nline4 delta B\nline5 echo\nline6 foxtrot B\n",
    );
    let commit_b = commit_all(&repo, "B");
    let gen_b = build_generation(&repo, &index);
    assert_ne!(gen_a, gen_b);
    (tmp, repo, index, gen_a, commit_a, gen_b, commit_b)
}

#[test]
fn cli_serve_file_diff_enables_fixed_pair_and_matches_pinned_diff() {
    let (_tmp, repo, index, gen_a, commit_a, gen_b, commit_b) = fixture();
    let port = free_port();
    let binary = env!("CARGO_BIN_EXE_xref");
    let server = start_server(
        binary,
        &index,
        &repo,
        port,
        &["--file-diff-old-snapshot", &gen_a],
    );
    let path = query_encode(PINNED_PATH);
    let (status, body) = http_get(
        port,
        &format!("/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_b}&path={path}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["old_snapshot_id"], gen_a);
    assert_eq!(body["new_snapshot_id"], gen_b);
    assert_eq!(body["path"], PINNED_PATH);
    assert_eq!(body["old_commit"], commit_a);
    assert_eq!(body["new_commit"], commit_b);
    assert_eq!(body["complete"], true);
    assert_eq!(body["truncated"], false);
    assert!(!body["hunks"].as_array().unwrap().is_empty());
    assert!(body.get("next_cursor").is_none());

    // Swapped pins are typed 409; no fallback or reversal.
    let (status, error) = http_get(
        port,
        &format!("/api/v1/file/diff?old_snapshot_id={gen_b}&new_snapshot_id={gen_a}&path={path}"),
    )
    .unwrap();
    assert_eq!(status, 409, "{error}");
    assert_eq!(error["code"], "snapshot_mismatch");
    assert!(error.get("hunks").is_none());

    let (status, caps) = http_get(port, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["file_diff"], true);
    assert_eq!(caps["limits"]["diff_max_output_bytes"], 262_144);
    assert_eq!(caps["limits"]["diff_max_lines"], 2_000);
    assert_eq!(
        caps["file_diff_pair"],
        json!({ "old_snapshot_id": gen_a, "new_snapshot_id": gen_b })
    );

    // Default CURRENT new snapshot holds a real reader lease for the actual
    // loaded generation, together with the old retained generation.
    let plan = wait_active_readers(binary, &index, 2);
    let mut active = active_reader_generations(&plan);
    active.sort();
    let mut expected = vec![gen_a.clone(), gen_b.clone()];
    expected.sort();
    assert_eq!(active, expected, "{plan}");

    // Advancing CURRENT to a new generation C while the server lives does not
    // drift the pair or drop/transfer the A/B leases.
    write(&repo, PINNED_PATH, "C advanced after startup\n");
    let commit_c = commit_all(&repo, "C after server startup");
    let gen_c = build_generation(&repo, &index);
    assert_ne!(gen_b, gen_c);
    assert_ne!(commit_b, commit_c);
    let plan_after_c = gc_plan(binary, &index);
    assert_eq!(
        plan_after_c["active_reader_information"]["available"], true,
        "{plan_after_c}"
    );
    assert_eq!(
        plan_after_c["active_reader_information"]["active_readers"], 2,
        "{plan_after_c}"
    );
    let mut active_after_c = active_reader_generations(&plan_after_c);
    active_after_c.sort();
    assert_eq!(active_after_c, expected, "{plan_after_c}");
    assert!(!active_after_c.contains(&gen_c));
    let (status, after_c) = http_get(
        port,
        &format!("/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_b}&path={path}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{after_c}");
    assert_eq!(after_c, body);
    let (status, moved_pin) = http_get(
        port,
        &format!("/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_c}&path={path}"),
    )
    .unwrap();
    assert_eq!(status, 409, "{moved_pin}");
    assert_eq!(moved_pin["code"], "snapshot_mismatch");

    // Process exit releases both active leases (gc-plan observes zero active
    // readers; any stale files are ignored because their OS locks are gone).
    drop(server);
    let after_exit = wait_active_readers(binary, &index, 0);
    assert_eq!(
        after_exit["active_reader_information"]["active_readers"], 0,
        "{after_exit}"
    );
}

#[test]
fn cli_serve_file_diff_with_explicit_snapshot_leases_both_ends() {
    let (_tmp, repo, index, gen_a, commit_a, gen_b, commit_b) = fixture();
    let port = free_port();
    let binary = env!("CARGO_BIN_EXE_xref");
    let server = start_server(
        binary,
        &index,
        &repo,
        port,
        &["--snapshot", &gen_b, "--file-diff-old-snapshot", &gen_a],
    );
    let path = query_encode(PINNED_PATH);
    let (status, body) = http_get(
        port,
        &format!("/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_b}&path={path}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["old_snapshot_id"], gen_a);
    assert_eq!(body["new_snapshot_id"], gen_b);
    assert_eq!(body["old_commit"], commit_a);
    assert_eq!(body["new_commit"], commit_b);

    let plan = wait_active_readers(binary, &index, 2);
    let mut active = active_reader_generations(&plan);
    active.sort();
    let mut expected = vec![gen_a.clone(), gen_b.clone()];
    expected.sort();
    assert_eq!(active, expected, "{plan}");

    drop(server);
    wait_active_readers(binary, &index, 0);
}

#[test]
fn cli_serve_without_file_diff_pair_keeps_route_unavailable_and_existing_routes() {
    let (_tmp, repo, index, gen_a, _commit_a, gen_b, _commit_b) = fixture();
    let port = free_port();
    let binary = env!("CARGO_BIN_EXE_xref");
    let server = start_server(binary, &index, &repo, port, &[]);
    // Diff-disabled serving must not create any reader lease (existing
    // non-diff startup semantics are unchanged).
    assert!(
        !index.join(".reader-leases").exists(),
        "diff-disabled serve must not create a reader lease registry"
    );
    let plan = gc_plan(binary, &index);
    assert_eq!(
        plan["active_reader_information"]["available"], false,
        "{plan}"
    );
    let path = query_encode(PINNED_PATH);
    let (status, error) = http_get(
        port,
        &format!("/api/v1/file/diff?old_snapshot_id={gen_a}&new_snapshot_id={gen_b}&path={path}"),
    )
    .unwrap();
    assert_eq!(status, 409, "{error}");
    assert_eq!(error["code"], "file_diff_unavailable");
    assert!(error.get("hunks").is_none());

    let (status, caps) = http_get(port, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["file_diff"], false);
    assert!(caps.get("file_diff_pair").is_none());
    assert_eq!(caps["features"]["file_history"], true);
    assert_eq!(caps["features"]["file_blame"], true);

    // Existing history route still works against the serving snapshot B.
    let (status, history) = http_get(
        port,
        &format!("/api/v1/file/history?snapshot_id={gen_b}&path={path}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{history}");
    assert_eq!(history["snapshot_id"], gen_b);
    assert!(!history["entries"].as_array().unwrap().is_empty());
    let (status, file) = http_get(
        port,
        &format!("/api/v1/file?snapshot_id={gen_b}&path={path}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{file}");
    assert_eq!(file["snapshot_id"], gen_b);
    assert!(file["lines"]
        .as_array()
        .unwrap()
        .iter()
        .any(|line| line == "line2 bravo B"));
    drop(server);
}

#[test]
fn cli_serve_missing_file_diff_old_generation_fails_startup() {
    let (_tmp, repo, index, _gen_a, _commit_a, gen_b, _commit_b) = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    assert_serve_startup_fails(
        binary,
        &index,
        &repo,
        &["--file-diff-old-snapshot", "gen-does-not-exist"],
        "open file diff old retained generation 'gen-does-not-exist'",
    );
    // CURRENT remains B; startup failure never edits CURRENT or repository.
    assert_eq!(
        fs::read_to_string(index.join("CURRENT")).unwrap().trim(),
        gen_b
    );
    // The new-side required lease acquired during startup is released on the
    // failed startup path too.
    let plan = gc_plan(binary, &index);
    assert!(
        plan["active_reader_information"]["available"] == false
            || plan["active_reader_information"]["active_readers"] == 0,
        "{plan}"
    );
}

#[test]
fn cli_serve_file_diff_fails_closed_when_reader_lease_unavailable() {
    let (_tmp, repo, index, gen_a, _commit_a, _gen_b, _commit_b) = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    // Block the advisory lease registry path with a regular file: normal
    // open_generation() would silently degrade to an unleased pool, but the
    // fixed diff pair requires leases for both ends and must fail startup.
    let blocker = index.join(".reader-leases");
    fs::write(&blocker, b"lease registry unavailable").unwrap();
    assert_serve_startup_fails(
        binary,
        &index,
        &repo,
        &["--file-diff-old-snapshot", &gen_a],
        "reader lease",
    );
    assert_eq!(fs::read(&blocker).unwrap(), b"lease registry unavailable");

    // With diff disabled, the same blocked registry does not change existing
    // startup/serving behavior (no lease is required or attempted for CURRENT).
    let port = free_port();
    let server = start_server(binary, &index, &repo, port, &[]);
    let (status, health) = http_get(port, "/api/v1/health").unwrap();
    assert_eq!(status, 200, "{health}");
    assert_eq!(fs::read(&blocker).unwrap(), b"lease registry unavailable");
    drop(server);
}
