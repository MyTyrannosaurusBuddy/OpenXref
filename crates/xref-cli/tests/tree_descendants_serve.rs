//! Real `xref serve` TCP tests for `GET /api/v1/tree/descendants` (#123).
//!
//! Exercises a real Git repository with two fixed generations A/B, an
//! independent `git ls-tree -r --name-only -z <commit>` ancestor-directory
//! oracle, library page parity (canonical directory, entries, truncated and
//! query work), aliases, sibling prefixes, Unicode/space paths, K/K+1
//! boundaries, strict 400/409 errors, default-disabled typed unavailable,
//! explicit loopback opt-in, HEAD 405 + Allow: GET, capabilities and old
//! `/api/v1/tree` depth=1/recursive behavior unchanged.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{
    DirectoryDescendantTopKPage, Searcher, DEFAULT_DIRECTORY_DESCENDANT_LIMIT,
    MAX_DIRECTORY_DESCENDANT_LIMIT, MAX_DIRECTORY_DESCENDANT_PATH_BYTES,
};

const ENDPOINT: &str = "/api/v1/tree/descendants";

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
        &[
            "config",
            "user.email",
            "tree-descendants-serve@example.test",
        ],
    );
    git(
        root,
        &["config", "user.name", "Tree Descendants Serve Test"],
    );
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
}

fn build_generation(root: &Path, index: &Path) -> String {
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn query_encode(raw: &str) -> String {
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

fn descendants_uri(snapshot: &str, directory: &str, limit: Option<usize>) -> String {
    let mut uri = format!(
        "{ENDPOINT}?snapshot_id={}&directory={}",
        query_encode(snapshot),
        query_encode(directory)
    );
    if let Some(limit) = limit {
        uri.push_str(&format!("&limit={limit}"));
    }
    uri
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

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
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
    extra_args: &[&str],
    bind: &str,
) -> Server {
    let mut command = Command::new(binary);
    command.args(["serve", "-i"]).arg(index).arg("-r").arg(repo);
    command.args(extra_args);
    command.args(["-p", &port.to_string(), "--bind", bind]);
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

fn wait_server_startup_failure(binary: &str, args: &[&str], expected_stderr: &str) {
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
                panic!("xref serve did not fail startup as expected");
            }
            None => thread::sleep(Duration::from_millis(25)),
        }
    };
    assert!(!status.success(), "startup must fail: {args:?}");
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(expected_stderr),
        "expected stderr containing {expected_stderr:?}, got: {stderr}"
    );
}

fn generation_dirs(index: &Path) -> BTreeSet<String> {
    fs::read_dir(index.join("generations"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

fn git_tree_directories(root: &Path, commit: &str) -> BTreeSet<String> {
    let output = Command::new("git")
        .current_dir(root)
        .args(["ls-tree", "-r", "--name-only", "-z", commit])
        .output()
        .expect("git ls-tree");
    assert!(
        output.status.success(),
        "git ls-tree failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut dirs = BTreeSet::new();
    for entry in output.stdout.split(|byte| *byte == 0) {
        if entry.is_empty() {
            continue;
        }
        let path = std::str::from_utf8(entry).unwrap();
        let parts: Vec<&str> = path.split('/').collect();
        for end in 1..parts.len() {
            dirs.insert(parts[..end].join("/"));
        }
    }
    dirs
}

fn oracle_descendants(
    dirs: &BTreeSet<String>,
    canonical_directory: &str,
    limit: usize,
) -> (Vec<String>, bool) {
    let range = if canonical_directory.is_empty() {
        String::new()
    } else {
        format!("{canonical_directory}/")
    };
    let mut matches: Vec<String> = dirs
        .iter()
        .filter(|path| path.starts_with(&range))
        .cloned()
        .collect();
    matches.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    let truncated = matches.len() > limit;
    matches.truncate(limit);
    (matches, truncated)
}

fn entries_json(page: &DirectoryDescendantTopKPage) -> Vec<Value> {
    page.entries
        .iter()
        .map(|entry| json!({ "path": &entry.path }))
        .collect()
}

fn expected_body(searcher: &Searcher, directory: &str, limit: usize) -> Value {
    let pin = searcher.snapshot_id();
    let page = searcher
        .directory_descendant_top_k(pin, directory, Some(limit))
        .unwrap();
    json!({
        "snapshot_id": pin,
        "directory": &page.directory,
        "limit": page.limit,
        "entries": entries_json(&page),
        "truncated": page.truncated,
        "work": {
            "algorithm": page.work.algorithm,
            "binary_search_probes": page.work.binary_search_probes,
            "sequential_paths_checked": page.work.sequential_paths_checked,
            "paths_accessed": page.work.paths_accessed,
            "entries_returned": page.work.entries_returned,
        },
    })
}

fn assert_http_oracle(
    port: u16,
    searcher: &Searcher,
    git_dirs: &BTreeSet<String>,
    directory: &str,
    limit: Option<usize>,
    label: &str,
) -> Value {
    let effective = limit.unwrap_or(DEFAULT_DIRECTORY_DESCENDANT_LIMIT);
    let uri = descendants_uri(searcher.snapshot_id(), directory, limit);
    let (status, body) = http_get(port, &uri).unwrap();
    assert_eq!(status, 200, "{label}: {body}");
    assert_eq!(
        body,
        expected_body(searcher, directory, effective),
        "{label}: #120 library oracle parity"
    );
    assert_eq!(
        body.as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec![
            "directory",
            "entries",
            "limit",
            "snapshot_id",
            "truncated",
            "work"
        ],
        "{label}: exact response fields"
    );
    let canonical = body["directory"].as_str().unwrap();
    let (expected_paths, expected_truncated) = oracle_descendants(git_dirs, canonical, effective);
    let actual_paths: Vec<String> = body["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(actual_paths, expected_paths, "{label}: Git tree oracle");
    assert_eq!(body["truncated"], expected_truncated, "{label}");
    let work = body["work"].as_object().unwrap();
    assert_eq!(
        work["algorithm"],
        "sorted_directory_paths_prefix_binary_search"
    );
    assert_eq!(
        work["entries_returned"].as_u64().unwrap(),
        actual_paths.len() as u64
    );
    assert_eq!(
        work["paths_accessed"].as_u64().unwrap(),
        work["binary_search_probes"].as_u64().unwrap()
            + work["sequential_paths_checked"].as_u64().unwrap()
    );
    assert!(work["sequential_paths_checked"].as_u64().unwrap() <= (effective + 1) as u64);
    for entry in body["entries"].as_array().unwrap() {
        assert_eq!(
            entry
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
            vec!["path"],
            "{label}: entries expose only path"
        );
    }
    body
}

fn assert_typed_error(
    port: u16,
    uri: &str,
    expected_status: u16,
    expected_code: &str,
    label: &str,
) -> Value {
    let (status, error) = http_get(port, uri).unwrap();
    assert_eq!(status, expected_status, "{label}: {error}");
    assert_eq!(error["code"], expected_code, "{label}: {error}");
    assert_eq!(error["retryable"], false, "{label}: {error}");
    assert!(error.get("entries").is_none(), "{label}: {error}");
    assert!(error.get("work").is_none(), "{label}: {error}");
    assert!(error.get("directory").is_none(), "{label}: {error}");
    assert!(error.get("truncated").is_none(), "{label}: {error}");
    error
}

fn setup_tree_fixture(tmp: &tempfile::TempDir) -> (std::path::PathBuf, std::path::PathBuf, String) {
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    for (rel, content) in [
        ("root.c", "int root_symbol(void) { return 0; }\n"),
        ("a/b/c/file.c", "int c(void) { return 1; }\n"),
        ("a/b/d/file.c", "int d(void) { return 2; }\n"),
        ("a/bc/file.c", "int bc(void) { return 3; }\n"),
        ("a/b2/file.c", "int b2(void) { return 4; }\n"),
        ("a/b!x/file.c", "int bang(void) { return 5; }\n"),
        (
            "space dir/sub dir/file.c",
            "int space(void) { return 6; }\n",
        ),
        (
            "\u{4e2d}\u{6587} \u{76ee}\u{5f55}/\u{5b50} \u{76ee}\u{5f55}/file.c",
            "int unicode(void) { return 7; }\n",
        ),
        ("deep/one/two/file.c", "int deep(void) { return 8; }\n"),
    ] {
        write(&repo, rel, content);
    }
    for position in 0..21 {
        write(
            &repo,
            &format!("a/many/m{position:02}/file.c"),
            &format!("int m{position}(void) {{ return {position}; }}\n"),
        );
    }
    commit_all(&repo, "generation A");
    let gen_a = build_generation(&repo, &index);
    (repo, index, gen_a)
}

#[test]
fn cli_serve_tree_descendants_requires_loopback_and_explicit_opt_in() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, index, gen_a) = setup_tree_fixture(&tmp);
    let oracle = Searcher::open_generation(Path::new(""), &index, &gen_a).unwrap();
    let dirs = git_tree_directories(&repo, &git(&repo, &["rev-parse", "HEAD"]));
    let binary = env!("CARGO_BIN_EXE_xref");

    for index_arg in [index.as_path(), tmp.path().join("missing-index").as_path()] {
        let bad_port = free_port();
        wait_server_startup_failure(
            binary,
            &[
                "serve",
                "-i",
                index_arg.to_str().unwrap(),
                "-r",
                repo.to_str().unwrap(),
                "-p",
                &bad_port.to_string(),
                "--bind",
                "0.0.0.0",
                "--tree-descendants",
            ],
            "loopback",
        );
    }

    let port = free_port();
    let snapshot_arg = ["--snapshot", gen_a.as_str()];
    let server = start_server(binary, &index, &repo, port, &snapshot_arg, "127.0.0.1");
    let (status, caps) = http_get(port, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["tree_descendant_top_k"], false);
    assert_eq!(caps["tree_descendant"]["enabled"], false);
    assert_eq!(caps["tree_descendant"]["loopback_only"], true);
    let note = caps["tree_descendant"]["query_work_note"].as_str().unwrap();
    assert!(
        note.contains("One bounded lower-bound binary search"),
        "{note}"
    );
    assert!(note.contains("at most K+1"), "{note}");
    assert!(note.contains("unrelated paths"), "{note}");
    assert!(note.contains("not repeated per HTTP request"), "{note}");
    assert_eq!(
        caps["limits"]["tree_descendant_limit_default"],
        DEFAULT_DIRECTORY_DESCENDANT_LIMIT
    );
    assert_eq!(
        caps["limits"]["tree_descendant_limit_max"],
        MAX_DIRECTORY_DESCENDANT_LIMIT
    );
    assert_eq!(
        caps["limits"]["tree_descendant_max_bytes"],
        MAX_DIRECTORY_DESCENDANT_PATH_BYTES
    );
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == ENDPOINT));
    assert_typed_error(
        port,
        &descendants_uri(&gen_a, "a/b", Some(10)),
        409,
        "tree_descendant_unavailable",
        "default disabled",
    );
    let (status, headers, body) =
        http_request(port, "HEAD", &descendants_uri(&gen_a, "a/b", Some(10))).unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let (status, old_tree) = http_get(
        port,
        &format!("/api/v1/tree?path=a/b&depth=1&snapshot_id={gen_a}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{old_tree}");
    assert_eq!(
        old_tree["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["a/b/c", "a/b/d"]
    );
    drop(server);

    let port = free_port();
    let enabled_args = ["--snapshot", gen_a.as_str(), "--tree-descendants"];
    let server = start_server(binary, &index, &repo, port, &enabled_args, "127.0.0.1");
    let (status, caps) = http_get(port, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["tree_descendant_top_k"], true);
    assert_eq!(caps["tree_descendant"]["enabled"], true);
    let body = assert_http_oracle(port, &oracle, &dirs, "a/b", None, "enabled a/b");
    assert_eq!(
        body["entries"],
        json!([{"path": "a/b/c"}, {"path": "a/b/d"}])
    );
    assert_eq!(body["work"]["sequential_paths_checked"], 3);
    let (status, headers, body) =
        http_request(port, "HEAD", &descendants_uri(&gen_a, "a/b", None)).unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let (status, headers, body) = http_request(
        port,
        "HEAD",
        &format!("{ENDPOINT}?snapshot_id=x&directory=%ZZ&limit=999"),
    )
    .unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    drop(server);
}

#[test]
fn cli_serve_tree_descendants_real_git_two_generations_oracle_and_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, index, gen_a) = setup_tree_fixture(&tmp);
    let commit_a = git(&repo, &["rev-parse", "HEAD"]);
    let dirs_a = git_tree_directories(&repo, &commit_a);
    let oracle_a = Searcher::open_generation(Path::new(""), &index, &gen_a).unwrap();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let args_a = ["--snapshot", gen_a.as_str(), "--tree-descendants"];
    let server_a = start_server(binary, &index, &repo, port_a, &args_a, "127.0.0.1");

    assert_http_oracle(port_a, &oracle_a, &dirs_a, "a/b", None, "A a/b");
    for alias in [
        "/a/b/", "a/b/", "a//b", "a/./b", "a/x/../b", "a/b/../b", "a\\b",
    ] {
        let body = assert_http_oracle(port_a, &oracle_a, &dirs_a, alias, None, "A alias");
        assert_eq!(body["directory"], "a/b", "{alias:?}");
        assert_eq!(
            body["entries"],
            json!([{"path": "a/b/c"}, {"path": "a/b/d"}])
        );
    }
    let root = assert_http_oracle(port_a, &oracle_a, &dirs_a, "", Some(100), "A root");
    assert_eq!(root["directory"], "");
    for alias in ["/", "///", ".", "./", ".//"] {
        let body = assert_http_oracle(port_a, &oracle_a, &dirs_a, alias, Some(100), "A root alias");
        assert_eq!(body, root, "{alias:?}");
    }
    assert_http_oracle(
        port_a,
        &oracle_a,
        &dirs_a,
        "\u{4e2d}\u{6587} \u{76ee}\u{5f55}",
        None,
        "A unicode",
    );
    assert_http_oracle(port_a, &oracle_a, &dirs_a, "space dir", None, "A space");
    assert_http_oracle(port_a, &oracle_a, &dirs_a, "deep/one", None, "A deep");

    for (limit, expected_len, expected_truncated) in [
        (Some(1usize), 1usize, true),
        (None, 20, true),
        (Some(21), 21, false),
        (Some(100), 21, false),
    ] {
        let body = assert_http_oracle(port_a, &oracle_a, &dirs_a, "a/many", limit, "A a/many");
        let effective = limit.unwrap_or(DEFAULT_DIRECTORY_DESCENDANT_LIMIT);
        assert_eq!(body["limit"], effective);
        assert_eq!(body["entries"].as_array().unwrap().len(), expected_len);
        assert_eq!(body["truncated"], expected_truncated);
    }
    let many_1 = assert_http_oracle(port_a, &oracle_a, &dirs_a, "a/many", Some(1), "A many K=1");
    assert_eq!(many_1["work"]["sequential_paths_checked"], 2);
    for directory in ["a/b/c", "missing/dir", "root.c"] {
        let body = assert_http_oracle(port_a, &oracle_a, &dirs_a, directory, None, "A empty");
        assert_eq!(body["directory"], directory);
        assert_eq!(body["entries"], json!([]));
        assert_eq!(body["truncated"], false);
    }

    assert_typed_error(
        port_a,
        &descendants_uri("wrong-pin", "..", Some(0)),
        409,
        "snapshot_mismatch",
        "wrong pin before validation",
    );
    let long = "x".repeat(MAX_DIRECTORY_DESCENDANT_PATH_BYTES + 1);
    for (uri, label) in [
        (format!("{ENDPOINT}?directory=a"), "missing snapshot_id"),
        (
            format!("{ENDPOINT}?snapshot_id=&directory=a"),
            "empty snapshot_id",
        ),
        (descendants_uri(&gen_a, "..", None), "escaping .."),
        (descendants_uri(&gen_a, "../a", None), "escaping ../"),
        (
            descendants_uri(&gen_a, "a/../../b", None),
            "escaping nested",
        ),
        (descendants_uri(&gen_a, "a\0b", None), "nul directory"),
        (descendants_uri(&gen_a, &long, None), "overlong directory"),
        (descendants_uri(&gen_a, "a", Some(0)), "limit 0"),
        (descendants_uri(&gen_a, "a", Some(101)), "limit 101"),
        (
            format!("{ENDPOINT}?snapshot_id={gen_a}&directory=a&limit="),
            "limit empty",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={gen_a}&directory=a&limit=abc"),
            "limit abc",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={gen_a}&directory=a&limit=%2B1"),
            "limit +1",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={gen_a}&directory=a&limit=1&limit=2"),
            "duplicate limit",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={gen_a}&directory=a&%64irectory=a"),
            "encoded duplicate",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={gen_a}&directory=bad%ZZ"),
            "malformed value",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={gen_a}&directory=%FF"),
            "invalid utf8",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={gen_a}&directory=a&path=a"),
            "unknown path param",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={gen_a}&directory=a&prefix=a"),
            "unknown prefix param",
        ),
        (
            format!("{ENDPOINT}?snapshot_id={gen_a}&directory=a&%FF=1"),
            "bad encoded key",
        ),
    ] {
        assert_typed_error(port_a, &uri, 400, "bad_request", label);
    }
    let boundary = format!(
        "{ENDPOINT}?snapshot_id={gen_a}&directory={}",
        "x".repeat(MAX_DIRECTORY_DESCENDANT_PATH_BYTES)
    );
    let (status, body) = http_get(port_a, &boundary).unwrap();
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["entries"], json!([]));
    assert_eq!(body["truncated"], false);

    let (status, headers, body) =
        http_request(port_a, "HEAD", &descendants_uri(&gen_a, "a/b", Some(1))).unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let (status, headers, body) = http_request(
        port_a,
        "HEAD",
        &format!("{ENDPOINT}?snapshot_id=x&directory=%ZZ&limit=999"),
    )
    .unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let after_head = assert_http_oracle(port_a, &oracle_a, &dirs_a, "a/b", None, "GET after HEAD");
    assert_eq!(
        after_head["entries"],
        json!([{"path": "a/b/c"}, {"path": "a/b/d"}])
    );

    // Generation B: delete/move/add tracked directories and files.
    fs::remove_file(repo.join("a/b/d/file.c")).unwrap();
    fs::remove_dir(repo.join("a/b/d")).unwrap();
    fs::remove_file(repo.join("a/bc/file.c")).unwrap();
    fs::remove_dir(repo.join("a/bc")).unwrap();
    write(&repo, "a/b/e/file.c", "int e(void) { return 10; }\n");
    write(&repo, "a/b/f/g/file.c", "int f(void) { return 11; }\n");
    write(
        &repo,
        "new dir/\u{65b0} \u{76ee}\u{5f55}/file.c",
        "int new_dir(void) { return 12; }\n",
    );
    commit_all(&repo, "generation B");
    let commit_b = git(&repo, &["rev-parse", "HEAD"]);
    let gen_b = build_generation(&repo, &index);
    assert_ne!(gen_a, gen_b);
    assert_eq!(
        fs::read_to_string(index.join("CURRENT")).unwrap().trim(),
        gen_b
    );
    let dirs_b = git_tree_directories(&repo, &commit_b);
    let oracle_b = Searcher::open_generation(Path::new(""), &index, &gen_b).unwrap();
    let port_b = free_port();
    let args_b = ["--snapshot", gen_b.as_str(), "--tree-descendants"];
    let server_b = start_server(binary, &index, &repo, port_b, &args_b, "127.0.0.1");
    let generations_before = generation_dirs(&index);
    write(
        &repo,
        "dirty/new/file.c",
        "int dirty(void) { return 99; }\n",
    );

    let b_a_b = assert_http_oracle(port_b, &oracle_b, &dirs_b, "a/b", None, "B a/b");
    assert_eq!(
        b_a_b["entries"],
        json!([
            {"path": "a/b/c"},
            {"path": "a/b/e"},
            {"path": "a/b/f"},
            {"path": "a/b/f/g"}
        ])
    );
    let b_bc = assert_http_oracle(port_b, &oracle_b, &dirs_b, "a/bc", None, "B removed a/bc");
    assert!(b_bc["entries"].as_array().unwrap().is_empty());
    let b_new = assert_http_oracle(port_b, &oracle_b, &dirs_b, "new dir", None, "B new dir");
    assert_eq!(
        b_new["entries"],
        json!([{"path": "new dir/\u{65b0} \u{76ee}\u{5f55}"}])
    );
    assert_http_oracle(port_b, &oracle_b, &dirs_b, "", Some(100), "B root");
    assert!(oracle_b
        .directory_descendant_top_k(&gen_b, "dirty", None)
        .unwrap()
        .entries
        .is_empty());

    // Old A server keeps A results; cross-generation pins are typed 409.
    let a_after_b = assert_http_oracle(port_a, &oracle_a, &dirs_a, "a/b", None, "A after B");
    assert_eq!(
        a_after_b["entries"],
        json!([{"path": "a/b/c"}, {"path": "a/b/d"}])
    );
    assert_typed_error(
        port_a,
        &descendants_uri(&gen_b, "a/b", None),
        409,
        "snapshot_mismatch",
        "server A with pin B",
    );
    assert_typed_error(
        port_b,
        &descendants_uri(&gen_a, "a/b", None),
        409,
        "snapshot_mismatch",
        "server B with pin A",
    );

    // Old depth=1/recursive tree routes stay unchanged on both generations.
    let (status, old_a) = http_get(
        port_a,
        &format!("/api/v1/tree?path=a/b&depth=1&snapshot_id={gen_a}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{old_a}");
    assert_eq!(
        old_a["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["a/b/c", "a/b/d"]
    );
    let (status, old_b) = http_get(
        port_b,
        &format!("/api/v1/tree?path=a/b&depth=1&snapshot_id={gen_b}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{old_b}");
    assert_eq!(
        old_b["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["a/b/c", "a/b/e", "a/b/f"]
    );
    let (status, old_deep) = http_get(
        port_b,
        &format!("/api/v1/tree?path=deep&depth=2&snapshot_id={gen_b}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{old_deep}");
    assert!(old_deep["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["path"] == "deep/one/two"));

    assert_eq!(
        fs::read_to_string(index.join("CURRENT")).unwrap().trim(),
        gen_b
    );
    assert_eq!(generation_dirs(&index), generations_before);
    drop(server_a);
    drop(server_b);
}
