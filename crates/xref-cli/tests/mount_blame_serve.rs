//! #285 real `xref serve --mount-blame-root` CLI subprocess + loopback TCP
//! tests. Complements #283 embedding HTTP tests by proving the actual CLI
//! parses/validates explicit independent authorization mappings, enforces
//! loopback before index load, wires #283's route/config without changing
//! HTTP semantics, and preserves existing flags/history behavior.

use std::collections::BTreeMap;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use xref_index::history::{
    pinned_mount_file_blame_for_snapshot, AuthorizedMountRoot, BlameIncompleteReason,
    FileBlameLine, FileBlameOptions, MountFileBlame,
};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::Searcher;

const MOUNT_ONE: &str = "mount-one";
const MOUNT_TWO: &str = "mount-two";
const MOUNT_A: &str = "a";
const MOUNT_A2: &str = "a2";
const MOUNT_SAME_A: &str = "mount-same-a";
const MOUNT_SAME_B: &str = "mount-same-b";
const MOUNT_UNMAPPED: &str = "unmapped";
const SAME_PATH: &str = "src/same.c";
const SPECIAL_PATH: &str = "src/中文 空格+a+%2B.c";
const CRLF_PATH: &str = "src/crlf 行.c";
const RENAME_OLD: &str = "src/old name.c";
const RENAME_NEW: &str = "src/new name.c";

static SERVER_TEST_LOCK: Mutex<()> = Mutex::new(());

fn write_bytes(root: &Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn write(root: &Path, rel: &str, content: &str) {
    write_bytes(root, rel, content.as_bytes());
}

fn git_output(root: &Path, args: &[&str]) -> Vec<u8> {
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

fn git(root: &Path, args: &[&str]) -> String {
    String::from_utf8_lossy(&git_output(root, args))
        .trim()
        .to_string()
}

fn init_repo(root: &Path, name: &str, email: &str) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", email]);
    git(root, &["config", "user.name", name]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.precomposeunicode", "false"]);
    git(root, &["config", "core.ignorecase", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn current_generation(index: &Path) -> String {
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn build_generation(root: &Path, index: &Path) -> (String, Value) {
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    let generation = current_generation(index);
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

fn mount_commit(manifest: &Value, mount: &str) -> String {
    manifest["workspace_repositories"]["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["mount"] == mount)
        .unwrap()["source_revision"]["commit"]
        .as_str()
        .unwrap()
        .to_string()
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn decode_chunked(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(line_end) = find_subsequence(data, b"\r\n") else {
            return out;
        };
        let line = std::str::from_utf8(&data[..line_end]).unwrap_or("");
        let Ok(size) = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)
        else {
            return out;
        };
        data = &data[line_end + 2..];
        if size == 0 || data.len() < size + 2 {
            return out;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

fn raw_http_on(
    connect_host: &str,
    port: u16,
    method: &str,
    path: &str,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let connect_ip: IpAddr = connect_host.parse().unwrap();
    let mut stream = TcpStream::connect(SocketAddr::new(connect_ip, port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let host_header = if connect_host.contains(':') {
        format!("[{connect_host}]:{port}")
    } else {
        format!("{connect_host}:{port}")
    };
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host_header}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).unwrap();
    stream.flush().unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let header_end = find_subsequence(&raw, b"\r\n\r\n").expect("HTTP headers");
    let headers_text = std::str::from_utf8(&raw[..header_end]).unwrap();
    let status = headers_text
        .split("\r\n")
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .expect("HTTP status");
    let mut headers = Vec::new();
    let mut chunked = false;
    let mut content_length = None;
    for line in headers_text.split("\r\n").skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim().to_string();
            if name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
            if name == "content-length" {
                content_length = value.parse::<usize>().ok();
            }
            headers.push((name, value));
        }
    }
    let mut body = raw[header_end + 4..].to_vec();
    if method != "HEAD" {
        if chunked {
            body = decode_chunked(&body);
        } else if let Some(length) = content_length {
            body.truncate(length.min(body.len()));
        }
    }
    (status, headers, body)
}

fn raw_http(port: u16, method: &str, path: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
    raw_http_on("127.0.0.1", port, method, path)
}

fn raw_http_with_headers(
    port: u16,
    method: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n"
    );
    for (name, value) in extra_headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).unwrap();
    stream.flush().unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let header_end = find_subsequence(&raw, b"\r\n\r\n").expect("HTTP headers");
    let headers_text = std::str::from_utf8(&raw[..header_end]).unwrap();
    let status = headers_text
        .split("\r\n")
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .expect("HTTP status");
    let mut headers = Vec::new();
    let mut chunked = false;
    let mut content_length = None;
    for line in headers_text.split("\r\n").skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim().to_string();
            if name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
            if name == "content-length" {
                content_length = value.parse::<usize>().ok();
            }
            headers.push((name, value));
        }
    }
    let mut body = raw[header_end + 4..].to_vec();
    if method != "HEAD" {
        if chunked {
            body = decode_chunked(&body);
        } else if let Some(length) = content_length {
            body.truncate(length.min(body.len()));
        }
    }
    (status, headers, body)
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn get_json(port: u16, path: &str) -> (u16, Vec<(String, String)>, Value) {
    let (status, headers, body) = raw_http(port, "GET", path);
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body)
            .unwrap_or_else(|e| panic!("invalid JSON ({e}): {}", String::from_utf8_lossy(&body)))
    };
    (status, headers, value)
}

fn get_json_on(connect_host: &str, port: u16, path: &str) -> (u16, Vec<(String, String)>, Value) {
    let (status, headers, body) = raw_http_on(connect_host, port, "GET", path);
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body)
            .unwrap_or_else(|e| panic!("invalid JSON ({e}): {}", String::from_utf8_lossy(&body)))
    };
    (status, headers, value)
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

fn blame_uri(pin: &str, path: &str, start: usize, end: usize) -> String {
    format!(
        "/api/v1/file/mount-blame?snapshot_id={}&path={}&start_line={start}&end_line={end}",
        query_encode(pin),
        query_encode(path)
    )
}

fn history_uri(pin: &str, path: &str) -> String {
    format!(
        "/api/v1/file/mount-history?snapshot_id={}&path={}",
        query_encode(pin),
        query_encode(path)
    )
}

fn free_port() -> u16 {
    let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let listener = std::net::TcpListener::bind(addr).unwrap();
    listener.local_addr().unwrap().port()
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

fn start_server_on(
    binary: &str,
    args: &[String],
    bind: &str,
    port: u16,
    trace: Option<&Path>,
) -> (Server, u16) {
    let mut command = Command::new(binary);
    command
        .arg("serve")
        .args(args)
        .args(["--bind", bind, "-p", &port.to_string()]);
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
        let bind_ip: IpAddr = bind.parse().unwrap();
        let last_probe = if TcpStream::connect(SocketAddr::new(bind_ip, port)).is_err() {
            format!("connect refused on {bind}:{port}")
        } else {
            let (status, _headers, body) = get_json_on(bind, port, "/api/v1/health");
            if status == 200 && body["ready"] == true {
                return (server, port);
            }
            format!("health {status} {body}")
        };
        assert!(
            Instant::now() < deadline,
            "xref serve did not become healthy: {last_probe}"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn start_server(binary: &str, args: &[String], port: u16, trace: Option<&Path>) -> (Server, u16) {
    start_server_on(binary, args, "127.0.0.1", port, trace)
}

/// Start a server and wait for its listening banner rather than connecting:
/// used for IPv6 loopback on hosts/sandboxes where outbound IPv6 loopback
/// sockets may be policy-blocked even though the server bound/listened.
#[allow(clippy::too_many_arguments)]
fn start_server_listening(
    binary: &str,
    args: &[String],
    bind: &str,
    port: u16,
    trace: Option<&Path>,
) -> (Server, String) {
    let mut command = Command::new(binary);
    command
        .arg("serve")
        .args(args)
        .args(["--bind", bind, "-p", &port.to_string()])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(trace) = trace {
        command.env("GIT_TRACE", trace);
    }
    let mut child = command.spawn().expect("spawn xref serve");
    let stdout = child.stdout.take().unwrap();
    let (line_tx, line_rx) = std::sync::mpsc::channel::<String>();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if line_tx.send(line).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            panic!("xref serve exited early: {status}");
        }
        match line_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(line) if line.contains("OpenXref listening on") => {
                return (Server(Some(child)), line)
            }
            Ok(_) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("xref serve stdout closed before listening banner");
            }
        }
        assert!(
            Instant::now() < deadline,
            "xref serve did not report listening on {bind}:{port}"
        );
    }
}

fn wait_cli_failure(binary: &str, args: &[String], expected: &[&str]) -> String {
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
                panic!("xref serve did not exit within bound: {args:?}");
            }
            None => thread::sleep(Duration::from_millis(25)),
        }
    };
    assert!(!status.success(), "startup must fail: {args:?}");
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    for needle in expected {
        assert!(
            stderr.contains(needle),
            "expected stderr containing {needle:?}, got: {stderr}"
        );
    }
    stderr
}

fn tree_fingerprint(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => panic!("read_dir {}: {error}", dir.display()),
        };
        for entry in entries {
            let entry = entry.unwrap();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name == ".reader-leases" || name.ends_with("-wal") || name.ends_with("-shm") {
                continue;
            }
            let path = entry.path();
            let file_type = entry.file_type().unwrap();
            assert!(!file_type.is_symlink(), "unexpected symlink: {path:?}");
            let rel = path.strip_prefix(root).unwrap().to_string_lossy();
            let rel = rel.replace('\\', "/");
            if file_type.is_dir() {
                out.insert(format!("{rel}/"), "dir".to_string());
                walk(root, &path, out);
            } else {
                let bytes = fs::read(&path).unwrap();
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                bytes.hash(&mut hasher);
                out.insert(rel, format!("{:016x}:{}", hasher.finish(), bytes.len()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OracleBlame {
    lines: Vec<FileBlameLine>,
    stdout_bytes: usize,
}

fn oracle_blame(repo: &Path, commit: &str, path: &str, start: usize, end: usize) -> OracleBlame {
    let range = format!("{start},{end}");
    let output = git_output(
        repo,
        &[
            "-c",
            "core.quotePath=false",
            "blame",
            "--line-porcelain",
            "-L",
            &range,
            commit,
            "--",
            path,
        ],
    );
    let stdout_bytes = output.len();
    let mut lines = Vec::new();
    let mut pending: Option<(String, usize, usize, Option<String>)> = None;
    for raw_line in output.split_inclusive(|byte| *byte == b'\n') {
        let without_newline = raw_line.strip_suffix(b"\n").unwrap_or(raw_line);
        let text = String::from_utf8_lossy(without_newline);
        if text.starts_with('\t') {
            let (commit_id, original_line, line_number, filename) =
                pending.take().expect("content line must follow header");
            let source_path = filename.expect("filename metadata before content");
            lines.push(FileBlameLine {
                line_number,
                commit: commit_id,
                source_path,
                original_line,
            });
        } else if let Some(record) = pending.as_mut() {
            if let Some(filename) = text.strip_prefix("filename ") {
                record.3 = Some(filename.to_string());
            }
        } else if let Some(first) = text.split(' ').next() {
            if (first.len() == 40 || first.len() == 64)
                && first.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                let fields: Vec<&str> = text.split_whitespace().collect();
                assert!(fields.len() == 3 || fields.len() == 4, "{text:?}");
                pending = Some((
                    fields[0].to_ascii_lowercase(),
                    fields[1].parse().unwrap(),
                    fields[2].parse().unwrap(),
                    None,
                ));
            }
        }
    }
    assert!(pending.is_none());
    OracleBlame {
        lines,
        stdout_bytes,
    }
}

fn raw_blob(repo: &Path, commit: &str, path: &str) -> Vec<u8> {
    git_output(repo, &["show", &format!("{commit}:{path}")])
}

fn library_blame_json(result: &MountFileBlame) -> Value {
    let blame = &result.blame;
    json!({
        "snapshot_id": result.snapshot.snapshot_id,
        "mount": result.mount,
        "project_name": result.project_name,
        "recorded_commit": result.recorded_commit,
        "workspace_path": result.workspace_path,
        "repo_relative_path": result.repo_relative_path,
        "start_line": blame.start_line,
        "end_line": blame.end_line,
        "max_lines": blame.max_lines,
        "max_output_bytes": blame.max_output_bytes,
        "timeout_ms": blame.timeout_ms,
        "lines": blame.lines.iter().map(|line| json!({
            "line_number": line.line_number,
            "commit": line.commit,
            "source_path": line.source_path,
            "original_line": line.original_line,
        })).collect::<Vec<_>>(),
        "output_bytes": blame.output_bytes,
        "complete": blame.complete,
        "truncated": blame.truncated,
        "shallow": blame.shallow,
        "moves_copies_followed": blame.moves_copies_followed,
        "attribution_note": blame.attribution_note,
        "incomplete_reasons": blame.incomplete_reasons.iter().map(BlameIncompleteReason::as_str).collect::<Vec<_>>(),
    })
}

const MOUNT_BLAME_RESPONSE_KEYS: [&str; 19] = [
    "snapshot_id",
    "mount",
    "project_name",
    "recorded_commit",
    "workspace_path",
    "repo_relative_path",
    "start_line",
    "end_line",
    "max_lines",
    "max_output_bytes",
    "timeout_ms",
    "lines",
    "output_bytes",
    "complete",
    "truncated",
    "shallow",
    "moves_copies_followed",
    "attribution_note",
    "incomplete_reasons",
];

fn assert_closed_blame_response(body: &Value) {
    let object = body.as_object().expect("response must be an object");
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let mut expected = MOUNT_BLAME_RESPONSE_KEYS.to_vec();
    expected.sort_unstable();
    assert_eq!(keys, expected, "unexpected mount-blame fields: {body}");
    for forbidden in [
        "path",
        "root",
        "source_root",
        "source_revision",
        "workspace_repositories",
        "snapshot",
        "authorization",
        "repository",
    ] {
        assert!(
            body.get(forbidden).is_none(),
            "leaked field {forbidden}: {body}"
        );
    }
    assert_eq!(body["max_lines"], 200);
    assert_eq!(body["max_output_bytes"], 262_144);
    assert_eq!(body["timeout_ms"], 5_000);
    assert_eq!(body["moves_copies_followed"], false);
}

fn collect_strings<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::String(text) => out.push(text),
        Value::Array(items) => {
            for item in items {
                collect_strings(item, out);
            }
        }
        Value::Object(map) => {
            for item in map.values() {
                collect_strings(item, out);
            }
        }
        _ => {}
    }
}

fn assert_no_path_leak(value: &Value, forbidden: &[PathBuf]) {
    let mut strings = Vec::new();
    collect_strings(value, &mut strings);
    for path in forbidden {
        let mut variants = Vec::new();
        let display = path.to_string_lossy().to_string();
        variants.push(display.clone());
        variants.push(display.replace('\\', "/"));
        variants.push(display.replace('/', "\\"));
        if let Ok(canon) = fs::canonicalize(path) {
            let canon_display = canon.to_string_lossy().to_string();
            variants.push(canon_display.clone());
            variants.push(canon_display.replace('\\', "/"));
            variants.push(canon_display.replace('/', "\\"));
        }
        for variant in variants {
            if variant.is_empty() {
                continue;
            }
            for text in &strings {
                assert!(
                    !text.contains(&variant),
                    "response leaked local path {variant:?} in {text:?}"
                );
            }
        }
    }
    for text in &strings {
        let lower = text.to_ascii_lowercase();
        for fragment in [
            "fatal:",
            "not a git repository",
            "usage: git",
            "no such file or directory",
        ] {
            assert!(
                !lower.contains(fragment),
                "response leaked git stderr fragment {fragment:?} in {text:?}"
            );
        }
    }
}

fn assert_typed_error(value: &Value, expected_code: &str, forbidden: &[PathBuf]) {
    let object = value.as_object().expect("error must be an object");
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, vec!["code", "error", "retryable"], "{value}");
    assert_eq!(value["code"], expected_code, "{value}");
    assert_eq!(value["retryable"], false, "{value}");
    assert!(value["error"].as_str().is_some_and(|m| !m.is_empty()));
    assert!(value.get("lines").is_none(), "{value}");
    assert!(value.get("entries").is_none(), "{value}");
    assert_no_path_leak(value, forbidden);
}

fn command_count(trace: &str, command: &str) -> usize {
    let marker = format!(" {command} ");
    trace
        .lines()
        .filter(|line| line.contains("trace: built-in: git ") && line.contains(&marker))
        .count()
}

fn assert_read_only_trace(trace: &str) {
    for forbidden in [
        "status",
        "checkout",
        "switch",
        "fetch",
        "pull",
        "push",
        "reset",
        "clean",
        "repack",
        "pack-objects",
        "worktree",
        "stash",
        "gc",
        "commit",
        "add",
        "merge",
        "branch",
        "tag",
        "rev-list",
        "diff-tree",
        "show",
        "log",
    ] {
        assert_eq!(
            command_count(trace, forbidden),
            0,
            "mount-blame must not run `git {forbidden}`:\n{trace}"
        );
    }
    assert!(!trace.to_ascii_lowercase().contains("git-remote-"));
    assert!(!trace.contains("cat-file -p"));
    assert!(!trace.contains("rev-parse HEAD"));
    assert!(!trace.contains("rev-parse --verify HEAD"));
    assert!(command_count(trace, "blame") > 0, "{trace}");
}

struct BlameFixture {
    _tmp: tempfile::TempDir,
    workspace: PathBuf,
    index: PathBuf,
    mount_one: PathBuf,
    mount_two: PathBuf,
    mount_a: PathBuf,
    mount_a2: PathBuf,
    mount_same_a: PathBuf,
    mount_same_b: PathBuf,
    mount_unmapped: PathBuf,
    gen_a: String,
    gen_b: String,
    one_a: String,
    one_b: String,
    two_a: String,
    two_b: String,
    a_b: String,
    a2_b: String,
    same_commit: String,
}

impl BlameFixture {
    fn authorized(&self) -> Vec<AuthorizedMountRoot> {
        vec![
            AuthorizedMountRoot {
                mount: MOUNT_ONE.to_string(),
                repo_root: self.mount_one.clone(),
            },
            AuthorizedMountRoot {
                mount: MOUNT_TWO.to_string(),
                repo_root: self.mount_two.clone(),
            },
            AuthorizedMountRoot {
                mount: MOUNT_A.to_string(),
                repo_root: self.mount_a.clone(),
            },
            AuthorizedMountRoot {
                mount: MOUNT_A2.to_string(),
                repo_root: self.mount_a2.clone(),
            },
            AuthorizedMountRoot {
                mount: MOUNT_SAME_A.to_string(),
                repo_root: self.mount_same_a.clone(),
            },
            AuthorizedMountRoot {
                mount: MOUNT_SAME_B.to_string(),
                repo_root: self.mount_same_b.clone(),
            },
        ]
    }

    fn mapping_specs(&self, roots: &[AuthorizedMountRoot]) -> Vec<String> {
        roots
            .iter()
            .map(|entry| format!("{}={}", entry.mount, entry.repo_root.to_string_lossy()))
            .collect()
    }

    fn forbidden_paths(&self) -> Vec<PathBuf> {
        vec![
            self._tmp.path().to_path_buf(),
            self.workspace.clone(),
            self.index.clone(),
            self.mount_one.clone(),
            self.mount_two.clone(),
            self.mount_a.clone(),
            self.mount_a2.clone(),
            self.mount_same_a.clone(),
            self.mount_same_b.clone(),
            self.mount_unmapped.clone(),
        ]
    }

    fn searcher(&self, generation: &str) -> Searcher {
        Searcher::open_generation(&self.workspace, &self.index, generation).unwrap()
    }
}

fn fixture() -> BlameFixture {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("workspace 空格=等号");
    let index = tmp.path().join("index 目录=索引 中文");
    fs::create_dir_all(&workspace).unwrap();
    write(
        &workspace,
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="mount-one" revision="declared/one"/>
             <project name="shared/project" path="mount-two" revision="declared/two"/>
             <project name="shared/project" path="a" revision="declared/a"/>
             <project name="shared/project" path="a2" revision="declared/a2"/>
             <project name="same/oid" path="mount-same-a" revision="declared/same-a"/>
             <project name="same/oid" path="mount-same-b" revision="declared/same-b"/>
             <project name="unmapped/project" path="unmapped" revision="declared/unmapped"/>
           </manifest>"#,
    );

    let mount_one = workspace.join(MOUNT_ONE);
    init_repo(&mount_one, "Mount One", "one@example.test");
    write(
        &mount_one,
        SAME_PATH,
        "int shared(void) { return 1; }\nint alpha(void) { return 10; }\nint beta(void) { return 100; }\n",
    );
    write(
        &mount_one,
        SPECIAL_PATH,
        "int unicode(void) { return 1; }\nint 中文函数(void) { return 2; }\n",
    );
    write_bytes(
        &mount_one,
        CRLF_PATH,
        b"line one\r\nline two\r\nlast line without lf",
    );
    write(
        &mount_one,
        RENAME_OLD,
        "int renamed_kept(void) { return 1; }\nint renamed_edit(void) { return 2; }\n",
    );
    let one_a = commit_all(&mount_one, "mount-one A");

    let mount_two = workspace.join(MOUNT_TWO);
    init_repo(&mount_two, "Mount Two", "two@example.test");
    write(
        &mount_two,
        SAME_PATH,
        "int shared(void) { return 2; }\nint alpha(void) { return 20; }\nint beta(void) { return 200; }\n",
    );
    write(
        &mount_two,
        SPECIAL_PATH,
        "int unicode(void) { return 9; }\nint 中文函数(void) { return 8; }\n",
    );
    write_bytes(
        &mount_two,
        CRLF_PATH,
        b"two one\r\ntwo two\r\ntwo last without lf",
    );
    let two_a = commit_all(&mount_two, "mount-two A");

    let mount_a = workspace.join(MOUNT_A);
    init_repo(&mount_a, "Mount A", "a@example.test");
    write(
        &mount_a,
        SAME_PATH,
        "int a_fn(void) { return 1; }\nint a_fn_two(void) { return 2; }\n",
    );
    let a_a = commit_all(&mount_a, "a A");
    let mount_a2 = workspace.join(MOUNT_A2);
    init_repo(&mount_a2, "Mount A2", "a2@example.test");
    write(
        &mount_a2,
        SAME_PATH,
        "int a2_fn(void) { return 10; }\nint a2_fn_two(void) { return 20; }\n",
    );
    let a2_a = commit_all(&mount_a2, "a2 A");

    let same_source = tmp.path().join("same oid source 空格");
    init_repo(&same_source, "Same OID", "same@example.test");
    write(
        &same_source,
        SAME_PATH,
        "int same_oid_one(void) { return 7; }\nint same_oid_two(void) { return 8; }\n",
    );
    let _ = commit_all(&same_source, "same oid initial");
    write(
        &same_source,
        SAME_PATH,
        "int same_oid_one(void) { return 7; }\nint same_oid_two(void) { return 9; }\n",
    );
    let same_commit = commit_all(&same_source, "same oid second");
    let mount_same_a = workspace.join(MOUNT_SAME_A);
    let mount_same_b = workspace.join(MOUNT_SAME_B);
    for clone_root in [&mount_same_a, &mount_same_b] {
        git(
            &workspace,
            &[
                "clone",
                "-q",
                &same_source.to_string_lossy(),
                &clone_root.to_string_lossy(),
            ],
        );
        git(clone_root, &["config", "core.autocrlf", "false"]);
        git(clone_root, &["config", "core.precomposeunicode", "false"]);
        git(clone_root, &["config", "core.ignorecase", "false"]);
        git(clone_root, &["config", "core.quotepath", "false"]);
        git(clone_root, &["config", "commit.gpgsign", "false"]);
        git(clone_root, &["reset", "--hard", "-q", "HEAD"]);
        assert_eq!(git(clone_root, &["rev-parse", "HEAD"]), same_commit);
        assert_eq!(git(clone_root, &["status", "--porcelain"]), "");
    }

    let mount_unmapped = workspace.join(MOUNT_UNMAPPED);
    init_repo(&mount_unmapped, "Unmapped", "unmapped@example.test");
    write(
        &mount_unmapped,
        SAME_PATH,
        "int unmapped(void) { return 1; }\n",
    );
    let _ = commit_all(&mount_unmapped, "unmapped A");

    let (gen_a, manifest_a) = build_generation(&workspace, &index);
    assert_eq!(mount_commit(&manifest_a, MOUNT_ONE), one_a);
    assert_eq!(mount_commit(&manifest_a, MOUNT_TWO), two_a);
    assert_eq!(mount_commit(&manifest_a, MOUNT_A), a_a);
    assert_eq!(mount_commit(&manifest_a, MOUNT_A2), a2_a);
    assert_eq!(mount_commit(&manifest_a, MOUNT_SAME_A), same_commit);
    assert_eq!(mount_commit(&manifest_a, MOUNT_SAME_B), same_commit);

    write(
        &mount_one,
        SAME_PATH,
        "int shared(void) { return 1; }\nint alpha(void) { return 11; }\nint beta(void) { return 100; }\nint gamma(void) { return 1000; }\n",
    );
    write(
        &mount_one,
        SPECIAL_PATH,
        "int unicode(void) { return 1; }\nint 中文函数(void) { return 22; }\nint third(void) { return 3; }\n",
    );
    write_bytes(
        &mount_one,
        CRLF_PATH,
        b"line one\r\nline two edited\r\nlast line without lf",
    );
    git(&mount_one, &["mv", RENAME_OLD, RENAME_NEW]);
    write(
        &mount_one,
        RENAME_NEW,
        "int renamed_kept(void) { return 1; }\nint renamed_edit(void) { return 3; }\n",
    );
    let one_b = commit_all(&mount_one, "mount-one B");
    write(
        &mount_two,
        SAME_PATH,
        "int shared(void) { return 2; }\nint alpha(void) { return 21; }\nint beta(void) { return 200; }\nint gamma(void) { return 2000; }\n",
    );
    write(
        &mount_two,
        SPECIAL_PATH,
        "int unicode(void) { return 9; }\nint 中文函数(void) { return 88; }\nint third(void) { return 7; }\n",
    );
    write_bytes(
        &mount_two,
        CRLF_PATH,
        b"two one\r\ntwo two edited\r\ntwo last without lf",
    );
    let two_b = commit_all(&mount_two, "mount-two B");
    write(
        &mount_a,
        SAME_PATH,
        "int a_fn(void) { return 11; }\nint a_fn_two(void) { return 2; }\n",
    );
    let a_b = commit_all(&mount_a, "a B");
    write(
        &mount_a2,
        SAME_PATH,
        "int a2_fn(void) { return 11; }\nint a2_fn_two(void) { return 20; }\n",
    );
    let a2_b = commit_all(&mount_a2, "a2 B");
    let (gen_b, manifest_b) = build_generation(&workspace, &index);
    assert_ne!(gen_a, gen_b);
    assert_eq!(mount_commit(&manifest_b, MOUNT_ONE), one_b);
    assert_eq!(mount_commit(&manifest_b, MOUNT_TWO), two_b);
    assert_eq!(mount_commit(&manifest_b, MOUNT_A), a_b);
    assert_eq!(mount_commit(&manifest_b, MOUNT_A2), a2_b);

    // Advance live HEAD to C and dirty worktrees after publishing A/B.
    write(
        &mount_one,
        SAME_PATH,
        "int shared(void) { return 1; }\nint alpha(void) { return 12; }\nint beta(void) { return 100; }\nint gamma(void) { return 3000; }\n",
    );
    let _one_c = commit_all(&mount_one, "mount-one C live");
    write(
        &mount_one,
        SAME_PATH,
        "DIRTY LIVE WORKTREE MUST NOT APPEAR\n",
    );
    write(&mount_one, "untracked-live.c", "untracked\n");
    write(&mount_two, SAME_PATH, "DIRTY LIVE TWO MUST NOT APPEAR\n");

    BlameFixture {
        _tmp: tmp,
        workspace,
        index,
        mount_one,
        mount_two,
        mount_a,
        mount_a2,
        mount_same_a,
        mount_same_b,
        mount_unmapped,
        gen_a,
        gen_b,
        one_a,
        one_b,
        two_a,
        two_b,
        a_b,
        a2_b,
        same_commit,
    }
}

fn assert_capabilities(
    port: u16,
    expected_endpoints: usize,
    expected_features: usize,
    expect_history: bool,
    expect_blame: bool,
    forbidden: &[PathBuf],
) -> Value {
    let (status, _headers, caps) = get_json(port, "/api/v1/capabilities");
    assert_eq!(status, 200, "{caps}");
    assert_eq!(
        caps["endpoints"].as_array().unwrap().len(),
        expected_endpoints,
        "{caps}"
    );
    assert_eq!(
        caps["features"].as_object().unwrap().len(),
        expected_features,
        "{caps}"
    );
    assert_eq!(caps["limits"].as_object().unwrap().len(), 76);
    assert_eq!(
        caps["features"]["mount_file_history"] == json!(true),
        expect_history,
        "{caps}"
    );
    assert_eq!(
        caps["features"]["mount_file_blame"] == json!(true),
        expect_blame,
        "{caps}"
    );
    assert_eq!(
        caps["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|endpoint| endpoint == "/api/v1/file/mount-history"),
        expect_history
    );
    assert_eq!(
        caps["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|endpoint| endpoint == "/api/v1/file/mount-blame"),
        expect_blame
    );
    assert_no_path_leak(&caps, forbidden);
    for forbidden_key in [
        "authorization",
        "authorized_mount_roots",
        "mount_history_roots",
        "mount_blame_roots",
        "repositories",
        "workspace_repositories",
    ] {
        assert!(caps.get(forbidden_key).is_none(), "{forbidden_key}");
    }
    caps
}

#[allow(clippy::too_many_arguments)]
fn assert_cli_blame_oracle(
    port: u16,
    searcher: &Searcher,
    auth: &[AuthorizedMountRoot],
    generation: &str,
    workspace_path: &str,
    expected_mount: &str,
    expected_commit: &str,
    repo_relative_path: &str,
    oracle_repo: &Path,
    start: usize,
    end: usize,
    origin: Option<&str>,
    forbidden: &[PathBuf],
) -> Value {
    let uri = blame_uri(generation, workspace_path, start, end);
    let (status, headers, body) = if let Some(origin) = origin {
        let (status, headers, body) =
            raw_http_with_headers(port, "GET", &uri, &[("Origin", origin)]);
        let value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        (status, headers, value)
    } else {
        get_json(port, &uri)
    };
    assert_eq!(status, 200, "{workspace_path}: {body}");
    assert_closed_blame_response(&body);
    assert_eq!(body["snapshot_id"], generation);
    assert_eq!(body["mount"], expected_mount);
    assert_eq!(body["recorded_commit"], expected_commit);
    assert_eq!(body["workspace_path"], workspace_path);
    assert_eq!(body["repo_relative_path"], repo_relative_path);
    assert_eq!(body["start_line"], start as u64);
    assert_eq!(body["end_line"], end as u64);
    assert_no_path_leak(&body, forbidden);
    if let Some(origin) = origin {
        assert_eq!(
            header_value(&headers, "access-control-allow-origin"),
            Some(origin)
        );
    }
    let library = pinned_mount_file_blame_for_snapshot(
        searcher,
        generation,
        workspace_path,
        start,
        end,
        auth,
        FileBlameOptions::default(),
    )
    .unwrap_or_else(|error| panic!("{workspace_path}: library failed: {error:?}"));
    assert_eq!(body, library_blame_json(&library));
    let oracle = oracle_blame(
        oracle_repo,
        &library.recorded_commit,
        &library.repo_relative_path,
        start,
        end,
    );
    let lines = body["lines"].as_array().unwrap();
    assert_eq!(lines.len(), oracle.lines.len());
    for (index, (http_line, oracle_line)) in lines.iter().zip(&oracle.lines).enumerate() {
        assert_eq!(http_line["line_number"], oracle_line.line_number as u64);
        assert_eq!(http_line["commit"], oracle_line.commit);
        assert_eq!(http_line["source_path"], oracle_line.source_path);
        assert_eq!(http_line["line_number"], (start + index) as u64);
        assert_eq!(http_line["original_line"], oracle_line.original_line as u64);
        let source_path = http_line["source_path"].as_str().unwrap();
        assert!(!source_path.starts_with(&format!("{expected_mount}/")));
        assert!(!Path::new(source_path).is_absolute());
    }
    if body["complete"] == true && body["truncated"] == false {
        assert_eq!(body["output_bytes"], oracle.stdout_bytes as u64);
    }
    body
}

#[test]
fn cli_serve_mount_blame_help_parse_loopback_and_static_compat() {
    let binary = env!("CARGO_BIN_EXE_xref");
    let help = Command::new(binary)
        .args(["serve", "--help"])
        .output()
        .unwrap();
    assert!(help.status.success());
    let stdout = String::from_utf8_lossy(&help.stdout);
    assert!(stdout.contains("--mount-blame-root"), "{stdout}");
    assert!(stdout.contains("MOUNT=ABSOLUTE_LOCAL_ROOT"), "{stdout}");
    assert!(stdout.contains("mount-blame-root"), "{stdout}");
    assert!(
        stdout.contains("mount-history-root"),
        "existing history flag help must remain: {stdout}"
    );

    let tmp = tempfile::tempdir().unwrap();
    let abs_root = tmp.path().join("valid root 空格=等号=二级");
    fs::create_dir_all(&abs_root).unwrap();
    let abs = abs_root.to_string_lossy().into_owned();
    let missing_index = tmp.path().join("missing-index");
    let missing_index_str = missing_index.to_string_lossy().into_owned();

    // Non-loopback / wildcard binds rejected before index load, with
    // blame-specific diagnostics and no history-flag confusion.
    for bind in ["0.0.0.0", "::", "203.0.113.10"] {
        let stderr = wait_cli_failure(
            binary,
            &[
                "serve".to_string(),
                "-i".to_string(),
                missing_index_str.clone(),
                "--bind".to_string(),
                bind.to_string(),
                "--mount-blame-root".to_string(),
                format!("mount-one={abs}"),
            ],
            &["loopback", "--mount-blame-root"],
        );
        assert!(!stderr.contains("mount-history"), "{bind}: {stderr}");
        assert!(!stderr.contains("is the index built"), "{bind}: {stderr}");
    }

    // Programmatic/default no-opt-in bind behavior remains unchanged.
    wait_cli_failure(
        binary,
        &[
            "serve".to_string(),
            "-i".to_string(),
            missing_index_str.clone(),
            "--bind".to_string(),
            "0.0.0.0".to_string(),
        ],
        &["is the index built"],
    );

    // Malformed/relative/duplicate/overlong mappings fail with accurate flag
    // diagnostics before index loading.
    let overlong = format!("{}-extra={abs}", "a".repeat(4096));
    for (specs, expected) in [
        (vec!["mount-one".to_string()], "MOUNT=ABSOLUTE_LOCAL_ROOT"),
        (vec![format!("={abs}")], "mount key"),
        (vec!["mount-one=".to_string()], "root"),
        (vec!["mount-one=relative/path".to_string()], "absolute"),
        (
            vec![format!("mount-one={abs}"), format!("mount-one={abs}")],
            "duplicate",
        ),
        (vec![format!("/abs/mount={abs}")], "mount key"),
        (vec![format!("a/../b={abs}")], "mount key"),
        (vec![format!("a/./b={abs}")], "mount key"),
        (vec![format!("a//b={abs}")], "mount key"),
        (vec![format!("a\\b={abs}")], "mount key"),
        (vec![format!("a:b={abs}")], "mount key"),
        (vec![format!("a\nb={abs}")], "mount key"),
        (vec![overlong], "mount key"),
    ] {
        let mut args = vec![
            "serve".to_string(),
            "-i".to_string(),
            missing_index_str.clone(),
        ];
        for spec in specs {
            args.push("--mount-blame-root".to_string());
            args.push(spec);
        }
        let stderr = wait_cli_failure(binary, &args, &[expected]);
        assert!(
            stderr.contains("--mount-blame-root"),
            "missing flag in diagnostic: {stderr}"
        );
        assert!(
            !stderr.contains("mount-history"),
            "blame diagnostic leaked history flag: {stderr}"
        );
    }

    // Valid mapping (with root spaces/equals preserved) passes parse/loopback
    // and reaches index loading.
    wait_cli_failure(
        binary,
        &[
            "serve".to_string(),
            "-i".to_string(),
            missing_index_str.clone(),
            "--mount-blame-root".to_string(),
            format!("mount-one={abs}"),
        ],
        &["is the index built"],
    );

    // Missing flag value and unknown flag are bounded clap failures.
    wait_cli_failure(
        binary,
        &[
            "serve".to_string(),
            "-i".to_string(),
            missing_index_str.clone(),
            "--mount-blame-root".to_string(),
        ],
        &["--mount-blame-root"],
    );
    wait_cli_failure(
        binary,
        &[
            "serve".to_string(),
            "-i".to_string(),
            missing_index_str,
            "--unknown-mount-blame-flag".to_string(),
        ],
        &["--unknown-mount-blame-flag"],
    );
}

#[test]
fn cli_serve_mount_blame_four_modes_real_tcp_oracle_trace_and_readonly() {
    let _guard = SERVER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let auth = fx.authorized();
    let forbidden = fx.forbidden_paths();
    let index = fx.index.to_string_lossy().into_owned();
    let workspace = fx.workspace.to_string_lossy().into_owned();

    let static_dir = fx._tmp.path().join("static dir 空格=等号");
    fs::create_dir_all(&static_dir).unwrap();
    write(
        &static_dir,
        "index.html",
        "<!doctype html><title>mount-blame-static-marker</title>",
    );
    write(&static_dir, "build-info.json", "{}");
    let static_arg = static_dir.to_string_lossy().into_owned();
    let trace_main = fx._tmp.path().join("main-git-trace.log");
    let trace_wrong = fx._tmp.path().join("wrong-git-trace.log");
    let baseline_workspace = tree_fingerprint(&fx.workspace);
    let baseline_index = tree_fingerprint(&fx.index);

    // default: no opt-in => unregistered routes; plain 404 without static and
    // static SPA HTML fallback with static_dir; default capabilities unchanged.
    let port_default = free_port();
    let (_default_server, port_default) = start_server(
        binary,
        &["-i".to_string(), index.clone()],
        port_default,
        None,
    );
    let (status, _headers, body) = get_json(
        port_default,
        &blame_uri(&fx.gen_b, &format!("{MOUNT_ONE}/{SAME_PATH}"), 1, 2),
    );
    assert_eq!(status, 404, "{body}");
    let (status, _headers, body) = get_json(
        port_default,
        &history_uri(&fx.gen_b, &format!("{MOUNT_ONE}/{SAME_PATH}")),
    );
    assert_eq!(status, 404, "{body}");
    let default_caps = assert_capabilities(port_default, 35, 33, false, false, &forbidden);

    let port_default_static = free_port();
    let (_default_static, port_default_static) = start_server(
        binary,
        &[
            "-i".to_string(),
            index.clone(),
            "--static-dir".to_string(),
            static_arg.clone(),
        ],
        port_default_static,
        None,
    );
    for uri in [
        blame_uri(&fx.gen_b, &format!("{MOUNT_ONE}/{SAME_PATH}"), 1, 2),
        history_uri(&fx.gen_b, &format!("{MOUNT_ONE}/{SAME_PATH}")),
    ] {
        let (status, headers, body) = raw_http(port_default_static, "GET", &uri);
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
        assert!(
            header_value(&headers, "content-type")
                .unwrap_or("")
                .contains("text/html"),
            "{headers:?}"
        );
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("mount-blame-static-marker"), "{text}");
        assert!(!text.contains("\"recorded_commit\""), "{text}");
    }

    // history-only: repeated --mount-history-root enables only history; blame
    // remains unregistered/404 and not advertised.
    let mut history_only_args = vec![
        "-i".to_string(),
        index.clone(),
        "--snapshot".to_string(),
        fx.gen_a.clone(),
    ];
    for spec in fx.mapping_specs(&auth) {
        history_only_args.push("--mount-history-root".to_string());
        history_only_args.push(spec);
    }
    let port_history_a = free_port();
    let (_history_a, port_history_a) =
        start_server(binary, &history_only_args, port_history_a, None);
    assert_capabilities(port_history_a, 36, 34, true, false, &forbidden);
    let (status, _headers, body) = get_json(
        port_history_a,
        &history_uri(&fx.gen_a, &format!("{MOUNT_ONE}/{SAME_PATH}")),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["recorded_commit"], fx.one_a);
    let (status, _headers, body) = get_json(
        port_history_a,
        &blame_uri(&fx.gen_a, &format!("{MOUNT_ONE}/{SAME_PATH}"), 1, 2),
    );
    assert_eq!(status, 404, "{body}");

    // blame-only A: fixed retained A pin, no history route/feature.
    let mut blame_a_args = vec![
        "-i".to_string(),
        index.clone(),
        "--snapshot".to_string(),
        fx.gen_a.clone(),
    ];
    for spec in fx.mapping_specs(&auth) {
        blame_a_args.push("--mount-blame-root".to_string());
        blame_a_args.push(spec);
    }
    let port_blame_a = free_port();
    let (_blame_a, port_blame_a) = start_server(binary, &blame_a_args, port_blame_a, None);
    assert_capabilities(port_blame_a, 36, 34, false, true, &forbidden);
    let (status, _headers, body) = get_json(
        port_blame_a,
        &history_uri(&fx.gen_a, &format!("{MOUNT_ONE}/{SAME_PATH}")),
    );
    assert_eq!(status, 404, "{body}");

    // blame-only B: current B (live C/dirty ignored), with existing static/
    // CORS/paged-history opt-in flags preserved, plus its own trace.
    let mut blame_b_args = vec!["-i".to_string(), index.clone()];
    for spec in fx.mapping_specs(&auth) {
        blame_b_args.push("--mount-blame-root".to_string());
        blame_b_args.push(spec);
    }
    blame_b_args.extend([
        "--file-history-pages".to_string(),
        "--directory-history-pages".to_string(),
        "--symbol-name-substring".to_string(),
        "--symbol-name-qualified".to_string(),
        "--tree-descendants".to_string(),
        "--static-dir".to_string(),
        static_arg.clone(),
        "--cors-origin".to_string(),
        "http://localhost:5173".to_string(),
    ]);
    let port_blame_b = free_port();
    let (_blame_b, port_blame_b) =
        start_server(binary, &blame_b_args, port_blame_b, Some(&trace_main));
    let caps_b = assert_capabilities(port_blame_b, 36, 34, false, true, &forbidden);
    assert_eq!(caps_b["features"]["file_history_pages"], true);
    assert_eq!(caps_b["features"]["directory_history_pages"], true);
    assert_eq!(caps_b["features"]["symbol_name_substring_top_k"], true);
    assert_eq!(caps_b["features"]["symbol_name_qualified_top_k"], true);
    assert_eq!(caps_b["features"]["tree_descendant_top_k"], true);
    assert_eq!(caps_b["limits"], default_caps["limits"]);
    // Static fallback for unregistered history route on blame-only + static.
    let (status, headers, body) = raw_http(
        port_blame_b,
        "GET",
        &history_uri(&fx.gen_b, &format!("{MOUNT_ONE}/{SAME_PATH}")),
    );
    assert_eq!(status, 200);
    assert!(header_value(&headers, "content-type")
        .unwrap_or("")
        .contains("text/html"));
    assert!(String::from_utf8_lossy(&body).contains("mount-blame-static-marker"));

    // Dedicated wrong-root + same-OID alternate root + unmapped mount server
    // with its own trace for zero-Git authorization/root rejections.
    let wrong_auth = vec![
        AuthorizedMountRoot {
            mount: MOUNT_ONE.to_string(),
            repo_root: fx.mount_two.clone(),
        },
        AuthorizedMountRoot {
            mount: MOUNT_SAME_A.to_string(),
            repo_root: fx.mount_same_b.clone(),
        },
    ];
    let mut wrong_args = vec![
        "-i".to_string(),
        index.clone(),
        "--snapshot".to_string(),
        fx.gen_b.clone(),
    ];
    for spec in fx.mapping_specs(&wrong_auth) {
        wrong_args.push("--mount-blame-root".to_string());
        wrong_args.push(spec);
    }
    let port_wrong = free_port();
    let (_wrong_server, port_wrong) =
        start_server(binary, &wrong_args, port_wrong, Some(&trace_wrong));

    // Negative requests on blame-only B BEFORE any positive query: strict query/
    // pin/path/range/HEAD/POST are rejected with zero Git children.
    let path_b = format!("{MOUNT_ONE}/{SAME_PATH}");
    let base_b = blame_uri(&fx.gen_b, &path_b, 1, 2);
    let (status, headers, body) = raw_http(port_blame_b, "HEAD", &base_b);
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let (status, _headers, body) = raw_http(port_blame_b, "POST", &base_b);
    assert_eq!(status, 405);
    assert!(body.is_empty());
    for (uri, expected_status, expected_code) in [
        (
            "/api/v1/file/mount-blame".to_string(),
            400u16,
            "bad_request",
        ),
        (
            format!(
                "/api/v1/file/mount-blame?path={}&start_line=1&end_line=2",
                query_encode(&path_b)
            ),
            400,
            "bad_request",
        ),
        (
            format!(
                "/api/v1/file/mount-blame?snapshot_id={}&path={}&start_line=1",
                query_encode(&fx.gen_b),
                query_encode(&path_b)
            ),
            400,
            "bad_request",
        ),
        (format!("{base_b}&unknown=1"), 400, "bad_request"),
        (format!("{base_b}&limit=1"), 400, "bad_request"),
        (format!("{base_b}&max_lines=1"), 400, "bad_request"),
        (format!("{base_b}&max_output_bytes=1"), 400, "bad_request"),
        (format!("{base_b}&timeout_ms=1"), 400, "bad_request"),
        (format!("{base_b}&repo=/elsewhere"), 400, "bad_request"),
        (format!("{base_b}&root=/elsewhere"), 400, "bad_request"),
        (format!("{base_b}&mount={MOUNT_ONE}"), 400, "bad_request"),
        (
            format!("{base_b}&project=shared/project"),
            400,
            "bad_request",
        ),
        (format!("{base_b}&commit={}", fx.one_b), 400, "bad_request"),
        (
            format!("{base_b}&path={}", query_encode(&path_b)),
            400,
            "bad_request",
        ),
        (
            blame_uri(&fx.gen_a, &path_b, 1, 2),
            409,
            "snapshot_mismatch",
        ),
        (
            blame_uri("CURRENT", &path_b, 1, 2),
            409,
            "snapshot_mismatch",
        ),
        (
            blame_uri(&format!(" {} ", fx.gen_b), &path_b, 1, 2),
            409,
            "snapshot_mismatch",
        ),
        (blame_uri("   ", &path_b, 1, 2), 400, "bad_request"),
        (blame_uri(&fx.gen_b, &path_b, 0, 1), 400, "bad_request"),
        (blame_uri(&fx.gen_b, &path_b, 2, 1), 400, "bad_request"),
        (blame_uri(&fx.gen_b, &path_b, 1, 201), 400, "bad_request"),
        (
            blame_uri(&fx.gen_b, "mount-one/../escape.c", 1, 1),
            400,
            "bad_request",
        ),
        (blame_uri(&fx.gen_b, "loose.c", 1, 1), 404, "not_found"),
        (
            blame_uri(&fx.gen_b, &format!("{MOUNT_ONE}/src/missing.c"), 1, 1),
            404,
            "mount_file_uncaptured",
        ),
        (
            blame_uri(&fx.gen_b, &format!("{MOUNT_UNMAPPED}/{SAME_PATH}"), 1, 1),
            409,
            "mount_file_authorization_unavailable",
        ),
    ] {
        let (status, _headers, error) = get_json(port_blame_b, &uri);
        assert_eq!(status, expected_status, "{uri}: {error}");
        assert_typed_error(&error, expected_code, &forbidden);
    }
    // Wrong root / same-OID alternate checkout / unmapped mount on dedicated
    // wrong-root server are typed authorization errors before Git.
    for path in [
        format!("{MOUNT_ONE}/{SAME_PATH}"),
        format!("{MOUNT_SAME_A}/{SAME_PATH}"),
        format!("{MOUNT_A}/{SAME_PATH}"),
    ] {
        let (status, _headers, error) = get_json(port_wrong, &blame_uri(&fx.gen_b, &path, 1, 1));
        assert_eq!(status, 409, "{path}: {error}");
        assert_typed_error(&error, "mount_file_authorization_unavailable", &forbidden);
    }
    let trace_after_negatives = fs::read_to_string(&trace_main).unwrap_or_default();
    assert!(
        trace_after_negatives.trim().is_empty(),
        "rejected mount-blame requests must spawn zero Git:\n{trace_after_negatives}"
    );
    let trace_wrong_after = fs::read_to_string(&trace_wrong).unwrap_or_default();
    assert!(
        trace_wrong_after.trim().is_empty(),
        "wrong-root/authorization requests must spawn zero Git:\n{trace_wrong_after}"
    );

    // both: independent root lists, shared mount-one explicitly authorized in
    // both, mount-two history-only, a/a2 blame-only; capabilities 35/34/71.
    let both_history_roots = vec![
        AuthorizedMountRoot {
            mount: MOUNT_ONE.to_string(),
            repo_root: fx.mount_one.clone(),
        },
        AuthorizedMountRoot {
            mount: MOUNT_TWO.to_string(),
            repo_root: fx.mount_two.clone(),
        },
    ];
    let both_blame_roots = vec![
        AuthorizedMountRoot {
            mount: MOUNT_ONE.to_string(),
            repo_root: fx.mount_one.clone(),
        },
        AuthorizedMountRoot {
            mount: MOUNT_A.to_string(),
            repo_root: fx.mount_a.clone(),
        },
        AuthorizedMountRoot {
            mount: MOUNT_A2.to_string(),
            repo_root: fx.mount_a2.clone(),
        },
    ];
    let mut both_args = vec!["-i".to_string(), index.clone()];
    for spec in fx.mapping_specs(&both_history_roots) {
        both_args.push("--mount-history-root".to_string());
        both_args.push(spec);
    }
    for spec in fx.mapping_specs(&both_blame_roots) {
        both_args.push("--mount-blame-root".to_string());
        both_args.push(spec);
    }
    let port_both = free_port();
    let (_both_server, port_both) = start_server(binary, &both_args, port_both, None);
    let both_caps = assert_capabilities(port_both, 37, 35, true, true, &forbidden);
    assert_eq!(both_caps["limits"], default_caps["limits"]);
    let (status, _headers, body) = get_json(
        port_both,
        &blame_uri(&fx.gen_b, &format!("{MOUNT_ONE}/{SAME_PATH}"), 1, 2),
    );
    assert_eq!(status, 200, "shared mount-one blame: {body}");
    let (status, _headers, body) = get_json(
        port_both,
        &history_uri(&fx.gen_b, &format!("{MOUNT_ONE}/{SAME_PATH}")),
    );
    assert_eq!(status, 200, "shared mount-one history: {body}");
    let (status, _headers, error) = get_json(
        port_both,
        &blame_uri(&fx.gen_b, &format!("{MOUNT_TWO}/{SAME_PATH}"), 1, 1),
    );
    assert_eq!(
        status, 409,
        "history root must not authorize blame: {error}"
    );
    assert_typed_error(&error, "mount_file_authorization_unavailable", &forbidden);
    let (status, _headers, error) = get_json(
        port_both,
        &history_uri(&fx.gen_b, &format!("{MOUNT_A}/{SAME_PATH}")),
    );
    assert_eq!(
        status, 409,
        "blame root must not authorize history: {error}"
    );
    assert_typed_error(&error, "mount_file_authorization_unavailable", &forbidden);
    let (status, _headers, body) = get_json(
        port_both,
        &blame_uri(&fx.gen_b, &format!("{MOUNT_A}/{SAME_PATH}"), 1, 2),
    );
    assert_eq!(status, 200, "blame-only mount a: {body}");

    // Normal IPv6 loopback bind works with explicit blame mappings (same #283
    // route/config wiring).
    let mut ipv6_args = vec!["-i".to_string(), index.clone()];
    for spec in fx.mapping_specs(&both_blame_roots) {
        ipv6_args.push("--mount-blame-root".to_string());
        ipv6_args.push(spec);
    }
    let port_ipv6 = free_port();
    let (_ipv6_server, ipv6_banner) =
        start_server_listening(binary, &ipv6_args, "::1", port_ipv6, None);
    assert!(
        ipv6_banner.contains(&format!("http://[::1]:{port_ipv6}")),
        "{ipv6_banner}"
    );
    let ipv6_addr = SocketAddr::new("::1".parse::<IpAddr>().unwrap(), port_ipv6);
    match TcpStream::connect(ipv6_addr) {
        Ok(_) => {
            let (status, _headers, health) = get_json_on("::1", port_ipv6, "/api/v1/health");
            assert_eq!(status, 200, "{health}");
            assert_eq!(health["ready"], true);
            let (status, _headers, ipv6_blame) = get_json_on(
                "::1",
                port_ipv6,
                &blame_uri(&fx.gen_b, &format!("{MOUNT_A}/{SAME_PATH}"), 1, 1),
            );
            assert_eq!(status, 200, "{ipv6_blame}");
            assert_eq!(ipv6_blame["mount"], MOUNT_A);
        }
        Err(error)
            if cfg!(windows)
                && (error.kind() == std::io::ErrorKind::PermissionDenied
                    || error.raw_os_error() == Some(10013)) =>
        {
            // The server already proved IPv6 loopback bind + listening banner
            // startup succeeded; this Windows sandbox blocks outbound IPv6
            // loopback client sockets at the OS policy layer (WSAEACCES).
        }
        Err(error) => panic!("IPv6 loopback TCP failed after bind/listen: {error}"),
    }

    let searcher_a = fx.searcher(&fx.gen_a);
    let searcher_b = fx.searcher(&fx.gen_b);
    let mut positive_blame_queries = 0usize;

    // Positive B-snapshot queries on blame-only B with real TCP/library/raw
    // porcelain oracle parity and CORS preserved.
    let b_cases: Vec<(String, &'static str, String, &'static str, &Path)> = vec![
        (
            format!("{MOUNT_ONE}/{SAME_PATH}"),
            MOUNT_ONE,
            fx.one_b.clone(),
            SAME_PATH,
            &fx.mount_one,
        ),
        (
            format!("{MOUNT_TWO}/{SAME_PATH}"),
            MOUNT_TWO,
            fx.two_b.clone(),
            SAME_PATH,
            &fx.mount_two,
        ),
        (
            format!("{MOUNT_A}/{SAME_PATH}"),
            MOUNT_A,
            fx.a_b.clone(),
            SAME_PATH,
            &fx.mount_a,
        ),
        (
            format!("{MOUNT_A2}/{SAME_PATH}"),
            MOUNT_A2,
            fx.a2_b.clone(),
            SAME_PATH,
            &fx.mount_a2,
        ),
        (
            format!("{MOUNT_SAME_A}/{SAME_PATH}"),
            MOUNT_SAME_A,
            fx.same_commit.clone(),
            SAME_PATH,
            &fx.mount_same_a,
        ),
        (
            format!("{MOUNT_SAME_B}/{SAME_PATH}"),
            MOUNT_SAME_B,
            fx.same_commit.clone(),
            SAME_PATH,
            &fx.mount_same_b,
        ),
        (
            format!("{MOUNT_ONE}/{SPECIAL_PATH}"),
            MOUNT_ONE,
            fx.one_b.clone(),
            SPECIAL_PATH,
            &fx.mount_one,
        ),
        (
            format!("{MOUNT_ONE}/{CRLF_PATH}"),
            MOUNT_ONE,
            fx.one_b.clone(),
            CRLF_PATH,
            &fx.mount_one,
        ),
        (
            format!("{MOUNT_ONE}/{RENAME_NEW}"),
            MOUNT_ONE,
            fx.one_b.clone(),
            RENAME_NEW,
            &fx.mount_one,
        ),
    ];
    let mut bodies_b = Vec::new();
    for (index, (workspace_path, mount, commit, rel, repo)) in b_cases.iter().enumerate() {
        let end = if *rel == CRLF_PATH { 3 } else { 2 };
        let body = assert_cli_blame_oracle(
            port_blame_b,
            &searcher_b,
            &auth,
            &fx.gen_b,
            workspace_path,
            mount,
            commit,
            rel,
            repo,
            1,
            end,
            (index == 0).then_some("http://localhost:5173"),
            &forbidden,
        );
        if *rel == RENAME_NEW {
            let sources: Vec<&str> = body["lines"]
                .as_array()
                .unwrap()
                .iter()
                .map(|line| line["source_path"].as_str().unwrap())
                .collect();
            assert!(sources.contains(&RENAME_OLD), "{sources:?}");
            assert!(
                sources
                    .iter()
                    .all(|path| !path.starts_with(&format!("{MOUNT_ONE}/"))),
                "{sources:?}"
            );
        }
        if *rel == CRLF_PATH {
            assert_eq!(body["lines"].as_array().unwrap().len(), 3);
            assert_eq!(
                raw_blob(repo, commit, rel),
                b"line one\r\nline two edited\r\nlast line without lf"
            );
        }
        bodies_b.push(body);
        positive_blame_queries += 1;
    }
    assert_eq!(bodies_b[0]["project_name"], bodies_b[1]["project_name"]);
    assert_ne!(
        bodies_b[0]["recorded_commit"],
        bodies_b[1]["recorded_commit"]
    );
    assert_eq!(
        bodies_b[4]["recorded_commit"],
        bodies_b[5]["recorded_commit"]
    );
    assert_ne!(bodies_b[4]["mount"], bodies_b[5]["mount"]);

    // Positive A-snapshot queries on retained A server; live C/dirty does not
    // drift fixed A/B handles.
    for (workspace_path, mount, commit, repo) in [
        (
            format!("{MOUNT_ONE}/{SAME_PATH}"),
            MOUNT_ONE,
            &fx.one_a,
            &fx.mount_one,
        ),
        (
            format!("{MOUNT_TWO}/{SAME_PATH}"),
            MOUNT_TWO,
            &fx.two_a,
            &fx.mount_two,
        ),
    ] {
        let body = assert_cli_blame_oracle(
            port_blame_a,
            &searcher_a,
            &auth,
            &fx.gen_a,
            &workspace_path,
            mount,
            commit,
            SAME_PATH,
            repo,
            1,
            3,
            None,
            &forbidden,
        );
        assert_eq!(body["recorded_commit"], *commit);
    }
    // Old/wrong pin on fixed A server.
    let (status, _headers, error) = get_json(
        port_blame_a,
        &blame_uri(&fx.gen_b, &format!("{MOUNT_ONE}/{SAME_PATH}"), 1, 1),
    );
    assert_eq!(status, 409, "{error}");
    assert_typed_error(&error, "snapshot_mismatch", &forbidden);

    // Past-EOF requires read-only porcelain preflight through #281/#78 (not a
    // write/fetch); it stays typed 400 and never returns empty success.
    let (status, _headers, error) = get_json(
        port_blame_b,
        &blame_uri(&fx.gen_b, &format!("{MOUNT_ONE}/{SAME_PATH}"), 99, 100),
    );
    assert_eq!(status, 400, "{error}");
    assert_typed_error(&error, "bad_request", &forbidden);

    // Positive trace contains only read-only blame/query commands; no writes,
    // fetch/checkout/status/rev-list/diff-tree/show/log/live HEAD.
    let trace = fs::read_to_string(&trace_main).unwrap();
    assert!(trace.contains("trace: built-in: git "), "{trace}");
    assert_read_only_trace(&trace);
    assert!(
        command_count(&trace, "blame") >= positive_blame_queries,
        "{trace}"
    );

    // Existing single-repo/paged/CORS/static flags remained available on B.
    let (status, headers, _) = raw_http_with_headers(
        port_blame_b,
        "GET",
        &blame_uri(&fx.gen_b, &format!("{MOUNT_ONE}/{SAME_PATH}"), 1, 1),
        &[("Origin", "http://localhost:5173")],
    );
    assert_eq!(status, 200);
    assert_eq!(
        header_value(&headers, "access-control-allow-origin"),
        Some("http://localhost:5173")
    );

    // Read-only fingerprints unchanged before and after dropping servers.
    assert_eq!(tree_fingerprint(&fx.workspace), baseline_workspace);
    assert_eq!(tree_fingerprint(&fx.index), baseline_index);
    assert!(!fx.mount_one.join(".git").join("index.lock").exists());
    assert!(!fx.mount_two.join(".git").join("index.lock").exists());
    assert_ne!(git(&fx.mount_one, &["rev-parse", "HEAD"]), fx.one_b);
    assert_eq!(
        fs::read_to_string(fx.mount_one.join(SAME_PATH)).unwrap(),
        "DIRTY LIVE WORKTREE MUST NOT APPEAR\n"
    );
    drop(_default_server);
    drop(_default_static);
    drop(_history_a);
    drop(_blame_a);
    drop(_blame_b);
    drop(_wrong_server);
    drop(_both_server);
    drop(_ipv6_server);
    assert_eq!(tree_fingerprint(&fx.workspace), baseline_workspace);
    assert_eq!(tree_fingerprint(&fx.index), baseline_index);
    let _ = workspace;
    let _ = fx.mount_unmapped.clone();
}
