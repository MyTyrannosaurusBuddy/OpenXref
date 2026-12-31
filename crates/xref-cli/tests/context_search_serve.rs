//! Real Git/TCP `xref serve` oracle tests for the bounded context `search`
//! item (#263).

use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use xref_index::pipeline::{build_index, IndexOptions};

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
    git(
        root,
        &["config", "user.email", "context-search@example.test"],
    );
    git(root, &["config", "user.name", "Context Search Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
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

fn http_request(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> io::Result<(u16, Value)> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(20)))?;
    stream.set_write_timeout(Some(Duration::from_secs(20)))?;
    let body_bytes = body.map(|value| serde_json::to_vec(value).unwrap());
    let request = if let Some(bytes) = &body_bytes {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            bytes.len()
        )
    } else {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
        )
    };
    stream.write_all(request.as_bytes())?;
    if let Some(bytes) = body_bytes {
        stream.write_all(&bytes)?;
    }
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

fn http_get(port: u16, path: &str) -> (u16, Value) {
    http_request(port, "GET", path, None).unwrap()
}

fn http_post(port: u16, path: &str, body: &Value) -> (u16, Value) {
    http_request(port, "POST", path, Some(body)).unwrap()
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
        if let Ok((200, _)) = http_request(port, "GET", "/api/v1/health", None) {
            return server;
        }
        assert!(
            Instant::now() < deadline,
            "xref serve did not become healthy on port {port}"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn stats_snapshot(port: u16) -> String {
    let (status, stats) = http_get(port, "/api/v1/stats");
    assert_eq!(status, 200, "{stats}");
    stats["snapshot_id"].as_str().unwrap().to_string()
}

fn search_uri(snapshot: &str, q: &str, limit: Option<usize>) -> String {
    let mut uri = format!(
        "/api/v1/search?snapshot_id={}&q={}",
        percent_encode(snapshot),
        percent_encode(q)
    );
    if let Some(limit) = limit {
        uri.push_str(&format!("&limit={limit}"));
    }
    uri
}

fn utf16_position(raw: &[u8], byte_offset: usize) -> (u32, u32) {
    let text = std::str::from_utf8(raw).unwrap();
    let prefix = &text[..byte_offset];
    let line = prefix.bytes().filter(|byte| *byte == b'\n').count() as u32;
    let line_start = prefix.rfind('\n').map(|index| index + 1).unwrap_or(0);
    let character = text[line_start..byte_offset].encode_utf16().count() as u32;
    (line, character)
}

#[test]
fn context_search_real_tcp_git_ab_parity_blob_oracle_errors_and_pins() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let idx_a = tmp.path().join("index-a");
    let idx_b = tmp.path().join("index-b");
    init_git(&corpus);
    let demo_a = "int src_fn(void) { return 0; }\nint caller(void) { return src_fn(); }\nint caller2(void) { return src_fn(); }\n";
    let demo_b = "int src_fn(void) { return 1; }\nint caller(void) { return src_fn(); }\nint caller2(void) { return src_fn(); }\n";
    let unicode = "first\r\n中x😀 needle\r\nlast needle\r\n";
    let mut many = String::new();
    for index in 0..205 {
        many.push_str(&format!("needle row {index}\n"));
    }
    write(&corpus, "demo.c", demo_a.as_bytes());
    write(&corpus, "u.txt", unicode.as_bytes());
    write(&corpus, "many.txt", many.as_bytes());
    write(
        &corpus,
        "only_a.c",
        b"int only_a_symbol_63(void) { return 0; }\n",
    );
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation A"]);
    build_index(&IndexOptions::new(&corpus, &idx_a)).unwrap();

    fs::remove_file(corpus.join("only_a.c")).unwrap();
    write(&corpus, "demo.c", demo_b.as_bytes());
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation B"]);
    build_index(&IndexOptions::new(&corpus, &idx_b)).unwrap();

    // Dirty/untracked state after fixed B build must never be searched/read.
    write(
        &corpus,
        "demo.c",
        b"int dirty_only_marker(void) { return 99; }\n",
    );
    write(
        &corpus,
        "dirty_only.c",
        b"int dirty_only_other(void) { return 98; }\n",
    );

    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let _server_a = start_server(binary, &corpus, &idx_a, port_a);
    let snap_a = stats_snapshot(port_a);
    let port_b = free_port();
    let _server_b = start_server(binary, &corpus, &idx_b, port_b);
    let snap_b = stats_snapshot(port_b);
    assert_ne!(snap_a, snap_b);

    // Actual Git blobs at committed HEAD (not dirty worktree) are the independent
    // byte/UTF-16 coordinate oracle.
    let head_unicode = Command::new("git")
        .current_dir(&corpus)
        .args(["show", "HEAD:u.txt"])
        .output()
        .unwrap();
    assert!(head_unicode.status.success());
    let raw_unicode = head_unicode.stdout;
    assert_eq!(raw_unicode, unicode.as_bytes());
    let needle_positions: Vec<usize> = raw_unicode
        .windows(b"needle".len())
        .enumerate()
        .filter(|(_, window)| *window == b"needle")
        .map(|(index, _)| index)
        .collect();
    assert_eq!(needle_positions.len(), 2);

    let port = port_b;
    let snap = snap_b.as_str();
    let (status, direct_file) = http_get(
        port,
        &format!("/api/v1/file?path=demo.c&snapshot_id={snap}"),
    );
    assert_eq!(status, 200, "{direct_file}");
    let src_col = demo_b.split('\n').nth(1).unwrap().find("src_fn").unwrap() as u32;
    let (status, direct_xref) = http_get(
        port,
        &format!("/api/v1/xref?path=demo.c&line=1&character={src_col}&snapshot_id={snap}"),
    );
    assert_eq!(status, 200, "{direct_xref}");
    let (status, syms) = http_get(
        port,
        &format!("/api/v1/symbols?name=src_fn&role=definition&snapshot_id={snap}"),
    );
    assert_eq!(status, 200, "{syms}");
    let src_id = syms["symbols"][0]["symbol_id"].as_i64().unwrap();
    let (status, direct_refs) = http_get(
        port,
        &format!("/api/v1/refs?symbol_id={src_id}&limit=20&snapshot_id={snap}"),
    );
    assert_eq!(status, 200, "{direct_refs}");
    let (status, direct_rel) = http_get(
        port,
        &format!("/api/v1/relationships?symbol_id={src_id}&direction=outgoing&snapshot_id={snap}"),
    );
    assert_eq!(status, 200, "{direct_rel}");

    let (status, direct_needle) = http_get(port, &search_uri(snap, "needle", None));
    assert_eq!(status, 200, "{direct_needle}");
    assert_eq!(direct_needle["hits"].as_array().unwrap().len(), 100);
    assert_eq!(direct_needle["next_offset"], 100);
    assert_eq!(direct_needle["complete"], false);
    let (status, direct_needle_200) = http_get(port, &search_uri(snap, "needle", Some(200)));
    assert_eq!(status, 200, "{direct_needle_200}");
    assert_eq!(direct_needle_200["hits"].as_array().unwrap().len(), 200);
    assert_eq!(direct_needle_200["complete"], false);
    assert_eq!(direct_needle_200["next_offset"], 200);

    // Old GET clamps limit 0->1 and 999->200, unchanged.
    let (status, get_limit0) = http_get(port, &search_uri(snap, "needle", Some(0)));
    assert_eq!(status, 200, "{get_limit0}");
    let (status, get_limit1) = http_get(port, &search_uri(snap, "needle", Some(1)));
    assert_eq!(status, 200, "{get_limit1}");
    assert_eq!(get_limit0, get_limit1);
    let (status, get_limit999) = http_get(port, &search_uri(snap, "needle", Some(999)));
    assert_eq!(status, 200, "{get_limit999}");
    assert_eq!(get_limit999, direct_needle_200);

    let (status, direct_u) = http_get(port, &search_uri(snap, "needle file:u.txt", Some(2)));
    assert_eq!(status, 200, "{direct_u}");
    assert_eq!(direct_u["complete"], true);
    let hits = direct_u["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 2);
    for (hit, byte_start) in hits.iter().zip(needle_positions.iter()) {
        let (start_line, start_char) = utf16_position(&raw_unicode, *byte_start);
        let (end_line, end_char) = utf16_position(&raw_unicode, byte_start + b"needle".len());
        assert_eq!(hit["path"], "u.txt");
        assert_eq!(hit["start_byte"], *byte_start as u64);
        assert_eq!(hit["end_byte"], (*byte_start + b"needle".len()) as u64);
        assert_eq!(hit["start_line"], start_line);
        assert_eq!(hit["start_character"], start_char);
        assert_eq!(hit["end_line"], end_line);
        assert_eq!(hit["end_character"], end_char);
        assert_eq!(
            &raw_unicode[*byte_start..*byte_start + b"needle".len()],
            b"needle"
        );
    }
    let (status, direct_emoji) = http_get(port, &search_uri(snap, "😀", None));
    assert_eq!(status, 200, "{direct_emoji}");
    let emoji_hit = &direct_emoji["hits"][0];
    let emoji_byte = raw_unicode
        .windows("😀".len())
        .position(|window| window == "😀".as_bytes())
        .unwrap();
    let (emoji_line, emoji_char) = utf16_position(&raw_unicode, emoji_byte);
    assert_eq!(emoji_hit["start_byte"], emoji_byte as u64);
    assert_eq!(emoji_hit["start_line"], emoji_line);
    assert_eq!(emoji_hit["start_character"], emoji_char);
    assert_eq!(emoji_hit["end_character"], emoji_char + 2);
    let (status, direct_empty) = http_get(port, &search_uri(snap, "zzzz_no_such_match_9f3a", None));
    assert_eq!(status, 200, "{direct_empty}");
    assert!(direct_empty["hits"].as_array().unwrap().is_empty());
    assert_eq!(direct_empty["complete"], true);

    // Dirty/untracked content is isolated from the fixed B snapshot.
    let (status, dirty_search) = http_get(port, &search_uri(snap, "dirty_only_marker", None));
    assert_eq!(status, 200, "{dirty_search}");
    assert!(dirty_search["hits"].as_array().unwrap().is_empty());

    let items = vec![
        json!({"kind": "file", "path": "demo.c"}),
        json!({"kind": "xref", "path": "demo.c", "line": 1, "character": src_col}),
        json!({"kind": "refs", "symbol_id": src_id, "limit": 20}),
        json!({"kind": "relationships", "symbol_id": src_id, "direction": "outgoing"}),
        json!({"kind": "search", "q": "needle"}),
        json!({"kind": "search", "q": "needle", "limit": 200}),
        json!({"kind": "search", "q": "needle", "limit": 1}),
        json!({"kind": "search", "q": "needle", "limit": 1}),
        json!({"kind": "search", "q": "needle file:u.txt", "limit": 2}),
        json!({"kind": "search", "q": "😀"}),
        json!({"kind": "search", "q": "zzzz_no_such_match_9f3a"}),
        json!({"kind": "search", "q": ""}),
        json!({"kind": "search", "q": "needle", "limit": 0}),
        json!({"kind": "search", "q": "needle", "limit": 201}),
        json!({"kind": "file", "path": "dirty_only.c"}),
        json!({"kind": "file", "path": "missing.c"}),
    ];
    assert_eq!(items.len(), 16);
    let (status, batch) = http_post(
        port,
        "/api/v1/context",
        &json!({"snapshot_id": snap, "items": items}),
    );
    assert_eq!(status, 200, "{batch}");
    assert_eq!(batch["complete"], true, "{batch}");
    assert_eq!(batch["limit_status"]["hit"], false);
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out.len(), 16);
    assert_eq!(out[0]["data"], direct_file);
    assert_eq!(out[1]["data"], direct_xref);
    assert_eq!(out[2]["data"], direct_refs);
    assert_eq!(out[3]["data"], direct_rel);
    assert_eq!(out[4]["data"], direct_needle);
    assert_eq!(out[5]["data"], direct_needle_200);
    assert_eq!(out[6]["data"], get_limit1);
    assert_eq!(out[7]["data"], get_limit1);
    assert_eq!(out[8]["data"], direct_u);
    assert_eq!(out[9]["data"], direct_emoji);
    assert_eq!(out[10]["data"], direct_empty);
    for (index, code) in [
        (11usize, "bad_request"),
        (12, "bad_request"),
        (13, "bad_request"),
        (14, "not_found"),
        (15, "not_found"),
    ] {
        assert_eq!(out[index]["ok"], false, "{index}: {}", out[index]);
        assert_eq!(out[index]["error"]["code"], code, "{index}: {}", out[index]);
        assert!(out[index].get("data").is_none());
    }
    assert_eq!(batch["work"]["search_items_ok"], 7);
    assert_eq!(batch["work"]["file_items_ok"], 1);
    assert_eq!(batch["work"]["xref_items_ok"], 1);
    assert_eq!(batch["work"]["refs_items_ok"], 1);
    assert_eq!(batch["work"]["relationships_items_ok"], 1);
    assert_eq!(batch["work"]["successful_items"], 11);
    assert_eq!(batch["work"]["failed_items"], 5);
    assert_eq!(batch["work"]["skipped_items"], 0);
    assert!(batch["work"]["file_bytes_read"].as_u64().unwrap() > 0);
    // Repeated identical batch is deterministic and leaves GET unchanged.
    let (status, repeated) = http_post(
        port,
        "/api/v1/context",
        &json!({"snapshot_id": snap, "items": items}),
    );
    assert_eq!(status, 200);
    assert_eq!(repeated, batch);
    let (status, get_again) = http_get(port, &search_uri(snap, "needle", Some(1)));
    assert_eq!(status, 200);
    assert_eq!(get_again, get_limit1);

    // Wrong pin (A pinned against B server) is batch-level 409 before any item.
    let (status, wrong) = http_post(
        port_b,
        "/api/v1/context",
        &json!({"snapshot_id": snap_a, "items": [{"kind": "search", "q": "needle"}]}),
    );
    assert_eq!(status, 409, "{wrong}");
    assert_eq!(wrong["code"], "snapshot_mismatch");
    assert!(wrong.get("items").is_none());

    // Request-level strict schema errors for search items before any work.
    for item in [
        json!({"kind": "search", "q": "needle", "snapshot_id": snap}),
        json!({"kind": "search", "q": "needle", "root": "/tmp"}),
        json!({"kind": "search", "q": "needle", "offset": 1}),
        json!({"kind": "search", "q": "needle", "cursor": "x"}),
        json!({"kind": "search"}),
        json!({"kind": "search", "q": 1}),
        json!({"kind": "search", "q": "needle", "limit": -1}),
        json!({"kind": "search", "q": "needle", "limit": 1.5}),
    ] {
        let (status, err) = http_post(
            port,
            "/api/v1/context",
            &json!({"snapshot_id": snap, "items": [item]}),
        );
        assert_eq!(status, 400, "{item}: {err}");
        assert_eq!(err["code"], "bad_request", "{item}: {err}");
        assert!(err.get("items").is_none());
    }

    // Old GET empty/filter-only query still returns top-level 400 while context
    // isolates it as an item error (already asserted above).
    for q in ["", "file:demo.c", "sym:src_fn", "/[/"] {
        let (status, get_err) = http_get(port, &search_uri(snap, q, None));
        assert_eq!(status, 400, "GET {q:?}: {get_err}");
        assert_eq!(get_err["code"], "bad_request");
    }

    // Capabilities/search parameters are unchanged: existing search limit max
    // 200 and 5000ms search execution deadline still advertised.
    let (status, caps) = http_get(port, "/api/v1/capabilities");
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["limits"]["search_limit_max"], 200);
    assert_eq!(caps["limits"]["context_batch_deadline_ms"], 5000);
    assert_eq!(
        caps["limits"]["context_work_file_bytes_max"],
        8 * 1024 * 1024
    );
    assert_eq!(caps["features"]["context_batch"], true);
}

fn make_budget_file(per_file: usize) -> String {
    let mut content = String::with_capacity(per_file + 64);
    content.push_str("ab\n");
    while content.len() < per_file {
        content.push_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n");
    }
    content.truncate(per_file);
    content
}

#[test]
fn context_search_real_tcp_work_output_budgets_and_repeated_requests() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let idx = tmp.path().join("index");
    init_git(&corpus);
    let per_file = 600 * 1024usize;
    for (name, data) in [
        ("a.txt", make_budget_file(per_file)),
        ("b.txt", make_budget_file(per_file)),
        ("c.txt", make_budget_file(per_file)),
    ] {
        write(&corpus, name, data.as_bytes());
    }
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "budget fixture"]);
    build_index(&IndexOptions::new(&corpus, &idx)).unwrap();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let _server = start_server(binary, &corpus, &idx, port);
    let snap = stats_snapshot(port);

    let (status, direct) = http_get(port, &search_uri(&snap, "ab", None));
    assert_eq!(status, 200, "{direct}");
    assert_eq!(direct["full_scan"], true);
    assert_eq!(direct["candidate_files"], 3);
    assert_eq!(direct["scanned_files"], 3);
    assert_eq!(direct["hits"].as_array().unwrap().len(), 3);

    // One search item charges both candidate verification reads and coordinate
    // render rereads (6 * 600 KiB), proving the actual read path is budgeted.
    let (status, single) = http_post(
        port,
        "/api/v1/context",
        &json!({
            "snapshot_id": snap,
            "items": [{"kind": "search", "q": "ab"}]
        }),
    );
    assert_eq!(status, 200, "{single}");
    assert_eq!(single["complete"], true);
    assert_eq!(single["items"][0]["data"], direct);
    assert_eq!(
        single["work"]["file_bytes_read"],
        (6 * per_file) as u64,
        "{single}"
    );

    let items: Vec<Value> = (0..16)
        .map(|_| json!({"kind": "search", "q": "ab"}))
        .collect();
    let body = json!({"snapshot_id": snap, "items": items});
    let (status, batch) = http_post(port, "/api/v1/context", &body);
    assert_eq!(status, 200, "{batch}");
    assert_eq!(batch["complete"], false, "{batch}");
    assert_eq!(batch["limit_status"]["kind"], "request_work_bytes");
    assert_eq!(batch["limit_status"]["limit"], 8 * 1024 * 1024);
    let expected_used = (13 * per_file) as u64;
    assert_eq!(batch["work"]["file_bytes_read"], expected_used);
    assert_eq!(batch["limit_status"]["used"], expected_used);
    assert!(8 * 1024 * 1024 - expected_used < per_file as u64);
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out[0]["ok"], true);
    assert_eq!(out[0]["data"], direct);
    assert_eq!(out[1]["ok"], true);
    assert_eq!(out[1]["data"], direct);
    assert_eq!(out[2]["ok"], false, "{}", out[2]);
    assert!(out[2].get("data").is_none());
    assert_eq!(out[2]["error"]["code"], "batch_limit_exceeded");
    assert_eq!(out[2]["error"]["limit"]["kind"], "request_work_bytes");
    assert_eq!(out[2]["error"]["limit"]["used"], expected_used);
    for item in &out[3..] {
        assert_eq!(item["error"]["code"], "batch_limit_exceeded");
        assert!(item["error"]["error"]
            .as_str()
            .unwrap()
            .contains("not processed"));
    }
    assert_eq!(batch["work"]["search_items_ok"], 2);
    assert_eq!(batch["work"]["items_processed"], 3);
    assert_eq!(batch["work"]["successful_items"], 2);
    assert_eq!(batch["work"]["failed_items"], 1);
    assert_eq!(batch["work"]["skipped_items"], 13);
    assert!(batch["response_bytes"].as_u64().unwrap() <= 2 * 1024 * 1024);

    // Repeated request is deterministic and does not carry over the budget;
    // a separate old GET search still works normally.
    let (status, repeated) = http_post(port, "/api/v1/context", &body);
    assert_eq!(status, 200);
    assert_eq!(repeated, batch);
    let (status, get_again) = http_get(port, &search_uri(&snap, "ab", None));
    assert_eq!(status, 200);
    assert_eq!(get_again, direct);

    // 2 MiB output cap with search items on real TCP.
    let tmp2 = tempfile::tempdir().unwrap();
    let corpus2 = tmp2.path().join("corpus");
    let idx2 = tmp2.path().join("index");
    init_git(&corpus2);
    let long_path = format!("{}.txt", "p".repeat(170));
    let noise = "\"\\".repeat(50);
    let noisy = format!("{noise}needle{noise}");
    let mut content = String::new();
    for _ in 0..200 {
        content.push_str(&noisy);
        content.push('\n');
    }
    write(&corpus2, &long_path, content.as_bytes());
    git(&corpus2, &["add", "-A"]);
    git(&corpus2, &["commit", "-q", "-m", "output fixture"]);
    build_index(&IndexOptions::new(&corpus2, &idx2)).unwrap();
    let port2 = free_port();
    let _server2 = start_server(binary, &corpus2, &idx2, port2);
    let snap2 = stats_snapshot(port2);
    let (status, direct2) = http_get(port2, &search_uri(&snap2, "needle", Some(200)));
    assert_eq!(status, 200, "{direct2}");
    assert_eq!(direct2["hits"].as_array().unwrap().len(), 200);
    let items2: Vec<Value> = (0..16)
        .map(|_| json!({"kind": "search", "q": "needle", "limit": 200}))
        .collect();
    let (status, cap) = http_post(
        port2,
        "/api/v1/context",
        &json!({"snapshot_id": snap2, "items": items2}),
    );
    assert_eq!(status, 200, "{cap}");
    assert_eq!(cap["complete"], false, "{cap}");
    assert_eq!(cap["limit_status"]["kind"], "response_bytes");
    assert_eq!(cap["limit_status"]["limit"], 2 * 1024 * 1024);
    assert!(cap["response_bytes"].as_u64().unwrap() <= 2 * 1024 * 1024);
    let out2 = cap["items"].as_array().unwrap();
    let first_limit = out2
        .iter()
        .position(|item| item["ok"] == false)
        .expect("output limit must trigger");
    assert!(first_limit > 0);
    for item in &out2[..first_limit] {
        assert_eq!(item["ok"], true);
        assert_eq!(item["data"], direct2);
    }
    assert!(out2[first_limit].get("data").is_none());
    assert_eq!(out2[first_limit]["error"]["code"], "batch_limit_exceeded");
    assert_eq!(
        out2[first_limit]["error"]["limit"]["kind"],
        "response_bytes"
    );
    for item in &out2[first_limit + 1..] {
        assert_eq!(item["error"]["code"], "batch_limit_exceeded");
        assert!(item["error"]["error"]
            .as_str()
            .unwrap()
            .contains("not processed"));
    }
    assert_eq!(cap["work"]["search_items_ok"], first_limit as u64);
}
