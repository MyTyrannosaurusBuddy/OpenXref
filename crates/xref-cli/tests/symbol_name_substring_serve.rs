//! Real `xref serve` TCP tests for `GET /api/v1/symbols/name-substring` (#109).
//!
//! Exercises a real Git repository, two fixed generations A/B with rename,
//! removal, addition and CURRENT/worktree drift, per-generation #108 library
//! oracle parity for complete/empty results, K+1 truncation, explicit
//! `budget_exhausted` with and without observed hits (including a real match
//! strictly outside the 4096-row budget), same-name distinct identities,
//! literal UTF-8/punctuation handling, strict 400/409 errors, default-disabled
//! typed unavailable, explicit loopback opt-in, HEAD 405 + Allow: GET,
//! capabilities and regression of the old routes.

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
    Searcher, SymbolSubstringEntry, SymbolSubstringOutcome, SymbolSubstringTopKPage,
    DEFAULT_SYMBOL_SUBSTRING_LIMIT, MAX_SYMBOL_SUBSTRING_BYTES, MAX_SYMBOL_SUBSTRING_LIMIT,
    MAX_SYMBOL_SUBSTRING_SCAN_ROWS,
};
use xref_index::store::Store;

const ENDPOINT: &str = "/api/v1/symbols/name-substring";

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
            "symbol-substring-serve@example.test",
        ],
    );
    git(
        root,
        &["config", "user.name", "Symbol Substring Serve Test"],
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

fn substring_uri(snapshot: &str, substring: &str, limit: Option<usize>) -> String {
    let mut uri = format!(
        "{ENDPOINT}?snapshot_id={}&substring={}",
        query_encode(snapshot),
        query_encode(substring)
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

#[allow(clippy::too_many_arguments)]
fn add_symbol(
    store: &mut Store,
    scheme: &str,
    key: &str,
    lang: &str,
    name: &str,
    kind: &str,
    container: Option<&str>,
) -> i64 {
    store
        .upsert_symbol(
            scheme, key, None, lang, name, kind, container, None, None, None, false, "l1",
        )
        .unwrap()
}

fn inject_symbols(index: &Path, generation: &str) {
    let db = index
        .join("generations")
        .join(generation)
        .join("index.sqlite");
    let mut store = Store::open_rw(&db).unwrap();
    for index in 0..25 {
        let (scheme, lang, kind, container) = match index {
            0 => ("scip", "c", "external", Some("ns")),
            1 => ("l1", "cpp", "method", Some("ClassDup")),
            _ => ("l1", "c", "function", None),
        };
        add_symbol(
            &mut store,
            scheme,
            &format!("serve_sub_dup_key_{index:02}"),
            lang,
            "dup",
            kind,
            container,
        );
    }
    for index in 0..7 {
        add_symbol(
            &mut store,
            "l1",
            &format!("serve_sub_seven_key_{index:02}"),
            "c",
            &format!("seven_{index}"),
            "function",
            None,
        );
    }
    for index in 0..8 {
        add_symbol(
            &mut store,
            "l1",
            &format!("serve_sub_eight_key_{index:02}"),
            "c",
            &format!("eight_{index}"),
            "function",
            None,
        );
    }
    let extras = [
        ("c", "alpha", "function", None),
        ("c", "alpha_beta", "function", None),
        ("c", "beta_alpha", "function", None),
        ("c", "gamma_alpha_tail", "function", None),
        ("c", "Alpha", "function", None),
        ("c", "ALPHA", "function", None),
        ("c", "middle_needle_here", "function", None),
        ("c", "tail_needle", "function", None),
        ("c", "needle_start", "function", None),
        ("c", "NoNeedle", "function", None),
        ("c", "caf\u{e9}_middle", "function", None),
        ("c", "cafe\u{0301}_middle", "function", None),
        ("c", "cafeteria", "function", None),
        (
            "c",
            "\u{4e2d}\u{6587}_\u{540d}\u{5b57}_\u{4e2d}\u{95f4}",
            "function",
            Some("\u{6a21}\u{5757}"),
        ),
        ("c", "\u{4e2d}\u{6587}\u{540d}", "function", None),
        ("c", "\u{4e2d}\u{6587} \u{7a7a}\u{683c}", "function", None),
        ("c", "\u{4e2d}\u{6587}%_\u{5b57}\u{9762}", "function", None),
        ("c", "  spaces  ", "variable", None),
        ("c", "%_literal", "function", None),
        ("c", "%_next", "function", None),
        ("c", "a_b", "function", None),
        ("c", "a%b", "function", None),
        ("c", "axb", "function", None),
        ("c", "star*name", "function", None),
        ("c", "starXname", "function", None),
        ("cpp", "foo+bar", "function", Some("space")),
        ("cpp", "foo+bar2", "function", Some("space")),
        ("cpp", "operator++", "function", Some("ns\\space")),
        ("c", "double%", "function", None),
        ("c", "double%25", "function", None),
    ];
    for (index, (lang, name, kind, container)) in extras.into_iter().enumerate() {
        add_symbol(
            &mut store,
            "l1",
            &format!("serve_sub_extra_key_{index:02}"),
            lang,
            name,
            kind,
            container,
        );
    }
    store.upsert_external_symbol("scip", "ext_orphan").unwrap();
}

fn insert_mass_budget_symbols(index: &Path, generation: &str) {
    let db = index
        .join("generations")
        .join(generation)
        .join("index.sqlite");
    let store = Store::open_rw(&db).unwrap();
    let start_id: i64 = {
        let conn = store.conn();
        conn.query_row("SELECT COALESCE(MAX(id), 0) + 1 FROM symbols", [], |row| {
            row.get(0)
        })
        .unwrap()
    };
    let conn = store.conn();
    conn.execute_batch("BEGIN").unwrap();
    {
        let mut stmt = conn
            .prepare(
                "INSERT INTO symbols(id, scheme, key, raw_symbol, lang, name, kind, container, origin, confidence)
                 VALUES(?1, 'l1', ?2, NULL, 'c', ?3, 'function', NULL, 'l1', 'exact')",
            )
            .unwrap();
        for index in 0..MAX_SYMBOL_SUBSTRING_SCAN_ROWS {
            stmt.execute((
                start_id + index as i64,
                format!("serve_mass_key_{index:04}"),
                format!("aaa_{index:04}"),
            ))
            .unwrap();
        }
        let late_id = start_id + MAX_SYMBOL_SUBSTRING_SCAN_ROWS as i64;
        stmt.execute((late_id, "serve_mass_key_late_needle", "zzz_needle_late"))
            .unwrap();
    }
    conn.execute_batch("COMMIT").unwrap();
}

fn entries_json(entries: &[SymbolSubstringEntry]) -> Vec<Value> {
    entries
        .iter()
        .map(|entry| {
            json!({
                "symbol_id": entry.symbol_id,
                "name": &entry.name,
                "scheme": &entry.scheme,
                "kind": &entry.kind,
                "lang": &entry.lang,
                "container": &entry.container,
            })
        })
        .collect()
}

fn outcome_str(outcome: SymbolSubstringOutcome) -> &'static str {
    match outcome {
        SymbolSubstringOutcome::Complete => "complete",
        SymbolSubstringOutcome::Truncated => "truncated",
        SymbolSubstringOutcome::BudgetExhausted => "budget_exhausted",
    }
}

fn expected_body(searcher: &Searcher, substring: &str, limit: usize) -> Value {
    let snapshot = searcher.snapshot_id();
    let page: SymbolSubstringTopKPage = searcher
        .symbol_name_substring_top_k(snapshot, substring, Some(limit))
        .unwrap();
    assert_eq!(page.snapshot_id, snapshot);
    assert_eq!(page.substring, substring);
    assert_eq!(page.limit, limit);
    assert_eq!(
        page.work.algorithm,
        "sqlite_symbols_name_index_substring_cursor"
    );
    assert_eq!(page.work.scan_budget, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
    assert!(page.work.scanned_rows <= MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
    assert_eq!(page.work.entries_returned, page.entries.len());
    assert!(page.work.cursor_probes >= 1);
    json!({
        "snapshot_id": snapshot,
        "substring": substring,
        "limit": limit,
        "entries": entries_json(&page.entries),
        "outcome": outcome_str(page.outcome),
    })
}

fn names(body: &Value) -> Vec<String> {
    body["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap().to_string())
        .collect()
}

fn assert_http_oracle(
    port: u16,
    searcher: &Searcher,
    substring: &str,
    limit: Option<usize>,
    label: &str,
) -> Value {
    let effective = limit.unwrap_or(DEFAULT_SYMBOL_SUBSTRING_LIMIT);
    let uri = substring_uri(searcher.snapshot_id(), substring, limit);
    let (status, body) = http_get(port, &uri).unwrap();
    assert_eq!(status, 200, "{label}: {body}");
    assert_eq!(
        body,
        expected_body(searcher, substring, effective),
        "{label}: #108 library oracle parity"
    );
    assert_eq!(
        body.as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec!["entries", "limit", "outcome", "snapshot_id", "substring"],
        "{label}: exact response fields"
    );
    assert!(body.get("work").is_none(), "{label}");
    assert!(body.get("total").is_none(), "{label}");
    assert!(body.get("cursor").is_none(), "{label}");
    assert!(body.get("truncated").is_none(), "{label}");
    for entry in body["entries"].as_array().unwrap() {
        assert_eq!(
            entry
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
            vec!["container", "kind", "lang", "name", "scheme", "symbol_id"],
            "{label}: entries expose only identity fields"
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
    assert!(error.get("outcome").is_none(), "{label}: {error}");
    assert!(error.get("work").is_none(), "{label}: {error}");
    error
}

#[test]
fn cli_serve_symbol_name_substring_requires_loopback_and_explicit_opt_in() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, "seed.c", "int seed_symbol(void) { return 0; }\n");
    commit_all(&repo, "generation A");
    let gen_a = build_generation(&repo, &index);
    inject_symbols(&index, &gen_a);
    let binary = env!("CARGO_BIN_EXE_xref");

    // Explicit opt-in refuses a non-loopback bind before serving, and the
    // check runs before any index pool/router is opened (even a nonexistent
    // index path reports the loopback error first).
    let bad_port = free_port();
    wait_server_startup_failure(
        binary,
        &[
            "serve",
            "-i",
            index.to_str().unwrap(),
            "-r",
            repo.to_str().unwrap(),
            "-p",
            &bad_port.to_string(),
            "--bind",
            "0.0.0.0",
            "--symbol-name-substring",
        ],
        "loopback",
    );
    let bad_port = free_port();
    let missing_index = tmp.path().join("missing-index");
    wait_server_startup_failure(
        binary,
        &[
            "serve",
            "-i",
            missing_index.to_str().unwrap(),
            "-r",
            repo.to_str().unwrap(),
            "-p",
            &bad_port.to_string(),
            "--bind",
            "0.0.0.0",
            "--symbol-name-substring",
        ],
        "loopback",
    );

    // Default disabled: capabilities feature false/enabled false, route typed
    // unavailable, HEAD explicit 405 + Allow GET, existing routes still work.
    let port = free_port();
    let snapshot_arg = ["--snapshot", gen_a.as_str()];
    let server = start_server(binary, &index, &repo, port, &snapshot_arg, "127.0.0.1");
    let (status, caps) = http_get(port, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["symbol_name_substring_top_k"], false);
    assert_eq!(caps["symbol_name_substring"]["enabled"], false);
    assert_eq!(caps["symbol_name_substring"]["loopback_only"], true);
    assert_eq!(
        caps["symbol_name_substring"]["scan_row_budget"],
        MAX_SYMBOL_SUBSTRING_SCAN_ROWS
    );
    assert_eq!(
        caps["symbol_name_substring"]["covers_large_index_full_scan"],
        false
    );
    let limitation = caps["symbol_name_substring"]["limitation"]
        .as_str()
        .unwrap();
    assert!(limitation.contains("4096"), "{limitation}");
    assert!(limitation.contains("full-index"), "{limitation}");
    assert!(limitation.contains("budget_exhausted"), "{limitation}");
    assert_eq!(
        caps["limits"]["symbol_name_substring_limit_default"],
        DEFAULT_SYMBOL_SUBSTRING_LIMIT
    );
    assert_eq!(
        caps["limits"]["symbol_name_substring_limit_max"],
        MAX_SYMBOL_SUBSTRING_LIMIT
    );
    assert_eq!(
        caps["limits"]["symbol_name_substring_max_bytes"],
        MAX_SYMBOL_SUBSTRING_BYTES
    );
    assert_eq!(
        caps["limits"]["symbol_name_substring_scan_rows"],
        MAX_SYMBOL_SUBSTRING_SCAN_ROWS
    );
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == ENDPOINT));
    assert_typed_error(
        port,
        &substring_uri(&gen_a, "needle", Some(10)),
        409,
        "symbol_name_substring_unavailable",
        "default disabled",
    );
    let (status, headers, body) =
        http_request(port, "HEAD", &substring_uri(&gen_a, "needle", Some(10))).unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let (status, old_symbols) = http_get(
        port,
        &format!("/api/v1/symbols?name=seed_symbol&snapshot_id={gen_a}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{old_symbols}");
    assert!(!old_symbols["symbols"].as_array().unwrap().is_empty());
    let (status, old_prefix) = http_get(
        port,
        &format!("/api/v1/symbols/name-prefix?snapshot_id={gen_a}&prefix=alpha&limit=10"),
    )
    .unwrap();
    assert_eq!(status, 200, "{old_prefix}");
    assert_eq!(old_prefix["truncated"], false);
    drop(server);

    // Explicit opt-in on loopback enables the route and capabilities.
    let port = free_port();
    let enabled_args = ["--snapshot", gen_a.as_str(), "--symbol-name-substring"];
    let server = start_server(binary, &index, &repo, port, &enabled_args, "127.0.0.1");
    let oracle = Searcher::open_generation(Path::new(""), &index, &gen_a).unwrap();
    let (status, caps) = http_get(port, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["symbol_name_substring_top_k"], true);
    assert_eq!(caps["symbol_name_substring"]["enabled"], true);
    assert_eq!(
        caps["limits"]["symbol_name_substring_scan_rows"],
        MAX_SYMBOL_SUBSTRING_SCAN_ROWS
    );
    let body = assert_http_oracle(port, &oracle, "needle", None, "enabled needle");
    assert_eq!(body["outcome"], "complete");
    assert_eq!(
        names(&body),
        vec!["middle_needle_here", "needle_start", "tail_needle"]
    );
    let (status, headers, body) =
        http_request(port, "HEAD", &substring_uri(&gen_a, "dup", Some(1))).unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let (status, headers, body) = http_request(
        port,
        "HEAD",
        &format!("{ENDPOINT}?snapshot_id=x&substring=%ZZ&limit=999"),
    )
    .unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let after_head = assert_http_oracle(port, &oracle, "dup", Some(1), "GET after HEAD");
    assert_eq!(after_head["entries"].as_array().unwrap().len(), 1);
    drop(server);
}

#[test]
fn cli_serve_symbol_name_substring_real_git_two_generations_oracle_and_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(
        &repo,
        "a.c",
        "int alpha_old(void) { return 1; }\nint alpha_keep(void) { return 2; }\n",
    );
    write(&repo, "b.c", "int alpha_remove(void) { return 3; }\n");
    write(
        &repo,
        "c.c",
        "int Alpha_case(void) { return 4; }\nint alpha_extra(void) { return 5; }\n",
    );
    write(&repo, "seed.c", "int seed_symbol(void) { return 0; }\n");
    commit_all(&repo, "generation A");
    let gen_a = build_generation(&repo, &index);
    inject_symbols(&index, &gen_a);
    let oracle_a = Searcher::open_generation(Path::new(""), &index, &gen_a).unwrap();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let args_a = ["--snapshot", gen_a.as_str(), "--symbol-name-substring"];
    let server_a = start_server(binary, &index, &repo, port_a, &args_a, "127.0.0.1");

    // Generation A real source symbols and injected arbitrary identities match
    // the #108 library oracle item by item.
    let a_alpha = assert_http_oracle(port_a, &oracle_a, "alpha", None, "A alpha");
    let a_alpha_names = names(&a_alpha);
    assert!(a_alpha_names.contains(&"alpha_old".to_string()));
    assert!(a_alpha_names.contains(&"alpha_remove".to_string()));
    assert!(a_alpha_names.contains(&"alpha_extra".to_string()));
    assert!(a_alpha_names.contains(&"alpha_keep".to_string()));
    assert!(a_alpha_names.contains(&"alpha".to_string()));
    assert!(a_alpha_names.contains(&"alpha_beta".to_string()));
    assert!(a_alpha_names.contains(&"beta_alpha".to_string()));
    assert!(a_alpha_names.contains(&"gamma_alpha_tail".to_string()));
    assert!(!a_alpha_names.contains(&"Alpha_case".to_string()));
    assert_eq!(a_alpha["outcome"], "complete");
    let a_upper = assert_http_oracle(port_a, &oracle_a, "Alpha", Some(10), "A Alpha");
    assert_eq!(names(&a_upper), vec!["Alpha", "Alpha_case"]);

    // Complete empty result.
    let no_hit = assert_http_oracle(
        port_a,
        &oracle_a,
        "no_such_substring_xyz",
        None,
        "A complete empty",
    );
    assert_eq!(no_hit["entries"], json!([]));
    assert_eq!(no_hit["outcome"], "complete");

    // K/K+1 and same-name distinct identities.
    let dup_default = assert_http_oracle(port_a, &oracle_a, "dup", None, "A dup default");
    assert_eq!(dup_default["limit"], DEFAULT_SYMBOL_SUBSTRING_LIMIT);
    assert_eq!(dup_default["entries"].as_array().unwrap().len(), 20);
    assert_eq!(dup_default["outcome"], "truncated");
    let dup_24 = assert_http_oracle(port_a, &oracle_a, "dup", Some(24), "A dup K=24");
    assert_eq!(dup_24["entries"].as_array().unwrap().len(), 24);
    assert_eq!(dup_24["outcome"], "truncated");
    let dup_25 = assert_http_oracle(port_a, &oracle_a, "dup", Some(25), "A dup K=25");
    assert_eq!(dup_25["entries"].as_array().unwrap().len(), 25);
    assert_eq!(dup_25["outcome"], "complete");
    let dup_max = assert_http_oracle(
        port_a,
        &oracle_a,
        "dup",
        Some(MAX_SYMBOL_SUBSTRING_LIMIT),
        "A dup max",
    );
    assert_eq!(dup_max["entries"].as_array().unwrap().len(), 25);
    assert_eq!(dup_max["outcome"], "complete");
    let ids: BTreeSet<i64> = dup_25["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["symbol_id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids.len(), 25, "same-name distinct identities stay separate");
    assert_eq!(dup_25["entries"][0]["scheme"], "scip");
    assert_eq!(dup_25["entries"][0]["kind"], "external");
    assert_eq!(dup_25["entries"][0]["container"], "ns");
    assert_eq!(dup_25["entries"][1]["lang"], "cpp");
    assert_eq!(dup_25["entries"][1]["kind"], "method");
    assert_eq!(dup_25["entries"][1]["container"], "ClassDup");

    let seven_7 = assert_http_oracle(port_a, &oracle_a, "seven_", Some(7), "A seven exact K");
    assert_eq!(seven_7["outcome"], "complete");
    let seven_6 = assert_http_oracle(port_a, &oracle_a, "seven_", Some(6), "A seven K+1");
    assert_eq!(seven_6["outcome"], "truncated");
    let eight_7 = assert_http_oracle(port_a, &oracle_a, "eight_", Some(7), "A eight K+1");
    assert_eq!(eight_7["outcome"], "truncated");
    let eight_8 = assert_http_oracle(port_a, &oracle_a, "eight_", Some(8), "A eight exact K");
    assert_eq!(eight_8["outcome"], "complete");
    let needle_k2 = assert_http_oracle(port_a, &oracle_a, "needle", Some(2), "A needle K+1");
    assert_eq!(needle_k2["outcome"], "truncated");
    assert_eq!(needle_k2["entries"].as_array().unwrap().len(), 2);
    let needle_k3 = assert_http_oracle(port_a, &oracle_a, "needle", Some(3), "A needle exact K");
    assert_eq!(needle_k3["outcome"], "complete");
    assert_eq!(
        names(&needle_k3),
        vec!["middle_needle_here", "needle_start", "tail_needle"]
    );

    // Literal Unicode, spaces and punctuation at any position in the name.
    for substring in [
        "%_",
        "a_b",
        "a%b",
        "star*",
        "foo+bar",
        "+bar",
        "operator++",
        "caf\u{e9}",
        "cafe",
        "cafe\u{0301}",
        "\u{4e2d}\u{6587}",
        "\u{4e2d}\u{6587}\u{540d}",
        "\u{4e2d}\u{6587} \u{7a7a}\u{683c}",
        "\u{4e2d}\u{6587}%_",
        "  spaces  ",
        "double%",
        "double%25",
        "ext_orphan",
    ] {
        assert_http_oracle(port_a, &oracle_a, substring, Some(10), "A literal");
    }
    let pct = assert_http_oracle(port_a, &oracle_a, "%_", Some(10), "A literal %_");
    assert!(names(&pct).contains(&"%_literal".to_string()));
    assert!(names(&pct).contains(&"%_next".to_string()));
    let under = assert_http_oracle(port_a, &oracle_a, "a_b", Some(10), "A literal a_b");
    assert_eq!(names(&under), vec!["a_b", "alpha_beta"]);
    let mixed = assert_http_oracle(port_a, &oracle_a, "a%b", Some(10), "A literal a%b");
    assert_eq!(names(&mixed), vec!["a%b"]);
    let star = assert_http_oracle(port_a, &oracle_a, "star*", Some(10), "A literal star*");
    assert_eq!(names(&star), vec!["star*name"]);
    let plus = assert_http_oracle(port_a, &oracle_a, "+bar", Some(10), "A literal +bar");
    assert_eq!(names(&plus), vec!["foo+bar", "foo+bar2"]);
    let nfc = assert_http_oracle(port_a, &oracle_a, "caf\u{e9}", Some(10), "A NFC");
    assert_eq!(names(&nfc), vec!["caf\u{e9}_middle"]);
    let nfd = assert_http_oracle(port_a, &oracle_a, "cafe\u{0301}", Some(10), "A NFD");
    assert_eq!(names(&nfd), vec!["cafe\u{0301}_middle"]);
    let double_pct = assert_http_oracle(port_a, &oracle_a, "double%", Some(10), "A double %");
    assert_eq!(names(&double_pct), vec!["double%", "double%25"]);
    let double_pct25 = assert_http_oracle(port_a, &oracle_a, "double%25", Some(10), "A double %25");
    assert_eq!(names(&double_pct25), vec!["double%25"]);
    let orphan = assert_http_oracle(port_a, &oracle_a, "ext_orphan", None, "A orphan");
    assert_eq!(orphan["entries"].as_array().unwrap().len(), 1);
    assert_eq!(orphan["entries"][0]["scheme"], "scip");
    assert_eq!(orphan["entries"][0]["kind"], "external");
    assert_eq!(orphan["entries"][0]["lang"], "");
    assert_eq!(orphan["entries"][0]["container"], Value::Null);

    // Raw `+` decodes once to space; `%2B` is literal `+`; encoded key/value
    // decode exactly once; `double%2525` -> `double%25`.
    let (status, raw_plus) = http_get(
        port_a,
        &format!("{ENDPOINT}?snapshot_id={gen_a}&substring=foo+bar"),
    )
    .unwrap();
    assert_eq!(status, 200, "{raw_plus}");
    assert_eq!(raw_plus["substring"], "foo bar");
    assert_eq!(raw_plus["entries"], json!([]));
    assert_eq!(raw_plus["outcome"], "complete");
    let (status, encoded_plus) = http_get(
        port_a,
        &format!("{ENDPOINT}?snapshot_id={gen_a}&substring=foo%2Bbar"),
    )
    .unwrap();
    assert_eq!(status, 200, "{encoded_plus}");
    assert_eq!(encoded_plus["substring"], "foo+bar");
    assert_eq!(names(&encoded_plus), vec!["foo+bar", "foo+bar2"]);
    let (status, encoded_key) = http_get(
        port_a,
        &format!("{ENDPOINT}?snapshot_id={gen_a}&%73ubstring=%25_"),
    )
    .unwrap();
    assert_eq!(status, 200, "{encoded_key}");
    assert_eq!(encoded_key["substring"], "%_");
    assert!(names(&encoded_key).contains(&"%_literal".to_string()));
    let (status, double_encoded) = http_get(
        port_a,
        &format!("{ENDPOINT}?snapshot_id={gen_a}&substring=double%2525"),
    )
    .unwrap();
    assert_eq!(status, 200, "{double_encoded}");
    assert_eq!(double_encoded["substring"], "double%25");
    assert_eq!(names(&double_encoded), vec!["double%25"]);

    // Publish generation B: rename alpha_old -> alpha_new, remove
    // alpha_remove, add alpha_added, keep alpha_keep/alpha_extra/Alpha_case.
    write(
        &repo,
        "a.c",
        "int alpha_new(void) { return 1; }\nint alpha_keep(void) { return 2; }\n",
    );
    write(&repo, "b.c", "int beta_only(void) { return 3; }\n");
    write(
        &repo,
        "c.c",
        "int Alpha_case(void) { return 4; }\nint alpha_extra(void) { return 5; }\nint alpha_added(void) { return 6; }\n",
    );
    commit_all(&repo, "generation B rename/add/remove");
    let gen_b = build_generation(&repo, &index);
    assert_ne!(gen_a, gen_b);
    inject_symbols(&index, &gen_b);
    let oracle_b = Searcher::open_generation(Path::new(""), &index, &gen_b).unwrap();
    let port_b = free_port();
    let args_b = ["--snapshot", gen_b.as_str(), "--symbol-name-substring"];
    let server_b = start_server(binary, &index, &repo, port_b, &args_b, "127.0.0.1");
    let gens_after_b = generation_dirs(&index);

    // Dirty worktree after B is invisible to both pinned servers.
    write(&repo, "dirty.c", "int alpha_dirty(void) { return 9; }\n");
    write(&repo, "a.c", "int alpha_dirty_edit(void) { return 10; }\n");

    let a_after_b = assert_http_oracle(port_a, &oracle_a, "alpha", None, "A alpha after B");
    let a_after_b_names = names(&a_after_b);
    assert!(a_after_b_names.contains(&"alpha_old".to_string()));
    assert!(a_after_b_names.contains(&"alpha_remove".to_string()));
    assert!(!a_after_b_names.contains(&"alpha_new".to_string()));
    assert!(!a_after_b_names.contains(&"alpha_added".to_string()));
    let a_dirty = assert_http_oracle(port_a, &oracle_a, "alpha_dirty", None, "A dirty absent");
    assert_eq!(a_dirty["entries"], json!([]));
    assert_eq!(a_dirty["outcome"], "complete");

    let b_alpha = assert_http_oracle(port_b, &oracle_b, "alpha", None, "B alpha");
    let b_alpha_names = names(&b_alpha);
    assert!(b_alpha_names.contains(&"alpha_new".to_string()));
    assert!(b_alpha_names.contains(&"alpha_added".to_string()));
    assert!(b_alpha_names.contains(&"alpha_extra".to_string()));
    assert!(b_alpha_names.contains(&"alpha_keep".to_string()));
    assert!(!b_alpha_names.contains(&"alpha_old".to_string()));
    assert!(!b_alpha_names.contains(&"alpha_remove".to_string()));
    let b_new = assert_http_oracle(port_b, &oracle_b, "alpha_new", None, "B alpha_new");
    assert_eq!(names(&b_new), vec!["alpha_new"]);
    let b_old = assert_http_oracle(port_b, &oracle_b, "alpha_old", None, "B alpha_old removed");
    assert_eq!(b_old["entries"], json!([]));
    assert_eq!(b_old["outcome"], "complete");
    let b_remove = assert_http_oracle(
        port_b,
        &oracle_b,
        "alpha_remove",
        None,
        "B alpha_remove removed",
    );
    assert_eq!(b_remove["entries"], json!([]));
    let b_added = assert_http_oracle(port_b, &oracle_b, "alpha_added", None, "B alpha_added");
    assert_eq!(names(&b_added), vec!["alpha_added"]);
    let b_dirty = assert_http_oracle(port_b, &oracle_b, "alpha_dirty", None, "B dirty absent");
    assert_eq!(b_dirty["entries"], json!([]));
    let b_literal = assert_http_oracle(port_b, &oracle_b, "%_", Some(10), "B literal %_");
    assert!(names(&b_literal).contains(&"%_literal".to_string()));

    // Cross-generation pins are typed 409 snapshot_mismatch, never fallback,
    // and pin validation precedes limit/substring value validation.
    assert_typed_error(
        port_a,
        &substring_uri(&gen_b, "alpha", None),
        409,
        "snapshot_mismatch",
        "server A with pin B",
    );
    assert_typed_error(
        port_b,
        &substring_uri(&gen_a, "alpha", None),
        409,
        "snapshot_mismatch",
        "server B with pin A",
    );
    assert_typed_error(
        port_a,
        &format!("{ENDPOINT}?snapshot_id={gen_b}&substring=%00&limit=999"),
        409,
        "snapshot_mismatch",
        "wrong pin with bad input",
    );

    // Invalid inputs over real TCP: missing/empty snapshot or substring, NUL,
    // overlong, strict limits and strict three-key query whitelist.
    let long_substring = "x".repeat(MAX_SYMBOL_SUBSTRING_BYTES + 1);
    for uri in [
        format!("{ENDPOINT}?substring=alpha"),
        format!("{ENDPOINT}?snapshot_id=&substring=alpha"),
        format!("{ENDPOINT}?snapshot_id={gen_b}"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&substring="),
        format!("{ENDPOINT}?snapshot_id={gen_b}&substring=alpha%00x"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&substring={long_substring}"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&substring=dup&limit=0"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&substring=dup&limit=101"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&substring=dup&limit=abc"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&substring=dup&limit=%2B1"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&substring=dup&limit=1&limit=2"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&substring=bad%ZZ"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&substring=%FF"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&substring=%E4%B8"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&substring=dup&offset=1"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&substring=dup&cursor=x"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&substring=dup&prefix=dup"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&substring=dup&name=dup"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&substring=dup&path=x"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&substring=dup&%73ubstring=dup"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&substring=dup&%FF=1"),
    ] {
        assert_typed_error(
            port_b,
            &uri,
            400,
            "bad_request",
            "invalid symbols name substring query",
        );
    }
    let (status, max_len) = http_get(
        port_b,
        &format!(
            "{ENDPOINT}?snapshot_id={gen_b}&substring={}&limit=10",
            "x".repeat(MAX_SYMBOL_SUBSTRING_BYTES)
        ),
    )
    .unwrap();
    assert_eq!(status, 200, "{max_len}");
    assert_eq!(max_len["entries"], json!([]));
    assert_eq!(max_len["outcome"], "complete");

    // Old routes are unchanged: A/B symbol visibility differs, refs,
    // relationships, #103 name-prefix and #105 location still respond.
    let (status, a_old_symbols) = http_get(
        port_a,
        &format!("/api/v1/symbols?name=alpha_old&snapshot_id={gen_a}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{a_old_symbols}");
    assert!(a_old_symbols["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .any(|symbol| symbol["name"] == "alpha_old"));
    let (status, b_old_symbols) = http_get(
        port_b,
        &format!("/api/v1/symbols?name=alpha_old&snapshot_id={gen_b}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{b_old_symbols}");
    assert!(b_old_symbols["symbols"].as_array().unwrap().is_empty());
    let (status, b_new_symbols) = http_get(
        port_b,
        &format!("/api/v1/symbols?name=alpha_new&snapshot_id={gen_b}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{b_new_symbols}");
    assert!(b_new_symbols["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .any(|symbol| symbol["name"] == "alpha_new"));
    let (status, seed_symbols) = http_get(
        port_b,
        &format!("/api/v1/symbols?name=seed_symbol&snapshot_id={gen_b}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{seed_symbols}");
    let seed_id = seed_symbols["symbols"][0]["symbol_id"].as_i64().unwrap();
    let (status, refs) = http_get(
        port_b,
        &format!("/api/v1/refs?symbol_id={seed_id}&snapshot_id={gen_b}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{refs}");
    assert_eq!(refs["snapshot_id"], gen_b.as_str());
    let (status, relationships) = http_get(
        port_b,
        &format!(
            "/api/v1/relationships?snapshot_id={gen_b}&symbol_id={seed_id}&direction=outgoing"
        ),
    )
    .unwrap();
    assert_eq!(status, 200, "{relationships}");
    assert_eq!(relationships["snapshot_id"], gen_b.as_str());
    let (status, prefix) = http_get(
        port_b,
        &format!("/api/v1/symbols/name-prefix?snapshot_id={gen_b}&prefix=alpha&limit=10"),
    )
    .unwrap();
    assert_eq!(status, 200, "{prefix}");
    assert_eq!(prefix["snapshot_id"], gen_b.as_str());
    assert_eq!(prefix["truncated"], false);
    assert!(names(&prefix).contains(&"alpha_new".to_string()));
    // Prefix route only matches names starting with alpha, not the injected
    // alpha at non-leading positions (beta_alpha etc.).
    assert!(!names(&prefix).contains(&"beta_alpha".to_string()));
    let (status, location) = http_get(
        port_b,
        &format!("/api/v1/symbols/location?snapshot_id={gen_b}&symbol_id={seed_id}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{location}");
    assert_eq!(location["snapshot_id"], gen_b.as_str());

    // Advance CURRENT to generation C; both fixed servers ignore it and reject
    // pin C without opening/switching per request.
    write(&repo, "a.c", "int alpha_c(void) { return 11; }\n");
    commit_all(&repo, "generation C");
    let gen_c = build_generation(&repo, &index);
    assert_ne!(gen_b, gen_c);
    assert_eq!(
        fs::read_to_string(index.join("CURRENT")).unwrap().trim(),
        gen_c
    );
    for (port, oracle, snapshot, label) in [
        (port_a, &oracle_a, &gen_a, "A server after C"),
        (port_b, &oracle_b, &gen_b, "B server after C"),
    ] {
        let fixed = assert_http_oracle(port, oracle, "alpha", None, label);
        assert_eq!(fixed["snapshot_id"], snapshot.as_str());
        assert_typed_error(
            port,
            &substring_uri(&gen_c, "alpha", None),
            409,
            "snapshot_mismatch",
            "pin C on fixed server",
        );
    }
    let b_c_absent = assert_http_oracle(port_b, &oracle_b, "alpha_c", None, "B c absent");
    assert_eq!(b_c_absent["entries"], json!([]));
    assert_eq!(b_c_absent["outcome"], "complete");

    // No HTTP request rewrote CURRENT or created/switched generations.
    let mut expected_gens = gens_after_b;
    expected_gens.insert(gen_c.clone());
    assert_eq!(generation_dirs(&index), expected_gens);
    assert_eq!(
        fs::read_to_string(index.join("CURRENT")).unwrap().trim(),
        gen_c
    );
    drop(server_a);
    drop(server_b);
}

#[test]
fn cli_serve_symbol_name_substring_budget_exhausted_real_tcp() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, "seed.c", "int seed_symbol(void) { return 0; }\n");
    commit_all(&repo, "generation A small");
    let gen_a = build_generation(&repo, &index);
    let oracle_a = Searcher::open_generation(Path::new(""), &index, &gen_a).unwrap();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let args_a = ["--snapshot", gen_a.as_str(), "--symbol-name-substring"];
    let server_a = start_server(binary, &index, &repo, port_a, &args_a, "127.0.0.1");
    // In the small generation A the same query is genuinely a complete empty
    // result; in B below it becomes budget_exhausted with empty entries.
    let a_empty = assert_http_oracle(port_a, &oracle_a, "needle_late", None, "A empty complete");
    assert_eq!(a_empty["entries"], json!([]));
    assert_eq!(a_empty["outcome"], "complete");

    write(
        &repo,
        "seed.c",
        "int seed_symbol(void) { return 0; }\nint second_symbol(void) { return 1; }\n",
    );
    commit_all(&repo, "generation B adds budget rows");
    let gen_b = build_generation(&repo, &index);
    assert_ne!(gen_a, gen_b);
    insert_mass_budget_symbols(&index, &gen_b);
    let oracle_b = Searcher::open_generation(Path::new(""), &index, &gen_b).unwrap();
    let port_b = free_port();
    let args_b = ["--snapshot", gen_b.as_str(), "--symbol-name-substring"];
    let server_b = start_server(binary, &index, &repo, port_b, &args_b, "127.0.0.1");

    // Direct database truth: `zzz_needle_late` contains `needle_late`, but it
    // lies strictly outside the first 4096 ordered cursor rows.
    let conn = oracle_b.store().conn();
    let total_matches: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM symbols WHERE instr(name, 'needle_late') > 0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(total_matches, 1);
    let outside_name: String = conn
        .query_row(
            "SELECT name FROM symbols WHERE instr(name, 'needle_late') > 0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(outside_name, "zzz_needle_late");
    let matches_inside_budget: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM (
                 SELECT name FROM symbols ORDER BY name ASC, id ASC LIMIT ?1
             ) WHERE instr(name, 'needle_late') > 0",
            (MAX_SYMBOL_SUBSTRING_SCAN_ROWS as i64,),
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(matches_inside_budget, 0);

    // Budget exhausted with ZERO entries while a real match exists beyond the
    // budget: HTTP 200 + explicit `budget_exhausted`, never 404 or complete.
    let oracle_late = oracle_b
        .symbol_name_substring_top_k(&gen_b, "needle_late", None)
        .unwrap();
    assert_eq!(oracle_late.outcome, SymbolSubstringOutcome::BudgetExhausted);
    assert!(oracle_late.entries.is_empty());
    assert_eq!(
        oracle_late.work.scanned_rows,
        MAX_SYMBOL_SUBSTRING_SCAN_ROWS
    );
    let b_late = assert_http_oracle(port_b, &oracle_b, "needle_late", None, "B budget empty");
    assert_eq!(b_late["outcome"], "budget_exhausted");
    assert_eq!(b_late["entries"], json!([]));
    assert_ne!(b_late["outcome"], "complete");
    assert_ne!(b_late["outcome"], "not_found");

    // Budget exhausted after a hit was already observed before the budget
    // ended: entries contains the hit, but the outcome is still partial.
    let oracle_hit = oracle_b
        .symbol_name_substring_top_k(&gen_b, "aaa_0001", None)
        .unwrap();
    assert_eq!(oracle_hit.outcome, SymbolSubstringOutcome::BudgetExhausted);
    assert_eq!(oracle_hit.entries.len(), 1);
    assert_eq!(oracle_hit.entries[0].name, "aaa_0001");
    let b_hit = assert_http_oracle(port_b, &oracle_b, "aaa_0001", None, "B budget with hit");
    assert_eq!(b_hit["outcome"], "budget_exhausted");
    assert_eq!(names(&b_hit), vec!["aaa_0001"]);

    // Early K+1 observation still reports truncated before the budget ends.
    let oracle_truncated = oracle_b
        .symbol_name_substring_top_k(&gen_b, "aaa_", Some(20))
        .unwrap();
    assert_eq!(oracle_truncated.outcome, SymbolSubstringOutcome::Truncated);
    assert_eq!(oracle_truncated.entries.len(), 20);
    assert!(oracle_truncated.work.scanned_rows < MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
    let b_truncated = assert_http_oracle(port_b, &oracle_b, "aaa_", Some(20), "B truncated");
    assert_eq!(b_truncated["outcome"], "truncated");
    assert_eq!(b_truncated["entries"].as_array().unwrap().len(), 20);
    assert_eq!(b_truncated["entries"][0]["name"], "aaa_0000");
    assert_eq!(b_truncated["entries"][19]["name"], "aaa_0019");

    // The old generation A server keeps its complete empty answer.
    let a_after_b = assert_http_oracle(port_a, &oracle_a, "needle_late", None, "A after B");
    assert_eq!(a_after_b["entries"], json!([]));
    assert_eq!(a_after_b["outcome"], "complete");
    drop(server_a);
    drop(server_b);
}
