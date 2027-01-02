//! Real `xref serve` + raw MCP stdio and mock-backend tests for
//! `openxref_symbol_details` (#289), a thin read-only adapter over
//! `GET /api/v1/symbols/details` (#286/#284).

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use protobuf::EnumOrUnknown;
use protobuf::Message;
use rusqlite::{params, Connection};
use scip::types::{
    Document, Index, Metadata, Occurrence, PositionEncoding, Relationship, SymbolInformation,
};
use serde_json::{json, Value};
use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};

const ROUTE: &str = "/api/v1/symbols/details";
const ORIGIN_A: &str = "producer-a@1";
const ORIGIN_B: &str = "producer-b@1";
const HEADER_PATH: &str = "include/api.h";
const IMPL_PATH: &str = "src/api_impl.c";
const UNICODE_PATH: &str = "src/中文 😀 空格.c";
const EXTRA_PATH: &str = "src/extra.txt";
const RAW_API_FN: &str = "cxx . api/ api_fn#";
const RAW_EMOJI: &str = "cxx . unicode/ emoji_fn#";
const HEADER_CONTENT: &str = "int api_fn(int x);\nint declared_only(int x);\n";
const IMPL_CONTENT: &str =
    "#include \"api.h\"\nint api_fn(int x) { return x + 1; }\nstatic int file_local(int y) { return y; }\n";
const UNICODE_CONTENT: &str =
    "/* 😀 */ int emoji_fn(void) { return 1; }\r\n// 中文 é\r\nstatic int crlf_local(void) { return 2; }\r\n";

fn run_git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} failed: {error}"));
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn git_with_env(root: &Path, args: &[&str], env: &[(&str, &str)]) -> String {
    let mut command = Command::new("git");
    command.current_dir(root).args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    let output = command.output().expect("git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn write_bytes(root: &Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    run_git(root, &["init", "-q"]);
    run_git(root, &["config", "user.name", "MCP Symbol Details Fixture"]);
    run_git(
        root,
        &["config", "user.email", "mcp-symbol-details@example.test"],
    );
    run_git(root, &["config", "core.autocrlf", "false"]);
    run_git(root, &["config", "core.safecrlf", "false"]);
    run_git(root, &["config", "core.precomposeunicode", "false"]);
    run_git(root, &["config", "core.ignorecase", "false"]);
    run_git(root, &["config", "core.quotepath", "false"]);
    run_git(root, &["config", "commit.gpgsign", "false"]);
    run_git(root, &["symbolic-ref", "HEAD", "refs/heads/main"]);
}

fn commit(root: &Path, message: &str, date: &str) -> String {
    run_git(root, &["add", "-A"]);
    git_with_env(
        root,
        &["commit", "-q", "-m", message],
        &[
            ("GIT_AUTHOR_DATE", date),
            ("GIT_COMMITTER_DATE", date),
            ("GIT_AUTHOR_NAME", "MCP Symbol Details Fixture"),
            ("GIT_AUTHOR_EMAIL", "mcp-symbol-details@example.test"),
            ("GIT_COMMITTER_NAME", "MCP Symbol Details Fixture"),
            ("GIT_COMMITTER_EMAIL", "mcp-symbol-details@example.test"),
        ],
    );
    run_git(root, &["rev-parse", "HEAD"])
}

fn line_occurrence(
    content: &str,
    line: usize,
    needle: &str,
    symbol: &str,
    roles: i32,
) -> Occurrence {
    let line_text = content.split('\n').nth(line).expect("line");
    let start = line_text.find(needle).expect("needle");
    let end = start + needle.len();
    Occurrence {
        range: vec![line as i32, start as i32, line as i32, end as i32],
        symbol: symbol.into(),
        symbol_roles: roles,
        ..Default::default()
    }
}

fn scip_doc(path: &str, occurrences: Vec<Occurrence>) -> Document {
    Document {
        relative_path: path.into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences,
        ..Default::default()
    }
}

fn scip_bytes(root: &Path) -> Vec<u8> {
    let documents = vec![
        scip_doc(
            HEADER_PATH,
            vec![line_occurrence(HEADER_CONTENT, 0, "api_fn", RAW_API_FN, 64)],
        ),
        {
            let mut impl_doc = scip_doc(
                IMPL_PATH,
                vec![
                    line_occurrence(IMPL_CONTENT, 1, "api_fn", RAW_API_FN, 1),
                    line_occurrence(IMPL_CONTENT, 1, "api_fn", RAW_API_FN, 64),
                ],
            );
            impl_doc.symbols = vec![SymbolInformation {
                symbol: RAW_API_FN.into(),
                relationships: vec![Relationship {
                    symbol: "cxx . external/ Missing#".into(),
                    is_reference: true,
                    ..Default::default()
                }],
                ..Default::default()
            }];
            impl_doc
        },
        scip_doc(
            UNICODE_PATH,
            vec![line_occurrence(
                UNICODE_CONTENT,
                0,
                "emoji_fn",
                RAW_EMOJI,
                1,
            )],
        ),
    ];
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.display()),
            ..Default::default()
        })
        .into(),
        documents,
        ..Default::default()
    };
    index.write_to_bytes().unwrap()
}

struct Fixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    commit_a: String,
    commit_b: String,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        init_repo(&repo);
        write_bytes(&repo, HEADER_PATH, HEADER_CONTENT.as_bytes());
        write_bytes(&repo, IMPL_PATH, IMPL_CONTENT.as_bytes());
        write_bytes(&repo, UNICODE_PATH, UNICODE_CONTENT.as_bytes());
        write_bytes(&repo, EXTRA_PATH, b"extra A\n");
        let commit_a = commit(&repo, "fixture A", "1700020000 +0000");
        build_index(&IndexOptions::new(&repo, &index)).unwrap();
        let scip_a = tmp.path().join("a.scip");
        let scip_b = tmp.path().join("b.scip");
        fs::write(&scip_a, scip_bytes(&repo)).unwrap();
        fs::write(&scip_b, scip_bytes(&repo)).unwrap();
        for (path, origin) in [(&scip_a, ORIGIN_A), (&scip_b, ORIGIN_B)] {
            import_scip(&ScipImportOptions {
                index_dir: index.clone(),
                scip_path: path.clone(),
                origin: origin.into(),
                strict: false,
                trusted: false,
                source_manifest: None,
            })
            .unwrap();
        }
        let gen_a = fs::read_to_string(index.join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();
        write_bytes(&repo, EXTRA_PATH, "extra B 😀\n".as_bytes());
        let commit_b = commit(&repo, "fixture B", "1700020100 +0000");
        build_index(&IndexOptions::new(&repo, &index)).unwrap();
        let gen_b = fs::read_to_string(index.join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();
        assert_ne!(gen_a, gen_b);
        // Dirty live worktree C must never leak into either fixed generation.
        write_bytes(
            &repo,
            IMPL_PATH,
            b"int dirty_live_symbol(void) { return 99; }\r\n",
        );
        write_bytes(&repo, EXTRA_PATH, "dirty untracked C 😀\n".as_bytes());
        Self {
            _tmp: tmp,
            repo,
            index,
            gen_a,
            gen_b,
            commit_a,
            commit_b,
        }
    }

    fn symbol_id(&self, gen: &str, origin: &str, raw: &str) -> i64 {
        let conn = Connection::open(
            self.index
                .join("generations")
                .join(gen)
                .join("index.sqlite"),
        )
        .unwrap();
        conn.query_row(
            "SELECT l.symbol_id FROM symbol_locations l JOIN symbols s ON s.id=l.symbol_id
             WHERE s.raw_symbol=?1 AND l.origin=?2 ORDER BY l.symbol_id LIMIT 1",
            params![raw, origin],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[cfg(unix)]
    fn install_raw_generation(&self, source_gen: &str, raw_id: &str) {
        fn copy_dir(src: &Path, dst: &Path) {
            fs::create_dir_all(dst).unwrap();
            for entry in fs::read_dir(src).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                let target = dst.join(entry.file_name());
                if path.is_dir() {
                    copy_dir(&path, &target);
                } else {
                    fs::copy(&path, &target).unwrap();
                }
            }
        }

        let src = self.index.join("generations").join(source_gen);
        let dst = self.index.join("generations").join(raw_id);
        copy_dir(&src, &dst);
        let manifest_path = dst.join("manifest.json");
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        manifest["generation"] = json!(raw_id);
        if let Some(segments) = manifest.get_mut("segments").and_then(Value::as_array_mut) {
            for segment in segments {
                if segment.get("generation").and_then(Value::as_str) == Some(source_gen) {
                    segment["generation"] = json!(raw_id);
                }
            }
        }
        if let Some(packs) = manifest
            .get_mut("content")
            .and_then(|content| content.get_mut("packs"))
            .and_then(Value::as_array_mut)
        {
            for pack in packs {
                if pack.get("id").and_then(Value::as_str) == Some(source_gen) {
                    pack["id"] = json!(raw_id);
                }
                if pack.get("generation").and_then(Value::as_str) == Some(source_gen) {
                    pack["generation"] = json!(raw_id);
                }
            }
        }
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let conn = Connection::open(dst.join("index.sqlite")).unwrap();
        conn.execute(
            "UPDATE files SET content_pack=?1 WHERE content_pack=?2",
            params![raw_id, source_gen],
        )
        .unwrap();
        conn.execute(
            "UPDATE meta SET value=?1 WHERE key='generation'",
            params![raw_id],
        )
        .unwrap();
    }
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
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "chunk line"))?;
        let line = std::str::from_utf8(&data[..line_end])
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "chunk utf8"))?;
        let size = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "chunk size"))?;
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
                "malformed chunk",
            ));
        }
        out.extend_from_slice(&data[..size]);
        data = &data[total..];
    }
}

fn http_get_raw(port: u16, path: &str) -> io::Result<(u16, Vec<u8>, Value)> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(120)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes())?;
    stream.flush()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let header_end = find_subsequence(&raw, b"\r\n\r\n")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "headers"))?;
    let headers = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "header utf8"))?;
    let status = headers
        .split("\r\n")
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "status"))?;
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
            return Err(io::Error::new(io::ErrorKind::InvalidData, "short body"));
        }
        body.truncate(length);
    }
    let value: Value = serde_json::from_slice(&body)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    Ok((status, body, value))
}

fn http_get(port: u16, path: &str) -> io::Result<(u16, Value)> {
    http_get_raw(port, path).map(|(status, _raw, value)| (status, value))
}

fn percent_encode(raw: &str) -> String {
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

fn details_path(
    snapshot_id: &str,
    symbol_id: &str,
    location_limit: Option<&str>,
    max_output_bytes: Option<&str>,
    max_source_read_bytes: Option<&str>,
) -> String {
    let mut pairs = vec![
        ("snapshot_id", snapshot_id.to_string()),
        ("symbol_id", symbol_id.to_string()),
    ];
    if let Some(value) = location_limit {
        pairs.push(("location_limit", value.to_string()));
    }
    if let Some(value) = max_output_bytes {
        pairs.push(("max_output_bytes", value.to_string()));
    }
    if let Some(value) = max_source_read_bytes {
        pairs.push(("max_source_read_bytes", value.to_string()));
    }
    format!(
        "{ROUTE}?{}",
        pairs
            .iter()
            .map(|(key, value)| format!("{key}={}", percent_encode(value)))
            .collect::<Vec<_>>()
            .join("&")
    )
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
    snapshot: Option<&str>,
) -> Server {
    let mut command = Command::new(binary);
    command.args(["serve", "-i"]).arg(index).arg("-r").arg(repo);
    if let Some(snapshot) = snapshot {
        command.args(["--snapshot", snapshot]);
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
        if let Ok((200, body)) = http_get(port, "/api/v1/health") {
            if body["ready"] == true {
                return server;
            }
        }
        assert!(Instant::now() < deadline, "xref serve not healthy");
        thread::sleep(Duration::from_millis(25));
    }
}

struct RecordingProxy {
    port: u16,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl RecordingProxy {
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
                        client.set_read_timeout(Some(Duration::from_secs(10))).ok();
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
                        let headers = String::from_utf8_lossy(&raw[..header_end]);
                        let request_line = headers.lines().next().unwrap_or("").to_string();
                        thread_requests.lock().unwrap().push(request_line);
                        let mut upstream = TcpStream::connect(("127.0.0.1", target_port)).unwrap();
                        upstream
                            .set_read_timeout(Some(Duration::from_secs(120)))
                            .ok();
                        upstream.write_all(&raw[..=header_end + 3]).unwrap();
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

impl Drop for RecordingProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Clone)]
struct MockRequest {
    method: String,
    target: String,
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
                        let headers = String::from_utf8_lossy(&raw[..header_end]);
                        let request_line = headers.lines().next().unwrap_or("");
                        let mut parts = request_line.split_whitespace();
                        let method = parts.next().unwrap_or("").to_string();
                        let target = parts.next().unwrap_or("").to_string();
                        let request = MockRequest { method, target };
                        thread_requests.lock().unwrap().push(request.clone());
                        let response = responder(&request);
                        let _ = stream.write_all(&response);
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

    fn requests(&self) -> Vec<MockRequest> {
        self.requests.lock().unwrap().clone()
    }

    fn clear_requests(&self) {
        self.requests.lock().unwrap().clear();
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

fn mock_json(status: u16, reason: &str, body: &Value) -> Vec<u8> {
    let bytes = serde_json::to_vec(body).unwrap();
    let mut response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    )
    .into_bytes();
    response.extend_from_slice(&bytes);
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
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let stderr = child.stderr.take().expect("stderr");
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
        self.send_message(&message)
    }

    fn request_raw_call_arguments(&mut self, name: &str, raw_arguments: &str) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let message = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"tools/call\",\"params\":{{\"name\":\"{name}\",\"arguments\":{raw_arguments}}}}}"
        );
        self.expected_responses += 1;
        let stdin = self.stdin.as_mut().expect("stdin");
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
        let line = self
            .rx
            .recv_timeout(Duration::from_secs(120))
            .expect("MCP timeout");
        self.seen.push(line.clone());
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["jsonrpc"], "2.0");
        assert_eq!(value["id"], id);
        value
    }

    fn send_message(&mut self, message: &Value) -> Value {
        let id = message["id"].clone();
        self.expected_responses += 1;
        let stdin = self.stdin.as_mut().expect("stdin");
        writeln!(stdin, "{}", serde_json::to_string(message).unwrap()).unwrap();
        stdin.flush().unwrap();
        let line = self
            .rx
            .recv_timeout(Duration::from_secs(120))
            .expect("MCP timeout");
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
        let stdin = self.stdin.as_mut().expect("stdin");
        writeln!(stdin, "{}", serde_json::to_string(&message).unwrap()).unwrap();
        stdin.flush().unwrap();
    }

    fn init(&mut self) -> Value {
        let init = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "mcp-symbol-details-test", "version": "1.0"}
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

fn assert_text_matches_structured(result: &Value) {
    let text = result["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        text,
        serde_json::to_string(&result["structuredContent"]).unwrap()
    );
}

fn assert_success(result: &Value) -> &Value {
    assert_eq!(result["result"]["isError"], false, "{result}");
    assert_text_matches_structured(&result["result"]);
    &result["result"]["structuredContent"]
}

fn assert_error(result: &Value, code: &str, status: u16) {
    let payload = &result["result"]["structuredContent"];
    assert_eq!(result["result"]["isError"], true, "{result}");
    assert_eq!(payload["code"], code, "{result}");
    if code == "internal" && result["result"]["_meta"].is_null() {
        // Local fail-closed internal validation errors carry no HTTP status meta.
    } else {
        assert_eq!(result["result"]["_meta"]["http_status"], status, "{result}");
    }
    assert_text_matches_structured(&result["result"]);
}

fn core_json_bytes(response: &Value) -> usize {
    const BASE: [&str; 16] = [
        "snapshot_id",
        "symbol_id",
        "scheme",
        "key",
        "raw_symbol",
        "lang",
        "name",
        "kind",
        "container",
        "signature",
        "params",
        "scope",
        "origin",
        "confidence",
        "is_local",
        "internal_linkage",
    ];
    const LOC: [&str; 12] = [
        "location_id",
        "file_id",
        "path",
        "role",
        "origin",
        "confidence",
        "start_byte",
        "end_byte",
        "line",
        "col",
        "end_line",
        "end_col",
    ];
    let obj = response.as_object().unwrap();
    let mut out = vec![b'{'];
    for (index, field) in BASE.iter().enumerate() {
        if index > 0 {
            out.push(b',');
        }
        out.extend_from_slice(serde_json::to_string(field).unwrap().as_bytes());
        out.push(b':');
        out.extend_from_slice(&serde_json::to_vec(obj.get(*field).unwrap()).unwrap());
    }
    out.extend_from_slice(b",\"locations\":[");
    let locations = obj["locations"].as_array().unwrap();
    for (index, location) in locations.iter().enumerate() {
        if index > 0 {
            out.push(b',');
        }
        let loc = location.as_object().unwrap();
        out.push(b'{');
        for (field_index, field) in LOC.iter().enumerate() {
            if field_index > 0 {
                out.push(b',');
            }
            out.extend_from_slice(serde_json::to_string(field).unwrap().as_bytes());
            out.push(b':');
            out.extend_from_slice(&serde_json::to_vec(loc.get(*field).unwrap()).unwrap());
        }
        out.push(b'}');
    }
    out.extend_from_slice(b"]}");
    out.len()
}

fn no_locations_response(pin: &str, symbol_id: i64, opts: (u64, u64, u64)) -> Value {
    let mut response = json!({
        "snapshot_id": pin,
        "symbol_id": symbol_id,
        "scheme": "scip",
        "key": "mock-key",
        "raw_symbol": null,
        "lang": "c",
        "name": "mock_name",
        "kind": "function",
        "container": null,
        "signature": null,
        "params": null,
        "scope": null,
        "origin": "tree-sitter",
        "confidence": "low",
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
            "output_bytes": 0
        },
        "output_bytes": 0,
        "location_limit": opts.0,
        "max_output_bytes": opts.1,
        "max_source_read_bytes": opts.2
    });
    let bytes = core_json_bytes(&response) as u64;
    response["output_bytes"] = json!(bytes);
    response["work"]["output_bytes"] = json!(bytes);
    response
}

#[test]
fn mcp_symbol_details_real_git_scip_http_parity_options_and_errors() {
    let fx = Fixture::new();
    let api_id = fx.symbol_id(&fx.gen_b, ORIGIN_A, RAW_API_FN);
    let emoji_id = fx.symbol_id(&fx.gen_b, ORIGIN_A, RAW_EMOJI);
    assert_ne!(fx.commit_a, fx.commit_b);
    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let _server_a = start_server(binary, &fx.index, &fx.repo, port_a, Some(&fx.gen_a));
    let port_b = free_port();
    let _server_b = start_server(binary, &fx.index, &fx.repo, port_b, None);
    let proxy_a = RecordingProxy::start(port_a);
    let mut client = McpClient::start(binary, &proxy_a.url());
    let init = client.init();
    let instructions = init["result"]["instructions"].as_str().unwrap();
    for needle in [
        "openxref_symbol_details",
        "GET /api/v1/symbols/details",
        "closed 24-field",
        "locations_status",
        "partial",
        "output_bytes",
        "never UTF-16",
        "No capability preflight",
    ] {
        assert!(instructions.contains(needle), "{needle}: {instructions}");
    }
    let listed = client.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 29);
    let tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_symbol_details")
        .expect("openxref_symbol_details schema");
    assert_eq!(
        tool["inputSchema"]["required"],
        json!(["snapshot_id", "symbol_id"])
    );
    assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    assert_eq!(
        tool["inputSchema"]["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<std::collections::BTreeSet<_>>(),
        [
            "snapshot_id",
            "symbol_id",
            "location_limit",
            "max_output_bytes",
            "max_source_read_bytes"
        ]
        .into_iter()
        .collect()
    );
    assert_eq!(
        tool["inputSchema"]["properties"]["symbol_id"]["minimum"],
        i64::MIN
    );
    assert_eq!(
        tool["inputSchema"]["properties"]["symbol_id"]["maximum"],
        i64::MAX
    );
    assert_eq!(
        tool["inputSchema"]["properties"]["location_limit"]["default"],
        20
    );
    assert_eq!(
        tool["inputSchema"]["properties"]["max_output_bytes"]["default"],
        262144
    );
    assert_eq!(
        tool["inputSchema"]["properties"]["max_source_read_bytes"]["default"],
        8388608
    );
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    assert_eq!(tool["annotations"]["destructiveHint"], false);
    assert_eq!(tool["annotations"]["idempotentHint"], true);
    assert_eq!(tool["annotations"]["openWorldHint"], false);

    // Default call: exactly one GET, no fabricated options, complete 6-row
    // two-origin result, exact direct HTTP parity as structuredContent.
    proxy_a.take_requests();
    let result = client.call_tool(
        "openxref_symbol_details",
        json!({"snapshot_id": fx.gen_a, "symbol_id": api_id}),
    );
    let structured = assert_success(&result);
    let direct_path = details_path(&fx.gen_a, &api_id.to_string(), None, None, None);
    let requests = proxy_a.take_requests();
    assert_eq!(requests, vec![format!("GET {direct_path} HTTP/1.1")]);
    let (status, direct) = http_get(port_a, &direct_path).unwrap();
    assert_eq!(status, 200, "{direct}");
    assert_eq!(structured, &direct);
    assert_eq!(structured.as_object().unwrap().len(), 24);
    assert_eq!(structured["snapshot_id"], fx.gen_a);
    assert_eq!(structured["symbol_id"], api_id);
    assert_eq!(structured["location_limit"], 20);
    assert_eq!(structured["max_output_bytes"], 262144);
    assert_eq!(structured["max_source_read_bytes"], 8388608);
    assert_eq!(structured["locations_status"], "located");
    assert_eq!(structured["partial"], Value::Null);
    let locations = structured["locations"].as_array().unwrap();
    assert_eq!(locations.len(), 6);
    let origins: std::collections::BTreeSet<&str> = locations
        .iter()
        .map(|location| location["origin"].as_str().unwrap())
        .collect();
    assert_eq!(
        origins,
        [ORIGIN_A, ORIGIN_B]
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
    );
    for location in locations {
        assert_eq!(
            location.as_object().unwrap().len(),
            12,
            "closed location shape"
        );
        let role = location["role"].as_str().unwrap();
        assert!(matches!(role, "definition" | "declaration"));
        assert!(location["start_byte"].as_u64().unwrap() < location["end_byte"].as_u64().unwrap());
        assert_eq!(
            structured["output_bytes"], structured["work"]["output_bytes"],
            "output_bytes coupling"
        );
    }

    // K+1 lookahead partial: location_limit=5 returns 5 of 6 with has_more.
    let args = json!({
        "snapshot_id": fx.gen_a,
        "symbol_id": api_id,
        "location_limit": 5
    });
    let result = client.call_tool("openxref_symbol_details", args.clone());
    let structured = assert_success(&result);
    let direct_path = details_path(&fx.gen_a, &api_id.to_string(), Some("5"), None, None);
    assert_eq!(
        proxy_a.take_requests(),
        vec![format!("GET {direct_path} HTTP/1.1")]
    );
    let (status, direct) = http_get(port_a, &direct_path).unwrap();
    assert_eq!(status, 200);
    assert_eq!(structured, &direct);
    assert_eq!(structured["location_limit"], 5);
    assert_eq!(structured["locations"].as_array().unwrap().len(), 5);
    assert_eq!(structured["partial"]["reason"], "location_limit");
    assert_eq!(structured["partial"]["has_more_location_rows"], true);
    assert_eq!(structured["work"]["candidate_rows_read"], 6);

    // Explicit all-bounds options and emoji/CRLF raw byte coordinates.
    let result = client.call_tool(
        "openxref_symbol_details",
        json!({
            "snapshot_id": fx.gen_a,
            "symbol_id": emoji_id,
            "location_limit": 100,
            "max_output_bytes": 262144,
            "max_source_read_bytes": 67108864
        }),
    );
    let structured = assert_success(&result);
    let direct_path = details_path(
        &fx.gen_a,
        &emoji_id.to_string(),
        Some("100"),
        Some("262144"),
        Some("67108864"),
    );
    assert_eq!(
        proxy_a.take_requests(),
        vec![format!("GET {direct_path} HTTP/1.1")]
    );
    let (status, direct) = http_get(port_a, &direct_path).unwrap();
    assert_eq!(status, 200);
    assert_eq!(structured, &direct);
    assert_eq!(structured["location_limit"], 100);
    assert_eq!(structured["max_output_bytes"], 262144);
    assert_eq!(structured["max_source_read_bytes"], 67108864);
    let location = &structured["locations"][0];
    assert_eq!(location["path"], UNICODE_PATH);
    assert_eq!(location["line"], 1);
    assert_eq!(location["col"], 16);
    assert_eq!(location["end_col"], 24);
    assert_eq!(structured["locations_status"], "located");

    // Source read budget partial is preserved, never flattened to no-location.
    let result = client.call_tool(
        "openxref_symbol_details",
        json!({
            "snapshot_id": fx.gen_a,
            "symbol_id": api_id,
            "max_source_read_bytes": 1
        }),
    );
    let structured = assert_success(&result);
    let direct_path = details_path(&fx.gen_a, &api_id.to_string(), None, None, Some("1"));
    assert_eq!(
        proxy_a.take_requests(),
        vec![format!("GET {direct_path} HTTP/1.1")]
    );
    let (status, direct) = http_get(port_a, &direct_path).unwrap();
    assert_eq!(status, 200);
    assert_eq!(structured, &direct);
    assert_eq!(structured["partial"]["reason"], "source_read_budget");
    assert_eq!(structured["locations_status"], "no_readable_location");

    // Metadata budget too small maps to typed HTTP 500, not partial 200.
    let result = client.call_tool(
        "openxref_symbol_details",
        json!({
            "snapshot_id": fx.gen_a,
            "symbol_id": api_id,
            "max_output_bytes": 1
        }),
    );
    assert_error(&result, "symbol_details_output_byte_budget_too_small", 500);
    assert_eq!(proxy_a.take_requests().len(), 1);

    // Backend typed 409/404/400 pass through with exactly one GET.
    let result = client.call_tool(
        "openxref_symbol_details",
        json!({"snapshot_id": fx.gen_b, "symbol_id": api_id}),
    );
    assert_error(&result, "snapshot_mismatch", 409);
    assert!(result["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));
    assert_eq!(proxy_a.take_requests().len(), 1);
    // Non-empty raw whitespace pins are forwarded byte-literally; wrong pins
    // keep backend pin-priority 409 snapshot_mismatch with direct HTTP parity.
    for whitespace_pin in [" ", "\t", "\n", "\r\n"] {
        let result = client.call_tool(
            "openxref_symbol_details",
            json!({"snapshot_id": whitespace_pin, "symbol_id": api_id}),
        );
        assert_error(&result, "snapshot_mismatch", 409);
        let direct_path = details_path(whitespace_pin, &api_id.to_string(), None, None, None);
        assert_eq!(
            proxy_a.take_requests(),
            vec![format!("GET {direct_path} HTTP/1.1")]
        );
        let (status, direct) = http_get(port_a, &direct_path).unwrap();
        assert_eq!(status, 409, "{direct}");
        assert_eq!(result["result"]["structuredContent"], direct);
    }
    let result = client.call_tool(
        "openxref_symbol_details",
        json!({"snapshot_id": fx.gen_a, "symbol_id": i64::MAX}),
    );
    assert_error(&result, "not_found", 404);
    assert_eq!(proxy_a.take_requests().len(), 1);
    let result = client.call_tool(
        "openxref_symbol_details",
        json!({"snapshot_id": fx.gen_a, "symbol_id": 0}),
    );
    assert_error(&result, "bad_request", 400);
    assert_eq!(proxy_a.take_requests().len(), 1);
    // Wrong pin + <=0 keeps pin-priority 409.
    let result = client.call_tool(
        "openxref_symbol_details",
        json!({"snapshot_id": fx.gen_b, "symbol_id": -1}),
    );
    assert_error(&result, "snapshot_mismatch", 409);
    assert_eq!(proxy_a.take_requests().len(), 1);

    // Generation B is independently pinned and dirty worktree C never leaks.
    proxy_a.take_requests();
    let proxy_b = RecordingProxy::start(port_b);
    let mut client_b = McpClient::start(binary, &proxy_b.url());
    client_b.init();
    let result = client_b.call_tool(
        "openxref_symbol_details",
        json!({"snapshot_id": fx.gen_b, "symbol_id": api_id}),
    );
    let structured_b = assert_success(&result);
    let direct_path_b = details_path(&fx.gen_b, &api_id.to_string(), None, None, None);
    assert_eq!(
        proxy_b.take_requests(),
        vec![format!("GET {direct_path_b} HTTP/1.1")]
    );
    let (status, direct_b) = http_get(port_b, &direct_path_b).unwrap();
    assert_eq!(status, 200);
    assert_eq!(structured_b, &direct_b);
    assert_eq!(structured_b["snapshot_id"], fx.gen_b);
    assert_eq!(structured_b["locations_status"], "located");
    assert!(!structured_b.to_string().contains("dirty_live_symbol"));
    let _ = client.finish();
    let _ = client_b.finish();
}

#[test]
fn mcp_symbol_details_local_validation_zero_requests_and_raw_pin_encoding() {
    let special_pin = " A+B %2B & 中文 😀 ";
    let special_response = no_locations_response(special_pin, 7, (20, 262144, 8388608));
    let mock_response = special_response.clone();
    let mock = MockBackend::start(move |request| {
        assert_eq!(request.method, "GET");
        assert!(request.target.starts_with("/api/v1/symbols/details?"));
        mock_json(200, "OK", &mock_response)
    });
    let binary = env!("CARGO_BIN_EXE_xref");
    let mut client = McpClient::start(binary, &mock.url());
    client.init();
    mock.clear_requests();

    // Local structural errors: zero backend requests.
    for bad in [
        json!({}),
        json!({"snapshot_id": "", "symbol_id": 7}),
        json!({"snapshot_id": null, "symbol_id": 7}),
        json!({"snapshot_id": 1, "symbol_id": 7}),
        json!({"snapshot_id": "pin"}),
        json!({"snapshot_id": "pin", "symbol_id": null}),
        json!({"snapshot_id": "pin", "symbol_id": "7"}),
        json!({"snapshot_id": "pin", "symbol_id": true}),
        json!({"snapshot_id": "pin", "symbol_id": [7]}),
        json!({"snapshot_id": "pin", "symbol_id": {"id": 7}}),
        json!({"snapshot_id": "pin", "symbol_id": 7.0}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "extra": 1}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "location_limit": null}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "location_limit": 1.0}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "location_limit": "20"}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "location_limit": true}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "max_output_bytes": null}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "max_source_read_bytes": "8"}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "max_source_read_bytes": 1.5}),
    ] {
        let result = client.call_tool("openxref_symbol_details", bad.clone());
        assert_error(&result, "bad_request", 400);
        assert_eq!(result["result"]["structuredContent"]["retryable"], false);
        assert!(
            mock.requests().is_empty(),
            "local rejection must send zero GET: {bad}"
        );
    }
    // Raw out-of-signed-i64 literal is a local structural error with zero GET.
    for raw in [
        r#"{"snapshot_id":"pin","symbol_id":9223372036854775808}"#,
        r#"{"snapshot_id":"pin","symbol_id":18446744073709551616}"#,
        r#"{"snapshot_id":"pin","symbol_id":7,"location_limit":18446744073709551616}"#,
    ] {
        let result = client.request_raw_call_arguments("openxref_symbol_details", raw);
        assert_error(&result, "bad_request", 400);
        assert!(mock.requests().is_empty(), "overflow raw sent GET: {raw}");
    }

    // Raw pin with spaces/+ /%/Unicode is form-encoded exactly once; omitted
    // options are not fabricated; direct 24-field structuredContent (no wrapper).
    let result = client.call_tool(
        "openxref_symbol_details",
        json!({"snapshot_id": special_pin, "symbol_id": 7}),
    );
    let structured = assert_success(&result);
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    let expected_target = details_path(special_pin, "7", None, None, None);
    assert_eq!(requests[0].target, expected_target);
    assert_eq!(structured, &special_response);
    assert_eq!(structured.as_object().unwrap().len(), 24);
    mock.clear_requests();

    // Recorded exact encoding preserves literal percent and plus bytes.
    assert!(expected_target
        .contains("snapshot_id=%20A%2BB%20%252B%20%26%20%E4%B8%AD%E6%96%87%20%F0%9F%98%80%20"));

    // Representable business-range integers (0/negative/over-max) are forwarded
    // once; a mock 200 accepting them fails closed (internal), proving no clamp.
    let range_response = no_locations_response("pin", 7, (20, 262144, 8388608));
    let mock_range = MockBackend::start(move |_request| mock_json(200, "OK", &range_response));
    let mut client_range = McpClient::start(binary, &mock_range.url());
    client_range.init();
    for (field, value) in [
        ("location_limit", 0),
        ("location_limit", -1),
        ("location_limit", 101),
        ("max_output_bytes", 0),
        ("max_output_bytes", -5),
        ("max_output_bytes", 262145),
        ("max_source_read_bytes", 0),
        ("max_source_read_bytes", 8388609),
    ] {
        let mut args = json!({"snapshot_id": "pin", "symbol_id": 7});
        args[field] = json!(value);
        let result = client_range.call_tool("openxref_symbol_details", args);
        assert_error(&result, "internal", 500);
        assert_eq!(mock_range.requests().len(), 1);
        mock_range.clear_requests();
    }

    // Explicit valid options are forwarded as exact decimals.
    let response = no_locations_response("pin", 7, (100, 262144, 67108864));
    let mock2 = MockBackend::start(move |request| {
        assert_eq!(
            request.target,
            details_path("pin", "7", Some("100"), Some("262144"), Some("67108864"))
        );
        mock_json(200, "OK", &response)
    });
    let mut client2 = McpClient::start(binary, &mock2.url());
    client2.init();
    let result = client2.call_tool(
        "openxref_symbol_details",
        json!({
            "snapshot_id": "pin",
            "symbol_id": 7,
            "location_limit": 100,
            "max_output_bytes": 262144,
            "max_source_read_bytes": 67108864
        }),
    );
    let structured = assert_success(&result);
    assert_eq!(structured["location_limit"], 100);
    assert_eq!(structured["max_output_bytes"], 262144);
    assert_eq!(structured["max_source_read_bytes"], 67108864);
    assert_eq!(mock2.requests().len(), 1);
    let _ = client.finish();
    let _ = client2.finish();
    let _ = client_range.finish();
}

#[test]
fn mcp_symbol_details_malformed_backend_payloads_fail_closed() {
    let good = no_locations_response("pin", 7, (20, 262144, 8388608));
    let binary = env!("CARGO_BIN_EXE_xref");
    type Mutation = Box<dyn Fn(Value) -> Value>;
    let cases: Vec<(&str, Mutation)> = vec![
        (
            "wrong snapshot",
            Box::new(|mut r| {
                r["snapshot_id"] = json!("other");
                r
            }),
        ),
        (
            "missing field",
            Box::new(|mut r| {
                r.as_object_mut().unwrap().remove("scheme");
                r
            }),
        ),
        (
            "extra field",
            Box::new(|mut r| {
                r["extra"] = json!(1);
                r
            }),
        ),
        (
            "wrong symbol id",
            Box::new(|mut r| {
                r["symbol_id"] = json!(8);
                r
            }),
        ),
        (
            "null metadata type",
            Box::new(|mut r| {
                r["name"] = Value::Null;
                r
            }),
        ),
        (
            "forged output bytes",
            Box::new(|mut r| {
                let n = r["output_bytes"].as_u64().unwrap() + 1;
                r["output_bytes"] = json!(n);
                r
            }),
        ),
        (
            "work output mismatch",
            Box::new(|mut r| {
                r["work"]["output_bytes"] = json!(1);
                r
            }),
        ),
        (
            "wrong status",
            Box::new(|mut r| {
                r["locations_status"] = json!("located");
                r
            }),
        ),
        (
            "bad partial reason",
            Box::new(|mut r| {
                r["partial"] = json!({
                    "reason": "made_up",
                    "location_rows_accessed": 0,
                    "invalid_location_rows_skipped": 0,
                    "locations_returned": 0,
                    "has_more_location_rows": false
                });
                r
            }),
        ),
        (
            "bad work algorithm",
            Box::new(|mut r| {
                r["work"]["algorithm"] = json!("other");
                r
            }),
        ),
        (
            "option echo mismatch",
            Box::new(|mut r| {
                r["location_limit"] = json!(21);
                r
            }),
        ),
    ];
    for (label, mutate) in cases {
        let response = mutate(good.clone());
        let mock = MockBackend::start(move |_request| mock_json(200, "OK", &response));
        let mut client = McpClient::start(binary, &mock.url());
        client.init();
        let result = client.call_tool(
            "openxref_symbol_details",
            json!({"snapshot_id": "pin", "symbol_id": 7}),
        );
        if label == "wrong snapshot" {
            assert_error(&result, "snapshot_mismatch", 409);
        } else {
            assert_error(&result, "internal", 500);
        }
        assert_eq!(mock.requests().len(), 1, "{label}");
        let _ = client.finish();
    }
}

#[cfg(unix)]
#[test]
fn mcp_symbol_details_whitespace_only_generation_200_parity() {
    let fx = Fixture::new();
    let api_id = fx.symbol_id(&fx.gen_b, ORIGIN_A, RAW_API_FN);
    let raw_pin = " \t";
    fx.install_raw_generation(&fx.gen_b, raw_pin);
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let _server = start_server(binary, &fx.index, &fx.repo, port, Some(raw_pin));
    let proxy = RecordingProxy::start(port);
    let mut client = McpClient::start(binary, &proxy.url());
    client.init();
    proxy.take_requests();
    let result = client.call_tool(
        "openxref_symbol_details",
        json!({"snapshot_id": raw_pin, "symbol_id": api_id}),
    );
    let structured = assert_success(&result);
    let direct_path = details_path(raw_pin, &api_id.to_string(), None, None, None);
    assert_eq!(
        proxy.take_requests(),
        vec![format!("GET {direct_path} HTTP/1.1")]
    );
    let (status, direct) = http_get(port, &direct_path).unwrap();
    assert_eq!(status, 200, "{direct}");
    assert_eq!(structured, &direct);
    assert_eq!(structured["snapshot_id"], raw_pin);
    assert_eq!(structured["symbol_id"], api_id);
    assert_eq!(structured.as_object().unwrap().len(), 24);
    let _ = client.finish();
}
