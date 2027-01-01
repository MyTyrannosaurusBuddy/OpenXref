//! #294 real `xref serve --mount-diff-*` CLI subprocess + loopback TCP tests.
//!
//! Covers explicit opt-in flag validation/refusal before index/Git, no-flag
//! default non-registration, capabilities pairing only public generation IDs,
//! real two same-name adjacent Git mounts A/B/C + Unicode/CRLF/no-final-LF,
//! mode-only/missing-blob/same-blob/partial, A=A reuse, wrong/swapped pins,
//! authorization preflight zero Git, reader/process lifecycle, and 26-field
//! HTTP parity with #292 library JSON and raw Git diff oracle.

use std::collections::BTreeMap;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use xref_index::history::{
    pinned_mount_file_diff_for_snapshots, AuthorizedMountRoot, FileDiffLineKind, FileDiffOptions,
    MountFileDiff,
};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::Searcher;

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

#[test]
fn cli_serve_mount_diff_real_tcp_oracle_a_a_and_fail_before_index() {
    let _guard = SERVER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let binary = env!("CARGO_BIN_EXE_xref");
    let fx = fixture();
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
    let forbidden = vec![
        fx.root.to_string_lossy().into_owned(),
        fx.index.to_string_lossy().into_owned(),
        fx.mount_one.to_string_lossy().into_owned(),
        fx.mount_two.to_string_lossy().into_owned(),
        fx.alternate.to_string_lossy().into_owned(),
    ];
    let index_fp_before = tree_fingerprint(&fx.index);
    let repo_fp_before = tree_fingerprint(&fx.root);

    // Startup refusals happen before index load/bind with flag-specific errors.
    let missing_index = fx._tmp.path().join("missing-index");
    let missing_arg = missing_index.to_string_lossy().into_owned();
    let mount_one_arg = fx.mount_one.to_string_lossy().into_owned();
    let mount_two_arg = fx.mount_two.to_string_lossy().into_owned();
    let base_fail = |extra: Vec<String>| {
        let mut args = vec![
            "serve".to_string(),
            "-i".to_string(),
            missing_arg.clone(),
            "--snapshot".to_string(),
            fx.gen_b.clone(),
            "--mount-diff-old-snapshot".to_string(),
            fx.gen_a.clone(),
        ];
        args.extend(extra);
        args
    };
    let stderr = wait_cli_failure(
        binary,
        &base_fail(vec![
            "--mount-diff-root".to_string(),
            format!("{MOUNT_ONE}=relative/path"),
            "--bind".to_string(),
            "127.0.0.1".to_string(),
        ]),
        &["--mount-diff-root", "absolute"],
    );
    assert!(
        !stderr.contains("is the index built") && !stderr.contains("mount-history"),
        "{stderr}"
    );
    let stderr = wait_cli_failure(
        binary,
        &base_fail(vec![
            "--mount-diff-root".to_string(),
            format!("{MOUNT_ONE}={mount_one_arg}"),
            "--mount-diff-root".to_string(),
            format!("{MOUNT_ONE}={mount_one_arg}"),
            "--bind".to_string(),
            "127.0.0.1".to_string(),
        ]),
        &["--mount-diff-root", "duplicate"],
    );
    assert!(!stderr.contains("mount-history"), "{stderr}");
    wait_cli_failure(
        binary,
        &base_fail(vec![
            "--mount-diff-root".to_string(),
            format!("mount/../one={mount_one_arg}"),
            "--bind".to_string(),
            "127.0.0.1".to_string(),
        ]),
        &["--mount-diff-root", "mount key"],
    );
    for bad_bind in ["0.0.0.0", "::", "203.0.113.10"] {
        let stderr = wait_cli_failure(
            binary,
            &base_fail(vec![
                "--mount-diff-root".to_string(),
                format!("{MOUNT_ONE}={mount_one_arg}"),
                "--bind".to_string(),
                bad_bind.to_string(),
            ]),
            &["--mount-diff-root", "loopback"],
        );
        assert!(!stderr.contains("is the index built"), "{stderr}");
    }
    // Missing partner flags (each checks before any index open).
    let mut no_snapshot = vec![
        "serve".to_string(),
        "-i".to_string(),
        missing_arg.clone(),
        "--mount-diff-old-snapshot".to_string(),
        fx.gen_a.clone(),
        "--mount-diff-root".to_string(),
        format!("{MOUNT_ONE}={mount_one_arg}"),
    ];
    let stderr = wait_cli_failure(binary, &no_snapshot, &["--snapshot", "CURRENT"]);
    assert!(!stderr.contains("is the index built"), "{stderr}");
    no_snapshot.clear();
    let mut no_old = vec![
        "serve".to_string(),
        "-i".to_string(),
        missing_arg.clone(),
        "--snapshot".to_string(),
        fx.gen_b.clone(),
        "--mount-diff-root".to_string(),
        format!("{MOUNT_ONE}={mount_one_arg}"),
    ];
    let stderr = wait_cli_failure(binary, &no_old, &["--mount-diff-old-snapshot"]);
    assert!(!stderr.contains("is the index built"), "{stderr}");
    no_old.clear();
    let no_roots = vec![
        "serve".to_string(),
        "-i".to_string(),
        missing_arg.clone(),
        "--snapshot".to_string(),
        fx.gen_b.clone(),
        "--mount-diff-old-snapshot".to_string(),
        fx.gen_a.clone(),
    ];
    let stderr = wait_cli_failure(binary, &no_roots, &["--mount-diff-root"]);
    assert!(!stderr.contains("is the index built"), "{stderr}");
    let index_arg = fx.index.to_string_lossy().into_owned();
    let unknown_old = vec![
        "serve".to_string(),
        "-i".to_string(),
        index_arg.clone(),
        "--snapshot".to_string(),
        fx.gen_b.clone(),
        "--mount-diff-old-snapshot".to_string(),
        "unknown-old-generation".to_string(),
        "--mount-diff-root".to_string(),
        format!("{MOUNT_ONE}={mount_one_arg}"),
        "--bind".to_string(),
        "127.0.0.1".to_string(),
    ];
    wait_cli_failure(binary, &unknown_old, &["unknown-old-generation"]);
    let unknown_new = vec![
        "serve".to_string(),
        "-i".to_string(),
        index_arg.clone(),
        "--snapshot".to_string(),
        "unknown-new-generation".to_string(),
        "--mount-diff-old-snapshot".to_string(),
        fx.gen_a.clone(),
        "--mount-diff-root".to_string(),
        format!("{MOUNT_ONE}={mount_one_arg}"),
        "--bind".to_string(),
        "127.0.0.1".to_string(),
    ];
    wait_cli_failure(binary, &unknown_new, &["unknown-new-generation"]);
    let current_new = vec![
        "serve".to_string(),
        "-i".to_string(),
        index_arg.clone(),
        "--snapshot".to_string(),
        "CURRENT".to_string(),
        "--mount-diff-old-snapshot".to_string(),
        fx.gen_a.clone(),
        "--mount-diff-root".to_string(),
        format!("{MOUNT_ONE}={mount_one_arg}"),
        "--bind".to_string(),
        "127.0.0.1".to_string(),
    ];
    wait_cli_failure(binary, &current_new, &["--snapshot", "CURRENT", "reserved"]);
    let current_old = vec![
        "serve".to_string(),
        "-i".to_string(),
        index_arg.clone(),
        "--snapshot".to_string(),
        fx.gen_b.clone(),
        "--mount-diff-old-snapshot".to_string(),
        " CURRENT ".to_string(),
        "--mount-diff-root".to_string(),
        format!("{MOUNT_ONE}={mount_one_arg}"),
        "--bind".to_string(),
        "127.0.0.1".to_string(),
    ];
    wait_cli_failure(
        binary,
        &current_old,
        &["--mount-diff-old-snapshot", "CURRENT", "reserved"],
    );

    // No-flag default serve: mount-diff not advertised or registered.
    let default_port = free_port();
    let default_args = vec![
        "serve".to_string(),
        "-i".to_string(),
        fx.index.to_string_lossy().into_owned(),
        "--snapshot".to_string(),
        fx.gen_b.clone(),
    ];
    let (_default, _) = start_server(binary, &default_args, default_port, None);
    let (status, _, caps) = get_json(default_port, "/api/v1/capabilities");
    assert_eq!(status, 200, "{caps}");
    assert!(!caps["features"]
        .as_object()
        .unwrap()
        .contains_key("mount_file_diff"));
    assert!(caps.get("mount_file_diff_pair").is_none());
    assert!(!caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e == "/api/v1/file/mount-diff"));
    let (status, _, _) = get_json(
        default_port,
        &mount_diff_uri(
            &fx.gen_a,
            &fx.gen_b,
            &format!("{MOUNT_ONE}/{SAME_PATH}"),
            "",
        ),
    );
    assert_eq!(status, 404);
    let (status, _, body) = get_json(
        default_port,
        &format!(
            "/api/v1/file?path={}&snapshot_id={}",
            query_encode("mount-one/src/same.c"),
            query_encode(&fx.gen_b)
        ),
    );
    assert_eq!(
        status, 200,
        "existing file route stays available without flags: {body}"
    );

    // Main explicit mount-diff server + GIT_TRACE.
    let port = free_port();
    let trace = fx._tmp.path().join("mount-diff-cli.trace");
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
    let (_server, _) = start_server(binary, &args, port, Some(&trace));
    let (status, _, caps) = get_json(port, "/api/v1/capabilities");
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["mount_file_diff"], true);
    assert_eq!(
        caps["mount_file_diff_pair"],
        json!({"old_snapshot_id": fx.gen_a, "new_snapshot_id": fx.gen_b})
    );
    assert_eq!(caps["features"].as_object().unwrap().len(), 35);
    assert_eq!(caps["endpoints"].as_array().unwrap().len(), 37);
    assert_eq!(caps["limits"].as_object().unwrap().len(), 76);
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e == "/api/v1/file/mount-diff"));
    assert!(!caps["features"]
        .as_object()
        .unwrap()
        .contains_key("mount_file_history"));
    assert!(!caps["features"]
        .as_object()
        .unwrap()
        .contains_key("mount_file_blame"));
    assert_eq!(caps["features"]["file_diff"], false);
    assert!(caps.get("file_diff_pair").is_none());
    let caps_text = caps.to_string();
    for needle in &forbidden {
        assert!(
            !caps_text.contains(needle),
            "capabilities leaked {needle}: {caps_text}"
        );
    }
    assert!(!caps_text.contains(MOUNT_ONE) && !caps_text.contains(MOUNT_TWO));
    assert!(!caps_text.contains(SAME_PATH) && !caps_text.contains(fx.one_b.as_str()));

    let searcher_a = Searcher::open_generation(&fx.root, &fx.index, &fx.gen_a).unwrap();
    let searcher_b = Searcher::open_generation(&fx.root, &fx.index, &fx.gen_b).unwrap();

    // Main 26-field oracle parity across both mounts and special paths.
    let workspace_one = format!("{MOUNT_ONE}/{SAME_PATH}");
    let workspace_two = format!("{MOUNT_TWO}/{SAME_PATH}");
    for (workspace_path, mount_repo, one_commit, two_commit, label) in [
        (
            workspace_one.as_str(),
            fx.mount_one.as_path(),
            fx.one_a.as_str(),
            fx.one_b.as_str(),
            "mount-one",
        ),
        (
            workspace_two.as_str(),
            fx.mount_two.as_path(),
            fx.two_a.as_str(),
            fx.two_b.as_str(),
            "mount-two",
        ),
    ] {
        let (status, _, body) = get_json(
            port,
            &mount_diff_uri(&fx.gen_a, &fx.gen_b, workspace_path, ""),
        );
        assert_eq!(status, 200, "{label}: {body}");
        assert_closed_response(&body);
        assert_eq!(
            body,
            library_json(
                &searcher_a,
                &fx.gen_a,
                &searcher_b,
                &fx.gen_b,
                workspace_path,
                &auth,
                FileDiffOptions::default()
            ),
            "{label}"
        );
        let raw = oracle_git_diff(mount_repo, one_commit, two_commit, SAME_PATH);
        assert_eq!(
            body["output_bytes"],
            raw.len() as u64,
            "{label} raw git diff bytes"
        );
        assert_eq!(body["mount"], label);
        assert_eq!(body["project_name"], "shared/project");
        assert_eq!(body["old_snapshot_id"], fx.gen_a.as_str());
        assert_eq!(body["new_snapshot_id"], fx.gen_b.as_str());
        assert_eq!(body["old_recorded_commit"], one_commit);
        assert_eq!(body["new_recorded_commit"], two_commit);
        assert_eq!(body["workspace_path"], workspace_path);
        assert_eq!(body["repo_relative_path"], SAME_PATH);
        assert!(!body.to_string().contains("dirty live"));
    }
    for (rel, expected_path) in [
        (SPECIAL_PATH, SPECIAL_PATH),
        (CRLF_PATH, CRLF_PATH),
        (NO_NEWLINE_PATH, NO_NEWLINE_PATH),
        (UNCHANGED_PATH, UNCHANGED_PATH),
    ] {
        let workspace_path = format!("{MOUNT_ONE}/{rel}");
        let (status, _, body) = get_json(
            port,
            &mount_diff_uri(&fx.gen_a, &fx.gen_b, &workspace_path, ""),
        );
        assert_eq!(status, 200, "{rel}: {body}");
        assert_closed_response(&body);
        assert_eq!(
            body,
            library_json(
                &searcher_a,
                &fx.gen_a,
                &searcher_b,
                &fx.gen_b,
                &workspace_path,
                &auth,
                FileDiffOptions::default()
            ),
            "{rel}"
        );
        assert_eq!(body["path"], expected_path);
    }
    let (_, _, unchanged) = get_json(
        port,
        &mount_diff_uri(
            &fx.gen_a,
            &fx.gen_b,
            &format!("{MOUNT_ONE}/{UNCHANGED_PATH}"),
            "",
        ),
    );
    assert_eq!(unchanged["same_blob"], true);
    assert_eq!(unchanged["hunks"], json!([]));

    // Partial bounded options.
    let (status, _, partial) = get_json(
        port,
        &mount_diff_uri(&fx.gen_a, &fx.gen_b, &workspace_one, "&max_lines=1"),
    );
    assert_eq!(status, 200, "{partial}");
    assert_closed_response(&partial);
    assert_eq!(partial["complete"], false);
    assert_eq!(partial["truncated"], true);
    assert!(partial["incomplete_reasons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r == "line_limit_reached"));
    assert_eq!(
        partial,
        library_json(
            &searcher_a,
            &fx.gen_a,
            &searcher_b,
            &fx.gen_b,
            &workspace_one,
            &auth,
            FileDiffOptions {
                max_lines: 1,
                ..Default::default()
            }
        )
    );

    // Pinned mode-only/missing-blob/non-git/loose/missing paths fail closed.
    for (path, code) in [
        (
            format!("{MOUNT_ONE}/{MODE_ONLY_PATH}"),
            "file_diff_unsupported_change",
        ),
        (
            format!("{MOUNT_ONE}/{MISSING_BLOB_PATH}"),
            "history_object_missing",
        ),
        (
            "vendor/non-git/src/vendor.c".to_string(),
            "mount_file_provenance_unavailable",
        ),
        ("loose.c".to_string(), "not_found"),
        (format!("{MOUNT_ONE}/src/absent.c"), "mount_file_uncaptured"),
    ] {
        let (status, _, err) = get_json(port, &mount_diff_uri(&fx.gen_a, &fx.gen_b, &path, ""));
        assert_error(
            status,
            &err,
            if code == "not_found" || code == "mount_file_uncaptured" {
                404
            } else {
                409
            },
            code,
            &forbidden,
        );
    }
    // Wrong/swapped/padded pins and strict query/method negatives; none may
    // run Git or alter the positive trace beyond prior successful requests.
    let trace_size = fs::read(&trace).map(|b| b.len()).unwrap_or(0);
    assert!(
        trace_size > 0,
        "positive requests must have run read-only Git"
    );
    for (old, new) in [
        (fx.gen_b.as_str(), fx.gen_a.as_str()),
        (fx.gen_b.as_str(), fx.gen_b.as_str()),
        ("wrong", fx.gen_b.as_str()),
        (fx.gen_a.as_str(), "wrong"),
        (format!(" {}", fx.gen_a).as_str(), fx.gen_b.as_str()),
    ] {
        let uri = format!(
            "/api/v1/file/mount-diff?old_snapshot_id={}&new_snapshot_id={}&path={}",
            query_encode(old),
            query_encode(new),
            query_encode(&workspace_one)
        );
        let (status, _, err) = get_json(port, &uri);
        assert_error(status, &err, 409, "snapshot_mismatch", &forbidden);
    }
    for uri in [
        format!("/api/v1/file/mount-diff?old_snapshot_id={}&new_snapshot_id={}", fx.gen_a, fx.gen_b),
        format!("/api/v1/file/mount-diff?old_snapshot_id={}&old_snapshot_id={}&new_snapshot_id={}&path={}", fx.gen_a, fx.gen_a, fx.gen_b, query_encode(&workspace_one)),
        format!("/api/v1/file/mount-diff?old_snapshot_id={}&new_snapshot_id={}&path={}&root=x", fx.gen_a, fx.gen_b, query_encode(&workspace_one)),
        format!("/api/v1/file/mount-diff?old_snapshot_id={}&new_snapshot_id={}&path={}&max_lines=0", fx.gen_a, fx.gen_b, query_encode(&workspace_one)),
        format!("/api/v1/file/mount-diff?old_snapshot_id={}&new_snapshot_id={}&path=%ZZ", fx.gen_a, fx.gen_b),
    ] {
        let (status, _, err) = get_json(port, &uri);
        assert_error(status, &err, 400, "bad_request", &forbidden);
    }
    let (status, headers, body) = raw_http(
        port,
        "HEAD",
        &mount_diff_uri(&fx.gen_a, &fx.gen_b, &workspace_one, ""),
    );
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let (status, _, _) = raw_http(
        port,
        "POST",
        &mount_diff_uri(&fx.gen_a, &fx.gen_b, &workspace_one, ""),
    );
    assert_eq!(status, 405);
    assert_eq!(
        fs::read(&trace).map(|b| b.len()).unwrap_or(0),
        trace_size,
        "wrong/swapped pins, query errors and HEAD must not run Git"
    );

    // Existing routes with mount-diff opt-in: single-repo file/diff stays
    // unavailable/disabled, mount-history/blame remain unregistered 404, and
    // ordinary file/search APIs stay available.
    let (status, _, err) = get_json(
        port,
        &format!(
            "/api/v1/file/diff?old_snapshot_id={}&new_snapshot_id={}&path={}",
            fx.gen_a, fx.gen_b, SAME_PATH
        ),
    );
    assert_error(status, &err, 409, "file_diff_unavailable", &forbidden);
    for route in ["/api/v1/file/mount-history", "/api/v1/file/mount-blame"] {
        let (status, _, _) = get_json(port, route);
        assert_eq!(status, 404, "{route}");
    }
    let (status, _, body) = get_json(
        port,
        &format!(
            "/api/v1/file?path={}&snapshot_id={}",
            query_encode("mount-one/src/same.c"),
            query_encode(&fx.gen_b)
        ),
    );
    assert_eq!(status, 200, "{body}");
    assert!(body["lines"].to_string().contains("return 1"));
    let (status, _, stats) = get_json(port, "/api/v1/stats");
    assert_eq!(status, 200, "{stats}");

    // Wrong root mapping: typed authorization 409 before any Git (empty trace).
    let wrong_trace = fx._tmp.path().join("mount-diff-wrong.trace");
    let wrong_port = free_port();
    let alt_arg = fx.alternate.to_string_lossy().into_owned();
    let wrong_args = vec![
        "serve".to_string(),
        "-i".to_string(),
        fx.index.to_string_lossy().into_owned(),
        "--snapshot".to_string(),
        fx.gen_b.clone(),
        "--mount-diff-old-snapshot".to_string(),
        fx.gen_a.clone(),
        "--mount-diff-root".to_string(),
        format!("{MOUNT_ONE}={alt_arg}"),
    ];
    let (_wrong, _) = start_server(binary, &wrong_args, wrong_port, Some(&wrong_trace));
    let (status, _, err) = get_json(
        wrong_port,
        &mount_diff_uri(&fx.gen_a, &fx.gen_b, &workspace_one, ""),
    );
    assert_error(
        status,
        &err,
        409,
        "mount_file_authorization_unavailable",
        &forbidden,
    );
    assert_eq!(
        fs::read(&wrong_trace).map(|b| b.len()).unwrap_or(0),
        0,
        "authorization preflight must run zero Git"
    );

    // A=A explicit fixed pair: capabilities pair IDs identical and sequential
    // requests both succeed with same_blob/empty hunks (no double checkout).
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
    let (_aa, _) = start_server(binary, &aa_args, aa_port, None);
    let (status, _, caps) = get_json(aa_port, "/api/v1/capabilities");
    assert_eq!(status, 200);
    assert_eq!(
        caps["mount_file_diff_pair"],
        json!({"old_snapshot_id": fx.gen_a, "new_snapshot_id": fx.gen_a})
    );
    for _ in 0..2 {
        let (status, _, aa) = get_json(
            aa_port,
            &mount_diff_uri(&fx.gen_a, &fx.gen_a, &workspace_one, ""),
        );
        assert_eq!(status, 200, "{aa}");
        assert_closed_response(&aa);
        assert_eq!(aa["same_blob"], true);
        assert_eq!(aa["hunks"], json!([]));
        assert_eq!(aa["old_commit"], aa["new_commit"]);
    }

    // Combined opt-in server: mount-diff + independent mount-history/mount-
    // blame root lists coexist through the shared router without borrowing
    // authorization or dropping any enabled capability.
    let combo_port = free_port();
    let combo_args = vec![
        "serve".to_string(),
        "-i".to_string(),
        fx.index.to_string_lossy().into_owned(),
        "--snapshot".to_string(),
        fx.gen_b.clone(),
        "--mount-diff-old-snapshot".to_string(),
        fx.gen_a.clone(),
        "--mount-diff-root".to_string(),
        format!("{MOUNT_ONE}={mount_one_arg}"),
        "--root".to_string(),
        mount_one_arg.clone(),
        "--mount-history-root".to_string(),
        format!("{MOUNT_TWO}={mount_two_arg}"),
        "--mount-blame-root".to_string(),
        format!("{MOUNT_TWO}={mount_two_arg}"),
    ];
    let (_combo, _) = start_server(binary, &combo_args, combo_port, None);
    let (status, _, combo_caps) = get_json(combo_port, "/api/v1/capabilities");
    assert_eq!(status, 200, "{combo_caps}");
    assert_eq!(combo_caps["features"]["mount_file_diff"], true);
    assert_eq!(combo_caps["features"]["mount_file_history"], true);
    assert_eq!(combo_caps["features"]["mount_file_blame"], true);
    assert_eq!(combo_caps["endpoints"].as_array().unwrap().len(), 39);
    assert_eq!(combo_caps["features"].as_object().unwrap().len(), 37);
    assert_eq!(combo_caps["limits"].as_object().unwrap().len(), 76);
    let (status, _, body) = get_json(
        combo_port,
        &mount_diff_uri(&fx.gen_a, &fx.gen_b, &workspace_one, ""),
    );
    assert_eq!(status, 200, "{body}");
    // mount-diff only authorizes mount-one; it must not borrow mount-two from
    // history/blame lists.
    let (status, _, err) = get_json(
        combo_port,
        &mount_diff_uri(&fx.gen_a, &fx.gen_b, &workspace_two, ""),
    );
    assert_error(
        status,
        &err,
        409,
        "mount_file_authorization_unavailable",
        &forbidden,
    );
    let (status, _, body) = get_json(
        combo_port,
        &format!(
            "/api/v1/file/mount-history?snapshot_id={}&path={}",
            query_encode(&fx.gen_b),
            query_encode(&format!("{MOUNT_TWO}/{SAME_PATH}"))
        ),
    );
    assert_eq!(status, 200, "{body}");
    let (status, _, body) = get_json(
        combo_port,
        &format!(
            "/api/v1/file/mount-blame?snapshot_id={}&path={}&start_line=1&end_line=1",
            query_encode(&fx.gen_b),
            query_encode(&format!("{MOUNT_TWO}/{SAME_PATH}"))
        ),
    );
    assert_eq!(status, 200, "{body}");
    // The reverse borrow is also rejected: history/blame must not accept
    // mount-one merely because the mount-diff list authorizes it.
    for uri in [
        format!(
            "/api/v1/file/mount-history?snapshot_id={}&path={}",
            query_encode(&fx.gen_b),
            query_encode(&format!("{MOUNT_ONE}/{SAME_PATH}"))
        ),
        format!(
            "/api/v1/file/mount-blame?snapshot_id={}&path={}&start_line=1&end_line=1",
            query_encode(&fx.gen_b),
            query_encode(&format!("{MOUNT_ONE}/{SAME_PATH}"))
        ),
    ] {
        let (status, _, err) = get_json(combo_port, uri.as_str());
        assert_error(
            status,
            &err,
            409,
            "mount_file_authorization_unavailable",
            &forbidden,
        );
    }

    // Wrong pin at startup server, unknown query and old pin never fall back.
    let (status, _, err) = get_json(
        port,
        &mount_diff_uri(&fx.gen_a, &fx.gen_a, &workspace_one, ""),
    );
    assert_error(status, &err, 409, "snapshot_mismatch", &forbidden);

    // Serving/requests did not mutate CURRENT/index/repo/object trees.
    assert_eq!(
        fs::read(fx.index.join("CURRENT")).unwrap(),
        fx.current_before
    );
    assert_eq!(tree_fingerprint(&fx.index), index_fp_before);
    assert_eq!(tree_fingerprint(&fx.root), repo_fp_before);
}

#[test]
fn cli_serve_mount_diff_help_documents_flags() {
    let output = Command::new(env!("CARGO_BIN_EXE_xref"))
        .args(["serve", "--help"])
        .output()
        .expect("run xref serve --help");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("--mount-diff-old-snapshot"));
    assert!(stdout.contains("--mount-diff-root"));
    assert!(stdout.contains("MOUNT=ABSOLUTE_LOCAL_ROOT"));
    assert!(stdout.contains("--snapshot"));
}

#[test]
fn cli_serve_mount_diff_rejects_single_repo_file_diff_combination_before_index() {
    let _guard = SERVER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let binary = env!("CARGO_BIN_EXE_xref");
    let tmp = tempfile::tempdir().unwrap();
    let missing_index = tmp
        .path()
        .join("missing-index")
        .to_string_lossy()
        .into_owned();
    let root = tmp.path().to_path_buf().to_string_lossy().into_owned();
    let args = vec![
        "serve".to_string(),
        "-i".to_string(),
        missing_index,
        "--snapshot".to_string(),
        "gen-new".to_string(),
        "--root".to_string(),
        root.clone(),
        "--file-diff-old-snapshot".to_string(),
        "gen-old".to_string(),
        "--mount-diff-old-snapshot".to_string(),
        "gen-old".to_string(),
        "--mount-diff-root".to_string(),
        format!("{MOUNT_ONE}={root}"),
        "--bind".to_string(),
        "127.0.0.1".to_string(),
    ];
    let stderr = wait_cli_failure(binary, &args, &["--file-diff-old-snapshot", "--mount-diff"]);
    assert!(!stderr.contains("is the index built"), "{stderr}");
}

#[test]
fn cli_serve_mount_diff_required_leases_release_on_process_exit() {
    let _guard = SERVER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let binary = env!("CARGO_BIN_EXE_xref");
    let fx = fixture();
    let current_before = fs::read(fx.index.join("CURRENT")).unwrap();
    let index_fp = tree_fingerprint(&fx.index);
    let repo_fp = tree_fingerprint(&fx.root);
    assert_eq!(
        active_reader_lease_files(&fx.index),
        (0, 0),
        "fixture starts with no active or stale reader leases"
    );
    let port = free_port();
    let args = vec![
        "serve".to_string(),
        "-i".to_string(),
        fx.index.to_string_lossy().into_owned(),
        "--snapshot".to_string(),
        fx.gen_b.clone(),
        "--mount-diff-old-snapshot".to_string(),
        fx.gen_a.clone(),
        "--mount-diff-root".to_string(),
        format!("{MOUNT_ONE}={}", fx.mount_one.to_string_lossy()),
        "--mount-diff-root".to_string(),
        format!("{MOUNT_TWO}={}", fx.mount_two.to_string_lossy()),
    ];
    let (server, _) = start_server(binary, &args, port, None);
    let (status, _, health) = get_json(port, "/api/v1/health");
    assert_eq!(status, 200, "{health}");
    let (active_running, _) = active_reader_lease_files(&fx.index);
    assert_eq!(
        active_running, 2,
        "fixed A/B mount-diff must hold one required reader lease per end"
    );
    let (status, _, body) = get_json(
        port,
        &mount_diff_uri(
            &fx.gen_a,
            &fx.gen_b,
            &format!("{MOUNT_ONE}/{SAME_PATH}"),
            "",
        ),
    );
    assert_eq!(status, 200, "{body}");
    drop(server);
    let (active_after, stale_after) = active_reader_lease_files(&fx.index);
    assert_eq!(
        active_after, 0,
        "process exit must release both required reader lease locks"
    );
    assert!(
        stale_after >= 2,
        "killed process leaves unlocked stale lease files that are not active: {stale_after}"
    );
    assert_eq!(fs::read(fx.index.join("CURRENT")).unwrap(), current_before);
    assert_eq!(tree_fingerprint(&fx.index), index_fp);
    assert_eq!(tree_fingerprint(&fx.root), repo_fp);
}
