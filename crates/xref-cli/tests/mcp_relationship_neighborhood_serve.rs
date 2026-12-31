//! Real `xref serve` + raw MCP stdio and mock-backend tests for
//! `openxref_relationship_neighborhood` (#296), a thin read-only adapter over
//! `GET /api/v1/symbols/relationship-neighborhood` (#293/#282).

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use protobuf::Message;
use rusqlite::Connection;
use scip::types::{
    Document, Index, Metadata, Occurrence, PositionEncoding, Relationship, SymbolInformation,
};
use serde_json::{json, Value};
use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};

const ROUTE: &str = "/api/v1/symbols/relationship-neighborhood";
static SERIAL_TEST_LOCK: Mutex<()> = Mutex::new(());

const ORIGIN_A: &str = "producer-a@1";
const ORIGIN_B: &str = "producer-b@1";
const UNKNOWN_ORIGIN: &str = "producer-unknown@9";
const GRAPH_PATH: &str = "src/graph.c";
const UNICODE_PATH: &str = "src/中文 空格 +a+%2B.c";
const EXTRA_PATH: &str = "src/extra.txt";
const RAW_ROOT: &str = "cxx . src/graph.c/ root_sym#";
const RAW_M1: &str = "local 0";
const RAW_M2: &str = "local 1";
const RAW_TARGET: &str = "local 2";
const RAW_UNICODE_EXTERNAL: &str = "cxx . external/ 中文 空格 + %2B#";
const GRAPH_BYTES: &[u8] = b"int root_sym(void) { return 0; }\r\nint helper_one(void) { return 1; }\r\nint helper_two(void) { return 2; }\r\nint target_sym(void) { return 3; }\r\n";

fn raw_long_external() -> String {
    format!("cxx . external/ 长证据-{}-#", "证".repeat(300))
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
    git(root, &["config", "user.name", "Neighborhood Fixture"]);
    git(root, &["config", "user.email", "neighborhood@example.test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.safecrlf", "false"]);
    git(root, &["config", "core.precomposeunicode", "false"]);
    git(root, &["config", "core.ignorecase", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    git(root, &["symbolic-ref", "HEAD", "refs/heads/main"]);
}

fn commit_all(root: &Path, message: &str, timestamp: u64) -> String {
    git(root, &["add", "-A"]);
    let date = format!("{timestamp} +0000");
    git_with_env(
        root,
        &["commit", "-q", "-m", message],
        &[
            ("GIT_AUTHOR_DATE", &date),
            ("GIT_COMMITTER_DATE", &date),
            ("GIT_AUTHOR_NAME", "Neighborhood Fixture"),
            ("GIT_AUTHOR_EMAIL", "neighborhood@example.test"),
            ("GIT_COMMITTER_NAME", "Neighborhood Fixture"),
            ("GIT_COMMITTER_EMAIL", "neighborhood@example.test"),
        ],
    );
    git(root, &["rev-parse", "HEAD"])
}

fn create_git_fixture(root: &Path) -> String {
    init_repo(root);
    let graph = root.join(GRAPH_PATH);
    fs::create_dir_all(graph.parent().unwrap()).unwrap();
    fs::write(&graph, GRAPH_BYTES).unwrap();
    let unicode = root.join(UNICODE_PATH);
    fs::create_dir_all(unicode.parent().unwrap()).unwrap();
    fs::write(
        &unicode,
        "int unicode_marker(void) { return 4; }\nint 中文函数(void) { return 5; }\n",
    )
    .unwrap();
    let extra = root.join(EXTRA_PATH);
    fs::create_dir_all(extra.parent().unwrap()).unwrap();
    fs::write(&extra, "generation A unrelated content\n").unwrap();
    commit_all(root, "fixed #282 graph fixture", 1_700_010_000)
}

fn rel(
    symbol: &str,
    is_reference: bool,
    is_implementation: bool,
    is_type_definition: bool,
    is_definition: bool,
) -> Relationship {
    Relationship {
        symbol: symbol.into(),
        is_reference,
        is_implementation,
        is_type_definition,
        is_definition,
        ..Default::default()
    }
}

#[derive(Debug, Clone, Copy)]
enum GraphVariant {
    A,
    B,
}

fn scip_index_bytes(root: &Path, variant: GraphVariant) -> Vec<u8> {
    let long_external = raw_long_external();
    let (root_rels, m1_rels, m2_rels, target_rels) = match variant {
        GraphVariant::A => (
            vec![
                rel(RAW_M1, false, false, true, false),
                rel(RAW_M2, true, false, false, false),
                rel(RAW_UNICODE_EXTERNAL, true, true, false, false),
                rel(&long_external, true, false, false, false),
            ],
            vec![
                rel(RAW_TARGET, true, true, false, false),
                rel(RAW_TARGET, true, false, true, false),
            ],
            vec![rel(RAW_TARGET, false, true, false, false)],
            vec![
                rel(RAW_M1, true, false, false, false),
                rel(RAW_TARGET, false, false, false, true),
            ],
        ),
        GraphVariant::B => (
            vec![
                rel(RAW_M1, false, true, false, false),
                rel(RAW_UNICODE_EXTERNAL, true, false, false, false),
            ],
            vec![rel(RAW_TARGET, true, false, false, true)],
            Vec::new(),
            Vec::new(),
        ),
    };
    let symbols = vec![
        SymbolInformation {
            symbol: RAW_ROOT.into(),
            relationships: root_rels,
            ..Default::default()
        },
        SymbolInformation {
            symbol: RAW_M1.into(),
            relationships: m1_rels,
            ..Default::default()
        },
        SymbolInformation {
            symbol: RAW_M2.into(),
            relationships: m2_rels,
            ..Default::default()
        },
        SymbolInformation {
            symbol: RAW_TARGET.into(),
            relationships: target_rels,
            ..Default::default()
        },
    ];
    let occurrences = vec![
        Occurrence {
            range: vec![0, 4, 0, 12],
            symbol: RAW_ROOT.into(),
            symbol_roles: 1,
            ..Default::default()
        },
        Occurrence {
            range: vec![1, 4, 1, 14],
            symbol: RAW_M1.into(),
            symbol_roles: 1,
            ..Default::default()
        },
        Occurrence {
            range: vec![2, 4, 2, 14],
            symbol: RAW_M2.into(),
            symbol_roles: 1,
            ..Default::default()
        },
        Occurrence {
            range: vec![3, 4, 3, 14],
            symbol: RAW_TARGET.into(),
            symbol_roles: 1,
            ..Default::default()
        },
    ];
    let doc = Document {
        relative_path: GRAPH_PATH.into(),
        position_encoding: protobuf::EnumOrUnknown::new(
            PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
        ),
        occurrences,
        symbols,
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
    index.write_to_bytes().unwrap()
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
struct RawEdge {
    relationship_id: i64,
    origin: String,
    source_symbol: String,
    target_symbol: String,
    source_symbol_id: i64,
    target_symbol_id: i64,
    source_file_id: i64,
    source_file: Option<String>,
    is_reference: bool,
    is_implementation: bool,
    is_type_definition: bool,
    is_definition: bool,
}

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
struct Handles {
    root: i64,
    m1: i64,
    target: i64,
    external: i64,
    long_external: i64,
}

fn origin_a_handles(rows: &[RawEdge]) -> Handles {
    let root = rows
        .iter()
        .find(|row| row.origin == ORIGIN_A && row.source_symbol == RAW_ROOT)
        .unwrap()
        .source_symbol_id;
    let m1 = rows
        .iter()
        .find(|row| {
            row.origin == ORIGIN_A && row.source_symbol == RAW_ROOT && row.target_symbol == RAW_M1
        })
        .unwrap()
        .target_symbol_id;
    let target = rows
        .iter()
        .find(|row| {
            row.origin == ORIGIN_A && row.source_symbol == RAW_M1 && row.target_symbol == RAW_TARGET
        })
        .unwrap()
        .target_symbol_id;
    let external = rows
        .iter()
        .find(|row| {
            row.origin == ORIGIN_A
                && row.source_symbol == RAW_ROOT
                && row.target_symbol == RAW_UNICODE_EXTERNAL
        })
        .unwrap()
        .target_symbol_id;
    let long_external = rows
        .iter()
        .find(|row| {
            row.origin == ORIGIN_A
                && row.source_symbol == RAW_ROOT
                && row.target_symbol == raw_long_external()
        })
        .unwrap()
        .target_symbol_id;
    Handles {
        root,
        m1,
        target,
        external,
        long_external,
    }
}

fn generation_db(index: &Path, generation: &str) -> PathBuf {
    index
        .join("generations")
        .join(generation)
        .join("index.sqlite")
}

fn read_raw_edges(index: &Path, generation: &str) -> Vec<RawEdge> {
    let conn = Connection::open(generation_db(index, generation)).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT r.id, r.origin, r.source_raw_symbol, r.target_raw_symbol,
                    r.source_symbol_id, r.target_symbol_id, r.source_file_id, f.path,
                    r.is_reference, r.is_implementation, r.is_type_definition, r.is_definition
             FROM symbol_relationships r
             LEFT JOIN files f ON f.id = r.source_file_id
             ORDER BY r.id",
        )
        .unwrap();
    let rows = stmt
        .query_map([], |r| {
            Ok(RawEdge {
                relationship_id: r.get(0)?,
                origin: r.get(1)?,
                source_symbol: r.get(2)?,
                target_symbol: r.get(3)?,
                source_symbol_id: r.get(4)?,
                target_symbol_id: r.get(5)?,
                source_file_id: r.get(6)?,
                source_file: r.get(7)?,
                is_reference: r.get::<_, i64>(8)? != 0,
                is_implementation: r.get::<_, i64>(9)? != 0,
                is_type_definition: r.get::<_, i64>(10)? != 0,
                is_definition: r.get::<_, i64>(11)? != 0,
            })
        })
        .unwrap();
    rows.collect::<rusqlite::Result<Vec<_>>>().unwrap()
}

#[allow(dead_code)]
struct Fixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    rows_a: Vec<RawEdge>,
    rows_b: Vec<RawEdge>,
    handles_a: Handles,
    handles_b: Handles,
    current_before: Vec<u8>,
}

fn build_fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    let commit_a = create_git_fixture(&repo);
    assert_eq!(commit_a.len(), 40, "fixed Git fixture A commit SHA");
    assert_eq!(fs::read(repo.join(GRAPH_PATH)).unwrap(), GRAPH_BYTES);
    build_index(&IndexOptions::new(&repo, &index)).unwrap();

    let scip_a = tmp.path().join("a.scip");
    let scip_b = tmp.path().join("b.scip");
    fs::write(&scip_a, scip_index_bytes(&repo, GraphVariant::A)).unwrap();
    fs::write(&scip_b, scip_index_bytes(&repo, GraphVariant::B)).unwrap();
    let import = |path: &Path, origin: &str| {
        import_scip(&ScipImportOptions {
            index_dir: index.clone(),
            scip_path: path.to_path_buf(),
            origin: origin.into(),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
        .unwrap()
    };
    import(&scip_a, ORIGIN_A);
    let report_b = import(&scip_b, ORIGIN_B);
    let gen_a = report_b.generation;
    let rows_a = read_raw_edges(&index, &gen_a);
    assert!(!rows_a.is_empty());

    let handles_a = origin_a_handles(&rows_a);

    // Generation B changes only an unrelated file, so SCIP-covered graph
    // documents and both origins are inherited while commit/snapshot pin moves.
    let extra = repo.join(EXTRA_PATH);
    fs::write(&extra, "generation B unrelated content\n").unwrap();
    let commit_b = commit_all(&repo, "fixed #293 extra file B", 1_700_010_100);
    assert_ne!(commit_a, commit_b);
    build_index(&IndexOptions::new(&repo, &index)).unwrap();
    let gen_b = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(gen_a, gen_b);
    let rows_b = read_raw_edges(&index, &gen_b);
    for origin in [ORIGIN_A, ORIGIN_B] {
        assert!(
            rows_b.iter().any(|row| row.origin == origin),
            "origin {origin} inherited into generation B"
        );
    }

    // Dirty live worktree content is never committed/indexed and must never
    // leak into either fixed generation or served responses.
    fs::write(
        repo.join(GRAPH_PATH),
        "int dirty_live_neighborhood(void) { return 99; }\n",
    )
    .unwrap();
    fs::write(
        repo.join(UNICODE_PATH),
        "int dirty_unicode_live(void) { return 88; }\n",
    )
    .unwrap();
    let current_before = fs::read(index.join("CURRENT")).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&current_before).trim(),
        gen_b.as_str()
    );

    let handles_b = origin_a_handles(&rows_b);
    Fixture {
        _tmp: tmp,
        repo,
        index,
        gen_a,
        gen_b,
        rows_a,
        rows_b,
        handles_a,
        handles_b,
        current_before,
    }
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

#[allow(clippy::too_many_arguments)]
fn neighborhood_path(
    snapshot_id: &str,
    symbol_id: &str,
    origin: &str,
    direction: &str,
    depth: Option<&str>,
    max_nodes: Option<&str>,
    max_edges: Option<&str>,
    max_output_bytes: Option<&str>,
) -> String {
    let mut pairs = vec![
        ("snapshot_id", snapshot_id.to_string()),
        ("symbol_id", symbol_id.to_string()),
        ("origin", origin.to_string()),
        ("direction", direction.to_string()),
    ];
    for (key, value) in [
        ("depth", depth),
        ("max_nodes", max_nodes),
        ("max_edges", max_edges),
        ("max_output_bytes", max_output_bytes),
    ] {
        if let Some(value) = value {
            pairs.push((key, value.to_string()));
        }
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

fn free_port_pair() -> (u16, u16) {
    let first = TcpListener::bind("127.0.0.1:0").unwrap();
    let second = TcpListener::bind("127.0.0.1:0").unwrap();
    (
        first.local_addr().unwrap().port(),
        second.local_addr().unwrap().port(),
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
#[allow(dead_code)]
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

fn neighborhood_core_bytes(response: &Value) -> usize {
    const NODE_FIELDS: [&str; 2] = ["symbol_id", "depth"];
    const EDGE_FIELDS: [&str; 12] = [
        "relationship_id",
        "origin",
        "source_symbol",
        "target_symbol",
        "source_symbol_id",
        "target_symbol_id",
        "source_file_id",
        "source_file",
        "is_reference",
        "is_implementation",
        "is_type_definition",
        "is_definition",
    ];
    let object = response.as_object().unwrap();
    let mut out = Vec::new();
    out.extend_from_slice(b"{\"root_symbol_id\":");
    out.extend_from_slice(&serde_json::to_vec(&object["root_symbol_id"]).unwrap());
    out.extend_from_slice(b",\"nodes\":[");
    for (index, node) in object["nodes"].as_array().unwrap().iter().enumerate() {
        if index > 0 {
            out.push(b',');
        }
        let node = node.as_object().unwrap();
        out.push(b'{');
        for (field_index, field) in NODE_FIELDS.iter().enumerate() {
            if field_index > 0 {
                out.push(b',');
            }
            out.extend_from_slice(serde_json::to_string(field).unwrap().as_bytes());
            out.push(b':');
            out.extend_from_slice(&serde_json::to_vec(&node[*field]).unwrap());
        }
        out.push(b'}');
    }
    out.extend_from_slice(b"],\"edges\":[");
    for (index, edge) in object["edges"].as_array().unwrap().iter().enumerate() {
        if index > 0 {
            out.push(b',');
        }
        let edge = edge.as_object().unwrap();
        out.push(b'{');
        for (field_index, field) in EDGE_FIELDS.iter().enumerate() {
            if field_index > 0 {
                out.push(b',');
            }
            out.extend_from_slice(serde_json::to_string(field).unwrap().as_bytes());
            out.push(b':');
            out.extend_from_slice(&serde_json::to_vec(&edge[*field]).unwrap());
        }
        out.push(b'}');
    }
    out.extend_from_slice(b"]}");
    out.len()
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

#[allow(clippy::too_many_arguments)]
fn root_only_response(
    snapshot_id: &str,
    root_symbol_id: i64,
    origin: &str,
    direction: &str,
    depth: u64,
    max_nodes: u64,
    max_edges: u64,
    max_output_bytes: u64,
) -> Value {
    let core = format!(
        "{{\"root_symbol_id\":{root_symbol_id},\"nodes\":[{{\"symbol_id\":{root_symbol_id},\"depth\":0}}],\"edges\":[]}}"
    );
    json!({
        "snapshot_id": snapshot_id,
        "root_symbol_id": root_symbol_id,
        "origin": origin,
        "direction": direction,
        "depth": depth,
        "max_nodes": max_nodes,
        "max_edges": max_edges,
        "max_output_bytes": max_output_bytes,
        "nodes": [{"symbol_id": root_symbol_id, "depth": 0}],
        "edges": [],
        "partial": null,
        "work": {
            "algorithm": "sqlite_symbol_relationships_origin_index_bfs",
            "expanded_nodes": 1,
            "unexpanded_nodes": 0,
            "adjacency_queries": 1,
            "candidate_rows_read": 0,
            "candidate_rows_evaluated": 0,
            "sqlite_vm_steps": 1,
        },
        "output_bytes": core.len(),
    })
}

fn assert_structured_error(result: &Value, code: &str, status: Option<u16>) {
    assert_eq!(result["result"]["isError"], true, "{result}");
    assert_text_matches_structured(&result["result"]);
    let payload = &result["result"]["structuredContent"];
    assert_eq!(payload["code"], code, "{result}");
    assert_eq!(payload["retryable"], false, "{result}");
    match status {
        Some(status) => assert_eq!(result["result"]["_meta"]["http_status"], status, "{result}"),
        None => assert!(result["result"]["_meta"].is_null(), "{result}"),
    }
}

#[test]
fn mcp_relationship_neighborhood_real_git_scip_http_parity_options_and_errors() {
    let _serial = SERIAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let fx = build_fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let (port_a, port_b) = free_port_pair();
    let _serve_a = start_server(binary, &fx.index, &fx.repo, port_a, Some(&fx.gen_a));
    let _serve_b = start_server(binary, &fx.index, &fx.repo, port_b, None);
    let proxy_a = RecordingProxy::start(port_a);
    let proxy_b = RecordingProxy::start(port_b);
    let mut client_a = McpClient::start(binary, &proxy_a.url());
    let mut client_b = McpClient::start(binary, &proxy_b.url());
    let init_a = client_a.init();
    let _ = client_b.init();
    let instructions = init_a["result"]["instructions"].as_str().unwrap();
    for needle in [
        "openxref_relationship_neighborhood",
        "GET /api/v1/symbols/relationship-neighborhood",
        "closed 13-field",
        "bounded",
    ] {
        assert!(instructions.contains(needle), "missing {needle}");
    }
    let tools = client_a.request("tools/list", json!({}))["result"]["tools"].clone();
    let tool_list = tools.as_array().unwrap();
    assert_eq!(tool_list.len(), 27);
    let schema_tool = tool_list
        .iter()
        .find(|tool| tool["name"] == "openxref_relationship_neighborhood")
        .expect("openxref_relationship_neighborhood schema");
    let schema = &schema_tool["inputSchema"];
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(
        schema["required"],
        json!(["snapshot_id", "symbol_id", "origin", "direction"])
    );
    assert_eq!(schema["properties"]["snapshot_id"]["minLength"], 1);
    assert_eq!(schema["properties"]["symbol_id"]["type"], "integer");
    assert_eq!(schema["properties"]["symbol_id"]["minimum"], 1);
    assert_eq!(schema["properties"]["symbol_id"]["maximum"], i64::MAX);
    assert_eq!(schema["properties"]["origin"]["minLength"], 1);
    assert_eq!(
        schema["properties"]["direction"]["enum"],
        json!(["incoming", "outgoing"])
    );
    assert_eq!(schema["properties"]["depth"]["minimum"], 1);
    assert_eq!(schema["properties"]["depth"]["maximum"], 2);
    assert_eq!(schema["properties"]["depth"]["default"], 1);
    assert_eq!(schema["properties"]["max_nodes"]["minimum"], 1);
    assert_eq!(schema["properties"]["max_nodes"]["maximum"], 64);
    assert_eq!(schema["properties"]["max_nodes"]["default"], 64);
    assert_eq!(schema["properties"]["max_edges"]["maximum"], 100);
    assert_eq!(schema["properties"]["max_output_bytes"]["maximum"], 262144);
    assert_eq!(schema["properties"]["max_output_bytes"]["default"], 262144);
    assert_eq!(schema_tool["annotations"]["idempotentHint"], true);
    assert_eq!(schema_tool["annotations"]["readOnlyHint"], true);

    let root = fx.handles_a.root;
    let target = fx.handles_a.target;
    let root_s = root.to_string();
    let target_s = target.to_string();
    type CallSpec<'a> = (
        &'a str,
        &'a str,
        &'a str,
        Option<&'a str>,
        Option<&'a str>,
        Option<&'a str>,
        Option<&'a str>,
    );
    let call_and_compare = |client: &mut McpClient,
                            proxy: &RecordingProxy,
                            port: u16,
                            snapshot: &str,
                            spec: CallSpec<'_>| {
        let (symbol, origin, direction, depth, max_nodes, max_edges, max_output_bytes) = spec;
        let mut args = json!({
            "snapshot_id": snapshot,
            "symbol_id": symbol.parse::<i64>().unwrap(),
            "origin": origin,
            "direction": direction,
        });
        if let Some(value) = depth {
            args["depth"] = json!(value.parse::<u64>().unwrap());
        }
        if let Some(value) = max_nodes {
            args["max_nodes"] = json!(value.parse::<u64>().unwrap());
        }
        if let Some(value) = max_edges {
            args["max_edges"] = json!(value.parse::<u64>().unwrap());
        }
        if let Some(value) = max_output_bytes {
            args["max_output_bytes"] = json!(value.parse::<u64>().unwrap());
        }
        let result = client.call_tool("openxref_relationship_neighborhood", args);
        let structured = assert_success(&result);
        let requests = proxy.take_requests();
        let expected_path = neighborhood_path(
            snapshot,
            symbol,
            origin,
            direction,
            depth,
            max_nodes,
            max_edges,
            max_output_bytes,
        );
        assert_eq!(requests, vec![format!("GET {expected_path} HTTP/1.1")]);
        let (status, direct) = http_get(port, &expected_path).unwrap();
        assert_eq!(status, 200, "{direct}");
        assert_eq!(structured, &direct);
        structured.clone()
    };

    // Default depth-1 outgoing parity (no options in query).
    let default_response = call_and_compare(
        &mut client_a,
        &proxy_a,
        port_a,
        &fx.gen_a,
        (&root_s, ORIGIN_A, "outgoing", None, None, None, None),
    );
    assert_eq!(default_response["depth"], 1);
    assert_eq!(default_response["max_nodes"], 64);
    assert_eq!(default_response["max_edges"], 100);
    assert_eq!(default_response["max_output_bytes"], 262144);
    assert_eq!(default_response["origin"], ORIGIN_A);
    assert_eq!(default_response["direction"], "outgoing");

    // Unknown non-empty origin is complete root-only 200 with zero edge work.
    let unknown = call_and_compare(
        &mut client_a,
        &proxy_a,
        port_a,
        &fx.gen_a,
        (&root_s, UNKNOWN_ORIGIN, "outgoing", None, None, None, None),
    );
    assert_eq!(unknown["edges"], json!([]));
    assert_eq!(unknown["partial"], Value::Null);
    assert_eq!(unknown["nodes"], json!([{"symbol_id": root, "depth": 0}]));
    assert_eq!(unknown["work"]["expanded_nodes"], 1);
    assert_eq!(unknown["work"]["candidate_rows_read"], 0);
    assert_eq!(unknown["work"]["candidate_rows_evaluated"], 0);
    let unknown_root_bytes = unknown["output_bytes"].as_u64().unwrap();
    assert_eq!(unknown_root_bytes, 67, "expected root-only exact 67 bytes");

    // Bounded root-only partial shares the exact 67B core projection with the
    // unknown-origin complete result but must stay distinct: non-null
    // node_budget partial and measured candidate work prove truncation.
    let root_only_partial = call_and_compare(
        &mut client_a,
        &proxy_a,
        port_a,
        &fx.gen_a,
        (&root_s, ORIGIN_A, "outgoing", None, Some("1"), None, None),
    );
    assert_eq!(
        root_only_partial["nodes"],
        json!([{"symbol_id": root, "depth": 0}])
    );
    assert_eq!(root_only_partial["edges"], json!([]));
    assert_eq!(root_only_partial["output_bytes"], unknown_root_bytes);
    assert_eq!(root_only_partial["partial"]["reason"], "node_budget");
    assert_eq!(root_only_partial["partial"]["expanded_nodes"], 1);
    assert_eq!(root_only_partial["partial"]["unexpanded_nodes"], 0);
    assert!(
        root_only_partial["work"]["candidate_rows_read"]
            .as_u64()
            .unwrap()
            > 0,
        "{root_only_partial}"
    );
    assert!(
        root_only_partial["work"]["candidate_rows_evaluated"]
            .as_u64()
            .unwrap()
            >= 1,
        "{root_only_partial}"
    );
    assert!(root_only_partial["partial"].is_object());
    assert!(unknown["partial"].is_null());

    // Incoming depth 1 and depth 2, plus outgoing depth 2 with all explicit bounds.
    call_and_compare(
        &mut client_a,
        &proxy_a,
        port_a,
        &fx.gen_a,
        (&target_s, ORIGIN_A, "incoming", None, None, None, None),
    );
    let incoming_depth2 = call_and_compare(
        &mut client_a,
        &proxy_a,
        port_a,
        &fx.gen_a,
        (&target_s, ORIGIN_A, "incoming", Some("2"), None, None, None),
    );
    assert_eq!(incoming_depth2["direction"], "incoming");
    assert_eq!(incoming_depth2["depth"], 2);
    assert_eq!(incoming_depth2["origin"], ORIGIN_A);
    let full = call_and_compare(
        &mut client_a,
        &proxy_a,
        port_a,
        &fx.gen_a,
        (
            &root_s,
            ORIGIN_A,
            "outgoing",
            Some("2"),
            Some("64"),
            Some("100"),
            Some("262144"),
        ),
    );
    let full_nodes = full["nodes"].as_array().unwrap().len() as u64;
    let full_edges = full["edges"].as_array().unwrap().len() as u64;
    let full_bytes = full["output_bytes"].as_u64().unwrap();
    assert!(full_nodes > 1, "{full}");
    assert!(full_edges > 0, "{full}");
    let full_nodes_array = full["nodes"].as_array().unwrap();
    assert!(
        full_nodes_array
            .iter()
            .any(|node| node["depth"].as_u64() == Some(1)),
        "{full}"
    );
    assert!(
        full_nodes_array
            .iter()
            .any(|node| node["depth"].as_u64() == Some(2)),
        "{full}"
    );
    assert_eq!(
        neighborhood_core_bytes(&full),
        full["output_bytes"].as_u64().unwrap() as usize,
        "{full}"
    );

    // Adjacent negative controls derived from the actual depth-2 HTTP result:
    // keep nodes/edges/work/bytes internally consistent except for BFS order.
    let assert_order_mutant_rejected = |label: &str, mutant: Value| {
        let respond = mutant.clone();
        let mock = MockBackend::start(move |_request| mock_json(200, "OK", &respond));
        let mut mutant_client = McpClient::start(binary, &mock.url());
        mutant_client.init();
        let result = mutant_client.call_tool(
            "openxref_relationship_neighborhood",
            json!({
                "snapshot_id": fx.gen_a,
                "symbol_id": root,
                "origin": ORIGIN_A,
                "direction": "outgoing",
                "depth": 2,
                "max_nodes": 64,
                "max_edges": 100,
                "max_output_bytes": 262144,
            }),
        );
        assert_eq!(result["result"]["isError"], true, "{label}: {result}");
        assert_eq!(
            result["result"]["structuredContent"]["code"], "internal",
            "{label}: {result}"
        );
        assert_text_matches_structured(&result["result"]);
        assert_eq!(mock.requests().len(), 1, "{label}");
        let _ = mutant_client.finish();
    };

    let mut reversed_nonroot_nodes = full.clone();
    {
        let nodes = reversed_nonroot_nodes["nodes"].as_array_mut().unwrap();
        let depth_one_indices: Vec<usize> = nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| node["depth"].as_u64() == Some(1))
            .map(|(index, _)| index)
            .collect();
        assert!(depth_one_indices.len() >= 2, "{full}");
        nodes.swap(depth_one_indices[0], depth_one_indices[1]);
    }
    reversed_nonroot_nodes["output_bytes"] =
        json!(neighborhood_core_bytes(&reversed_nonroot_nodes));
    assert_order_mutant_rejected("reversed_nonroot_nodes", reversed_nonroot_nodes);

    let mut reversed_edges = full.clone();
    reversed_edges["edges"].as_array_mut().unwrap().reverse();
    reversed_edges["output_bytes"] = json!(neighborhood_core_bytes(&reversed_edges));
    assert_order_mutant_rejected("reversed_edges", reversed_edges);

    // Node/edge/byte K and K-1 bounds: K completes, K-1 returns typed partial with
    // exact HTTP parity and never fabricated complete data.
    let nodes_k = full_nodes.to_string();
    let nodes_km1 = (full_nodes - 1).to_string();
    let edges_k = full_edges.to_string();
    let edges_km1 = (full_edges - 1).to_string();
    let bytes_k = full_bytes.to_string();
    let bytes_km1 = (full_bytes - 1).to_string();
    let bound_cases = [
        (
            "node_k",
            Some("2"),
            Some(nodes_k.as_str()),
            Some("100"),
            Some("262144"),
        ),
        (
            "node_k_minus_1",
            Some("2"),
            Some(nodes_km1.as_str()),
            Some("100"),
            Some("262144"),
        ),
        (
            "edge_k",
            Some("2"),
            Some("64"),
            Some(edges_k.as_str()),
            Some("262144"),
        ),
        (
            "edge_k_minus_1",
            Some("2"),
            Some("64"),
            Some(edges_km1.as_str()),
            Some("262144"),
        ),
        (
            "byte_k",
            Some("2"),
            Some("64"),
            Some("100"),
            Some(bytes_k.as_str()),
        ),
        (
            "byte_k_minus_1",
            Some("2"),
            Some("64"),
            Some("100"),
            Some(bytes_km1.as_str()),
        ),
    ];
    for (label, depth, max_nodes, max_edges, max_bytes) in bound_cases {
        let response = call_and_compare(
            &mut client_a,
            &proxy_a,
            port_a,
            &fx.gen_a,
            (
                &root_s, ORIGIN_A, "outgoing", depth, max_nodes, max_edges, max_bytes,
            ),
        );
        if label.ends_with("minus_1") {
            assert!(response["partial"].is_object(), "{label}: {response}");
            assert!(
                response["partial"]["reason"]
                    .as_str()
                    .unwrap()
                    .contains("budget"),
                "{label}: {response}"
            );
        } else {
            assert!(response["partial"].is_null(), "{label}: {response}");
            assert_eq!(
                response["nodes"].as_array().unwrap().len() as u64,
                full_nodes
            );
            assert_eq!(
                response["edges"].as_array().unwrap().len() as u64,
                full_edges
            );
        }
    }

    // Root-only exact cap and cap-1 (66/67B boundary derived from actual HTTP).
    let root_bytes = unknown["output_bytes"].as_u64().unwrap();
    assert_eq!(root_bytes, 67, "expected root-only exact 67 bytes");
    let root_bytes_s = root_bytes.to_string();
    let cap_ok = call_and_compare(
        &mut client_a,
        &proxy_a,
        port_a,
        &fx.gen_a,
        (
            &root_s,
            UNKNOWN_ORIGIN,
            "outgoing",
            None,
            None,
            None,
            Some(root_bytes_s.as_str()),
        ),
    );
    assert!(cap_ok["partial"].is_null());
    let cap_under = client_a.call_tool(
        "openxref_relationship_neighborhood",
        json!({
            "snapshot_id": fx.gen_a,
            "symbol_id": root,
            "origin": UNKNOWN_ORIGIN,
            "direction": "outgoing",
            "max_output_bytes": root_bytes - 1,
        }),
    );
    assert_error(&cap_under, "bad_request", 400);
    let under_path = neighborhood_path(
        &fx.gen_a,
        &root_s,
        UNKNOWN_ORIGIN,
        "outgoing",
        None,
        None,
        None,
        Some(&(root_bytes - 1).to_string()),
    );
    assert_eq!(
        proxy_a.take_requests(),
        vec![format!("GET {under_path} HTTP/1.1")]
    );

    // Unknown handle and high adjacent exact i64 IDs forward byte-exact decimals
    // without float rounding (both unknown handles -> 404 with distinct targets).
    let high_ids = [9_007_199_254_740_992_i64, 9_007_199_254_740_993_i64];
    for id in high_ids {
        let result = client_a.call_tool(
            "openxref_relationship_neighborhood",
            json!({
                "snapshot_id": fx.gen_a,
                "symbol_id": id,
                "origin": ORIGIN_A,
                "direction": "outgoing",
            }),
        );
        assert_error(&result, "not_found", 404);
        let expected = neighborhood_path(
            &fx.gen_a,
            &id.to_string(),
            ORIGIN_A,
            "outgoing",
            None,
            None,
            None,
            None,
        );
        assert_eq!(
            proxy_a.take_requests(),
            vec![format!("GET {expected} HTTP/1.1")]
        );
    }
    let max_handle = client_a.call_tool(
        "openxref_relationship_neighborhood",
        json!({
            "snapshot_id": fx.gen_a,
            "symbol_id": i64::MAX,
            "origin": ORIGIN_A,
            "direction": "outgoing",
        }),
    );
    assert_error(&max_handle, "not_found", 404);
    let max_expected = neighborhood_path(
        &fx.gen_a,
        &i64::MAX.to_string(),
        ORIGIN_A,
        "outgoing",
        None,
        None,
        None,
        None,
    );
    assert_eq!(
        proxy_a.take_requests(),
        vec![format!("GET {max_expected} HTTP/1.1")]
    );

    // Wrong/padded raw pins preserve backend 409 snapshot_mismatch and hint.
    for bad_pin in [
        fx.gen_b.clone(),
        format!(" {0}", fx.gen_a),
        format!("{0} ", fx.gen_a),
        format!("{0}\n", fx.gen_a),
        format!("\r{0}", fx.gen_a),
        "   ".to_string(),
        "CURRENT".to_string(),
    ] {
        let result = client_a.call_tool(
            "openxref_relationship_neighborhood",
            json!({
                "snapshot_id": bad_pin,
                "symbol_id": root,
                "origin": ORIGIN_A,
                "direction": "outgoing",
            }),
        );
        assert_error(&result, "snapshot_mismatch", 409);
        assert!(result["result"]["_meta"]["hint"]
            .as_str()
            .unwrap()
            .contains("re-pin"));
        let path = neighborhood_path(
            &bad_pin, &root_s, ORIGIN_A, "outgoing", None, None, None, None,
        );
        assert_eq!(
            proxy_a.take_requests(),
            vec![format!("GET {path} HTTP/1.1")]
        );
    }

    // Generation B independent pin parity; dirty live C never leaks.
    let response_b = call_and_compare(
        &mut client_b,
        &proxy_b,
        port_b,
        &fx.gen_b,
        (&root_s, ORIGIN_A, "outgoing", None, None, None, None),
    );
    assert_eq!(response_b["snapshot_id"], fx.gen_b);
    assert!(!response_b.to_string().contains("dirty_live_neighborhood"));
    assert!(!response_b.to_string().contains("dirty_unicode_live"));
    let _ = client_a.finish();
    let _ = client_b.finish();
}

#[test]
fn mcp_relationship_neighborhood_local_validation_raw_encoding_options_and_high_ids() {
    let special_pin = " A+B %2B & 中文 😀 ";
    let special_origin = "origin 中文 +%2B / ? & =";
    let responder_pin = special_pin.to_string();
    let responder_origin = special_origin.to_string();
    let mock = MockBackend::start(move |request| {
        let target = request.target.as_str();
        let response = if target.contains("direction=incoming") {
            root_only_response(
                &responder_pin,
                7,
                &responder_origin,
                "incoming",
                1,
                64,
                100,
                262144,
            )
        } else if let Some(id) = target
            .split("symbol_id=")
            .nth(1)
            .and_then(|rest| rest.split('&').next())
            .and_then(|raw| raw.parse::<i64>().ok())
        {
            let snapshot = target
                .split("snapshot_id=")
                .nth(1)
                .and_then(|rest| rest.split('&').next())
                .unwrap_or("pin");
            root_only_response(snapshot, id, ORIGIN_A, "outgoing", 2, 64, 100, 262144)
        } else {
            json!({"code": "internal", "error": "unexpected mock request", "retryable": false})
        };
        mock_json(200, "OK", &response)
    });
    let binary = env!("CARGO_BIN_EXE_xref");
    let mut client = McpClient::start(binary, &mock.url());
    client.init();
    mock.clear_requests();

    let valid = json!({
        "snapshot_id": "pin",
        "symbol_id": 7,
        "origin": ORIGIN_A,
        "direction": "outgoing",
    });
    let invalid_cases = vec![
        json!({}),
        json!({"snapshot_id": "", "symbol_id": 7, "origin": ORIGIN_A, "direction": "outgoing"}),
        json!({"snapshot_id": null, "symbol_id": 7, "origin": ORIGIN_A, "direction": "outgoing"}),
        json!({"snapshot_id": 1, "symbol_id": 7, "origin": ORIGIN_A, "direction": "outgoing"}),
        json!({"snapshot_id": "pin", "origin": ORIGIN_A, "direction": "outgoing"}),
        json!({"snapshot_id": "pin", "symbol_id": null, "origin": ORIGIN_A, "direction": "outgoing"}),
        json!({"snapshot_id": "pin", "symbol_id": "7", "origin": ORIGIN_A, "direction": "outgoing"}),
        json!({"snapshot_id": "pin", "symbol_id": true, "origin": ORIGIN_A, "direction": "outgoing"}),
        json!({"snapshot_id": "pin", "symbol_id": [7], "origin": ORIGIN_A, "direction": "outgoing"}),
        json!({"snapshot_id": "pin", "symbol_id": {"id": 7}, "origin": ORIGIN_A, "direction": "outgoing"}),
        json!({"snapshot_id": "pin", "symbol_id": 7.0, "origin": ORIGIN_A, "direction": "outgoing"}),
        json!({"snapshot_id": "pin", "symbol_id": 0, "origin": ORIGIN_A, "direction": "outgoing"}),
        json!({"snapshot_id": "pin", "symbol_id": -1, "origin": ORIGIN_A, "direction": "outgoing"}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "direction": "outgoing"}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "origin": "", "direction": "outgoing"}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "origin": null, "direction": "outgoing"}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "origin": 7, "direction": "outgoing"}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "origin": ORIGIN_A}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "origin": ORIGIN_A, "direction": null}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "origin": ORIGIN_A, "direction": "both"}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "origin": ORIGIN_A, "direction": "Outgoing"}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "origin": ORIGIN_A, "direction": 1}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "origin": ORIGIN_A, "direction": "outgoing", "extra": 1}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "origin": ORIGIN_A, "direction": "outgoing", "depth": null}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "origin": ORIGIN_A, "direction": "outgoing", "depth": 0}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "origin": ORIGIN_A, "direction": "outgoing", "depth": 3}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "origin": ORIGIN_A, "direction": "outgoing", "depth": 1.5}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "origin": ORIGIN_A, "direction": "outgoing", "max_nodes": 0}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "origin": ORIGIN_A, "direction": "outgoing", "max_nodes": 65}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "origin": ORIGIN_A, "direction": "outgoing", "max_edges": 0}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "origin": ORIGIN_A, "direction": "outgoing", "max_edges": 101}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "origin": ORIGIN_A, "direction": "outgoing", "max_output_bytes": 0}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "origin": ORIGIN_A, "direction": "outgoing", "max_output_bytes": 262145}),
        json!({"snapshot_id": "pin", "symbol_id": 7, "origin": ORIGIN_A, "direction": "outgoing", "max_output_bytes": "67"}),
    ];
    for bad in invalid_cases {
        let result = client.call_tool("openxref_relationship_neighborhood", bad.clone());
        assert_structured_error(&result, "bad_request", Some(400));
        assert!(mock.requests().is_empty(), "local reject sent GET: {bad}");
        let _ = valid;
    }
    for raw in [
        r#"{"snapshot_id":"pin","symbol_id":9223372036854775808,"origin":"producer-a@1","direction":"outgoing"}"#,
        r#"{"snapshot_id":"pin","symbol_id":18446744073709551616,"origin":"producer-a@1","direction":"outgoing"}"#,
        r#"{"snapshot_id":"pin","symbol_id":7,"origin":"producer-a@1","direction":"outgoing","max_output_bytes":18446744073709551616}"#,
    ] {
        let result = client.request_raw_call_arguments("openxref_relationship_neighborhood", raw);
        assert_structured_error(&result, "bad_request", Some(400));
        assert!(mock.requests().is_empty(), "overflow raw sent GET: {raw}");
    }

    // Special raw pin/origin encoded exactly once; omitted options absent.
    let result = client.call_tool(
        "openxref_relationship_neighborhood",
        json!({
            "snapshot_id": special_pin,
            "symbol_id": 7,
            "origin": special_origin,
            "direction": "incoming",
        }),
    );
    let structured = assert_success(&result);
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    let expected = neighborhood_path(
        special_pin,
        "7",
        special_origin,
        "incoming",
        None,
        None,
        None,
        None,
    );
    assert_eq!(requests[0].target, expected);
    assert_eq!(
        structured,
        &root_only_response(
            special_pin,
            7,
            special_origin,
            "incoming",
            1,
            64,
            100,
            262144
        )
    );
    assert_eq!(structured.as_object().unwrap().len(), 13);
    assert!(expected
        .contains("snapshot_id=%20A%2BB%20%252B%20%26%20%E4%B8%AD%E6%96%87%20%F0%9F%98%80%20"));
    mock.clear_requests();

    // Explicit valid bounds forwarded exact decimal and omitted defaults.
    let option_mock = MockBackend::start(move |request| {
        assert_eq!(
            request.target,
            neighborhood_path(
                "pin",
                "7",
                ORIGIN_A,
                "outgoing",
                Some("2"),
                Some("64"),
                Some("100"),
                Some("262144"),
            )
        );
        let response = root_only_response("pin", 7, ORIGIN_A, "outgoing", 2, 64, 100, 262144);
        mock_json(200, "OK", &response)
    });
    let mut client_options = McpClient::start(binary, &option_mock.url());
    client_options.init();
    let result = client_options.call_tool(
        "openxref_relationship_neighborhood",
        json!({
            "snapshot_id": "pin",
            "symbol_id": 7,
            "origin": ORIGIN_A,
            "direction": "outgoing",
            "depth": 2,
            "max_nodes": 64,
            "max_edges": 100,
            "max_output_bytes": 262144,
        }),
    );
    assert_success(&result);
    assert_eq!(option_mock.requests().len(), 1);

    // Adjacent high exact IDs are forwarded and echoed without rounding.
    let high_mock = MockBackend::start(move |request| {
        let id = request
            .target
            .split("symbol_id=")
            .nth(1)
            .and_then(|rest| rest.split('&').next())
            .and_then(|raw| raw.parse::<i64>().ok())
            .unwrap();
        let response = root_only_response("pin", id, ORIGIN_A, "outgoing", 1, 64, 100, 262144);
        mock_json(200, "OK", &response)
    });
    let mut client_high = McpClient::start(binary, &high_mock.url());
    client_high.init();
    for id in [9_007_199_254_740_992_i64, 9_007_199_254_740_993_i64] {
        let result = client_high.call_tool(
            "openxref_relationship_neighborhood",
            json!({
                "snapshot_id": "pin",
                "symbol_id": id,
                "origin": ORIGIN_A,
                "direction": "outgoing",
            }),
        );
        let structured = assert_success(&result);
        assert_eq!(structured["root_symbol_id"], id);
        assert_eq!(structured["nodes"][0]["symbol_id"], id);
    }
    let targets: Vec<String> = high_mock.requests().into_iter().map(|r| r.target).collect();
    assert_eq!(
        targets,
        vec![
            neighborhood_path(
                "pin",
                "9007199254740992",
                ORIGIN_A,
                "outgoing",
                None,
                None,
                None,
                None
            ),
            neighborhood_path(
                "pin",
                "9007199254740993",
                ORIGIN_A,
                "outgoing",
                None,
                None,
                None,
                None
            ),
        ]
    );
    // Raw JSON high adjacent id +1 is accepted and forwarded exact too.
    let raw_result = client_high.request_raw_call_arguments(
        "openxref_relationship_neighborhood",
        r#"{"snapshot_id":"pin","symbol_id":9007199254740993,"origin":"producer-a@1","direction":"outgoing"}"#,
    );
    let raw_structured = assert_success(&raw_result);
    assert_eq!(raw_structured["root_symbol_id"], 9_007_199_254_740_993_i64);
    let _ = client.finish();
    let _ = client_options.finish();
    let _ = client_high.finish();
}

#[test]
fn mcp_relationship_neighborhood_typed_errors_and_malformed_payloads_fail_closed() {
    let binary = env!("CARGO_BIN_EXE_xref");
    let args = json!({
        "snapshot_id": "pin",
        "symbol_id": 7,
        "origin": ORIGIN_A,
        "direction": "outgoing",
    });

    // Backend typed 409/503 errors pass through with exact envelope/status.
    for (status, code, reason) in [
        (409, "relationship_origin_index_missing", "Conflict"),
        (409, "snapshot_mismatch", "Conflict"),
        (503, "busy", "Service Unavailable"),
    ] {
        let body =
            json!({"code": code, "error": format!("typed {code}"), "retryable": code == "busy"});
        let body_for_mock = body.clone();
        let mock = MockBackend::start(move |_request| mock_json(status, reason, &body_for_mock));
        let mut client = McpClient::start(binary, &mock.url());
        client.init();
        let result = client.call_tool("openxref_relationship_neighborhood", args.clone());
        assert_eq!(result["result"]["isError"], true, "{result}");
        assert_eq!(result["result"]["structuredContent"], body, "{result}");
        assert_eq!(result["result"]["_meta"]["http_status"], status, "{result}");
        assert_eq!(mock.requests().len(), 1);
        let _ = client.finish();
    }

    let good = root_only_response("pin", 7, ORIGIN_A, "outgoing", 1, 64, 100, 262144);
    let good_for_mock = good.clone();
    let mock = MockBackend::start(move |_request| mock_json(200, "OK", &good_for_mock));
    let mut client = McpClient::start(binary, &mock.url());
    client.init();
    let ok = client.call_tool("openxref_relationship_neighborhood", args.clone());
    assert_eq!(assert_success(&ok), &good);
    mock.clear_requests();

    // 200 wrong snapshot_id maps to typed 409 snapshot_mismatch with re-pin hint.
    let wrong_snapshot =
        root_only_response("other-pin", 7, ORIGIN_A, "outgoing", 1, 64, 100, 262144);
    let wrong_for_mock = wrong_snapshot.clone();
    let wrong_mock = MockBackend::start(move |_request| mock_json(200, "OK", &wrong_for_mock));
    let mut wrong_client = McpClient::start(binary, &wrong_mock.url());
    wrong_client.init();
    let result = wrong_client.call_tool("openxref_relationship_neighborhood", args.clone());
    assert_error(&result, "snapshot_mismatch", 409);
    assert!(result["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));
    assert_eq!(wrong_mock.requests().len(), 1);
    let _ = wrong_client.finish();

    // Closed shape/semantic mutations fail closed as typed internal.
    type Mutation<'a> = (&'a str, Box<dyn Fn(&mut Value)>);
    let mutations: Vec<Mutation<'_>> = vec![
        (
            "extra field",
            Box::new(|v| {
                v["root"] = json!("/tmp/x");
            }),
        ),
        (
            "missing field",
            Box::new(|v| {
                v.as_object_mut().unwrap().remove("partial");
            }),
        ),
        (
            "wrong root id",
            Box::new(|v| {
                v["root_symbol_id"] = json!(8);
            }),
        ),
        (
            "wrong origin",
            Box::new(|v| {
                v["origin"] = json!("other");
            }),
        ),
        (
            "wrong direction",
            Box::new(|v| {
                v["direction"] = json!("incoming");
            }),
        ),
        (
            "wrong depth echo",
            Box::new(|v| {
                v["depth"] = json!(2);
            }),
        ),
        (
            "wrong max_nodes echo",
            Box::new(|v| {
                v["max_nodes"] = json!(63);
            }),
        ),
        (
            "wrong max_output_bytes echo",
            Box::new(|v| {
                v["max_output_bytes"] = json!(262143);
            }),
        ),
        (
            "wrong output_bytes",
            Box::new(|v| {
                v["output_bytes"] = json!(1);
            }),
        ),
        (
            "duplicate node",
            Box::new(|v| {
                v["nodes"] = json!([{"symbol_id": 7, "depth": 0}, {"symbol_id": 7, "depth": 0}]);
            }),
        ),
        (
            "root not depth 0",
            Box::new(|v| {
                v["nodes"][0]["depth"] = json!(1);
            }),
        ),
        (
            "bad partial reason",
            Box::new(|v| {
                v["partial"] = json!({"reason":"other","expanded_nodes":1,"unexpanded_nodes":0});
            }),
        ),
        (
            "partial/work mismatch",
            Box::new(|v| {
                v["partial"] =
                    json!({"reason":"node_budget","expanded_nodes":1,"unexpanded_nodes":1});
            }),
        ),
        (
            "work wrong algorithm",
            Box::new(|v| {
                v["work"]["algorithm"] = json!("other");
            }),
        ),
        (
            "work expanded zero",
            Box::new(|v| {
                v["work"]["expanded_nodes"] = json!(0);
            }),
        ),
        (
            "partial flag complete unexpanded",
            Box::new(|v| {
                v["work"]["unexpanded_nodes"] = json!(1);
            }),
        ),
        (
            "candidate rows completed mismatch",
            Box::new(|v| {
                v["work"]["candidate_rows_read"] = json!(1);
            }),
        ),
        (
            "missing edges",
            Box::new(|v| {
                v.as_object_mut().unwrap().remove("edges");
            }),
        ),
    ];
    for (label, mutate) in mutations {
        let mut mutated = good.clone();
        mutate(&mut mutated);
        let respond = mutated.clone();
        let case_mock = MockBackend::start(move |_request| mock_json(200, "OK", &respond));
        let mut case_client = McpClient::start(binary, &case_mock.url());
        case_client.init();
        let result = case_client.call_tool("openxref_relationship_neighborhood", args.clone());
        assert_eq!(result["result"]["isError"], true, "{label}: {result}");
        assert_eq!(
            result["result"]["structuredContent"]["code"], "internal",
            "{label}: {result}"
        );
        assert_text_matches_structured(&result["result"]);
        assert_eq!(case_mock.requests().len(), 1, "{label}");
        let _ = case_client.finish();
    }
    let _ = client.finish();
}

#[test]
fn mcp_relationship_neighborhood_shared_validator_parity_fixture() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../tools/fixtures/relationship-neighborhood-validator-parity.json"
    ))
    .unwrap();
    assert_eq!(
        fixture["schema"],
        "openxref-relationship-neighborhood-validator-parity-v1"
    );
    let cases = fixture["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 26);
    let binary = env!("CARGO_BIN_EXE_xref");
    let mut accepted = 0usize;
    let mut rejected = 0usize;
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let accept = case["accept"].as_bool().unwrap();
        let args = case["args"].clone();
        let payload = case["payload"].clone();
        let respond = payload.clone();
        let mock = MockBackend::start(move |_request| mock_json(200, "OK", &respond));
        let mut client = McpClient::start(binary, &mock.url());
        client.init();
        let result = client.call_tool("openxref_relationship_neighborhood", args);
        if accept {
            accepted += 1;
            let structured = assert_success(&result);
            assert_eq!(structured, &payload, "{name}: {result}");
        } else {
            rejected += 1;
            assert_eq!(result["result"]["isError"], true, "{name}: {result}");
            assert_eq!(
                result["result"]["structuredContent"]["code"], "internal",
                "{name}: {result}"
            );
            assert_text_matches_structured(&result["result"]);
        }
        assert_eq!(mock.requests().len(), 1, "{name}");
        let _ = client.finish();
    }
    assert_eq!((accepted, rejected), (13, 13));
}
