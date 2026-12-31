//! Real CLI `xref index` + real TCP `xref serve` tests for #271 linked Git
//! worktrees: two relative linked-worktree mounts sharing one primary
//! common-dir/object store, fixed A/B/C pins, workspace/file/search HTTP,
//! standalone linked root, plain adjacent directory and opt-in mount history.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

const MOUNT_A: &str = "mount one 空格";
const MOUNT_B: &str = "mount 二 中文";
const VENDOR: &str = "vendor/non-git";
const SAME_PATH: &str = "src/same.c";
const UNICODE_PATH: &str = "src/中文 空格+a%b.c";
const KEEP_PATH: &str = "src/keep.c";
const GONE_PATH: &str = "src/gone.c";
const B_ONLY_PATH: &str = "src/b_only.c";
const UNTRACKED_PATH: &str = "src/untracked 空格.c";

const PRIMARY_INITIAL_SHA: &str = "b0ff8438d9fa098ed35ddbeedd593e8028bd470a";
const COMMIT_A_SHA: &str = "946044385502288fdc9688e3ab4842e25652c3d5";
const COMMIT_B_SHA: &str = "7436df54be2709b07d2418bd9e1ce45c92e28188";
const COMMIT_AB_SHA: &str = "a84d7a7757a7847b5e6ad8904ede49ca5cba6029";
const BLOB_A_SAME_SHA: &str = "41e6629587b653445885abddd31395179c55bf5b";
const BLOB_B_SAME_SHA: &str = "8246b3927a8594d50e1081644ac33bd2444d4f76";
const BLOB_AB_SAME_SHA: &str = "7b7e965dbd4a521e52d64459283637491ba3bd0e";

const A_SAME: &str =
    "int sentinel_alpha_a(void) { return 1; }\nint call_alpha(void) { return sentinel_alpha_a(); }\n";
const B_SAME: &str =
    "int sentinel_beta_a(void) { return 2; }\nint call_beta(void) { return sentinel_beta_a(); }\n";
const AB_SAME: &str =
    "int sentinel_alpha_b(void) { return 3; }\nint call_alpha_b(void) { return sentinel_alpha_b(); }\n";
const DIRTY_SAME: &str = "int sentinel_alpha_dirty(void) { return 4; }\n";
const UNTRACKED_CONTENT: &str = "int sentinel_untracked(void) { return 5; }\n";
const VENDOR_CONTENT: &str = "int sentinel_vendor(void) { return 6; }\n";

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

fn git(root: &Path, args: &[&str]) -> String {
    String::from_utf8_lossy(&git_output(root, args))
        .trim()
        .to_string()
}

fn commit_all(root: &Path, message: &str, timestamp: u64) -> String {
    git(root, &["add", "-A"]);
    let date = format!("{timestamp} +0000");
    git_with_env(
        root,
        &["commit", "-q", "-m", message],
        &[("GIT_AUTHOR_DATE", &date), ("GIT_COMMITTER_DATE", &date)],
    );
    git(root, &["rev-parse", "HEAD"])
}

struct LinkedFixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    primary: PathBuf,
    workspace: PathBuf,
    mount_a: PathBuf,
    mount_b: PathBuf,
    vendor: PathBuf,
    primary_initial: String,
    commit_a: String,
    commit_b: String,
}

impl LinkedFixture {
    fn advance_mount_a_to_b(&self) -> String {
        write(&self.mount_a, SAME_PATH, AB_SAME);
        fs::remove_file(self.mount_a.join(GONE_PATH)).unwrap();
        write(
            &self.mount_a,
            KEEP_PATH,
            "int keep_alpha_b(void) { return 13; }\n",
        );
        let commit = commit_all(&self.mount_a, "mount-a B", 1700000300);
        assert_eq!(commit, COMMIT_AB_SHA);
        assert!(git(
            &self.mount_a,
            &["status", "--porcelain=v1", "--untracked-files=all"]
        )
        .is_empty());
        commit
    }

    fn make_mount_a_dirty(&self) {
        write(&self.mount_a, SAME_PATH, DIRTY_SAME);
        fs::remove_file(self.mount_a.join(KEEP_PATH)).unwrap();
        write(&self.mount_a, UNTRACKED_PATH, UNTRACKED_CONTENT);
    }
}

fn fixture() -> LinkedFixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let primary = root.join("primary");
    let workspace = root.join("workspace");
    fs::create_dir_all(&primary).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    write(
        &workspace,
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="mount one 空格" revision="branch-b"/>
             <project name="shared/project" path="mount 二 中文" revision="branch-a"/>
             <project name="vendor/project" path="vendor/non-git"/>
           </manifest>"#,
    );
    write(
        &primary,
        SAME_PATH,
        "int shared_initial(void) { return 0; }\n",
    );
    write(
        &primary,
        KEEP_PATH,
        "int keep_initial(void) { return 0; }\n",
    );
    write(
        &primary,
        UNICODE_PATH,
        "int unicode_initial(void) { return 0; }\n",
    );
    git(
        &primary,
        &["init", "-q", "-b", "main", "--object-format=sha1"],
    );
    git(&primary, &["config", "user.name", "OpenXref Test"]);
    git(
        &primary,
        &["config", "user.email", "openxref-test@example.test"],
    );
    git(&primary, &["config", "core.autocrlf", "false"]);
    git(&primary, &["config", "commit.gpgsign", "false"]);
    let primary_initial = commit_all(&primary, "primary initial", 1700000000);
    assert_eq!(primary_initial, PRIMARY_INITIAL_SHA);

    let mount_a = workspace.join(MOUNT_A);
    let mount_b = workspace.join(MOUNT_B);
    git(
        &primary,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "branch-a",
            mount_a.to_str().unwrap(),
        ],
    );
    git(
        &primary,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "branch-b",
            mount_b.to_str().unwrap(),
        ],
    );
    write_bytes(&mount_a, SAME_PATH, A_SAME.as_bytes());
    write(
        &mount_a,
        UNICODE_PATH,
        "int unicode_alpha_a(void) { return 11; }\n",
    );
    write(
        &mount_a,
        GONE_PATH,
        "int gone_alpha(void) { return 111; }\n",
    );
    write(&mount_a, KEEP_PATH, "int keep_alpha(void) { return 12; }\n");
    let commit_a = commit_all(&mount_a, "mount-a A", 1700000100);
    assert_eq!(commit_a, COMMIT_A_SHA);

    write_bytes(&mount_b, SAME_PATH, B_SAME.as_bytes());
    write(
        &mount_b,
        UNICODE_PATH,
        "int unicode_beta_a(void) { return 22; }\n",
    );
    write(
        &mount_b,
        B_ONLY_PATH,
        "int beta_only(void) { return 222; }\n",
    );
    let commit_b = commit_all(&mount_b, "mount-b A", 1700000200);
    assert_eq!(commit_b, COMMIT_B_SHA);

    let vendor = workspace.join(VENDOR);
    write(&vendor, SAME_PATH, VENDOR_CONTENT);

    LinkedFixture {
        _tmp: tmp,
        root,
        primary,
        workspace,
        mount_a,
        mount_b,
        vendor,
        primary_initial,
        commit_a,
        commit_b,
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
    stream.set_read_timeout(Some(Duration::from_secs(20)))?;
    stream.set_write_timeout(Some(Duration::from_secs(20)))?;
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
    let headers_text = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid headers"))?;
    let status = headers_text
        .split("\r\n")
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid status line"))?;
    let mut chunked = false;
    let mut content_length = None;
    for line in headers_text.split("\r\n").skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim();
            if name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
            if name == "content-length" {
                content_length = value.parse::<usize>().ok();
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
    let value = serde_json::from_slice(&body)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    Ok((status, value))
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

struct Server(Option<Child>);
impl Drop for Server {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn start_server(binary: &str, args: &[String], port: u16, trace: Option<&Path>) -> Server {
    let mut command = Command::new(binary);
    command
        .arg("serve")
        .args(args)
        .args(["--bind", "127.0.0.1", "-p", &port.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(trace) = trace {
        command.env("GIT_TRACE", trace);
    }
    let child = command.spawn().expect("spawn xref serve");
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

fn start_server_pinned(
    binary: &str,
    index: &Path,
    root: &Path,
    snapshot: &str,
    extra: &[String],
    port: u16,
    trace: Option<&Path>,
) -> Server {
    let mut args = vec![
        "-i".to_string(),
        index.to_string_lossy().into_owned(),
        "-r".to_string(),
        root.to_string_lossy().into_owned(),
        "--snapshot".to_string(),
        snapshot.to_string(),
    ];
    args.extend(extra.iter().cloned());
    start_server(binary, &args, port, trace)
}

fn run_index(binary: &str, root: &Path, index: &Path, extra: &[&str]) -> (bool, String, Value) {
    run_index_inner(binary, root, index, extra, None)
}

fn run_index_traced(
    binary: &str,
    root: &Path,
    index: &Path,
    extra: &[&str],
    trace: &Path,
) -> (bool, String, Value) {
    run_index_inner(binary, root, index, extra, Some(trace))
}

fn run_index_inner(
    binary: &str,
    root: &Path,
    index: &Path,
    extra: &[&str],
    trace: Option<&Path>,
) -> (bool, String, Value) {
    let mut command = Command::new(binary);
    command
        .arg("index")
        .arg(root)
        .arg("-o")
        .arg(index)
        .arg("--json")
        .args(extra);
    if let Some(trace) = trace {
        command.env("GIT_TRACE", trace);
    }
    let output = command.output().expect("run xref index");
    if output.status.success() {
        let report = serde_json::from_slice(&output.stdout).expect("xref index --json output");
        (true, String::new(), report)
    } else {
        (
            false,
            String::from_utf8_lossy(&output.stderr).into_owned(),
            Value::Null,
        )
    }
}

fn current(index: &Path) -> String {
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn manifest_for(index: &Path) -> (String, Value) {
    let generation = current(index);
    let manifest = serde_json::from_slice(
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

fn repository_by_mount<'a>(workspace: &'a Value, mount: &str) -> &'a Value {
    workspace["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["mount"] == mount)
        .unwrap_or_else(|| panic!("missing mount {mount:?}"))
}

fn repository_mounts(workspace: &Value) -> Vec<&str> {
    workspace["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["mount"].as_str().unwrap())
        .collect()
}

fn file_lines(port: u16, path: &str, snapshot: &str) -> (u16, String) {
    let uri = format!(
        "/api/v1/file?path={}&start_line=0&end_line=20&snapshot_id={}",
        query_encode(path),
        query_encode(snapshot)
    );
    let (status, body) = http_get(port, &uri).unwrap();
    let lines = body["lines"]
        .as_array()
        .map(|lines| {
            lines
                .iter()
                .map(|line| line.as_str().unwrap_or(""))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    (status, lines)
}

fn search_paths(port: u16, query: &str, snapshot: &str) -> (u16, Vec<String>) {
    let uri = format!(
        "/api/v1/search?q={}&snapshot_id={}",
        query_encode(query),
        query_encode(snapshot)
    );
    let (status, body) = http_get(port, &uri).unwrap();
    let mut paths: Vec<String> = body["hits"]
        .as_array()
        .map(|hits| {
            hits.iter()
                .map(|hit| hit["path"].as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default();
    paths.sort();
    paths.dedup();
    (status, paths)
}

fn assert_no_leak(value: &Value, fx: &LinkedFixture) {
    let text = serde_json::to_string(value).unwrap();
    for forbidden in [
        fx.root.to_str().unwrap(),
        fx.primary.to_str().unwrap(),
        ".git/worktrees",
        "branch-a",
        "branch-b",
        "refs/heads/branch",
    ] {
        assert!(
            !text.contains(forbidden),
            "HTTP payload leaked forbidden {forbidden:?}: {text}"
        );
    }
}

fn assert_typed_snapshot_mismatch(body: &Value) {
    assert_eq!(body["code"], "snapshot_mismatch", "{body}");
    assert!(body.get("hits").is_none(), "{body}");
}

#[test]
fn cli_linked_worktree_mounts_http_ab_pins_content_metadata_and_dirty() {
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let index = fx.root.join("index-cli");
    let actions = ["--mount", MOUNT_A, "--mount", MOUNT_B];
    let (ok, stderr, report_a) = run_index(binary, &fx.workspace, &index, &actions);
    assert!(ok, "{stderr}");
    assert_eq!(report_a["noop"], false, "{report_a}");
    assert_eq!(report_a["files"], 8, "{report_a}");
    assert_eq!(
        report_a["selection"]["selected_mounts"],
        serde_json::json!([MOUNT_A, MOUNT_B])
    );
    let gen_a = current(&index);
    let (manifest_gen_a, manifest_a) = manifest_for(&index);
    assert_eq!(manifest_gen_a, gen_a);
    for (mount, commit, files) in [
        (MOUNT_A, fx.commit_a.as_str(), 4),
        (MOUNT_B, fx.commit_b.as_str(), 4),
    ] {
        let repo = manifest_a["workspace_repositories"]["repositories"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["mount"] == mount)
            .unwrap();
        assert_eq!(repo["name"], "shared/project");
        assert_eq!(repo["files"], files);
        assert_eq!(repo["source_revision"]["kind"], "git");
        assert_eq!(repo["source_revision"]["status"], "clean");
        assert_eq!(repo["source_revision"]["commit"], commit);
        assert_eq!(repo["source_revision"]["observed_head"], commit);
        assert_eq!(repo["source_revision"]["dirty"], false);
        assert_eq!(repo["source_revision"]["capture"]["captured_files"], files);
        assert_eq!(
            repo["source_revision"]["capture"]["matched_head_blobs"],
            files
        );
    }
    assert_ne!(
        manifest_a["workspace_repositories"]["repositories"][0]["source_revision"]["capture"]
            ["source_fingerprint"],
        manifest_a["workspace_repositories"]["repositories"][1]["source_revision"]["capture"]
            ["source_fingerprint"]
    );
    assert_no_leak(&manifest_a["workspace_repositories"], &fx);

    let port_a = free_port();
    let server_a = start_server_pinned(binary, &index, &fx.workspace, &gen_a, &[], port_a, None);
    let (status, workspace_a) =
        http_get(port_a, &format!("/api/v1/workspace?snapshot_id={gen_a}")).unwrap();
    assert_eq!(status, 200, "{workspace_a}");
    assert_eq!(workspace_a["snapshot_id"], gen_a.as_str());
    assert_eq!(repository_mounts(&workspace_a), vec![MOUNT_A, MOUNT_B]);
    assert_eq!(
        workspace_a["selection"]["selected_mounts"],
        serde_json::json!([MOUNT_A, MOUNT_B])
    );
    assert_eq!(workspace_a["selection"]["captured_files"], 8);
    for (mount, commit) in [
        (MOUNT_A, fx.commit_a.as_str()),
        (MOUNT_B, fx.commit_b.as_str()),
    ] {
        let repo = repository_by_mount(&workspace_a, mount);
        assert_eq!(repo["name"], "shared/project");
        assert_eq!(repo["files"], 4);
        assert_eq!(repo["revision"], commit);
        assert_eq!(repo["revision_status"], "clean");
        assert_eq!(repo["observed_head"], commit);
        assert_eq!(repo["dirty"], false);
        assert_eq!(repo["source_revision"]["status"], "clean");
        assert_eq!(repo["source_revision"]["commit"], commit);
        assert_eq!(repo["source_revision"]["observed_head"], commit);
        assert_eq!(repo["source_revision"]["dirty"], false);
        assert_eq!(
            repo["source_revision"]["capture"]["source_fingerprint"]
                .as_str()
                .unwrap()
                .len(),
            64
        );
    }
    assert_ne!(
        repository_by_mount(&workspace_a, MOUNT_A)["source_revision"]["capture"]
            ["source_fingerprint"],
        repository_by_mount(&workspace_a, MOUNT_B)["source_revision"]["capture"]
            ["source_fingerprint"]
    );
    assert_no_leak(&workspace_a, &fx);

    // Same relative path name must not cross mounts; literal spaces/Unicode/+%
    // path works through real HTTP; search stays mount-prefixed and isolated.
    let (status, a_lines) = file_lines(port_a, &format!("{MOUNT_A}/{SAME_PATH}"), &gen_a);
    assert_eq!(status, 200);
    assert!(a_lines.contains("sentinel_alpha_a"), "{a_lines}");
    assert!(!a_lines.contains("sentinel_beta"), "{a_lines}");
    let (status, b_lines) = file_lines(port_a, &format!("{MOUNT_B}/{SAME_PATH}"), &gen_a);
    assert_eq!(status, 200);
    assert!(b_lines.contains("sentinel_beta_a"), "{b_lines}");
    assert!(!b_lines.contains("sentinel_alpha"), "{b_lines}");
    let (status, ua_lines) = file_lines(port_a, &format!("{MOUNT_A}/{UNICODE_PATH}"), &gen_a);
    assert_eq!(status, 200);
    assert!(ua_lines.contains("unicode_alpha_a"), "{ua_lines}");
    let (status, ub_lines) = file_lines(port_a, &format!("{MOUNT_B}/{UNICODE_PATH}"), &gen_a);
    assert_eq!(status, 200);
    assert!(ub_lines.contains("unicode_beta_a"), "{ub_lines}");
    let (status, gone_lines) = file_lines(port_a, &format!("{MOUNT_A}/{GONE_PATH}"), &gen_a);
    assert_eq!(status, 200);
    assert!(gone_lines.contains("gone_alpha"), "{gone_lines}");
    let (status, _) = file_lines(port_a, &format!("{VENDOR}/{SAME_PATH}"), &gen_a);
    assert_eq!(status, 404, "unselected mount must not be readable");

    for (query, expected_path) in [
        ("sentinel_alpha_a", format!("{MOUNT_A}/{SAME_PATH}")),
        ("sentinel_beta_a", format!("{MOUNT_B}/{SAME_PATH}")),
        ("unicode_alpha_a", format!("{MOUNT_A}/{UNICODE_PATH}")),
        ("unicode_beta_a", format!("{MOUNT_B}/{UNICODE_PATH}")),
        ("gone_alpha", format!("{MOUNT_A}/{GONE_PATH}")),
    ] {
        let (status, hits) = search_paths(port_a, query, &gen_a);
        assert_eq!(status, 200, "{query}: {hits:?}");
        assert_eq!(hits, vec![expected_path], "{query}: {hits:?}");
    }
    let (status, hits) = search_paths(port_a, "sentinel_vendor", &gen_a);
    assert_eq!(status, 200);
    assert!(hits.is_empty(), "{hits:?}");

    let (status, body) = http_get(
        port_a,
        &format!(
            "/api/v1/file?path={}&start_line=0&end_line=20&snapshot_id=wrong-pin",
            query_encode(&format!("{MOUNT_A}/{SAME_PATH}"))
        ),
    )
    .unwrap();
    assert_eq!(status, 409, "{body}");
    assert_typed_snapshot_mismatch(&body);
    let (status, body) = http_get(
        port_a,
        &format!(
            "/api/v1/search?q={}&snapshot_id=wrong-pin",
            query_encode("sentinel_alpha_a")
        ),
    )
    .unwrap();
    assert_eq!(status, 409, "{body}");
    assert_typed_snapshot_mismatch(&body);

    // Snapshot B: branch-a moves with a modify + tracked delete; mount B and
    // the already-running pinned A server remain fixed.
    let commit_ab = fx.advance_mount_a_to_b();
    assert_eq!(commit_ab, COMMIT_AB_SHA);
    assert_eq!(
        git(
            &fx.mount_a,
            &["rev-parse", &format!("{commit_ab}:{SAME_PATH}")]
        ),
        BLOB_AB_SAME_SHA
    );
    let capture_trace = fx.root.join("index-capture-trace.log");
    let (ok, stderr, report_b) =
        run_index_traced(binary, &fx.workspace, &index, &actions, &capture_trace);
    assert!(ok, "{stderr}");
    assert_eq!(report_b["noop"], false, "{report_b}");
    assert_eq!(report_b["files"], 7, "{report_b}");
    let capture_trace_text = fs::read_to_string(&capture_trace).unwrap();
    let capture_commands = builtin_commands(&capture_trace_text);
    for expected in ["rev-parse", "status", "ls-tree"] {
        assert!(
            capture_commands.iter().any(|cmd| cmd == expected),
            "capture trace missing {expected}: {capture_trace_text}"
        );
    }
    for forbidden in [
        "fetch",
        "pull",
        "push",
        "reset",
        "checkout",
        "switch",
        "restore",
        "commit",
        "add",
        "worktree",
        "stash",
        "clean",
        "gc",
        "prune",
        "repack",
        "pack-objects",
    ] {
        assert!(
            !capture_commands.iter().any(|cmd| cmd == forbidden),
            "capture ran forbidden git {forbidden}:\n{capture_trace_text}"
        );
    }
    let gen_b = current(&index);
    assert_ne!(gen_a, gen_b);
    let (_, manifest_b) = manifest_for(&index);
    let repo_a_b = manifest_b["workspace_repositories"]["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["mount"] == MOUNT_A)
        .unwrap();
    let repo_b_b = manifest_b["workspace_repositories"]["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["mount"] == MOUNT_B)
        .unwrap();
    assert_eq!(repo_a_b["files"], 3);
    assert_eq!(repo_a_b["source_revision"]["status"], "clean");
    assert_eq!(repo_a_b["source_revision"]["commit"], commit_ab.as_str());
    assert_eq!(repo_b_b["source_revision"]["status"], "clean");
    assert_eq!(repo_b_b["source_revision"]["commit"], fx.commit_b.as_str());
    assert_no_leak(&manifest_b["workspace_repositories"], &fx);

    let port_b = free_port();
    let server_b = start_server_pinned(binary, &index, &fx.workspace, &gen_b, &[], port_b, None);
    let (status, workspace_b) =
        http_get(port_b, &format!("/api/v1/workspace?snapshot_id={gen_b}")).unwrap();
    assert_eq!(status, 200, "{workspace_b}");
    assert_eq!(
        repository_by_mount(&workspace_b, MOUNT_A)["revision"],
        commit_ab.as_str()
    );
    assert_eq!(repository_by_mount(&workspace_b, MOUNT_A)["files"], 3);
    assert_eq!(
        repository_by_mount(&workspace_b, MOUNT_B)["revision"],
        fx.commit_b.as_str()
    );
    assert_no_leak(&workspace_b, &fx);

    let (status, a_lines_b) = file_lines(port_b, &format!("{MOUNT_A}/{SAME_PATH}"), &gen_b);
    assert_eq!(status, 200);
    assert!(a_lines_b.contains("sentinel_alpha_b"), "{a_lines_b}");
    assert!(!a_lines_b.contains("sentinel_alpha_a"), "{a_lines_b}");
    let (status, _) = file_lines(port_b, &format!("{MOUNT_A}/{GONE_PATH}"), &gen_b);
    assert_eq!(
        status, 404,
        "deleted tracked file must be absent from snapshot B"
    );
    let (status, b_lines_b) = file_lines(port_b, &format!("{MOUNT_B}/{SAME_PATH}"), &gen_b);
    assert_eq!(status, 200);
    assert!(b_lines_b.contains("sentinel_beta_a"), "{b_lines_b}");
    let (status, hits) = search_paths(port_b, "sentinel_alpha_b", &gen_b);
    assert_eq!(status, 200);
    assert_eq!(hits, vec![format!("{MOUNT_A}/{SAME_PATH}")]);
    let (status, hits) = search_paths(port_b, "sentinel_alpha_a", &gen_b);
    assert_eq!(status, 200);
    assert!(hits.is_empty(), "{hits:?}");
    let (status, hits) = search_paths(port_b, "gone_alpha", &gen_b);
    assert_eq!(status, 200);
    assert!(hits.is_empty(), "{hits:?}");
    let (status, hits) = search_paths(port_b, "sentinel_beta_a", &gen_b);
    assert_eq!(status, 200);
    assert_eq!(hits, vec![format!("{MOUNT_B}/{SAME_PATH}")]);
    // Old A server did not follow CURRENT -> B.
    let (status, still_workspace_a) =
        http_get(port_a, &format!("/api/v1/workspace?snapshot_id={gen_a}")).unwrap();
    assert_eq!(status, 200);
    assert_eq!(
        still_workspace_a, workspace_a,
        "pinned A metadata must not drift"
    );
    let (status, still_a_lines) = file_lines(port_a, &format!("{MOUNT_A}/{SAME_PATH}"), &gen_a);
    assert_eq!(status, 200);
    assert!(
        still_a_lines.contains("sentinel_alpha_a"),
        "{still_a_lines}"
    );
    let (status, still_gone) = file_lines(port_a, &format!("{MOUNT_A}/{GONE_PATH}"), &gen_a);
    assert_eq!(status, 200);
    assert!(still_gone.contains("gone_alpha"), "{still_gone}");
    let (status, still_hits) = search_paths(port_a, "gone_alpha", &gen_a);
    assert_eq!(status, 200);
    assert_eq!(still_hits, vec![format!("{MOUNT_A}/{GONE_PATH}")]);
    let (status, body) =
        http_get(port_a, &format!("/api/v1/workspace?snapshot_id={gen_b}")).unwrap();
    assert_eq!(status, 409, "{body}");
    assert_typed_snapshot_mismatch(&body);
    let (status, body) =
        http_get(port_b, &format!("/api/v1/workspace?snapshot_id={gen_a}")).unwrap();
    assert_eq!(status, 409, "{body}");
    assert_typed_snapshot_mismatch(&body);

    // Snapshot C: dirty A (modified/deleted tracked + untracked file),
    // clean B, fixed A/B pins remain unchanged.
    fx.make_mount_a_dirty();
    let (ok, stderr, report_c) = run_index(binary, &fx.workspace, &index, &actions);
    assert!(ok, "{stderr}");
    assert_eq!(report_c["noop"], false, "{report_c}");
    let gen_c = current(&index);
    assert_ne!(gen_c, gen_b);
    let (status, workspace_c) =
        http_get(port_a, &format!("/api/v1/workspace?snapshot_id={gen_c}")).unwrap();
    assert_eq!(status, 409, "{workspace_c}");
    let port_c = free_port();
    let _server_c = start_server_pinned(binary, &index, &fx.workspace, &gen_c, &[], port_c, None);
    let (status, workspace_c) =
        http_get(port_c, &format!("/api/v1/workspace?snapshot_id={gen_c}")).unwrap();
    assert_eq!(status, 200, "{workspace_c}");
    let dirty_a = repository_by_mount(&workspace_c, MOUNT_A);
    assert_eq!(dirty_a["revision"], "unknown");
    assert_eq!(dirty_a["revision_status"], "dirty");
    assert!(dirty_a["revision"].as_str() == Some("unknown"));
    assert!(dirty_a["source_revision"]["commit"].is_null());
    assert_eq!(dirty_a["source_revision"]["status"], "dirty");
    assert_eq!(
        dirty_a["source_revision"]["observed_head"],
        commit_ab.as_str()
    );
    assert_eq!(dirty_a["source_revision"]["dirty"], true);
    assert_eq!(dirty_a["observed_head"], commit_ab.as_str());
    assert_eq!(dirty_a["dirty"], true);
    assert_eq!(dirty_a["files"], 3);
    assert_eq!(
        repository_by_mount(&workspace_c, MOUNT_B)["revision"],
        fx.commit_b.as_str()
    );
    assert_eq!(
        repository_by_mount(&workspace_c, MOUNT_B)["revision_status"],
        "clean"
    );

    // HTTP still serves captured dirty bytes and untracked captured file in
    // the fixed C generation without claiming an exact commit.
    let (status, dirty_lines) = file_lines(port_c, &format!("{MOUNT_A}/{SAME_PATH}"), &gen_c);
    assert_eq!(status, 200);
    assert!(
        dirty_lines.contains("sentinel_alpha_dirty"),
        "{dirty_lines}"
    );
    let (status, untracked_lines) =
        file_lines(port_c, &format!("{MOUNT_A}/{UNTRACKED_PATH}"), &gen_c);
    assert_eq!(status, 200);
    assert!(
        untracked_lines.contains("sentinel_untracked"),
        "{untracked_lines}"
    );
    let (status, _) = file_lines(port_c, &format!("{MOUNT_A}/{KEEP_PATH}"), &gen_c);
    assert_eq!(
        status, 404,
        "deleted tracked file must be absent from dirty capture"
    );
    let (status, hits) = search_paths(port_c, "sentinel_untracked", &gen_c);
    assert_eq!(status, 200);
    assert_eq!(hits, vec![format!("{MOUNT_A}/{UNTRACKED_PATH}")]);

    // Re-pin old A and B: metadata/content preserved after C/current changes.
    let (status, workspace_a_after_c) =
        http_get(port_a, &format!("/api/v1/workspace?snapshot_id={gen_a}")).unwrap();
    assert_eq!(status, 200);
    assert_eq!(
        workspace_a_after_c, workspace_a,
        "pinned A metadata must stay fixed after C"
    );
    let (status, workspace_b_after_c) =
        http_get(port_b, &format!("/api/v1/workspace?snapshot_id={gen_b}")).unwrap();
    assert_eq!(status, 200);
    assert_eq!(
        workspace_b_after_c, workspace_b,
        "pinned B metadata must stay fixed after C"
    );
    let (status, a_after_c) = file_lines(port_a, &format!("{MOUNT_A}/{SAME_PATH}"), &gen_a);
    assert_eq!(status, 200);
    assert!(a_after_c.contains("sentinel_alpha_a"), "{a_after_c}");
    let (status, b_after_c) = file_lines(port_b, &format!("{MOUNT_A}/{SAME_PATH}"), &gen_b);
    assert_eq!(status, 200);
    assert!(b_after_c.contains("sentinel_alpha_b"), "{b_after_c}");
    let (status, body) =
        http_get(port_c, &format!("/api/v1/workspace?snapshot_id={gen_a}")).unwrap();
    assert_eq!(status, 409, "{body}");
    assert_typed_snapshot_mismatch(&body);
    assert_eq!(git(&fx.mount_a, &["rev-parse", "HEAD"]), commit_ab);
    assert_eq!(git(&fx.mount_b, &["rev-parse", "HEAD"]), fx.commit_b);
    assert_eq!(git(&fx.mount_a, &["rev-parse", "branch-b"]), fx.commit_b);
    drop(server_a);
    drop(server_b);
}

#[test]
fn cli_full_workspace_plain_adjacent_and_standalone_linked_root_http() {
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");

    // Full manifest workspace captures both linked mounts + adjacent no-Git
    // vendor mount simultaneously (no --mount selector).
    let full_index = fx.root.join("index-full");
    let (ok, stderr, report) = run_index(binary, &fx.workspace, &full_index, &[]);
    assert!(ok, "{stderr}");
    assert_eq!(report["files"], 9, "{report}");
    assert!(report["selection"].is_null(), "{report}");
    let gen_full = current(&full_index);
    let port_full = free_port();
    let _server_full = start_server_pinned(
        binary,
        &full_index,
        &fx.workspace,
        &gen_full,
        &[],
        port_full,
        None,
    );
    let (status, workspace) = http_get(
        port_full,
        &format!("/api/v1/workspace?snapshot_id={gen_full}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{workspace}");
    assert_eq!(
        repository_mounts(&workspace),
        vec![MOUNT_A, MOUNT_B, VENDOR]
    );
    assert!(workspace["selection"].is_null());
    assert_eq!(
        repository_by_mount(&workspace, MOUNT_A)["revision"],
        fx.commit_a.as_str()
    );
    assert_eq!(
        repository_by_mount(&workspace, MOUNT_B)["revision"],
        fx.commit_b.as_str()
    );
    let vendor = repository_by_mount(&workspace, VENDOR);
    assert_eq!(vendor["name"], "vendor/project");
    assert_eq!(vendor["files"], 1);
    assert_eq!(vendor["revision"], "unknown");
    assert_eq!(vendor["revision_status"], "unknown");
    assert!(vendor["source_revision"]["commit"].is_null());
    assert!(vendor["source_revision"]["observed_head"].is_null());
    assert!(vendor["source_revision"]["dirty"].is_null());
    assert_eq!(vendor["source_revision"]["kind"], "directory");
    assert_eq!(vendor["source_revision"]["status"], "unknown");
    assert_no_leak(&workspace, &fx);
    let (status, vendor_lines) = file_lines(port_full, &format!("{VENDOR}/{SAME_PATH}"), &gen_full);
    assert_eq!(status, 200);
    assert!(vendor_lines.contains("sentinel_vendor"), "{vendor_lines}");
    let (status, hits) = search_paths(port_full, "sentinel_vendor", &gen_full);
    assert_eq!(status, 200);
    assert_eq!(hits, vec![format!("{VENDOR}/{SAME_PATH}")]);
    let (status, a_lines) = file_lines(port_full, &format!("{MOUNT_A}/{SAME_PATH}"), &gen_full);
    assert_eq!(status, 200);
    assert!(a_lines.contains("sentinel_alpha_a"), "{a_lines}");
    let (status, b_lines) = file_lines(port_full, &format!("{MOUNT_B}/{SAME_PATH}"), &gen_full);
    assert_eq!(status, 200);
    assert!(b_lines.contains("sentinel_beta_a"), "{b_lines}");

    // Standalone linked worktree root direct capture/HTTP: top-level actual
    // commit, no workspace mount block, files searched relative to linked root.
    let standalone_index = fx.root.join("index-standalone");
    let (ok, stderr, standalone_report) = run_index(binary, &fx.mount_a, &standalone_index, &[]);
    assert!(ok, "{stderr}");
    assert_eq!(standalone_report["files"], 4, "{standalone_report}");
    let gen_standalone = current(&standalone_index);
    let port_standalone = free_port();
    let _server_standalone = start_server_pinned(
        binary,
        &standalone_index,
        &fx.mount_a,
        &gen_standalone,
        &[],
        port_standalone,
        None,
    );
    let (status, workspace_standalone) = http_get(
        port_standalone,
        &format!("/api/v1/workspace?snapshot_id={gen_standalone}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{workspace_standalone}");
    let standalone_source = &workspace_standalone["source_revision"];
    assert_eq!(standalone_source["kind"], "git");
    assert_eq!(standalone_source["status"], "clean");
    assert_eq!(standalone_source["commit"], fx.commit_a.as_str());
    assert_eq!(standalone_source["observed_head"], fx.commit_a.as_str());
    assert_eq!(standalone_source["dirty"], false);
    assert_eq!(standalone_source["capture"]["captured_files"], 4);
    assert_eq!(standalone_source["capture"]["matched_head_blobs"], 4);
    assert!(workspace_standalone["repositories"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(workspace_standalone["selection"].is_null());
    assert_no_leak(&workspace_standalone, &fx);
    let (status, lines) = file_lines(port_standalone, SAME_PATH, &gen_standalone);
    assert_eq!(status, 200);
    assert!(lines.contains("sentinel_alpha_a"), "{lines}");
    let (status, unicode_lines) = file_lines(port_standalone, UNICODE_PATH, &gen_standalone);
    assert_eq!(status, 200);
    assert!(unicode_lines.contains("unicode_alpha_a"), "{unicode_lines}");
    let (status, hits) = search_paths(port_standalone, "sentinel_alpha_a", &gen_standalone);
    assert_eq!(status, 200);
    assert_eq!(hits, vec![SAME_PATH.to_string()]);
    let (status, gone_lines) = file_lines(port_standalone, GONE_PATH, &gen_standalone);
    assert_eq!(status, 200);
    assert!(gone_lines.contains("gone_alpha"), "{gone_lines}");

    // Ordinary no-Git adjacent directory captured directly: directory unknown.
    let plain_index = fx.root.join("index-plain");
    let (ok, stderr, plain_report) = run_index(binary, &fx.vendor, &plain_index, &[]);
    assert!(ok, "{stderr}");
    assert_eq!(plain_report["files"], 1, "{plain_report}");
    let gen_plain = current(&plain_index);
    let port_plain = free_port();
    let _server_plain = start_server_pinned(
        binary,
        &plain_index,
        &fx.vendor,
        &gen_plain,
        &[],
        port_plain,
        None,
    );
    let (status, workspace_plain) = http_get(
        port_plain,
        &format!("/api/v1/workspace?snapshot_id={gen_plain}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{workspace_plain}");
    let plain_source = &workspace_plain["source_revision"];
    assert_eq!(plain_source["kind"], "directory");
    assert_eq!(plain_source["status"], "unknown");
    assert!(plain_source["commit"].is_null());
    assert!(plain_source["observed_head"].is_null());
    assert!(plain_source["dirty"].is_null());
    let (status, lines) = file_lines(port_plain, SAME_PATH, &gen_plain);
    assert_eq!(status, 200);
    assert!(lines.contains("sentinel_vendor"), "{lines}");
    let (status, hits) = search_paths(port_plain, "sentinel_vendor", &gen_plain);
    assert_eq!(status, 200);
    assert_eq!(hits, vec![SAME_PATH.to_string()]);

    // Public temporary copy with deliberately missing/garbage worktree gitdir:
    // CLI capture continues, HTTP reports honest unknown (no primary commit),
    // leaks no host path and leaves the copied source/gitfiles untouched.
    let copy_ws = fx.root.join("broken copy workspace 空格");
    fs::create_dir_all(&copy_ws).unwrap();
    write(
        &copy_ws,
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="broken-missing"/>
             <project name="shared/project" path="broken-garbage"/>
             <project name="vendor/project" path="plain-no-git"/>
           </manifest>"#,
    );
    for (dest, content) in [
        ("broken-missing", A_SAME.as_bytes()),
        ("broken-garbage", B_SAME.as_bytes()),
        ("plain-no-git", VENDOR_CONTENT.as_bytes()),
    ] {
        write_bytes(&copy_ws, &format!("{dest}/{SAME_PATH}"), content);
    }
    let missing_gitdir = copy_ws.join("missing-worktree-gitdir");
    assert!(!missing_gitdir.exists());
    write(
        &copy_ws,
        "broken-missing/.git",
        &format!("gitdir: {}\n", missing_gitdir.to_string_lossy()),
    );
    write(&copy_ws, "broken-garbage/.git", "not a gitdir\n");
    let before_copy = tree_fingerprint(&copy_ws);
    let copy_index = fx.root.join("index-broken-copy");
    let copy_trace = fx.root.join("index-broken-trace.log");
    let (ok, stderr, copy_report) =
        run_index_traced(binary, &copy_ws, &copy_index, &[], &copy_trace);
    assert!(ok, "{stderr}");
    assert_eq!(copy_report["files"], 3, "{copy_report}");
    assert_eq!(tree_fingerprint(&copy_ws), before_copy);
    let copy_trace_text = fs::read_to_string(&copy_trace).unwrap();
    let copy_commands = builtin_commands(&copy_trace_text);
    assert!(copy_commands.iter().any(|cmd| cmd == "rev-parse"));
    for forbidden in [
        "fetch",
        "pull",
        "push",
        "reset",
        "checkout",
        "switch",
        "restore",
        "commit",
        "add",
        "worktree",
        "stash",
        "clean",
        "gc",
        "prune",
        "repack",
        "pack-objects",
    ] {
        assert!(
            !copy_commands.iter().any(|cmd| cmd == forbidden),
            "broken-copy capture ran forbidden git {forbidden}:\n{copy_trace_text}"
        );
    }
    let gen_copy = current(&copy_index);
    let port_copy = free_port();
    let _server_copy = start_server_pinned(
        binary,
        &copy_index,
        &copy_ws,
        &gen_copy,
        &[],
        port_copy,
        None,
    );
    let (status, workspace_copy) = http_get(
        port_copy,
        &format!("/api/v1/workspace?snapshot_id={gen_copy}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{workspace_copy}");
    assert_eq!(
        repository_mounts(&workspace_copy),
        vec!["broken-garbage", "broken-missing", "plain-no-git"]
    );
    for mount in ["broken-missing", "broken-garbage"] {
        let repo = repository_by_mount(&workspace_copy, mount);
        assert_eq!(repo["name"], "shared/project");
        assert_eq!(repo["files"], 1);
        assert_eq!(repo["revision"], "unknown");
        assert_eq!(repo["revision_status"], "unknown");
        assert!(repo["observed_head"].is_null());
        assert!(repo["dirty"].is_null());
        assert_eq!(repo["source_revision"]["kind"], "unknown");
        assert_eq!(repo["source_revision"]["status"], "unknown");
        assert!(repo["source_revision"]["commit"].is_null());
        assert!(repo["source_revision"]["observed_head"].is_null());
        assert!(repo["source_revision"]["dirty"].is_null());
        assert!(repo["source_revision"]["reason"]
            .as_str()
            .unwrap()
            .contains("could not be verified as a Git work tree root"));
    }
    let plain_copy = repository_by_mount(&workspace_copy, "plain-no-git");
    assert_eq!(plain_copy["name"], "vendor/project");
    assert_eq!(plain_copy["source_revision"]["kind"], "directory");
    assert_eq!(plain_copy["source_revision"]["status"], "unknown");
    assert!(plain_copy["source_revision"]["commit"].is_null());
    assert!(plain_copy["source_revision"]["observed_head"].is_null());
    assert_no_leak(&workspace_copy, &fx);
    let copy_text = serde_json::to_string(&workspace_copy).unwrap();
    for forbidden in [
        missing_gitdir.to_str().unwrap(),
        fx.primary_initial.as_str(),
        fx.commit_a.as_str(),
        fx.commit_b.as_str(),
    ] {
        assert!(
            !copy_text.contains(forbidden),
            "broken-copy HTTP leaked/inherited {forbidden:?}: {copy_text}"
        );
    }
    let (status, broken_lines) =
        file_lines(port_copy, &format!("broken-missing/{SAME_PATH}"), &gen_copy);
    assert_eq!(status, 200);
    assert!(broken_lines.contains("sentinel_alpha_a"), "{broken_lines}");
    let (status, hits) = search_paths(port_copy, "sentinel_alpha_a", &gen_copy);
    assert_eq!(status, 200);
    assert_eq!(hits, vec![format!("broken-missing/{SAME_PATH}")]);
    assert_ne!(fx.primary_initial, fx.commit_a);
    assert_ne!(BLOB_A_SAME_SHA, BLOB_B_SAME_SHA);
}

#[test]
fn cli_mount_history_linked_worktree_old_pin_root_binding_and_wrong_root() {
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let index = fx.root.join("index-history-cli");
    let actions = ["--mount", MOUNT_A, "--mount", MOUNT_B];
    let (ok, stderr, _) = run_index(binary, &fx.workspace, &index, &actions);
    assert!(ok, "{stderr}");
    let gen_a = current(&index);
    let commit_ab = fx.advance_mount_a_to_b();
    let (ok, stderr, _) = run_index(binary, &fx.workspace, &index, &actions);
    assert!(ok, "{stderr}");
    let gen_b = current(&index);
    assert_ne!(gen_a, gen_b);
    assert_eq!(commit_ab, COMMIT_AB_SHA);
    assert_eq!(
        git(
            &fx.mount_a,
            &["rev-parse", &format!("{commit_ab}:{SAME_PATH}")]
        ),
        BLOB_AB_SAME_SHA
    );

    // Same-OID alternate checkout at another canonical root (clone detached
    // at old A commit): identical commit/blob, different root.
    let alternate = fx.root.join("alternate same oid 空格");
    let primary_arg = fx.primary.to_string_lossy().into_owned();
    let alternate_arg = alternate.to_string_lossy().into_owned();
    git(&fx.root, &["clone", "-q", &primary_arg, &alternate_arg]);
    git(&alternate, &["config", "core.autocrlf", "false"]);
    git(&alternate, &["reset", "--hard", "-q", "HEAD"]);
    git(&alternate, &["checkout", "-q", "--detach", &fx.commit_a]);
    assert_eq!(git(&alternate, &["rev-parse", "HEAD"]), fx.commit_a);
    assert_eq!(
        git(&alternate, &["rev-parse", &format!("HEAD:{SAME_PATH}")]),
        BLOB_A_SAME_SHA
    );
    assert_eq!(
        git(&alternate, &["show", &format!("HEAD:{SAME_PATH}")]) + "\n",
        A_SAME
    );

    let trace_a = fx.root.join("trace-a.log");
    let trace_wrong = fx.root.join("trace-wrong.log");
    let auth_specs = vec![
        format!("{MOUNT_A}={}", fx.mount_a.to_string_lossy()),
        format!("{MOUNT_B}={}", fx.mount_b.to_string_lossy()),
    ];
    let mut extra_a = Vec::new();
    for spec in &auth_specs {
        extra_a.push("--mount-history-root".to_string());
        extra_a.push(spec.clone());
    }
    let port_a = free_port();
    let _server_a = start_server_pinned(
        binary,
        &index,
        &fx.workspace,
        &gen_a,
        &extra_a,
        port_a,
        Some(&trace_a),
    );

    let wrong_extra = vec![
        "--mount-history-root".to_string(),
        format!("{MOUNT_A}={}", alternate.to_string_lossy()),
        "--mount-history-root".to_string(),
        format!("{MOUNT_B}={}", fx.mount_b.to_string_lossy()),
    ];
    let port_wrong = free_port();
    let _server_wrong = start_server_pinned(
        binary,
        &index,
        &fx.workspace,
        &gen_a,
        &wrong_extra,
        port_wrong,
        Some(&trace_wrong),
    );

    let before_workspace = tree_fingerprint(&fx.workspace);
    let before_primary = tree_fingerprint(&fx.primary);
    let before_index = tree_fingerprint(&index);

    let history_uri = |pin: &str, path: &str| {
        format!(
            "/api/v1/file/mount-history?snapshot_id={}&path={}",
            query_encode(pin),
            query_encode(path)
        )
    };
    let oracle_a = oracle_entries(&fx.mount_a, &fx.commit_a, SAME_PATH);
    let oracle_b = oracle_entries(&fx.mount_b, &fx.commit_b, SAME_PATH);
    let (status, workspace_a) =
        http_get(port_a, &format!("/api/v1/workspace?snapshot_id={gen_a}")).unwrap();
    assert_eq!(status, 200, "{workspace_a}");
    assert_eq!(
        repository_by_mount(&workspace_a, MOUNT_A)["revision"],
        fx.commit_a.as_str()
    );
    assert_eq!(
        repository_by_mount(&workspace_a, MOUNT_B)["revision"],
        fx.commit_b.as_str()
    );

    let (status, history_a) = http_get(
        port_a,
        &history_uri(&gen_a, &format!("{MOUNT_A}/{SAME_PATH}")),
    )
    .unwrap();
    assert_eq!(status, 200, "{history_a}");
    assert_eq!(history_a["snapshot_id"], gen_a.as_str());
    assert_eq!(history_a["mount"], MOUNT_A);
    assert_eq!(history_a["project_name"], "shared/project");
    assert_eq!(history_a["recorded_commit"], fx.commit_a.as_str());
    assert_eq!(
        history_a["workspace_path"],
        format!("{MOUNT_A}/{SAME_PATH}")
    );
    assert_eq!(history_a["repo_relative_path"], SAME_PATH);
    assert_eq!(
        history_a["entries"],
        serde_json::to_value(&oracle_a).unwrap()
    );
    assert_eq!(history_a["complete"], true);
    assert_eq!(history_a["renames_followed"], false);
    assert!(history_a.get("snapshot").is_none());
    assert!(history_a.get("root").is_none());
    assert!(history_a.get("source_root").is_none());
    assert_no_leak(&history_a, &fx);

    let (status, history_b) = http_get(
        port_a,
        &history_uri(&gen_a, &format!("{MOUNT_B}/{SAME_PATH}")),
    )
    .unwrap();
    assert_eq!(status, 200, "{history_b}");
    assert_eq!(history_b["mount"], MOUNT_B);
    assert_eq!(history_b["recorded_commit"], fx.commit_b.as_str());
    assert_eq!(
        history_b["entries"],
        serde_json::to_value(&oracle_b).unwrap()
    );
    assert_ne!(history_a["recorded_commit"], history_b["recorded_commit"]);
    assert_ne!(history_a["entries"], history_b["entries"]);

    let oracle_unicode = oracle_entries(&fx.mount_a, &fx.commit_a, UNICODE_PATH);
    let (status, history_unicode) = http_get(
        port_a,
        &history_uri(&gen_a, &format!("{MOUNT_A}/{UNICODE_PATH}")),
    )
    .unwrap();
    assert_eq!(status, 200, "{history_unicode}");
    assert_eq!(history_unicode["mount"], MOUNT_A);
    assert_eq!(history_unicode["recorded_commit"], fx.commit_a.as_str());
    assert_eq!(
        history_unicode["workspace_path"],
        format!("{MOUNT_A}/{UNICODE_PATH}")
    );
    assert_eq!(history_unicode["repo_relative_path"], UNICODE_PATH);
    assert_eq!(
        history_unicode["entries"],
        serde_json::to_value(&oracle_unicode).unwrap()
    );

    // Old pin A server rejects a newer pin; wrong same-OID root server rejects
    // the old A pin before any Git query.
    let (status, body) = http_get(
        port_a,
        &history_uri(&gen_b, &format!("{MOUNT_A}/{SAME_PATH}")),
    )
    .unwrap();
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["code"], "snapshot_mismatch", "{body}");
    let (status, body) = http_get(
        port_wrong,
        &history_uri(&gen_a, &format!("{MOUNT_A}/{SAME_PATH}")),
    )
    .unwrap();
    assert_eq!(status, 409, "{body}");
    assert_eq!(
        body["code"], "mount_file_authorization_unavailable",
        "{body}"
    );
    assert!(body.get("entries").is_none());
    assert_no_leak(&body, &fx);
    let wrong_trace = fs::read_to_string(&trace_wrong).unwrap_or_default();
    assert!(
        wrong_trace.trim().is_empty(),
        "wrong-root rejection must perform zero Git queries: {wrong_trace}"
    );

    // Positive queries use only read-only Git plumbing, never worktree writes
    // or live HEAD/CURRENT reads; source, .git metadata and index stay fixed.
    let trace = fs::read_to_string(&trace_a).unwrap();
    assert!(trace.contains("trace: built-in: git "), "{trace}");
    let commands = builtin_commands(&trace);
    for forbidden in [
        "status",
        "checkout",
        "switch",
        "fetch",
        "pull",
        "push",
        "reset",
        "restore",
        "commit",
        "add",
        "gc",
        "prune",
        "repack",
        "pack-objects",
        "worktree",
        "stash",
        "clean",
    ] {
        let count = commands
            .iter()
            .filter(|cmd| cmd.as_str() == forbidden)
            .count();
        assert_eq!(
            count, 0,
            "history query ran forbidden git {forbidden}:\n{trace}"
        );
    }
    assert!(!trace.to_ascii_lowercase().contains("git-remote-"));
    assert!(!trace.contains("rev-parse HEAD"));
    assert!(!trace.contains("rev-parse --verify HEAD"));
    for command in ["rev-list", "diff-tree", "ls-tree", "cat-file", "rev-parse"] {
        assert!(
            commands.iter().any(|cmd| cmd == command),
            "expected read-only {command} in trace: {trace}"
        );
    }
    assert_eq!(
        tree_fingerprint(&fx.workspace),
        before_workspace,
        "mount-history queries must not modify worktree/gitfile/refs/objects"
    );
    assert_eq!(tree_fingerprint(&fx.primary), before_primary);
    assert_eq!(tree_fingerprint(&index), before_index);
    assert_eq!(
        fs::read_to_string(index.join("CURRENT")).unwrap().trim(),
        gen_b.as_str()
    );
    assert!(!fx
        .primary
        .join(".git/worktrees/mount-one-空格/index.lock")
        .exists());
    assert!(!fx
        .primary
        .join(".git/worktrees/mount-二-中文/index.lock")
        .exists());
    assert_eq!(git(&fx.mount_a, &["rev-parse", "HEAD"]), commit_ab);
    assert_eq!(git(&fx.mount_b, &["rev-parse", "HEAD"]), fx.commit_b);
    assert_ne!(fx.primary_initial, fx.commit_a);
    assert_ne!(fx.commit_a, fx.commit_b);
}

fn builtin_commands(trace: &str) -> Vec<String> {
    trace
        .lines()
        .filter_map(|line| line.split("trace: built-in: git ").nth(1))
        .filter_map(|rest| {
            let mut tokens = rest.split_whitespace();
            loop {
                match tokens.next()? {
                    "--no-optional-locks" | "--literal-pathspecs" => continue,
                    "-C" => {
                        tokens.next()?;
                    }
                    token => return Some(token.to_string()),
                }
            }
        })
        .collect()
}

fn oracle_entries(repo: &Path, fixed_commit: &str, path: &str) -> Vec<Value> {
    // Independent native Git oracle (linear fixture): `git log` over the exact
    // literal path; never uses the xref history library.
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
        entries.push(serde_json::json!({
            "commit": fields[0],
            "parents": fields[1].split_whitespace().collect::<Vec<_>>(),
            "author_name": fields[2],
            "author_email": fields[3],
            "author_time": fields[4].parse::<u64>().unwrap(),
            "committer_time": fields[5].parse::<u64>().unwrap(),
            "subject": fields[6],
        }));
    }
    entries
}

fn tree_fingerprint(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return,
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
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if file_type.is_symlink() {
                let target = fs::read_link(&path).unwrap();
                out.insert(rel, format!("symlink:{}", target.to_string_lossy()));
            } else if file_type.is_dir() {
                out.insert(format!("{rel}/"), "dir".to_string());
                walk(root, &path, out);
            } else {
                let digest = blake3_digest(&fs::read(&path).unwrap());
                out.insert(rel, digest);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn blake3_digest(bytes: &[u8]) -> String {
    // Avoid adding a CLI dev-dependency just for a deterministic file digest.
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}:{}", bytes.len())
}
