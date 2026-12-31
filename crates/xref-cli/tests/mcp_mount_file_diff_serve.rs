#![allow(dead_code)]
//! Real `xref serve --mount-diff-*` + raw MCP stdio and mock-backend tests for
//! `openxref_mount_file_diff` (#298), a thin read-only adapter over
//! `GET /api/v1/file/mount-diff` (#292/#290/#294).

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
    pinned_mount_file_diff_for_snapshots, AuthorizedMountRoot, FileDiffLineKind, FileDiffOptions,
    MountFileDiff,
};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::Searcher;

const MOUNT_DIFF_ROUTE: &str = "/api/v1/file/mount-diff";

const MOUNT_ONE: &str = "mount-one";
const MOUNT_TWO: &str = "mount-two";
const SAME_PATH: &str = "src/same.c";
const SPECIAL_PATH: &str = "src/中文 空格+a+%2B.c";
const CRLF_PATH: &str = "src/crlf 行.c";
const NO_NEWLINE_PATH: &str = "src/no_newline.c";
const UNCHANGED_PATH: &str = "src/unchanged.txt";
const MODE_ONLY_PATH: &str = "src/mode_only.c";
const MISSING_BLOB_PATH: &str = "src/missing_blob.c";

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

fn mount_diff_uri(old_pin: &str, new_pin: &str, path: &str, extra: &str) -> String {
    format!(
        "/api/v1/file/mount-diff?old_snapshot_id={}&new_snapshot_id={}&path={}{extra}",
        query_encode(old_pin),
        query_encode(new_pin),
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

fn wait_cli_failure(binary: &str, args: &[String], expected: &[&str]) -> String {
    let mut child = Command::new(binary)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn xref serve failure case");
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

fn active_reader_lease_files(index: &Path) -> (usize, usize) {
    fn walk(dir: &Path, active: &mut usize, stale: &mut usize) {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => panic!("read_dir {}: {error}", dir.display()),
        };
        for entry in entries {
            let entry = entry.unwrap();
            let path = entry.path();
            let file_type = entry.file_type().unwrap();
            if file_type.is_dir() {
                walk(&path, active, stale);
                continue;
            }
            if path.extension().and_then(|ext| ext.to_str()) != Some("lease") {
                continue;
            }
            let file = fs::File::open(&path).unwrap();
            match file.try_lock_shared() {
                Ok(()) => {
                    let _ = file.unlock();
                    *stale += 1;
                }
                Err(std::fs::TryLockError::WouldBlock) => *active += 1,
                Err(std::fs::TryLockError::Error(error)) => {
                    panic!("probe reader lease {}: {error}", path.display())
                }
            }
        }
    }
    let mut active = 0;
    let mut stale = 0;
    walk(&index.join(".reader-leases"), &mut active, &mut stale);
    (active, stale)
}

fn oracle_git_diff(repo: &Path, old_commit: &str, new_commit: &str, path: &str) -> Vec<u8> {
    git_output(
        repo,
        &[
            "-c",
            "core.quotepath=false",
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
        ],
    )
}

fn library_json(
    searcher_a: &Searcher,
    old_pin: &str,
    searcher_b: &Searcher,
    new_pin: &str,
    workspace_path: &str,
    auth: &[AuthorizedMountRoot],
    options: FileDiffOptions,
) -> Value {
    let result: MountFileDiff = pinned_mount_file_diff_for_snapshots(
        searcher_a,
        old_pin,
        searcher_b,
        new_pin,
        workspace_path,
        auth,
        options,
    )
    .unwrap();
    let diff = result.diff;
    json!({
        "old_snapshot_id": result.old_snapshot.snapshot_id,
        "new_snapshot_id": result.new_snapshot.snapshot_id,
        "mount": result.mount,
        "project_name": result.project_name,
        "old_recorded_commit": result.old_recorded_commit,
        "new_recorded_commit": result.new_recorded_commit,
        "workspace_path": result.workspace_path,
        "repo_relative_path": result.repo_relative_path,
        "path": diff.path,
        "old_commit": diff.old_commit,
        "new_commit": diff.new_commit,
        "old_blob": diff.old_blob,
        "new_blob": diff.new_blob,
        "same_blob": diff.same_blob,
        "context_lines": diff.context_lines,
        "max_output_bytes": diff.max_output_bytes,
        "max_lines": diff.max_lines,
        "timeout_ms": diff.timeout_ms,
        "hunks": diff.hunks.iter().map(|hunk| json!({
            "old_start": hunk.old_start,
            "old_lines": hunk.old_lines,
            "new_start": hunk.new_start,
            "new_lines": hunk.new_lines,
            "header": hunk.header,
            "lines": hunk.lines.iter().map(|line| json!({
                "kind": match line.kind {
                    FileDiffLineKind::Context => "context",
                    FileDiffLineKind::Deletion => "deletion",
                    FileDiffLineKind::Addition => "addition",
                    FileDiffLineKind::NoNewline => "no_newline",
                },
                "old_line": line.old_line,
                "new_line": line.new_line,
                "text": line.text,
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "output_bytes": diff.output_bytes,
        "line_count": diff.line_count,
        "complete": diff.complete,
        "truncated": diff.truncated,
        "shallow": diff.shallow,
        "diff_note": diff.diff_note,
        "incomplete_reasons": diff.incomplete_reasons.iter().map(|r| r.as_str()).collect::<Vec<_>>(),
    })
}

const RESPONSE_KEYS: [&str; 26] = [
    "old_snapshot_id",
    "new_snapshot_id",
    "mount",
    "project_name",
    "old_recorded_commit",
    "new_recorded_commit",
    "workspace_path",
    "repo_relative_path",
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

fn assert_closed_response(body: &Value) {
    let keys: Vec<&str> = body
        .as_object()
        .expect("response object")
        .keys()
        .map(String::as_str)
        .collect();
    let mut expected = RESPONSE_KEYS.to_vec();
    let mut keys = keys;
    keys.sort_unstable();
    expected.sort_unstable();
    assert_eq!(keys, expected, "unexpected 26-field response: {body}");
    for forbidden in [
        "root",
        "source_root",
        "authorized_mount_roots",
        "workspace_repositories",
        "authorization",
        "fatal:",
        "not a git repository",
    ] {
        assert!(
            body.get(forbidden).is_none(),
            "leaked field {forbidden}: {body}"
        );
    }
}

fn assert_error(
    status: u16,
    body: &Value,
    expected_status: u16,
    expected_code: &str,
    forbidden: &[String],
) {
    assert_eq!(status, expected_status, "{body}");
    assert_eq!(body["code"], expected_code, "{body}");
    assert_eq!(body["retryable"], false, "{body}");
    assert_eq!(body.as_object().unwrap().len(), 3, "{body}");
    let text = body.to_string();
    for needle in forbidden {
        assert!(!text.contains(needle), "error leaked {needle:?}: {text}");
    }
}

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    index: PathBuf,
    mount_one: PathBuf,
    mount_two: PathBuf,
    alternate: PathBuf,
    gen_a: String,
    gen_b: String,
    one_a: String,
    one_b: String,
    two_a: String,
    two_b: String,
    current_before: Vec<u8>,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("workspace");
    let index = tmp.path().join("index");
    fs::create_dir_all(&root).unwrap();
    write(
        &root,
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="mount-one" revision="declared/one"/>
             <project name="shared/project" path="mount-two" revision="declared/two"/>
             <project name="vendor/project" path="vendor/non-git"/>
           </manifest>"#,
    );
    let mount_one = root.join(MOUNT_ONE);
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
        b"int crlf_one(void) { return 1; }\r\nint crlf_two(void) { return 2; }\r\nint crlf_three(void) { return 3; }\r\n",
    );
    write(&mount_one, NO_NEWLINE_PATH, "line one\nline two");
    write(&mount_one, UNCHANGED_PATH, "same\n");
    write(
        &mount_one,
        MODE_ONLY_PATH,
        "int mode_only(void) { return 1; }\n",
    );
    write(
        &mount_one,
        MISSING_BLOB_PATH,
        "int missing_blob(void) { return 1; }\n",
    );
    let one_a = commit_all(&mount_one, "mount-one A");

    let mount_two = root.join(MOUNT_TWO);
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
        b"int crlf_one(void) { return 9; }\r\nint crlf_two(void) { return 8; }\r\nint crlf_three(void) { return 7; }\r\n",
    );
    write(&mount_two, NO_NEWLINE_PATH, "line one\nline two");
    write(&mount_two, UNCHANGED_PATH, "same\n");
    let two_a = commit_all(&mount_two, "mount-two A");
    write(
        &root,
        "vendor/non-git/src/vendor.c",
        "int vendor(void) { return 0; }\n",
    );
    write(&root, "loose.c", "int loose(void) { return 0; }\n");

    let (gen_a, manifest_a) = build_generation(&root, &index);
    assert_eq!(mount_commit(&manifest_a, MOUNT_ONE), one_a);
    assert_eq!(mount_commit(&manifest_a, MOUNT_TWO), two_a);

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
        b"int crlf_one(void) { return 1; }\r\nint crlf_two(void) { return 22; }\r\nint crlf_three(void) { return 3; }\r\n",
    );
    write(&mount_one, NO_NEWLINE_PATH, "line one\nline two changed");
    write(
        &mount_one,
        MISSING_BLOB_PATH,
        "int missing_blob(void) { return 2; }\n",
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode_path = mount_one.join(MODE_ONLY_PATH);
        let mut permissions = fs::metadata(&mode_path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&mode_path, permissions).unwrap();
    }
    git(&mount_one, &["add", "-A"]);
    git(&mount_one, &["update-index", "--chmod=+x", MODE_ONLY_PATH]);
    git(&mount_one, &["commit", "-q", "-m", "mount-one B"]);
    let one_b = git(&mount_one, &["rev-parse", "HEAD"]);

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
        b"int crlf_one(void) { return 9; }\r\nint crlf_two(void) { return 88; }\r\nint crlf_three(void) { return 7; }\r\n",
    );
    write(
        &mount_two,
        NO_NEWLINE_PATH,
        "line one\nline two changed two",
    );
    let two_b = commit_all(&mount_two, "mount-two B");

    let (gen_b, manifest_b) = build_generation(&root, &index);
    assert_ne!(gen_a, gen_b);
    assert_eq!(mount_commit(&manifest_b, MOUNT_ONE), one_b);
    assert_eq!(mount_commit(&manifest_b, MOUNT_TWO), two_b);

    // Clone the same-OID alternate root BEFORE removing any loose object.
    let alternate = tmp.path().join("alternate same oid");
    let one_arg = mount_one.to_string_lossy().into_owned();
    let alt_arg = alternate.to_string_lossy().into_owned();
    git(tmp.path(), &["clone", "-q", &one_arg, &alt_arg]);
    assert_eq!(git(&alternate, &["rev-parse", "HEAD"]), one_b);

    // Remove the new-side loose blob for MISSING_BLOB_PATH after generation
    // B was captured, proving pinned missing-object typed failure.
    let missing_blob = git(
        &mount_one,
        &["rev-parse", &format!("{one_b}:{MISSING_BLOB_PATH}")],
    );
    let object_rel = format!("objects/{}/{}", &missing_blob[..2], &missing_blob[2..]);
    let object_path = mount_one.join(".git").join(object_rel);
    assert!(
        object_path.exists(),
        "expected loose blob at {object_path:?}"
    );
    fs::remove_file(&object_path).unwrap();

    // Dirty live C content and untracked files never enter fixed A/B or
    // served responses.
    write(&mount_one, SAME_PATH, "dirty live mount-one C\n");
    write(&mount_two, SAME_PATH, "dirty live mount-two C\n");
    write(&mount_one, "untracked-live-one.c", "untracked\n");
    write(&mount_two, "untracked-live-two.c", "untracked\n");
    let current_before = fs::read(index.join("CURRENT")).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&current_before).trim(),
        gen_b.as_str()
    );

    Fixture {
        _tmp: tmp,
        root,
        index,
        mount_one,
        mount_two,
        alternate,
        gen_a,
        gen_b,
        one_a,
        one_b,
        two_a,
        two_b,
        current_before,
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

fn mount_diff_mcp_path(
    old_snapshot_id: &str,
    new_snapshot_id: &str,
    path: &str,
    max_output_bytes: Option<u64>,
    max_lines: Option<u64>,
    timeout_ms: Option<u64>,
) -> String {
    let mut pairs = vec![
        ("old_snapshot_id", old_snapshot_id.to_string()),
        ("new_snapshot_id", new_snapshot_id.to_string()),
        ("path", path.to_string()),
    ];
    for (key, value) in [
        ("max_output_bytes", max_output_bytes),
        ("max_lines", max_lines),
        ("timeout_ms", timeout_ms),
    ] {
        if let Some(value) = value {
            pairs.push((key, value.to_string()));
        }
    }
    format!(
        "{MOUNT_DIFF_ROUTE}?{}",
        pairs
            .iter()
            .map(|(key, value)| format!("{key}={}", mcp_percent_encode(value)))
            .collect::<Vec<_>>()
            .join("&")
    )
}

#[allow(clippy::too_many_arguments)]
fn mount_diff_mcp_args(
    old_snapshot_id: &str,
    new_snapshot_id: &str,
    path: &str,
    max_output_bytes: Option<u64>,
    max_lines: Option<u64>,
    timeout_ms: Option<u64>,
) -> Value {
    let mut args = json!({
        "old_snapshot_id": old_snapshot_id,
        "new_snapshot_id": new_snapshot_id,
        "path": path,
    });
    if let Some(value) = max_output_bytes {
        args["max_output_bytes"] = json!(value);
    }
    if let Some(value) = max_lines {
        args["max_lines"] = json!(value);
    }
    if let Some(value) = timeout_ms {
        args["timeout_ms"] = json!(value);
    }
    args
}

fn mcp_mount_diff_valid_sample(workspace_path: &str, repo_relative_path: &str) -> Value {
    json!({
        "old_snapshot_id": "gen-a",
        "new_snapshot_id": "gen-b",
        "mount": "mount-one",
        "project_name": "shared/project",
        "old_recorded_commit": "1".repeat(40),
        "new_recorded_commit": "2".repeat(40),
        "workspace_path": workspace_path,
        "repo_relative_path": repo_relative_path,
        "path": repo_relative_path,
        "old_commit": "1".repeat(40),
        "new_commit": "2".repeat(40),
        "old_blob": "a".repeat(40),
        "new_blob": "b".repeat(40),
        "same_blob": false,
        "context_lines": 3,
        "max_output_bytes": 262144,
        "max_lines": 2000,
        "timeout_ms": 5000,
        "hunks": [{
            "old_start": 1,
            "old_lines": 1,
            "new_start": 1,
            "new_lines": 1,
            "header": "@@ -1,1 +1,1 @@",
            "lines": [
                {"kind": "deletion", "old_line": 1, "new_line": null, "text": "old"},
                {"kind": "addition", "old_line": null, "new_line": 1, "text": "new"}
            ]
        }],
        "output_bytes": 200,
        "line_count": 2,
        "complete": true,
        "truncated": false,
        "shallow": false,
        "diff_note": "bounded same-repository same-path text diff for two clean pinned commits; fixed 3-line context, myers algorithm, external diff and textconv disabled; only same-mode regular UTF-8 non-NUL blobs; no renames/moves/copies/additions/deletions/mode changes; same blob yields no hunks; shallow is explicit incomplete",
        "incomplete_reasons": [],
    })
}

#[test]
fn mcp_mount_file_diff_local_validation_raw_encoding_and_typed_errors() {
    let binary = env!("CARGO_BIN_EXE_xref");
    let special_workspace = "mount-one/src/中文 空格+a+%2B.c";
    let special_repo = "src/中文 空格+a+%2B.c";
    let response = mcp_mount_diff_valid_sample(special_workspace, special_repo);
    let respond = response.clone();
    let mock = MockBackend::start(move |_request| mock_json(200, "OK", &respond));
    let mut client = McpClient::start(binary, &mock.url());
    client.init();
    mock.clear_requests();

    let valid_args = json!({
        "old_snapshot_id": "gen-a",
        "new_snapshot_id": "gen-b",
        "path": special_workspace,
    });
    let long_path = format!("mount-one/{}", "a".repeat(4090));
    let mut invalid_cases = vec![
        json!({}),
        json!({"new_snapshot_id": "gen-b", "path": special_workspace}),
        json!({"old_snapshot_id": "gen-a", "path": special_workspace}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b"}),
        json!({"old_snapshot_id": null, "new_snapshot_id": "gen-b", "path": special_workspace}),
        json!({"old_snapshot_id": 1, "new_snapshot_id": "gen-b", "path": special_workspace}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": null, "path": special_workspace}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": true, "path": special_workspace}),
        json!({"old_snapshot_id": "", "new_snapshot_id": "gen-b", "path": special_workspace}),
        json!({"old_snapshot_id": "   ", "new_snapshot_id": "gen-b", "path": special_workspace}),
        json!({"old_snapshot_id": " \t\n ", "new_snapshot_id": "gen-b", "path": special_workspace}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "", "path": special_workspace}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "   ", "path": special_workspace}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": null}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": 7}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": ""}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "extra": 1}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "root": "x"}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "mount": "mount-one"}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "commit": "1"}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "context_lines": 3}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "limit": 1}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "cursor": "x"}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "max_output_bytes": null}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "max_output_bytes": 1.0}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "max_output_bytes": "1"}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "max_output_bytes": true}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "max_output_bytes": []}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "max_output_bytes": {}}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "max_output_bytes": 0}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "max_output_bytes": -1}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "max_output_bytes": 1048577}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "max_lines": null}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "max_lines": 0}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "max_lines": -1}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "max_lines": 10001}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "timeout_ms": null}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "timeout_ms": 0}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "timeout_ms": -1}),
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": "mount-one/src/a.c", "timeout_ms": 30001}),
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
        invalid_cases.push(
            json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": invalid_path}),
        );
    }
    invalid_cases
        .push(json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": long_path}));
    for bad in invalid_cases {
        let result = client.call_tool("openxref_mount_file_diff", bad.clone());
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
        r#"{"old_snapshot_id":"gen-a","new_snapshot_id":"gen-b","path":"mount-one/src/a.c","max_output_bytes":18446744073709551616}"#,
        r#"{"old_snapshot_id":"gen-a","new_snapshot_id":"gen-b","path":"mount-one/src/a.c","max_lines":18446744073709551616}"#,
        r#"{"old_snapshot_id":"gen-a","new_snapshot_id":"gen-b","path":"mount-one/src/a.c","timeout_ms":18446744073709551616}"#,
    ] {
        let result = client.request_raw_call_arguments("openxref_mount_file_diff", raw);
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

    let result = client.call_tool("openxref_mount_file_diff", valid_args);
    assert_eq!(assert_success(&result), &response);
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].target,
        mount_diff_mcp_path("gen-a", "gen-b", special_workspace, None, None, None)
    );
    assert!(requests[0].target.contains("%252B"));
    assert!(requests[0].target.contains("%2B"));
    assert!(requests[0].target.contains("%2F"));

    for (status, code, retryable, reason) in [
        (400, "bad_request", false, "Bad Request"),
        (404, "not_found", false, "Not Found"),
        (404, "mount_file_uncaptured", false, "Not Found"),
        (409, "snapshot_mismatch", false, "Conflict"),
        (409, "file_diff_unsupported_change", false, "Conflict"),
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
            "openxref_mount_file_diff",
            json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": special_workspace}),
        );
        assert_eq!(result["result"]["isError"], true, "{result}");
        assert_eq!(result["result"]["structuredContent"], body, "{result}");
        assert_eq!(result["result"]["_meta"]["http_status"], status, "{result}");
        assert_text_matches_structured(&result["result"]);
        assert_eq!(case_mock.requests().len(), 1);
        let _ = case_client.finish();
    }

    let wrong_pin = mcp_mount_diff_valid_sample(special_workspace, special_repo);
    let mut wrong_pin = wrong_pin;
    wrong_pin["old_snapshot_id"] = json!("other-a");
    let wrong_pin_for_mock = wrong_pin.clone();
    let wrong_mock = MockBackend::start(move |_request| mock_json(200, "OK", &wrong_pin_for_mock));
    let mut wrong_client = McpClient::start(binary, &wrong_mock.url());
    wrong_client.init();
    let result = wrong_client.call_tool(
        "openxref_mount_file_diff",
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": special_workspace}),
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
            "openxref_mount_file_diff",
            json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": special_workspace}),
        );
        assert_eq!(
            result["result"]["structuredContent"]["code"], "internal",
            "{result}"
        );
        assert_text_matches_structured(&result["result"]);
        assert_eq!(case_mock.requests().len(), 1);
        let _ = case_client.finish();
    }

    let mut redaction_bad = response.clone();
    redaction_bad["line_count"] = json!(999);
    let redaction_for_mock = redaction_bad.clone();
    let redaction_mock =
        MockBackend::start(move |_request| mock_json(200, "OK", &redaction_for_mock));
    let mut redaction_client = McpClient::start(binary, &redaction_mock.url());
    redaction_client.init();
    let result = redaction_client.call_tool(
        "openxref_mount_file_diff",
        json!({"old_snapshot_id": "gen-a", "new_snapshot_id": "gen-b", "path": special_workspace}),
    );
    assert_eq!(
        result["result"]["structuredContent"]["code"], "internal",
        "{result}"
    );
    let rendered = result.to_string();
    assert!(!rendered.contains(special_workspace));
    assert!(!rendered.contains("shared/project"));
    assert_text_matches_structured(&result["result"]);
    let _ = redaction_client.finish();
    let _ = client.finish();
}

#[test]
fn mcp_mount_file_diff_real_multi_mount_http_parity_options_and_errors() {
    let _guard = SERVER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let mount_one_arg = fx.mount_one.to_string_lossy().into_owned();
    let mount_two_arg = fx.mount_two.to_string_lossy().into_owned();
    let args = vec![
        "serve".to_string(),
        "-i".to_string(),
        fx.index.to_string_lossy().into_owned(),
        "--snapshot".to_string(),
        fx.gen_b.clone(),
        "--mount-diff-old-snapshot".to_string(),
        fx.gen_a.clone(),
        "--mount-diff-root".to_string(),
        format!("{MOUNT_ONE}={mount_one_arg}"),
        "--mount-diff-root".to_string(),
        format!("{MOUNT_TWO}={mount_two_arg}"),
    ];
    let port = free_port();
    let (_server, _) = start_server(binary, &args, port, None);
    let proxy = RecordingProxy::start(port);
    let mut client = McpClient::start(binary, &proxy.url());
    let init = client.init();
    let instructions = init["result"]["instructions"].as_str().unwrap();
    for needle in [
        "openxref_mount_file_diff",
        "GET /api/v1/file/mount-diff",
        "closed 26-field",
        "same_blob",
        "no capability preflight",
        "no extra wrapper",
    ] {
        assert!(
            instructions.contains(needle),
            "missing {needle}: {instructions}"
        );
    }
    let tools = client.request("tools/list", json!({}))["result"]["tools"].clone();
    let tool_list = tools.as_array().unwrap();
    assert_eq!(tool_list.len(), 25);
    let tool = tool_list
        .iter()
        .find(|tool| tool["name"] == "openxref_mount_file_diff")
        .expect("openxref_mount_file_diff schema");
    let schema = &tool["inputSchema"];
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(
        schema["required"],
        json!(["old_snapshot_id", "new_snapshot_id", "path"])
    );
    assert_eq!(schema["properties"]["old_snapshot_id"]["minLength"], 1);
    assert_eq!(schema["properties"]["new_snapshot_id"]["minLength"], 1);
    assert_eq!(schema["properties"]["path"]["minLength"], 1);
    assert_eq!(schema["properties"]["path"]["maxLength"], 4096);
    assert_eq!(schema["properties"]["max_output_bytes"]["minimum"], 1);
    assert_eq!(schema["properties"]["max_output_bytes"]["maximum"], 1048576);
    assert_eq!(schema["properties"]["max_output_bytes"]["default"], 262144);
    assert_eq!(schema["properties"]["max_lines"]["minimum"], 1);
    assert_eq!(schema["properties"]["max_lines"]["maximum"], 10000);
    assert_eq!(schema["properties"]["max_lines"]["default"], 2000);
    assert_eq!(schema["properties"]["timeout_ms"]["minimum"], 1);
    assert_eq!(schema["properties"]["timeout_ms"]["maximum"], 30000);
    assert_eq!(schema["properties"]["timeout_ms"]["default"], 5000);
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    assert_eq!(tool["annotations"]["destructiveHint"], false);
    assert_eq!(tool["annotations"]["idempotentHint"], true);
    assert_eq!(tool["annotations"]["openWorldHint"], false);

    let forbidden = vec![
        fx.root.to_string_lossy().into_owned(),
        fx.index.to_string_lossy().into_owned(),
        fx.mount_one.to_string_lossy().into_owned(),
        fx.mount_two.to_string_lossy().into_owned(),
        fx.alternate.to_string_lossy().into_owned(),
    ];
    let auth = vec![
        AuthorizedMountRoot {
            mount: MOUNT_ONE.to_string(),
            repo_root: fx.mount_one.clone(),
        },
        AuthorizedMountRoot {
            mount: MOUNT_TWO.to_string(),
            repo_root: fx.mount_two.clone(),
        },
    ];
    let searcher_a = Searcher::open_generation(&fx.root, &fx.index, &fx.gen_a).unwrap();
    let searcher_b = Searcher::open_generation(&fx.root, &fx.index, &fx.gen_b).unwrap();

    let call_positive = |client: &mut McpClient,
                         proxy: &RecordingProxy,
                         port: u16,
                         old_snapshot_id: &str,
                         new_snapshot_id: &str,
                         path: &str,
                         max_output_bytes: Option<u64>,
                         max_lines: Option<u64>,
                         timeout_ms: Option<u64>|
     -> Value {
        let args = mount_diff_mcp_args(
            old_snapshot_id,
            new_snapshot_id,
            path,
            max_output_bytes,
            max_lines,
            timeout_ms,
        );
        let expected_path = mount_diff_mcp_path(
            old_snapshot_id,
            new_snapshot_id,
            path,
            max_output_bytes,
            max_lines,
            timeout_ms,
        );
        let result = client.call_tool("openxref_mount_file_diff", args);
        let structured = assert_success(&result);
        assert_eq!(
            proxy.take_requests(),
            vec![format!("GET {expected_path} HTTP/1.1")]
        );
        let (status, _, direct) = get_json(port, &expected_path);
        assert_eq!(status, 200, "{direct}");
        assert_eq!(structured, &direct);
        let rendered = structured.to_string();
        for needle in &forbidden {
            assert!(
                !rendered.contains(needle),
                "success leaked {needle}: {rendered}"
            );
        }
        structured.clone()
    };
    let call_error = |client: &mut McpClient,
                      proxy: &RecordingProxy,
                      port: u16,
                      old_snapshot_id: &str,
                      new_snapshot_id: &str,
                      path: &str,
                      expected_status: u16,
                      expected_code: &str|
     -> Value {
        let args = mount_diff_mcp_args(old_snapshot_id, new_snapshot_id, path, None, None, None);
        let expected_path =
            mount_diff_mcp_path(old_snapshot_id, new_snapshot_id, path, None, None, None);
        let result = client.call_tool("openxref_mount_file_diff", args);
        assert_eq!(result["result"]["isError"], true, "{result}");
        let payload = &result["result"]["structuredContent"];
        assert_eq!(payload["code"], expected_code, "{result}");
        assert_eq!(payload["retryable"], false, "{result}");
        assert_eq!(
            result["result"]["_meta"]["http_status"], expected_status,
            "{result}"
        );
        assert_text_matches_structured(&result["result"]);
        assert_eq!(
            proxy.take_requests(),
            vec![format!("GET {expected_path} HTTP/1.1")]
        );
        let (status, _, direct) = get_json(port, &expected_path);
        assert_eq!(status, expected_status, "{direct}");
        assert_eq!(payload, &direct);
        let rendered = result.to_string();
        for needle in &forbidden {
            assert!(
                !rendered.contains(needle),
                "error leaked {needle}: {rendered}"
            );
        }
        payload.clone()
    };

    let workspace_one = format!("{MOUNT_ONE}/{SAME_PATH}");
    let workspace_two = format!("{MOUNT_TWO}/{SAME_PATH}");
    let one_default = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_a,
        &fx.gen_b,
        &workspace_one,
        None,
        None,
        None,
    );
    assert_closed_response(&one_default);
    assert_eq!(one_default["mount"], MOUNT_ONE);
    assert_eq!(one_default["project_name"], "shared/project");
    assert_eq!(one_default["workspace_path"], workspace_one);
    assert_eq!(one_default["repo_relative_path"], SAME_PATH);
    assert_eq!(one_default["path"], SAME_PATH);
    assert_eq!(one_default["context_lines"], 3);
    assert_eq!(one_default["max_output_bytes"], 262144);
    assert_eq!(one_default["max_lines"], 2000);
    assert_eq!(one_default["timeout_ms"], 5000);
    assert_eq!(one_default["same_blob"], false);
    assert_eq!(one_default["complete"], true);
    assert_eq!(one_default["truncated"], false);
    assert_eq!(one_default["shallow"], false);
    assert!(!one_default.to_string().contains("dirty live"));
    assert_eq!(
        one_default["output_bytes"],
        oracle_git_diff(&fx.mount_one, &fx.one_a, &fx.one_b, SAME_PATH).len() as u64
    );
    assert_eq!(
        one_default,
        library_json(
            &searcher_a,
            &fx.gen_a,
            &searcher_b,
            &fx.gen_b,
            &workspace_one,
            &auth,
            FileDiffOptions::default(),
        )
    );

    let two_default = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_a,
        &fx.gen_b,
        &workspace_two,
        None,
        None,
        None,
    );
    assert_closed_response(&two_default);
    assert_eq!(two_default["mount"], MOUNT_TWO);
    assert_eq!(two_default["workspace_path"], workspace_two);
    assert!(!two_default.to_string().contains("dirty live"));
    assert_eq!(
        two_default["output_bytes"],
        oracle_git_diff(&fx.mount_two, &fx.two_a, &fx.two_b, SAME_PATH).len() as u64
    );

    let special_workspace = format!("{MOUNT_ONE}/{SPECIAL_PATH}");
    let special_response = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_a,
        &fx.gen_b,
        &special_workspace,
        None,
        None,
        None,
    );
    assert_eq!(special_response["path"], SPECIAL_PATH);
    let special_path =
        mount_diff_mcp_path(&fx.gen_a, &fx.gen_b, &special_workspace, None, None, None);
    assert!(special_path.contains("%E4%B8%AD%E6%96%87"));
    assert!(special_path.contains("%2B"));
    assert!(special_path.contains("%252B"));
    assert!(special_path.contains("%20"));

    let crlf_workspace = format!("{MOUNT_ONE}/{CRLF_PATH}");
    let crlf_response = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_a,
        &fx.gen_b,
        &crlf_workspace,
        None,
        None,
        None,
    );
    assert_eq!(crlf_response["path"], CRLF_PATH);

    let no_newline_workspace = format!("{MOUNT_ONE}/{NO_NEWLINE_PATH}");
    let no_newline_response = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_a,
        &fx.gen_b,
        &no_newline_workspace,
        None,
        None,
        None,
    );
    assert_eq!(no_newline_response["path"], NO_NEWLINE_PATH);
    assert!(no_newline_response["hunks"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|hunk| hunk["lines"].as_array().unwrap())
        .any(|line| line["kind"] == "no_newline"));

    let unchanged_workspace = format!("{MOUNT_ONE}/{UNCHANGED_PATH}");
    let unchanged_response = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_a,
        &fx.gen_b,
        &unchanged_workspace,
        None,
        None,
        None,
    );
    assert_eq!(unchanged_response["same_blob"], true);
    assert_eq!(unchanged_response["hunks"], json!([]));
    assert_eq!(unchanged_response["line_count"], 0);
    assert_eq!(unchanged_response["output_bytes"], 0);
    assert_eq!(unchanged_response["complete"], true);
    assert_eq!(unchanged_response["truncated"], false);
    assert_eq!(unchanged_response["shallow"], false);

    let custom_max = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_a,
        &fx.gen_b,
        &workspace_one,
        Some(1048576),
        Some(10000),
        Some(30000),
    );
    assert_eq!(custom_max["max_output_bytes"], 1048576);
    assert_eq!(custom_max["max_lines"], 10000);
    assert_eq!(custom_max["timeout_ms"], 30000);
    assert_eq!(custom_max["complete"], true);

    let partial = call_positive(
        &mut client,
        &proxy,
        port,
        &fx.gen_a,
        &fx.gen_b,
        &workspace_one,
        None,
        Some(1),
        None,
    );
    assert_eq!(partial["max_lines"], 1);
    assert_eq!(partial["complete"], false);
    assert_eq!(partial["truncated"], true);
    assert!(partial["incomplete_reasons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|reason| reason == "line_limit_reached"));
    assert!(partial["hunks"].is_array());

    for (old_pin, new_pin) in [
        (fx.gen_b.as_str(), fx.gen_a.as_str()),
        ("wrong", fx.gen_b.as_str()),
        (fx.gen_a.as_str(), "wrong"),
        (format!(" {}", fx.gen_a).as_str(), fx.gen_b.as_str()),
        (format!("{} ", fx.gen_a).as_str(), fx.gen_b.as_str()),
        (fx.gen_a.as_str(), fx.gen_a.as_str()),
        (fx.gen_b.as_str(), fx.gen_b.as_str()),
    ] {
        let error = call_error(
            &mut client,
            &proxy,
            port,
            old_pin,
            new_pin,
            &workspace_one,
            409,
            "snapshot_mismatch",
        );
        assert_eq!(error["code"], "snapshot_mismatch");
    }

    for (path, expected_status, expected_code) in [
        (
            format!("{MOUNT_ONE}/{MODE_ONLY_PATH}"),
            409,
            "file_diff_unsupported_change",
        ),
        (
            format!("{MOUNT_ONE}/{MISSING_BLOB_PATH}"),
            409,
            "history_object_missing",
        ),
        (
            "vendor/non-git/src/vendor.c".to_string(),
            409,
            "mount_file_provenance_unavailable",
        ),
        (
            format!("{MOUNT_ONE}/src/absent.c"),
            404,
            "mount_file_uncaptured",
        ),
        ("loose.c".to_string(), 404, "not_found"),
    ] {
        call_error(
            &mut client,
            &proxy,
            port,
            &fx.gen_a,
            &fx.gen_b,
            &path,
            expected_status,
            expected_code,
        );
    }

    let _ = client.finish();

    let aa_port = free_port();
    let aa_args = vec![
        "serve".to_string(),
        "-i".to_string(),
        fx.index.to_string_lossy().into_owned(),
        "--snapshot".to_string(),
        fx.gen_a.clone(),
        "--mount-diff-old-snapshot".to_string(),
        fx.gen_a.clone(),
        "--mount-diff-root".to_string(),
        format!("{MOUNT_ONE}={mount_one_arg}"),
    ];
    let (_aa_server, _) = start_server(binary, &aa_args, aa_port, None);
    let aa_proxy = RecordingProxy::start(aa_port);
    let mut aa_client = McpClient::start(binary, &aa_proxy.url());
    aa_client.init();
    for _ in 0..2 {
        let aa_response = call_positive(
            &mut aa_client,
            &aa_proxy,
            aa_port,
            &fx.gen_a,
            &fx.gen_a,
            &workspace_one,
            None,
            None,
            None,
        );
        assert_eq!(aa_response["old_snapshot_id"], fx.gen_a.as_str());
        assert_eq!(aa_response["new_snapshot_id"], fx.gen_a.as_str());
        assert_eq!(aa_response["same_blob"], true);
        assert_eq!(aa_response["hunks"], json!([]));
        assert_eq!(aa_response["line_count"], 0);
        assert_eq!(aa_response["output_bytes"], 0);
        assert_eq!(aa_response["old_commit"], aa_response["new_commit"]);
        assert_eq!(aa_response["complete"], true);
    }
    let _ = aa_client.finish();

    // Default serve without --mount-diff-* flags must expose the route as
    // unregistered; the MCP adapter must return a typed error (never an empty
    // diff/hunks) after exactly one forwarded GET.
    let disabled_port = free_port();
    let disabled_args = vec![
        "serve".to_string(),
        "-i".to_string(),
        fx.index.to_string_lossy().into_owned(),
        "--snapshot".to_string(),
        fx.gen_b.clone(),
    ];
    let (_disabled_server, _) = start_server(binary, &disabled_args, disabled_port, None);
    let disabled_path = mount_diff_mcp_path(&fx.gen_a, &fx.gen_b, &workspace_one, None, None, None);
    let (disabled_status, _, _) = get_json(disabled_port, &disabled_path);
    assert_eq!(disabled_status, 404);
    let disabled_proxy = RecordingProxy::start(disabled_port);
    let mut disabled_client = McpClient::start(binary, &disabled_proxy.url());
    disabled_client.init();
    let disabled_result = disabled_client.call_tool(
        "openxref_mount_file_diff",
        mount_diff_mcp_args(&fx.gen_a, &fx.gen_b, &workspace_one, None, None, None),
    );
    assert_eq!(
        disabled_result["result"]["isError"], true,
        "{disabled_result}"
    );
    assert!(disabled_result["result"]["structuredContent"]
        .get("hunks")
        .is_none());
    assert_eq!(
        disabled_proxy.take_requests(),
        vec![format!("GET {disabled_path} HTTP/1.1")]
    );
    let rendered = disabled_result.to_string();
    for needle in &forbidden {
        assert!(
            !rendered.contains(needle),
            "disabled error leaked {needle}: {rendered}"
        );
    }
    let _ = disabled_client.finish();
}

#[test]
fn mcp_mount_file_diff_shared_validator_parity_fixture() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../tools/fixtures/mount-file-diff-validator-parity.json"
    ))
    .unwrap();
    assert_eq!(
        fixture["schema"],
        "openxref-mount-file-diff-validator-parity-v1"
    );
    let cases = fixture["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 32);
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
        let result = client.call_tool("openxref_mount_file_diff", args);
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
    assert_eq!((accepted, rejected), (8, 24));
}
