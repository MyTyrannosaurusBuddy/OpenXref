//! Real `xref serve` process + public temporary Git + real TCP tests for the
//! explicit loopback-only CLI opt-in `--mount-history-root MOUNT=ABSOLUTE_ROOT`
//! (#266), reusing the #262 `GET /api/v1/file/mount-history` route/core.

use std::collections::BTreeMap;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use axum::body::Body;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;
use xref_index::history::{
    recent_mount_file_history_for_snapshot, AuthorizedMountRoot, FileHistoryEntry,
    FileHistoryOptions, MountFileHistory,
};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{Searcher, SearcherPool};

const LITERAL_PATH: &str = "src/中文 空格+a+%2B.c";
const MOUNT_RESPONSE_KEYS: [&str; 18] = [
    "snapshot_id",
    "mount",
    "project_name",
    "recorded_commit",
    "workspace_path",
    "repo_relative_path",
    "limit",
    "max_commits_scanned",
    "max_output_bytes",
    "entries",
    "commits_scanned",
    "output_bytes",
    "complete",
    "truncated",
    "shallow",
    "renames_followed",
    "rename_boundary_note",
    "incomplete_reasons",
];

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

fn build_generation(root: &Path, index: &Path) -> String {
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    current_generation(index)
}

fn mount_commit(manifest: &Value, mount: &str) -> String {
    manifest["workspace_repositories"]["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["mount"] == mount)
        .unwrap_or_else(|| panic!("mount {mount:?} missing from manifest"))["source_revision"]
        ["commit"]
        .as_str()
        .unwrap()
        .to_string()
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

fn raw_http_with_headers(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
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
    for (name, value) in headers {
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
    let mut parsed_headers = Vec::new();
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
            parsed_headers.push((name, value));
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
    (status, parsed_headers, body)
}

fn raw_http(port: u16, method: &str, path: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
    raw_http_with_headers(port, method, path, &[])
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

fn get_json_with_origin(
    port: u16,
    path: &str,
    origin: Option<&str>,
) -> (u16, Vec<(String, String)>, Value) {
    let headers = origin
        .map(|origin| vec![("Origin", origin)])
        .unwrap_or_default();
    let (status, headers, body) = raw_http_with_headers(port, "GET", path, &headers);
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body)
            .unwrap_or_else(|e| panic!("invalid JSON ({e}): {}", String::from_utf8_lossy(&body)))
    };
    (status, headers, value)
}

// Tests in this binary spawn xref serve processes on loopback ports obtained
// by free_port() (bind :0 then close). Running them concurrently lets a
// second test re-reserve the just-released port before the first server binds
// it, causing flaky ECONNREFUSED/early-exit races on fast Linux runners.
static SERVER_TEST_LOCK: Mutex<()> = Mutex::new(());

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
        .arg("serve")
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
        // Retry until the listener is bound: on Unix a connect to the
        // not-yet-started loopback port fails immediately with ECONNREFUSED.
        let last_probe = if TcpStream::connect(("127.0.0.1", port)).is_err() {
            format!("connect refused on port {port}")
        } else {
            let (status, _headers, body) = get_json(port, "/api/v1/health");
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

fn wait_cli_failure(binary: &str, args: &[String], expected: &[&str]) {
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
    let stderr = String::from_utf8_lossy(&output.stderr);
    for needle in expected {
        assert!(
            stderr.contains(needle),
            "expected stderr containing {needle:?}, got: {stderr}"
        );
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

fn oracle_entries(repo: &Path, fixed_commit: &str, path: &str) -> Vec<FileHistoryEntry> {
    // Independent native Git oracle for this linear (no-merge, no-rename)
    // fixture: one `git log` over the exact literal path emits the same
    // metadata/order as the shared #70 core, without reusing the library.
    let raw = git_output(
        repo,
        &[
            "log",
            "--format=%H%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%ct%x1f%s%x1e",
            fixed_commit,
            "--",
            path,
        ],
    );
    let text = String::from_utf8_lossy(&raw);
    let mut entries = Vec::new();
    for record in text.split('\x1e') {
        let record = record.trim_start_matches(['\r', '\n']);
        if record.is_empty() {
            continue;
        }
        let fields: Vec<&str> = record.split('\x1f').collect();
        assert_eq!(fields.len(), 7, "unexpected oracle fields: {fields:?}");
        entries.push(FileHistoryEntry {
            commit: fields[0].to_string(),
            parents: fields[1].split_whitespace().map(str::to_string).collect(),
            author_name: fields[2].to_string(),
            author_email: fields[3].to_string(),
            author_time: fields[4].parse().unwrap(),
            committer_time: fields[5].parse().unwrap(),
            subject: fields[6].to_string(),
        });
    }
    entries
}

fn library_response_json(result: &MountFileHistory) -> Value {
    let history = &result.history;
    json!({
        "snapshot_id": result.snapshot.snapshot_id,
        "mount": result.mount,
        "project_name": result.project_name,
        "recorded_commit": result.recorded_commit,
        "workspace_path": result.workspace_path,
        "repo_relative_path": result.repo_relative_path,
        "limit": history.limit,
        "max_commits_scanned": history.max_commits_scanned,
        "max_output_bytes": history.max_output_bytes,
        "entries": history.entries.iter().map(|entry| json!({
            "commit": entry.commit,
            "parents": entry.parents,
            "author_name": entry.author_name,
            "author_email": entry.author_email,
            "author_time": entry.author_time,
            "committer_time": entry.committer_time,
            "subject": entry.subject,
        })).collect::<Vec<_>>(),
        "commits_scanned": history.commits_scanned,
        "output_bytes": history.output_bytes,
        "complete": history.complete,
        "truncated": history.truncated,
        "shallow": history.shallow,
        "renames_followed": history.renames_followed,
        "rename_boundary_note": history.rename_boundary_note,
        "incomplete_reasons": history.incomplete_reasons.iter().map(|reason| reason.as_str()).collect::<Vec<_>>(),
    })
}

fn assert_closed_mount_response(body: &Value) {
    let object = body.as_object().expect("response must be an object");
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let mut expected = MOUNT_RESPONSE_KEYS.to_vec();
    expected.sort_unstable();
    assert_eq!(
        keys, expected,
        "unexpected mount-history response fields: {body}"
    );
    for forbidden in [
        "snapshot",
        "root",
        "source_root",
        "workspace_repositories",
        "source_revision",
    ] {
        assert!(
            body.get(forbidden).is_none(),
            "leaked field {forbidden}: {body}"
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
}

fn assert_typed_error(value: &Value, expected_code: &str, forbidden: &[PathBuf]) {
    let object = value.as_object().expect("error must be an object");
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, vec!["code", "error", "retryable"], "{value}");
    assert_eq!(value["code"], expected_code, "{value}");
    assert_eq!(value["retryable"], false, "{value}");
    assert!(value["error"].as_str().is_some_and(|m| !m.is_empty()));
    assert!(value.get("entries").is_none());
    assert_no_path_leak(value, forbidden);
}

fn query_262_router(
    index: &Path,
    generation: &str,
    workspace_path: &str,
    auth: Vec<AuthorizedMountRoot>,
) -> (u16, Value) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let pool = SearcherPool::open_generation(index, generation, 2).unwrap();
    let app = xref_server::router_with_workers_and_mount_file_history(
        pool,
        None,
        2,
        Vec::new(),
        None,
        auth,
    );
    let uri = format!(
        "/api/v1/file/mount-history?snapshot_id={}&path={}",
        query_encode(generation),
        query_encode(workspace_path)
    );
    let request: axum::http::Request<Body> = axum::http::Request::builder()
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    let response = rt.block_on(app.oneshot(request)).unwrap();
    let status = response.status().as_u16();
    let bytes = rt
        .block_on(response.into_body().collect())
        .unwrap()
        .to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap();
    (status, value)
}

fn command_lines<'a>(trace: &'a str, command: &str) -> Vec<&'a str> {
    let marker = format!(" {command} ");
    trace
        .lines()
        .filter(|line| line.contains("trace: built-in: git ") && line.contains(&marker))
        .collect()
}

fn command_count(trace: &str, command: &str) -> usize {
    command_lines(trace, command).len()
}

struct SingleFixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_id: String,
    head: String,
}

fn single_fixture() -> SingleFixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("single repo 空格=等号 中文");
    let index = tmp.path().join("single index = 索引");
    init_repo(&repo, "Single", "single@example.test");
    write(&repo, "other.txt", "prelude\n");
    let _prelude = commit_all(&repo, "prelude");
    write(&repo, "src/a.c", "int a(void) { return 1; }\n");
    let _first = commit_all(&repo, "add a");
    write(&repo, "src/a.c", "int a(void) { return 2; }\n");
    let head = commit_all(&repo, "edit a");
    let gen_id = build_generation(&repo, &index);
    SingleFixture {
        _tmp: tmp,
        repo,
        index,
        gen_id,
        head,
    }
}

// ---------------------------------------------------------------------------
// Rich multi-repository fixture for #266 CLI/TCP/Git oracle coverage
// ---------------------------------------------------------------------------

struct MountFixture {
    _tmp: tempfile::TempDir,
    workspace: PathBuf,
    index: PathBuf,
    mount_one: PathBuf,
    mount_two: PathBuf,
    mount_a: PathBuf,
    mount_a2: PathBuf,
    mount_same_a: PathBuf,
    mount_same_b: PathBuf,
    unmapped: PathBuf,
    gen_a: String,
    gen_b: String,
    commit_one_a: String,
    commit_one_b: String,
    commit_two_a: String,
    commit_two_b: String,
    commit_a_a: String,
    commit_a_b: String,
    commit_a2_a: String,
    commit_a2_b: String,
    same_commit: String,
}

fn rich_fixture() -> MountFixture {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().join("授权 root 空格 + 等号=目录=二级");
    let workspace = base.join("workspace 空格=空间");
    let index = tmp.path().join("index 目录=索引 中文");
    fs::create_dir_all(&workspace).unwrap();
    write(
        &workspace,
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="mount-one" revision="declared/main-one"/>
             <project name="shared/project" path="mount-two" revision="declared/main-two"/>
             <project name="shared/project" path="a" revision="declared/a"/>
             <project name="shared/project" path="a2" revision="declared/a2"/>
             <project name="same/oid" path="mount-same-a" revision="declared/same-a"/>
             <project name="same/oid" path="mount-same-b" revision="declared/same-b"/>
             <project name="vendor/unmapped" path="unmapped" revision="declared/unmapped"/>
           </manifest>"#,
    );

    let mount_one = workspace.join("mount-one");
    init_repo(&mount_one, "Mount One", "one@example.test");
    write(
        &mount_one,
        "src/same.c",
        "int shared_fn(void) { return 1; }\n",
    );
    write(
        &mount_one,
        LITERAL_PATH,
        "int one_literal(void) { return 1; }\n",
    );
    let commit_one_a = commit_all(&mount_one, "A mount-one add same and literal");

    let mount_two = workspace.join("mount-two");
    init_repo(&mount_two, "Mount Two", "two@example.test");
    write(
        &mount_two,
        "src/same.c",
        "int shared_fn(void) { return 2; }\n",
    );
    write(
        &mount_two,
        LITERAL_PATH,
        "int two_literal(void) { return 2; }\n",
    );
    let commit_two_a = commit_all(&mount_two, "A mount-two add same and literal");

    let mount_a = workspace.join("a");
    init_repo(&mount_a, "Mount A", "a@example.test");
    write(&mount_a, "src/same.c", "int a_fn(void) { return 1; }\n");
    let commit_a_a = commit_all(&mount_a, "A a add same");

    let mount_a2 = workspace.join("a2");
    init_repo(&mount_a2, "Mount A2", "a2@example.test");
    write(&mount_a2, "src/same.c", "int a2_fn(void) { return 1; }\n");
    let commit_a2_a = commit_all(&mount_a2, "A a2 add same");

    let same_source = tmp.path().join("same oid source 空格");
    init_repo(&same_source, "Same OID", "same@example.test");
    write(
        &same_source,
        "src/same.c",
        "int same_fn(void) { return 7; }\n",
    );
    write(
        &same_source,
        LITERAL_PATH,
        "int same_literal(void) { return 7; }\n",
    );
    let _same_initial = commit_all(&same_source, "same oid initial");
    write(
        &same_source,
        "src/same.c",
        "int same_fn(void) { return 8; }\n",
    );
    write(
        &same_source,
        LITERAL_PATH,
        "int same_literal(void) { return 8; }\n",
    );
    let same_commit = commit_all(&same_source, "same oid second");
    let mount_same_a = workspace.join("mount-same-a");
    let mount_same_b = workspace.join("mount-same-b");
    for clone_root in [&mount_same_a, &mount_same_b] {
        let source_arg = same_source.to_string_lossy().into_owned();
        let target_arg = clone_root.to_string_lossy().into_owned();
        git(&workspace, &["clone", "-q", &source_arg, &target_arg]);
        git(clone_root, &["config", "core.autocrlf", "false"]);
        git(clone_root, &["config", "commit.gpgsign", "false"]);
        git(clone_root, &["reset", "--hard", "-q", "HEAD"]);
        assert_eq!(git(clone_root, &["rev-parse", "HEAD"]), same_commit);
        assert_eq!(git(clone_root, &["status", "--porcelain"]), "");
    }

    let unmapped = workspace.join("unmapped");
    init_repo(&unmapped, "Unmapped", "unmapped@example.test");
    write(
        &unmapped,
        "src/unmapped.c",
        "int unmapped_fn(void) { return 1; }\n",
    );
    let unmapped_commit = commit_all(&unmapped, "A unmapped add file");

    let gen_a = build_generation(&workspace, &index);
    let manifest_a = read_manifest(&index, &gen_a);
    assert_eq!(mount_commit(&manifest_a, "mount-one"), commit_one_a);
    assert_eq!(mount_commit(&manifest_a, "mount-two"), commit_two_a);
    assert_eq!(mount_commit(&manifest_a, "a"), commit_a_a);
    assert_eq!(mount_commit(&manifest_a, "a2"), commit_a2_a);
    assert_eq!(mount_commit(&manifest_a, "mount-same-a"), same_commit);
    assert_eq!(mount_commit(&manifest_a, "mount-same-b"), same_commit);
    assert_eq!(mount_commit(&manifest_a, "unmapped"), unmapped_commit);

    write(
        &mount_one,
        "src/same.c",
        "int shared_fn(void) { return 11; }\n",
    );
    write(
        &mount_one,
        LITERAL_PATH,
        "int one_literal(void) { return 11; }\n",
    );
    let commit_one_b = commit_all(&mount_one, "B mount-one edit same and literal");
    write(
        &mount_two,
        "src/same.c",
        "int shared_fn(void) { return 22; }\n",
    );
    write(
        &mount_two,
        LITERAL_PATH,
        "int two_literal(void) { return 22; }\n",
    );
    let commit_two_b = commit_all(&mount_two, "B mount-two edit same and literal");
    write(&mount_a, "src/same.c", "int a_fn(void) { return 11; }\n");
    let commit_a_b = commit_all(&mount_a, "B a edit same");
    write(&mount_a2, "src/same.c", "int a2_fn(void) { return 12; }\n");
    let commit_a2_b = commit_all(&mount_a2, "B a2 edit same");
    let gen_b = build_generation(&workspace, &index);
    assert_ne!(gen_a, gen_b);
    let manifest_b = read_manifest(&index, &gen_b);
    assert_eq!(mount_commit(&manifest_b, "mount-one"), commit_one_b);
    assert_eq!(mount_commit(&manifest_b, "mount-two"), commit_two_b);
    assert_eq!(mount_commit(&manifest_b, "a"), commit_a_b);
    assert_eq!(mount_commit(&manifest_b, "a2"), commit_a2_b);
    assert_eq!(mount_commit(&manifest_b, "mount-same-a"), same_commit);
    assert_eq!(mount_commit(&manifest_b, "mount-same-b"), same_commit);

    MountFixture {
        _tmp: tmp,
        workspace,
        index,
        mount_one,
        mount_two,
        mount_a,
        mount_a2,
        mount_same_a,
        mount_same_b,
        unmapped,
        gen_a,
        gen_b,
        commit_one_a,
        commit_one_b,
        commit_two_a,
        commit_two_b,
        commit_a_a,
        commit_a_b,
        commit_a2_a,
        commit_a2_b,
        same_commit,
    }
}

impl MountFixture {
    fn authorized(&self) -> Vec<AuthorizedMountRoot> {
        vec![
            AuthorizedMountRoot {
                mount: "mount-one".to_string(),
                repo_root: self.mount_one.clone(),
            },
            AuthorizedMountRoot {
                mount: "mount-two".to_string(),
                repo_root: self.mount_two.clone(),
            },
            AuthorizedMountRoot {
                mount: "a".to_string(),
                repo_root: self.mount_a.clone(),
            },
            AuthorizedMountRoot {
                mount: "a2".to_string(),
                repo_root: self.mount_a2.clone(),
            },
            AuthorizedMountRoot {
                mount: "mount-same-a".to_string(),
                repo_root: self.mount_same_a.clone(),
            },
            AuthorizedMountRoot {
                mount: "mount-same-b".to_string(),
                repo_root: self.mount_same_b.clone(),
            },
        ]
    }

    fn cli_mapping_specs(&self) -> Vec<String> {
        self.authorized()
            .into_iter()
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
            self.unmapped.clone(),
        ]
    }
}

#[allow(clippy::too_many_arguments)]
fn assert_mount_history_oracle(
    port: u16,
    searcher: &Searcher,
    auth: &[AuthorizedMountRoot],
    generation: &str,
    workspace_path: &str,
    expected_mount: &str,
    expected_project: &str,
    expected_commit: &str,
    repo_relative_path: &str,
    repo_root: &Path,
    options: FileHistoryOptions,
    forbidden: &[PathBuf],
    origin: Option<&str>,
) -> (Value, Vec<(String, String)>) {
    let uri = format!(
        "/api/v1/file/mount-history?snapshot_id={}&path={}",
        query_encode(generation),
        query_encode(workspace_path)
    );
    let (status, headers, body) = get_json_with_origin(port, &uri, origin);
    assert_eq!(status, 200, "{workspace_path}: {body}");
    assert_closed_mount_response(&body);
    assert_eq!(body["snapshot_id"], generation);
    assert_eq!(body["mount"], expected_mount);
    assert_eq!(body["project_name"], expected_project);
    assert_eq!(body["recorded_commit"], expected_commit);
    assert_eq!(body["workspace_path"], workspace_path);
    assert_eq!(body["repo_relative_path"], repo_relative_path);
    assert_eq!(body["limit"], options.limit);
    assert_eq!(body["max_commits_scanned"], options.max_commits_scanned);
    assert_eq!(body["max_output_bytes"], options.max_output_bytes);

    let library =
        recent_mount_file_history_for_snapshot(searcher, generation, workspace_path, auth, options)
            .unwrap();
    assert_eq!(body, library_response_json(&library));
    assert_eq!(
        body["entries"],
        serde_json::to_value(oracle_entries(
            repo_root,
            expected_commit,
            repo_relative_path
        ))
        .unwrap()
    );
    assert_no_path_leak(&body, forbidden);
    (body, headers)
}

#[test]
fn cli_serve_mount_history_requires_loopback_and_validates_mapping() {
    let tmp = tempfile::tempdir().unwrap();
    let abs_root = tmp.path().join("valid root 空格=等号");
    fs::create_dir_all(&abs_root).unwrap();
    let abs = abs_root.to_string_lossy().into_owned();
    let missing_index = tmp.path().join("missing-index");
    let missing_index_str = missing_index.to_string_lossy().into_owned();
    let binary = env!("CARGO_BIN_EXE_xref");

    // Non-loopback bind is rejected before opening the index pool: the index
    // path does not exist, yet the loopback error is reported.
    wait_cli_failure(
        binary,
        &[
            "serve".to_string(),
            "-i".to_string(),
            missing_index_str.clone(),
            "--bind".to_string(),
            "0.0.0.0".to_string(),
            "--mount-history-root".to_string(),
            format!("mount-one={abs}"),
        ],
        &["loopback", "--mount-history-root"],
    );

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
        (vec![format!("a//b={abs}")], "mount key"),
        (vec![format!("a\\b={abs}")], "mount key"),
        (vec![format!("a:b={abs}")], "mount key"),
        (vec![format!("mount-one={abs}")], "missing-index"),
    ] {
        let mut args = vec![
            "serve".to_string(),
            "-i".to_string(),
            missing_index_str.clone(),
        ];
        for spec in specs {
            args.push("--mount-history-root".to_string());
            args.push(spec);
        }
        if expected == "missing-index" {
            // Valid mapping parses and loopback validation passes; startup then
            // fails at the missing index (proves the mapping was accepted).
            wait_cli_failure(binary, &args, &["is the index built"]);
        } else {
            wait_cli_failure(binary, &args, &[expected]);
        }
    }

    // Missing value is a bounded clap error.
    wait_cli_failure(
        binary,
        &[
            "serve".to_string(),
            "-i".to_string(),
            missing_index_str,
            "--mount-history-root".to_string(),
        ],
        &["--mount-history-root"],
    );
}

#[test]
fn cli_serve_mount_history_default_disabled_static_fallback_and_compat() {
    let _server_test_guard = SERVER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let fx = single_fixture();
    let binary = env!("CARGO_BIN_EXE_xref");

    // Default: no --mount-history-root => route unregistered (plain 404) and
    // default capabilities shape unchanged; existing single-root #70 works and
    // existing paged opt-in stays disabled.
    let port = free_port();
    let args = vec![
        "-i".to_string(),
        fx.index.to_string_lossy().into_owned(),
        "-r".to_string(),
        fx.repo.to_string_lossy().into_owned(),
    ];
    let (server, port) = start_server(binary, &args, port, None);
    let mount_uri = format!(
        "/api/v1/file/mount-history?snapshot_id={}&path={}",
        query_encode(&fx.gen_id),
        query_encode("src/a.c")
    );
    let (status, _headers, body) = raw_http(port, "GET", &mount_uri);
    assert_eq!(status, 404, "{body:?}");
    let (status, _headers, caps) = get_json(port, "/api/v1/capabilities");
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["snapshot_id"], fx.gen_id);
    assert_eq!(caps["endpoints"].as_array().unwrap().len(), 35);
    assert_eq!(caps["features"].as_object().unwrap().len(), 33);
    assert_eq!(caps["limits"].as_object().unwrap().len(), 76);
    assert!(!caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|value| value == "/api/v1/file/mount-history"));
    assert!(caps["features"].get("mount_file_history").is_none());
    assert_no_path_leak(
        &caps,
        &[
            fx._tmp.path().to_path_buf(),
            fx.repo.clone(),
            fx.index.clone(),
        ],
    );
    let (status, _headers, history) = get_json(
        port,
        &format!(
            "/api/v1/file/history?snapshot_id={}&path={}",
            query_encode(&fx.gen_id),
            query_encode("src/a.c")
        ),
    );
    assert_eq!(status, 200, "{history}");
    assert_eq!(history["recorded_commit"], fx.head);
    assert_eq!(history["entries"].as_array().unwrap().len(), 2);
    let (status, _headers, error) = get_json(
        port,
        &format!(
            "/api/v1/file/history/pages?snapshot_id={}&path={}&page_size=1",
            query_encode(&fx.gen_id),
            query_encode("src/a.c")
        ),
    );
    assert_eq!(status, 409, "{error}");
    assert_eq!(error["code"], "file_history_pages_unavailable");
    drop(server);

    // Default with static_dir: unregistered path keeps the existing SPA HTML
    // fallback (never mount-history JSON).
    let static_dir = fx._tmp.path().join("static dir");
    fs::create_dir_all(&static_dir).unwrap();
    fs::write(
        static_dir.join("index.html"),
        "<!doctype html><title>mount-history-static-marker</title>",
    )
    .unwrap();
    fs::write(static_dir.join("build-info.json"), "{}").unwrap();
    let static_str = static_dir.to_string_lossy().into_owned();
    let port = free_port();
    let args = vec![
        "-i".to_string(),
        fx.index.to_string_lossy().into_owned(),
        "-r".to_string(),
        fx.repo.to_string_lossy().into_owned(),
        "--static-dir".to_string(),
        static_str.clone(),
    ];
    let (server, port) = start_server(binary, &args, port, None);
    let (status, headers, body) = raw_http(port, "GET", &mount_uri);
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let content_type = header_value(&headers, "content-type").unwrap_or("");
    assert!(content_type.starts_with("text/html"), "{content_type:?}");
    let text = String::from_utf8_lossy(&body);
    assert!(text.contains("mount-history-static-marker"), "{text}");
    assert!(!text.contains("\"recorded_commit\""));
    drop(server);

    // Existing opt-in combination: mount-history opt-in plus file/directory
    // paged histories on the same single-root server preserves #70 one-shot and
    // both paged routes; mount-history is registered (typed provenance refusal
    // for a single-root snapshot, not 404).
    let port = free_port();
    let args = vec![
        "-i".to_string(),
        fx.index.to_string_lossy().into_owned(),
        "-r".to_string(),
        fx.repo.to_string_lossy().into_owned(),
        "--file-history-pages".to_string(),
        "--directory-history-pages".to_string(),
        "--static-dir".to_string(),
        static_str,
        "--mount-history-root".to_string(),
        format!("mount-one={}", fx.repo.to_string_lossy()),
    ];
    let (server, port) = start_server(binary, &args, port, None);
    let (status, _headers, caps) = get_json(port, "/api/v1/capabilities");
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["file_history_pages"], true);
    assert_eq!(caps["features"]["directory_history_pages"], true);
    assert_eq!(caps["features"]["mount_file_history"], true);
    assert_eq!(caps["features"].as_object().unwrap().len(), 34);
    assert_eq!(caps["endpoints"].as_array().unwrap().len(), 36);
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|value| value == "/api/v1/file/mount-history"));
    assert_eq!(caps["limits"].as_object().unwrap().len(), 76);
    assert_no_path_leak(
        &caps,
        &[
            fx._tmp.path().to_path_buf(),
            fx.repo.clone(),
            fx.index.clone(),
        ],
    );
    let (status, _headers, history) = get_json(
        port,
        &format!(
            "/api/v1/file/history?snapshot_id={}&path={}",
            query_encode(&fx.gen_id),
            query_encode("src/a.c")
        ),
    );
    assert_eq!(status, 200, "{history}");
    assert_eq!(history["recorded_commit"], fx.head);
    let (status, _headers, page) = get_json(
        port,
        &format!(
            "/api/v1/file/history/pages?snapshot_id={}&path={}&page_size=1",
            query_encode(&fx.gen_id),
            query_encode("src/a.c")
        ),
    );
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["recorded_commit"], fx.head);
    assert_eq!(page["entries"].as_array().unwrap().len(), 1);
    let (status, _headers, directory_page) = get_json(
        port,
        &format!(
            "/api/v1/directory/history/pages?snapshot_id={}&path={}&page_size=10",
            query_encode(&fx.gen_id),
            query_encode("src")
        ),
    );
    assert_eq!(status, 200, "{directory_page}");
    assert_eq!(directory_page["snapshot_id"], fx.gen_id);
    let (status, _headers, error) = get_json(port, &mount_uri);
    assert_eq!(status, 409, "{error}");
    assert_eq!(error["code"], "mount_file_provenance_unavailable");
    assert_no_path_leak(
        &error,
        &[
            fx._tmp.path().to_path_buf(),
            fx.repo.clone(),
            fx.index.clone(),
        ],
    );
    drop(server);
}

#[test]
fn cli_serve_mount_history_real_git_tcp_ab_oracle_trace_and_read_only() {
    let _server_test_guard = SERVER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let fx = rich_fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let auth = fx.authorized();
    let forbidden = fx.forbidden_paths();

    let static_dir = fx._tmp.path().join("static dir 空格=等号");
    fs::create_dir_all(&static_dir).unwrap();
    fs::write(
        static_dir.join("index.html"),
        "<!doctype html><title>mount-history-static-marker</title>",
    )
    .unwrap();
    fs::write(static_dir.join("build-info.json"), "{}").unwrap();
    let trace_main = fx._tmp.path().join("main-git-trace.log");
    let trace_wrong = fx._tmp.path().join("wrong-git-trace.log");

    let mut index_and_mappings = vec!["-i".to_string(), fx.index.to_string_lossy().into_owned()];
    for spec in fx.cli_mapping_specs() {
        index_and_mappings.push("--mount-history-root".to_string());
        index_and_mappings.push(spec);
    }

    // Server A: explicit retained snapshot A, no --root fallback, mount-history only.
    let mut args_a = index_and_mappings.clone();
    args_a.extend(["--snapshot".to_string(), fx.gen_a.clone()]);
    let port_a = free_port();
    let (_server_a, port_a) = start_server(binary, &args_a, port_a, None);

    // Server B: current snapshot B with existing static/CORS/paged options enabled.
    let mut args_b = index_and_mappings.clone();
    args_b.extend([
        "-r".to_string(),
        fx.mount_one.to_string_lossy().into_owned(),
        "--file-history-pages".to_string(),
        "--directory-history-pages".to_string(),
        "--static-dir".to_string(),
        static_dir.to_string_lossy().into_owned(),
        "--cors-origin".to_string(),
        "http://localhost:5173".to_string(),
    ]);
    let port_b = free_port();
    let (_server_b, port_b) = start_server(binary, &args_b, port_b, Some(&trace_main));

    // Dedicated wrong-root + unmapped negative server with its own trace file.
    let wrong_spec = format!("mount-one={}", fx.mount_two.to_string_lossy());
    let args_wrong = vec![
        "-i".to_string(),
        fx.index.to_string_lossy().into_owned(),
        "--mount-history-root".to_string(),
        wrong_spec,
    ];
    let port_wrong = free_port();
    let (_server_wrong, port_wrong) =
        start_server(binary, &args_wrong, port_wrong, Some(&trace_wrong));

    let baseline_workspace = tree_fingerprint(&fx.workspace);
    let baseline_index = tree_fingerprint(&fx.index);

    let uri = |pin: &str, path: &str| {
        format!(
            "/api/v1/file/mount-history?snapshot_id={}&path={}",
            query_encode(pin),
            query_encode(path)
        )
    };
    let base_b = uri(&fx.gen_b, "mount-one/src/same.c");

    // Negative requests first: all must be typed and spawn zero Git children.
    for (request_uri, expected_status, expected_code) in [
        (
            "/api/v1/file/mount-history".to_string(),
            400u16,
            "bad_request",
        ),
        (
            uri(&fx.gen_a, "mount-one/src/same.c"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!(
                "/api/v1/file/mount-history?snapshot_id={}&path={}",
                query_encode(&format!(" {} ", fx.gen_b)),
                query_encode("mount-one/src/same.c")
            ),
            409,
            "snapshot_mismatch",
        ),
        (
            uri(&fx.gen_b, "unmapped/src/unmapped.c"),
            409,
            "mount_file_authorization_unavailable",
        ),
        (format!("{base_b}&repo=other"), 400, "bad_request"),
        (format!("{base_b}&root=/tmp/other"), 400, "bad_request"),
        (format!("{base_b}&mount=other"), 400, "bad_request"),
        (format!("{base_b}&project=other"), 400, "bad_request"),
        (format!("{base_b}&commit=HEAD"), 400, "bad_request"),
        (format!("{base_b}&revision=HEAD"), 400, "bad_request"),
        (format!("{base_b}&future=1"), 400, "bad_request"),
        (format!("{base_b}&limit=1&limit=2"), 400, "bad_request"),
        (format!("{base_b}&limit=0"), 400, "bad_request"),
        (format!("{base_b}&limit=101"), 400, "bad_request"),
        (format!("{base_b}&limit=%ZZ"), 400, "bad_request"),
        (
            uri(&fx.gen_b, "mount-one/../mount-two/src/same.c"),
            400,
            "bad_request",
        ),
        (
            uri(&fx.gen_b, "mount-one/src/missing.c"),
            404,
            "mount_file_uncaptured",
        ),
        (uri(&fx.gen_b, "mount-one2/src/same.c"), 404, "not_found"),
        (uri(&fx.gen_b, "loose.c"), 404, "not_found"),
    ] {
        let (status, _headers, error) = get_json(port_b, &request_uri);
        assert_eq!(status, expected_status, "{request_uri}: {error}");
        assert_typed_error(&error, expected_code, &forbidden);
    }
    let (status, headers, body) = raw_http(port_b, "HEAD", &uri(&fx.gen_b, "mount-one/src/same.c"));
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let (status, _headers, body) =
        raw_http(port_b, "POST", &uri(&fx.gen_b, "mount-one/src/same.c"));
    assert_eq!(status, 405);
    assert!(body.is_empty());

    for path in ["mount-one/src/same.c", "mount-two/src/same.c"] {
        let (status, _headers, error) = get_json(port_wrong, &uri(&fx.gen_b, path));
        assert_eq!(status, 409, "{path}: {error}");
        assert_typed_error(&error, "mount_file_authorization_unavailable", &forbidden);
    }
    let trace_after_rejections = fs::read_to_string(&trace_main).unwrap_or_default();
    assert!(
        trace_after_rejections.trim().is_empty(),
        "rejected mount-history requests must perform zero Git queries, got:\n{trace_after_rejections}"
    );
    let trace_wrong_after = fs::read_to_string(&trace_wrong).unwrap_or_default();
    assert!(
        trace_wrong_after.trim().is_empty(),
        "wrong-root/unmapped requests must perform zero Git queries, got:\n{trace_wrong_after}"
    );

    let searcher_a = Searcher::open_generation(&fx.workspace, &fx.index, &fx.gen_a).unwrap();
    let searcher_b = Searcher::open_generation(&fx.workspace, &fx.index, &fx.gen_b).unwrap();

    // Current B queries on server B, including default CORS header.
    let b_specs = [
        (
            "mount-one",
            "src/same.c",
            "shared/project",
            fx.commit_one_b.as_str(),
            fx.mount_one.as_path(),
            true,
        ),
        (
            "mount-one",
            LITERAL_PATH,
            "shared/project",
            fx.commit_one_b.as_str(),
            fx.mount_one.as_path(),
            false,
        ),
        (
            "mount-two",
            "src/same.c",
            "shared/project",
            fx.commit_two_b.as_str(),
            fx.mount_two.as_path(),
            false,
        ),
        (
            "a",
            "src/same.c",
            "shared/project",
            fx.commit_a_b.as_str(),
            fx.mount_a.as_path(),
            false,
        ),
        (
            "a2",
            "src/same.c",
            "shared/project",
            fx.commit_a2_b.as_str(),
            fx.mount_a2.as_path(),
            false,
        ),
        (
            "mount-same-a",
            "src/same.c",
            "same/oid",
            fx.same_commit.as_str(),
            fx.mount_same_a.as_path(),
            false,
        ),
        (
            "mount-same-b",
            "src/same.c",
            "same/oid",
            fx.same_commit.as_str(),
            fx.mount_same_b.as_path(),
            false,
        ),
    ];
    let mut b_bodies = Vec::new();
    for (mount, rel, project, commit, repo_root, origin) in b_specs {
        let workspace_path = format!("{mount}/{rel}");
        let (body, headers) = assert_mount_history_oracle(
            port_b,
            &searcher_b,
            &auth,
            &fx.gen_b,
            &workspace_path,
            mount,
            project,
            commit,
            rel,
            repo_root,
            FileHistoryOptions::default(),
            &forbidden,
            origin.then_some("http://localhost:5173"),
        );
        if origin {
            assert_eq!(
                header_value(&headers, "access-control-allow-origin"),
                Some("http://localhost:5173")
            );
        }
        b_bodies.push((workspace_path, body));
    }
    // Same-name projects and neighbor mounts stay distinct.
    assert_eq!(b_bodies[0].1["project_name"], b_bodies[2].1["project_name"]);
    assert_ne!(
        b_bodies[0].1["recorded_commit"],
        b_bodies[2].1["recorded_commit"]
    );
    assert_ne!(b_bodies[0].1["entries"], b_bodies[2].1["entries"]);
    assert_ne!(
        b_bodies[3].1["recorded_commit"],
        b_bodies[4].1["recorded_commit"]
    );
    // Same OID different checkout: same commit OID but distinct mount identity.
    assert_eq!(
        b_bodies[5].1["recorded_commit"],
        b_bodies[6].1["recorded_commit"]
    );
    assert_ne!(b_bodies[5].1["mount"], b_bodies[6].1["mount"]);
    // Literal Unicode/space/+/%2B workspace path preserved.
    assert_eq!(
        b_bodies[1].1["workspace_path"],
        format!("mount-one/{LITERAL_PATH}")
    );
    assert_eq!(b_bodies[1].1["repo_relative_path"], LITERAL_PATH);

    // Trace proof for the 7 positive mount-history queries on server B: one
    // rev-list each, no status/checkout/fetch/remote/live HEAD lookups.
    let trace_after_b = fs::read_to_string(&trace_main).unwrap();
    assert_eq!(
        command_count(&trace_after_b, "rev-list"),
        7,
        "{trace_after_b}"
    );
    assert_eq!(
        command_count(&trace_after_b, "status"),
        0,
        "{trace_after_b}"
    );
    assert_eq!(
        command_count(&trace_after_b, "checkout"),
        0,
        "{trace_after_b}"
    );
    assert_eq!(command_count(&trace_after_b, "fetch"), 0, "{trace_after_b}");
    assert!(!trace_after_b.to_ascii_lowercase().contains("git-remote-"));
    assert!(!trace_after_b.contains("rev-parse HEAD"));
    assert!(!trace_after_b.contains("rev-parse --verify HEAD"));

    // Existing #262 router contract comparison for A and B snapshots.
    let (status, body_262_b) =
        query_262_router(&fx.index, &fx.gen_b, "mount-one/src/same.c", auth.clone());
    assert_eq!(status, 200, "{body_262_b}");
    assert_eq!(body_262_b, b_bodies[0].1);
    let (status, body_262_a) =
        query_262_router(&fx.index, &fx.gen_a, "mount-one/src/same.c", auth.clone());
    assert_eq!(status, 200, "{body_262_a}");
    let (status, _headers, cli_a) = get_json(port_a, &uri(&fx.gen_a, "mount-one/src/same.c"));
    assert_eq!(status, 200, "{cli_a}");
    assert_eq!(body_262_a, cli_a);

    // Explicit retained snapshot A queries on server A (pin A, CURRENT B).
    let a_specs = [
        (
            "mount-one",
            "src/same.c",
            "shared/project",
            fx.commit_one_a.as_str(),
            fx.mount_one.as_path(),
        ),
        (
            "mount-one",
            LITERAL_PATH,
            "shared/project",
            fx.commit_one_a.as_str(),
            fx.mount_one.as_path(),
        ),
        (
            "mount-two",
            "src/same.c",
            "shared/project",
            fx.commit_two_a.as_str(),
            fx.mount_two.as_path(),
        ),
        (
            "a",
            "src/same.c",
            "shared/project",
            fx.commit_a_a.as_str(),
            fx.mount_a.as_path(),
        ),
        (
            "a2",
            "src/same.c",
            "shared/project",
            fx.commit_a2_a.as_str(),
            fx.mount_a2.as_path(),
        ),
    ];
    let mut a_bodies = Vec::new();
    for (mount, rel, project, commit, repo_root) in a_specs {
        let workspace_path = format!("{mount}/{rel}");
        let (body, _headers) = assert_mount_history_oracle(
            port_a,
            &searcher_a,
            &auth,
            &fx.gen_a,
            &workspace_path,
            mount,
            project,
            commit,
            rel,
            repo_root,
            FileHistoryOptions::default(),
            &forbidden,
            None,
        );
        a_bodies.push((workspace_path, body));
    }
    assert_ne!(
        a_bodies[0].1["recorded_commit"],
        b_bodies[0].1["recorded_commit"]
    );
    assert_ne!(a_bodies[0].1["entries"], b_bodies[0].1["entries"]);
    assert_ne!(
        a_bodies[2].1["recorded_commit"],
        b_bodies[2].1["recorded_commit"]
    );

    // Capabilities: explicitly registered mount-history route advertises only
    // features.mount_file_history=true plus its endpoint; server B preserves
    // existing opt-in flags, limits stay unchanged, and local roots are never
    // exposed.
    let (status, _headers, caps_a) = get_json(port_a, "/api/v1/capabilities");
    assert_eq!(status, 200, "{caps_a}");
    assert_eq!(caps_a["snapshot_id"], fx.gen_a);
    assert_eq!(caps_a["features"]["mount_file_history"], true);
    assert_eq!(caps_a["features"].as_object().unwrap().len(), 34);
    assert_eq!(caps_a["endpoints"].as_array().unwrap().len(), 36);
    assert!(caps_a["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|value| value == "/api/v1/file/mount-history"));
    assert_eq!(caps_a["limits"].as_object().unwrap().len(), 76);
    assert!(caps_a["limits"]
        .as_object()
        .unwrap()
        .keys()
        .all(|key| !key.contains("mount_history")));
    assert_no_path_leak(&caps_a, &forbidden);
    for forbidden_key in [
        "authorization",
        "authorized_mount_roots",
        "mount_history_roots",
        "repositories",
        "workspace_repositories",
    ] {
        assert!(caps_a.get(forbidden_key).is_none(), "{forbidden_key}");
    }

    let (status, _headers, caps_b) = get_json(port_b, "/api/v1/capabilities");
    assert_eq!(status, 200, "{caps_b}");
    assert_eq!(caps_b["snapshot_id"], fx.gen_b);
    assert_eq!(caps_b["features"]["file_history_pages"], true);
    assert_eq!(caps_b["features"]["directory_history_pages"], true);
    assert_eq!(caps_b["features"]["cors"], true);
    assert_eq!(caps_b["features"]["mount_file_history"], true);
    assert_eq!(caps_b["features"].as_object().unwrap().len(), 34);
    assert_eq!(caps_b["endpoints"].as_array().unwrap().len(), 36);
    assert!(caps_b["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|value| value == "/api/v1/file/mount-history"));
    assert_eq!(caps_b["limits"].as_object().unwrap().len(), 76);
    assert_eq!(caps_b["limits"], caps_a["limits"]);
    assert_no_path_leak(&caps_b, &forbidden);

    // Discovery/status surfaces never echo configured absolute mount roots.
    for port in [port_a, port_b] {
        let (status, _headers, workspace) = get_json(port, "/api/v1/workspace");
        assert_eq!(status, 200, "{workspace}");
        assert_no_path_leak(&workspace, &forbidden);
    }

    // Server B preserves existing paged-history opt-in routes (not disabled)
    // and the static fallback for non-API paths.
    for (route, path) in [
        ("/api/v1/file/history/pages", "mount-one/src/same.c"),
        ("/api/v1/directory/history/pages", "mount-one/src"),
    ] {
        let request_uri = format!(
            "{route}?snapshot_id={}&path={}&page_size=1",
            query_encode(&fx.gen_b),
            query_encode(path)
        );
        let (status, _headers, error) = get_json(port_b, &request_uri);
        assert_eq!(status, 409, "{route}: {error}");
        assert_ne!(error["code"], "file_history_pages_unavailable", "{route}");
        assert_ne!(
            error["code"], "directory_history_pages_unavailable",
            "{route}"
        );
        assert_no_path_leak(&error, &forbidden);
    }
    let (status, headers, body) = raw_http(port_b, "GET", "/spa/unknown/route");
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let content_type = header_value(&headers, "content-type").unwrap_or("");
    assert!(content_type.starts_with("text/html"), "{content_type:?}");
    assert!(String::from_utf8_lossy(&body).contains("mount-history-static-marker"));

    // Read-only fingerprint after A/B queries, while servers are still running.
    assert_eq!(tree_fingerprint(&fx.workspace), baseline_workspace);
    assert_eq!(tree_fingerprint(&fx.index), baseline_index);
    assert!(!fx.mount_one.join(".git").join("index.lock").exists());
    assert!(!fx.mount_two.join(".git").join("index.lock").exists());

    // Advance to C, dirty worktree, move HEAD and CURRENT while A/B servers run.
    write(
        &fx.mount_one,
        "src/same.c",
        "int shared_fn(void) { return 111; }\n",
    );
    write(
        &fx.mount_one,
        LITERAL_PATH,
        "int one_literal(void) { return 111; }\n",
    );
    write(
        &fx.mount_one,
        "src/added-in-c.c",
        "int c_only(void) { return 1; }\n",
    );
    let commit_one_c = commit_all(&fx.mount_one, "C mount-one edit and add file");
    write(
        &fx.mount_two,
        "src/same.c",
        "int shared_fn(void) { return 222; }\n",
    );
    let commit_two_c = commit_all(&fx.mount_two, "C mount-two edit same");
    write(&fx.mount_one, "dirty.txt", "untracked dirty worktree\n");
    write(
        &fx.mount_one,
        "src/same.c",
        "int dirty_uncommitted(void) { return 0; }\n",
    );
    let gen_c = build_generation(&fx.workspace, &fx.index);
    assert_ne!(gen_c, fx.gen_b);
    assert_eq!(current_generation(&fx.index), gen_c);
    let manifest_c = read_manifest(&fx.index, &gen_c);
    let mount_one_c_status = manifest_c["workspace_repositories"]["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["mount"] == "mount-one")
        .unwrap()["source_revision"]["status"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(mount_one_c_status, "dirty");
    assert_ne!(commit_one_c, fx.commit_one_b);
    assert_ne!(commit_two_c, fx.commit_two_b);

    let baseline_workspace_c = tree_fingerprint(&fx.workspace);
    let baseline_index_c = tree_fingerprint(&fx.index);
    let trace_before_c_final = fs::read_to_string(&trace_main).unwrap_or_default();
    let rev_list_before_c_final = command_count(&trace_before_c_final, "rev-list");

    // A and B fixed servers still return their exact original A/B responses
    // after C/dirty/HEAD/CURRENT movement.
    let (status, _headers, a_after) = get_json(port_a, &uri(&fx.gen_a, "mount-one/src/same.c"));
    assert_eq!(status, 200, "{a_after}");
    assert_eq!(a_after, a_bodies[0].1);
    assert_eq!(a_after["recorded_commit"], fx.commit_one_a);
    assert_ne!(a_after["recorded_commit"], commit_one_c);

    let (status, _headers, b_after) = get_json(
        port_b,
        &uri(&fx.gen_b, &format!("mount-one/{LITERAL_PATH}")),
    );
    assert_eq!(status, 200, "{b_after}");
    assert_eq!(b_after, b_bodies[1].1);
    assert_eq!(b_after["recorded_commit"], fx.commit_one_b);
    assert_ne!(b_after["recorded_commit"], commit_one_c);

    let (status, _headers, b_after_two) = get_json(port_b, &uri(&fx.gen_b, "mount-two/src/same.c"));
    assert_eq!(status, 200, "{b_after_two}");
    assert_eq!(b_after_two, b_bodies[2].1);
    assert_ne!(b_after_two["recorded_commit"], commit_two_c);

    // Wrong/old pins and C-only paths fail closed on fixed A/B servers, and
    // these negative requests perform zero Git queries.
    for (port, pin, path, expected_status, expected_code) in [
        (
            port_a,
            fx.gen_b.as_str(),
            "mount-one/src/same.c",
            409u16,
            "snapshot_mismatch",
        ),
        (
            port_b,
            fx.gen_a.as_str(),
            "mount-one/src/same.c",
            409,
            "snapshot_mismatch",
        ),
        (
            port_b,
            gen_c.as_str(),
            "mount-one/src/same.c",
            409,
            "snapshot_mismatch",
        ),
        (
            port_a,
            fx.gen_a.as_str(),
            "mount-one/src/added-in-c.c",
            404,
            "mount_file_uncaptured",
        ),
        (
            port_b,
            fx.gen_b.as_str(),
            "mount-one/src/added-in-c.c",
            404,
            "mount_file_uncaptured",
        ),
    ] {
        let (status, _headers, error) = get_json(port, &uri(pin, path));
        assert_eq!(status, expected_status, "{pin} {path}: {error}");
        assert_typed_error(&error, expected_code, &forbidden);
    }
    let trace_after_c = fs::read_to_string(&trace_main).unwrap_or_default();
    // #70/combined tests ran between the two snapshots; the two positive B
    // requeries above add exactly two more rev-lists, while all negative
    // checks add none.
    assert_eq!(
        command_count(&trace_after_c, "rev-list"),
        rev_list_before_c_final + 2,
        "{trace_after_c}"
    );
    assert_eq!(
        command_count(&trace_after_c, "status"),
        0,
        "{trace_after_c}"
    );
    assert_eq!(
        command_count(&trace_after_c, "checkout"),
        0,
        "{trace_after_c}"
    );
    assert_eq!(command_count(&trace_after_c, "fetch"), 0, "{trace_after_c}");
    assert!(!trace_after_c.to_ascii_lowercase().contains("git-remote-"));
    assert!(!trace_after_c.contains("rev-parse HEAD"));
    assert!(!trace_after_c.contains("rev-parse --verify HEAD"));

    // Fingerprints unchanged across the post-C query phase and after shutdown.
    assert_eq!(tree_fingerprint(&fx.workspace), baseline_workspace_c);
    assert_eq!(tree_fingerprint(&fx.index), baseline_index_c);
    assert!(!fx.mount_one.join(".git").join("index.lock").exists());
    assert!(!fx.mount_two.join(".git").join("index.lock").exists());
    drop(_server_a);
    drop(_server_b);
    drop(_server_wrong);
    assert_eq!(tree_fingerprint(&fx.workspace), baseline_workspace_c);
    assert_eq!(tree_fingerprint(&fx.index), baseline_index_c);
}
