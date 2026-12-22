//! Real `xref serve` TCP tests for the loopback-opt-in paged directory-history
//! adapter (#96): explicit opt-in/bind gate, Chinese/space/literal-% path,
//! #95 library oracle parity for page_size 1 and multi, CURRENT/HEAD drift,
//! restart token invalidation, cross-type token rejection, shallow and missing
//! tree behavior, one-shot regressions and GIT_TRACE proof that one session
//! uses exactly one `rev-list`.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use xref_index::history::{
    directory_first_parent_history_for_snapshot, open_directory_history_session_for_snapshot,
    open_file_history_session_for_snapshot, DirectoryHistoryOptions, DirectoryHistoryPage,
    DirectoryHistorySessionOptions, FileHistoryPage, FileHistorySessionOptions,
};
use xref_index::pipeline::{build_index, IndexOptions};

const TARGET: &str = "src/中文 空格%目录";
const SIBLING: &str = "src/中文 空格%目录_extra";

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
        &["config", "user.email", "cli-dir-pages@example.test"],
    );
    git(root, &["config", "user.name", "CLI Dir Pages Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn build_generation(root: &Path, index: &Path) -> (String, Value) {
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    let generation = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let manifest: Value = serde_json::from_slice(
        &fs::read(
            index
                .join("generations")
                .join(&generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    (generation, manifest)
}

fn query_encode(raw: &str) -> String {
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

fn initial_uri(snapshot: &str, path: &str, page_size: Option<usize>) -> String {
    let mut uri = format!(
        "/api/v1/directory/history/pages?snapshot_id={snapshot}&path={}",
        query_encode(path)
    );
    if let Some(size) = page_size {
        uri.push_str(&format!("&page_size={size}"));
    }
    uri
}

fn token_uri(token: &str) -> String {
    format!(
        "/api/v1/directory/history/pages?page_token={}",
        query_encode(token)
    )
}

fn directory_uri(snapshot: &str, path: &str) -> String {
    format!(
        "/api/v1/directory/history?snapshot_id={snapshot}&path={}",
        query_encode(path)
    )
}

fn file_initial_uri(snapshot: &str, path: &str, page_size: usize) -> String {
    format!(
        "/api/v1/file/history/pages?snapshot_id={snapshot}&path={}&page_size={page_size}",
        query_encode(path)
    )
}

fn file_token_uri(token: &str) -> String {
    format!(
        "/api/v1/file/history/pages?page_token={}",
        query_encode(token)
    )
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
    gen_a: String,
    manifest_a: Value,
    gen_b: String,
    manifest_b: Value,
    gen_c: String,
    manifest_c: Value,
    merge: String,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, &format!("{TARGET}/deep/a.txt"), "a0\n");
    write(&repo, &format!("{SIBLING}/noise.txt"), "n0\n");
    write(&repo, "src/file.txt", "int file;\n");
    write(&repo, "other.txt", "o0\n");
    let _c0 = commit_all(&repo, "root add target");
    write(&repo, &format!("{TARGET}/deep/a.txt"), "a1\n");
    let _c1 = commit_all(&repo, "edit target nested");
    let (gen_a, manifest_a) = build_generation(&repo, &index);

    write(&repo, &format!("{SIBLING}/noise.txt"), "n1\n");
    let _c2 = commit_all(&repo, "edit sibling only");
    let main_branch = git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    git(&repo, &["checkout", "-q", "-b", "feature_target"]);
    write(&repo, &format!("{TARGET}/feature.txt"), "feature\n");
    let _feature = commit_all(&repo, "side branch target change");
    git(&repo, &["checkout", "-q", &main_branch]);
    write(&repo, "other.txt", "o1\n");
    let _m1 = commit_all(&repo, "main other before merge");
    git(
        &repo,
        &[
            "merge",
            "--no-ff",
            "-q",
            "feature_target",
            "-m",
            "merge target change",
        ],
    );
    let merge = git(&repo, &["rev-parse", "HEAD"]);
    let (gen_b, manifest_b) = build_generation(&repo, &index);

    git(&repo, &["rm", "-r", "-q", "--", TARGET]);
    let _deleted = commit_all(&repo, "delete target");
    write(&repo, &format!("{TARGET}/new.txt"), "new\n");
    let _recreated = commit_all(&repo, "recreate target");
    write(&repo, "other.txt", "o2\n");
    let _other = commit_all(&repo, "edit other after recreate");
    let (gen_c, manifest_c) = build_generation(&repo, &index);

    Fixture {
        _tmp: tmp,
        repo,
        index,
        gen_a,
        manifest_a,
        gen_b,
        manifest_b,
        gen_c,
        manifest_c,
        merge,
    }
}

fn expected_page_json(
    page: &DirectoryHistoryPage,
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

fn expected_file_page_json(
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

fn library_pages(
    repo: &Path,
    manifest: &Value,
    path: &str,
    options: DirectoryHistorySessionOptions,
    page_size: usize,
) -> Vec<DirectoryHistoryPage> {
    let mut session =
        open_directory_history_session_for_snapshot(repo, manifest, path, options).unwrap();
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

fn library_file_pages(
    repo: &Path,
    manifest: &Value,
    path: &str,
    page_size: usize,
) -> Vec<FileHistoryPage> {
    let mut session = open_file_history_session_for_snapshot(
        repo,
        manifest,
        path,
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

fn builtin_command_lines(trace: &str) -> Vec<String> {
    trace
        .lines()
        .filter(|line| line.contains("trace: built-in: git "))
        .map(str::to_string)
        .collect()
}

fn trace_command_lines<'a>(lines: &'a [String], command: &str) -> Vec<&'a String> {
    let marker = format!(" {command} ");
    lines.iter().filter(|line| line.contains(&marker)).collect()
}

fn trace_file_builtin_lines(trace: &Path) -> Vec<String> {
    builtin_command_lines(&fs::read_to_string(trace).unwrap_or_default())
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
                out.insert(format!("{rel}/"), b"dir".to_vec());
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

fn assert_complete_http_session(
    port: u16,
    snapshot: &str,
    path: &str,
    page_size: usize,
    expected_pages: &[DirectoryHistoryPage],
) -> Vec<Value> {
    let mut bodies = Vec::new();
    let mut token: Option<String> = None;
    for (index, expected) in expected_pages.iter().enumerate() {
        let uri = match &token {
            Some(token) => token_uri(token),
            None => initial_uri(snapshot, path, Some(page_size)),
        };
        let (status, body) = http_get(port, &uri).unwrap();
        assert_eq!(status, 200, "page_size={page_size} page={index}: {body}");
        let next_token = body["next_page_token"].as_str().map(str::to_string);
        assert_eq!(next_token.is_some(), expected.has_next);
        assert_eq!(
            body,
            expected_page_json(expected, snapshot, next_token.as_deref()),
            "page_size={page_size} page={index} must match #95 library page"
        );
        bodies.push(body);
        token = next_token;
        if token.is_none() {
            assert_eq!(index + 1, expected_pages.len());
        }
    }
    assert!(token.is_none());
    bodies
}

#[test]
fn cli_serve_directory_history_pages_requires_loopback_and_explicit_opt_in() {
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
            "--directory-history-pages",
        ],
        "loopback",
    );

    // Default disabled: capabilities feature false, paged route typed
    // unavailable, existing #93 one-shot still works, #84 remains disabled.
    let port = free_port();
    let server = start_server(binary, &fx.index, &fx.repo, port, &[], "127.0.0.1", None);
    let (status, caps) = http_get(port, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["directory_history_pages"], false);
    assert_eq!(caps["features"]["directory_history"], true);
    assert_eq!(caps["features"]["file_history_pages"], false);
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == "/api/v1/directory/history/pages"));
    let (status, error) = http_get(port, &initial_uri(&fx.gen_c, TARGET, Some(1))).unwrap();
    assert_eq!(status, 409, "{error}");
    assert_eq!(error["code"], "directory_history_pages_unavailable");
    assert_eq!(error["retryable"], false);
    let (status, one_shot) = http_get(port, &directory_uri(&fx.gen_c, TARGET)).unwrap();
    assert_eq!(status, 200, "{one_shot}");
    assert_eq!(one_shot["snapshot_id"], fx.gen_c);
    assert_eq!(one_shot["complete"], true);
    assert_eq!(one_shot["entries"].as_array().unwrap().len(), 5);
    let (status, file_pages_error) =
        http_get(port, &file_initial_uri(&fx.gen_c, "other.txt", 1)).unwrap();
    assert_eq!(status, 409, "{file_pages_error}");
    assert_eq!(file_pages_error["code"], "file_history_pages_unavailable");
    drop(server);

    // Explicit opt-in on loopback enables the route and capabilities; #84
    // stays disabled without its own opt-in flag.
    let port = free_port();
    let server = start_server(
        binary,
        &fx.index,
        &fx.repo,
        port,
        &["--directory-history-pages"],
        "127.0.0.1",
        None,
    );
    let (status, caps) = http_get(port, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["directory_history_pages"], true);
    assert_eq!(caps["features"]["file_history_pages"], false);
    assert_eq!(
        caps["limits"]["directory_history_pages_page_size_default"],
        20
    );
    assert_eq!(caps["limits"]["directory_history_pages_page_size_max"], 100);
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
    assert_eq!(
        caps["limits"]["directory_history_pages_commit_scan_limit"],
        256
    );
    assert_eq!(
        caps["limits"]["directory_history_pages_output_bytes_limit"],
        262_144
    );
    let expected = library_pages(
        &fx.repo,
        &fx.manifest_c,
        TARGET,
        DirectoryHistorySessionOptions::default(),
        100,
    );
    assert_eq!(expected.len(), 1);
    let (status, page) = http_get(port, &initial_uri(&fx.gen_c, TARGET, Some(100))).unwrap();
    assert_eq!(status, 200, "{page}");
    assert_eq!(page, expected_page_json(&expected[0], &fx.gen_c, None));
    assert_eq!(page["snapshot_id"], fx.gen_c);
    assert_eq!(page["complete"], true);
    assert_eq!(page["entries"].as_array().unwrap().len(), 5);
    assert_eq!(page["next_page_token"], Value::Null);
    let (status, file_pages_error) =
        http_get(port, &file_initial_uri(&fx.gen_c, "other.txt", 1)).unwrap();
    assert_eq!(status, 409, "{file_pages_error}");
    assert_eq!(file_pages_error["code"], "file_history_pages_unavailable");
    drop(server);
}

#[test]
fn cli_serve_directory_history_pages_head_is_405_allow_get_without_consuming_page() {
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let server = start_server(
        binary,
        &fx.index,
        &fx.repo,
        port,
        &["--directory-history-pages"],
        "127.0.0.1",
        None,
    );
    let expected = library_pages(
        &fx.repo,
        &fx.manifest_c,
        TARGET,
        DirectoryHistorySessionOptions::default(),
        1,
    );
    assert!(expected.len() >= 2);

    // HEAD on the first request is explicitly rejected and has no handler
    // execution/session/capacity side effect; the following GET still opens a
    // fresh session at page 1.
    let (status, allow) = http_head(port, &initial_uri(&fx.gen_c, TARGET, Some(1))).unwrap();
    assert_eq!(status, 405);
    assert!(
        allow.split(',').any(|method| method.trim() == "GET"),
        "expected Allow: GET, got {allow:?}"
    );
    let (status, page1) = http_get(port, &initial_uri(&fx.gen_c, TARGET, Some(1))).unwrap();
    assert_eq!(status, 200, "{page1}");
    let token1 = page1["next_page_token"].as_str().unwrap().to_string();
    assert_eq!(
        page1,
        expected_page_json(&expected[0], &fx.gen_c, Some(&token1))
    );

    // HEAD on a live continuation position must not consume the page/token;
    // GET with the exact same token afterwards still returns page 2 and the
    // full traversal matches the fixed-SHA #95 oracle.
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
            let expected_token = next.as_deref();
            assert_eq!(
                body,
                expected_page_json(&expected[1], &fx.gen_c, expected_token)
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
            expected_page_json(expected_page, &fx.gen_c, token),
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
    assert_eq!(bodies.last().unwrap()["next_page_token"], Value::Null);
    drop(server);
}

#[test]
fn cli_serve_directory_history_pages_real_tcp_matches_oracle_trace_current_move_and_restart() {
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let trace_path = fx._tmp.path().join("git-trace.log");
    let port = free_port();
    let server = start_server(
        binary,
        &fx.index,
        &fx.repo,
        port,
        &["--snapshot", &fx.gen_b, "--directory-history-pages"],
        "127.0.0.1",
        Some(&trace_path),
    );

    let (status, caps) = http_get(port, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["snapshot_id"], fx.gen_b);
    assert_eq!(caps["features"]["directory_history_pages"], true);

    // HEAD, parameter errors and wrong-pin rejection before any history open
    // must start zero Git work (GIT_TRACE remains empty).
    let (status, allow) = http_head(port, &initial_uri(&fx.gen_b, TARGET, Some(1))).unwrap();
    assert_eq!(status, 405);
    assert!(allow.split(',').any(|method| method.trim() == "GET"));
    let (status, error) = http_get(
        port,
        &format!(
            "{}&max_commits_scanned=1",
            initial_uri(&fx.gen_b, TARGET, None)
        ),
    )
    .unwrap();
    assert_eq!(status, 400, "{error}");
    assert_eq!(error["code"], "bad_request");
    let (status, error) = http_get(port, &initial_uri(&fx.gen_b, TARGET, Some(0))).unwrap();
    assert_eq!(status, 400, "{error}");
    assert_eq!(error["code"], "bad_request");
    let (status, error) = http_get(port, &initial_uri(&fx.gen_c, TARGET, Some(1))).unwrap();
    assert_eq!(status, 409, "{error}");
    assert_eq!(error["code"], "snapshot_mismatch");
    assert!(
        trace_file_builtin_lines(&trace_path).is_empty(),
        "HEAD/parameter/wrong-pin errors must not start history Git work"
    );

    // Retained B agreed with #95 for one-entry pages. After page 1, publish a
    // new generation, move CURRENT, advance HEAD and dirty the worktree; the
    // pinned session and server must still read only B.
    let expected_one = library_pages(
        &fx.repo,
        &fx.manifest_b,
        TARGET,
        DirectoryHistorySessionOptions::default(),
        1,
    );
    assert!(expected_one.len() >= 2);
    let mut token: Option<String> = None;
    let mut after_git = BTreeMap::new();
    let mut after_repo = BTreeMap::new();
    for (index, expected) in expected_one.iter().enumerate() {
        let uri = match &token {
            Some(token) => token_uri(token),
            None => initial_uri(&fx.gen_b, TARGET, Some(1)),
        };
        let (status, body) = http_get(port, &uri).unwrap();
        assert_eq!(status, 200, "page1x {index}: {body}");
        let next_token = body["next_page_token"].as_str().map(str::to_string);
        assert_eq!(next_token.is_some(), expected.has_next);
        assert_eq!(
            body,
            expected_page_json(expected, &fx.gen_b, next_token.as_deref()),
            "page1x {index}"
        );
        token = next_token;
        if index == 0 {
            write(&fx.repo, "other_after_b.txt", "after pinned B\n");
            let newer = commit_all(&fx.repo, "later commit D after page 1");
            let (gen_d, _manifest_d) = build_generation(&fx.repo, &fx.index);
            assert_ne!(gen_d, fx.gen_b);
            assert_eq!(
                fs::read_to_string(fx.index.join("CURRENT")).unwrap().trim(),
                gen_d
            );
            assert_eq!(git(&fx.repo, &["rev-parse", "HEAD"]), newer);
            write(&fx.repo, &format!("{TARGET}/dirty.txt"), "dirty\n");
            write(&fx.repo, "untracked.txt", "untracked\n");
            after_git = tree_snapshot(&fx.repo.join(".git"));
            after_repo = tree_snapshot(&fx.repo);
            let (status, caps) = http_get(port, "/api/v1/capabilities").unwrap();
            assert_eq!(status, 200, "{caps}");
            assert_eq!(caps["snapshot_id"], fx.gen_b);
        }
    }
    assert!(token.is_none());
    let expected_b_one_shot = directory_first_parent_history_for_snapshot(
        &fx.repo,
        &fx.manifest_b,
        TARGET,
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    let expected_b_entries = serde_json::to_value(&expected_b_one_shot.entries).unwrap();
    let hit_commits: Vec<String> = expected_one
        .iter()
        .flat_map(|page| page.entries.iter().map(|entry| entry.commit.clone()))
        .collect();
    assert_eq!(
        hit_commits.len(),
        expected_b_entries.as_array().unwrap().len()
    );

    // GIT_TRACE proof: the whole page_size=1 session opened the pinned commit
    // once, used exactly one rev-list, bounded per-commit ls-tree lookups with
    // no re-query, and read commit metadata only for matching commits.
    let trace = fs::read_to_string(&trace_path).unwrap_or_default();
    let lines = builtin_command_lines(&trace);
    let rev_lists = trace_command_lines(&lines, "rev-list");
    assert_eq!(
        rev_lists.len(),
        1,
        "one rev-list for whole session: {trace}"
    );
    assert!(rev_lists[0].contains("--first-parent"));
    assert!(rev_lists[0].contains("--max-count=257"));
    assert!(rev_lists[0].contains(expected_one[0].recorded_commit.as_str()));
    let sequence = git(
        &fx.repo,
        &[
            "rev-list",
            "--first-parent",
            expected_one[0].recorded_commit.as_str(),
        ],
    );
    let commits: Vec<&str> = sequence
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let ls_trees = trace_command_lines(&lines, "ls-tree");
    assert!(!ls_trees.is_empty());
    assert!(
        ls_trees.len() <= commits.len(),
        "bounded tree lookups, got {} for {} commits: {trace}",
        ls_trees.len(),
        commits.len()
    );
    for line in &ls_trees {
        assert!(line.contains(" ls-tree -z "));
        assert!(!line.contains(" -r "));
    }
    for commit in &commits {
        let count = ls_trees.iter().filter(|line| line.contains(commit)).count();
        assert!(
            count <= 1,
            "commit {commit} ls-tree inspected {count} times: {trace}"
        );
    }
    let cat_files = trace_command_lines(&lines, "cat-file");
    let commit_metadata_reads = cat_files
        .iter()
        .filter(|line| line.contains(" cat-file commit "))
        .count();
    assert_eq!(commit_metadata_reads, hit_commits.len(), "{trace}");
    for commit in &hit_commits {
        assert_eq!(
            cat_files
                .iter()
                .filter(|line| line.contains(commit))
                .filter(|line| line.contains(" cat-file commit "))
                .count(),
            1,
            "hit commit {commit} metadata read once"
        );
    }
    for commit in &commits {
        if !hit_commits.iter().any(|hit| hit == commit) {
            assert_eq!(
                cat_files
                    .iter()
                    .filter(|line| line.contains(commit))
                    .filter(|line| line.contains(" cat-file commit "))
                    .count(),
                0,
                "non-hit commit {commit} must not read metadata"
            );
        }
    }
    let type_checks = cat_files
        .iter()
        .filter(|line| line.contains(" cat-file -t "))
        .count();
    assert!(
        type_checks >= 2 && type_checks <= 1 + ls_trees.len(),
        "{trace}"
    );
    assert!(!lines
        .iter()
        .any(|line| line.contains("cat-file blob") || line.contains("cat-file -p")));
    assert!(trace_command_lines(&lines, "diff-tree").is_empty());
    assert!(trace_command_lines(&lines, "diff").is_empty());
    assert!(trace_command_lines(&lines, "blame").is_empty());
    assert!(trace_command_lines(&lines, "fetch").is_empty());
    assert!(trace_command_lines(&lines, "checkout").is_empty());
    assert!(trace_command_lines(&lines, "status").is_empty());
    assert!(!trace.contains("rev-parse HEAD"), "{trace}");

    // Multi-entry pages also match the fixed-SHA #95 library oracle exactly.
    let rev_before_multi = trace_command_lines(&builtin_command_lines(&trace), "rev-list").len();
    let expected_multi = library_pages(
        &fx.repo,
        &fx.manifest_b,
        TARGET,
        DirectoryHistorySessionOptions::default(),
        2,
    );
    assert!(expected_multi.len() >= 2);
    let multi_bodies = assert_complete_http_session(port, &fx.gen_b, TARGET, 2, &expected_multi);
    let multi_entries: Vec<Value> = multi_bodies
        .iter()
        .flat_map(|body| body["entries"].as_array().unwrap().iter().cloned())
        .collect();
    assert_eq!(Value::Array(multi_entries), expected_b_entries.clone());
    let trace_after_multi = fs::read_to_string(&trace_path).unwrap_or_default();
    let rev_after_multi =
        trace_command_lines(&builtin_command_lines(&trace_after_multi), "rev-list").len();
    assert_eq!(
        rev_after_multi,
        rev_before_multi + 1,
        "each opened session uses exactly one rev-list"
    );

    // Existing #93 one-shot HTTP route is unchanged and remains pinned to B
    // even after CURRENT moved to D and the worktree is dirty.
    let (status, one_shot) = http_get(port, &directory_uri(&fx.gen_b, TARGET)).unwrap();
    assert_eq!(status, 200, "{one_shot}");
    assert_eq!(one_shot["snapshot_id"], fx.gen_b);
    assert_eq!(one_shot["entries"], expected_b_entries);
    assert_eq!(one_shot["complete"], true);
    for wrong in [fx.gen_a.as_str(), fx.gen_c.as_str(), "gen-missing"] {
        let (status, error) = http_get(port, &initial_uri(wrong, TARGET, Some(1))).unwrap();
        assert_eq!(status, 409, "{wrong}: {error}");
        assert_eq!(error["code"], "snapshot_mismatch");
    }

    // Create one active session, stop the server, then restart it on CURRENT
    // D: the old opaque token is explicitly 410 unavailable (no fallback or
    // reopen), while a fresh session on the restarted CURRENT pin works.
    let (status, active) = http_get(port, &initial_uri(&fx.gen_b, TARGET, Some(1))).unwrap();
    assert_eq!(status, 200, "{active}");
    let old_restart_token = active["next_page_token"].as_str().unwrap().to_string();
    drop(server);

    // Read CURRENT D manifest before restarting (the generation was built
    // after the post-page-1 commit and before the dirty worktree writes).
    let new_pin = fs::read_to_string(fx.index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(new_pin, fx.gen_b);
    let new_manifest: Value = serde_json::from_slice(
        &fs::read(
            fx.index
                .join("generations")
                .join(&new_pin)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let restart_port = free_port();
    let restarted = start_server(
        binary,
        &fx.index,
        &fx.repo,
        restart_port,
        &["--directory-history-pages"],
        "127.0.0.1",
        None,
    );
    let (status, error) = http_get(restart_port, &token_uri(&old_restart_token)).unwrap();
    assert_eq!(status, 410, "{error}");
    assert_eq!(error["code"], "directory_history_page_unavailable");
    assert_eq!(error["retryable"], false);
    let (status, caps) = http_get(restart_port, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["snapshot_id"], new_pin);
    let expected_new = library_pages(
        &fx.repo,
        &new_manifest,
        TARGET,
        DirectoryHistorySessionOptions::default(),
        1,
    );
    let (status, fresh) = http_get(restart_port, &initial_uri(&new_pin, TARGET, Some(1))).unwrap();
    assert_eq!(status, 200, "{fresh}");
    let fresh_token = fresh["next_page_token"].as_str().map(str::to_string);
    assert_eq!(
        fresh,
        expected_page_json(&expected_new[0], &new_pin, fresh_token.as_deref())
    );
    assert_eq!(fresh["snapshot_id"], new_pin);
    assert_eq!(fresh_token.is_some(), expected_new[0].has_next);
    assert_eq!(tree_snapshot(&fx.repo.join(".git")), after_git);
    assert_eq!(tree_snapshot(&fx.repo), after_repo);
    assert!(!fx.repo.join(".git").join("index.lock").exists());
    // Keep the merged fixture oracle exercised for pin identity consistency.
    assert!(!fx.merge.is_empty());
    assert!(fx.manifest_a["source_revision"]["commit"]
        .as_str()
        .is_some());
    drop(restarted);
}

#[test]
fn cli_serve_directory_history_pages_shallow_missing_tree_and_cross_type_tokens_real_tcp() {
    let binary = env!("CARGO_BIN_EXE_xref");
    let tmp = tempfile::tempdir().unwrap();

    // Cross-type tokens over real TCP with both opt-in routes enabled.
    let fx = fixture();
    let port = free_port();
    let server = start_server(
        binary,
        &fx.index,
        &fx.repo,
        port,
        &["--directory-history-pages", "--file-history-pages"],
        "127.0.0.1",
        None,
    );
    let (status, caps) = http_get(port, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["directory_history_pages"], true);
    assert_eq!(caps["features"]["file_history_pages"], true);
    let expected_file = library_file_pages(&fx.repo, &fx.manifest_c, "other.txt", 1);
    assert!(expected_file.len() >= 2);
    let (status, file_page1) =
        http_get(port, &file_initial_uri(&fx.gen_c, "other.txt", 1)).unwrap();
    assert_eq!(status, 200, "{file_page1}");
    let file_token = file_page1["next_page_token"].as_str().unwrap().to_string();
    assert!(file_token.starts_with("fhp1:"));
    let (status, error) = http_get(port, &token_uri(&file_token)).unwrap();
    assert_eq!(status, 409, "{error}");
    assert_eq!(error["code"], "directory_history_page_mismatch");
    assert_eq!(error["retryable"], false);
    let (status, file_page2) = http_get(port, &file_token_uri(&file_token)).unwrap();
    assert_eq!(status, 200, "{file_page2}");
    let file_next = file_page2["next_page_token"].as_str().map(str::to_string);
    assert_eq!(
        file_page2,
        expected_file_page_json(&expected_file[1], &fx.gen_c, file_next.as_deref())
    );

    let expected_dir = library_pages(
        &fx.repo,
        &fx.manifest_c,
        TARGET,
        DirectoryHistorySessionOptions::default(),
        1,
    );
    let (status, dir_page1) = http_get(port, &initial_uri(&fx.gen_c, TARGET, Some(1))).unwrap();
    assert_eq!(status, 200, "{dir_page1}");
    let dir_token = dir_page1["next_page_token"].as_str().unwrap().to_string();
    assert!(dir_token.starts_with("dhp1:"));
    let (status, error) = http_get(port, &file_token_uri(&dir_token)).unwrap();
    assert_eq!(status, 409, "{error}");
    assert_eq!(error["code"], "file_history_page_mismatch");
    assert_eq!(error["retryable"], false);
    let (status, dir_page2) = http_get(port, &token_uri(&dir_token)).unwrap();
    assert_eq!(status, 200, "{dir_page2}");
    let dir_next = dir_page2["next_page_token"].as_str().map(str::to_string);
    assert_eq!(
        dir_page2,
        expected_page_json(&expected_dir[1], &fx.gen_c, dir_next.as_deref())
    );
    drop(server);

    // Shallow repository partial pages over real TCP; every page has explicit
    // shallow_repository and no page ever claims complete.
    let shallow_repo = tmp.path().join("shallow-repo");
    let shallow_index = tmp.path().join("shallow-index");
    init_repo(&shallow_repo);
    write(&shallow_repo, "src/area/a.txt", "v0\n");
    let _s1 = commit_all(&shallow_repo, "s1 root add area");
    write(&shallow_repo, "src/area/a.txt", "v1\n");
    let boundary = commit_all(&shallow_repo, "s2 boundary edit area");
    write(&shallow_repo, "other.txt", "other\n");
    let _s3 = commit_all(&shallow_repo, "s3 edit other");
    write(&shallow_repo, "src/area/a.txt", "v2\n");
    let _s4 = commit_all(&shallow_repo, "s4 head edit area");
    fs::write(
        shallow_repo.join(".git").join("shallow"),
        format!("{boundary}\n"),
    )
    .unwrap();
    let (shallow_gen, shallow_manifest) = build_generation(&shallow_repo, &shallow_index);
    let expected_shallow = library_pages(
        &shallow_repo,
        &shallow_manifest,
        "src/area",
        DirectoryHistorySessionOptions::default(),
        1,
    );
    assert!(expected_shallow.len() >= 2);
    for page in &expected_shallow {
        assert!(page.shallow);
        assert!(!page.complete);
        assert!(!page.truncated);
        assert_eq!(
            page.incomplete_reasons
                .iter()
                .map(|reason| reason.as_str())
                .collect::<Vec<_>>(),
            vec!["shallow_repository"]
        );
    }
    let shallow_port = free_port();
    let shallow_server = start_server(
        binary,
        &shallow_index,
        &shallow_repo,
        shallow_port,
        &["--directory-history-pages"],
        "127.0.0.1",
        None,
    );
    let shallow_bodies =
        assert_complete_http_session(shallow_port, &shallow_gen, "src/area", 1, &expected_shallow);
    for body in &shallow_bodies {
        assert_eq!(body["shallow"], true);
        assert_eq!(body["complete"], false);
        assert_eq!(body["truncated"], false);
        assert_eq!(body["incomplete_reasons"], json!(["shallow_repository"]));
    }
    assert_eq!(
        shallow_bodies.last().unwrap()["next_page_token"],
        Value::Null
    );
    drop(shallow_server);

    // Missing parent tree during a later page over real TCP: typed 409, no
    // empty success, session cleaned; replay returns 410 even after restoring
    // the object; a fresh request succeeds completely.
    let missing_repo = tmp.path().join("missing-parent-repo");
    let missing_index = tmp.path().join("missing-parent-index");
    init_repo(&missing_repo);
    let mut commits = Vec::new();
    for version in 0..4 {
        write(&missing_repo, "area/a.txt", &format!("v{version}\n"));
        commits.push(commit_all(&missing_repo, &format!("hit {version}")));
    }
    let (missing_gen, missing_manifest) = build_generation(&missing_repo, &missing_index);
    let expected_missing = library_pages(
        &missing_repo,
        &missing_manifest,
        "area",
        DirectoryHistorySessionOptions::default(),
        1,
    );
    let missing_port = free_port();
    let missing_server = start_server(
        binary,
        &missing_index,
        &missing_repo,
        missing_port,
        &["--directory-history-pages"],
        "127.0.0.1",
        None,
    );
    let (status, first) =
        http_get(missing_port, &initial_uri(&missing_gen, "area", Some(1))).unwrap();
    assert_eq!(status, 200, "{first}");
    let token1 = first["next_page_token"].as_str().unwrap().to_string();
    assert_eq!(
        first,
        expected_page_json(&expected_missing[0], &missing_gen, Some(&token1))
    );
    let second_tree = git(
        &missing_repo,
        &["rev-parse", &format!("{}:area", commits[1])],
    );
    let second_tree_object = missing_repo
        .join(".git")
        .join("objects")
        .join(&second_tree[..2])
        .join(&second_tree[2..]);
    assert!(second_tree_object.is_file());
    let saved = fs::read(&second_tree_object).unwrap();
    fs::remove_file(&second_tree_object).unwrap();
    let (status, error) = http_get(missing_port, &token_uri(&token1)).unwrap();
    assert_eq!(status, 409, "{error}");
    assert_eq!(error["code"], "history_object_missing");
    assert_eq!(error["retryable"], false);
    assert!(error.get("entries").is_none());
    assert!(error.get("complete").is_none());
    fs::write(&second_tree_object, saved).unwrap();
    for _ in 0..2 {
        let (status, error) = http_get(missing_port, &token_uri(&token1)).unwrap();
        assert_eq!(status, 410, "{error}");
        assert_eq!(error["code"], "directory_history_page_unavailable");
    }
    let (status, fresh) =
        http_get(missing_port, &initial_uri(&missing_gen, "area", Some(100))).unwrap();
    assert_eq!(status, 200, "{fresh}");
    assert_eq!(fresh["complete"], true);
    assert_eq!(fresh["entries"].as_array().unwrap().len(), 4);
    assert_eq!(fresh["next_page_token"], Value::Null);
    drop(missing_server);
}
