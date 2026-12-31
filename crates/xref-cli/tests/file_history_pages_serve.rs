//! Real `xref serve` TCP tests for the loopback-opt-in paged file-history
//! adapter (#84): explicit opt-in/bind gate, Chinese/space/literal-% path,
//! #83 library oracle parity for page_size 1 and multi, CURRENT movement,
//! restart token invalidation, one-shot regression, and GIT_TRACE proof that
//! one session uses the library session with exactly one `rev-list`.

use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use xref_index::history::{
    open_file_history_session_for_snapshot, FileHistoryPage, FileHistorySessionOptions,
};
use xref_index::pipeline::{build_index, IndexOptions};

const TARGET: &str = "src/中文 空格%字面 file.c";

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
    git(root, &["config", "user.email", "cli-pages@example.test"]);
    git(root, &["config", "user.name", "CLI Pages Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn build_generation(root: &Path, index: &Path) -> String {
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn read_manifest(index: &Path, generation: &str) -> Value {
    serde_json::from_slice(
        &fs::read(
            index
                .join("generations")
                .join(generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap()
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
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;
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

fn http_head(port: u16, path: &str) -> io::Result<(u16, String)> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;
    let request = format!(
        "HEAD {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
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
    let allow = headers
        .split("\r\n")
        .skip(1)
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("allow")
                .then(|| value.trim().to_string())
        })
        .unwrap_or_default();
    Ok((status, allow))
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

fn start_server(
    binary: &str,
    index: &Path,
    repo: &Path,
    port: u16,
    extra_args: &[&str],
    bind: &str,
    trace: Option<&Path>,
) -> Server {
    let mut command = Command::new(binary);
    command.args(["serve", "-i"]).arg(index).arg("-r").arg(repo);
    command.args(extra_args);
    command.args(["-p", &port.to_string(), "--bind", bind]);
    if let Some(trace) = trace {
        command.env("GIT_TRACE", trace);
    }
    let child = command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn xref serve");
    let mut server = Server(Some(child));
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(Some(status)) = server.0.as_mut().unwrap().try_wait() {
            panic!("xref serve exited early: {status}");
        }
        if let Ok((200, body)) = http_get(port, "/api/v1/health") {
            if body["ready"] == true {
                return server;
            }
        }
        assert!(
            Instant::now() < deadline,
            "xref serve did not become healthy"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn wait_server_startup_failure(binary: &str, args: &[&str], expected_stderr: &str) {
    let mut child = Command::new(binary)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn xref serve");
    let deadline = Instant::now() + Duration::from_secs(15);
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
    assert!(!status.success(), "startup must fail: {args:?}");
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(expected_stderr),
        "expected stderr containing {expected_stderr:?}, got: {stderr}"
    );
}

struct Fixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    index: PathBuf,
    generation: String,
    manifest: Value,
    commits: Vec<String>,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    let mut commits = Vec::new();
    write(&repo, "other.txt", "prelude\n");
    commits.push(commit_all(&repo, "prelude non-hit"));
    write(&repo, TARGET, "v1\n");
    commits.push(commit_all(&repo, "A add target"));
    write(&repo, "other.txt", "other b\n");
    commits.push(commit_all(&repo, "B other only"));
    write(&repo, TARGET, "v2\n");
    commits.push(commit_all(&repo, "C edit target"));
    write(&repo, "other.txt", "other d\n");
    commits.push(commit_all(&repo, "D other only"));
    write(&repo, TARGET, "v3\n");
    commits.push(commit_all(&repo, "E edit target"));
    let generation = build_generation(&repo, &index);
    let manifest = read_manifest(&index, &generation);
    Fixture {
        _tmp: tmp,
        repo,
        index,
        generation,
        manifest,
        commits,
    }
}

fn initial_uri(snapshot: &str, path: &str, page_size: usize) -> String {
    format!(
        "/api/v1/file/history/pages?snapshot_id={snapshot}&path={}&page_size={page_size}",
        query_encode(path)
    )
}

fn token_uri(token: &str) -> String {
    format!(
        "/api/v1/file/history/pages?page_token={}",
        query_encode(token)
    )
}

fn expected_page_json(
    page: &FileHistoryPage,
    snapshot_id: &str,
    next_page_token: Option<&str>,
) -> Value {
    json!({
        "snapshot_id": snapshot_id,
        "recorded_commit": page.recorded_commit,
        "path": page.path,
        "page_size": page.page_size,
        "max_commits_scanned": page.max_commits_scanned,
        "max_output_bytes": page.max_output_bytes,
        "entries": serde_json::to_value(&page.entries).unwrap(),
        "commits_scanned": page.commits_scanned,
        "output_bytes": page.output_bytes,
        "has_next": page.has_next,
        "range_exhausted": page.range_exhausted,
        "complete": page.complete,
        "truncated": page.truncated,
        "shallow": page.shallow,
        "renames_followed": page.renames_followed,
        "rename_boundary_note": page.rename_boundary_note,
        "incomplete_reasons": page
            .incomplete_reasons
            .iter()
            .map(|reason| reason.as_str())
            .collect::<Vec<_>>(),
        "next_page_token": next_page_token,
    })
}

fn library_pages(repo: &Path, manifest: &Value, page_size: usize) -> Vec<FileHistoryPage> {
    let mut session = open_file_history_session_for_snapshot(
        repo,
        manifest,
        TARGET,
        FileHistorySessionOptions::default(),
    )
    .unwrap();
    let mut pages = Vec::new();
    loop {
        let page = session.next_page(page_size).unwrap();
        let more = page.has_next;
        pages.push(page);
        if !more {
            break;
        }
    }
    pages
}

fn run_http_session(
    port: u16,
    snapshot: &str,
    path: &str,
    page_size: usize,
    expected_pages: &[FileHistoryPage],
) -> Vec<Value> {
    let mut bodies = Vec::new();
    let mut token: Option<String> = None;
    for (index, expected) in expected_pages.iter().enumerate() {
        let uri = match &token {
            Some(token) => token_uri(token),
            None => initial_uri(snapshot, path, page_size),
        };
        let (status, body) = http_get(port, &uri).unwrap();
        assert_eq!(status, 200, "page_size={page_size} page={index}: {body}");
        let next_token = body["next_page_token"].as_str().map(str::to_string);
        assert_eq!(next_token.is_some(), expected.has_next);
        assert_eq!(
            body,
            expected_page_json(expected, snapshot, next_token.as_deref()),
            "page_size={page_size} page={index} must match #83 library page"
        );
        bodies.push(body);
        token = next_token;
        if token.is_none() {
            assert_eq!(index + 1, expected_pages.len());
        }
    }
    bodies
}

fn builtin_command_count(trace: &str, command: &str) -> usize {
    let marker = format!(" {command} ");
    trace
        .lines()
        .filter(|line| line.contains("trace: built-in: git ") && line.contains(&marker))
        .count()
}

fn trace_command_lines<'a>(trace: &'a str, command: &str) -> Vec<&'a str> {
    let marker = format!(" {command} ");
    trace
        .lines()
        .filter(|line| line.contains("trace: built-in: git ") && line.contains(&marker))
        .collect()
}

#[test]
fn cli_serve_file_history_pages_requires_loopback_and_explicit_opt_in() {
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");

    // Explicit opt-in refuses a non-loopback bind before serving.
    let bad_port = free_port();
    wait_server_startup_failure(
        binary,
        &[
            "serve",
            "-i",
            fx.index.to_str().unwrap(),
            "-r",
            fx.repo.to_str().unwrap(),
            "-p",
            &bad_port.to_string(),
            "--bind",
            "0.0.0.0",
            "--file-history-pages",
        ],
        "loopback",
    );

    // Default disabled: capabilities feature false, paged route typed
    // unavailable, existing one-shot route still works.
    let port = free_port();
    let server = start_server(binary, &fx.index, &fx.repo, port, &[], "127.0.0.1", None);
    let (status, caps) = http_get(port, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["file_history_pages"], false);
    let (status, error) = http_get(port, &initial_uri(&fx.generation, TARGET, 1)).unwrap();
    assert_eq!(status, 409, "{error}");
    assert_eq!(error["code"], "file_history_pages_unavailable");
    assert_eq!(error["retryable"], false);
    let (status, one_shot) = http_get(
        port,
        &format!(
            "/api/v1/file/history?snapshot_id={}&path={}",
            fx.generation,
            query_encode(TARGET)
        ),
    )
    .unwrap();
    assert_eq!(status, 200, "{one_shot}");
    assert_eq!(one_shot["snapshot_id"], fx.generation);
    assert_eq!(one_shot["complete"], true);
    assert_eq!(one_shot["entries"].as_array().unwrap().len(), 3);
    drop(server);

    // Explicit opt-in on loopback enables the route and capabilities.
    let port = free_port();
    let server = start_server(
        binary,
        &fx.index,
        &fx.repo,
        port,
        &["--file-history-pages"],
        "127.0.0.1",
        None,
    );
    let (status, caps) = http_get(port, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["file_history_pages"], true);
    assert_eq!(caps["limits"]["history_pages_page_size_default"], 20);
    assert_eq!(caps["limits"]["history_pages_page_size_max"], 100);
    assert_eq!(caps["limits"]["history_pages_max_active_sessions"], 32);
    assert_eq!(caps["limits"]["history_pages_idle_timeout_ms"], 300_000);
    assert_eq!(caps["limits"]["history_pages_max_lifetime_ms"], 1_800_000);
    let (status, page) = http_get(port, &initial_uri(&fx.generation, TARGET, 100)).unwrap();
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["snapshot_id"], fx.generation);
    assert_eq!(page["complete"], true);
    assert_eq!(page["next_page_token"], Value::Null);
    assert_eq!(page["entries"].as_array().unwrap().len(), 3);
    drop(server);
}

#[test]
fn cli_serve_file_history_pages_head_is_405_allow_get_without_consuming_page() {
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let server = start_server(
        binary,
        &fx.index,
        &fx.repo,
        port,
        &["--file-history-pages"],
        "127.0.0.1",
        None,
    );
    let expected = library_pages(&fx.repo, &fx.manifest, 1);

    // HEAD on the first request is explicitly rejected and has no handler
    // execution/session/capacity side effect; the following GET still opens a
    // fresh complete session at page 1.
    let (status, allow) = http_head(port, &initial_uri(&fx.generation, TARGET, 1)).unwrap();
    assert_eq!(status, 405);
    assert!(
        allow.split(',').any(|method| method.trim() == "GET"),
        "expected Allow: GET, got {allow:?}"
    );
    let (status, page1) = http_get(port, &initial_uri(&fx.generation, TARGET, 1)).unwrap();
    assert_eq!(status, 200, "{page1}");
    let token1 = page1["next_page_token"].as_str().unwrap().to_string();
    assert_eq!(
        page1,
        expected_page_json(&expected[0], &fx.generation, Some(&token1))
    );

    // HEAD on a live continuation position must not consume the page/token;
    // GET with the exact same token afterwards still returns page 2 and the
    // full traversal matches the fixed-SHA #83 oracle.
    let (status, allow) = http_head(port, &token_uri(&token1)).unwrap();
    assert_eq!(status, 405);
    assert!(
        allow.split(',').any(|method| method.trim() == "GET"),
        "expected Allow: GET, got {allow:?}"
    );
    let mut bodies = vec![page1];
    let mut token = Some(token1);
    while let Some(current) = token {
        let (status, body) = http_get(port, &token_uri(&current)).unwrap();
        assert_eq!(status, 200, "{body}");
        let next = body["next_page_token"].as_str().map(str::to_string);
        if bodies.len() == 1 {
            // This is page 2 with token1; compare exact expected page.
            let expected_token = next.as_deref();
            assert_eq!(
                body,
                expected_page_json(&expected[1], &fx.generation, expected_token)
            );
        }
        token = next;
        bodies.push(body);
    }
    assert_eq!(bodies.len(), expected.len());
    for (index, (body, expected_page)) in bodies.iter().zip(expected.iter()).enumerate() {
        let token = body["next_page_token"].as_str();
        assert_eq!(
            *body,
            expected_page_json(expected_page, &fx.generation, token),
            "page {index}"
        );
    }
    let entries: Vec<Value> = bodies
        .iter()
        .flat_map(|body| body["entries"].as_array().unwrap().iter().cloned())
        .collect();
    let oracle_entries: Vec<Value> = expected
        .iter()
        .flat_map(|page| page.entries.iter().cloned())
        .map(|entry| serde_json::to_value(entry).unwrap())
        .collect();
    assert_eq!(Value::Array(entries), Value::Array(oracle_entries));
    assert_eq!(bodies.last().unwrap()["complete"], true);
    drop(server);
}

#[test]
fn cli_serve_file_history_pages_real_tcp_matches_oracle_trace_current_move_and_restart() {
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let trace_path = fx._tmp.path().join("git-trace.log");
    let port = free_port();
    let server = start_server(
        binary,
        &fx.index,
        &fx.repo,
        port,
        &["--file-history-pages"],
        "127.0.0.1",
        Some(&trace_path),
    );

    // One-entry pages over real TCP for the Chinese/space/literal-% path; the
    // session spans 4 pages and is compared field-by-field with #83 library.
    let expected_one = library_pages(&fx.repo, &fx.manifest, 1);
    assert_eq!(expected_one.len(), 4);
    let mut token: Option<String> = None;
    for (index, expected) in expected_one.iter().enumerate() {
        let uri = match &token {
            Some(token) => token_uri(token),
            None => initial_uri(&fx.generation, TARGET, 1),
        };
        let (status, body) = http_get(port, &uri).unwrap();
        assert_eq!(status, 200, "page1x {index}: {body}");
        let next_token = body["next_page_token"].as_str().map(str::to_string);
        assert_eq!(next_token.is_some(), expected.has_next);
        assert_eq!(
            body,
            expected_page_json(expected, &fx.generation, next_token.as_deref()),
            "page1x {index}"
        );
        token = next_token;
        if index == 0 {
            // After page 1, publish a new generation, move CURRENT, advance
            // HEAD and dirty the worktree; continuation must stay on the
            // original pinned commit/path.
            write(&fx.repo, TARGET, "v4 after live session\n");
            let newer = commit_all(&fx.repo, "F after pinned snapshot");
            let newer_gen = build_generation(&fx.repo, &fx.index);
            assert_ne!(newer_gen, fx.generation);
            assert!(!newer.is_empty());
            write(&fx.repo, TARGET, "dirty live worktree\n");
            write(&fx.repo, "untracked.txt", "untracked\n");
            let (status, caps) = http_get(port, "/api/v1/capabilities").unwrap();
            assert_eq!(status, 200, "{caps}");
            assert_eq!(caps["snapshot_id"], fx.generation);
        }
    }
    assert!(token.is_none());

    // GIT_TRACE proof: the whole 4-page session opened the pinned commit once,
    // used one rev-list total, diff-tree-inspected every fixed commit once,
    // and cat-file commit-read only the three hit commits once each.
    let trace = fs::read_to_string(&trace_path).unwrap();
    assert_eq!(builtin_command_count(&trace, "rev-list"), 1, "{trace}");
    let diff_lines = trace_command_lines(&trace, "diff-tree");
    assert_eq!(diff_lines.len(), fx.commits.len(), "{trace}");
    for commit in &fx.commits {
        assert_eq!(
            diff_lines
                .iter()
                .filter(|line| line.contains(commit.as_str()))
                .count(),
            1,
            "commit {commit} must be diff-tree inspected exactly once: {trace}"
        );
    }
    let hit_commits: Vec<String> = expected_one
        .iter()
        .flat_map(|page| page.entries.iter().map(|entry| entry.commit.clone()))
        .collect();
    assert_eq!(hit_commits.len(), 3);
    let cat_lines = trace_command_lines(&trace, "cat-file commit");
    assert_eq!(cat_lines.len(), 3, "{trace}");
    for commit in &hit_commits {
        assert_eq!(
            cat_lines
                .iter()
                .filter(|line| line.contains(commit.as_str()))
                .count(),
            1,
            "hit commit {commit} must be cat-file commit read once"
        );
    }
    for commit in &fx.commits {
        if !hit_commits.contains(commit) {
            assert_eq!(
                cat_lines
                    .iter()
                    .filter(|line| line.contains(commit.as_str()))
                    .count(),
                0,
                "non-hit commit {commit} must not have metadata read"
            );
        }
    }
    let lower = trace.to_ascii_lowercase();
    assert!(!lower.contains("fetch"), "{trace}");
    assert!(!trace.contains("rev-parse HEAD"), "{trace}");
    // Multi-entry pages also match the fixed-SHA library oracle exactly.
    let expected_multi = library_pages(&fx.repo, &fx.manifest, 3);
    assert!(expected_multi.len() >= 2);
    let multi_bodies = run_http_session(port, &fx.generation, TARGET, 3, &expected_multi);
    let multi_entries: Vec<Value> = multi_bodies
        .iter()
        .flat_map(|body| body["entries"].as_array().unwrap().iter().cloned())
        .collect();
    let expected_entries: Vec<Value> = expected_one
        .iter()
        .flat_map(|page| page.entries.clone())
        .map(|entry| serde_json::to_value(entry).unwrap())
        .collect();
    assert_eq!(
        Value::Array(multi_entries),
        Value::Array(expected_entries.clone())
    );

    // Existing one-shot HTTP route is unchanged and remains pinned to the
    // original loaded snapshot even after CURRENT moved.
    let (status, one_shot) = http_get(
        port,
        &format!(
            "/api/v1/file/history?snapshot_id={}&path={}",
            fx.generation,
            query_encode(TARGET)
        ),
    )
    .unwrap();
    assert_eq!(status, 200, "{one_shot}");
    assert_eq!(one_shot["snapshot_id"], fx.generation);
    assert_eq!(one_shot["entries"], Value::Array(expected_entries));
    assert_eq!(one_shot["complete"], true);
    let (status, moved_pin) =
        http_get(port, &initial_uri("not-the-loaded-pin", TARGET, 1)).unwrap();
    assert_eq!(status, 409, "{moved_pin}");
    assert_eq!(moved_pin["code"], "snapshot_mismatch");

    // Create one active session, stop the server, then restart it: the old
    // opaque token is explicitly unavailable (no fallback/reopen), while a
    // fresh session on the restarted CURRENT snapshot works.
    let (status, active) = http_get(port, &initial_uri(&fx.generation, TARGET, 1)).unwrap();
    assert_eq!(status, 200, "{active}");
    let old_restart_token = active["next_page_token"].as_str().unwrap().to_string();
    drop(server);

    let restart_port = free_port();
    let restarted = start_server(
        binary,
        &fx.index,
        &fx.repo,
        restart_port,
        &["--file-history-pages"],
        "127.0.0.1",
        None,
    );
    let (status, error) = http_get(restart_port, &token_uri(&old_restart_token)).unwrap();
    assert_eq!(status, 410, "{error}");
    assert_eq!(error["code"], "file_history_page_unavailable");
    let (status, caps) = http_get(restart_port, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    let new_pin = caps["snapshot_id"].as_str().unwrap().to_string();
    assert_ne!(new_pin, fx.generation);
    let (status, fresh) = http_get(restart_port, &initial_uri(&new_pin, TARGET, 1)).unwrap();
    assert_eq!(status, 200, "{fresh}");
    assert_eq!(fresh["snapshot_id"], new_pin);
    assert_eq!(fresh["entries"].as_array().unwrap().len(), 1);
    assert_eq!(fresh["has_next"], true);
    drop(restarted);
}
