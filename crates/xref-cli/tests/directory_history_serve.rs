//! Real `xref serve` TCP tests for `GET /api/v1/directory/history` (#93).
//!
//! Exercises real Git repositories, pinned generations (including retained
//! serving and later C/dirty drift), exact parity with the #92 library oracle
//! and an independent Git tree-OID oracle, strict query/budget/error controls,
//! explicit HEAD 405 + Allow GET, shallow partial results, missing target tree
//! typed errors, and regression of #70/#84 routes.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use xref_index::history::{
    directory_first_parent_history_for_snapshot, DirectoryHistory, DirectoryHistoryOptions,
    DIRECTORY_RENAME_BOUNDARY_NOTE,
};
use xref_index::pipeline::{build_index, IndexOptions};

const TARGET: &str = "src/中文 空格%目录";
const SIBLING: &str = "src/中文 空格%目录_extra";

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

fn git_optional(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(
        root,
        &["config", "user.email", "directory-serve@example.test"],
    );
    git(root, &["config", "user.name", "Directory Serve Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn build_generation(root: &Path, index: &Path) -> (String, Value) {
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    let generation = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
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

fn directory_uri(snapshot: &str, path: &str, extra: &str) -> String {
    format!(
        "/api/v1/directory/history?snapshot_id={snapshot}&path={}{extra}",
        query_encode(path)
    )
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

fn http_get(port: u16, path: &str) -> io::Result<(u16, Value, String)> {
    let (status, _, body) = http_request(port, "GET", path)?;
    let value: Value = serde_json::from_slice(&body)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    let text = String::from_utf8_lossy(&body).to_string();
    Ok((status, value, text))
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
        if let Ok((200, body, _)) = http_get(port, "/api/v1/health") {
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

fn tree_snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let file_type = entry.file_type().unwrap();
            assert!(!file_type.is_symlink(), "unexpected symlink: {path:?}");
            let rel = path.strip_prefix(root).unwrap().to_string_lossy();
            let rel = rel.replace('\\', "/");
            if file_type.is_dir() {
                out.insert(format!("{rel}/"), b"dir".to_vec());
                walk(root, &path, out);
            } else {
                out.insert(rel, fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn expected_history_json(snapshot_id: &str, history: &DirectoryHistory) -> Value {
    json!({
        "snapshot_id": snapshot_id,
        "recorded_commit": history.recorded_commit,
        "path": history.path,
        "max_commits_scanned": history.max_commits_scanned,
        "max_output_bytes": history.max_output_bytes,
        "entries": history.entries,
        "commits_scanned": history.commits_scanned,
        "output_bytes": history.output_bytes,
        "has_next": history.has_next,
        "range_exhausted": history.range_exhausted,
        "complete": history.complete,
        "truncated": history.truncated,
        "shallow": history.shallow,
        "renames_followed": history.renames_followed,
        "rename_boundary_note": history.rename_boundary_note,
        "incomplete_reasons": history
            .incomplete_reasons
            .iter()
            .map(|reason| reason.as_str())
            .collect::<Vec<_>>(),
    })
}

fn oracle_tree_oid(repo: &Path, commit: &str, path: &str) -> Option<String> {
    let spec = format!("{commit}:{path}");
    let oid = git_optional(repo, &["rev-parse", "--verify", &spec])?;
    let kind = git_optional(repo, &["cat-file", "-t", &oid])?;
    (kind == "tree").then_some(oid)
}

fn oracle_first_parent_hits(repo: &Path, anchor: &str, path: &str) -> Vec<String> {
    let sequence = git(repo, &["rev-list", "--first-parent", anchor]);
    let commits: Vec<&str> = sequence
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let mut hits = Vec::new();
    for (index, commit) in commits.iter().enumerate() {
        let current = oracle_tree_oid(repo, commit, path);
        let first_parent = if index + 1 < commits.len() {
            oracle_tree_oid(repo, commits[index + 1], path)
        } else {
            None
        };
        if current != first_parent {
            hits.push((*commit).to_string());
        }
    }
    hits
}

fn entry_commits(body: &Value) -> Vec<String> {
    body["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["commit"].as_str().unwrap().to_string())
        .collect()
}

fn assert_response_contract(body: &Value, repo: &Path) {
    for forbidden in ["root", "repo", "next_page_token", "cursor", "next_cursor"] {
        assert!(
            body.get(forbidden).is_none(),
            "unexpected {forbidden}: {body}"
        );
    }
    assert!(!body
        .to_string()
        .contains(&repo.canonicalize().unwrap().to_string_lossy().to_string()));
}

fn assert_http_oracle(
    port: u16,
    uri: &str,
    snapshot: &str,
    oracle: &DirectoryHistory,
    label: &str,
) -> Value {
    let (status, body, text) = http_get(port, uri).unwrap();
    assert_eq!(status, 200, "{label}: {body}");
    assert_eq!(body, expected_history_json(snapshot, oracle), "{label}");
    assert!(!text.contains("\\\"root\\\""));
    body
}

struct Fixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    manifest_a: Value,
    gen_b: String,
    manifest_b: Value,
    gen_c: String,
    manifest_c: Value,
    merge: String,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, &format!("{TARGET}/deep/a.txt"), "a0\n");
    write(&repo, &format!("{SIBLING}/noise.txt"), "n0\n");
    write(&repo, "src/file.txt", "int file;\n");
    write(&repo, "other.txt", "o0\n");
    let _c0 = commit_all(&repo, "root add target");
    write(&repo, &format!("{TARGET}/deep/a.txt"), "a1\n");
    let _c1 = commit_all(&repo, "edit target nested");
    let (gen_a, manifest_a) = build_generation(&repo, &index);

    write(&repo, &format!("{SIBLING}/noise.txt"), "n1\n");
    let _c2 = commit_all(&repo, "edit sibling only");
    let main_branch = git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    git(&repo, &["checkout", "-q", "-b", "feature_target"]);
    write(&repo, &format!("{TARGET}/feature.txt"), "feature\n");
    let _feature = commit_all(&repo, "side branch target change");
    git(&repo, &["checkout", "-q", &main_branch]);
    write(&repo, "other.txt", "o1\n");
    let _m1 = commit_all(&repo, "main other before merge");
    git(
        &repo,
        &[
            "merge",
            "--no-ff",
            "-q",
            "feature_target",
            "-m",
            "merge target change",
        ],
    );
    let merge = git(&repo, &["rev-parse", "HEAD"]);
    let (gen_b, manifest_b) = build_generation(&repo, &index);

    git(&repo, &["rm", "-r", "-q", "--", TARGET]);
    let _deleted = commit_all(&repo, "delete target");
    write(&repo, &format!("{TARGET}/new.txt"), "new\n");
    let _recreated = commit_all(&repo, "recreate target");
    write(&repo, "other.txt", "o2\n");
    let _other = commit_all(&repo, "edit other after recreate");
    let (gen_c, manifest_c) = build_generation(&repo, &index);

    // Dirty worktree after pinned C: must never leak into B or C history.
    write(&repo, &format!("{TARGET}/dirty.txt"), "dirty\n");
    write(&repo, "untracked.txt", "untracked\n");
    Fixture {
        _tmp: tmp,
        repo,
        index,
        gen_a,
        manifest_a,
        gen_b,
        manifest_b,
        gen_c,
        manifest_c,
        merge,
    }
}

#[test]
fn cli_serve_directory_history_real_git_two_pins_oracle_head_budget_and_errors() {
    let fx = fixture();
    let binary = env!("CARGO_BIN_EXE_xref");
    let oracle_a = directory_first_parent_history_for_snapshot(
        &fx.repo,
        &fx.manifest_a,
        TARGET,
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    let oracle_b = directory_first_parent_history_for_snapshot(
        &fx.repo,
        &fx.manifest_b,
        TARGET,
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    let oracle_c = directory_first_parent_history_for_snapshot(
        &fx.repo,
        &fx.manifest_c,
        TARGET,
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    assert!(oracle_b.complete && oracle_c.complete);
    assert_eq!(oracle_b.recorded_commit, fx.merge);
    assert_eq!(
        entry_commits(&expected_history_json(&fx.gen_b, &oracle_b)),
        oracle_first_parent_hits(&fx.repo, &oracle_b.recorded_commit, TARGET)
    );
    assert_eq!(
        entry_commits(&expected_history_json(&fx.gen_c, &oracle_c)),
        oracle_first_parent_hits(&fx.repo, &oracle_c.recorded_commit, TARGET)
    );

    let before_git = tree_snapshot(&fx.repo.join(".git"));
    let before_repo = tree_snapshot(&fx.repo);
    let port_b = free_port();
    let server_b = start_server(binary, &fx.index, &fx.repo, port_b, Some(&fx.gen_b));

    // Capabilities: independent directory_history feature/limits/endpoint plus
    // unchanged #70 history fields.
    let (status, caps, _) = http_get(port_b, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == "/api/v1/directory/history"));
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == "/api/v1/file/history"));
    assert_eq!(caps["features"]["directory_history"], true);
    assert_eq!(caps["features"]["file_history"], true);
    assert_eq!(caps["limits"]["directory_history_commit_scan_default"], 256);
    assert_eq!(caps["limits"]["directory_history_commit_scan_max"], 4096);
    assert_eq!(
        caps["limits"]["directory_history_output_bytes_default"],
        262_144
    );
    assert_eq!(
        caps["limits"]["directory_history_output_bytes_max"],
        1_048_576
    );
    assert_eq!(caps["limits"]["history_commit_scan_default"], 256);
    assert_eq!(caps["limits"]["history_output_bytes_max"], 1_048_576);

    // Serving retained generation B via explicit --snapshot: exact #92 oracle
    // parity, merge recorded once, side branch absent, later C/dirty invisible.
    let uri_b = directory_uri(&fx.gen_b, TARGET, "");
    let body_b = assert_http_oracle(port_b, &uri_b, &fx.gen_b, &oracle_b, "B default");
    assert_response_contract(&body_b, &fx.repo);
    assert_eq!(body_b["path"], TARGET);
    assert_eq!(body_b["max_commits_scanned"], 256);
    assert_eq!(body_b["max_output_bytes"], 262_144);
    assert_eq!(body_b["has_next"], false);
    assert_eq!(body_b["range_exhausted"], true);
    assert_eq!(body_b["complete"], true);
    assert_eq!(body_b["truncated"], false);
    assert_eq!(body_b["shallow"], false);
    assert_eq!(body_b["renames_followed"], false);
    assert_eq!(
        body_b["rename_boundary_note"],
        DIRECTORY_RENAME_BOUNDARY_NOTE
    );
    assert_eq!(body_b["incomplete_reasons"], json!([]));
    assert_eq!(entry_commits(&body_b).len(), 3);
    assert!(entry_commits(&body_b).contains(&fx.merge));
    assert!(!body_b.to_string().contains(&fx.gen_c));
    assert!(!body_b
        .to_string()
        .contains(&fx.repo.to_string_lossy().to_string()));

    // Budget controls match #92 partial semantics exactly.
    let scan_oracle = directory_first_parent_history_for_snapshot(
        &fx.repo,
        &fx.manifest_b,
        TARGET,
        DirectoryHistoryOptions {
            max_commits_scanned: 1,
            ..Default::default()
        },
    )
    .unwrap();
    let scan_uri = directory_uri(&fx.gen_b, TARGET, "&max_commits_scanned=1");
    let scan_body = assert_http_oracle(port_b, &scan_uri, &fx.gen_b, &scan_oracle, "B scan=1");
    assert_eq!(scan_body["commits_scanned"], 1);
    assert_eq!(scan_body["has_next"], false);
    assert_eq!(scan_body["range_exhausted"], false);
    assert_eq!(scan_body["complete"], false);
    assert_eq!(scan_body["truncated"], true);
    assert_eq!(
        scan_body["incomplete_reasons"],
        json!(["commit_scan_limit_reached"])
    );
    let bytes_oracle = directory_first_parent_history_for_snapshot(
        &fx.repo,
        &fx.manifest_b,
        TARGET,
        DirectoryHistoryOptions {
            max_output_bytes: 1,
            ..Default::default()
        },
    )
    .unwrap();
    let bytes_uri = directory_uri(&fx.gen_b, TARGET, "&max_output_bytes=1");
    let bytes_body = assert_http_oracle(port_b, &bytes_uri, &fx.gen_b, &bytes_oracle, "B bytes=1");
    assert_eq!(bytes_body["entries"], json!([]));
    assert_eq!(bytes_body["output_bytes"], 0);
    assert_eq!(bytes_body["has_next"], true);
    assert_eq!(bytes_body["range_exhausted"], false);
    assert_eq!(bytes_body["complete"], false);
    assert_eq!(bytes_body["truncated"], true);
    assert_eq!(
        bytes_body["incomplete_reasons"],
        json!(["output_byte_limit_reached"])
    );

    // Wrong/old pins are typed 409 and never switch to B/CURRENT or dirty.
    for wrong in [fx.gen_a.as_str(), fx.gen_c.as_str(), "gen-missing"] {
        let (status, error, _) = http_get(port_b, &directory_uri(wrong, TARGET, "")).unwrap();
        assert_eq!(status, 409, "{wrong}: {error}");
        assert_eq!(error["code"], "snapshot_mismatch");
        assert_eq!(error["retryable"], false);
        assert!(error.get("entries").is_none());
    }

    // Query/param/path error controls.
    for uri in [
        format!("/api/v1/directory/history?path={}", query_encode(TARGET)),
        format!("/api/v1/directory/history?snapshot_id={}&path=", fx.gen_b),
        format!("/api/v1/directory/history?snapshot_id={}&path=.", fx.gen_b),
        format!("/api/v1/directory/history?snapshot_id={}&path=..%2Fx", fx.gen_b),
        directory_uri(&fx.gen_b, TARGET, "&max_commits_scanned=0"),
        directory_uri(&fx.gen_b, TARGET, "&max_commits_scanned=4097"),
        directory_uri(&fx.gen_b, TARGET, "&max_commits_scanned=abc"),
        directory_uri(&fx.gen_b, TARGET, "&max_commits_scanned=%2B1"),
        directory_uri(&fx.gen_b, TARGET, "&max_output_bytes=0"),
        directory_uri(&fx.gen_b, TARGET, "&max_output_bytes=1048577"),
        directory_uri(&fx.gen_b, TARGET, "&max_output_bytes=1.0"),
        directory_uri(&fx.gen_b, TARGET, "&limit=1"),
        directory_uri(&fx.gen_b, TARGET, "&root=/tmp"),
        directory_uri(&fx.gen_b, TARGET, "&repo=other"),
        directory_uri(&fx.gen_b, TARGET, "&path=again"),
        format!(
            "/api/v1/directory/history?snapshot_id={}&path=src%2Ffile.txt&path=src%2Ffile.txt",
            fx.gen_b
        ),
        format!(
            "/api/v1/directory/history?snapshot_id={}&path=src%2Ffile.txt&max_commits_scanned=1&max_commits_scanned=2",
            fx.gen_b
        ),
        format!(
            "/api/v1/directory/history?snapshot_id={}&path=%E4",
            fx.gen_b
        ),
        format!(
            "/api/v1/directory/history?snapshot_id={}&path=%ZZ",
            fx.gen_b
        ),
    ] {
        let (status, error, _) = http_get(port_b, &uri).unwrap();
        assert_eq!(status, 400, "{uri}: {error}");
        assert_eq!(error["code"], "bad_request", "{uri}: {error}");
        assert_eq!(error["retryable"], false, "{uri}: {error}");
        assert!(error.get("entries").is_none());
    }
    for bad_path in ["src/file.txt", "src/missing"] {
        let (status, error, _) = http_get(port_b, &directory_uri(&fx.gen_b, bad_path, "")).unwrap();
        assert_eq!(status, 404, "{bad_path}: {error}");
        assert_eq!(error["code"], "not_found", "{bad_path}: {error}");
        assert!(error.get("entries").is_none());
    }
    let (status, error, _) = http_get(
        port_b,
        &format!("/api/v1/directory/history?snapshot_id={}", fx.gen_b),
    )
    .unwrap();
    assert_eq!(status, 400, "{error}");
    assert_eq!(error["code"], "bad_request");

    // Explicit HEAD 405 + Allow: GET, empty body, zero history work; GET after
    // HEAD still returns the identical body.
    let (status, headers, body) = http_request(port_b, "HEAD", &uri_b).unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let (status, headers, body) =
        http_request(port_b, "HEAD", &format!("{uri_b}&path=%E4")).unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let after_head = assert_http_oracle(port_b, &uri_b, &fx.gen_b, &oracle_b, "B after HEAD");
    assert_eq!(after_head, body_b);

    // Existing routes still work: #70 one-shot file history 200, #84 pages
    // disabled by default 409.
    let (status, file_history, _) = http_get(
        port_b,
        &format!(
            "/api/v1/file/history?snapshot_id={}&path={}",
            fx.gen_b,
            query_encode("src/file.txt")
        ),
    )
    .unwrap();
    assert_eq!(status, 200, "{file_history}");
    assert_eq!(file_history["snapshot_id"], fx.gen_b);
    let (status, pages_error, _) = http_get(
        port_b,
        &format!(
            "/api/v1/file/history/pages?snapshot_id={}&path={}",
            fx.gen_b,
            query_encode("src/file.txt")
        ),
    )
    .unwrap();
    assert_eq!(status, 409, "{pages_error}");
    assert_eq!(pages_error["code"], "file_history_pages_unavailable");

    // Serving CURRENT C (built before the dirty worktree): C history includes
    // delete/recreate, excludes dirty files; B is now an old pin 409.
    let port_c = free_port();
    let server_c = start_server(binary, &fx.index, &fx.repo, port_c, None);
    let uri_c = directory_uri(&fx.gen_c, TARGET, "");
    let body_c = assert_http_oracle(port_c, &uri_c, &fx.gen_c, &oracle_c, "C default");
    assert_response_contract(&body_c, &fx.repo);
    assert_eq!(entry_commits(&body_c).len(), 5);
    assert!(!body_c.to_string().contains("dirty.txt"));
    assert!(!body_c.to_string().contains("untracked.txt"));
    let (status, error, _) = http_get(port_c, &directory_uri(&fx.gen_b, TARGET, "")).unwrap();
    assert_eq!(status, 409, "{error}");
    assert_eq!(error["code"], "snapshot_mismatch");

    assert_eq!(tree_snapshot(&fx.repo.join(".git")), before_git);
    assert_eq!(tree_snapshot(&fx.repo), before_repo);
    assert_eq!(
        git(&fx.repo, &["rev-parse", "HEAD"]),
        fx.manifest_c["source_revision"]["commit"].as_str().unwrap()
    );
    assert!(!fx.repo.join(".git").join("index.lock").exists());
    drop(server_b);
    drop(server_c);
    // Keep explicit oracle A exercised for pin identity consistency.
    assert_eq!(oracle_a.entries.len(), 2);
    assert_ne!(fx.gen_a, fx.gen_b);
}

#[test]
fn cli_serve_directory_history_shallow_missing_tree_and_head_zero_work() {
    let binary = env!("CARGO_BIN_EXE_xref");
    let tmp = tempfile::tempdir().unwrap();

    // Shallow repository partial result parity over real TCP.
    let shallow_repo = tmp.path().join("shallow-repo");
    let shallow_index = tmp.path().join("shallow-index");
    init_repo(&shallow_repo);
    write(&shallow_repo, "src/area/a.txt", "v0\n");
    let _s1 = commit_all(&shallow_repo, "root add area");
    write(&shallow_repo, "src/area/a.txt", "v1\n");
    let boundary = commit_all(&shallow_repo, "boundary edit area");
    write(&shallow_repo, "other.txt", "other\n");
    let _s3 = commit_all(&shallow_repo, "edit other");
    write(&shallow_repo, "src/area/a.txt", "v2\n");
    let _s4 = commit_all(&shallow_repo, "head edit area");
    fs::write(
        shallow_repo.join(".git").join("shallow"),
        format!("{boundary}\n"),
    )
    .unwrap();
    let (shallow_gen, shallow_manifest) = build_generation(&shallow_repo, &shallow_index);
    let shallow_oracle = directory_first_parent_history_for_snapshot(
        &shallow_repo,
        &shallow_manifest,
        "src/area",
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    assert!(shallow_oracle.shallow && !shallow_oracle.complete);
    let shallow_port = free_port();
    let shallow_server = start_server(binary, &shallow_index, &shallow_repo, shallow_port, None);
    let shallow_uri = directory_uri(&shallow_gen, "src/area", "");
    let shallow_body = assert_http_oracle(
        shallow_port,
        &shallow_uri,
        &shallow_gen,
        &shallow_oracle,
        "shallow default",
    );
    assert_response_contract(&shallow_body, &shallow_repo);
    assert_eq!(shallow_body["shallow"], true);
    assert_eq!(shallow_body["complete"], false);
    assert_eq!(shallow_body["truncated"], false);
    assert_eq!(
        shallow_body["incomplete_reasons"],
        json!(["shallow_repository"])
    );
    for (extra, options) in [
        (
            "&max_commits_scanned=1",
            DirectoryHistoryOptions {
                max_commits_scanned: 1,
                ..Default::default()
            },
        ),
        (
            "&max_output_bytes=1",
            DirectoryHistoryOptions {
                max_output_bytes: 1,
                ..Default::default()
            },
        ),
    ] {
        let oracle = directory_first_parent_history_for_snapshot(
            &shallow_repo,
            &shallow_manifest,
            "src/area",
            options,
        )
        .unwrap();
        let uri = directory_uri(&shallow_gen, "src/area", extra);
        let body = assert_http_oracle(
            shallow_port,
            &uri,
            &shallow_gen,
            &oracle,
            "shallow partial budget",
        );
        assert_eq!(body["complete"], false);
        assert!(body["incomplete_reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason == "shallow_repository"));
    }
    let (status, headers, body) = http_request(shallow_port, "HEAD", &shallow_uri).unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let after_head = assert_http_oracle(
        shallow_port,
        &shallow_uri,
        &shallow_gen,
        &shallow_oracle,
        "shallow after HEAD",
    );
    assert_eq!(after_head["shallow"], true);

    // Missing directly compared target tree object -> typed 409 over real TCP;
    // valid sibling directory remains a 200 positive control. HEAD returns
    // 405 Allow GET without Git/history work even for missing tree state.
    let missing_repo = tmp.path().join("missing-tree-repo");
    let missing_index = tmp.path().join("missing-tree-index");
    init_repo(&missing_repo);
    write(&missing_repo, "src/target/a.txt", "target\n");
    write(&missing_repo, "src/other/b.txt", "other\n");
    let _m1 = commit_all(&missing_repo, "add target and other");
    write(&missing_repo, "src/target/c.txt", "target 2\n");
    let missing_head = commit_all(&missing_repo, "edit target");
    let (missing_gen, _) = build_generation(&missing_repo, &missing_index);
    let target_tree = git(
        &missing_repo,
        &["rev-parse", &format!("{missing_head}:src/target")],
    );
    let tree_object = missing_repo
        .join(".git")
        .join("objects")
        .join(&target_tree[..2])
        .join(&target_tree[2..]);
    assert!(tree_object.is_file(), "expected loose target tree object");
    fs::remove_file(&tree_object).unwrap();
    let missing_port = free_port();
    let missing_server = start_server(binary, &missing_index, &missing_repo, missing_port, None);
    let target_uri = directory_uri(&missing_gen, "src/target", "");
    let (status, headers, body) = http_request(missing_port, "HEAD", &target_uri).unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let (status, error, _) = http_get(missing_port, &target_uri).unwrap();
    assert_eq!(status, 409, "{error}");
    assert_eq!(error["code"], "history_object_missing");
    assert_eq!(error["retryable"], false);
    assert!(error.get("entries").is_none());
    let (status, other, _) =
        http_get(missing_port, &directory_uri(&missing_gen, "src/other", "")).unwrap();
    assert_eq!(status, 200, "{other}");
    assert_eq!(other["complete"], true);
    assert_eq!(entry_commits(&other).len(), 1);
    drop(shallow_server);
    drop(missing_server);
}
