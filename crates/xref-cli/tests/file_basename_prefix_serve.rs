//! Real `xref serve` TCP tests for `GET /api/v1/files/basename-prefix` (#90).
//!
//! Exercises a real Git repository, two fixed generations with a rename and
//! CURRENT/worktree drift, per-generation #89 library oracle parity for
//! single-char/duplicate/case/NFC-NDF/Chinese/space/literal `%_*`/`+` prefix
//! values encoded once, K/K+1 and limits, typed 400/409 errors, HEAD/Allow,
//! capabilities and regression of the existing three file routes.

use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{Searcher, DEFAULT_BASENAME_LIMIT, MAX_BASENAME_LIMIT};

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
        &["config", "user.email", "basename-prefix-serve@example.test"],
    );
    git(root, &["config", "user.name", "Basename Prefix Serve Test"]);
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

fn prefix_uri(snapshot: &str, prefix: &str, limit: Option<usize>) -> String {
    let mut uri = format!(
        "/api/v1/files/basename-prefix?snapshot_id={}&prefix={}",
        query_encode(snapshot),
        query_encode(prefix)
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
    snapshot: Option<&str>,
) -> Server {
    let mut command = Command::new(binary);
    command.args(["serve", "-i"]).arg(index).arg("-r").arg(repo);
    if let Some(snapshot) = snapshot {
        command.args(["--snapshot", snapshot]);
    }
    command.args(["-p", &port.to_string(), "--bind", "127.0.0.1"]);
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

struct Fixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    for (path, content) in [
        ("a/dup.c", "int dup_a(void) { return 1; }\n"),
        ("b/dup.c", "int dup_b(void) { return 2; }\n"),
        ("a/dup_extra.c", "int dup_extra(void) { return 3; }\n"),
        ("a/File.c", "int file_a(void) { return 4; }\n"),
        ("b/file.c", "int file_b(void) { return 5; }\n"),
        ("case/Case.c", "int case_upper(void) { return 6; }\n"),
        ("case2/case.c", "int case_lower(void) { return 7; }\n"),
        ("case3/caseExtra.c", "int case_extra(void) { return 8; }\n"),
        ("u1/café.c", "int nfc(void) { return 9; }\n"),
        ("u2/cafe\u{0301}.c", "int nfd(void) { return 10; }\n"),
        ("sp/space name.c", "int space_name(void) { return 11; }\n"),
        ("sp2/spaceX.c", "int space_x(void) { return 12; }\n"),
        ("zh/中文 文件.c", "int zh(void) { return 13; }\n"),
        ("lit/100%_literal.c", "int pct(void) { return 14; }\n"),
        ("lit/double%25.c", "int double_pct(void) { return 15; }\n"),
        ("lit/double%.c", "int single_pct(void) { return 16; }\n"),
        ("lit/a_b.c", "int under(void) { return 17; }\n"),
        ("lit/axb.c", "int axb(void) { return 18; }\n"),
        ("lit/starX.c", "int star_x(void) { return 19; }\n"),
        ("lit/a+b.c", "int plus(void) { return 20; }\n"),
        ("lit/a b.c", "int space_plus(void) { return 21; }\n"),
        ("srcdir/child.c", "int child(void) { return 22; }\n"),
        (
            "other/srcdir_file.c",
            "int srcdir_file(void) { return 23; }\n",
        ),
        ("a/rename_me.c", "int rename_old(void) { return 24; }\n"),
        ("old/remove_me.c", "int remove_old(void) { return 25; }\n"),
        ("root.c", "int root(void) { return 26; }\n"),
    ] {
        write(&repo, path, content);
    }
    for index in 0..7 {
        let path = format!("seven/{index}/seven.c");
        write(&repo, &path, &format!("int seven_{index};\n"));
    }
    for index in 0..8 {
        let path = format!("eight/{index}/eight.c");
        write(&repo, &path, &format!("int eight_{index};\n"));
    }
    commit_all(&repo, "generation A");
    let gen_a = build_generation(&repo, &index);
    Fixture {
        _tmp: tmp,
        repo,
        index,
        gen_a,
    }
}

fn expected_body(searcher: &Searcher, prefix: &str, limit: usize) -> Value {
    let snapshot = searcher.snapshot_id();
    let page = searcher
        .file_basename_prefix_top_k(snapshot, prefix, Some(limit))
        .unwrap();
    assert_eq!(page.snapshot_id, snapshot);
    assert_eq!(page.prefix, prefix);
    assert_eq!(page.limit, limit);
    assert_eq!(page.work.algorithm, "sorted_basename_prefix_binary_search");
    assert_eq!(page.work.path_comparisons, 0);
    assert!(page.work.candidate_entries_accessed <= limit + 1);
    assert!(page.work.matching_keys_visited <= limit + 1);
    assert!(page.work.matching_keys_visited <= page.work.candidate_entries_accessed);
    assert_eq!(page.work.entries_returned, page.entries.len());
    json!({
        "snapshot_id": snapshot,
        "prefix": prefix,
        "limit": limit,
        "files": page.entries.iter().map(|entry| json!({
            "path": &entry.path,
            "lang": &entry.lang,
            "size": entry.size,
            "mtime": entry.mtime,
        })).collect::<Vec<_>>(),
        "truncated": page.truncated,
    })
}

fn paths(body: &Value) -> Vec<String> {
    body["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap().to_string())
        .collect()
}

fn assert_http_oracle(
    port: u16,
    searcher: &Searcher,
    prefix: &str,
    limit: Option<usize>,
    label: &str,
) -> Value {
    let effective = limit.unwrap_or(DEFAULT_BASENAME_LIMIT);
    let uri = prefix_uri(searcher.snapshot_id(), prefix, limit);
    let (status, body) = http_get(port, &uri).unwrap();
    assert_eq!(status, 200, "{label}: {body}");
    assert_eq!(
        body,
        expected_body(searcher, prefix, effective),
        "{label}: #89 library oracle parity"
    );
    assert!(body.get("work").is_none());
    assert!(body.get("total").is_none());
    assert!(body.get("next_cursor").is_none());
    for file in body["files"].as_array().unwrap() {
        assert!(file.get("file_id").is_none(), "{label}: {file}");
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
    assert!(error.get("files").is_none(), "{label}: {error}");
    error
}

#[test]
fn cli_serve_files_basename_prefix_real_git_two_generations_oracle_and_errors() {
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let server_a = start_server(binary, &fx.index, &fx.repo, port_a, Some(&fx.gen_a));
    let oracle_a = Searcher::open_generation(Path::new(""), &fx.index, &fx.gen_a).unwrap();

    // Generation A: prefix literal semantics, ordering, limits, K/K+1 and
    // parent-directory negative all match the #89 library oracle.
    let dup_default = assert_http_oracle(port_a, &oracle_a, "dup", None, "A dup default");
    assert_eq!(
        paths(&dup_default),
        vec!["a/dup.c", "b/dup.c", "a/dup_extra.c"]
    );
    assert_eq!(dup_default["truncated"], false);
    let dup_two = assert_http_oracle(port_a, &oracle_a, "dup", Some(2), "A dup K=2");
    assert_eq!(paths(&dup_two), vec!["a/dup.c", "b/dup.c"]);
    assert_eq!(dup_two["truncated"], true);
    let dup_three = assert_http_oracle(port_a, &oracle_a, "dup", Some(3), "A dup K=3");
    assert_eq!(
        paths(&dup_three),
        vec!["a/dup.c", "b/dup.c", "a/dup_extra.c"]
    );
    assert_eq!(dup_three["truncated"], false);
    assert_eq!(
        assert_http_oracle(port_a, &oracle_a, "seven", Some(7), "A exact K")["truncated"],
        false
    );
    assert_eq!(
        assert_http_oracle(port_a, &oracle_a, "eight", Some(7), "A K+1")["truncated"],
        true
    );
    assert_eq!(
        assert_http_oracle(port_a, &oracle_a, "missing", None, "A no hit")["files"],
        json!([])
    );
    for (prefix, expected_paths) in [
        ("File", vec!["a/File.c"]),
        ("file", vec!["b/file.c"]),
        ("caf", vec!["u2/cafe\u{0301}.c", "u1/café.c"]),
        ("café", vec!["u1/café.c"]),
        ("cafe\u{0301}", vec!["u2/cafe\u{0301}.c"]),
        ("中文", vec!["zh/中文 文件.c"]),
        ("中文 ", vec!["zh/中文 文件.c"]),
        ("space ", vec!["sp/space name.c"]),
        ("space", vec!["sp/space name.c", "sp2/spaceX.c"]),
        ("100%_", vec!["lit/100%_literal.c"]),
        ("double%25", vec!["lit/double%25.c"]),
        ("double%", vec!["lit/double%.c", "lit/double%25.c"]),
        ("a_b", vec!["lit/a_b.c"]),
        ("a+b", vec!["lit/a+b.c"]),
        ("star*", vec![]),
        ("star", vec!["lit/starX.c"]),
        ("srcdir", vec!["other/srcdir_file.c"]),
        ("d", vec!["a/dup.c", "b/dup.c", "a/dup_extra.c"]),
    ] {
        let body = assert_http_oracle(port_a, &oracle_a, prefix, Some(10), "A literal");
        if prefix == "d" {
            // Single-char prefix also matches double*.c keys from the corpus.
            assert!(paths(&body)
                .iter()
                .all(|path| { path.rsplit('/').next().unwrap().starts_with('d') }));
            assert!(paths(&body).contains(&"lit/double%.c".to_string()));
            assert!(paths(&body).contains(&"lit/double%25.c".to_string()));
        } else {
            assert_eq!(paths(&body), expected_paths, "A literal prefix {prefix:?}");
        }
    }
    let leading_space =
        assert_http_oracle(port_a, &oracle_a, " space name.c", None, "A leading space");
    assert_eq!(leading_space["files"], json!([]));
    // Raw `+` decodes once to space; `%2B` is literal `+`.
    let (status, raw_plus) = http_get(
        port_a,
        &format!(
            "/api/v1/files/basename-prefix?snapshot_id={}&prefix=a+b",
            fx.gen_a
        ),
    )
    .unwrap();
    assert_eq!(status, 200, "{raw_plus}");
    assert_eq!(raw_plus["prefix"], "a b");
    assert_eq!(paths(&raw_plus), vec!["lit/a b.c"]);
    let (status, encoded_plus) = http_get(
        port_a,
        &format!(
            "/api/v1/files/basename-prefix?snapshot_id={}&prefix=a%2Bb",
            fx.gen_a
        ),
    )
    .unwrap();
    assert_eq!(status, 200, "{encoded_plus}");
    assert_eq!(encoded_plus["prefix"], "a+b");
    assert_eq!(paths(&encoded_plus), vec!["lit/a+b.c"]);

    // Publish generation B: rename tracked files, remove one, add a duplicate.
    fs::create_dir_all(fx.repo.join("new")).unwrap();
    fs::create_dir_all(fx.repo.join("z")).unwrap();
    fs::rename(fx.repo.join("a/rename_me.c"), fx.repo.join("new/renamed.c")).unwrap();
    fs::rename(fx.repo.join("a/dup.c"), fx.repo.join("z/dup.c")).unwrap();
    fs::remove_file(fx.repo.join("old/remove_me.c")).unwrap();
    write(&fx.repo, "new/dup.c", "int dup_new(void) { return 27; }\n");
    commit_all(&fx.repo, "generation B rename/add/remove");
    let gen_b = build_generation(&fx.repo, &fx.index);
    assert_ne!(fx.gen_a, gen_b);
    let oracle_b = Searcher::open_generation(Path::new(""), &fx.index, &gen_b).unwrap();
    let port_b = free_port();
    let server_b = start_server(binary, &fx.index, &fx.repo, port_b, Some(&gen_b));

    // Dirty worktree after B is invisible to both pinned servers.
    write(
        &fx.repo,
        "dirty/dup_dirty.c",
        "int dirty_dup(void) { return 0; }\n",
    );
    write(
        &fx.repo,
        "a/rename_me.c",
        "int dirty_old(void) { return 0; }\n",
    );

    // Old server A stays on generation A; B has renamed/new duplicate paths.
    let old_dup = assert_http_oracle(port_a, &oracle_a, "dup", None, "A dup after B");
    assert_eq!(paths(&old_dup), vec!["a/dup.c", "b/dup.c", "a/dup_extra.c"]);
    let old_rename = assert_http_oracle(port_a, &oracle_a, "rename", None, "A rename after B");
    assert_eq!(paths(&old_rename), vec!["a/rename_me.c"]);
    let old_dirty = assert_http_oracle(port_a, &oracle_a, "dup_dirty", None, "A dirty absent");
    assert_eq!(old_dirty["files"], json!([]));
    let new_dup = assert_http_oracle(port_b, &oracle_b, "dup", None, "B dup after A");
    assert_eq!(
        paths(&new_dup),
        vec!["b/dup.c", "new/dup.c", "z/dup.c", "a/dup_extra.c"]
    );
    let new_rename = assert_http_oracle(port_b, &oracle_b, "rename", None, "B rename");
    assert_eq!(paths(&new_rename), vec!["new/renamed.c"]);
    let new_dirty = assert_http_oracle(port_b, &oracle_b, "dup_dirty", None, "B dirty absent");
    assert_eq!(new_dirty["files"], json!([]));

    // Cross-generation pins are typed 409 snapshot_mismatch, no fallback.
    assert_typed_error(
        port_a,
        &prefix_uri(&gen_b, "dup", None),
        409,
        "snapshot_mismatch",
        "server A with pin B",
    );
    assert_typed_error(
        port_b,
        &prefix_uri(&fx.gen_a, "dup", None),
        409,
        "snapshot_mismatch",
        "server B with pin A",
    );

    // Invalid inputs actual TCP: missing/empty snapshot, missing/empty or
    // illegal prefix, separators/NUL/oversized, strict limits and query keys.
    for uri in [
        "/api/v1/files/basename-prefix?prefix=dup".to_string(),
        "/api/v1/files/basename-prefix?snapshot_id=&prefix=dup".to_string(),
        format!("/api/v1/files/basename-prefix?snapshot_id={gen_b}"),
        format!("/api/v1/files/basename-prefix?snapshot_id={gen_b}&prefix="),
        format!("/api/v1/files/basename-prefix?snapshot_id={gen_b}&prefix=a%2Fdup.c"),
        format!("/api/v1/files/basename-prefix?snapshot_id={gen_b}&prefix=a%5Cdup.c"),
        format!("/api/v1/files/basename-prefix?snapshot_id={gen_b}&prefix=dup%00.c"),
        format!("/api/v1/files/basename-prefix?snapshot_id={gen_b}&prefix=dup&limit=0"),
        format!("/api/v1/files/basename-prefix?snapshot_id={gen_b}&prefix=dup&limit=101"),
        format!("/api/v1/files/basename-prefix?snapshot_id={gen_b}&prefix=dup&limit=abc"),
        format!("/api/v1/files/basename-prefix?snapshot_id={gen_b}&prefix=dup&limit=%2B1"),
        format!("/api/v1/files/basename-prefix?snapshot_id={gen_b}&prefix=dup&limit=1&limit=2"),
        format!("/api/v1/files/basename-prefix?snapshot_id={gen_b}&prefix=bad%ZZ"),
        format!("/api/v1/files/basename-prefix?snapshot_id={gen_b}&prefix=%FF"),
        format!("/api/v1/files/basename-prefix?snapshot_id={gen_b}&prefix=dup&offset=1"),
        format!("/api/v1/files/basename-prefix?snapshot_id={gen_b}&prefix=dup&basename=dup.c"),
        format!("/api/v1/files/basename-prefix?snapshot_id={gen_b}&prefix=dup&%70refix=dup"),
        format!("/api/v1/files/basename-prefix?snapshot_id={gen_b}&prefix=dup&cursor=x"),
        format!(
            "/api/v1/files/basename-prefix?snapshot_id={gen_b}&prefix={}",
            "x".repeat(4097)
        ),
    ] {
        assert_typed_error(
            port_b,
            &uri,
            400,
            "bad_request",
            "invalid basename-prefix query",
        );
    }
    let (status, max_len) = http_get(
        port_b,
        &format!(
            "/api/v1/files/basename-prefix?snapshot_id={gen_b}&prefix={}&limit=10",
            "x".repeat(4096)
        ),
    )
    .unwrap();
    assert_eq!(status, 200, "{max_len}");
    assert_eq!(max_len["files"], json!([]));
    assert_eq!(max_len["truncated"], false);

    // HEAD actual TCP: 405 + Allow: GET, empty body, malformed query still 405,
    // then GET still matches oracle.
    let (status, headers, body) =
        http_request(port_b, "HEAD", &prefix_uri(&gen_b, "dup", Some(1))).unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let (status, headers, body) = http_request(
        port_b,
        "HEAD",
        "/api/v1/files/basename-prefix?snapshot_id=x&prefix=%ZZ&limit=999",
    )
    .unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let after_head = assert_http_oracle(port_b, &oracle_b, "dup", Some(1), "B after HEAD");
    assert_eq!(after_head["files"].as_array().unwrap().len(), 1);

    // Capabilities and regression of the three existing file routes.
    let (status, caps) = http_get(port_b, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == "/api/v1/files/basename-prefix"));
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == "/api/v1/files/basename"));
    assert_eq!(caps["features"]["file_basename_prefix_top_k"], true);
    assert_eq!(caps["features"]["file_basename_top_k"], true);
    assert_eq!(
        caps["limits"]["basename_prefix_limit_default"],
        DEFAULT_BASENAME_LIMIT
    );
    assert_eq!(
        caps["limits"]["basename_prefix_limit_max"],
        MAX_BASENAME_LIMIT
    );
    assert_eq!(
        caps["limits"]["basename_limit_default"],
        DEFAULT_BASENAME_LIMIT
    );
    assert_eq!(caps["limits"]["basename_limit_max"], MAX_BASENAME_LIMIT);

    let (status, exact) = http_get(
        port_b,
        &format!("/api/v1/files/basename?snapshot_id={gen_b}&basename=dup.c"),
    )
    .unwrap();
    assert_eq!(status, 200, "{exact}");
    let exact_oracle = oracle_b
        .file_basename_top_k("dup.c", Some(DEFAULT_BASENAME_LIMIT))
        .unwrap();
    assert_eq!(
        exact["files"],
        json!(exact_oracle
            .entries
            .iter()
            .map(|entry| json!({
                "path": &entry.path,
                "lang": &entry.lang,
                "size": entry.size,
                "mtime": entry.mtime,
            }))
            .collect::<Vec<_>>()),
        "existing exact-basename route regression"
    );
    assert!(exact.get("work").is_none());
    let (status, legacy_prefix) = http_get(
        port_b,
        &format!("/api/v1/files/prefix?prefix=a/&snapshot_id={gen_b}&limit=10"),
    )
    .unwrap();
    assert_eq!(status, 200, "{legacy_prefix}");
    assert_eq!(legacy_prefix["prefix"], "a/");
    assert_eq!(
        paths(&legacy_prefix),
        vec!["a/File.c", "a/dup_extra.c"] // a/dup.c moved to z/dup.c in B
    );
    assert_eq!(legacy_prefix["complete"], true);
    assert!(legacy_prefix.get("work").is_some());

    let (status, legacy_files) = http_get(
        port_b,
        &format!("/api/v1/files?path=dup.c&snapshot_id={gen_b}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{legacy_files}");
    let legacy_paths = paths(&legacy_files);
    assert!(legacy_paths.contains(&"b/dup.c".to_string()));
    assert!(legacy_paths.contains(&"new/dup.c".to_string()));
    assert!(legacy_paths.contains(&"z/dup.c".to_string()));
    assert!(legacy_files.get("next_offset").is_some());
    assert!(legacy_files.get("complete").is_some());
    assert!(legacy_files.get("work").is_none());
    assert!(legacy_files.get("next_cursor").is_none());

    // No HTTP request changed CURRENT or created generations.
    assert_eq!(
        fs::read_to_string(fx.index.join("CURRENT")).unwrap().trim(),
        gen_b
    );
    drop(server_a);
    drop(server_b);
}

#[test]
fn cli_serve_files_basename_prefix_head_405_and_capabilities() {
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let server = start_server(binary, &fx.index, &fx.repo, port, Some(&fx.gen_a));
    let oracle = Searcher::open_generation(Path::new(""), &fx.index, &fx.gen_a).unwrap();

    let uri = prefix_uri(&fx.gen_a, "dup", Some(1));
    let (status, headers, body) = http_request(port, "HEAD", &uri).unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let after_head = assert_http_oracle(port, &oracle, "dup", Some(1), "GET after HEAD");
    assert_eq!(after_head["files"].as_array().unwrap().len(), 1);

    let (status, caps) = http_get(port, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == "/api/v1/files/basename-prefix"));
    assert_eq!(caps["features"]["file_basename_prefix_top_k"], true);
    assert_eq!(
        caps["limits"]["basename_prefix_limit_default"],
        DEFAULT_BASENAME_LIMIT
    );
    assert_eq!(
        caps["limits"]["basename_prefix_limit_max"],
        MAX_BASENAME_LIMIT
    );
    drop(server);
}
