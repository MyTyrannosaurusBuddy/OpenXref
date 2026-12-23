//! Real CLI `xref index` + `xref serve` workspace/file queries for the standard
//! repo root manifest stub layout (#126).
//!
//! Synthetic fixtures only: `.repo/manifest.xml` is a standard stub including
//! `.repo/manifests/default.xml` (with nested include relative to both the
//! including file and the manifest root), two real Git mounts share the same
//! project name and `src/same.c` path with different commits/contents, plus a
//! non-Git nested-include mount. After updating one mount to generation B the
//! old A server/snapshot must stay frozen.

use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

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
        &["config", "user.email", "repo-manifest-stub@example.test"],
    );
    git(root, &["config", "user.name", "Repo Manifest Stub Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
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

type HttpResponse = (u16, Vec<(String, String)>, Vec<u8>);

fn http_request(port: u16, method: &str, path: &str) -> io::Result<HttpResponse> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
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
    }
    Ok((status, headers, body))
}

fn http_get(port: u16, path: &str) -> io::Result<(u16, Value)> {
    let (status, _, body) = http_request(port, "GET", path)?;
    let value = serde_json::from_slice(&body)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    Ok((status, value))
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

fn start_server(binary: &str, index: &Path, repo: &Path, port: u16, snapshot: &str) -> Server {
    let child = Command::new(binary)
        .args(["serve", "-i"])
        .arg(index)
        .arg("-r")
        .arg(repo)
        .args([
            "--snapshot",
            snapshot,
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

fn run_index(binary: &str, root: &Path, index: &Path) -> Value {
    let output = Command::new(binary)
        .arg("index")
        .arg(root)
        .arg("-o")
        .arg(index)
        .arg("--json")
        .output()
        .expect("run xref index");
    assert!(
        output.status.success(),
        "xref index failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("xref index --json output")
}

fn current(index: &Path) -> String {
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn repository_by_mount<'a>(workspace: &'a Value, mount: &str) -> &'a Value {
    workspace["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["mount"] == mount)
        .unwrap_or_else(|| panic!("missing mount {mount}"))
}

fn file_lines(port: u16, path: &str, snapshot: &str) -> (u16, String) {
    let uri = format!(
        "/api/v1/file?path={}&start_line=0&end_line=20&snapshot_id={snapshot}",
        path.replace('/', "%2F")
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

#[test]
fn cli_standard_repo_manifest_stub_index_workspace_and_file_queries_are_frozen() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("workspace");
    let index = tmp.path().join("index");
    fs::create_dir_all(&root).unwrap();
    write(
        &root,
        ".repo/manifest.xml",
        r#"<manifest><include name="default.xml"/></manifest>"#,
    );
    write(
        &root,
        ".repo/manifests/default.xml",
        r#"<manifest>
             <include name="sub/extra.xml"/>
             <project name="shared/project" path="mount-one" revision="declared/one"/>
             <project name="shared/project" path="mount-two" revision="declared/two"/>
           </manifest>"#,
    );
    write(
        &root,
        ".repo/manifests/sub/extra.xml",
        r#"<manifest><include name="root-extra.xml"/></manifest>"#,
    );
    write(
        &root,
        ".repo/manifests/root-extra.xml",
        r#"<manifest><project name="extra/project" path="extra-mount"/></manifest>"#,
    );
    write(
        &root,
        "extra-mount/extra.c",
        "int extra_fn(void) { return 9; }\n",
    );
    let mount_one = root.join("mount-one");
    let mount_two = root.join("mount-two");
    let content_one = "int same_fn(void) { return 1; }\n";
    let content_two = "int same_fn(void) { return 2; }\n";
    init_repo(&mount_one);
    write(&mount_one, "src/same.c", content_one);
    git(&mount_one, &["add", "-A"]);
    git(&mount_one, &["commit", "-q", "-m", "mount-one initial"]);
    let commit_one = git(&mount_one, &["rev-parse", "HEAD"]);
    init_repo(&mount_two);
    write(&mount_two, "src/same.c", content_two);
    git(&mount_two, &["add", "-A"]);
    git(&mount_two, &["commit", "-q", "-m", "mount-two initial"]);
    let commit_two = git(&mount_two, &["rev-parse", "HEAD"]);
    assert_ne!(commit_one, commit_two);

    let binary = env!("CARGO_BIN_EXE_xref");
    let report_a = run_index(binary, &root, &index);
    assert_eq!(report_a["noop"], false);
    let gen_a = current(&index);
    let port_a = free_port();
    let _server_a = start_server(binary, &index, &root, port_a, &gen_a);

    let (status, workspace_a) =
        http_get(port_a, &format!("/api/v1/workspace?snapshot_id={gen_a}")).unwrap();
    assert_eq!(status, 200, "{workspace_a}");
    assert_eq!(workspace_a["snapshot_id"], gen_a.as_str());
    let repositories = workspace_a["repositories"].as_array().unwrap();
    let mounts: Vec<&str> = repositories
        .iter()
        .map(|entry| entry["mount"].as_str().unwrap())
        .collect();
    assert_eq!(mounts, vec!["extra-mount", "mount-one", "mount-two"]);
    let one_a = repository_by_mount(&workspace_a, "mount-one");
    let two_a = repository_by_mount(&workspace_a, "mount-two");
    assert_eq!(one_a["name"], "shared/project");
    assert_eq!(two_a["name"], "shared/project");
    assert_eq!(one_a["files"], 1);
    assert_eq!(two_a["files"], 1);
    assert_eq!(one_a["source_revision"]["status"], "clean");
    assert_eq!(two_a["source_revision"]["status"], "clean");
    assert_eq!(one_a["source_revision"]["commit"], commit_one.as_str());
    assert_eq!(two_a["source_revision"]["commit"], commit_two.as_str());
    assert_eq!(
        one_a["source_revision"]["observed_head"],
        commit_one.as_str()
    );
    assert_eq!(
        two_a["source_revision"]["observed_head"],
        commit_two.as_str()
    );
    let extra_a = repository_by_mount(&workspace_a, "extra-mount");
    assert_eq!(extra_a["name"], "extra/project");
    assert_eq!(extra_a["files"], 1);
    assert_eq!(extra_a["source_revision"]["kind"], "directory");
    assert_eq!(extra_a["source_revision"]["status"], "unknown");
    let workspace_text = serde_json::to_string(&workspace_a).unwrap();
    for forbidden in [
        root.to_str().unwrap(),
        "declared/one",
        "declared/two",
        "example.invalid",
    ] {
        assert!(!workspace_text.contains(forbidden));
    }

    let (status, one_lines) = file_lines(port_a, "mount-one/src/same.c", &gen_a);
    assert_eq!(status, 200);
    assert!(one_lines.contains("return 1"), "{one_lines}");
    assert!(!one_lines.contains("return 2"), "{one_lines}");
    let (status, two_lines) = file_lines(port_a, "mount-two/src/same.c", &gen_a);
    assert_eq!(status, 200);
    assert!(two_lines.contains("return 2"), "{two_lines}");
    assert!(!two_lines.contains("return 1"), "{two_lines}");
    let (status, extra_lines) = file_lines(port_a, "extra-mount/extra.c", &gen_a);
    assert_eq!(status, 200);
    assert!(extra_lines.contains("return 9"), "{extra_lines}");

    // Update mount-one content and commit -> generation B.
    write(
        &mount_one,
        "src/same.c",
        "int same_fn(void) { return 10; }\n",
    );
    git(&mount_one, &["add", "-A"]);
    git(&mount_one, &["commit", "-q", "-m", "mount-one update"]);
    let commit_one_b = git(&mount_one, &["rev-parse", "HEAD"]);
    assert_ne!(commit_one, commit_one_b);
    let report_b = run_index(binary, &root, &index);
    assert_eq!(report_b["noop"], false);
    let gen_b = current(&index);
    assert_ne!(gen_a, gen_b);

    // Old server A remains frozen on generation A after B is published.
    let (status, workspace_a_after) =
        http_get(port_a, &format!("/api/v1/workspace?snapshot_id={gen_a}")).unwrap();
    assert_eq!(status, 200, "{workspace_a_after}");
    assert_eq!(workspace_a_after["snapshot_id"], gen_a.as_str());
    assert_eq!(
        repository_by_mount(&workspace_a_after, "mount-one")["source_revision"]["commit"],
        commit_one.as_str()
    );
    assert_eq!(
        repository_by_mount(&workspace_a_after, "mount-two")["source_revision"]["commit"],
        commit_two.as_str()
    );
    let (status, one_lines_a) = file_lines(port_a, "mount-one/src/same.c", &gen_a);
    assert_eq!(status, 200);
    assert!(one_lines_a.contains("return 1"), "{one_lines_a}");
    assert!(!one_lines_a.contains("return 10"), "{one_lines_a}");

    let port_b = free_port();
    let _server_b = start_server(binary, &index, &root, port_b, &gen_b);
    let (status, workspace_b) =
        http_get(port_b, &format!("/api/v1/workspace?snapshot_id={gen_b}")).unwrap();
    assert_eq!(status, 200, "{workspace_b}");
    assert_eq!(
        repository_by_mount(&workspace_b, "mount-one")["source_revision"]["commit"],
        commit_one_b.as_str()
    );
    assert_eq!(
        repository_by_mount(&workspace_b, "mount-two")["source_revision"]["commit"],
        commit_two.as_str()
    );
    let (status, one_lines_b) = file_lines(port_b, "mount-one/src/same.c", &gen_b);
    assert_eq!(status, 200);
    assert!(one_lines_b.contains("return 10"), "{one_lines_b}");
    assert!(!one_lines_b.contains("return 1;"), "{one_lines_b}");
    let (status, two_lines_b) = file_lines(port_b, "mount-two/src/same.c", &gen_b);
    assert_eq!(status, 200);
    assert!(two_lines_b.contains("return 2"), "{two_lines_b}");
}
