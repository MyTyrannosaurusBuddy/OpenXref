#![allow(dead_code)]
//! Real `xref serve --mount-blame-root` + raw MCP stdio and mock-backend tests
//! for `openxref_mount_file_blame` (#299), a thin read-only adapter over
//! `GET /api/v1/file/mount-blame` (#283/#285/#281).

use std::collections::BTreeMap;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use xref_index::history::{
    pinned_mount_file_blame_for_snapshot, AuthorizedMountRoot, BlameIncompleteReason,
    FileBlameLine, FileBlameOptions, MountFileBlame,
};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::Searcher;

const MOUNT_BLAME_ROUTE: &str = "/api/v1/file/mount-blame";

const MOUNT_ONE: &str = "mount-one";
const MOUNT_TWO: &str = "mount-two";
const MOUNT_SHALLOW: &str = "mount-shallow";
const MOUNT_MISSING: &str = "mount-missing";
const MOUNT_UNMAPPED: &str = "mount-unmapped";
const SAME_PATH: &str = "src/same.c";
const SPECIAL_PATH: &str = "src/中文 空格+a+%2B.c";
const CRLF_PATH: &str = "src/crlf 行.c";
const RENAME_OLD: &str = "src/old name.c";
const RENAME_NEW: &str = "src/new name.c";
const BIG_PATH: &str = "src/big.c";
const LOOSE_PATH: &str = "loose.c";
const VENDOR_PATH: &str = "vendor/non-git/src/vendor.c";

const MOUNT_BLAME_ATTRIBUTION_NOTE: &str = "default git blame semantics for the pinned commit and literal path; no -M/-C move/copy detection; porcelain commit, filename and original line are returned verbatim, so source_path is not normalized to the requested path";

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
    git(root, &["config", "core.safecrlf", "false"]);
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

fn raw_http(port: u16, method: &str, path: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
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

fn blame_uri(snapshot_id: &str, path: &str, start_line: usize, end_line: usize) -> String {
    format!(
        "{MOUNT_BLAME_ROUTE}?snapshot_id={}&path={}&start_line={start_line}&end_line={end_line}",
        query_encode(snapshot_id),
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

fn start_server(binary: &str, args: &[String], port: u16, trace: Option<&Path>) -> (Server, u16) {
    let mut command = Command::new(binary);
    command
        .args(args)
        .args(["--bind", "127.0.0.1", "-p", &port.to_string()]);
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
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            let (status, _headers, body) = get_json(port, "/api/v1/health");
            if status == 200 && body["ready"] == true {
                return (server, port);
            }
        }
        assert!(
            Instant::now() < deadline,
            "xref serve did not become healthy on 127.0.0.1:{port}"
        );
        thread::sleep(Duration::from_millis(25));
    }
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
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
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

const RESPONSE_KEYS: [&str; 19] = [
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

fn assert_closed_response(body: &Value) {
    let object = body.as_object().expect("response object");
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    let mut expected = RESPONSE_KEYS.to_vec();
    keys.sort_unstable();
    expected.sort_unstable();
    assert_eq!(keys, expected, "unexpected 19-field response: {body}");
    for forbidden in [
        "path",
        "root",
        "source_root",
        "source_revision",
        "workspace_repositories",
        "authorization",
        "repository",
        "fatal:",
        "not a git repository",
    ] {
        assert!(
            object.get(forbidden).is_none(),
            "unexpected/leaked field {forbidden}: {body}"
        );
    }
    assert_eq!(object["max_lines"], 200);
    assert_eq!(object["max_output_bytes"], 262_144);
    assert_eq!(object["timeout_ms"], 5_000);
    assert_eq!(object["moves_copies_followed"], false);
    assert_eq!(object["attribution_note"], MOUNT_BLAME_ATTRIBUTION_NOTE);
    let lines = body["lines"].as_array().expect("lines array");
    for line in lines {
        let line_object = line.as_object().expect("line object");
        let mut line_keys: Vec<&str> = line_object.keys().map(String::as_str).collect();
        line_keys.sort_unstable();
        assert_eq!(
            line_keys,
            vec!["commit", "line_number", "original_line", "source_path"],
            "line must be closed four-field object: {line}"
        );
    }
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

fn assert_no_path_or_stderr_leak(value: &Value, forbidden: &[PathBuf]) {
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
        for forbidden_fragment in [
            "fatal:",
            "not a git repository",
            "usage: git",
            "no such file or directory",
        ] {
            assert!(
                !lower.contains(forbidden_fragment),
                "response leaked git stderr fragment {forbidden_fragment:?} in {text:?}"
            );
        }
    }
}

struct Fixture {
    _tmp: tempfile::TempDir,
    workspace: PathBuf,
    index: PathBuf,
    mount_one: PathBuf,
    mount_two: PathBuf,
    mount_shallow: PathBuf,
    mount_missing: PathBuf,
    mount_unmapped: PathBuf,
    vendor: PathBuf,
    gen_a: String,
    gen_b: String,
    one_a: String,
    one_b: String,
    two_a: String,
    two_b: String,
    shallow_commit: String,
    missing_commit: String,
}

impl Fixture {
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
                mount: MOUNT_SHALLOW.to_string(),
                repo_root: self.mount_shallow.clone(),
            },
            AuthorizedMountRoot {
                mount: MOUNT_MISSING.to_string(),
                repo_root: self.mount_missing.clone(),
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
            self.mount_shallow.clone(),
            self.mount_missing.clone(),
            self.mount_unmapped.clone(),
            self.vendor.clone(),
        ]
    }
}

fn fixture() -> Fixture {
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
             <project name="shallow/project" path="mount-shallow" revision="declared/shallow"/>
             <project name="missing/project" path="mount-missing" revision="declared/missing"/>
             <project name="unmapped/project" path="mount-unmapped" revision="declared/unmapped"/>
             <project name="vendor/project" path="vendor/non-git" revision="declared/vendor"/>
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
    let mut large = String::new();
    for line in 1..=100 {
        large.push_str(&format!(
            "int cap_line_{line}(void) {{ /* {} */ return {line}; }}\n",
            "x".repeat(3_500)
        ));
    }
    write(&mount_one, BIG_PATH, &large);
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

    let mount_shallow = workspace.join(MOUNT_SHALLOW);
    init_repo(&mount_shallow, "Shallow", "shallow@example.test");
    write(
        &mount_shallow,
        SAME_PATH,
        "int shallow_one(void) { return 1; }\nint shallow_two(void) { return 2; }\n",
    );
    let shallow_commit = commit_all(&mount_shallow, "shallow A");
    fs::write(
        mount_shallow.join(".git").join("shallow"),
        format!("{shallow_commit}\n"),
    )
    .unwrap();

    let mount_missing = workspace.join(MOUNT_MISSING);
    init_repo(&mount_missing, "Missing", "missing@example.test");
    write(
        &mount_missing,
        SAME_PATH,
        "int missing_one(void) { return 1; }\n",
    );
    let missing_commit = commit_all(&mount_missing, "missing A");

    let mount_unmapped = workspace.join(MOUNT_UNMAPPED);
    init_repo(&mount_unmapped, "Unmapped", "unmapped@example.test");
    write(
        &mount_unmapped,
        SAME_PATH,
        "int unmapped(void) { return 1; }\n",
    );
    let _ = commit_all(&mount_unmapped, "unmapped A");

    let vendor = workspace.join("vendor/non-git");
    write(&vendor, "src/vendor.c", "int vendor(void) { return 0; }\n");
    write(&workspace, LOOSE_PATH, "int loose(void) { return 0; }\n");

    let (gen_a, manifest_a) = build_generation(&workspace, &index);
    assert_eq!(mount_commit(&manifest_a, MOUNT_ONE), one_a);
    assert_eq!(mount_commit(&manifest_a, MOUNT_TWO), two_a);
    assert_eq!(mount_commit(&manifest_a, MOUNT_SHALLOW), shallow_commit);
    assert_eq!(mount_commit(&manifest_a, MOUNT_MISSING), missing_commit);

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

    let (gen_b, manifest_b) = build_generation(&workspace, &index);
    assert_ne!(gen_a, gen_b);
    assert_eq!(mount_commit(&manifest_b, MOUNT_ONE), one_b);
    assert_eq!(mount_commit(&manifest_b, MOUNT_TWO), two_b);

    // Remove the loose tree object of the captured missing mount commit so
    // pinned blame returns typed history_object_missing.
    let tree_oid = git(
        &mount_missing,
        &["rev-parse", &format!("{missing_commit}^{{tree}}")],
    );
    let object_path = mount_missing
        .join(".git")
        .join("objects")
        .join(&tree_oid[..2])
        .join(&tree_oid[2..]);
    assert!(
        object_path.is_file(),
        "expected loose tree object at {object_path:?}"
    );
    fs::remove_file(&object_path).unwrap();

    // Live C/dirty worktrees never enter the fixed B generation.
    write(
        &mount_one,
        SAME_PATH,
        "int shared(void) { return 1; }\nint alpha(void) { return 12; }\nint beta(void) { return 100; }\nint gamma(void) { return 3000; }\n",
    );
    let one_c = commit_all(&mount_one, "mount-one C live");
    assert_ne!(one_c, one_b);
    write(
        &mount_one,
        SAME_PATH,
        "DIRTY LIVE WORKTREE MUST NOT APPEAR\n",
    );
    write(&mount_one, "untracked-live.c", "untracked\n");
    write(&mount_two, SAME_PATH, "DIRTY LIVE TWO MUST NOT APPEAR\n");

    Fixture {
        _tmp: tmp,
        workspace,
        index,
        mount_one,
        mount_two,
        mount_shallow,
        mount_missing,
        mount_unmapped,
        vendor,
        gen_a,
        gen_b,
        one_a,
        one_b,
        two_a,
        two_b,
        shallow_commit,
        missing_commit,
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
                "clientInfo": {"name": "mcp-mount-blame-test", "version": "1.0"}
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

fn mcp_percent_encode(raw: &str) -> String {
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

fn mount_blame_mcp_path(snapshot_id: &str, path: &str, start_line: u64, end_line: u64) -> String {
    format!(
        "{MOUNT_BLAME_ROUTE}?snapshot_id={}&path={}&start_line={start_line}&end_line={end_line}",
        mcp_percent_encode(snapshot_id),
        mcp_percent_encode(path)
    )
}

fn mcp_mount_blame_valid_sample(
    snapshot_id: &str,
    mount: &str,
    workspace_path: &str,
    repo_relative_path: &str,
    start_line: u64,
    end_line: u64,
) -> Value {
    let commit = "1".repeat(40);
    let lines: Vec<Value> = (start_line..=end_line)
        .map(|line_number| {
            json!({
                "line_number": line_number,
                "commit": commit,
                "source_path": repo_relative_path,
                "original_line": line_number,
            })
        })
        .collect();
    let min_output_bytes = lines
        .iter()
        .map(|line| {
            line["commit"].as_str().unwrap().len()
                + line["original_line"].to_string().len()
                + line["line_number"].to_string().len()
                + 15
        })
        .sum::<usize>();
    json!({
        "snapshot_id": snapshot_id,
        "mount": mount,
        "project_name": "shared/project",
        "recorded_commit": commit,
        "workspace_path": workspace_path,
        "repo_relative_path": repo_relative_path,
        "start_line": start_line,
        "end_line": end_line,
        "max_lines": 200,
        "max_output_bytes": 262144,
        "timeout_ms": 5000,
        "lines": lines,
        "output_bytes": (min_output_bytes + 100) as u64,
        "complete": true,
        "truncated": false,
        "shallow": false,
        "moves_copies_followed": false,
        "attribution_note": MOUNT_BLAME_ATTRIBUTION_NOTE,
        "incomplete_reasons": [],
    })
}

#[test]
fn mcp_mount_file_blame_local_validation_raw_encoding_and_typed_errors() {
    let binary = env!("CARGO_BIN_EXE_xref");
    let special_workspace = format!("{MOUNT_ONE}/{SPECIAL_PATH}");
    let response =
        mcp_mount_blame_valid_sample("gen-b", MOUNT_ONE, &special_workspace, SPECIAL_PATH, 1, 2);
    let respond = response.clone();
    let mock = MockBackend::start(move |_request| mock_json(200, "OK", &respond));
    let mut client = McpClient::start(binary, &mock.url());
    client.init();
    mock.clear_requests();

    let valid_args = json!({
        "snapshot_id": "gen-b",
        "path": special_workspace,
        "start_line": 1,
        "end_line": 2,
    });
    let long_path = format!("{MOUNT_ONE}/{}", "a".repeat(4090));
    let mut invalid_cases = vec![
        json!({}),
        json!({"path": special_workspace, "start_line": 1, "end_line": 2}),
        json!({"snapshot_id": "gen-b", "start_line": 1, "end_line": 2}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "end_line": 2}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": 1}),
        json!({"snapshot_id": null, "path": special_workspace, "start_line": 1, "end_line": 2}),
        json!({"snapshot_id": 1, "path": special_workspace, "start_line": 1, "end_line": 2}),
        json!({"snapshot_id": true, "path": special_workspace, "start_line": 1, "end_line": 2}),
        json!({"snapshot_id": "", "path": special_workspace, "start_line": 1, "end_line": 2}),
        json!({"snapshot_id": "   ", "path": special_workspace, "start_line": 1, "end_line": 2}),
        json!({"snapshot_id": " \t\n ", "path": special_workspace, "start_line": 1, "end_line": 2}),
        json!({"snapshot_id": "gen-b", "path": null, "start_line": 1, "end_line": 2}),
        json!({"snapshot_id": "gen-b", "path": 7, "start_line": 1, "end_line": 2}),
        json!({"snapshot_id": "gen-b", "path": "", "start_line": 1, "end_line": 2}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": null, "end_line": 2}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": 1.0, "end_line": 2}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": "1", "end_line": 2}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": true, "end_line": 2}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": 0, "end_line": 2}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": -1, "end_line": 2}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": 1, "end_line": null}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": 1, "end_line": 2.0}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": 1, "end_line": "2"}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": 1, "end_line": false}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": 2, "end_line": 1}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": 1, "end_line": 201}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": 1, "end_line": 0}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": 1, "end_line": 2, "extra": 1}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": 1, "end_line": 2, "root": "x"}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": 1, "end_line": 2, "repo": "x"}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": 1, "end_line": 2, "mount": MOUNT_ONE}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": 1, "end_line": 2, "project": "shared/project"}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": 1, "end_line": 2, "commit": "1"}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": 1, "end_line": 2, "revision": "HEAD"}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": 1, "end_line": 2, "max_lines": 200}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": 1, "end_line": 2, "max_output_bytes": 262144}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": 1, "end_line": 2, "timeout_ms": 5000}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": 1, "end_line": 2, "cursor": "x"}),
        json!({"snapshot_id": "gen-b", "path": special_workspace, "start_line": 1, "end_line": 2, "limit": 1}),
    ];
    for invalid_path in [
        "/abs/src/a.c",
        "mount-one\\src\\a.c",
        "mount-one/../a.c",
        "mount-one/./a.c",
        "mount-one//a.c",
        "mount-one/src/",
        "mount-one/src/\u{0000}a.c",
        "mount-one/src/a\nb.c",
    ] {
        invalid_cases.push(json!({
            "snapshot_id": "gen-b",
            "path": invalid_path,
            "start_line": 1,
            "end_line": 2,
        }));
    }
    invalid_cases.push(json!({
        "snapshot_id": "gen-b",
        "path": long_path,
        "start_line": 1,
        "end_line": 2,
    }));
    for bad in invalid_cases {
        let result = client.call_tool("openxref_mount_file_blame", bad.clone());
        assert_eq!(result["result"]["isError"], true, "{bad}: {result}");
        assert_eq!(
            result["result"]["structuredContent"]["code"], "bad_request",
            "{bad}: {result}"
        );
        assert_eq!(
            result["result"]["structuredContent"]["retryable"], false,
            "{bad}: {result}"
        );
        assert_eq!(
            result["result"]["_meta"]["http_status"], 400,
            "{bad}: {result}"
        );
        assert_text_matches_structured(&result["result"]);
        assert!(mock.requests().is_empty(), "local reject sent GET: {bad}");
    }
    for raw in [
        r#"{"snapshot_id":"gen-b","path":"mount-one/src/a.c","start_line":18446744073709551616,"end_line":2}"#,
        r#"{"snapshot_id":"gen-b","path":"mount-one/src/a.c","start_line":1,"end_line":18446744073709551616}"#,
    ] {
        let result = client.request_raw_call_arguments("openxref_mount_file_blame", raw);
        assert_eq!(
            result["result"]["structuredContent"]["code"], "bad_request",
            "{raw}: {result}"
        );
        assert_eq!(
            result["result"]["_meta"]["http_status"], 400,
            "{raw}: {result}"
        );
        assert!(mock.requests().is_empty(), "overflow raw sent GET: {raw}");
    }

    let result = client.call_tool("openxref_mount_file_blame", valid_args);
    assert_eq!(assert_success(&result), &response);
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(
        requests[0].target,
        mount_blame_mcp_path("gen-b", &special_workspace, 1, 2)
    );
    assert!(requests[0].target.contains("%E4%B8%AD%E6%96%87"));
    assert!(requests[0].target.contains("%252B"));
    assert!(requests[0].target.contains("%2B"));
    assert!(requests[0].target.contains("%2F"));
    assert!(requests[0].target.contains("%20"));

    for (status, code, retryable, reason) in [
        (400, "bad_request", false, "Bad Request"),
        (404, "not_found", false, "Not Found"),
        (404, "mount_file_uncaptured", false, "Not Found"),
        (409, "snapshot_mismatch", false, "Conflict"),
        (409, "snapshot_revision_unavailable", false, "Conflict"),
        (409, "history_repository_unavailable", false, "Conflict"),
        (409, "history_repository_unsupported", false, "Conflict"),
        (409, "history_object_missing", false, "Conflict"),
        (409, "mount_file_provenance_unavailable", false, "Conflict"),
        (
            409,
            "mount_file_authorization_unavailable",
            false,
            "Conflict",
        ),
        (
            500,
            "history_git_unsupported",
            false,
            "Internal Server Error",
        ),
        (500, "internal", false, "Internal Server Error"),
        (503, "busy", true, "Service Unavailable"),
    ] {
        let body = json!({"code": code, "error": format!("typed {code}"), "retryable": retryable});
        let body_for_mock = body.clone();
        let case_mock =
            MockBackend::start(move |_request| mock_json(status, reason, &body_for_mock));
        let mut case_client = McpClient::start(binary, &case_mock.url());
        case_client.init();
        let result = case_client.call_tool(
            "openxref_mount_file_blame",
            json!({
                "snapshot_id": "gen-b",
                "path": special_workspace,
                "start_line": 1,
                "end_line": 2,
            }),
        );
        assert_eq!(result["result"]["isError"], true, "{result}");
        assert_eq!(result["result"]["structuredContent"], body, "{result}");
        assert_eq!(result["result"]["_meta"]["http_status"], status, "{result}");
        assert_text_matches_structured(&result["result"]);
        assert_eq!(case_mock.requests().len(), 1);
        let _ = case_client.finish();
    }

    let mut wrong_snapshot = response.clone();
    wrong_snapshot["snapshot_id"] = json!("other-snapshot");
    let wrong_for_mock = wrong_snapshot.clone();
    let wrong_mock = MockBackend::start(move |_request| mock_json(200, "OK", &wrong_for_mock));
    let mut wrong_client = McpClient::start(binary, &wrong_mock.url());
    wrong_client.init();
    let result = wrong_client.call_tool(
        "openxref_mount_file_blame",
        json!({
            "snapshot_id": "gen-b",
            "path": special_workspace,
            "start_line": 1,
            "end_line": 2,
        }),
    );
    assert_eq!(
        result["result"]["structuredContent"]["code"], "snapshot_mismatch",
        "{result}"
    );
    assert_eq!(result["result"]["_meta"]["http_status"], 409, "{result}");
    assert!(result["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));
    assert_text_matches_structured(&result["result"]);
    assert_eq!(wrong_mock.requests().len(), 1);
    let _ = wrong_client.finish();

    for malformed_body in [json!([]), json!("string"), json!(null)] {
        let body_for_mock = malformed_body.clone();
        let case_mock = MockBackend::start(move |_request| mock_json(200, "OK", &body_for_mock));
        let mut case_client = McpClient::start(binary, &case_mock.url());
        case_client.init();
        let result = case_client.call_tool(
            "openxref_mount_file_blame",
            json!({
                "snapshot_id": "gen-b",
                "path": special_workspace,
                "start_line": 1,
                "end_line": 2,
            }),
        );
        assert_eq!(
            result["result"]["structuredContent"]["code"], "internal",
            "{result}"
        );
        assert_text_matches_structured(&result["result"]);
        assert_eq!(case_mock.requests().len(), 1);
        let _ = case_client.finish();
    }

    let mut mutated_cases: Vec<(&str, Value)> = Vec::new();
    let mut mutated = response.clone();
    mutated["workspace_path"] = json!(format!("{MOUNT_TWO}/{SPECIAL_PATH}"));
    mutated_cases.push(("workspace path mismatch", mutated));
    let mut mutated = response.clone();
    mutated["start_line"] = json!(2);
    mutated_cases.push(("range echo mismatch", mutated));
    let mut mutated = response.clone();
    mutated["lines"][0]["line_number"] = json!(2);
    mutated_cases.push(("line number nonconsecutive", mutated));
    let mut mutated = response.clone();
    mutated["complete"] = json!(false);
    mutated_cases.push(("complete without reason", mutated));
    let mut mutated = response.clone();
    mutated["output_bytes"] = json!(1);
    mutated_cases.push(("output below lower bound", mutated));
    let mut mutated = response.clone();
    mutated["root"] = json!("/host/root");
    mutated_cases.push(("extra root field", mutated));
    let mut mutated = response.clone();
    mutated["lines"][0]["author_name"] = json!("leaked");
    mutated_cases.push(("line extra author field", mutated));
    for (label, payload) in mutated_cases {
        let respond = payload.clone();
        let case_mock = MockBackend::start(move |_request| mock_json(200, "OK", &respond));
        let mut case_client = McpClient::start(binary, &case_mock.url());
        case_client.init();
        let result = case_client.call_tool(
            "openxref_mount_file_blame",
            json!({
                "snapshot_id": "gen-b",
                "path": special_workspace,
                "start_line": 1,
                "end_line": 2,
            }),
        );
        assert_eq!(
            result["result"]["structuredContent"]["code"], "internal",
            "{label}: {result}"
        );
        assert_text_matches_structured(&result["result"]);
        let rendered = result.to_string();
        assert!(
            !rendered.contains(&special_workspace),
            "{label}: leaked workspace path: {rendered}"
        );
        assert!(
            !rendered.contains("shared/project"),
            "{label}: leaked project name: {rendered}"
        );
        assert_eq!(case_mock.requests().len(), 1, "{label}");
        let _ = case_client.finish();
    }
    let _ = client.finish();
}

#[test]
fn mcp_mount_file_blame_real_multi_mount_http_parity_range_unicode_and_errors() {
    let _guard = SERVER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let auth = fx.authorized();
    let forbidden = fx.forbidden_paths();
    let baseline_workspace = tree_fingerprint(&fx.workspace);
    let baseline_index = tree_fingerprint(&fx.index);

    let mount_one_arg = fx.mount_one.to_string_lossy().into_owned();
    let mount_two_arg = fx.mount_two.to_string_lossy().into_owned();
    let mount_shallow_arg = fx.mount_shallow.to_string_lossy().into_owned();
    let mount_missing_arg = fx.mount_missing.to_string_lossy().into_owned();
    let mut args = vec![
        "serve".to_string(),
        "-i".to_string(),
        fx.index.to_string_lossy().into_owned(),
        "--snapshot".to_string(),
        fx.gen_b.clone(),
    ];
    for spec in [
        format!("{MOUNT_ONE}={mount_one_arg}"),
        format!("{MOUNT_TWO}={mount_two_arg}"),
        format!("{MOUNT_SHALLOW}={mount_shallow_arg}"),
        format!("{MOUNT_MISSING}={mount_missing_arg}"),
    ] {
        args.push("--mount-blame-root".to_string());
        args.push(spec);
    }
    let port = free_port();
    let (_server, _) = start_server(binary, &args, port, None);
    let proxy = RecordingProxy::start(port);
    let mut client = McpClient::start(binary, &proxy.url());
    let init = client.init();
    let instructions = init["result"]["instructions"].as_str().unwrap();
    for needle in [
        "openxref_mount_file_blame",
        "GET /api/v1/file/mount-blame",
        "closed 19-field",
        "partial",
        "no capability preflight",
        "never clamped",
        "root/repo/commit/revision/Git argument",
    ] {
        assert!(
            instructions.contains(needle),
            "missing {needle}: {instructions}"
        );
    }
    let tools = client.request("tools/list", json!({}))["result"]["tools"].clone();
    let tool_list = tools.as_array().unwrap();
    assert_eq!(tool_list.len(), 26);
    let tool = tool_list
        .iter()
        .find(|tool| tool["name"] == "openxref_mount_file_blame")
        .expect("openxref_mount_file_blame schema");
    let schema = &tool["inputSchema"];
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(
        schema["required"],
        json!(["snapshot_id", "path", "start_line", "end_line"])
    );
    assert_eq!(schema["properties"]["snapshot_id"]["minLength"], 1);
    assert_eq!(schema["properties"]["path"]["minLength"], 1);
    assert_eq!(schema["properties"]["path"]["maxLength"], 4096);
    assert_eq!(schema["properties"]["start_line"]["minimum"], 1);
    assert_eq!(schema["properties"]["end_line"]["minimum"], 1);
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    assert_eq!(tool["annotations"]["destructiveHint"], false);
    assert_eq!(tool["annotations"]["idempotentHint"], true);
    assert_eq!(tool["annotations"]["openWorldHint"], false);

    let searcher_b = Searcher::open_generation(&fx.workspace, &fx.index, &fx.gen_b).unwrap();

    let call_positive = |client: &mut McpClient,
                         proxy: &RecordingProxy,
                         port: u16,
                         snapshot_id: &str,
                         path: &str,
                         start_line: u64,
                         end_line: u64,
                         repo: &Path,
                         commit: &str,
                         repo_relative_path: &str|
     -> Value {
        let result = client.call_tool(
            "openxref_mount_file_blame",
            json!({
                "snapshot_id": snapshot_id,
                "path": path,
                "start_line": start_line,
                "end_line": end_line,
            }),
        );
        let structured = assert_success(&result);
        let expected_path = mount_blame_mcp_path(snapshot_id, path, start_line, end_line);
        assert_eq!(
            proxy.take_requests(),
            vec![format!("GET {expected_path} HTTP/1.1")]
        );
        let (status, _, direct) = get_json(port, &expected_path);
        assert_eq!(status, 200, "{direct}");
        assert_eq!(structured, &direct);
        assert_closed_response(structured);
        assert_no_path_or_stderr_leak(structured, &forbidden);
        let rendered = structured.to_string();
        for needle in &forbidden {
            let needle = needle.to_string_lossy();
            assert!(
                !rendered.contains(needle.as_ref()),
                "success leaked {needle}: {rendered}"
            );
        }
        let library = pinned_mount_file_blame_for_snapshot(
            &searcher_b,
            snapshot_id,
            path,
            start_line as usize,
            end_line as usize,
            &auth,
            FileBlameOptions::default(),
        )
        .unwrap();
        assert_eq!(structured, &library_blame_json(&library));
        let oracle = oracle_blame(
            repo,
            commit,
            repo_relative_path,
            start_line as usize,
            end_line as usize,
        );
        let lines = structured["lines"].as_array().unwrap();
        assert!(lines.len() <= oracle.lines.len());
        for (index, (http_line, oracle_line)) in lines.iter().zip(&oracle.lines).enumerate() {
            assert_eq!(http_line["line_number"], oracle_line.line_number as u64);
            assert_eq!(http_line["line_number"], start_line + index as u64);
            assert_eq!(http_line["commit"], oracle_line.commit);
            assert_eq!(http_line["source_path"], oracle_line.source_path);
            assert_eq!(http_line["original_line"], oracle_line.original_line as u64);
        }
        if structured["complete"] == true && structured["truncated"] == false {
            assert_eq!(lines.len(), oracle.lines.len());
            assert_eq!(structured["output_bytes"], oracle.stdout_bytes as u64);
        }
        structured.clone()
    };
    let call_error = |client: &mut McpClient,
                      proxy: &RecordingProxy,
                      port: u16,
                      snapshot_id: &str,
                      path: &str,
                      start_line: u64,
                      end_line: u64,
                      expected_status: u16,
                      expected_code: &str|
     -> Value {
        let result = client.call_tool(
            "openxref_mount_file_blame",
            json!({
                "snapshot_id": snapshot_id,
                "path": path,
                "start_line": start_line,
                "end_line": end_line,
            }),
        );
        assert_eq!(result["result"]["isError"], true, "{result}");
        let payload = &result["result"]["structuredContent"];
        assert_eq!(payload["code"], expected_code, "{result}");
        assert_eq!(payload["retryable"], false, "{result}");
        assert_eq!(
            result["result"]["_meta"]["http_status"], expected_status,
            "{result}"
        );
        assert_text_matches_structured(&result["result"]);
        let expected_path = mount_blame_mcp_path(snapshot_id, path, start_line, end_line);
        assert_eq!(
            proxy.take_requests(),
            vec![format!("GET {expected_path} HTTP/1.1")]
        );
        let (status, _, direct) = get_json(port, &expected_path);
        assert_eq!(status, expected_status, "{direct}");
        assert_eq!(payload, &direct);
        assert_no_path_or_stderr_leak(payload, &forbidden);
        if expected_code == "snapshot_mismatch" {
            assert!(result["result"]["_meta"]["hint"]
                .as_str()
                .unwrap()
                .contains("re-pin"));
        }
        let rendered = result.to_string();
        for needle in &forbidden {
            let needle = needle.to_string_lossy();
            assert!(
                !rendered.contains(needle.as_ref()),
                "error leaked {needle}: {rendered}"
            );
        }
        payload.clone()
    };

    let workspace_one = format!("{MOUNT_ONE}/{SAME_PATH}");
    let workspace_two = format!("{MOUNT_TWO}/{SAME_PATH}");
    let one = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &workspace_one,
        1,
        4,
        &fx.mount_one,
        &fx.one_b,
        SAME_PATH,
    );
    assert_eq!(one["mount"], MOUNT_ONE);
    assert_eq!(one["project_name"], "shared/project");
    assert_eq!(one["recorded_commit"], fx.one_b.as_str());
    assert_eq!(one["workspace_path"], workspace_one.as_str());
    assert_eq!(one["repo_relative_path"], SAME_PATH);
    assert_eq!(one["complete"], true);
    assert_eq!(one["truncated"], false);
    assert_eq!(one["shallow"], false);
    assert!(!one.to_string().contains("dirty live"));
    let two = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &workspace_two,
        1,
        4,
        &fx.mount_two,
        &fx.two_b,
        SAME_PATH,
    );
    assert_eq!(two["mount"], MOUNT_TWO);
    assert_eq!(two["recorded_commit"], fx.two_b.as_str());
    assert_eq!(two["project_name"], one["project_name"]);
    assert_ne!(one["recorded_commit"], two["recorded_commit"]);
    assert!(!two.to_string().contains("dirty live"));

    let special_workspace = format!("{MOUNT_ONE}/{SPECIAL_PATH}");
    let special = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &special_workspace,
        1,
        3,
        &fx.mount_one,
        &fx.one_b,
        SPECIAL_PATH,
    );
    assert_eq!(special["repo_relative_path"], SPECIAL_PATH);
    let special_path = mount_blame_mcp_path(&fx.gen_b, &special_workspace, 1, 3);
    assert!(special_path.contains("%E4%B8%AD%E6%96%87"));
    assert!(special_path.contains("%2B"));
    assert!(special_path.contains("%252B"));
    assert!(special_path.contains("%20"));

    let crlf_workspace = format!("{MOUNT_ONE}/{CRLF_PATH}");
    let crlf = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &crlf_workspace,
        1,
        3,
        &fx.mount_one,
        &fx.one_b,
        CRLF_PATH,
    );
    assert_eq!(crlf["lines"].as_array().unwrap().len(), 3);
    assert_eq!(
        raw_blob(&fx.mount_one, &fx.one_b, CRLF_PATH),
        b"line one\r\nline two edited\r\nlast line without lf"
    );

    let rename_workspace = format!("{MOUNT_ONE}/{RENAME_NEW}");
    let renamed = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &rename_workspace,
        1,
        2,
        &fx.mount_one,
        &fx.one_b,
        RENAME_NEW,
    );
    let sources: Vec<&str> = renamed["lines"]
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

    let subrange = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &workspace_one,
        2,
        3,
        &fx.mount_one,
        &fx.one_b,
        SAME_PATH,
    );
    assert_eq!(subrange["start_line"], 2);
    assert_eq!(subrange["end_line"], 3);
    let single = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &workspace_one,
        1,
        1,
        &fx.mount_one,
        &fx.one_b,
        SAME_PATH,
    );
    assert_eq!(single["lines"].as_array().unwrap().len(), 1);

    let shallow_workspace = format!("{MOUNT_SHALLOW}/{SAME_PATH}");
    let shallow = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &shallow_workspace,
        1,
        2,
        &fx.mount_shallow,
        &fx.shallow_commit,
        SAME_PATH,
    );
    assert_eq!(shallow["shallow"], true);
    assert_eq!(shallow["complete"], false);
    assert_eq!(shallow["truncated"], false);
    assert_eq!(shallow["incomplete_reasons"], json!(["shallow_repository"]));
    assert_eq!(shallow["lines"].as_array().unwrap().len(), 2);

    let big_workspace = format!("{MOUNT_ONE}/{BIG_PATH}");
    let capped = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_b,
        &big_workspace,
        1,
        100,
        &fx.mount_one,
        &fx.one_b,
        BIG_PATH,
    );
    assert_eq!(capped["complete"], false);
    assert_eq!(capped["truncated"], true);
    assert_eq!(capped["shallow"], false);
    assert_eq!(capped["output_bytes"], 262_144);
    assert_eq!(
        capped["incomplete_reasons"],
        json!(["output_byte_limit_reached"])
    );
    let capped_lines = capped["lines"].as_array().unwrap();
    assert!(!capped_lines.is_empty() && capped_lines.len() < 100);
    for (index, line) in capped_lines.iter().enumerate() {
        assert_eq!(line["line_number"], (index + 1) as u64);
    }

    for wrong_pin in [
        fx.gen_a.as_str(),
        "wrong",
        &format!(" {}", fx.gen_b),
        &format!("{} ", fx.gen_b),
        &format!("{}\n", fx.gen_b),
        "CURRENT",
    ] {
        let error = call_error(
            &mut client,
            &proxy,
            port,
            wrong_pin,
            &workspace_one,
            1,
            1,
            409,
            "snapshot_mismatch",
        );
        assert_eq!(error["code"], "snapshot_mismatch");
    }

    for (path, start_line, end_line, expected_status, expected_code) in [
        (workspace_one.clone(), 1, 200, 400, "bad_request"),
        (crlf_workspace.clone(), 1, 4, 400, "bad_request"),
        (
            format!("{MOUNT_ONE}/src/absent.c"),
            1,
            1,
            404,
            "mount_file_uncaptured",
        ),
        (LOOSE_PATH.to_string(), 1, 1, 404, "not_found"),
        (
            VENDOR_PATH.to_string(),
            1,
            1,
            409,
            "mount_file_provenance_unavailable",
        ),
        (
            format!("{MOUNT_UNMAPPED}/{SAME_PATH}"),
            1,
            1,
            409,
            "mount_file_authorization_unavailable",
        ),
        (
            format!("{MOUNT_MISSING}/{SAME_PATH}"),
            1,
            1,
            409,
            "history_object_missing",
        ),
    ] {
        call_error(
            &mut client,
            &proxy,
            port,
            &fx.gen_b,
            &path,
            start_line,
            end_line,
            expected_status,
            expected_code,
        );
    }

    // Local malformed calls send zero backend requests even on a real server.
    for bad in [
        json!({}),
        json!({"snapshot_id": "", "path": workspace_one, "start_line": 1, "end_line": 1}),
        json!({"snapshot_id": "gen-b", "path": workspace_one, "start_line": 0, "end_line": 1}),
        json!({"snapshot_id": "gen-b", "path": workspace_one, "start_line": 2, "end_line": 1}),
        json!({"snapshot_id": "gen-b", "path": workspace_one, "start_line": 1, "end_line": 201}),
        json!({"snapshot_id": "gen-b", "path": workspace_one, "start_line": 1, "end_line": 1, "root": "/x"}),
    ] {
        let result = client.call_tool("openxref_mount_file_blame", bad.clone());
        assert_eq!(result["result"]["isError"], true, "{bad}: {result}");
        assert_eq!(
            result["result"]["structuredContent"]["code"], "bad_request",
            "{bad}: {result}"
        );
        assert_text_matches_structured(&result["result"]);
    }
    assert!(
        proxy.take_requests().is_empty(),
        "local malformed calls must send zero GET requests"
    );

    let (_, stderr) = client.finish();
    assert!(
        !stderr.to_ascii_lowercase().contains("panic"),
        "xref mcp stderr contained panic: {stderr}"
    );

    // Default serve without --mount-blame-root keeps the route unregistered:
    // one forwarded GET returns a typed error, never a successful empty result.
    let disabled_port = free_port();
    let disabled_args = vec![
        "serve".to_string(),
        "-i".to_string(),
        fx.index.to_string_lossy().into_owned(),
        "--snapshot".to_string(),
        fx.gen_b.clone(),
    ];
    let (_disabled_server, _) = start_server(binary, &disabled_args, disabled_port, None);
    let disabled_path = mount_blame_mcp_path(&fx.gen_b, &workspace_one, 1, 1);
    let (disabled_status, _, _) = get_json(disabled_port, &disabled_path);
    assert_eq!(disabled_status, 404);
    let disabled_proxy = RecordingProxy::start(disabled_port);
    let mut disabled_client = McpClient::start(binary, &disabled_proxy.url());
    disabled_client.init();
    let disabled_result = disabled_client.call_tool(
        "openxref_mount_file_blame",
        json!({
            "snapshot_id": fx.gen_b,
            "path": workspace_one,
            "start_line": 1,
            "end_line": 1,
        }),
    );
    assert_eq!(
        disabled_result["result"]["isError"], true,
        "{disabled_result}"
    );
    assert!(disabled_result["result"]["structuredContent"]
        .get("lines")
        .is_none());
    assert_eq!(
        disabled_proxy.take_requests(),
        vec![format!("GET {disabled_path} HTTP/1.1")]
    );
    let rendered = disabled_result.to_string();
    for needle in &forbidden {
        let needle = needle.to_string_lossy();
        assert!(
            !rendered.contains(needle.as_ref()),
            "disabled error leaked {needle}: {rendered}"
        );
    }
    let _ = disabled_client.finish();

    // Explicit independent roots: --mount-history-root for mount-two must not
    // authorize mount-blame on mount-two; mount-one blame root still works.
    let shared_port = free_port();
    let shared_args = vec![
        "serve".to_string(),
        "-i".to_string(),
        fx.index.to_string_lossy().into_owned(),
        "--snapshot".to_string(),
        fx.gen_b.clone(),
        "--mount-history-root".to_string(),
        format!("{MOUNT_TWO}={mount_two_arg}"),
        "--mount-blame-root".to_string(),
        format!("{MOUNT_ONE}={mount_one_arg}"),
    ];
    let (_shared_server, _) = start_server(binary, &shared_args, shared_port, None);
    let shared_proxy = RecordingProxy::start(shared_port);
    let mut shared_client = McpClient::start(binary, &shared_proxy.url());
    shared_client.init();
    let borrowed_error = call_error(
        &mut shared_client,
        &shared_proxy,
        shared_port,
        &fx.gen_b,
        &workspace_two,
        1,
        1,
        409,
        "mount_file_authorization_unavailable",
    );
    assert_eq!(
        borrowed_error["code"],
        "mount_file_authorization_unavailable"
    );
    let own_result = shared_client.call_tool(
        "openxref_mount_file_blame",
        json!({
            "snapshot_id": fx.gen_b,
            "path": workspace_one,
            "start_line": 1,
            "end_line": 1,
        }),
    );
    let own = assert_success(&own_result);
    assert_eq!(own["mount"], MOUNT_ONE);
    assert_eq!(
        shared_proxy.take_requests(),
        vec![format!(
            "GET {} HTTP/1.1",
            mount_blame_mcp_path(&fx.gen_b, &workspace_one, 1, 1)
        )]
    );
    let _ = shared_client.finish();

    assert_eq!(tree_fingerprint(&fx.workspace), baseline_workspace);
    assert_eq!(tree_fingerprint(&fx.index), baseline_index);
}

#[test]
fn mcp_mount_file_blame_shared_validator_parity_fixture() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../tools/fixtures/mount-file-blame-validator-parity.json"
    ))
    .unwrap();
    assert_eq!(
        fixture["schema"],
        "openxref-mount-file-blame-validator-parity-v1"
    );
    let cases = fixture["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 40);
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
        let result = client.call_tool("openxref_mount_file_blame", args);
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
    assert_eq!((accepted, rejected), (8, 32));
}
