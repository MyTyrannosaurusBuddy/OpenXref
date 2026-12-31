//! Real `xref serve` TCP tests for `GET /api/v1/files/basename` (#87).
//!
//! Exercises a real Git repository, two fixed generations with a rename and
//! CURRENT/worktree drift, per-generation #86 library oracle parity for
//! Chinese/space/case/NFC/NFD/literal `%_` values encoded once, limits and
//! K/K+1 boundaries, typed errors, HEAD/Allow semantics, capabilities and
//! legacy route regression.

use std::collections::BTreeSet;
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
        &["config", "user.email", "basename-serve@example.test"],
    );
    git(root, &["config", "user.name", "Basename Serve Test"]);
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

fn basename_uri(snapshot: &str, basename: &str, limit: Option<usize>) -> String {
    let mut uri = format!(
        "/api/v1/files/basename?snapshot_id={}&basename={}",
        query_encode(snapshot),
        query_encode(basename)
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
        ("src/中文 空格.c", "src one\n"),
        ("other/中文 空格.c", "other two\n"),
        ("a/dup.c", "a dup\n"),
        ("b/dup.c", "b dup\n"),
        ("a/File.c", "case a\n"),
        ("b/file.c", "case b\n"),
        ("u1/café.c", "nfc\n"),
        ("u2/cafe\u{0301}.c", "nfd\n"),
        ("lit/100%_literal.c", "percent\n"),
        ("lit/a_b.c", "underscore\n"),
        ("lit/axb.c", "x\n"),
        ("lit/double%25.c", "double pct\n"),
        ("lit/double%.c", "single pct\n"),
        ("lit/starX.c", "star x\n"),
        ("old/rename_me.c", "rename old\n"),
        ("old/remove_me.c", "remove old\n"),
        ("root.c", "root a\n"),
    ] {
        write(&repo, path, content);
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

fn expected_body(searcher: &Searcher, basename: &str, limit: usize) -> Value {
    let page = searcher.file_basename_top_k(basename, Some(limit)).unwrap();
    assert_eq!(page.work.algorithm, "sorted_basename_bucket_lookup");
    assert_eq!(page.work.bucket_lookups, 1);
    assert_eq!(page.work.path_comparisons, 0);
    assert!(page.work.candidate_entries_accessed <= limit + 1);
    assert_eq!(page.work.entries_returned, page.entries.len());
    json!({
        "snapshot_id": searcher.snapshot_id(),
        "basename": basename,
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
    basename: &str,
    limit: Option<usize>,
    label: &str,
) -> Value {
    let effective = limit.unwrap_or(DEFAULT_BASENAME_LIMIT);
    let uri = basename_uri(searcher.snapshot_id(), basename, limit);
    let (status, body) = http_get(port, &uri).unwrap();
    assert_eq!(status, 200, "{label}: {body}");
    assert_eq!(
        body,
        expected_body(searcher, basename, effective),
        "{label}: #86 library oracle parity"
    );
    assert!(body.get("work").is_none(), "{label}: {body}");
    assert!(body.get("next_cursor").is_none(), "{label}: {body}");
    assert!(body.get("total").is_none(), "{label}: {body}");
    body
}

fn generation_names(index: &Path) -> BTreeSet<String> {
    fs::read_dir(index.join("generations"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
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
fn cli_serve_files_basename_real_git_two_generations_oracle_and_drift() {
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let server_a = start_server(binary, &fx.index, &fx.repo, port_a, Some(&fx.gen_a));
    let oracle_a = Searcher::open_generation(Path::new(""), &fx.index, &fx.gen_a).unwrap();
    assert_eq!(oracle_a.snapshot_id(), fx.gen_a);

    // Generation A: real TCP responses match the #86 library oracle for every
    // required value class, limits and K/K+1 boundaries.
    let unicode_a = assert_http_oracle(port_a, &oracle_a, "中文 空格.c", None, "A chinese space");
    assert_eq!(
        paths(&unicode_a),
        vec!["other/中文 空格.c", "src/中文 空格.c"]
    );
    assert_eq!(unicode_a["limit"], DEFAULT_BASENAME_LIMIT);
    assert_eq!(unicode_a["truncated"], false);
    let dup_a_default = assert_http_oracle(port_a, &oracle_a, "dup.c", None, "A dup default");
    assert_eq!(paths(&dup_a_default), vec!["a/dup.c", "b/dup.c"]);
    assert_eq!(dup_a_default["truncated"], false);
    let dup_a_one = assert_http_oracle(port_a, &oracle_a, "dup.c", Some(1), "A dup K=1");
    assert_eq!(paths(&dup_a_one), vec!["a/dup.c"]);
    assert_eq!(dup_a_one["truncated"], true);
    let dup_a_two = assert_http_oracle(port_a, &oracle_a, "dup.c", Some(2), "A dup K=2");
    assert_eq!(paths(&dup_a_two), vec!["a/dup.c", "b/dup.c"]);
    assert_eq!(dup_a_two["truncated"], false);
    let dup_a_max = assert_http_oracle(
        port_a,
        &oracle_a,
        "dup.c",
        Some(MAX_BASENAME_LIMIT),
        "A dup K=100",
    );
    assert_eq!(dup_a_max["limit"], MAX_BASENAME_LIMIT);
    assert_eq!(dup_a_max["truncated"], false);
    for (basename, expected) in [
        ("File.c", vec!["a/File.c"]),
        ("file.c", vec!["b/file.c"]),
        ("café.c", vec!["u1/café.c"]),
        ("cafe\u{0301}.c", vec!["u2/cafe\u{0301}.c"]),
        ("cafe.c", vec![]),
        ("100%_literal.c", vec!["lit/100%_literal.c"]),
        ("a_b.c", vec!["lit/a_b.c"]),
        ("axb.c", vec!["lit/axb.c"]),
        ("double%25.c", vec!["lit/double%25.c"]),
        ("double%.c", vec!["lit/double%.c"]),
        ("starX.c", vec!["lit/starX.c"]),
        ("star*.c", vec![]),
        ("rename_me.c", vec!["old/rename_me.c"]),
        ("renamed.c", vec![]),
        ("remove_me.c", vec!["old/remove_me.c"]),
        ("root.c", vec!["root.c"]),
        ("missing.c", vec![]),
        ("*", vec![]),
    ] {
        let body = assert_http_oracle(port_a, &oracle_a, basename, Some(10), "A literal");
        assert_eq!(paths(&body), expected, "A literal basename {basename:?}");
    }
    // Explicitly percent-encoded underscore decodes once; literal percent in
    // a value requires one encoding step.
    let (status, encoded_underscore) = http_get(
        port_a,
        &format!(
            "/api/v1/files/basename?snapshot_id={}&basename=a%5Fb.c",
            fx.gen_a
        ),
    )
    .unwrap();
    assert_eq!(status, 200, "{encoded_underscore}");
    assert_eq!(paths(&encoded_underscore), vec!["lit/a_b.c"]);
    let gens_before_http = generation_names(&fx.index);
    let current_before_http = fs::read_to_string(fx.index.join("CURRENT")).unwrap();
    let head_a = git(&fx.repo, &["rev-parse", "HEAD"]);

    // Publish generation B: rename tracked file, remove another, add new
    // duplicates and change root content. CURRENT moves while server A lives.
    fs::create_dir_all(fx.repo.join("new")).unwrap();
    fs::rename(
        fx.repo.join("old/rename_me.c"),
        fx.repo.join("new/renamed.c"),
    )
    .unwrap();
    fs::remove_file(fx.repo.join("old/remove_me.c")).unwrap();
    write(&fx.repo, "new/dup.c", "new dup\n");
    write(&fx.repo, "new/added.c", "new added\n");
    write(&fx.repo, "root.c", "root b\n");
    commit_all(&fx.repo, "generation B rename/add/remove");
    let gen_b = build_generation(&fx.repo, &fx.index);
    assert_ne!(fx.gen_a, gen_b);
    assert_ne!(
        fs::read_to_string(fx.index.join("CURRENT")).unwrap(),
        current_before_http
    );
    let head_b = git(&fx.repo, &["rev-parse", "HEAD"]);
    assert_ne!(head_a, head_b);
    let oracle_b = Searcher::open_generation(Path::new(""), &fx.index, &gen_b).unwrap();
    assert_eq!(oracle_b.snapshot_id(), gen_b);
    let port_b = free_port();
    let server_b = start_server(binary, &fx.index, &fx.repo, port_b, Some(&gen_b));
    let gens_before_queries = generation_names(&fx.index);

    // Old server A remains on generation A; wrong pin B is typed 409.
    let old_a = assert_http_oracle(port_a, &oracle_a, "rename_me.c", None, "A after B");
    assert_eq!(paths(&old_a), vec!["old/rename_me.c"]);
    let old_a_dup = assert_http_oracle(port_a, &oracle_a, "dup.c", None, "A dup after B");
    assert_eq!(paths(&old_a_dup), vec!["a/dup.c", "b/dup.c"]);
    let old_a_renamed = assert_http_oracle(port_a, &oracle_a, "renamed.c", None, "A renamed");
    assert_eq!(old_a_renamed["files"], json!([]));
    assert_typed_error(
        port_a,
        &basename_uri(&gen_b, "dup.c", None),
        409,
        "snapshot_mismatch",
        "server A with pin B",
    );

    // New server B sees only generation B results for its pin and matches the
    // B library oracle.
    let new_b = assert_http_oracle(port_b, &oracle_b, "renamed.c", None, "B renamed");
    assert_eq!(paths(&new_b), vec!["new/renamed.c"]);
    let new_b_rename_old = assert_http_oracle(
        port_b,
        &oracle_b,
        "rename_me.c",
        None,
        "B old rename absent",
    );
    assert_eq!(new_b_rename_old["files"], json!([]));
    let new_b_removed =
        assert_http_oracle(port_b, &oracle_b, "remove_me.c", None, "B removed absent");
    assert_eq!(new_b_removed["files"], json!([]));
    let new_b_dup_default = assert_http_oracle(port_b, &oracle_b, "dup.c", None, "B dup default");
    assert_eq!(
        paths(&new_b_dup_default),
        vec!["a/dup.c", "b/dup.c", "new/dup.c"]
    );
    assert_eq!(new_b_dup_default["truncated"], false);
    let new_b_dup_two = assert_http_oracle(port_b, &oracle_b, "dup.c", Some(2), "B dup K=2");
    assert_eq!(paths(&new_b_dup_two), vec!["a/dup.c", "b/dup.c"]);
    assert_eq!(new_b_dup_two["truncated"], true);
    let new_b_dup_three = assert_http_oracle(port_b, &oracle_b, "dup.c", Some(3), "B dup K=3");
    assert_eq!(
        paths(&new_b_dup_three),
        vec!["a/dup.c", "b/dup.c", "new/dup.c"]
    );
    assert_eq!(new_b_dup_three["truncated"], false);
    let added_b = assert_http_oracle(port_b, &oracle_b, "added.c", None, "B added");
    assert_eq!(paths(&added_b), vec!["new/added.c"]);
    let unicode_b = assert_http_oracle(port_b, &oracle_b, "中文 空格.c", None, "B unicode");
    assert_eq!(
        paths(&unicode_b),
        vec!["other/中文 空格.c", "src/中文 空格.c"]
    );
    let literal_b = assert_http_oracle(
        port_b,
        &oracle_b,
        "100%_literal.c",
        None,
        "B literal percent",
    );
    assert_eq!(paths(&literal_b), vec!["lit/100%_literal.c"]);
    assert_typed_error(
        port_b,
        &basename_uri(&fx.gen_a, "dup.c", None),
        409,
        "snapshot_mismatch",
        "server B with old pin A",
    );

    // Dirty worktree must not leak into either fixed server/pin.
    write(&fx.repo, "old/rename_me.c", "dirty recreation\n");
    write(&fx.repo, "dirty/中文 空格.c", "dirty unicode\n");
    write(&fx.repo, "new/renamed.c", "dirty tracked content\n");
    assert_eq!(git(&fx.repo, &["rev-parse", "HEAD"]), head_b);
    assert_eq!(fs::read_to_string(fx.index.join("CURRENT")).unwrap(), gen_b);
    let dirty_a = assert_http_oracle(port_a, &oracle_a, "rename_me.c", None, "A dirty");
    assert_eq!(paths(&dirty_a), vec!["old/rename_me.c"]);
    let dirty_b_old =
        assert_http_oracle(port_b, &oracle_b, "rename_me.c", None, "B dirty old absent");
    assert_eq!(dirty_b_old["files"], json!([]));
    let dirty_b_renamed =
        assert_http_oracle(port_b, &oracle_b, "renamed.c", None, "B dirty renamed");
    assert_eq!(paths(&dirty_b_renamed), vec!["new/renamed.c"]);
    let dirty_b_unicode =
        assert_http_oracle(port_b, &oracle_b, "中文 空格.c", None, "B dirty unicode");
    assert_eq!(
        paths(&dirty_b_unicode),
        vec!["other/中文 空格.c", "src/中文 空格.c"]
    );

    // Strict typed errors on the live server.
    assert_typed_error(
        port_b,
        "/api/v1/files/basename?basename=dup.c",
        400,
        "bad_request",
        "missing snapshot_id",
    );
    for uri in [
        format!("/api/v1/files/basename?snapshot_id={gen_b}&basename="),
        format!("/api/v1/files/basename?snapshot_id={gen_b}&basename=a%2Fdup.c"),
        format!("/api/v1/files/basename?snapshot_id={gen_b}&basename=a%5Cdup.c"),
        format!("/api/v1/files/basename?snapshot_id={gen_b}&basename=dup%00.c"),
        format!("/api/v1/files/basename?snapshot_id={gen_b}&basename=dup.c&limit=0"),
        format!("/api/v1/files/basename?snapshot_id={gen_b}&basename=dup.c&limit=101"),
        format!("/api/v1/files/basename?snapshot_id={gen_b}&basename=dup.c&limit=abc"),
        format!("/api/v1/files/basename?snapshot_id={gen_b}&basename=dup.c&limit=%2B1"),
        format!("/api/v1/files/basename?snapshot_id={gen_b}&basename=dup.c&limit=1&limit=2"),
        format!("/api/v1/files/basename?snapshot_id={gen_b}&basename=bad%ZZ"),
        format!("/api/v1/files/basename?snapshot_id={gen_b}&basename=%FF"),
        format!("/api/v1/files/basename?snapshot_id={gen_b}&basename=dup.c&offset=1"),
        format!("/api/v1/files/basename?snapshot_id={gen_b}&basename=dup.c&cursor=x"),
        format!("/api/v1/files/basename?snapshot_id={gen_b}&basename=dup.c&%70refix=a"),
    ] {
        assert_typed_error(port_b, &uri, 400, "bad_request", "invalid basename query");
    }

    // Advance CURRENT again to generation C; both fixed servers ignore it and
    // reject pin C, never opening/switching the index per request.
    fs::rename(
        fx.repo.join("new/renamed.c"),
        fx.repo.join("new/renamed_c.c"),
    )
    .unwrap();
    write(&fx.repo, "c_only.c", "c only\n");
    commit_all(&fx.repo, "generation C");
    let gen_c = build_generation(&fx.repo, &fx.index);
    assert_ne!(gen_b, gen_c);
    assert_eq!(fs::read_to_string(fx.index.join("CURRENT")).unwrap(), gen_c);
    for (port, oracle, snapshot, label) in [
        (port_a, &oracle_a, &fx.gen_a, "A server"),
        (port_b, &oracle_b, &gen_b, "B server"),
    ] {
        let fixed = assert_http_oracle(port, oracle, "dup.c", None, label);
        assert_eq!(fixed["snapshot_id"], snapshot.as_str());
        assert_typed_error(
            port,
            &basename_uri(&gen_c, "dup.c", None),
            409,
            "snapshot_mismatch",
            "pin C on fixed server",
        );
    }
    let a_after_c = assert_http_oracle(port_a, &oracle_a, "rename_me.c", None, "A after C");
    assert_eq!(paths(&a_after_c), vec!["old/rename_me.c"]);
    let b_after_c = assert_http_oracle(port_b, &oracle_b, "renamed.c", None, "B after C");
    assert_eq!(paths(&b_after_c), vec!["new/renamed.c"]);
    let b_c_absent = assert_http_oracle(port_b, &oracle_b, "renamed_c.c", None, "B c absent");
    assert_eq!(b_c_absent["files"], json!([]));

    // Existing substring and path-prefix routes are unchanged by #87.
    let (status, legacy) = http_get(
        port_b,
        &format!("/api/v1/files?path=dup.c&snapshot_id={gen_b}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{legacy}");
    let legacy_paths = paths(&legacy);
    assert!(legacy_paths.contains(&"a/dup.c".to_string()));
    assert!(legacy_paths.contains(&"new/dup.c".to_string()));
    assert!(legacy.get("next_offset").is_some());
    assert!(legacy.get("complete").is_some());
    assert!(legacy.get("next_cursor").is_none());
    assert!(legacy.get("work").is_none());

    let (status, prefix) = http_get(
        port_b,
        &format!("/api/v1/files/prefix?prefix=a/&snapshot_id={gen_b}&limit=10"),
    )
    .unwrap();
    assert_eq!(status, 200, "{prefix}");
    assert_eq!(prefix["prefix"], "a/");
    assert_eq!(prefix["snapshot_id"], gen_b.as_str());
    assert_eq!(paths(&prefix), vec!["a/File.c", "a/dup.c"]);
    assert_eq!(prefix["complete"], true);
    assert!(prefix["next_cursor"].is_null());
    assert!(prefix.get("work").is_some());

    // No HTTP request created/switched generations or rewrote CURRENT: the
    // generation directories are exactly A (server A startup/build), B
    // (generation B build) and C (deliberate generation C build).
    let mut expected_gens = gens_before_queries.clone();
    expected_gens.insert(gen_c.clone());
    assert_eq!(generation_names(&fx.index), expected_gens);
    assert_eq!(fs::read_to_string(fx.index.join("CURRENT")).unwrap(), gen_c);
    assert_ne!(gens_before_queries, gens_before_http);
    drop(server_a);
    drop(server_b);
}

#[test]
fn cli_serve_files_basename_head_405_capabilities_and_no_side_effects() {
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let server = start_server(binary, &fx.index, &fx.repo, port, Some(&fx.gen_a));
    let oracle = Searcher::open_generation(Path::new(""), &fx.index, &fx.gen_a).unwrap();
    let uri = basename_uri(&fx.gen_a, "dup.c", Some(1));

    // HEAD is explicitly 405 + Allow: GET with an empty body and does not run
    // the GET handler or change any state; GET afterwards still matches #86.
    let (status, headers, body) = http_request(port, "HEAD", &uri).unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty(), "HEAD body must be empty");
    let bad_head = format!(
        "/api/v1/files/basename?snapshot_id={}&basename=bad%ZZ&limit=999",
        fx.gen_a
    );
    let (status, headers, body) = http_request(port, "HEAD", &bad_head).unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty(), "HEAD body must be empty");
    let after_head = assert_http_oracle(port, &oracle, "dup.c", Some(1), "GET after HEAD");
    assert_eq!(paths(&after_head), vec!["a/dup.c"]);
    assert_eq!(after_head["truncated"], true);

    let (status, caps) = http_get(port, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["snapshot_id"], fx.gen_a);
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == "/api/v1/files/basename"));
    assert_eq!(caps["features"]["file_basename_top_k"], true);
    assert_eq!(
        caps["limits"]["basename_limit_default"],
        DEFAULT_BASENAME_LIMIT
    );
    assert_eq!(caps["limits"]["basename_limit_max"], MAX_BASENAME_LIMIT);
    drop(server);
}
