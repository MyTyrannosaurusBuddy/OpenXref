//! Real CLI `xref index --mount` + real TCP `xref serve` tests for the fixed
//! snapshot `.repo` manifest project subset capture (#127).
//!
//! Synthetic workspace only: standard `.repo/manifest.xml` include stub with
//! real Git mounts `mount-a`, nested `mount-a/tools`, same-prefix sibling
//! `mount-a2`, `mount-b`, non-Git `vendor/non-git`, and one unowned root file.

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

fn init_git_mount(root: &Path, branch: &str, content: &str) -> String {
    fs::create_dir_all(root).unwrap();
    write(root, "src/same.c", content);
    git(root, &["init", "-q"]);
    git(
        root,
        &["config", "user.email", "manifest-subset@example.test"],
    );
    git(root, &["config", "user.name", "Manifest Subset Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    git(
        root,
        &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
    );
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "initial"]);
    git(root, &["rev-parse", "HEAD"])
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
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;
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

fn run_index(binary: &str, root: &Path, index: &Path, extra: &[&str]) -> (bool, String, Value) {
    let output = Command::new(binary)
        .arg("index")
        .arg(root)
        .arg("-o")
        .arg(index)
        .arg("--json")
        .args(extra)
        .output()
        .expect("run xref index");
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

fn repository_by_mount<'a>(workspace: &'a Value, mount: &str) -> &'a Value {
    workspace["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["mount"] == mount)
        .unwrap_or_else(|| panic!("missing mount {mount}"))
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

fn search_paths(port: u16, query: &str, snapshot: &str) -> (u16, Vec<String>) {
    let uri = format!("/api/v1/search?q={query}&snapshot_id={snapshot}");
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

fn file_symbol_names(port: u16, path: &str, snapshot: &str) -> (u16, Vec<String>) {
    let uri = format!(
        "/api/v1/file/symbols?path={}&snapshot_id={snapshot}",
        path.replace('/', "%2F")
    );
    let (status, body) = http_get(port, &uri).unwrap();
    let names = body["symbols"]
        .as_array()
        .map(|symbols| {
            symbols
                .iter()
                .map(|symbol| symbol["name"].as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default();
    (status, names)
}

fn tree_paths(port: u16, path: &str, depth: usize, snapshot: &str) -> (u16, Vec<String>) {
    let uri = format!("/api/v1/tree?path={path}&depth={depth}&snapshot_id={snapshot}");
    let (status, body) = http_get(port, &uri).unwrap();
    let paths = body["entries"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .map(|entry| entry["path"].as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default();
    (status, paths)
}

struct Fixture {
    tmp: tempfile::TempDir,
    root: std::path::PathBuf,
    commit_a: String,
    commit_tools: String,
    commit_b: String,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("workspace");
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
             <project name="shared/project" path="mount-a" revision="declared/a"/>
             <project name="shared/project" path="mount-a/tools" revision="declared/tools"/>
             <project name="shared/project" path="mount-a2" revision="declared/a2"/>
             <project name="other/project" path="mount-b" revision="declared/b"/>
             <project name="vendor/project" path="vendor/non-git"/>
           </manifest>"#,
    );
    let commit_a_initial = init_git_mount(
        &root.join("mount-a"),
        "actual-a",
        "int sentinel_alpha(void) { return 101; }\nint call_a(void) { return sentinel_alpha(); }\n",
    );
    let commit_tools = init_git_mount(
        &root.join("mount-a/tools"),
        "actual-tools",
        "int sentinel_tools(void) { return 202; }\nint call_tools(void) { return sentinel_tools(); }\n",
    );
    git(&root.join("mount-a"), &["add", "tools"]);
    git(
        &root.join("mount-a"),
        &["commit", "-q", "-m", "record nested mount gitlink"],
    );
    let commit_a = git(&root.join("mount-a"), &["rev-parse", "HEAD"]);
    assert_ne!(commit_a, commit_a_initial);
    assert!(git(&root.join("mount-a"), &["status", "--porcelain"]).is_empty());
    let _commit_a2 = init_git_mount(
        &root.join("mount-a2"),
        "actual-a2",
        "int sentinel_a2(void) { return 303; }\nint call_a2(void) { return sentinel_a2(); }\n",
    );
    let commit_b = init_git_mount(
        &root.join("mount-b"),
        "actual-b",
        "int sentinel_b(void) { return 404; }\nint call_b(void) { return sentinel_b(); }\n",
    );
    write(
        &root,
        "vendor/non-git/src/same.c",
        "int sentinel_vendor(void) { return 505; }\nint call_vendor(void) { return sentinel_vendor(); }\n",
    );
    write(
        &root,
        "loose.c",
        "int sentinel_loose(void) { return 606; }\n",
    );
    Fixture {
        tmp,
        root,
        commit_a,
        commit_tools,
        commit_b,
    }
}

#[test]
fn cli_subset_selects_by_mount_and_excludes_nested_sibling_unowned_and_unselected() {
    let fx = fixture();
    let index = fx.tmp.path().join("index");
    let binary = env!("CARGO_BIN_EXE_xref");
    let (ok, stderr, report) = run_index(
        binary,
        &fx.root,
        &index,
        &["--mount", "mount-a", "--mount", "mount-b"],
    );
    assert!(ok, "{stderr}");
    assert_eq!(report["noop"], false);
    assert_eq!(report["files"], 2, "{report}");
    assert_eq!(report["skipped_files"], 0);
    assert_eq!(
        report["selection"]["kind"],
        "openxref-manifest-mount-subset"
    );
    assert_eq!(report["selection"]["mode"], "explicit_mounts");
    assert_eq!(
        report["selection"]["selected_mounts"],
        serde_json::json!(["mount-a", "mount-b"])
    );
    assert_eq!(report["selection"]["captured_files"], 2);
    assert_eq!(report["diagnostics"]["discovered_files"], 2);
    assert_eq!(report["diagnostics"]["captured_files"], 2);
    assert_eq!(report["diagnostics"]["skipped_files_total"], 0);
    assert_eq!(report["diagnostics"]["counts_consistent"], true);

    let gen_ab = current(&index);
    let manifest: Value = serde_json::from_slice(
        &fs::read(
            index
                .join("generations")
                .join(&gen_ab)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        manifest["workspace_repositories"]["repositories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|repo| repo["mount"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["mount-a", "mount-b"]
    );
    assert_eq!(
        manifest["workspace_repositories"]["selection"],
        report["selection"]
    );
    assert_eq!(
        manifest["workspace_repositories"]["repositories"][0]["source_revision"]["commit"],
        fx.commit_a.as_str()
    );
    assert_eq!(
        manifest["workspace_repositories"]["repositories"][1]["source_revision"]["commit"],
        fx.commit_b.as_str()
    );

    let port = free_port();
    let _server = start_server(binary, &index, &fx.root, port, &gen_ab);
    let (status, workspace) =
        http_get(port, &format!("/api/v1/workspace?snapshot_id={gen_ab}")).unwrap();
    assert_eq!(status, 200, "{workspace}");
    assert_eq!(workspace["snapshot_id"], gen_ab.as_str());
    assert_eq!(repository_mounts(&workspace), vec!["mount-a", "mount-b"]);
    assert_eq!(workspace["selection"], report["selection"]);
    let a = repository_by_mount(&workspace, "mount-a");
    assert_eq!(a["name"], "shared/project");
    assert_eq!(a["files"], 1);
    assert_eq!(a["revision"], fx.commit_a.as_str());
    assert_eq!(a["revision_status"], "clean");
    assert_eq!(a["dirty"], false);
    assert_eq!(a["source_revision"]["commit"], fx.commit_a.as_str());
    let b = repository_by_mount(&workspace, "mount-b");
    assert_eq!(b["name"], "other/project");
    assert_eq!(b["files"], 1);
    assert_eq!(b["revision"], fx.commit_b.as_str());
    assert_eq!(b["revision_status"], "clean");
    let workspace_text = serde_json::to_string(&workspace).unwrap();
    for forbidden in [
        fx.root.to_str().unwrap(),
        "mount-a/tools",
        "mount-a2",
        "vendor/non-git",
        "loose.c",
        "declared/a",
        "declared/tools",
        "declared/a2",
        "declared/b",
        "example.invalid",
    ] {
        assert!(
            !workspace_text.contains(forbidden),
            "workspace leaked {forbidden:?}: {workspace_text}"
        );
    }

    let (status, root_entries) = tree_paths(port, "", 1, &gen_ab);
    assert_eq!(status, 200);
    assert_eq!(root_entries, vec!["mount-a", "mount-b"]);
    let (status, a_entries) = tree_paths(port, "mount-a", 2, &gen_ab);
    assert_eq!(status, 200);
    assert_eq!(a_entries, vec!["mount-a/src", "mount-a/src/same.c"]);
    assert!(!a_entries.iter().any(|path| path.contains("tools")));

    let (status, a_lines) = file_lines(port, "mount-a/src/same.c", &gen_ab);
    assert_eq!(status, 200);
    assert!(a_lines.contains("sentinel_alpha"), "{a_lines}");
    let (status, b_lines) = file_lines(port, "mount-b/src/same.c", &gen_ab);
    assert_eq!(status, 200);
    assert!(b_lines.contains("sentinel_b"), "{b_lines}");
    for hidden in [
        "mount-a/tools/src/same.c",
        "mount-a2/src/same.c",
        "vendor/non-git/src/same.c",
        "loose.c",
    ] {
        let (status, _) = file_lines(port, hidden, &gen_ab);
        assert_eq!(status, 404, "{hidden} must not be readable");
        let (status, _) = file_symbol_names(port, hidden, &gen_ab);
        assert_eq!(status, 404, "{hidden} must expose no symbols");
    }
    let (status, a_symbols) = file_symbol_names(port, "mount-a/src/same.c", &gen_ab);
    assert_eq!(status, 200);
    assert!(
        a_symbols.iter().any(|name| name == "sentinel_alpha"),
        "{a_symbols:?}"
    );
    assert!(
        a_symbols.iter().any(|name| name == "call_a"),
        "{a_symbols:?}"
    );
    let (status, b_symbols) = file_symbol_names(port, "mount-b/src/same.c", &gen_ab);
    assert_eq!(status, 200);
    assert!(
        b_symbols.iter().any(|name| name == "sentinel_b"),
        "{b_symbols:?}"
    );

    for (query, expected) in [
        ("sentinel_alpha", vec!["mount-a/src/same.c"]),
        ("sentinel_b", vec!["mount-b/src/same.c"]),
        ("sentinel_tools", vec![]),
        ("sentinel_a2", vec![]),
        ("sentinel_vendor", vec![]),
        ("sentinel_loose", vec![]),
    ] {
        let (status, hits) = search_paths(port, query, &gen_ab);
        assert_eq!(status, 200, "{query}");
        let mut sorted = hits.clone();
        sorted.sort();
        assert_eq!(sorted, expected, "{query}");
    }
}

#[test]
fn cli_parent_only_and_child_only_selection_respect_nested_ownership_alias() {
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");

    // Normalized alias `./mount-a//` equals mount-a; nested tool files stay excluded.
    let index_a = fx.tmp.path().join("index-a");
    let (ok, stderr, report) = run_index(binary, &fx.root, &index_a, &["--mount", "./mount-a//"]);
    assert!(ok, "{stderr}");
    assert_eq!(report["files"], 1, "{report}");
    assert_eq!(
        report["selection"]["selected_mounts"],
        serde_json::json!(["mount-a"])
    );
    let gen_a = current(&index_a);
    let manifest_a: Value = serde_json::from_slice(
        &fs::read(
            index_a
                .join("generations")
                .join(&gen_a)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        manifest_a["workspace_repositories"]["repositories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|repo| repo["mount"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["mount-a"]
    );
    assert_eq!(
        manifest_a["workspace_repositories"]["repositories"][0]["files"],
        1
    );
    let port_a = free_port();
    let _server_a = start_server(binary, &index_a, &fx.root, port_a, &gen_a);
    let (status, workspace_a) =
        http_get(port_a, &format!("/api/v1/workspace?snapshot_id={gen_a}")).unwrap();
    assert_eq!(status, 200, "{workspace_a}");
    assert_eq!(repository_mounts(&workspace_a), vec!["mount-a"]);
    let (status, lines) = file_lines(port_a, "mount-a/src/same.c", &gen_a);
    assert_eq!(status, 200);
    assert!(lines.contains("sentinel_alpha"), "{lines}");
    let (status, _) = file_lines(port_a, "mount-a/tools/src/same.c", &gen_a);
    assert_eq!(
        status, 404,
        "nested mount must not be swallowed or attributed to parent mount"
    );
    let (status, hits) = search_paths(port_a, "sentinel_tools", &gen_a);
    assert_eq!(status, 200);
    assert!(hits.is_empty(), "{hits:?}");

    // Child-only selection includes only nested mount-a/tools.
    let index_tools = fx.tmp.path().join("index-tools");
    let (ok, stderr, report) = run_index(
        binary,
        &fx.root,
        &index_tools,
        &["--mount", "mount-a/tools"],
    );
    assert!(ok, "{stderr}");
    assert_eq!(report["files"], 1, "{report}");
    assert_eq!(
        report["selection"]["selected_mounts"],
        serde_json::json!(["mount-a/tools"])
    );
    let gen_tools = current(&index_tools);
    let port_tools = free_port();
    let _server_tools = start_server(binary, &index_tools, &fx.root, port_tools, &gen_tools);
    let (status, workspace_tools) = http_get(
        port_tools,
        &format!("/api/v1/workspace?snapshot_id={gen_tools}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{workspace_tools}");
    assert_eq!(repository_mounts(&workspace_tools), vec!["mount-a/tools"]);
    assert_eq!(
        repository_by_mount(&workspace_tools, "mount-a/tools")["name"],
        "shared/project"
    );
    assert_eq!(
        repository_by_mount(&workspace_tools, "mount-a/tools")["revision"],
        fx.commit_tools.as_str()
    );
    assert_eq!(
        repository_by_mount(&workspace_tools, "mount-a/tools")["files"],
        1
    );
    let (status, lines) = file_lines(port_tools, "mount-a/tools/src/same.c", &gen_tools);
    assert_eq!(status, 200);
    assert!(lines.contains("sentinel_tools"), "{lines}");
    let (status, _) = file_lines(port_tools, "mount-a/src/same.c", &gen_tools);
    assert_eq!(status, 404, "parent mount is not selected");
    for absent in ["sentinel_alpha", "sentinel_a2", "sentinel_b"] {
        let (status, hits) = search_paths(port_tools, absent, &gen_tools);
        assert_eq!(status, 200);
        assert!(hits.is_empty(), "{absent}: {hits:?}");
    }
    let (status, root_entries) = tree_paths(port_tools, "", 2, &gen_tools);
    assert_eq!(status, 200);
    assert_eq!(root_entries, vec!["mount-a", "mount-a/tools"]);
    let (status, parent_entries) = tree_paths(port_tools, "mount-a", 2, &gen_tools);
    assert_eq!(status, 200);
    assert_eq!(parent_entries, vec!["mount-a/tools", "mount-a/tools/src"]);
    assert!(!parent_entries
        .iter()
        .any(|path| path == "mount-a/src" || path.starts_with("mount-a/src/")));
    let (status, tools_entries) = tree_paths(port_tools, "mount-a/tools", 3, &gen_tools);
    assert_eq!(status, 200);
    assert!(tools_entries.contains(&"mount-a/tools/src/same.c".to_string()));
}

#[test]
fn cli_selection_changes_publish_noop_holds_and_fixed_old_server_stays_pinned() {
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let index = fx.tmp.path().join("index");

    let args_ab = ["--mount", "mount-b", "--mount", "mount-a"];
    let (ok, stderr, report_ab) = run_index(binary, &fx.root, &index, &args_ab);
    assert!(ok, "{stderr}");
    assert_eq!(report_ab["noop"], false);
    assert_eq!(
        report_ab["selection"]["selected_mounts"],
        serde_json::json!(["mount-a", "mount-b"])
    );
    let gen_ab = current(&index);
    let port_ab = free_port();
    let server_ab = start_server(binary, &index, &fx.root, port_ab, &gen_ab);

    // Same selection and unchanged selected source -> no-op keeps CURRENT.
    let current_before = fs::read(index.join("CURRENT")).unwrap();
    let (ok, stderr, report_noop) = run_index(binary, &fx.root, &index, &args_ab);
    assert!(ok, "{stderr}");
    assert_eq!(report_noop["noop"], true, "{report_noop}");
    assert_eq!(report_noop["generation"], gen_ab.as_str());
    assert_eq!(fs::read(index.join("CURRENT")).unwrap(), current_before);

    // Unselected mount change must stay outside the selected snapshot and no-op.
    write(
        &fx.root.join("mount-a2"),
        "src/same.c",
        "int sentinel_a2(void) { return 333; }\n",
    );
    git(&fx.root.join("mount-a2"), &["add", "-A"]);
    git(
        &fx.root.join("mount-a2"),
        &["commit", "-q", "-m", "unselected a2 update"],
    );
    let (ok, stderr, report_noop_unselected) = run_index(binary, &fx.root, &index, &args_ab);
    assert!(ok, "{stderr}");
    assert_eq!(
        report_noop_unselected["noop"], true,
        "{report_noop_unselected}"
    );
    assert_eq!(report_noop_unselected["generation"], gen_ab.as_str());
    assert_eq!(fs::read(index.join("CURRENT")).unwrap(), current_before);

    // Remove mount-b from the selection (A -> B): must publish a new generation.
    let args_a = ["--mount", "mount-a"];
    let (ok, stderr, report_a) = run_index(binary, &fx.root, &index, &args_a);
    assert!(ok, "{stderr}");
    assert_eq!(report_a["noop"], false, "{report_a}");
    let gen_a = current(&index);
    assert_ne!(gen_a, gen_ab);
    assert_eq!(report_a["files"], 1);
    assert_eq!(
        report_a["selection"]["selected_mounts"],
        serde_json::json!(["mount-a"])
    );
    let port_a = free_port();
    let server_a = start_server(binary, &index, &fx.root, port_a, &gen_a);

    // Old pinned server keeps generation A's original members/content/identity.
    let (status, workspace_ab) =
        http_get(port_ab, &format!("/api/v1/workspace?snapshot_id={gen_ab}")).unwrap();
    assert_eq!(status, 200, "{workspace_ab}");
    assert_eq!(repository_mounts(&workspace_ab), vec!["mount-a", "mount-b"]);
    assert_eq!(
        workspace_ab["selection"]["selected_mounts"],
        serde_json::json!(["mount-a", "mount-b"])
    );
    let (status, lines_b) = file_lines(port_ab, "mount-b/src/same.c", &gen_ab);
    assert_eq!(status, 200);
    assert!(lines_b.contains("sentinel_b"), "{lines_b}");
    // Wrong/unknown pin on the old server is typed 409, never CURRENT fallback.
    for wrong in [gen_a.as_str(), "unknown-pin"] {
        let (status, body) =
            http_get(port_ab, &format!("/api/v1/workspace?snapshot_id={wrong}")).unwrap();
        assert_eq!(status, 409, "{body}");
        assert_eq!(body["code"], "snapshot_mismatch", "{body}");
    }
    let (status, body) = http_get(
        port_ab,
        &format!("/api/v1/file?path=mount-b%2Fsrc%2Fsame.c&snapshot_id={gen_a}"),
    )
    .unwrap();
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["code"], "snapshot_mismatch", "{body}");

    // New server serving B only contains mount-a; mount-b unreadable/search empty.
    let (status, workspace_a) =
        http_get(port_a, &format!("/api/v1/workspace?snapshot_id={gen_a}")).unwrap();
    assert_eq!(status, 200, "{workspace_a}");
    assert_eq!(repository_mounts(&workspace_a), vec!["mount-a"]);
    assert_eq!(
        workspace_a["selection"]["selected_mounts"],
        serde_json::json!(["mount-a"])
    );
    let (status, lines_b_b) = file_lines(port_a, "mount-b/src/same.c", &gen_a);
    assert_eq!(status, 404);
    assert!(lines_b_b.is_empty());
    let (status, hits) = search_paths(port_a, "sentinel_b", &gen_a);
    assert_eq!(status, 200);
    assert!(hits.is_empty(), "{hits:?}");
    let (status, body) =
        http_get(port_a, &format!("/api/v1/workspace?snapshot_id={gen_ab}")).unwrap();
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["code"], "snapshot_mismatch", "{body}");

    // Replace selection with mount-a + mount-a2 (add/replace; remove mount-b).
    let args_aa2 = ["--mount", "mount-a", "--mount", "mount-a2"];
    let (ok, stderr, report_aa2) = run_index(binary, &fx.root, &index, &args_aa2);
    assert!(ok, "{stderr}");
    assert_eq!(report_aa2["noop"], false);
    let gen_aa2 = current(&index);
    assert_ne!(gen_aa2, gen_a);
    assert_ne!(gen_aa2, gen_ab);
    assert_eq!(
        report_aa2["selection"]["selected_mounts"],
        serde_json::json!(["mount-a", "mount-a2"])
    );
    let port_aa2 = free_port();
    let _server_aa2 = start_server(binary, &index, &fx.root, port_aa2, &gen_aa2);
    let (status, workspace_aa2) = http_get(
        port_aa2,
        &format!("/api/v1/workspace?snapshot_id={gen_aa2}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{workspace_aa2}");
    assert_eq!(
        repository_mounts(&workspace_aa2),
        vec!["mount-a", "mount-a2"]
    );
    let (status, lines_a2) = file_lines(port_aa2, "mount-a2/src/same.c", &gen_aa2);
    assert_eq!(status, 200);
    assert!(lines_a2.contains("return 333"), "{lines_a2}");
    let (status, _) = file_lines(port_aa2, "mount-b/src/same.c", &gen_aa2);
    assert_eq!(status, 404);
    // Previously loaded server_a remains frozen on its mount-a-only generation.
    let (status, still_a) =
        http_get(port_a, &format!("/api/v1/workspace?snapshot_id={gen_a}")).unwrap();
    assert_eq!(status, 200, "{still_a}");
    assert_eq!(repository_mounts(&still_a), vec!["mount-a"]);
    let (status, _) = file_lines(port_a, "mount-a2/src/same.c", &gen_a);
    assert_eq!(status, 404);
    drop(server_a);
    drop(server_ab);
}

#[test]
fn cli_selects_two_same_project_name_mounts_by_mount_with_distinct_http_identity() {
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let index = fx.tmp.path().join("index-same-name");
    let (ok, stderr, report) = run_index(
        binary,
        &fx.root,
        &index,
        &["--mount", "mount-a", "--mount", "mount-a/tools"],
    );
    assert!(ok, "{stderr}");
    assert_eq!(report["files"], 2, "{report}");
    assert_eq!(
        report["selection"],
        serde_json::json!({
            "schema_version": 1,
            "kind": "openxref-manifest-mount-subset",
            "mode": "explicit_mounts",
            "selected_mounts": ["mount-a", "mount-a/tools"],
            "captured_files": 2,
        })
    );
    let gen = current(&index);
    let port = free_port();
    let _server = start_server(binary, &index, &fx.root, port, &gen);
    let (status, workspace) =
        http_get(port, &format!("/api/v1/workspace?snapshot_id={gen}")).unwrap();
    assert_eq!(status, 200, "{workspace}");
    assert_eq!(workspace["selection"], report["selection"]);
    assert_eq!(
        repository_mounts(&workspace),
        vec!["mount-a", "mount-a/tools"]
    );
    let a = repository_by_mount(&workspace, "mount-a");
    let tools = repository_by_mount(&workspace, "mount-a/tools");
    assert_eq!(a["name"], "shared/project");
    assert_eq!(tools["name"], "shared/project");
    assert_eq!(a["files"], 1);
    assert_eq!(tools["files"], 1);
    assert_eq!(a["revision"], fx.commit_a.as_str());
    assert_eq!(tools["revision"], fx.commit_tools.as_str());
    assert_eq!(a["revision_status"], "clean");
    assert_eq!(tools["revision_status"], "clean");
    assert_eq!(a["source_revision"]["commit"], fx.commit_a.as_str());
    assert_eq!(tools["source_revision"]["commit"], fx.commit_tools.as_str());
    assert_ne!(a["revision"], tools["revision"]);

    let (status, lines_a) = file_lines(port, "mount-a/src/same.c", &gen);
    assert_eq!(status, 200);
    assert!(lines_a.contains("sentinel_alpha"), "{lines_a}");
    let (status, lines_tools) = file_lines(port, "mount-a/tools/src/same.c", &gen);
    assert_eq!(status, 200);
    assert!(lines_tools.contains("sentinel_tools"), "{lines_tools}");
    let (status, _) = file_lines(port, "mount-a2/src/same.c", &gen);
    assert_eq!(status, 404);
    let (status, a_hits) = search_paths(port, "sentinel_alpha", &gen);
    assert_eq!(status, 200);
    assert_eq!(a_hits, vec!["mount-a/src/same.c"]);
    let (status, tools_hits) = search_paths(port, "sentinel_tools", &gen);
    assert_eq!(status, 200);
    assert_eq!(tools_hits, vec!["mount-a/tools/src/same.c"]);
    let (status, hidden_hits) = search_paths(port, "sentinel_a2", &gen);
    assert_eq!(status, 200);
    assert!(hidden_hits.is_empty(), "{hidden_hits:?}");
}

#[test]
fn cli_selected_dirty_and_unknown_mounts_report_explicit_identity() {
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    // Dirty selected Git mount mount-a (tracked worktree modification).
    write(
        &fx.root.join("mount-a"),
        "src/same.c",
        "int sentinel_alpha(void) { return 999; }\nint call_a(void) { return sentinel_alpha(); }\n",
    );
    let index = fx.tmp.path().join("index-dirty");
    let (ok, stderr, report) = run_index(
        binary,
        &fx.root,
        &index,
        &["--mount", "mount-a", "--mount", "vendor/non-git"],
    );
    assert!(ok, "{stderr}");
    assert_eq!(report["files"], 2);
    let gen = current(&index);
    let port = free_port();
    let _server = start_server(binary, &index, &fx.root, port, &gen);
    let (status, workspace) =
        http_get(port, &format!("/api/v1/workspace?snapshot_id={gen}")).unwrap();
    assert_eq!(status, 200, "{workspace}");
    assert_eq!(
        repository_mounts(&workspace),
        vec!["mount-a", "vendor/non-git"]
    );
    let dirty = repository_by_mount(&workspace, "mount-a");
    assert_eq!(dirty["name"], "shared/project");
    assert_eq!(dirty["files"], 1);
    assert_eq!(dirty["revision"], "unknown");
    assert_eq!(dirty["revision_status"], "dirty");
    assert_eq!(dirty["dirty"], true);
    assert_eq!(dirty["observed_head"], fx.commit_a.as_str());
    assert!(dirty["source_revision"]["commit"].is_null());
    let unknown = repository_by_mount(&workspace, "vendor/non-git");
    assert_eq!(unknown["files"], 1);
    assert_eq!(unknown["revision"], "unknown");
    assert_eq!(unknown["revision_status"], "unknown");
    assert!(unknown["source_revision"]["commit"].is_null());
    assert_eq!(
        workspace["selection"],
        serde_json::json!({
            "schema_version": 1,
            "kind": "openxref-manifest-mount-subset",
            "mode": "explicit_mounts",
            "selected_mounts": ["mount-a", "vendor/non-git"],
            "captured_files": 2,
        })
    );
}

#[cfg(unix)]
struct RestoreDirMode {
    path: std::path::PathBuf,
    mode: u32,
}

#[cfg(unix)]
impl Drop for RestoreDirMode {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(self.mode));
    }
}

#[cfg(unix)]
fn deny_dir_read(path: &Path) -> Option<RestoreDirMode> {
    use std::os::unix::fs::PermissionsExt;
    let original = fs::metadata(path).ok()?.permissions().mode() & 0o777;
    fs::set_permissions(path, fs::Permissions::from_mode(0o000)).ok()?;
    let guard = RestoreDirMode {
        path: path.to_path_buf(),
        mode: original,
    };
    match fs::read_dir(path) {
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => Some(guard),
        _ => {
            // Running as root or on a filesystem where chmod 000 does not deny
            // reads: restore and let the caller explicitly skip.
            drop(guard);
            None
        }
    }
}

#[cfg(unix)]
#[test]
fn cli_unselected_permission_denied_does_not_block_selected_subset() {
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");

    // Same selection no-op and fresh sibling-only build while the unselected
    // mount-a tree is unreadable.
    let index_sib = fx.tmp.path().join("index-sib");
    let (ok, stderr, report) = run_index(binary, &fx.root, &index_sib, &["--mount", "mount-a2"]);
    assert!(ok, "{stderr}");
    assert_eq!(report["noop"], false);
    assert_eq!(report["files"], 1);
    let gen_before = current(&index_sib);

    let Some(denied_a) = deny_dir_read(&fx.root.join("mount-a")) else {
        eprintln!(
            "skipping unselected permission test: chmod 000 did not deny reads (running as root?)"
        );
        return;
    };
    let (ok, stderr, noop_report) =
        run_index(binary, &fx.root, &index_sib, &["--mount", "mount-a2"]);
    assert!(
        ok,
        "same selection with unreadable unselected mount must no-op: {stderr}"
    );
    assert_eq!(noop_report["noop"], true, "{noop_report}");
    assert_eq!(noop_report["generation"], gen_before.as_str());
    assert_eq!(current(&index_sib), gen_before);

    let index_sib2 = fx.tmp.path().join("index-sib2");
    let (ok, stderr, report) = run_index(binary, &fx.root, &index_sib2, &["--mount", "mount-a2"]);
    assert!(
        ok,
        "unreadable unselected mount must not block selected sibling: {stderr}"
    );
    assert_eq!(report["files"], 1, "{report}");
    assert_eq!(
        report["selection"]["selected_mounts"],
        serde_json::json!(["mount-a2"])
    );
    let manifest: Value = serde_json::from_slice(
        &fs::read(
            index_sib2
                .join("generations")
                .join(current(&index_sib2))
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        manifest["workspace_repositories"]["repositories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|repo| repo["mount"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["mount-a2"]
    );

    // No-selector full indexing must still fail closed on the real permission error.
    let index_full = fx.tmp.path().join("index-full-denied");
    let (ok, stderr, _) = run_index(binary, &fx.root, &index_full, &[]);
    assert!(
        !ok,
        "full discovery must still fail on an unreadable directory"
    );
    assert!(
        stderr.to_lowercase().contains("permission")
            || stderr.to_lowercase().contains("denied")
            || stderr.to_lowercase().contains("walk"),
        "unexpected full-walk error: {stderr}"
    );
    drop(denied_a);

    // Parent selected: unreadable unselected nested mount-a/tools is pruned.
    let Some(denied_tools) = deny_dir_read(&fx.root.join("mount-a/tools")) else {
        eprintln!("skipping nested permission test: chmod 000 did not deny reads");
        return;
    };
    let index_parent = fx.tmp.path().join("index-parent-denied");
    let (ok, stderr, report) = run_index(binary, &fx.root, &index_parent, &["--mount", "mount-a"]);
    assert!(
        ok,
        "unreadable unselected nested mount must be pruned: {stderr}"
    );
    assert_eq!(report["files"], 1, "{report}");
    let manifest: Value = serde_json::from_slice(
        &fs::read(
            index_parent
                .join("generations")
                .join(current(&index_parent))
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        manifest["workspace_repositories"]["repositories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|repo| repo["mount"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["mount-a"]
    );
    drop(denied_tools);

    // Positive necessary-ancestor/child-only selection with the parent readable.
    let index_tools = fx.tmp.path().join("index-tools-ok");
    let (ok, stderr, report) = run_index(
        binary,
        &fx.root,
        &index_tools,
        &["--mount", "mount-a/tools"],
    );
    assert!(ok, "{stderr}");
    assert_eq!(report["files"], 1);
    assert_eq!(
        report["selection"]["selected_mounts"],
        serde_json::json!(["mount-a/tools"])
    );

    // Necessary ancestor unreadable must fail closed for child-only selection.
    let Some(denied_parent) = deny_dir_read(&fx.root.join("mount-a")) else {
        eprintln!("skipping necessary-ancestor permission test: chmod 000 did not deny reads");
        return;
    };
    let index_child_fail = fx.tmp.path().join("index-child-parent-denied");
    let (ok, stderr, _) = run_index(
        binary,
        &fx.root,
        &index_child_fail,
        &["--mount", "mount-a/tools"],
    );
    assert!(
        !ok,
        "unreadable necessary ancestor must fail closed, not silently skip"
    );
    assert!(
        stderr.to_lowercase().contains("permission")
            || stderr.to_lowercase().contains("denied")
            || stderr.to_lowercase().contains("walk"),
        "unexpected ancestor-walk error: {stderr}"
    );
    drop(denied_parent);

    // Both parent and child selected succeed while an unselected sibling is denied.
    let Some(denied_b) = deny_dir_read(&fx.root.join("mount-b")) else {
        eprintln!("skipping sibling permission test: chmod 000 did not deny reads");
        return;
    };
    let index_both = fx.tmp.path().join("index-both-sibling-denied");
    let (ok, stderr, report) = run_index(
        binary,
        &fx.root,
        &index_both,
        &["--mount", "mount-a", "--mount", "mount-a/tools"],
    );
    assert!(
        ok,
        "unreadable unselected sibling must not block parent+child: {stderr}"
    );
    assert_eq!(report["files"], 2, "{report}");
    assert_eq!(
        report["selection"]["selected_mounts"],
        serde_json::json!(["mount-a", "mount-a/tools"])
    );
    drop(denied_b);
}

#[test]
fn cli_invalid_empty_unknown_and_ambiguous_selection_fails_closed_and_no_selector_is_unchanged() {
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let bad_index = fx.tmp.path().join("index-bad");

    let cases: Vec<(Vec<&str>, &str)> = vec![
        (
            vec!["--mount", "mount-a", "--mount", "./mount-a"],
            "duplicate/ambiguous",
        ),
        (
            vec!["--mount", "./mount-a", "--mount", "mount-a//"],
            "duplicate/ambiguous",
        ),
        (vec!["--mount", "unknown-mount"], "unknown manifest mount"),
        (vec!["--mount", "shared/project"], "unknown manifest mount"),
        (
            vec!["--mount", "mount-a", "--mount", "unknown-mount"],
            "unknown manifest mount",
        ),
        (vec!["--mount", ""], "invalid --mount selector"),
        (vec!["--mount", "."], "invalid --mount selector"),
        (vec!["--mount", "../escape"], "invalid --mount selector"),
        (vec!["--mount", "/absolute"], "invalid --mount selector"),
        (
            vec!["--mount", "mount-a/../mount-b"],
            "invalid --mount selector",
        ),
        (vec!["--mount", "mount-a:colon"], "invalid --mount selector"),
    ];
    for (extra, expected) in cases {
        let (ok, stderr, _) = run_index(binary, &fx.root, &bad_index, &extra);
        assert!(!ok, "{extra:?} unexpectedly succeeded");
        assert!(
            stderr.contains(expected),
            "{extra:?}: expected {expected:?} in stderr: {stderr}"
        );
        assert!(
            !bad_index.join("CURRENT").exists(),
            "{extra:?} must not publish CURRENT"
        );
        assert!(
            !bad_index.join("generations").exists(),
            "{extra:?} must fail before creating a staging generation"
        );
    }

    // No selector keeps the full workspace behavior: all mounts + unowned file.
    let full_index = fx.tmp.path().join("index-full");
    let (ok, stderr, full) = run_index(binary, &fx.root, &full_index, &[]);
    assert!(ok, "{stderr}");
    assert_eq!(full["noop"], false);
    assert_eq!(full["files"], 6, "{full}");
    assert!(full["selection"].is_null(), "{full}");
    let gen_full = current(&full_index);
    let port = free_port();
    let _server = start_server(binary, &full_index, &fx.root, port, &gen_full);
    let (status, workspace) =
        http_get(port, &format!("/api/v1/workspace?snapshot_id={gen_full}")).unwrap();
    assert_eq!(status, 200, "{workspace}");
    assert_eq!(
        repository_mounts(&workspace),
        vec![
            "mount-a",
            "mount-a/tools",
            "mount-a2",
            "mount-b",
            "vendor/non-git"
        ]
    );
    assert!(workspace["selection"].is_null(), "{workspace}");
    for query in [
        "sentinel_alpha",
        "sentinel_tools",
        "sentinel_a2",
        "sentinel_b",
        "sentinel_vendor",
        "sentinel_loose",
    ] {
        let (status, hits) = search_paths(port, query, &gen_full);
        assert_eq!(status, 200);
        assert_eq!(hits.len(), 1, "{query}: {hits:?}");
    }
}
