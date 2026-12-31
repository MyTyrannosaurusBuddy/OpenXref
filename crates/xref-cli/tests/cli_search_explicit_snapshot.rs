//! Real CLI process + public temp Git + real TCP `xref serve` oracle tests for
//! the explicit `--snapshot` contract of machine `xref search --json` (#265).

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

fn write(root: &Path, rel: &str, content: &[u8]) {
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

fn init_git(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "cli-search@example.test"]);
    git(root, &["config", "user.name", "CLI Search Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
}

fn percent_encode(raw: &str) -> String {
    let mut out = String::new();
    for byte in raw.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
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

fn http_get_json(port: u16, path: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).unwrap();
    stream.flush().unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let header_end = find_subsequence(&raw, b"\r\n\r\n").expect("HTTP response headers");
    let headers_text = std::str::from_utf8(&raw[..header_end]).unwrap();
    let status = headers_text
        .split("\r\n")
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .expect("valid status line");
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
        body = decode_chunked(&body).unwrap();
    } else if let Some(length) = content_length {
        assert!(body.len() >= length, "truncated HTTP body");
        body.truncate(length);
    }
    let value = serde_json::from_slice(&body).unwrap_or_else(|error| {
        panic!(
            "invalid HTTP JSON for {path}: {error}: {:?}",
            String::from_utf8_lossy(&body)
        )
    });
    (status, value)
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

fn start_server(binary: &str, corpus: &Path, index: &Path, port: u16) -> Server {
    let child = Command::new(binary)
        .args(["serve", "-i"])
        .arg(index)
        .arg("-r")
        .arg(corpus)
        .args(["-p", &port.to_string(), "--bind", "127.0.0.1"])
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
        let probe = TcpStream::connect(("127.0.0.1", port))
            .ok()
            .and_then(|mut stream| {
                stream
                    .set_read_timeout(Some(Duration::from_millis(500)))
                    .ok()?;
                let request = format!(
                    "GET /api/v1/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(request.as_bytes()).ok()?;
                let mut raw = Vec::new();
                stream.read_to_end(&mut raw).ok()?;
                if raw.starts_with(b"HTTP/1.1 200") {
                    Some(())
                } else {
                    None
                }
            });
        if probe.is_some() {
            return server;
        }
        assert!(
            Instant::now() < deadline,
            "xref serve did not become healthy on port {port}"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn run_cli(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_xref"))
        .args(args)
        .output()
        .expect("run xref CLI")
}

fn cli_index_json(corpus: &Path, index: &Path) -> String {
    let corpus_s = corpus.to_str().unwrap();
    let index_s = index.to_str().unwrap();
    let out = run_cli(&["index", corpus_s, "-o", index_s, "--json"]);
    assert!(
        out.status.success(),
        "xref index --json failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.is_empty(),
        "xref index --json stderr must stay clean: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: Value = serde_json::from_slice(&out.stdout).expect("index --json output");
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["kind"], "openxref-index-summary");
    value["generation"]
        .as_str()
        .expect("index summary generation")
        .to_string()
}

fn cli_search_json(
    index: &Path,
    query: &str,
    pin: Option<&str>,
    limit: Option<&str>,
    offset: Option<&str>,
) -> std::process::Output {
    let index_s = index.to_str().unwrap();
    let mut args = vec!["search", query, "-i", index_s, "--json"];
    if let Some(pin) = pin {
        args.push("--snapshot");
        args.push(pin);
    }
    if let Some(limit) = limit {
        args.push("--limit");
        args.push(limit);
    }
    if let Some(offset) = offset {
        args.push("--offset");
        args.push(offset);
    }
    run_cli(&args)
}

fn parse_cli_json(out: &std::process::Output) -> Value {
    assert!(
        out.status.success(),
        "CLI search --json failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.is_empty(),
        "CLI search --json success diagnostics must not pollute stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let first = out
        .stdout
        .iter()
        .copied()
        .find(|byte| !byte.is_ascii_whitespace());
    assert_eq!(first, Some(b'{'), "stdout must be pure JSON object");
    serde_json::from_slice(&out.stdout).expect("CLI stdout is one JSON document")
}

fn assert_cli_rejected(out: &std::process::Output, context: &str, needles: &[&str]) {
    assert!(
        !out.status.success(),
        "{context}: expected nonzero exit, stdout={:?}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        out.stdout.is_empty(),
        "{context}: errors must not print a partial JSON response: {:?}",
        String::from_utf8_lossy(&out.stdout)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.trim().is_empty(), "{context}: missing stderr");
    for needle in needles {
        assert!(
            stderr.contains(needle),
            "{context}: stderr {stderr:?} must contain {needle:?}"
        );
    }
}

fn http_search(port: u16, snapshot: &str, query: &str, limit: usize, offset: usize) -> Value {
    let uri = format!(
        "/api/v1/search?q={}&snapshot_id={}&limit={limit}&offset={offset}",
        percent_encode(query),
        percent_encode(snapshot)
    );
    let (status, payload) = http_get_json(port, &uri);
    assert_eq!(status, 200, "HTTP search failed for {uri}: {payload}");
    payload
}

fn compare_cli_http_parity(index: &Path, port: u16, generation: &str) {
    let cases: &[(&str, usize, usize)] = &[
        ("needle", 1, 0),
        ("needle", 1, 1),
        ("needle", 2, 1),
        ("needle", 100, 0),
        ("zzzz_no_such_needle_265", 10, 0),
    ];
    for (query, limit, offset) in cases {
        let http = http_search(port, generation, query, *limit, *offset);
        assert_eq!(
            http["snapshot_id"], generation,
            "HTTP snapshot id must match opened generation"
        );
        let limit_s = limit.to_string();
        let offset_s = offset.to_string();
        let out = cli_search_json(
            index,
            query,
            Some(generation),
            Some(limit_s.as_str()),
            Some(offset_s.as_str()),
        );
        let cli = parse_cli_json(&out);
        assert_eq!(
            cli, http,
            "CLI and HTTP /api/v1/search must be field-equal for query={query:?} limit={limit} offset={offset}"
        );
    }

    let full = http_search(port, generation, "needle", 100, 0);
    assert_eq!(full["complete"], true, "{full}");
    assert!(full["truncated"].is_boolean(), "{full}");
    let hits = full["hits"].as_array().expect("hits array");
    let unicode_hit = hits
        .iter()
        .find(|hit| {
            hit["text"]
                .as_str()
                .is_some_and(|text| text.contains("😀 needle"))
        })
        .unwrap_or_else(|| panic!("missing Unicode/CRLF hit in {full}"));
    assert_eq!(unicode_hit["start_line"], 1, "{unicode_hit}");
    assert_eq!(
        unicode_hit["start_character"], 9,
        "CRLF + UTF-16 emoji prefix offset: {unicode_hit}"
    );
    assert!(
        !unicode_hit["text"].as_str().unwrap().contains('\r'),
        "hit text must not contain CR: {unicode_hit}"
    );
    let no_hit = http_search(port, generation, "zzzz_no_such_needle_265", 10, 0);
    assert_eq!(no_hit["hits"], serde_json::json!([]));
    assert_eq!(no_hit["complete"], true);
    assert_eq!(no_hit["next_offset"], Value::Null);
}

fn tree_bytes(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                walk(base, &path, out);
            } else {
                let rel = path
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

#[test]
fn cli_search_json_requires_explicit_literal_snapshot_and_matches_real_http_git() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_git(&corpus);
    let binary = env!("CARGO_BIN_EXE_xref");

    // Generation A: Unicode + CRLF + deterministic Git commit.
    let a_c = "// 中文 café 😀\r\nfirst 😀 needle α\r\nsecond needle β\r\nthird needle γ\r\n";
    write(&corpus, "src/a.c", a_c.as_bytes());
    write(&corpus, "only_a.txt", b"needle generation_a_only\r\n");
    commit_all(&corpus, "generation A");
    let gen_a = cli_index_json(&corpus, &index);

    let port_a = free_port();
    let server_a = start_server(binary, &corpus, &index, port_a);
    let (status, stats) = http_get_json(port_a, "/api/v1/stats");
    assert_eq!(status, 200);
    assert_eq!(stats["snapshot_id"], gen_a);
    compare_cli_http_parity(&index, port_a, &gen_a);
    drop(server_a);

    // Generation B: remove A-only file, change content, add B-only file.
    fs::remove_file(corpus.join("only_a.txt")).unwrap();
    let b_c = "// 中文 café 😀\r\nfirst 😀 needle alpha_B\r\nsecond needle beta_B\r\nfourth needle delta_B\r\n";
    write(&corpus, "src/a.c", b_c.as_bytes());
    write(&corpus, "only_b.txt", b"needle generation_b_only\r\n");
    commit_all(&corpus, "generation B");
    let gen_b = cli_index_json(&corpus, &index);
    assert_ne!(gen_a, gen_b);

    let port_b = free_port();
    let server_b = start_server(binary, &corpus, &index, port_b);
    let (status, stats) = http_get_json(port_b, "/api/v1/stats");
    assert_eq!(status, 200);
    assert_eq!(stats["snapshot_id"], gen_b);
    compare_cli_http_parity(&index, port_b, &gen_b);
    let first_b = parse_cli_json(&cli_search_json(
        &index,
        "needle",
        Some(&gen_b),
        Some("1"),
        Some("0"),
    ));
    assert_eq!(first_b["next_offset"], 1);
    assert_eq!(first_b["complete"], false);
    let second_b_out = cli_search_json(&index, "needle", Some(&gen_b), Some("1"), Some("1"));
    let second_b = parse_cli_json(&second_b_out);
    assert_eq!(second_b["snapshot_id"], gen_b);
    drop(server_b);

    // Generation C: publish a new CURRENT; B's offset continuation must not
    // silently continue on C.
    fs::remove_file(corpus.join("only_b.txt")).unwrap();
    let c_c = "// 中文 café 😀\r\nfirst 😀 needle alpha_C\r\nsecond needle beta_C\r\n";
    write(&corpus, "src/a.c", c_c.as_bytes());
    write(&corpus, "only_c.txt", b"needle generation_c_only\r\n");
    commit_all(&corpus, "generation C");
    let gen_c = cli_index_json(&corpus, &index);
    assert_ne!(gen_b, gen_c);
    assert_ne!(gen_a, gen_c);

    let port_c = free_port();
    let server_c = start_server(binary, &corpus, &index, port_c);
    let (status, stats) = http_get_json(port_c, "/api/v1/stats");
    assert_eq!(status, 200);
    assert_eq!(stats["snapshot_id"], gen_c);
    compare_cli_http_parity(&index, port_c, &gen_c);
    drop(server_c);

    // Warm one successful read, then ensure every pinned rejection leaves the
    // source tree, CURRENT and all index files byte-identical.
    let warm = parse_cli_json(&cli_search_json(
        &index,
        "needle",
        Some(&gen_c),
        Some("1"),
        Some("0"),
    ));
    assert_eq!(warm["snapshot_id"], gen_c);
    let source_before = tree_bytes(&corpus);
    let index_before = tree_bytes(&index);
    let current_before = fs::read(index.join("CURRENT")).unwrap();

    let padded_leading = format!(" {gen_a}");
    let padded_trailing = format!("{gen_c} ");
    let padded_both = format!("  {gen_c}  ");
    let padded_tab = format!("\t{gen_c}\t");
    for (label, pin) in [
        ("stale A", gen_a.as_str()),
        ("stale B", gen_b.as_str()),
        ("wrong", "gen-not-current"),
        ("padded leading", padded_leading.as_str()),
        ("padded trailing", padded_trailing.as_str()),
        ("padded both", padded_both.as_str()),
        ("padded tab", padded_tab.as_str()),
    ] {
        let out = cli_search_json(&index, "needle", Some(pin), None, None);
        assert_cli_rejected(&out, label, &["snapshot mismatch"]);
    }

    // Missing/blank pins are rejected before opening/reading the index.
    for (label, pin) in [
        ("missing", None),
        ("empty", Some("")),
        ("spaces", Some("   ")),
        ("tab", Some("\t")),
        ("unicode blank", Some("\u{00a0}")),
    ] {
        let out = cli_search_json(&index, "needle", pin, None, None);
        assert_cli_rejected(&out, label, &["--snapshot"]);
    }

    // Offset continuation with a stale or absent pin never prints C hits.
    for (label, pin) in [
        ("stale continuation", Some(gen_b.as_str())),
        ("missing continuation", None),
        ("blank continuation", Some("   ")),
    ] {
        let out = cli_search_json(&index, "needle", pin, Some("1"), Some("1"));
        assert_cli_rejected(&out, label, &["snapshot"]);
    }

    assert_eq!(
        fs::read(index.join("CURRENT")).unwrap(),
        current_before,
        "rejections must not rewrite CURRENT"
    );
    assert_eq!(
        tree_bytes(&index),
        index_before,
        "pinned rejections must not write the index tree"
    );
    assert_eq!(
        tree_bytes(&corpus),
        source_before,
        "pinned rejections must not write source files"
    );

    // Legacy text search without a pin still reads CURRENT and keeps its
    // human formatting; an explicit matching pin produces the same stdout.
    let text_out = run_cli(&["search", "needle", "-i", index.to_str().unwrap()]);
    assert!(
        text_out.status.success(),
        "legacy text search failed: {}",
        String::from_utf8_lossy(&text_out.stderr)
    );
    let text_stdout = String::from_utf8(text_out.stdout).unwrap();
    assert!(text_stdout.contains("only_c.txt:"), "{text_stdout}");
    assert!(text_stdout.contains("src/a.c:"), "{text_stdout}");
    assert!(
        !text_stdout.trim_start().starts_with('{'),
        "legacy text output must remain text: {text_stdout}"
    );
    let text_stderr = String::from_utf8_lossy(&text_out.stderr);
    assert!(
        text_stderr.contains(&format!("generation {gen_c}")),
        "{text_stderr}"
    );
    let text_pinned = run_cli(&[
        "search",
        "needle",
        "-i",
        index.to_str().unwrap(),
        "--snapshot",
        &gen_c,
    ]);
    assert!(
        text_pinned.status.success(),
        "pinned legacy text search failed: {}",
        String::from_utf8_lossy(&text_pinned.stderr)
    );
    assert_eq!(text_pinned.stdout, text_stdout.as_bytes());

    // Without an index, every invalid pin still rejects with empty stdout.
    let missing_index: PathBuf = tmp.path().join("no-such-index");
    for (label, pin, needles) in [
        ("missing no index", None, vec!["--snapshot"]),
        ("empty no index", Some(""), vec!["--snapshot"]),
        ("blank no index", Some("  "), vec!["--snapshot"]),
        ("padded no index", Some(" gen-x "), vec![]),
        ("stale no index", Some(gen_a.as_str()), vec![]),
        ("wrong no index", Some("gen-wrong"), vec![]),
    ] {
        let out = cli_search_json(&missing_index, "needle", pin, None, None);
        assert_cli_rejected(&out, label, &needles);
        if label.contains("no index") && pin.is_none_or(|value| value.trim().is_empty()) {
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                !stderr.contains("CURRENT"),
                "{label}: pin validation must happen before reading CURRENT: {stderr:?}"
            );
        }
    }
    assert!(
        !missing_index.exists(),
        "rejections must not create an index directory"
    );
}
