//! Real `xref serve` startup + HTTP tests for the operator-configured fixed
//! file-diff snapshot pair (#81).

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
    // Keep literal NFC/NFD fixture paths byte-exact on macOS too: with Git's
    // default precomposeunicode, HEAD would store NFD paths precomposed while
    // the filesystem walk captures them literally, making the snapshot look
    // dirty despite a clean commit.
    git(root, &["config", "core.precomposeunicode", "false"]);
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

// ---------------------------------------------------------------------------
// MCP + fixed-pair diff (#170) integration helpers and tests.
// ---------------------------------------------------------------------------

const DIFF_PATH: &str = "src/中文 空格+%_ diff file.c";
const DIFF_NFC_PATH: &str = "src/nfc/caf\u{00e9}+%_ diff.c";
const DIFF_NFD_PATH: &str = "src/nfd/cafe\u{0301}+%_ diff.c";
const DIFF_COLON_PATH: &str = "src/colon:literal diff.c";
const DIFF_NO_LF_PATH: &str = "src/no_lf_diff.c";
const DIFF_SAME_PATH: &str = "src/same blob diff.c";
const DIFF_BINARY_PATH: &str = "src/binary_diff.dat";
const DIFF_ADDED_PATH: &str = "src/added_diff.c";
const DIFF_DELETED_PATH: &str = "src/deleted_diff.c";
const DIFF_RENAME_OLD: &str = "src/rename_old_diff.c";
const DIFF_RENAME_NEW: &str = "src/rename_new_diff.c";
const DIFF_MISSING_PATH: &str = "src/missing_diff.c";

fn write_bytes(root: &Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn diff_content_a() -> String {
    (1..=30)
        .map(|line| format!("diff line{line:02} alpha\n"))
        .collect()
}

fn diff_content_b() -> String {
    let mut lines = Vec::new();
    for line in 1..=30 {
        match line {
            3 => lines.push("diff line03 bravo B".to_string()),
            4 => lines.push("diff line04 bravo B".to_string()),
            14 => {}
            20 => lines.push("diff line20 bravo B".to_string()),
            26 => {
                lines.push("diff line26 bravo B".to_string());
                lines.push("inserted after 26".to_string());
            }
            _ => lines.push(format!("diff line{line:02} alpha")),
        }
    }
    format!("{}\n", lines.join("\n"))
}

fn diff_query_encode(raw: &str) -> String {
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

fn diff_uri(old_pin: &str, new_pin: &str, path: &str) -> String {
    format!(
        "/api/v1/file/diff?old_snapshot_id={}&new_snapshot_id={}&path={}",
        diff_query_encode(old_pin),
        diff_query_encode(new_pin),
        diff_query_encode(path)
    )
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

fn parse_diff_range_oracle(text: &str) -> (u64, u64) {
    if let Some((start, count)) = text.split_once(',') {
        (start.parse::<u64>().unwrap(), count.parse::<u64>().unwrap())
    } else {
        (text.parse::<u64>().unwrap(), 1)
    }
}

/// Independent unified-diff oracle via a direct Git invocation + independent
/// parser. Never calls OpenXref library or HTTP code.
struct OracleHunkState {
    old_start: u64,
    old_lines: u64,
    new_start: u64,
    new_lines: u64,
    header: String,
    lines: Vec<Value>,
    old_cursor: u64,
    new_cursor: u64,
    old_seen: u64,
    new_seen: u64,
}

impl OracleHunkState {
    fn finish(self) -> Value {
        json!({
            "old_start": self.old_start,
            "old_lines": self.old_lines,
            "new_start": self.new_start,
            "new_lines": self.new_lines,
            "header": self.header,
            "lines": self.lines,
        })
    }
}

fn git_diff_oracle(
    repo: &Path,
    old_commit: &str,
    new_commit: &str,
    path: &str,
    _old_missing_lf: bool,
    _new_missing_lf: bool,
) -> (Value, Vec<u8>) {
    let output = Command::new("git")
        .current_dir(repo)
        .env("GIT_ATTR_SOURCE", new_commit)
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .args([
            "--literal-pathspecs",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-U3",
            "--diff-algorithm=myers",
            old_commit,
            new_commit,
            "--",
            path,
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "oracle git diff failed for {path:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = output.stdout;
    let mut hunks: Vec<Value> = Vec::new();
    let mut current: Option<OracleHunkState> = None;
    let text = String::from_utf8(stdout.clone()).unwrap();
    let raw_lines: Vec<&str> = text.split('\n').collect();
    for line in raw_lines.iter().take(raw_lines.len().saturating_sub(1)) {
        if line.starts_with("@@") {
            if let Some(state) = current.take() {
                hunks.push(state.finish());
            }
            let rest = line.strip_prefix("@@ -").unwrap();
            let (old_range, after_old) = rest.split_once(" +").unwrap();
            let (new_range, _) = after_old.split_once(" @@").unwrap();
            let (old_start, old_lines) = parse_diff_range_oracle(old_range);
            let (new_start, new_lines) = parse_diff_range_oracle(new_range);
            current = Some(OracleHunkState {
                old_start,
                old_lines,
                new_start,
                new_lines,
                header: (*line).to_string(),
                lines: Vec::new(),
                old_cursor: if old_lines == 0 { 0 } else { old_start },
                new_cursor: if new_lines == 0 { 0 } else { new_start },
                old_seen: 0,
                new_seen: 0,
            });
            continue;
        }
        let Some(state) = current.as_mut() else {
            continue;
        };
        match line.as_bytes().first() {
            Some(b' ') => {
                state.lines.push(json!({
                    "kind": "context",
                    "old_line": state.old_cursor,
                    "new_line": state.new_cursor,
                    "text": &line[1..],
                }));
                state.old_cursor += 1;
                state.new_cursor += 1;
                state.old_seen += 1;
                state.new_seen += 1;
            }
            Some(b'-') => {
                state.lines.push(json!({
                    "kind": "deletion",
                    "old_line": state.old_cursor,
                    "new_line": Value::Null,
                    "text": &line[1..],
                }));
                state.old_cursor += 1;
                state.old_seen += 1;
            }
            Some(b'+') => {
                state.lines.push(json!({
                    "kind": "addition",
                    "old_line": Value::Null,
                    "new_line": state.new_cursor,
                    "text": &line[1..],
                }));
                state.new_cursor += 1;
                state.new_seen += 1;
            }
            Some(b'\\') => {
                state.lines.push(json!({
                    "kind": "no_newline",
                    "old_line": Value::Null,
                    "new_line": Value::Null,
                    "text": &line[2..],
                }));
            }
            _ => {}
        }
    }
    if let Some(state) = current.take() {
        hunks.push(state.finish());
    }
    let line_count: u64 = hunks
        .iter()
        .map(|hunk| hunk["lines"].as_array().unwrap().len() as u64)
        .sum();
    (
        json!({
            "hunks": hunks,
            "line_count": line_count,
            "output_bytes": stdout.len() as u64,
        }),
        stdout,
    )
}

fn assert_diff_response_shape(response: &Value, old_pin: &str, new_pin: &str, path: &str) {
    let object = response.as_object().expect("diff response object");
    let mut keys = object.keys().map(String::as_str).collect::<Vec<_>>();
    keys.sort();
    let mut expected = vec![
        "old_snapshot_id",
        "new_snapshot_id",
        "path",
        "old_commit",
        "new_commit",
        "old_blob",
        "new_blob",
        "same_blob",
        "context_lines",
        "max_output_bytes",
        "max_lines",
        "timeout_ms",
        "hunks",
        "output_bytes",
        "line_count",
        "complete",
        "truncated",
        "shallow",
        "diff_note",
        "incomplete_reasons",
    ];
    expected.sort();
    assert_eq!(
        keys, expected,
        "unexpected diff response fields: {response}"
    );
    assert_eq!(response["old_snapshot_id"], old_pin);
    assert_eq!(response["new_snapshot_id"], new_pin);
    assert_eq!(response["path"], path);
    assert_eq!(response["context_lines"], 3);
    assert_eq!(response["max_output_bytes"], 262_144);
    assert_eq!(response["max_lines"], 2_000);
    assert_eq!(response["timeout_ms"], 5_000);
    for key in ["old_commit", "new_commit", "old_blob", "new_blob"] {
        assert!(
            response[key]
                .as_str()
                .is_some_and(|value| !value.is_empty()),
            "{key}: {response}"
        );
    }
    assert!(response["same_blob"].is_boolean());
    assert!(response["output_bytes"].is_u64());
    assert!(response["line_count"].is_u64());
    assert!(response["complete"].is_boolean());
    assert!(response["truncated"].is_boolean());
    assert!(response["shallow"].is_boolean());
    assert!(response["diff_note"].is_string());
    let reasons = response["incomplete_reasons"].as_array().unwrap();
    assert!(reasons.iter().all(Value::is_string));
    for hunk in response["hunks"].as_array().unwrap() {
        for key in ["old_start", "old_lines", "new_start", "new_lines"] {
            assert!(hunk[key].is_u64(), "hunk {key}: {hunk}");
        }
        assert!(hunk["header"].is_string());
        for line in hunk["lines"].as_array().unwrap() {
            assert!(matches!(
                line["kind"].as_str(),
                Some("context" | "deletion" | "addition" | "no_newline")
            ));
            for key in ["old_line", "new_line"] {
                assert!(
                    line[key].is_null() || line[key].as_u64().is_some_and(|value| value >= 1),
                    "line {key}: {line}"
                );
            }
            assert!(line["text"].is_string());
        }
    }
}

fn assert_matches_oracle(
    response: &Value,
    repo: &Path,
    old_commit: &str,
    new_commit: &str,
    path: &str,
    old_missing_lf: bool,
    new_missing_lf: bool,
) {
    assert_eq!(response["old_commit"], old_commit);
    assert_eq!(response["new_commit"], new_commit);
    let old_blob = git(repo, &["rev-parse", &format!("{old_commit}:{path}")]);
    let new_blob = git(repo, &["rev-parse", &format!("{new_commit}:{path}")]);
    assert_eq!(response["old_blob"], old_blob);
    assert_eq!(response["new_blob"], new_blob);
    let (oracle, _raw) = git_diff_oracle(
        repo,
        old_commit,
        new_commit,
        path,
        old_missing_lf,
        new_missing_lf,
    );
    assert_eq!(
        response["hunks"], oracle["hunks"],
        "hunks vs Git oracle for {path:?}"
    );
    assert_eq!(response["line_count"], oracle["line_count"]);
    assert_eq!(response["output_bytes"], oracle["output_bytes"]);
    assert_eq!(response["same_blob"], old_blob == new_blob);
    assert_eq!(response["complete"], true);
    assert_eq!(response["truncated"], false);
    assert_eq!(response["shallow"], false);
    assert_eq!(response["incomplete_reasons"], json!([]));
}

fn diff_args(old_pin: &str, new_pin: &str, path: &str) -> Value {
    json!({
        "old_snapshot_id": old_pin,
        "new_snapshot_id": new_pin,
        "path": path,
    })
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

fn assert_mcp_text_matches_structured(result: &Value) {
    let content = result["content"].as_array().unwrap();
    assert_eq!(content.len(), 1, "{result}");
    assert_eq!(content[0]["type"], "text");
    let text_json: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text_json, result["structuredContent"]);
}

fn diff_mcp_error_zero(
    client: &mut McpClient,
    proxy: &DiffRecordingProxy,
    args: Value,
    label: &str,
) {
    let result = client.call_tool("openxref_file_diff", args);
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
    assert!(outer["structuredContent"].get("response").is_none());
}

#[allow(clippy::too_many_arguments)]
fn diff_mcp_one_request_error(
    client: &mut McpClient,
    proxy: &DiffRecordingProxy,
    port: Option<u16>,
    old_pin: &str,
    new_pin: &str,
    path: &str,
    expected_status: u16,
    expected_code: &str,
    label: &str,
) -> Value {
    let result = client.call_tool("openxref_file_diff", diff_args(old_pin, new_pin, path));
    let requests = proxy.take_requests();
    assert_eq!(requests.len(), 1, "{label}: {requests:?}");
    let (method, req_path, pairs) = parse_captured_get(&requests[0]);
    assert_eq!(method, "GET", "{label}");
    assert_eq!(req_path, "/api/v1/file/diff", "{label}");
    assert_eq!(pairs.len(), 3, "{label}: {pairs:?}");
    assert_eq!(pairs[0].0, "old_snapshot_id");
    assert_eq!(pairs[1].0, "new_snapshot_id");
    assert_eq!(pairs[2].0, "path");
    assert_eq!(pairs[0].1, old_pin, "{label}");
    assert_eq!(pairs[1].1, new_pin, "{label}");
    assert_eq!(pairs[2].1, path, "{label}");
    let raw_target = requests[0].split_whitespace().nth(1).unwrap();
    assert_eq!(raw_target, diff_uri(old_pin, new_pin, path), "{label}");
    let outer = &result["result"];
    assert_eq!(outer["isError"], true, "{label}: {outer}");
    assert_mcp_text_matches_structured(outer);
    assert!(outer["structuredContent"].get("response").is_none());
    assert_eq!(
        outer["structuredContent"]["code"], expected_code,
        "{label}: {outer}"
    );
    assert_eq!(
        outer["_meta"]["http_status"], expected_status,
        "{label}: {outer}"
    );
    if expected_status == 409 && expected_code == "snapshot_mismatch" {
        assert!(outer["_meta"]["hint"].as_str().unwrap().contains("re-pin"));
    }
    if let Some(port) = port {
        let (status, direct) = http_get(port, &diff_uri(old_pin, new_pin, path)).unwrap();
        assert_eq!(status, expected_status, "{label}: {direct}");
        assert_eq!(
            outer["structuredContent"], direct,
            "{label}: backend error envelope must be authoritative"
        );
    }
    outer["structuredContent"].clone()
}

fn diff_mcp_success(
    client: &mut McpClient,
    proxy: &DiffRecordingProxy,
    port: Option<u16>,
    old_pin: &str,
    new_pin: &str,
    path: &str,
    label: &str,
) -> Value {
    let result = client.call_tool("openxref_file_diff", diff_args(old_pin, new_pin, path));
    let requests = proxy.take_requests();
    assert_eq!(requests.len(), 1, "{label}: {requests:?}");
    let (method, req_path, pairs) = parse_captured_get(&requests[0]);
    assert_eq!(method, "GET", "{label}");
    assert_eq!(req_path, "/api/v1/file/diff", "{label}");
    assert_eq!(pairs.len(), 3, "{label}: {pairs:?}");
    assert_eq!(pairs[0].0, "old_snapshot_id");
    assert_eq!(pairs[1].0, "new_snapshot_id");
    assert_eq!(pairs[2].0, "path");
    assert_eq!(pairs[0].1, old_pin, "{label}");
    assert_eq!(pairs[1].1, new_pin, "{label}");
    assert_eq!(pairs[2].1, path, "{label}");
    let raw_target = requests[0].split_whitespace().nth(1).unwrap();
    assert_eq!(raw_target, diff_uri(old_pin, new_pin, path), "{label}");
    assert!(!raw_target.contains('+'), "{label}: {raw_target}");
    assert!(!raw_target.contains(' '), "{label}: {raw_target}");
    let outer = &result["result"];
    assert_eq!(outer["isError"], false, "{label}: {outer}");
    assert_mcp_text_matches_structured(outer);
    let structured = &outer["structuredContent"];
    assert_eq!(structured["old_snapshot_id"], old_pin, "{label}");
    assert_eq!(structured["new_snapshot_id"], new_pin, "{label}");
    assert_eq!(
        structured["requested"],
        json!({
            "old_snapshot_id": old_pin,
            "new_snapshot_id": new_pin,
            "path": path,
        }),
        "{label}"
    );
    assert_eq!(
        structured["provenance"],
        json!({
            "endpoint": "/api/v1/file/diff",
            "old_snapshot_id": old_pin,
            "new_snapshot_id": new_pin,
        }),
        "{label}"
    );
    let response = structured["response"].clone();
    assert_diff_response_shape(&response, old_pin, new_pin, path);
    if let Some(port) = port {
        let (status, direct) = http_get(port, &diff_uri(old_pin, new_pin, path)).unwrap();
        assert_eq!(status, 200, "{label}: {direct}");
        assert_eq!(response, direct, "{label}");
    }
    response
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
                "clientInfo": {"name": "mcp-file-diff-test", "version": "1.0"}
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

struct DiffRecordingProxy {
    port: u16,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl DiffRecordingProxy {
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
                        client.set_read_timeout(Some(Duration::from_secs(60))).ok();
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
                            .set_read_timeout(Some(Duration::from_secs(60)))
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

impl Drop for DiffRecordingProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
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

fn build_diff_main_fixture() -> (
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
    write(&repo, DIFF_PATH, &diff_content_a());
    write(&repo, DIFF_NFC_PATH, "nfc diff v1\n");
    write(&repo, DIFF_NFD_PATH, "nfd diff v1\n");
    write_bytes(&repo, DIFF_NO_LF_PATH, b"one\nold");
    write(&repo, DIFF_SAME_PATH, "same in both\nsecond\n");
    write_bytes(&repo, DIFF_BINARY_PATH, b"raw\0old\n");
    write(&repo, DIFF_DELETED_PATH, "deleted in B\n");
    write(&repo, DIFF_RENAME_OLD, "rename in B\n");
    let commit_a = commit_all(&repo, "A: diff fixture");
    let gen_a = build_generation(&repo, &index);
    write(&repo, DIFF_PATH, &diff_content_b());
    write(&repo, DIFF_NFC_PATH, "nfc diff v2 B\n");
    write(&repo, DIFF_NFD_PATH, "nfd diff v2 B\n");
    write_bytes(&repo, DIFF_NO_LF_PATH, b"one\nnew");
    write_bytes(&repo, DIFF_BINARY_PATH, b"raw\0new\n");
    write(&repo, DIFF_ADDED_PATH, "added in B\n");
    fs::remove_file(repo.join(DIFF_DELETED_PATH)).unwrap();
    git(&repo, &["mv", DIFF_RENAME_OLD, DIFF_RENAME_NEW]);
    write(&repo, DIFF_RENAME_NEW, "rename in B moved\n");
    let commit_b = commit_all(&repo, "B: modify diff fixture");
    let gen_b = build_generation(&repo, &index);
    assert_ne!(gen_a, gen_b);
    (tmp, repo, index, gen_a, commit_a, gen_b, commit_b)
}

#[test]
fn mcp_stdio_file_diff_real_git_ab_c_tcp_oracle_boundaries_and_trace() {
    let (_tmp, repo, index, gen_a, commit_a, gen_b, commit_b) = build_diff_main_fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    // Start with explicit serving snapshot B and fixed old snapshot A while
    // CURRENT is still B; later C/CURRENT advancement must not drift the pair.
    let _serve = start_server(
        binary,
        &index,
        &repo,
        port,
        &["--snapshot", &gen_b, "--file-diff-old-snapshot", &gen_a],
    );
    let proxy = DiffRecordingProxy::start(port);
    let mut client = McpClient::start(binary, &proxy.url());
    let init = client.init();
    let instructions = init["result"]["instructions"].as_str().unwrap();
    for needle in [
        "openxref_file_diff",
        "old_snapshot_id",
        "new_snapshot_id",
        "file_diff_unavailable",
        "never an implicit snapshot_id",
    ] {
        assert!(
            instructions.contains(needle),
            "missing {needle}: {instructions}"
        );
    }
    let listed = client.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 16);
    let tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_file_diff")
        .expect("openxref_file_diff tool");
    assert_eq!(
        tool["inputSchema"]["required"],
        json!(["old_snapshot_id", "new_snapshot_id", "path"])
    );
    assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    let props = tool["inputSchema"]["properties"].as_object().unwrap();
    assert_eq!(props.len(), 3);
    assert_eq!(props["old_snapshot_id"]["type"], "string");
    assert_eq!(props["old_snapshot_id"]["minLength"], 1);
    assert_eq!(props["new_snapshot_id"]["type"], "string");
    assert_eq!(props["new_snapshot_id"]["minLength"], 1);
    assert_eq!(props["path"]["type"], "string");
    assert_eq!(props["path"]["minLength"], 1);
    assert_eq!(props["path"]["maxLength"], 4096);
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    assert_eq!(tool["annotations"]["destructiveHint"], false);
    assert_eq!(tool["annotations"]["idempotentHint"], true);
    assert_eq!(tool["annotations"]["openWorldHint"], false);
    let desc = tool["description"].as_str().unwrap();
    for needle in [
        "GET /api/v1/file/diff",
        "context_lines=3",
        "max_output_bytes=262144",
        "max_lines=2000",
        "timeout_ms=5000",
        "zero backend request",
        "409 snapshot_mismatch",
        "file_diff_unavailable",
        "never become same_blob",
        "No capability preflight",
    ] {
        assert!(desc.contains(needle), "missing {needle}: {desc}");
    }

    // 1) Real A->B full-field parity with direct HTTP and independent Git diff.
    let main = diff_mcp_success(
        &mut client,
        &proxy,
        Some(port),
        &gen_a,
        &gen_b,
        DIFF_PATH,
        "A->B main literal path",
    );
    assert_matches_oracle(&main, &repo, &commit_a, &commit_b, DIFF_PATH, false, false);
    assert!(main["hunks"].as_array().unwrap().len() >= 2);
    assert_eq!(main["same_blob"], false);
    assert_eq!(main["complete"], true);
    assert_eq!(main["truncated"], false);
    assert_eq!(main["incomplete_reasons"], json!([]));
    assert_eq!(main["old_commit"], commit_a);
    assert_eq!(main["new_commit"], commit_b);
    let hunk_lines: Vec<&Value> = main["hunks"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|hunk| hunk["lines"].as_array().unwrap())
        .collect();
    assert!(hunk_lines.iter().any(|line| line["kind"] == "context"));
    assert!(hunk_lines.iter().any(|line| line["kind"] == "deletion"));
    assert!(hunk_lines.iter().any(|line| line["kind"] == "addition"));

    // Same blob is explicit no-text-diff from the backend.
    let same = diff_mcp_success(
        &mut client,
        &proxy,
        None,
        &gen_a,
        &gen_b,
        DIFF_SAME_PATH,
        "same blob",
    );
    assert_matches_oracle(
        &same,
        &repo,
        &commit_a,
        &commit_b,
        DIFF_SAME_PATH,
        false,
        false,
    );
    assert_eq!(same["same_blob"], true);
    assert_eq!(same["hunks"], json!([]));
    assert_eq!(same["output_bytes"], 0);
    assert_eq!(same["line_count"], 0);
    assert_eq!(same["complete"], true);

    // No trailing newline markers preserved verbatim.
    let no_lf = diff_mcp_success(
        &mut client,
        &proxy,
        None,
        &gen_a,
        &gen_b,
        DIFF_NO_LF_PATH,
        "no newline markers",
    );
    assert_matches_oracle(
        &no_lf,
        &repo,
        &commit_a,
        &commit_b,
        DIFF_NO_LF_PATH,
        true,
        true,
    );
    let no_lf_markers = no_lf["hunks"][0]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|line| line["kind"] == "no_newline")
        .count();
    assert_eq!(no_lf_markers, 2);
    assert!(no_lf["hunks"][0]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|line| line["kind"] == "no_newline")
        .all(|line| line["text"] == "No newline at end of file"
            && line["old_line"].is_null()
            && line["new_line"].is_null()));

    // NFC/NFD literal paths, Chinese/space/+/% and colon literal path.
    let nfc = diff_mcp_success(
        &mut client,
        &proxy,
        None,
        &gen_a,
        &gen_b,
        DIFF_NFC_PATH,
        "NFC literal",
    );
    assert_matches_oracle(
        &nfc,
        &repo,
        &commit_a,
        &commit_b,
        DIFF_NFC_PATH,
        false,
        false,
    );
    let nfd = diff_mcp_success(
        &mut client,
        &proxy,
        None,
        &gen_a,
        &gen_b,
        DIFF_NFD_PATH,
        "NFD literal",
    );
    assert_matches_oracle(
        &nfd,
        &repo,
        &commit_a,
        &commit_b,
        DIFF_NFD_PATH,
        false,
        false,
    );
    assert_ne!(DIFF_NFC_PATH, DIFF_NFD_PATH);
    // Colon is an ordinary literal path character for diff (unlike file_find):
    // it is locally valid and forwarded once with %3A encoding. On Windows a
    // colon filename cannot be tracked in the fixture, so the typed backend
    // unsupported-change error is asserted via direct HTTP parity.
    let colon = diff_mcp_one_request_error(
        &mut client,
        &proxy,
        None,
        &gen_a,
        &gen_b,
        DIFF_COLON_PATH,
        409,
        "file_diff_unsupported_change",
        "colon literal forwarded once",
    );
    assert!(colon["error"].as_str().unwrap().contains(DIFF_COLON_PATH));
    assert!(diff_uri(&gen_a, &gen_b, DIFF_COLON_PATH).contains("%3A"));

    // 2) Unsupported change / non-text typed errors pass through verbatim.
    for path in [DIFF_ADDED_PATH, DIFF_DELETED_PATH, DIFF_RENAME_OLD] {
        let error = diff_mcp_one_request_error(
            &mut client,
            &proxy,
            None,
            &gen_a,
            &gen_b,
            path,
            409,
            "file_diff_unsupported_change",
            "unsupported change",
        );
        assert!(error["error"].as_str().unwrap().contains(path));
    }
    let binary_error = diff_mcp_one_request_error(
        &mut client,
        &proxy,
        None,
        &gen_a,
        &gen_b,
        DIFF_BINARY_PATH,
        409,
        "file_diff_non_text_blob",
        "binary blob",
    );
    assert!(binary_error["error"].as_str().unwrap().contains("NUL"));

    // 3) Local hard boundaries: zero backend request including wrong pair.
    let path_4096_ascii = format!("{}c", "a".repeat(4095));
    let path_4096_utf8 = "\u{00e9}".repeat(2048);
    let path_4097_ascii = "a".repeat(4097);
    let path_4097_utf8 = format!("{}x", "\u{00e9}".repeat(2048));
    assert_eq!(path_4096_ascii.len(), 4096);
    assert_eq!(path_4096_utf8.len(), 4096);
    assert_eq!(path_4097_ascii.len(), 4097);
    assert_eq!(path_4097_utf8.len(), 4097);
    let base = |path: &str, extra: Option<(&str, Value)>| {
        let mut value = diff_args(&gen_a, &gen_b, path);
        if let Some((key, extra_value)) = extra {
            value[key] = extra_value;
        }
        value
    };
    let invalid_cases: Vec<(&str, Value)> = vec![
        ("missing pins", json!({"path": DIFF_PATH})),
        (
            "missing old pin",
            json!({"new_snapshot_id": gen_b, "path": DIFF_PATH}),
        ),
        (
            "missing new pin",
            json!({"old_snapshot_id": gen_a, "path": DIFF_PATH}),
        ),
        (
            "missing path",
            json!({"old_snapshot_id": gen_a, "new_snapshot_id": gen_b}),
        ),
        ("empty old", diff_args("", &gen_b, DIFF_PATH)),
        ("empty new", diff_args(&gen_a, "", DIFF_PATH)),
        ("blank old space", diff_args("   ", &gen_b, DIFF_PATH)),
        ("blank old tab", diff_args("\t", &gen_b, DIFF_PATH)),
        ("blank old nbsp", diff_args("\u{00a0}", &gen_b, DIFF_PATH)),
        ("blank new space", diff_args(&gen_a, " \t ", DIFF_PATH)),
        (
            "blank new nbsp",
            diff_args(&gen_a, "\u{00a0}\u{00a0}", DIFF_PATH),
        ),
        (
            "null old",
            json!({"old_snapshot_id": null, "new_snapshot_id": gen_b, "path": DIFF_PATH}),
        ),
        (
            "number old",
            json!({"old_snapshot_id": 12, "new_snapshot_id": gen_b, "path": DIFF_PATH}),
        ),
        (
            "bool new",
            json!({"old_snapshot_id": gen_a, "new_snapshot_id": true, "path": DIFF_PATH}),
        ),
        (
            "array old",
            json!({"old_snapshot_id": [], "new_snapshot_id": gen_b, "path": DIFF_PATH}),
        ),
        (
            "object new",
            json!({"old_snapshot_id": gen_a, "new_snapshot_id": {}, "path": DIFF_PATH}),
        ),
        (
            "null path",
            json!({"old_snapshot_id": gen_a, "new_snapshot_id": gen_b, "path": null}),
        ),
        (
            "number path",
            json!({"old_snapshot_id": gen_a, "new_snapshot_id": gen_b, "path": 7}),
        ),
        ("empty path", base("", None)),
        ("NUL path", base("src/a\u{0000}b.c", None)),
        ("tab path", base("src/a\tb.c", None)),
        ("newline path", base("src/a\nb.c", None)),
        ("backslash path", base("src\\a.c", None)),
        ("absolute path", base("/abs/a.c", None)),
        ("dotdot path", base("src/../a.c", None)),
        ("dot path", base("src/./a.c", None)),
        ("double slash path", base("src//a.c", None)),
        ("trailing slash path", base("src/a/", None)),
        ("4097 ascii path", base(&path_4097_ascii, None)),
        ("4097 utf8 path", base(&path_4097_utf8, None)),
        (
            "single snapshot_id",
            base(DIFF_PATH, Some(("snapshot_id", json!(gen_b)))),
        ),
        (
            "unknown repo",
            base(DIFF_PATH, Some(("repo", json!("other")))),
        ),
        (
            "unknown root",
            base(DIFF_PATH, Some(("root", json!("/tmp")))),
        ),
        (
            "unknown commit",
            base(DIFF_PATH, Some(("commit", json!("HEAD")))),
        ),
        (
            "unknown revision",
            base(DIFF_PATH, Some(("revision", json!("main")))),
        ),
        (
            "unknown context_lines",
            base(DIFF_PATH, Some(("context_lines", json!(9)))),
        ),
        (
            "unknown max_output_bytes",
            base(DIFF_PATH, Some(("max_output_bytes", json!(1)))),
        ),
        (
            "unknown max_lines",
            base(DIFF_PATH, Some(("max_lines", json!(1)))),
        ),
        (
            "unknown timeout_ms",
            base(DIFF_PATH, Some(("timeout_ms", json!(1)))),
        ),
        (
            "unknown timeout",
            base(DIFF_PATH, Some(("timeout", json!(1)))),
        ),
        (
            "unknown budget",
            base(DIFF_PATH, Some(("budget", json!(1)))),
        ),
        (
            "unknown cursor",
            base(DIFF_PATH, Some(("cursor", json!("c")))),
        ),
        (
            "unknown offset",
            base(DIFF_PATH, Some(("offset", json!(1)))),
        ),
        (
            "unknown page_token",
            base(DIFF_PATH, Some(("page_token", json!("p")))),
        ),
        (
            "wrong pair + bad path",
            diff_args("wrong-old", "wrong-new", "../escape.c"),
        ),
        (
            "wrong pair + 4097 path",
            diff_args("wrong-old", "wrong-new", &path_4097_ascii),
        ),
        ("wrong pair + unknown budget", {
            let mut value = diff_args("wrong-old", "wrong-new", DIFF_PATH);
            value["budget"] = json!(1);
            value
        }),
        ("wrong old + unknown field", {
            let mut value = diff_args("wrong-old", &gen_b, DIFF_PATH);
            value["context_lines"] = json!(5);
            value
        }),
    ];
    for (label, args) in invalid_cases {
        diff_mcp_error_zero(&mut client, &proxy, args, label);
    }

    // 4096-byte ASCII/UTF-8 paths are locally valid and forward once; backend
    // reports the typed unsupported-change error (missing at both snapshots).
    for path in [path_4096_ascii.as_str(), path_4096_utf8.as_str()] {
        diff_mcp_one_request_error(
            &mut client,
            &proxy,
            None,
            &gen_a,
            &gen_b,
            path,
            409,
            "file_diff_unsupported_change",
            "4096-byte path",
        );
    }

    // 4) Advance C (move CURRENT) and dirty the live worktree while server runs:
    // loaded pair A/B and response stay identical.
    write(&repo, DIFF_PATH, "C FUTURE MUST NOT LEAK\n");
    write(&repo, "src/c_only_diff.c", "only in C\n");
    let commit_c = commit_all(&repo, "C: future unpinned diff fixture");
    let gen_c = build_generation(&repo, &index);
    assert_ne!(gen_b, gen_c);
    assert_eq!(
        fs::read_to_string(index.join("CURRENT")).unwrap().trim(),
        gen_c
    );
    write(&repo, DIFF_PATH, "DIRTY LIVE WORKTREE MUST NOT LEAK\n");
    write(&repo, "untracked_diff_dirty.txt", "dirty\n");
    let head_before = git(&repo, &["rev-parse", "HEAD"]);
    let status_before = git(&repo, &["status", "--porcelain"]);
    let git_before = tree_snapshot(&repo.join(".git"));
    let repo_before = tree_snapshot(&repo);

    let after_c = diff_mcp_success(
        &mut client,
        &proxy,
        None,
        &gen_a,
        &gen_b,
        DIFF_PATH,
        "after C/dirty",
    );
    assert_eq!(after_c, main);
    assert!(!serde_json::to_string(&after_c)
        .unwrap()
        .contains("C FUTURE"));
    assert!(!serde_json::to_string(&after_c)
        .unwrap()
        .contains("DIRTY LIVE"));
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), commit_c);

    // 5) Same/swapped/unknown/padded (space/tab/NBSP either end) pins with both
    // existing and missing valid paths: typed 409 snapshot_mismatch, hint, one
    // GET, byte-literal error envelope parity.
    let padded_old = [
        format!(" {gen_a}"),
        format!("{gen_a} "),
        format!(" {gen_a} "),
        format!("\t{gen_a}\t"),
        format!("\u{00a0}{gen_a}\u{00a0}"),
    ];
    let padded_new = [
        format!(" {gen_b}"),
        format!("{gen_b} "),
        format!(" {gen_b} "),
        format!("\t{gen_b}\t"),
        format!("\u{00a0}{gen_b}\u{00a0}"),
    ];
    let mut bad_pairs: Vec<(String, String, &str, &str)> = vec![
        (gen_b.clone(), gen_a.clone(), "swapped", "swapped"),
        (gen_a.clone(), gen_a.clone(), "same old", "fixed diff pair"),
        (gen_b.clone(), gen_b.clone(), "same new", "fixed diff pair"),
        (
            "gen-unknown".to_string(),
            gen_b.clone(),
            "unknown old",
            "fixed diff pair",
        ),
        (
            gen_a.clone(),
            "gen-unknown".to_string(),
            "unknown new",
            "fixed diff pair",
        ),
        (
            gen_a.clone(),
            gen_c.clone(),
            "future C new",
            "fixed diff pair",
        ),
        (
            gen_c.clone(),
            gen_b.clone(),
            "future C old",
            "fixed diff pair",
        ),
    ];
    for old in &padded_old {
        bad_pairs.push((old.clone(), gen_b.clone(), "padded old", "fixed diff pair"));
    }
    for new in &padded_new {
        bad_pairs.push((gen_a.clone(), new.clone(), "padded new", "fixed diff pair"));
    }
    bad_pairs.push((
        format!(" {gen_b} "),
        gen_a.clone(),
        "padded swapped",
        "fixed diff pair",
    ));
    bad_pairs.push((
        gen_b.clone(),
        format!("\u{00a0}{gen_a}\u{00a0}"),
        "padded swapped NBSP",
        "fixed diff pair",
    ));
    for (old_pin, new_pin, label, needle) in &bad_pairs {
        for path in [DIFF_PATH, DIFF_MISSING_PATH] {
            let error = diff_mcp_one_request_error(
                &mut client,
                &proxy,
                Some(port),
                old_pin,
                new_pin,
                path,
                409,
                "snapshot_mismatch",
                label,
            );
            assert!(
                error["error"].as_str().unwrap().contains(needle),
                "{label}: {error}"
            );
            assert_eq!(error["retryable"], false);
        }
    }

    // Recovery after all errors, and read-only guarantee on repo/.git/HEAD/worktree.
    let recovered = diff_mcp_success(
        &mut client,
        &proxy,
        None,
        &gen_a,
        &gen_b,
        DIFF_PATH,
        "recovery",
    );
    assert_eq!(recovered, main);
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head_before);
    assert_eq!(git(&repo, &["status", "--porcelain"]), status_before);
    assert_eq!(
        fs::read_to_string(repo.join(DIFF_PATH)).unwrap(),
        "DIRTY LIVE WORKTREE MUST NOT LEAK\n"
    );
    assert_eq!(tree_snapshot(&repo.join(".git")), git_before);
    assert_eq!(tree_snapshot(&repo), repo_before);
    assert!(!repo.join(".git").join("index.lock").exists());

    // 6) Disabled diff route -> typed 409 file_diff_unavailable, never empty diff.
    let disabled_port = free_port();
    let _disabled = start_server(
        binary,
        &index,
        &repo,
        disabled_port,
        &["--snapshot", &gen_b],
    );
    let disabled_proxy = DiffRecordingProxy::start(disabled_port);
    let mut disabled_client = McpClient::start(binary, &disabled_proxy.url());
    let _ = disabled_client.init();
    let disabled_error = diff_mcp_one_request_error(
        &mut disabled_client,
        &disabled_proxy,
        Some(disabled_port),
        &gen_a,
        &gen_b,
        DIFF_PATH,
        409,
        "file_diff_unavailable",
        "disabled diff route",
    );
    assert!(disabled_error.get("hunks").is_none());
    assert!(disabled_error.get("complete").is_none());
    let _ = disabled_client.finish();
    let _ = client.finish();
    let _ = proxy.take_requests();
}

#[test]
fn mcp_stdio_file_diff_configured_same_pin_pair_passes_through_same_blob_200() {
    let (_tmp, repo, index, gen_a, _commit_a, gen_b, commit_b) = build_diff_main_fixture();
    assert_ne!(gen_a, gen_b);
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    // Operator explicitly configures the same retained generation for both ends.
    // This is a real configured B/B pair, not an A/B pair with an equal-pin request.
    let _serve = start_server(
        binary,
        &index,
        &repo,
        port,
        &["--snapshot", &gen_b, "--file-diff-old-snapshot", &gen_b],
    );
    let (status, caps) = http_get(port, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["file_diff"], true);
    assert_eq!(
        caps["file_diff_pair"],
        json!({ "old_snapshot_id": gen_b, "new_snapshot_id": gen_b })
    );
    let proxy = DiffRecordingProxy::start(port);
    let mut client = McpClient::start(binary, &proxy.url());
    let _ = client.init();
    let same = diff_mcp_success(
        &mut client,
        &proxy,
        Some(port),
        &gen_b,
        &gen_b,
        DIFF_PATH,
        "configured B/B same-pin pair",
    );
    assert_eq!(same.as_object().unwrap().len(), 20, "{same}");
    assert_eq!(same["old_snapshot_id"], gen_b);
    assert_eq!(same["new_snapshot_id"], gen_b);
    assert_eq!(same["old_commit"], commit_b);
    assert_eq!(same["new_commit"], commit_b);
    let blob_b = git(&repo, &["rev-parse", &format!("{commit_b}:{DIFF_PATH}")]);
    assert_eq!(same["old_blob"], blob_b);
    assert_eq!(same["new_blob"], blob_b);
    assert_eq!(same["same_blob"], true);
    assert_eq!(same["path"], DIFF_PATH);
    assert_eq!(same["hunks"], json!([]));
    assert_eq!(same["output_bytes"], 0);
    assert_eq!(same["line_count"], 0);
    assert_eq!(same["complete"], true);
    assert_eq!(same["truncated"], false);
    assert_eq!(same["shallow"], false);
    assert_eq!(same["incomplete_reasons"], json!([]));
    let _ = client.finish();
    let _ = proxy.take_requests();
}

fn start_mcp_for_server(binary: &str, port: u16) -> (DiffRecordingProxy, McpClient) {
    let proxy = DiffRecordingProxy::start(port);
    let mut client = McpClient::start(binary, &proxy.url());
    let _ = client.init();
    (proxy, client)
}

#[test]
fn mcp_stdio_file_diff_real_partial_missing_input_and_provenance_errors() {
    let binary = env!("CARGO_BIN_EXE_xref");

    // 1) Real fixed-budget partials: no complete hunk is never same_blob/complete.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("partial-repo");
        let index = tmp.path().join("partial-index");
        init_repo(&repo);
        let mut huge_a = String::new();
        let mut huge_b = String::new();
        for line in 0..1100 {
            huge_a.push_str(&format!("old huge line {line}\n"));
            huge_b.push_str(&format!("new huge line {line}\n"));
        }
        write(&repo, "src/huge_hunk.txt", &huge_a);
        let long_a = "o".repeat(700);
        let long_b = "n".repeat(700);
        let mut byte_a = String::new();
        let mut byte_b = String::new();
        for line in 0..500 {
            byte_a.push_str(&format!("{long_a}{line:03}\n"));
            byte_b.push_str(&format!("{long_b}{line:03}\n"));
        }
        write(&repo, "src/byte_cap.txt", &byte_a);
        let _commit_a = commit_all(&repo, "partial A");
        let gen_a = build_generation(&repo, &index);
        write(&repo, "src/huge_hunk.txt", &huge_b);
        write(&repo, "src/byte_cap.txt", &byte_b);
        let _commit_b = commit_all(&repo, "partial B");
        let gen_b = build_generation(&repo, &index);
        let port = free_port();
        let _serve = start_server(
            binary,
            &index,
            &repo,
            port,
            &["--snapshot", &gen_b, "--file-diff-old-snapshot", &gen_a],
        );
        let (proxy, mut client) = start_mcp_for_server(binary, port);

        // Line cap: single 2200-line hunk exceeds fixed max_lines=2000, so the
        // whole hunk is discarded (no complete hunk) and result stays partial.
        let line_partial = diff_mcp_success(
            &mut client,
            &proxy,
            Some(port),
            &gen_a,
            &gen_b,
            "src/huge_hunk.txt",
            "real line-cap partial no complete hunk",
        );
        assert_eq!(line_partial["same_blob"], false);
        assert_eq!(line_partial["complete"], false);
        assert_eq!(line_partial["truncated"], true);
        assert_eq!(line_partial["shallow"], false);
        assert_eq!(line_partial["hunks"], json!([]));
        assert_eq!(line_partial["line_count"], 0);
        assert_eq!(
            line_partial["incomplete_reasons"],
            json!(["line_limit_reached"])
        );

        // Output byte cap: ~700 KiB raw diff exceeds fixed 256 KiB cap and the
        // truncated sole hunk is discarded, never flattened to same_blob.
        let byte_partial = diff_mcp_success(
            &mut client,
            &proxy,
            None,
            &gen_a,
            &gen_b,
            "src/byte_cap.txt",
            "real output-cap partial no complete hunk",
        );
        assert_eq!(byte_partial["same_blob"], false);
        assert_eq!(byte_partial["complete"], false);
        assert_eq!(byte_partial["truncated"], true);
        assert_eq!(byte_partial["shallow"], false);
        assert_eq!(byte_partial["hunks"], json!([]));
        assert_eq!(byte_partial["line_count"], 0);
        assert_eq!(
            byte_partial["incomplete_reasons"],
            json!(["output_byte_limit_reached"])
        );
        assert!(byte_partial["output_bytes"].as_u64().unwrap() <= 262_144);
        let _ = client.finish();
    }

    // 2) Real input blob > 4 MiB -> typed file_diff_input_too_large.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("bigblob-repo");
        let index = tmp.path().join("bigblob-index");
        init_repo(&repo);
        let size = 4 * 1024 * 1024 + 32;
        // NUL-prefixed content makes xref-index skip the huge file fast while a
        // small text file keeps the snapshot indexable; Git still stores the
        // full >4 MiB blob so the diff input blob cap is exercised.
        write(&repo, "src/keep.c", "int keep(void) { return 1; }\n");
        write_bytes(&repo, "src/huge.dat", &vec![0u8; size]);
        let _commit_a = commit_all(&repo, "huge blob A");
        let gen_a = build_generation(&repo, &index);
        let mut new_bytes = vec![0u8; size];
        new_bytes[size - 1] = 1;
        write_bytes(&repo, "src/huge.dat", &new_bytes);
        let _commit_b = commit_all(&repo, "huge blob B");
        let gen_b = build_generation(&repo, &index);
        let port = free_port();
        let _serve = start_server(
            binary,
            &index,
            &repo,
            port,
            &["--snapshot", &gen_b, "--file-diff-old-snapshot", &gen_a],
        );
        let (proxy, mut client) = start_mcp_for_server(binary, port);
        let error = diff_mcp_one_request_error(
            &mut client,
            &proxy,
            None,
            &gen_a,
            &gen_b,
            "src/huge.dat",
            409,
            "file_diff_input_too_large",
            "real input too large",
        );
        assert!(error["error"].as_str().unwrap().contains("4194304"));
        let _ = client.finish();
    }

    // 3) Real shallow repository -> 200 partial with hunks retained and exact
    // shallow_repository reason, never complete.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("shallow-repo");
        let index = tmp.path().join("shallow-index");
        init_repo(&repo);
        write(&repo, "src/shallow.c", "one\ntwo\nthree\n");
        let _commit_a = commit_all(&repo, "shallow A");
        let gen_a = build_generation(&repo, &index);
        write(&repo, "src/shallow.c", "one\ntwo B\nthree\n");
        let commit_b = commit_all(&repo, "shallow B");
        fs::write(repo.join(".git").join("shallow"), format!("{commit_b}\n")).unwrap();
        assert_eq!(
            git(&repo, &["rev-parse", "--is-shallow-repository"]),
            "true"
        );
        let gen_b = build_generation(&repo, &index);
        let port = free_port();
        let _serve = start_server(
            binary,
            &index,
            &repo,
            port,
            &["--snapshot", &gen_b, "--file-diff-old-snapshot", &gen_a],
        );
        let (proxy, mut client) = start_mcp_for_server(binary, port);
        let shallow = diff_mcp_success(
            &mut client,
            &proxy,
            None,
            &gen_a,
            &gen_b,
            "src/shallow.c",
            "real shallow partial",
        );
        assert_eq!(shallow["shallow"], true);
        assert_eq!(shallow["complete"], false);
        assert_eq!(shallow["truncated"], false);
        assert_eq!(shallow["same_blob"], false);
        assert_eq!(shallow["incomplete_reasons"], json!(["shallow_repository"]));
        assert!(!shallow["hunks"].as_array().unwrap().is_empty());
        let _ = client.finish();
    }

    // 4) Real missing blob object -> typed history_object_missing.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("missing-repo");
        let index = tmp.path().join("missing-index");
        init_repo(&repo);
        write(&repo, "src/m.c", "one\n");
        let commit_a = commit_all(&repo, "missing A");
        let gen_a = build_generation(&repo, &index);
        write(&repo, "src/m.c", "two\n");
        let _commit_b = commit_all(&repo, "missing B");
        let gen_b = build_generation(&repo, &index);
        let blob_oid = git(&repo, &["rev-parse", &format!("{commit_a}:src/m.c")]);
        let blob_path = repo
            .join(".git")
            .join("objects")
            .join(&blob_oid[..2])
            .join(&blob_oid[2..]);
        fs::remove_file(&blob_path).unwrap();
        let port = free_port();
        let _serve = start_server(
            binary,
            &index,
            &repo,
            port,
            &["--snapshot", &gen_b, "--file-diff-old-snapshot", &gen_a],
        );
        let (proxy, mut client) = start_mcp_for_server(binary, port);
        diff_mcp_one_request_error(
            &mut client,
            &proxy,
            None,
            &gen_a,
            &gen_b,
            "src/m.c",
            409,
            "history_object_missing",
            "real missing object",
        );
        let _ = client.finish();
    }

    // 5) Real dirty serving snapshot -> snapshot_revision_unavailable.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("dirty-repo");
        let index = tmp.path().join("dirty-index");
        init_repo(&repo);
        write(&repo, "src/p.c", "one\ntwo\n");
        let _commit_clean = commit_all(&repo, "clean A");
        let gen_a = build_generation(&repo, &index);
        write(&repo, "src/p.c", "dirty worktree bytes\n");
        let gen_dirty = build_generation(&repo, &index);
        let port = free_port();
        let _serve = start_server(
            binary,
            &index,
            &repo,
            port,
            &["--snapshot", &gen_dirty, "--file-diff-old-snapshot", &gen_a],
        );
        let (proxy, mut client) = start_mcp_for_server(binary, port);
        diff_mcp_one_request_error(
            &mut client,
            &proxy,
            None,
            &gen_a,
            &gen_dirty,
            "src/p.c",
            409,
            "snapshot_revision_unavailable",
            "real dirty snapshot",
        );
        let _ = client.finish();
    }

    // 6) Real legacy manifest missing source_revision -> snapshot_revision_unavailable.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("legacy-repo");
        let index = tmp.path().join("legacy-index");
        init_repo(&repo);
        write(&repo, "src/p.c", "one\ntwo\n");
        let _commit_a = commit_all(&repo, "legacy A");
        let gen_a = build_generation(&repo, &index);
        write(&repo, "src/p.c", "one\nthree\n");
        let _commit_b = commit_all(&repo, "legacy B");
        let gen_b = build_generation(&repo, &index);
        let manifest_path = index.join("generations").join(&gen_b).join("manifest.json");
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        manifest.as_object_mut().unwrap().remove("source_revision");
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let port = free_port();
        let _serve = start_server(
            binary,
            &index,
            &repo,
            port,
            &["--snapshot", &gen_b, "--file-diff-old-snapshot", &gen_a],
        );
        let (proxy, mut client) = start_mcp_for_server(binary, port);
        diff_mcp_one_request_error(
            &mut client,
            &proxy,
            None,
            &gen_a,
            &gen_b,
            "src/p.c",
            409,
            "snapshot_revision_unavailable",
            "real legacy manifest",
        );
        let _ = client.finish();
    }

    // 7) Real non-Git directory snapshot -> snapshot_revision_unavailable.
    {
        let tmp = tempfile::tempdir().unwrap();
        let plain = tmp.path().join("plain");
        let index = tmp.path().join("plain-index");
        write(&plain, "src/p.c", "one\ntwo\n");
        let gen_a = build_generation(&plain, &index);
        write(&plain, "src/p.c", "one\nthree\n");
        let gen_b = build_generation(&plain, &index);
        let port = free_port();
        let _serve = start_server(
            binary,
            &index,
            &plain,
            port,
            &["--snapshot", &gen_b, "--file-diff-old-snapshot", &gen_a],
        );
        let (proxy, mut client) = start_mcp_for_server(binary, port);
        diff_mcp_one_request_error(
            &mut client,
            &proxy,
            None,
            &gen_a,
            &gen_b,
            "src/p.c",
            409,
            "snapshot_revision_unavailable",
            "real non-Git snapshot",
        );
        let _ = client.finish();
    }

    // 8) Real partial/promisor marker -> history_repository_unsupported.
    {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("partialclone-repo");
        let index = tmp.path().join("partialclone-index");
        init_repo(&repo);
        write(&repo, "src/p.c", "one\ntwo\n");
        let _commit_a = commit_all(&repo, "partialclone A");
        let gen_a = build_generation(&repo, &index);
        write(&repo, "src/p.c", "one\nthree\n");
        let _commit_b = commit_all(&repo, "partialclone B");
        let gen_b = build_generation(&repo, &index);
        git(&repo, &["config", "extensions.partialClone", "origin"]);
        let port = free_port();
        let _serve = start_server(
            binary,
            &index,
            &repo,
            port,
            &["--snapshot", &gen_b, "--file-diff-old-snapshot", &gen_a],
        );
        let (proxy, mut client) = start_mcp_for_server(binary, port);
        diff_mcp_one_request_error(
            &mut client,
            &proxy,
            None,
            &gen_a,
            &gen_b,
            "src/p.c",
            409,
            "history_repository_unsupported",
            "real partial clone marker",
        );
        let _ = client.finish();
    }
}

#[test]
fn mcp_stdio_file_diff_real_git_trace_zero_growth_and_positive_control() {
    let (_tmp, repo, index, gen_a, _commit_a, gen_b, _commit_b) = build_diff_main_fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let trace = _tmp.path().join("git-trace.log");
    fs::write(&trace, b"").unwrap();
    let trace_text = trace.to_str().unwrap().to_string();
    let _serve = start_server_with_env(
        binary,
        &index,
        &repo,
        port,
        &["--snapshot", &gen_b, "--file-diff-old-snapshot", &gen_a],
        &[("GIT_TRACE", &trace_text)],
    );
    let (proxy, mut client) = start_mcp_for_server(binary, port);
    assert_eq!(
        fs::metadata(&trace).unwrap().len(),
        0,
        "serve startup must not run Git"
    );

    // Negative controls: wrong, padded (space/tab/NBSP either end), same and
    // swapped pins on both existing and missing valid paths must not grow
    // GIT_TRACE by a single byte, i.e. zero Git access before pin rejection.
    let padded_old = [
        format!(" {gen_a}"),
        format!("{gen_a} "),
        format!("\t{gen_a}\t"),
        format!("\u{00a0}{gen_a}\u{00a0}"),
    ];
    let padded_new = [
        format!(" {gen_b}"),
        format!("{gen_b} "),
        format!("\t{gen_b}\t"),
        format!("\u{00a0}{gen_b}\u{00a0}"),
    ];
    let mut negative_pairs: Vec<(String, String)> = vec![
        ("gen-wrong".to_string(), gen_b.clone()),
        (gen_a.clone(), "gen-wrong".to_string()),
        (gen_b.clone(), gen_a.clone()),
        (gen_a.clone(), gen_a.clone()),
        (gen_b.clone(), gen_b.clone()),
    ];
    for old in &padded_old {
        negative_pairs.push((old.clone(), gen_b.clone()));
    }
    for new in &padded_new {
        negative_pairs.push((gen_a.clone(), new.clone()));
    }
    for (old_pin, new_pin) in &negative_pairs {
        for path in [DIFF_PATH, DIFF_MISSING_PATH] {
            let before = fs::metadata(&trace).unwrap().len();
            diff_mcp_one_request_error(
                &mut client,
                &proxy,
                Some(port),
                old_pin,
                new_pin,
                path,
                409,
                "snapshot_mismatch",
                "GIT_TRACE negative control",
            );
            assert_eq!(
                fs::metadata(&trace).unwrap().len(),
                before,
                "wrong/padded/same/swapped pin must cause zero Git trace growth: {old_pin:?} {new_pin:?} {path}"
            );
        }
    }
    assert_eq!(fs::metadata(&trace).unwrap().len(), 0);

    // Positive control: correct pair + missing path DOES reach Git (typed
    // unsupported change) and grows GIT_TRACE; then a real diff grows further.
    let before_positive = fs::metadata(&trace).unwrap().len();
    diff_mcp_one_request_error(
        &mut client,
        &proxy,
        Some(port),
        &gen_a,
        &gen_b,
        DIFF_MISSING_PATH,
        409,
        "file_diff_unsupported_change",
        "GIT_TRACE positive missing path",
    );
    let after_missing = fs::metadata(&trace).unwrap().len();
    assert!(
        after_missing > before_positive,
        "correct pair + missing path positive control must cause Git trace growth"
    );
    let _positive_ok = diff_mcp_success(
        &mut client,
        &proxy,
        None,
        &gen_a,
        &gen_b,
        DIFF_PATH,
        "GIT_TRACE positive existing path",
    );
    let after_existing = fs::metadata(&trace).unwrap().len();
    assert!(after_existing > after_missing);
    let trace_contents = fs::read_to_string(&trace).unwrap();
    assert!(!trace_contents.to_ascii_lowercase().contains("fetch"));
    assert!(!trace_contents.to_ascii_lowercase().contains("git-remote"));
    assert!(!trace_contents.to_ascii_lowercase().contains("checkout"));
    let _ = client.finish();
}

// ---------------------------------------------------------------------------
// Controlled mock backend test: explicitly NOT a real Git fixture. Used only
// for rare typed HTTP statuses and response shape/identity/budget/type
// validation that the real fixed-pair diff route cannot produce on demand.
// ---------------------------------------------------------------------------

struct MockDiffBackend {
    port: u16,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockDiffBackend {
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
                        let find = |key: &str| {
                            pairs
                                .iter()
                                .find(|(name, _)| name == key)
                                .map(|(_, value)| value.clone())
                                .unwrap_or_default()
                        };
                        let old_pin = find("old_snapshot_id");
                        let new_pin = find("new_snapshot_id");
                        let path = find("path");
                        let full_response = |old: &str, new: &str, p: &str| -> Value {
                            json!({
                                "old_snapshot_id": old,
                                "new_snapshot_id": new,
                                "path": p,
                                "old_commit": "a".repeat(40),
                                "new_commit": "b".repeat(40),
                                "old_blob": "c".repeat(40),
                                "new_blob": "d".repeat(40),
                                "same_blob": false,
                                "context_lines": 3,
                                "max_output_bytes": 262144,
                                "max_lines": 2000,
                                "timeout_ms": 5000,
                                "hunks": [{
                                    "old_start": 1,
                                    "old_lines": 2,
                                    "new_start": 1,
                                    "new_lines": 2,
                                    "header": "@@ -1,2 +1,2 @@",
                                    "lines": [
                                        {"kind": "context", "old_line": 1, "new_line": 1, "text": "ctx"},
                                        {"kind": "deletion", "old_line": 2, "new_line": null, "text": "old"},
                                        {"kind": "addition", "old_line": null, "new_line": 2, "text": "new"},
                                        {"kind": "no_newline", "old_line": null, "new_line": null, "text": "No newline at end of file"}
                                    ]
                                }],
                                "output_bytes": 77,
                                "line_count": 4,
                                "complete": true,
                                "truncated": false,
                                "shallow": false,
                                "diff_note": "mock diff note",
                                "incomplete_reasons": []
                            })
                        };
                        let partial_no_hunks = json!({
                            "old_snapshot_id": old_pin,
                            "new_snapshot_id": new_pin,
                            "path": path,
                            "old_commit": "a".repeat(40),
                            "new_commit": "b".repeat(40),
                            "old_blob": "c".repeat(40),
                            "new_blob": "d".repeat(40),
                            "same_blob": false,
                            "context_lines": 3,
                            "max_output_bytes": 262144,
                            "max_lines": 2000,
                            "timeout_ms": 5000,
                            "hunks": [],
                            "output_bytes": 12,
                            "line_count": 0,
                            "complete": false,
                            "truncated": true,
                            "shallow": false,
                            "diff_note": "mock partial",
                            "incomplete_reasons": ["line_limit_reached"]
                        });
                        let (status, reason, body) = match path.as_str() {
                            "auth.c" => (
                                401,
                                "Unauthorized",
                                json!({"error": "authentication required", "code": "unauthorized", "retryable": false}),
                            ),
                            "missing.c" => (
                                404,
                                "Not Found",
                                json!({"error": "not found", "code": "not_found", "retryable": false}),
                            ),
                            "unavail.c" => (
                                409,
                                "Conflict",
                                json!({"error": "file diff unavailable", "code": "file_diff_unavailable", "retryable": false}),
                            ),
                            "dirty.c" => (
                                409,
                                "Conflict",
                                json!({"error": "snapshot revision unavailable", "code": "snapshot_revision_unavailable", "retryable": false}),
                            ),
                            "unsupported.c" => (
                                409,
                                "Conflict",
                                json!({"error": "unsupported change", "code": "file_diff_unsupported_change", "retryable": false}),
                            ),
                            "nontext.c" => (
                                409,
                                "Conflict",
                                json!({"error": "non text blob", "code": "file_diff_non_text_blob", "retryable": false}),
                            ),
                            "toolarge.c" => (
                                409,
                                "Conflict",
                                json!({"error": "input too large", "code": "file_diff_input_too_large", "retryable": false}),
                            ),
                            "missingobj.c" => (
                                409,
                                "Conflict",
                                json!({"error": "missing object", "code": "history_object_missing", "retryable": false}),
                            ),
                            "boom.c" => (
                                500,
                                "Internal Server Error",
                                json!({"error": "internal error", "code": "internal", "retryable": false}),
                            ),
                            "partial_no_hunks.c" => (200, "OK", partial_no_hunks),
                            "mismatch_old.c" => {
                                let mut value = full_response("other-old", &new_pin, &path);
                                value["old_snapshot_id"] = json!("other-old");
                                (200, "OK", value)
                            }
                            "mismatch_new.c" => {
                                let mut value = full_response(&old_pin, "other-new", &path);
                                value["new_snapshot_id"] = json!("other-new");
                                (200, "OK", value)
                            }
                            "mismatch_path.c" => {
                                (200, "OK", full_response(&old_pin, &new_pin, "other.c"))
                            }
                            "wrongbudget.c" => {
                                let mut value = full_response(&old_pin, &new_pin, &path);
                                value["max_output_bytes"] = json!(1);
                                (200, "OK", value)
                            }
                            "missingfield.c" => {
                                let mut value = full_response(&old_pin, &new_pin, &path);
                                value.as_object_mut().unwrap().remove("diff_note");
                                (200, "OK", value)
                            }
                            "badhunk.c" => {
                                let mut value = full_response(&old_pin, &new_pin, &path);
                                value["hunks"][0]["lines"][0]["kind"] = json!("bogus");
                                (200, "OK", value)
                            }
                            "badline.c" => {
                                let mut value = full_response(&old_pin, &new_pin, &path);
                                value["hunks"][0]["lines"][0]["old_line"] = json!(0);
                                (200, "OK", value)
                            }
                            "badreasons.c" => {
                                let mut value = full_response(&old_pin, &new_pin, &path);
                                value["incomplete_reasons"] = json!([1]);
                                (200, "OK", value)
                            }
                            _ => (200, "OK", full_response(&old_pin, &new_pin, &path)),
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

impl Drop for MockDiffBackend {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[test]
fn mcp_stdio_file_diff_controlled_mock_backend_rare_states_and_validation() {
    let binary = env!("CARGO_BIN_EXE_xref");
    let mock = MockDiffBackend::start();
    let mut client = McpClient::start(binary, &mock.url());
    let _ = client.init();
    let old_pin = "mock-old-pin";
    let new_pin = "mock-new-pin";

    for (path, status, code) in [
        ("auth.c", 401, "unauthorized"),
        ("missing.c", 404, "not_found"),
        ("unavail.c", 409, "file_diff_unavailable"),
        ("dirty.c", 409, "snapshot_revision_unavailable"),
        ("unsupported.c", 409, "file_diff_unsupported_change"),
        ("nontext.c", 409, "file_diff_non_text_blob"),
        ("toolarge.c", 409, "file_diff_input_too_large"),
        ("missingobj.c", 409, "history_object_missing"),
        ("boom.c", 500, "internal"),
    ] {
        let result = client.call_tool("openxref_file_diff", diff_args(old_pin, new_pin, path));
        assert_eq!(mock.take_requests().len(), 1, "{path}");
        let outer = &result["result"];
        assert_eq!(outer["isError"], true, "{path}: {outer}");
        assert_mcp_text_matches_structured(outer);
        assert_eq!(outer["structuredContent"]["code"], code, "{path}");
        assert_eq!(outer["_meta"]["http_status"], status, "{path}");
        assert!(outer["structuredContent"].get("response").is_none());
    }

    // Mock-only partial with no hunks must remain partial and not become
    // same_blob/complete.
    let partial = client.call_tool(
        "openxref_file_diff",
        diff_args(old_pin, new_pin, "partial_no_hunks.c"),
    );
    assert_eq!(mock.take_requests().len(), 1);
    let outer = &partial["result"];
    assert_eq!(outer["isError"], false, "{partial}");
    assert_mcp_text_matches_structured(outer);
    let response = &outer["structuredContent"]["response"];
    assert_eq!(response["same_blob"], false);
    assert_eq!(response["complete"], false);
    assert_eq!(response["truncated"], true);
    assert_eq!(response["hunks"], json!([]));
    assert_eq!(response["line_count"], 0);
    assert_eq!(
        response["incomplete_reasons"],
        json!(["line_limit_reached"])
    );

    // Mock-only response identity/budget/shape/type validation.
    for (path, expected_code, expected_status) in [
        ("mismatch_old.c", "snapshot_mismatch", 409),
        ("mismatch_new.c", "snapshot_mismatch", 409),
        ("mismatch_path.c", "internal", 500),
        ("wrongbudget.c", "internal", 500),
        ("missingfield.c", "internal", 500),
        ("badhunk.c", "internal", 500),
        ("badline.c", "internal", 500),
        ("badreasons.c", "internal", 500),
    ] {
        let result = client.call_tool("openxref_file_diff", diff_args(old_pin, new_pin, path));
        assert_eq!(mock.take_requests().len(), 1, "{path}");
        let outer = &result["result"];
        assert_eq!(outer["isError"], true, "{path}: {outer}");
        assert_mcp_text_matches_structured(outer);
        assert_eq!(
            outer["structuredContent"]["code"], expected_code,
            "{path}: {outer}"
        );
        if expected_status == 409 {
            assert_eq!(outer["_meta"]["http_status"], 409, "{path}");
            assert!(outer["_meta"]["hint"].as_str().unwrap().contains("re-pin"));
        } else {
            assert!(outer["structuredContent"].get("response").is_none());
        }
    }

    // Valid mock response preserves full response verbatim including line
    // order/numbers/kind/text/no_newline and all 20 fields.
    let ok = client.call_tool("openxref_file_diff", diff_args(old_pin, new_pin, "ok.c"));
    assert_eq!(mock.take_requests().len(), 1);
    let outer = &ok["result"];
    assert_eq!(outer["isError"], false, "{ok}");
    assert_mcp_text_matches_structured(outer);
    let response = &outer["structuredContent"]["response"];
    assert_diff_response_shape(response, old_pin, new_pin, "ok.c");
    assert_eq!(response["hunks"][0]["old_start"], 1);
    assert_eq!(response["hunks"][0]["lines"][0]["kind"], "context");
    assert_eq!(response["hunks"][0]["lines"][1]["old_line"], 2);
    assert_eq!(response["hunks"][0]["lines"][1]["new_line"], Value::Null);
    assert_eq!(response["hunks"][0]["lines"][2]["old_line"], Value::Null);
    assert_eq!(response["hunks"][0]["lines"][2]["new_line"], 2);
    assert_eq!(response["hunks"][0]["lines"][3]["kind"], "no_newline");
    assert_eq!(response["output_bytes"], 77);
    assert_eq!(response["line_count"], 4);
    assert_eq!(response["diff_note"], "mock diff note");

    // Local invalid arguments make zero mock HTTP requests; a valid request
    // recovers afterwards.
    for (label, args) in [
        (
            "missing new pin",
            json!({"old_snapshot_id": old_pin, "path": "ok.c"}),
        ),
        ("blank old pin", diff_args(" \u{00a0}\t", new_pin, "ok.c")),
        (
            "unknown field",
            json!({"old_snapshot_id": old_pin, "new_snapshot_id": new_pin, "path": "ok.c", "snapshot_id": new_pin}),
        ),
        ("bad path", diff_args(old_pin, new_pin, "../escape.c")),
    ] {
        let result = client.call_tool("openxref_file_diff", args);
        assert!(mock.take_requests().is_empty(), "{label}");
        assert_eq!(
            result["result"]["structuredContent"]["code"], "bad_request",
            "{label}"
        );
        assert_eq!(result["result"]["_meta"]["http_status"], 400, "{label}");
    }
    let recovered = client.call_tool("openxref_file_diff", diff_args(old_pin, new_pin, "ok.c"));
    assert_eq!(mock.take_requests().len(), 1);
    assert_eq!(recovered["result"]["isError"], false);
    let _ = client.finish();
    assert!(mock.take_requests().is_empty());
}
