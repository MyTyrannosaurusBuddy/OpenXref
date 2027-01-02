//! 真实 `xref serve` + 原始 MCP stdio/TCP HTTP 测试：`openxref_search` 的 #310
//! 显式字面 `mount` 全文搜索扩展与 #309 `scope_evidence=1` 证据校验。
//!
//! 真实 `.repo` 多 mount Git fixture：父 mount `a`、嵌套 `a/tools`、相邻
//! `a2`、Unicode/空格/`+`/`%2B` NFC/NFD mount，全部使用同名 project；固定
//! A/B snapshot pin、raw Git blob UTF-16 oracle、live dirty 隔离、子集索引、
//! legacy 单仓无 catalog 与真实 HTTP 逐字段对拍。受控旧 8 字段 mock 负控在
//! `crates/xref-cli/tests/mcp_stdio.rs`（父提交 fb7aaef 可从本地干净历史重建，
//! 本测试不额外构建旧二进制）。

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use xref_index::pipeline::{build_index, IndexOptions};

static SERIAL_TEST_LOCK: Mutex<()> = Mutex::new(());

const ROUTE: &str = "/api/v1/search";
const FICTIONAL_AUTHOR: &str = "Fictional Search Mount Author";
const FICTIONAL_EMAIL: &str = "fictional.mount.search@example.test";

const MOUNT_PARENT: &str = "a";
const MOUNT_NESTED: &str = "a/tools";
const MOUNT_SIBLING: &str = "a2";
const MOUNT_NFC: &str = "z café+100% 空格";
const MOUNT_NFD: &str = "z cafe\u{0301}+50% 空格";
const ALL_MOUNTS: [&str; 5] = [
    MOUNT_PARENT,
    MOUNT_NESTED,
    MOUNT_SIBLING,
    MOUNT_NFC,
    MOUNT_NFD,
];

const A_SAME: &str = "int mount_a(void) { return 11; } /* shared_needle */\nint mount_a_two(void) { return 12; } /* shared_needle */\nint mount_a_three(void) { return 13; } /* shared_needle */\nint mount_a_four(void) { return 14; } /* shared_needle */\n";
const A_TOOLS2: &str = "int mount_a_tools2(void) { return 15; } /* shared_needle */\n";
const NESTED_SAME: &str = "int mount_nested(void) { return 21; } /* shared_needle */\n";
const SIBLING_SAME: &str = "int mount_a2(void) { return 31; } /* shared_needle */\n";
const NFD_SAME: &str = "int mount_nfd(void) { return 71; } /* shared_needle */\n";
const TARGET_A_SAME: &str = "/* TARGET_A_MARKER shared_needle_alpha 1 */\nint target_a_one(void) { return 101; } /* shared_needle_beta 2 */\nint target_a_two(void) { return 102; } /* shared_needle_alpha 3 shared_needle_beta 4 */\nint target_a_three(void) { return 103; } /* shared_needle_gamma 5 */\nint target_a_four(void) { return 104; } /* shared_needle_omega 6 */\n";
const TARGET_A_SECOND: &str =
    "int target_second(void) { return 201; } /* shared_needle_second 7 */\n";
const TARGET_A_CRLF: &str =
    "标题 😀 shared_needle 中文\r\n第二行 😀😀 shared_needle end\r\nſhared_needle tail\r\n";
const TARGET_A_FOLD: &str = "ſhared_needle\n";
const TARGET_B_SAME: &str = "/* TARGET_B_MARKER shared_needle_delta 7 */\nint target_b_one(void) { return 301; } /* shared_needle_epsilon 8 */\n";
const TARGET_B_ONLY: &str = "int target_b_only(void) { return 302; } /* shared_needle_zeta 9 */\n";
const TARGET_B_CRLF: &str =
    "标题 😀 shared_needle B 中文\r\n第二行 😀😀 shared_needle end B\r\nſhared_needle tail B\r\n";
const DENSE_FILE: &str = "densehit\n";

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn git_output(root: &Path, args: &[&str]) -> Vec<u8> {
    let output = Command::new("git")
        .current_dir(root)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} failed to start: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed (status {:?}): stdout={} stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn git(root: &Path, args: &[&str]) -> String {
    String::from_utf8_lossy(&git_output(root, args))
        .trim()
        .to_string()
}

fn git_with_env(root: &Path, args: &[&str], env: &[(&str, &str)]) -> String {
    let mut command = Command::new("git");
    command.current_dir(root).args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    let output = command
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
    git(root, &["config", "user.name", FICTIONAL_AUTHOR]);
    git(root, &["config", "user.email", FICTIONAL_EMAIL]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.safecrlf", "false"]);
    git(root, &["config", "core.precomposeunicode", "false"]);
    git(root, &["config", "core.ignorecase", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all_at(root: &Path, message: &str, timestamp: u64) -> String {
    git(root, &["add", "-A"]);
    let date = format!("{timestamp} +0000");
    git_with_env(
        root,
        &["commit", "-q", "-m", message],
        &[("GIT_AUTHOR_DATE", &date), ("GIT_COMMITTER_DATE", &date)],
    );
    git(root, &["rev-parse", "HEAD"])
}

fn init_git_mount(
    root: &Path,
    mount: &str,
    branch: &str,
    timestamp: u64,
    files: &[(&str, &str)],
    message: &str,
) -> String {
    let mount_dir = root.join(mount);
    fs::create_dir_all(&mount_dir).unwrap();
    for (rel, content) in files {
        write(&mount_dir, rel, content);
    }
    git(&mount_dir, &["init", "-q"]);
    git(&mount_dir, &["config", "user.name", FICTIONAL_AUTHOR]);
    git(&mount_dir, &["config", "user.email", FICTIONAL_EMAIL]);
    git(&mount_dir, &["config", "core.autocrlf", "false"]);
    git(&mount_dir, &["config", "core.safecrlf", "false"]);
    git(&mount_dir, &["config", "core.precomposeunicode", "false"]);
    git(&mount_dir, &["config", "core.ignorecase", "false"]);
    git(&mount_dir, &["config", "core.quotepath", "false"]);
    git(&mount_dir, &["config", "commit.gpgsign", "false"]);
    git(
        &mount_dir,
        &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
    );
    git(&mount_dir, &["add", "."]);
    commit_all_at(&mount_dir, message, timestamp)
}

fn manifest_xml() -> String {
    let mut xml = String::from("<manifest>\n");
    for mount in ALL_MOUNTS {
        xml.push_str(&format!(
            "  <project name=\"shared/project\" path=\"{mount}\" revision=\"declared/{mount}\"/>\n"
        ));
    }
    xml.push_str("</manifest>\n");
    xml
}

fn current_generation(index: &Path) -> String {
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn build_generation(root: &Path, index: &Path) -> String {
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    current_generation(index)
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

fn http_get_raw(port: u16, path: &str) -> io::Result<(u16, Vec<u8>, Value)> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(60)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes())?;
    stream.flush()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let header_end = find_subsequence(&raw, b"\r\n\r\n")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing headers"))?;
    let headers = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid headers"))?;
    let status = headers
        .split("\r\n")
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid status"))?;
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
        body = decode_chunked(&body);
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
    Ok((status, body, value))
}

fn http_get(port: u16, path: &str) -> io::Result<(u16, Value)> {
    http_get_raw(port, path).map(|(status, _raw, value)| (status, value))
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

fn start_server(binary: &str, index: &Path, root: &Path, port: u16, snapshot_id: &str) -> Server {
    let child = Command::new(binary)
        .args(["serve", "-i"])
        .arg(index)
        .arg("-r")
        .arg(root)
        .args([
            "--snapshot",
            snapshot_id,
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

fn direct_search_path(args: &Value) -> String {
    let mut pairs: Vec<(&str, String)> = vec![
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
    if let Some(mount) = args.get("mount").and_then(Value::as_str) {
        pairs.push(("mount", mount.to_string()));
        pairs.push(("scope_evidence", "1".to_string()));
    }
    let query = pairs
        .iter()
        .map(|(key, value)| format!("{key}={}", percent_encode(value)))
        .collect::<Vec<_>>()
        .join("&");
    format!("{ROUTE}?{query}")
}

fn parse_request_line(line: &str) -> (String, String) {
    let mut parts = line.split_whitespace();
    (
        parts.next().unwrap_or("").to_string(),
        parts.next().unwrap_or("").to_string(),
    )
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
        self.send_message(&message)
    }

    fn send_message(&mut self, message: &Value) -> Value {
        let id = message["id"].clone();
        self.expected_responses += 1;
        let stdin = self.stdin.as_mut().expect("mcp stdin open");
        writeln!(stdin, "{}", serde_json::to_string(message).unwrap()).unwrap();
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
                "clientInfo": {"name": "mcp-search-mount-serve-test", "version": "1.0"}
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
                        thread_requests.lock().unwrap().push(request_line.clone());
                        let mut upstream = TcpStream::connect(("127.0.0.1", target_port)).unwrap();
                        upstream
                            .set_read_timeout(Some(Duration::from_secs(60)))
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

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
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

struct Fixture {
    _base: tempfile::TempDir,
    root: PathBuf,
    idx: PathBuf,
    generation_a: String,
    generation_b: String,
    commits_a: BTreeMap<&'static str, String>,
    commits_b: BTreeMap<&'static str, String>,
}

impl Fixture {
    fn new() -> Self {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("workspace");
        let idx = base.path().join("index");
        fs::create_dir_all(&root).unwrap();
        write(&root, ".repo/manifest.xml", &manifest_xml());

        let parent_dir = root.join(MOUNT_PARENT);
        let _ = init_git_mount(
            &root,
            MOUNT_PARENT,
            "actual-a",
            1700000100,
            &[
                ("src/same.c", A_SAME),
                ("tools2/sibling_prefix.c", A_TOOLS2),
            ],
            "parent initial",
        );
        let nested_a = init_git_mount(
            &root,
            MOUNT_NESTED,
            "actual-tools",
            1700000101,
            &[("src/same.c", NESTED_SAME)],
            "nested initial",
        );
        git(&parent_dir, &["add", "tools"]);
        let parent_a = commit_all_at(&parent_dir, "record nested tools gitlink", 1700000102);
        let sibling_a = init_git_mount(
            &root,
            MOUNT_SIBLING,
            "actual-a2",
            1700000103,
            &[("src/same.c", SIBLING_SAME)],
            "sibling initial",
        );
        let nfc_a = init_git_mount(
            &root,
            MOUNT_NFC,
            "actual-target",
            1700000105,
            &[
                ("src/same.c", TARGET_A_SAME),
                ("src/second.c", TARGET_A_SECOND),
                ("src/crlf_unicode.txt", TARGET_A_CRLF),
                ("src/fold_only.txt", TARGET_A_FOLD),
                ("src/dense.txt", &DENSE_FILE.repeat(501)),
            ],
            "target initial",
        );
        let nfd_a = init_git_mount(
            &root,
            MOUNT_NFD,
            "actual-nfd",
            1700000106,
            &[("src/nfd.c", NFD_SAME)],
            "nfd initial",
        );

        let report = build_index(&IndexOptions::new(&root, &idx)).unwrap();
        assert!(!report.noop);
        let generation_a = report.generation.clone();
        let mut commits_a = BTreeMap::new();
        commits_a.insert(MOUNT_PARENT, parent_a);
        commits_a.insert(MOUNT_NESTED, nested_a);
        commits_a.insert(MOUNT_SIBLING, sibling_a);
        commits_a.insert(MOUNT_NFC, nfc_a);
        commits_a.insert(MOUNT_NFD, nfd_a);

        let target = root.join(MOUNT_NFC);
        write(&target, "src/same.c", TARGET_B_SAME);
        write(&target, "src/b_only.c", TARGET_B_ONLY);
        write(&target, "src/crlf_unicode.txt", TARGET_B_CRLF);
        let nfc_b = commit_all_at(&target, "target B", 1700000300);
        let report_b = build_index(&IndexOptions::new(&root, &idx)).unwrap();
        assert!(!report_b.noop);
        let generation_b = report_b.generation.clone();
        let mut commits_b = commits_a.clone();
        commits_b.insert(MOUNT_NFC, nfc_b);
        Self {
            _base: base,
            root,
            idx,
            generation_a,
            generation_b,
            commits_a,
            commits_b,
        }
    }

    fn mount_dir(&self, mount: &str) -> PathBuf {
        self.root.join(mount)
    }

    fn commit_for(&self, mount: &str, generation: &str) -> String {
        if generation == self.generation_a {
            self.commits_a.get(mount).unwrap().clone()
        } else {
            assert_eq!(generation, self.generation_b);
            self.commits_b.get(mount).unwrap().clone()
        }
    }

    fn blobs(&self, generation: &str) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let mounts: &[(&str, &[&str])] = &[
            (MOUNT_PARENT, &["src/same.c", "tools2/sibling_prefix.c"]),
            (MOUNT_NESTED, &["src/same.c"]),
            (MOUNT_SIBLING, &["src/same.c"]),
            (
                MOUNT_NFC,
                &[
                    "src/same.c",
                    "src/second.c",
                    "src/b_only.c",
                    "src/crlf_unicode.txt",
                    "src/fold_only.txt",
                    "src/dense.txt",
                ],
            ),
            (MOUNT_NFD, &["src/nfd.c"]),
        ];
        for (mount, paths) in mounts {
            let commit = self.commit_for(mount, generation);
            let dir = self.mount_dir(mount);
            for rel in *paths {
                let spec = format!("{commit}:{rel}");
                let probe = Command::new("git")
                    .current_dir(&dir)
                    .args(["-c", "core.quotepath=false", "cat-file", "-e", &spec])
                    .output()
                    .unwrap();
                if !probe.status.success() {
                    continue;
                }
                let bytes = git_output(&dir, &["show", &spec]);
                let text = String::from_utf8(bytes).expect("fixture blobs are UTF-8");
                out.push((format!("{mount}/{rel}"), text));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }
}

fn owner_from_fixture_catalog(path: &str) -> Option<&'static str> {
    let mut mounts: Vec<&'static str> = ALL_MOUNTS.to_vec();
    mounts.sort_by_key(|mount| std::cmp::Reverse(mount.len()));
    mounts.into_iter().find(|mount| {
        path == *mount
            || path
                .strip_prefix(mount)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (index, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(index + 1);
        }
    }
    starts
}

fn hit_from_bytes(path: &str, content: &str, start: usize, end: usize) -> Value {
    let bytes = content.as_bytes();
    assert!(start < end && end <= bytes.len());
    assert!(content.is_char_boundary(start));
    assert!(content.is_char_boundary(end));
    let starts = line_starts(content);
    let line_idx = match starts.binary_search(&start) {
        Ok(index) => index,
        Err(index) => index.saturating_sub(1),
    };
    let line_start = starts[line_idx];
    let line_end = starts.get(line_idx + 1).copied().unwrap_or(content.len());
    let line_text = content[line_start..line_end].trim_end_matches(['\n', '\r']);
    let match_end_in_line = end
        .min(line_end)
        .saturating_sub(line_start)
        .min(line_text.len());
    let start_in_line = start - line_start;
    let start_character = content[line_start..start].encode_utf16().count() as u64;
    let end_character = content[line_start..end].encode_utf16().count() as u64;
    let highlight_start = line_text[..start_in_line].encode_utf16().count() as u64;
    let highlight_end = line_text[..match_end_in_line].encode_utf16().count() as u64;
    json!({
        "path": path,
        "kind": "match",
        "text": line_text,
        "start_byte": start as u64,
        "end_byte": end as u64,
        "start_line": line_idx as u64,
        "start_character": start_character,
        "end_line": line_idx as u64,
        "end_character": end_character,
        "highlight_start": highlight_start,
        "highlight_end": highlight_end,
    })
}

fn oracle_literal_hits(
    blobs: &[(String, String)],
    literal: &str,
    case_sensitive: bool,
    allowed: impl Fn(&str) -> bool,
) -> Vec<Value> {
    assert!(!literal.is_empty());
    let mut out = Vec::new();
    let needles: Vec<String> = if !case_sensitive && literal.strip_prefix('s').is_some() {
        vec![
            literal.to_string(),
            format!("ſ{}", literal.strip_prefix('s').unwrap_or("")),
        ]
    } else {
        vec![literal.to_string()]
    };
    for (path, content) in blobs {
        if !allowed(path) {
            continue;
        }
        let mut matches: Vec<(usize, usize)> = Vec::new();
        for needle in &needles {
            let mut from = 0usize;
            while let Some(relative) = content[from..].find(needle) {
                let start = from + relative;
                let end = start + needle.len();
                matches.push((start, end));
                from = end;
            }
        }
        matches.sort_unstable();
        matches.dedup();
        for (start, end) in matches {
            out.push(hit_from_bytes(path, content, start, end));
        }
    }
    out.sort_by(|a, b| {
        a["path"]
            .as_str()
            .cmp(&b["path"].as_str())
            .then(a["start_line"].as_u64().cmp(&b["start_line"].as_u64()))
            .then(
                a["start_character"]
                    .as_u64()
                    .cmp(&b["start_character"].as_u64()),
            )
    });
    out
}

fn assert_scoped_nine_fields(body: &Value) {
    let object = body
        .as_object()
        .unwrap_or_else(|| panic!("not object: {body}"));
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "candidate_files",
            "complete",
            "full_scan",
            "hits",
            "mount",
            "next_offset",
            "scanned_files",
            "snapshot_id",
            "truncated",
        ],
        "{body}"
    );
}

fn assert_safe_error(body: &Value, forbidden: &[String]) {
    let text = serde_json::to_string(body).unwrap();
    for needle in forbidden {
        assert!(
            !text.contains(needle),
            "error leaked forbidden {needle:?}: {body}"
        );
    }
}

fn call_scoped_ok(client: &mut McpClient, proxy: &RecordingProxy, port: u16, args: Value) -> Value {
    let expected_target = direct_search_path(&args);
    let before = proxy.requests().len();
    let result = client.call_tool("openxref_search", args.clone());
    assert_eq!(
        result["result"]["isError"], false,
        "args={args}: result={result}"
    );
    let requests = proxy.requests();
    assert_eq!(
        requests.len(),
        before + 1,
        "args={args}: exactly one backend GET, got {requests:?}"
    );
    let (method, target) = parse_request_line(requests.last().unwrap());
    assert_eq!(method, "GET", "args={args}");
    assert_eq!(
        target, expected_target,
        "args={args}: exact query order/once encoding"
    );
    let structured = &result["result"]["structuredContent"];
    let (status, direct) = http_get(port, &expected_target).unwrap();
    assert_eq!(status, 200, "args={args}: direct={direct}");
    assert_scoped_nine_fields(&direct);
    assert_eq!(
        structured["response"], direct,
        "args={args}: MCP response must equal direct HTTP scoped nine fields"
    );
    assert_eq!(structured["snapshot_id"], args["snapshot_id"]);
    let requested_mount = args["mount"].as_str().unwrap();
    assert_eq!(
        structured["requested"],
        json!({
            "q": args["q"],
            "limit": args.get("limit").cloned().unwrap_or(Value::Null),
            "offset": args.get("offset").cloned().unwrap_or(Value::Null),
            "mount": requested_mount,
        })
    );
    assert_eq!(
        structured["provenance"],
        json!({
            "endpoint": ROUTE,
            "snapshot_id": args["snapshot_id"],
            "mount": direct["mount"],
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
    assert_eq!(
        serde_json::from_str::<Value>(text).unwrap(),
        *structured,
        "args={args}: text JSON equals structuredContent"
    );
    structured.clone()
}

fn check_error_parity(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: u16,
    args: Value,
    expected_status: u16,
    expected_code: &str,
    forbidden: &[String],
) -> Value {
    let expected_target = direct_search_path(&args);
    let before = proxy.requests().len();
    let result = client.call_tool("openxref_search", args.clone());
    assert_eq!(
        result["result"]["isError"], true,
        "args={args}: result={result}"
    );
    let requests = proxy.requests();
    assert_eq!(
        requests.len(),
        before + 1,
        "args={args}: exactly one backend GET, got {requests:?}"
    );
    let (method, target) = parse_request_line(requests.last().unwrap());
    assert_eq!(method, "GET");
    assert_eq!(target, expected_target);
    let (status, direct) = http_get(port, &expected_target).unwrap();
    assert_eq!(status, expected_status, "args={args}: direct={direct}");
    let structured = &result["result"]["structuredContent"];
    assert_eq!(
        structured, &direct,
        "args={args}: MCP error must equal direct HTTP error"
    );
    assert!(structured.get("response").is_none(), "args={args}");
    assert_eq!(
        result["result"]["_meta"]["http_status"], expected_status as u64,
        "args={args}"
    );
    if expected_code == "snapshot_mismatch" {
        assert!(
            result["result"]["_meta"]["hint"]
                .as_str()
                .unwrap()
                .contains("re-pin"),
            "args={args}"
        );
    }
    assert_eq!(structured["code"], expected_code, "args={args}");
    assert_safe_error(structured, forbidden);
    structured.clone()
}

#[test]
fn mcp_search_mount_real_git_ab_stdio_tcp_oracle_pages_and_errors() {
    let _serial = SERIAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let fx = Fixture::new();
    let gen_a = fx.generation_a.clone();
    let gen_b = fx.generation_b.clone();
    let blobs_a = fx.blobs(&gen_a);
    let blobs_b = fx.blobs(&gen_b);
    let oracle_a_ci = oracle_literal_hits(&blobs_a, "shared_needle", false, |path| {
        owner_from_fixture_catalog(path) == Some(MOUNT_NFC)
    });
    let oracle_a_cs = oracle_literal_hits(&blobs_a, "shared_needle", true, |path| {
        owner_from_fixture_catalog(path) == Some(MOUNT_NFC)
    });
    let oracle_b_ci = oracle_literal_hits(&blobs_b, "shared_needle", false, |path| {
        owner_from_fixture_catalog(path) == Some(MOUNT_NFC)
    });
    let oracle_b_cs = oracle_literal_hits(&blobs_b, "shared_needle", true, |path| {
        owner_from_fixture_catalog(path) == Some(MOUNT_NFC)
    });
    assert_eq!(oracle_a_ci.len(), 11);
    assert_eq!(oracle_a_cs.len(), 9);
    assert_eq!(oracle_b_ci.len(), 8);
    assert_eq!(oracle_b_cs.len(), 6);
    let crlf_hit = oracle_a_ci
        .iter()
        .find(|hit| {
            hit["path"] == format!("{MOUNT_NFC}/src/crlf_unicode.txt") && hit["start_line"] == 1
        })
        .expect("CRLF second-line UTF-16 hit");
    assert_eq!(crlf_hit["text"], "第二行 😀😀 shared_needle end");
    assert_eq!(crlf_hit["start_character"], 9);
    assert_eq!(crlf_hit["end_character"], 22);
    assert_eq!(crlf_hit["start_byte"], 53);
    assert_eq!(crlf_hit["end_byte"], 66);
    let fold_hit = oracle_a_ci
        .iter()
        .find(|hit| hit["path"] == format!("{MOUNT_NFC}/src/fold_only.txt"))
        .expect("Unicode simple-fold hit");
    assert_eq!(fold_hit["text"], "ſhared_needle");
    assert_eq!(fold_hit["start_byte"], 0);
    assert_eq!(fold_hit["end_byte"], 14);
    assert_eq!(fold_hit["start_character"], 0);
    assert_eq!(fold_hit["end_character"], 13);

    // 子集索引（仅选中嵌套 mount 与 NFC mount）以及 legacy 单仓索引。
    let subset_index = fx._base.path().join("index-subset");
    let mut subset_opts = IndexOptions::new(&fx.root, &subset_index);
    subset_opts.selected_mounts = Some(vec![MOUNT_NESTED.to_string(), MOUNT_NFC.to_string()]);
    let subset_report = build_index(&subset_opts).unwrap();
    let subset_gen = subset_report.generation.clone();

    let legacy_root = fx._base.path().join("legacy repo 空格");
    let legacy_index = fx._base.path().join("legacy index 目录");
    init_repo(&legacy_root);
    write(
        &legacy_root,
        "src/main.c",
        "int legacy(void) { return 1; } /* shared_needle */\n",
    );
    let _ = commit_all_at(&legacy_root, "legacy fictional", 1700000200);
    let legacy_gen = build_generation(&legacy_root, &legacy_index);

    // live dirty/untracked 内容写入索引 B 之后，固定快照不得泄漏。
    let nfc_dir = fx.mount_dir(MOUNT_NFC);
    write(
        &nfc_dir,
        "src/dirty_scope_only.txt",
        "dirty_scope_only shared_needle\n",
    );
    write(
        &nfc_dir,
        "src/b_only.c",
        "DIRTY_LIVE_MARKER int dirty_live(void) { return 999; } /* shared_needle */\n",
    );

    let binary = env!("CARGO_BIN_EXE_xref");
    let forbidden = vec![
        fx._base.path().to_string_lossy().into_owned(),
        fx.root.to_string_lossy().into_owned(),
        fx.idx.to_string_lossy().into_owned(),
        nfc_dir.to_string_lossy().into_owned(),
        fx.mount_dir(MOUNT_NFD).to_string_lossy().into_owned(),
        fx.mount_dir(MOUNT_NESTED).to_string_lossy().into_owned(),
        fx.mount_dir(MOUNT_SIBLING).to_string_lossy().into_owned(),
        FICTIONAL_AUTHOR.to_string(),
        FICTIONAL_EMAIL.to_string(),
        "fatal:".to_string(),
        "workspace_repositories".to_string(),
        "manifest.json".to_string(),
    ];

    let port_a = free_port();
    let server_a = start_server(binary, &fx.idx, &fx.root, port_a, &gen_a);
    let proxy_a = RecordingProxy::start(port_a);
    let mut client_a = McpClient::start(binary, &proxy_a.url());
    let init_a = client_a.init();
    let instructions = init_a["result"]["instructions"].as_str().unwrap();
    for needle in [
        "openxref_search",
        "scope_evidence=1",
        "requested.mount",
        "provenance.mount",
    ] {
        assert!(instructions.contains(needle), "{needle}: {instructions}");
    }

    let port_b = free_port();
    let server_b = start_server(binary, &fx.idx, &fx.root, port_b, &gen_b);
    let proxy_b = RecordingProxy::start(port_b);
    let mut client_b = McpClient::start(binary, &proxy_b.url());
    client_b.init();

    let port_subset = free_port();
    let server_subset = start_server(binary, &subset_index, &fx.root, port_subset, &subset_gen);
    let proxy_subset = RecordingProxy::start(port_subset);
    let mut client_subset = McpClient::start(binary, &proxy_subset.url());
    client_subset.init();

    let port_legacy = free_port();
    let server_legacy = start_server(
        binary,
        &legacy_index,
        &legacy_root,
        port_legacy,
        &legacy_gen,
    );
    let proxy_legacy = RecordingProxy::start(port_legacy);
    let mut client_legacy = McpClient::start(binary, &proxy_legacy.url());
    client_legacy.init();

    // tools/list 保持原 27 工具顺序，仅 openxref_search 增加可选 mount 属性。
    let listed = client_a.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 29);
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec![
            "openxref_workspace",
            "openxref_file",
            "openxref_xref",
            "openxref_refs",
            "openxref_relationships",
            "openxref_search",
            "openxref_search_ast",
            "openxref_search_literal",
            "openxref_context",
            "openxref_symbols_qualified",
            "openxref_symbols_location",
            "openxref_symbols_prefix",
            "openxref_symbols_prefix_pages",
            "openxref_file_find",
            "openxref_file_blame",
            "openxref_file_history",
            "openxref_file_diff",
            "openxref_directory_history",
            "openxref_file_history_pages",
            "openxref_directory_history_pages",
            "openxref_include",
            "openxref_file_symbols",
            "openxref_symbols_substring",
            "openxref_files_basename",
            "openxref_symbol_details",
            "openxref_relationship_neighborhood",
            "openxref_mount_file_diff",
            "openxref_mount_file_history",
            "openxref_mount_file_blame",
        ]
    );
    let search_tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_search")
        .unwrap();
    assert_eq!(
        search_tool["inputSchema"]["required"],
        json!(["snapshot_id", "q"])
    );
    assert_eq!(
        search_tool["inputSchema"]["properties"]["mount"]["type"],
        "string"
    );

    // Real A generation scoped calls: every mount's hits equal raw Git blob
    // oracle and direct HTTP nine-field response (including nested/sibling/
    // Unicode NFC/NFD same project names and UTF-16 CRLF/non-BMP coordinates).
    for mount in ALL_MOUNTS {
        let expected_hits = oracle_literal_hits(&blobs_a, "shared_needle", false, |path| {
            owner_from_fixture_catalog(path) == Some(mount)
        });
        assert!(!expected_hits.is_empty(), "{mount}");
        let args = json!({
            "snapshot_id": gen_a,
            "q": "shared_needle",
            "limit": 100,
            "mount": mount,
        });
        let structured = call_scoped_ok(&mut client_a, &proxy_a, port_a, args);
        let response = &structured["response"];
        assert_eq!(response["mount"], mount);
        assert_eq!(response["hits"], json!(expected_hits), "{mount}");
        assert_eq!(response["snapshot_id"], gen_a);
        assert_eq!(response["complete"], true);
        assert_eq!(response["truncated"], false);
        assert_eq!(response["next_offset"], Value::Null);
        for hit in response["hits"].as_array().unwrap() {
            assert_eq!(
                owner_from_fixture_catalog(hit["path"].as_str().unwrap()),
                Some(mount),
                "hit leaked outside {mount}: {hit}"
            );
        }
    }
    // Explicit case-sensitive oracle at A.
    let cs_a = call_scoped_ok(
        &mut client_a,
        &proxy_a,
        port_a,
        json!({
            "snapshot_id": gen_a,
            "q": "case:yes shared_needle",
            "limit": 100,
            "mount": MOUNT_NFC,
        }),
    );
    assert_eq!(cs_a["response"]["hits"], json!(oracle_a_cs));

    // B generation changed/added content, UTF-16 oracle parity and Unicode
    // NFC/NFD distinct literal selection (no normalization/case folding).
    let b_nfc = call_scoped_ok(
        &mut client_b,
        &proxy_b,
        port_b,
        json!({
            "snapshot_id": gen_b,
            "q": "shared_needle",
            "limit": 100,
            "mount": MOUNT_NFC,
        }),
    );
    assert_eq!(b_nfc["response"]["hits"], json!(oracle_b_ci));
    assert_eq!(b_nfc["response"]["mount"], MOUNT_NFC);
    let b_nfd = call_scoped_ok(
        &mut client_b,
        &proxy_b,
        port_b,
        json!({
            "snapshot_id": gen_b,
            "q": "shared_needle",
            "limit": 100,
            "mount": MOUNT_NFD,
        }),
    );
    assert_eq!(b_nfd["response"]["mount"], MOUNT_NFD);
    assert_eq!(
        b_nfd["response"]["hits"][0]["path"],
        format!("{MOUNT_NFD}/src/nfd.c")
    );
    let b_cs = call_scoped_ok(
        &mut client_b,
        &proxy_b,
        port_b,
        json!({
            "snapshot_id": gen_b,
            "q": "case:yes shared_needle",
            "limit": 100,
            "mount": MOUNT_NFC,
        }),
    );
    assert_eq!(b_cs["response"]["hits"], json!(oracle_b_cs));

    // Dirty live/untracked isolation: fixed B returns empty dirty hits while
    // still carrying evaluator-resolved mount evidence.
    let dirty = call_scoped_ok(
        &mut client_b,
        &proxy_b,
        port_b,
        json!({
            "snapshot_id": gen_b,
            "q": "dirty_scope_only",
            "limit": 10,
            "mount": MOUNT_NFC,
        }),
    );
    assert_eq!(dirty["response"]["hits"], json!([]));
    assert_eq!(dirty["response"]["mount"], MOUNT_NFC);
    assert_eq!(dirty["response"]["complete"], true);
    let dirty_marker = call_scoped_ok(
        &mut client_b,
        &proxy_b,
        port_b,
        json!({
            "snapshot_id": gen_b,
            "q": "DIRTY_LIVE_MARKER",
            "limit": 10,
            "mount": MOUNT_NFC,
        }),
    );
    assert_eq!(dirty_marker["response"]["hits"], json!([]));
    assert_eq!(dirty_marker["response"]["mount"], MOUNT_NFC);

    // Global top-K filled by mount `a` while scoped K for the Unicode mount
    // still returns its own first K (no post-filter/fallback). The global
    // negative control is an actual unscoped MCP call with unchanged wrapper.
    let global_args = json!({
        "snapshot_id": gen_b,
        "q": "case:yes shared_needle",
        "limit": 3,
    });
    let global_target = direct_search_path(&global_args);
    let before_global = proxy_b.requests().len();
    let global_result = client_b.call_tool("openxref_search", global_args.clone());
    assert_eq!(global_result["result"]["isError"], false, "{global_result}");
    assert_eq!(proxy_b.requests().len(), before_global + 1);
    let (global_method, global_request_target) =
        parse_request_line(proxy_b.requests().last().unwrap());
    assert_eq!(global_method, "GET");
    assert_eq!(global_request_target, global_target);
    assert!(!global_request_target.contains("mount="));
    assert!(!global_request_target.contains("scope_evidence="));
    let (global_status, global_direct) = http_get(port_b, &global_target).unwrap();
    assert_eq!(global_status, 200, "{global_direct}");
    let global_structured = &global_result["result"]["structuredContent"];
    assert_eq!(global_structured["response"], global_direct);
    assert!(global_direct.get("mount").is_none());
    assert_eq!(
        global_structured["requested"],
        json!({"q": "case:yes shared_needle", "limit": 3, "offset": null})
    );
    assert!(global_structured["requested"].get("mount").is_none());
    assert!(global_structured["provenance"].get("mount").is_none());
    assert!(global_direct["hits"]
        .as_array()
        .unwrap()
        .iter()
        .all(|hit| hit["path"] == "a/src/same.c"));
    let scoped_k = call_scoped_ok(
        &mut client_b,
        &proxy_b,
        port_b,
        json!({
            "snapshot_id": gen_b,
            "q": "case:yes shared_needle",
            "limit": 3,
            "mount": MOUNT_NFC,
        }),
    );
    assert_eq!(scoped_k["response"]["hits"], json!(oracle_b_cs[..3]));
    assert_eq!(scoped_k["response"]["truncated"], true);
    assert_eq!(scoped_k["response"]["complete"], false);
    assert_eq!(scoped_k["response"]["next_offset"], 3);

    // Explicit page 1/page 2 use same pin+mount+offset; empty tails at offset
    // 100/10000 still carry resolved mount evidence and nine fields.
    let page1 = call_scoped_ok(
        &mut client_a,
        &proxy_a,
        port_a,
        json!({
            "snapshot_id": gen_a,
            "q": "shared_needle",
            "limit": 3,
            "offset": 0,
            "mount": MOUNT_NFC,
        }),
    );
    assert_eq!(page1["response"]["hits"], json!(oracle_a_ci[..3]));
    assert_eq!(page1["response"]["next_offset"], 3);
    assert_eq!(page1["response"]["complete"], false);
    assert_eq!(page1["response"]["truncated"], true);
    let page2 = call_scoped_ok(
        &mut client_a,
        &proxy_a,
        port_a,
        json!({
            "snapshot_id": gen_a,
            "q": "shared_needle",
            "limit": 3,
            "offset": 3,
            "mount": MOUNT_NFC,
        }),
    );
    assert_eq!(page2["response"]["hits"], json!(oracle_a_ci[3..6]));
    assert_eq!(page2["response"]["next_offset"], 6);
    assert_eq!(page2["response"]["complete"], false);
    assert_eq!(page2["response"]["mount"], MOUNT_NFC);
    // Unscoped global empty tail at offset=100 stays the original eight-field
    // no-mount response while the scoped tail below still proves mount scope.
    let global_tail_args = json!({
        "snapshot_id": gen_a,
        "q": "shared_needle",
        "limit": 3,
        "offset": 100,
    });
    let global_tail_target = direct_search_path(&global_tail_args);
    let before_global_tail = proxy_a.requests().len();
    let global_tail = client_a.call_tool("openxref_search", global_tail_args);
    assert_eq!(global_tail["result"]["isError"], false, "{global_tail}");
    assert_eq!(proxy_a.requests().len(), before_global_tail + 1);
    let (global_tail_method, global_tail_request) =
        parse_request_line(proxy_a.requests().last().unwrap());
    assert_eq!(global_tail_method, "GET");
    assert_eq!(global_tail_request, global_tail_target);
    assert!(!global_tail_request.contains("mount="));
    assert!(!global_tail_request.contains("scope_evidence="));
    let (global_tail_status, global_tail_direct) = http_get(port_a, &global_tail_target).unwrap();
    assert_eq!(global_tail_status, 200);
    let global_tail_structured = &global_tail["result"]["structuredContent"];
    assert_eq!(global_tail_structured["response"], global_tail_direct);
    assert_eq!(global_tail_direct["hits"], json!([]));
    assert_eq!(global_tail_direct["complete"], true);
    assert!(global_tail_direct.get("mount").is_none());
    assert!(global_tail_structured["requested"].get("mount").is_none());
    assert!(global_tail_structured["provenance"].get("mount").is_none());
    let tail_100 = call_scoped_ok(
        &mut client_a,
        &proxy_a,
        port_a,
        json!({
            "snapshot_id": gen_a,
            "q": "shared_needle",
            "limit": 3,
            "offset": 100,
            "mount": MOUNT_NFC,
        }),
    );
    assert_eq!(tail_100["response"]["hits"], json!([]));
    assert_eq!(tail_100["response"]["next_offset"], Value::Null);
    assert_eq!(tail_100["response"]["complete"], true);
    assert_eq!(tail_100["response"]["mount"], MOUNT_NFC);
    assert_eq!(tail_100["provenance"]["mount"], MOUNT_NFC);
    let tail_10000 = call_scoped_ok(
        &mut client_a,
        &proxy_a,
        port_a,
        json!({
            "snapshot_id": gen_a,
            "q": "shared_needle",
            "offset": 10000,
            "mount": MOUNT_NFC,
        }),
    );
    assert_eq!(tail_10000["response"]["hits"], json!([]));
    assert_eq!(tail_10000["response"]["next_offset"], Value::Null);
    assert_eq!(tail_10000["response"]["complete"], true);
    assert_eq!(tail_10000["response"]["mount"], MOUNT_NFC);
    assert_eq!(tail_10000["requested"]["limit"], Value::Null);
    assert_eq!(tail_10000["requested"]["mount"], MOUNT_NFC);

    // Dense single-file tail: partial page then empty complete=false and
    // next_offset=null legal per-file cap, still carrying mount evidence.
    let dense_page = call_scoped_ok(
        &mut client_b,
        &proxy_b,
        port_b,
        json!({
            "snapshot_id": gen_b,
            "q": "densehit",
            "limit": 100,
            "offset": 0,
            "mount": MOUNT_NFC,
        }),
    );
    assert_eq!(
        dense_page["response"]["hits"].as_array().unwrap().len(),
        100
    );
    assert_eq!(dense_page["response"]["truncated"], true);
    assert_eq!(dense_page["response"]["complete"], false);
    assert_eq!(dense_page["response"]["next_offset"], 100);
    let dense_tail = call_scoped_ok(
        &mut client_b,
        &proxy_b,
        port_b,
        json!({
            "snapshot_id": gen_b,
            "q": "densehit",
            "limit": 100,
            "offset": 500,
            "mount": MOUNT_NFC,
        }),
    );
    assert_eq!(dense_tail["response"]["hits"], json!([]));
    assert_eq!(dense_tail["response"]["truncated"], true);
    assert_eq!(dense_tail["response"]["complete"], false);
    assert_eq!(dense_tail["response"]["next_offset"], Value::Null);
    assert_eq!(dense_tail["response"]["mount"], MOUNT_NFC);

    // Short literal full scan, regex, no-hit and absence of auto-paging.
    let short_full = call_scoped_ok(
        &mut client_a,
        &proxy_a,
        port_a,
        json!({
            "snapshot_id": gen_a,
            "q": "case:yes qz",
            "limit": 10,
            "mount": MOUNT_NFC,
        }),
    );
    assert_eq!(short_full["response"]["hits"], json!([]));
    assert_eq!(short_full["response"]["full_scan"], true);
    assert_eq!(short_full["response"]["complete"], true);
    let regex = call_scoped_ok(
        &mut client_a,
        &proxy_a,
        port_a,
        json!({
            "snapshot_id": gen_a,
            "q": "case:yes /shared_needle_epsilon/",
            "limit": 100,
            "mount": MOUNT_NFC,
        }),
    );
    assert_eq!(regex["response"]["mount"], MOUNT_NFC);
    let no_hit = call_scoped_ok(
        &mut client_a,
        &proxy_a,
        port_a,
        json!({
            "snapshot_id": gen_a,
            "q": "case:yes no_such_mount_needle_xyz",
            "limit": 10,
            "mount": MOUNT_NFC,
        }),
    );
    assert_eq!(no_hit["response"]["hits"], json!([]));
    assert_eq!(no_hit["response"]["mount"], MOUNT_NFC);
    assert_eq!(no_hit["response"]["complete"], true);
    let partial = call_scoped_ok(
        &mut client_a,
        &proxy_a,
        port_a,
        json!({
            "snapshot_id": gen_a,
            "q": "shared_needle",
            "limit": 2,
            "offset": 0,
            "mount": MOUNT_NFC,
        }),
    );
    assert_eq!(partial["response"]["hits"], json!(oracle_a_ci[..2]));
    assert_eq!(partial["response"]["truncated"], true);
    assert_eq!(partial["response"]["complete"], false);
    assert_eq!(partial["response"]["next_offset"], 2);

    // Local structural mount rejects (zero backend GET) and existing limit
    // 1..=200 local validation still applies when mount is present.
    let before_local = proxy_a.requests().len();
    for invalid in [
        json!({"snapshot_id": gen_a, "q": "needle", "mount": null}),
        json!({"snapshot_id": gen_a, "q": "needle", "mount": true}),
        json!({"snapshot_id": gen_a, "q": "needle", "mount": 7}),
        json!({"snapshot_id": gen_a, "q": "needle", "mount": []}),
        json!({"snapshot_id": gen_a, "q": "needle", "mount": {}}),
        json!({"snapshot_id": gen_a, "q": "needle", "mount": "a", "limit": 0}),
        json!({"snapshot_id": gen_a, "q": "needle", "mount": "a", "limit": 201}),
    ] {
        let result = client_a.call_tool("openxref_search", invalid.clone());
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
        proxy_a.requests().len(),
        before_local,
        "local structural mount/limit errors must send zero backend GETs"
    );

    // Unknown/unselected/legacy/wrong pin/invalid selector typed errors with
    // direct HTTP parity and no private path/config leakage.
    let invalid_selectors = [
        ("empty", "", 400, "bad_request"),
        ("trailing_slash", "a/", 400, "bad_request"),
        ("double_slash", "a//b", 400, "bad_request"),
        ("dotdot", "a/../b", 400, "bad_request"),
        ("leading_slash", "/a", 400, "bad_request"),
        ("backslash", "a\\b", 400, "bad_request"),
        ("colon", "a:b", 400, "bad_request"),
        ("unknown", "missing", 404, "not_found"),
        ("project_name_not_mount", "shared/project", 404, "not_found"),
        ("case_folded_mount", "A", 404, "not_found"),
        // NFC/NFD 不做 Unicode 规范化：NFC mount 的 NFD 拼写与 NFD mount 的
        // NFC 拼写都不是 catalog 字面 mount，必须 404 而不是归一化命中。
        (
            "nfd_spelling_of_nfc_mount",
            "z cafe\u{0301}+100% 空格",
            404,
            "not_found",
        ),
        (
            "nfc_spelling_of_nfd_mount",
            "z café+50% 空格",
            404,
            "not_found",
        ),
        (
            "double_encoded_plus_percent",
            "z café%2B100% 空格",
            404,
            "not_found",
        ),
    ];
    for (label, selector, expected_status, expected_code) in invalid_selectors {
        let error = check_error_parity(
            &mut client_b,
            &proxy_b,
            port_b,
            json!({
                "snapshot_id": gen_b,
                "q": "shared_needle",
                "mount": selector,
            }),
            expected_status,
            expected_code,
            &forbidden,
        );
        assert_eq!(error["code"], expected_code, "{label}");
    }

    // 固定 A/B 代错 pin：跨代 409 snapshot_mismatch（MCP 200/HTTP 错误均
    // 保持原 typed 409 + re-pin hint，不自动切代/不 fallback）。
    for (client, proxy, port, args) in [
        (
            &mut client_b,
            &proxy_b,
            port_b,
            json!({
                "snapshot_id": gen_a,
                "q": "shared_needle",
                "mount": MOUNT_NFC,
            }),
        ),
        (
            &mut client_a,
            &proxy_a,
            port_a,
            json!({
                "snapshot_id": gen_b,
                "q": "shared_needle",
                "mount": MOUNT_NFC,
            }),
        ),
    ] {
        let error = check_error_parity(
            client,
            proxy,
            port,
            args,
            409,
            "snapshot_mismatch",
            &forbidden,
        );
        assert_eq!(error["code"], "snapshot_mismatch");
    }

    // subset：选中 mount 成功且带证据；未选中/未知 mount 404。
    let subset_ok = call_scoped_ok(
        &mut client_subset,
        &proxy_subset,
        port_subset,
        json!({
            "snapshot_id": subset_gen,
            "q": "shared_needle",
            "mount": MOUNT_NFC,
        }),
    );
    assert_eq!(subset_ok["response"]["mount"], MOUNT_NFC);
    let subset_nested = call_scoped_ok(
        &mut client_subset,
        &proxy_subset,
        port_subset,
        json!({
            "snapshot_id": subset_gen,
            "q": "shared_needle",
            "mount": MOUNT_NESTED,
        }),
    );
    assert_eq!(subset_nested["response"]["mount"], MOUNT_NESTED);
    for unselected in [MOUNT_PARENT, MOUNT_SIBLING, MOUNT_NFD, "missing"] {
        let error = check_error_parity(
            &mut client_subset,
            &proxy_subset,
            port_subset,
            json!({
                "snapshot_id": subset_gen,
                "q": "shared_needle",
                "mount": unselected,
            }),
            404,
            "not_found",
            &forbidden,
        );
        assert_eq!(error["code"], "not_found");
    }

    // legacy 单仓无显式 workspace mount catalog：409
    // mount_search_catalog_unavailable typed 错误原样透传，不伪造成功证据。
    let legacy_error = check_error_parity(
        &mut client_legacy,
        &proxy_legacy,
        port_legacy,
        json!({
            "snapshot_id": legacy_gen,
            "q": "shared_needle",
            "mount": MOUNT_PARENT,
        }),
        409,
        "mount_search_catalog_unavailable",
        &forbidden,
    );
    assert_eq!(legacy_error["code"], "mount_search_catalog_unavailable");

    // HTTP 复合优先级：offset>10000 先于 selector（400），wrong pin 先于
    // offset/selector（409），不本地重排（除既有 limit 1..=200 本地校验）。
    let offset_before_selector = check_error_parity(
        &mut client_b,
        &proxy_b,
        port_b,
        json!({
            "snapshot_id": gen_b,
            "q": "shared_needle",
            "mount": "missing",
            "offset": 10001,
        }),
        400,
        "bad_request",
        &forbidden,
    );
    assert_eq!(offset_before_selector["code"], "bad_request");
    let offset_ok_selector_404 = check_error_parity(
        &mut client_b,
        &proxy_b,
        port_b,
        json!({
            "snapshot_id": gen_b,
            "q": "shared_needle",
            "mount": "missing",
            "offset": 100,
        }),
        404,
        "not_found",
        &forbidden,
    );
    assert_eq!(offset_ok_selector_404["code"], "not_found");
    let wrong_pin_before_offset = check_error_parity(
        &mut client_b,
        &proxy_b,
        port_b,
        json!({
            "snapshot_id": gen_a,
            "q": "shared_needle",
            "mount": MOUNT_NFC,
            "offset": 10001,
        }),
        409,
        "snapshot_mismatch",
        &forbidden,
    );
    assert_eq!(wrong_pin_before_offset["code"], "snapshot_mismatch");
    let wrong_pin_before_selector = check_error_parity(
        &mut client_b,
        &proxy_b,
        port_b,
        json!({
            "snapshot_id": gen_a,
            "q": "shared_needle",
            "mount": "a/",
        }),
        409,
        "snapshot_mismatch",
        &forbidden,
    );
    assert_eq!(wrong_pin_before_selector["code"], "snapshot_mismatch");

    // Unscoped existing behavior remains unchanged (no mount/scope_evidence,
    // old 8-field response, request/wrapper parity) on the same real server.
    let unscoped_args = json!({"snapshot_id": gen_b, "q": "shared_needle", "limit": 5});
    let before = proxy_b.requests().len();
    let unscoped = client_b.call_tool("openxref_search", unscoped_args.clone());
    assert_eq!(unscoped["result"]["isError"], false, "{unscoped}");
    let requests = proxy_b.requests();
    assert_eq!(requests.len(), before + 1);
    let (_, unscoped_target) = parse_request_line(requests.last().unwrap());
    let expected_unscoped = format!(
        "/api/v1/search?snapshot_id={}&q={}&limit=5",
        percent_encode(&gen_b),
        percent_encode("shared_needle")
    );
    assert_eq!(unscoped_target, expected_unscoped);
    assert!(!unscoped_target.contains("mount="));
    assert!(!unscoped_target.contains("scope_evidence="));
    let unscoped_structured = &unscoped["result"]["structuredContent"];
    let (status, direct_unscoped) = http_get(port_b, &expected_unscoped).unwrap();
    assert_eq!(status, 200);
    assert_eq!(unscoped_structured["response"], direct_unscoped);
    assert!(direct_unscoped.get("mount").is_none());
    assert_eq!(
        unscoped_structured["requested"],
        json!({"q": "shared_needle", "limit": 5, "offset": null})
    );
    assert!(unscoped_structured["requested"].get("mount").is_none());
    assert_eq!(
        unscoped_structured["provenance"],
        json!({"endpoint": ROUTE, "snapshot_id": gen_b})
    );
    assert!(unscoped_structured["provenance"].get("mount").is_none());

    for (stdout, client_stderr) in [
        client_a.finish(),
        client_b.finish(),
        client_subset.finish(),
        client_legacy.finish(),
    ] {
        assert!(!stdout.is_empty());
        assert!(
            client_stderr.is_empty(),
            "unexpected stderr: {client_stderr}"
        );
    }
    drop(server_a);
    drop(server_b);
    drop(server_subset);
    drop(server_legacy);
}
