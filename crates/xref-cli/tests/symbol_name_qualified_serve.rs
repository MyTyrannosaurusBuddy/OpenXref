//! Real `xref serve` TCP tests for `GET /api/v1/symbols/name-qualified` (#119).
//!
//! Exercises a real Git Python repository with container metadata populated
//! by the existing pipeline, two fixed generations A/B with rename, removal,
//! addition and CURRENT/worktree drift, per-generation #118 library oracle
//! parity (identity/order/outcome/work), all four outcomes including explicit
//! budget_exhausted and missing_qualification_metadata, K+1 truncation,
//! same-name distinct identities, literal Unicode/encoding/container semantics,
//! strict 400/409 errors, default-disabled typed unavailable, explicit
//! loopback opt-in, HEAD 405 + Allow: GET, capabilities and old-route
//! regression.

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
    Searcher, SymbolQualifiedEntry, SymbolQualifiedOutcome, SymbolQualifiedTopKPage,
    DEFAULT_SYMBOL_QUALIFIED_LIMIT, MAX_SYMBOL_QUALIFIED_BYTES, MAX_SYMBOL_QUALIFIED_LIMIT,
    MAX_SYMBOL_QUALIFIED_SCAN_ROWS,
};
use xref_index::store::Store;

const ENDPOINT: &str = "/api/v1/symbols/name-qualified";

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
            "symbol-qualified-serve@example.test",
        ],
    );
    git(
        root,
        &["config", "user.name", "Symbol Qualified Serve Test"],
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

fn qualified_uri(snapshot: &str, container: &str, name: &str, limit: Option<usize>) -> String {
    let mut uri = format!(
        "{ENDPOINT}?snapshot_id={}&container={}&name={}",
        query_encode(snapshot),
        query_encode(container),
        query_encode(name)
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

fn inject_extra_symbols(index: &Path, generation: &str) {
    let db = index
        .join("generations")
        .join(generation)
        .join("index.sqlite");
    let mut store = Store::open_rw(&db).unwrap();
    store
        .upsert_symbol(
            "l1",
            "serve_q_space_encoded",
            None,
            "c",
            "name+%_",
            "function",
            Some("space name"),
            None,
            None,
            None,
            false,
            "l1",
        )
        .unwrap();
    store.upsert_external_symbol("scip", "ext_orphan").unwrap();
}

fn insert_mass_hot_symbols(index: &Path, generation: &str) {
    let db = index
        .join("generations")
        .join(generation)
        .join("index.sqlite");
    let store = Store::open_rw(&db).unwrap();
    let start_id: i64 = {
        store
            .conn()
            .query_row("SELECT COALESCE(MAX(id), 0) + 1 FROM symbols", [], |row| {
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
                 VALUES(?1, 'l1', ?2, NULL, 'c', 'hot', 'function', ?3, 'l1', 'exact')",
            )
            .unwrap();
        for index in 0..MAX_SYMBOL_QUALIFIED_SCAN_ROWS {
            stmt.execute((
                start_id + index as i64,
                format!("serve_q_hot_other_{index:04}"),
                format!("Other{index:04}"),
            ))
            .unwrap();
        }
        stmt.execute((
            start_id + MAX_SYMBOL_QUALIFIED_SCAN_ROWS as i64,
            "serve_q_hot_target".to_string(),
            "Target".to_string(),
        ))
        .unwrap();
    }
    conn.execute_batch("COMMIT").unwrap();
}

fn entries_json(entries: &[SymbolQualifiedEntry]) -> Vec<Value> {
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

fn outcome_str(outcome: SymbolQualifiedOutcome) -> &'static str {
    match outcome {
        SymbolQualifiedOutcome::Complete => "complete",
        SymbolQualifiedOutcome::Truncated => "truncated",
        SymbolQualifiedOutcome::BudgetExhausted => "budget_exhausted",
        SymbolQualifiedOutcome::MissingQualificationMetadata => "missing_qualification_metadata",
    }
}

fn expected_body(searcher: &Searcher, container: &str, name: &str, limit: usize) -> Value {
    let snapshot = searcher.snapshot_id();
    let page: SymbolQualifiedTopKPage = searcher
        .symbol_name_qualified_top_k(snapshot, container, name, Some(limit))
        .unwrap();
    assert_eq!(page.snapshot_id, snapshot);
    assert_eq!(page.container, container);
    assert_eq!(page.name, name);
    assert_eq!(page.limit, limit);
    assert_eq!(
        page.work.algorithm,
        "sqlite_symbols_name_index_qualified_cursor"
    );
    assert_eq!(page.work.scan_budget, MAX_SYMBOL_QUALIFIED_SCAN_ROWS);
    assert!(page.work.scanned_rows <= MAX_SYMBOL_QUALIFIED_SCAN_ROWS);
    assert_eq!(page.work.entries_returned, page.entries.len());
    assert_eq!(page.work.cursor_probes, 1);
    json!({
        "snapshot_id": snapshot,
        "container": container,
        "name": name,
        "limit": limit,
        "entries": entries_json(&page.entries),
        "outcome": outcome_str(page.outcome),
        "work": {
            "algorithm": page.work.algorithm,
            "scan_budget": page.work.scan_budget,
            "scanned_rows": page.work.scanned_rows,
            "matches_seen": page.work.matches_seen,
            "unqualified_container_rows": page.work.unqualified_container_rows,
            "entries_returned": page.work.entries_returned,
            "cursor_probes": page.work.cursor_probes,
            "sqlite_vm_steps": page.work.sqlite_vm_steps,
        },
    })
}

fn assert_http_oracle(
    port: u16,
    searcher: &Searcher,
    container: &str,
    name: &str,
    limit: Option<usize>,
    label: &str,
) -> Value {
    let effective = limit.unwrap_or(DEFAULT_SYMBOL_QUALIFIED_LIMIT);
    let uri = qualified_uri(searcher.snapshot_id(), container, name, limit);
    let (status, body) = http_get(port, &uri).unwrap();
    assert_eq!(status, 200, "{label}: {body}");
    assert_eq!(
        body,
        expected_body(searcher, container, name, effective),
        "{label}: #118 library oracle parity"
    );
    assert_eq!(
        body.as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec![
            "container",
            "entries",
            "limit",
            "name",
            "outcome",
            "snapshot_id",
            "work"
        ],
        "{label}: exact response fields"
    );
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

fn setup_real_git_a(tmp: &tempfile::TempDir) -> (std::path::PathBuf, std::path::PathBuf, String) {
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(
        &repo,
        "a_outer.py",
        "class Outer:\n    def run(self):\n        return 1\n",
    );
    write(
        &repo,
        "a_other.py",
        "class Other:\n    def run(self):\n        return 2\n",
    );
    write(
        &repo,
        "a_unicode.py",
        "class Caf\u{e9}:\n    def m\u{e9}todo(self):\n        return 3\nclass Cafe:\n    def m\u{e9}todo(self):\n        return 4\n",
    );
    write(&repo, "a_free.py", "def free_symbol():\n    return 5\n");
    for position in 0..21 {
        write(
            &repo,
            &format!("over_{position:02}.py"),
            &format!("class Over:\n    def tick(self):\n        return {position}\n"),
        );
    }
    commit_all(&repo, "generation A");
    let gen_a = build_generation(&repo, &index);
    inject_extra_symbols(&index, &gen_a);
    (repo, index, gen_a)
}

#[test]
fn cli_serve_symbol_name_qualified_requires_loopback_and_explicit_opt_in() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, index, gen_a) = setup_real_git_a(&tmp);
    let oracle = Searcher::open_generation(Path::new(""), &index, &gen_a).unwrap();
    let binary = env!("CARGO_BIN_EXE_xref");

    // Explicit opt-in refuses non-loopback before opening any index pool.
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
                "--symbol-name-qualified",
            ],
            "loopback",
        );
    }

    // Default disabled: typed unavailable, HEAD 405, capabilities false, old
    // routes still work.
    let port = free_port();
    let snapshot_arg = ["--snapshot", gen_a.as_str()];
    let server = start_server(binary, &index, &repo, port, &snapshot_arg, "127.0.0.1");
    let (status, caps) = http_get(port, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["symbol_name_qualified_top_k"], false);
    assert_eq!(caps["symbol_name_qualified"]["enabled"], false);
    assert_eq!(caps["symbol_name_qualified"]["loopback_only"], true);
    assert_eq!(
        caps["symbol_name_qualified"]["scan_row_budget"],
        MAX_SYMBOL_QUALIFIED_SCAN_ROWS
    );
    assert_eq!(
        caps["limits"]["symbol_name_qualified_limit_default"],
        DEFAULT_SYMBOL_QUALIFIED_LIMIT
    );
    assert_eq!(
        caps["limits"]["symbol_name_qualified_limit_max"],
        MAX_SYMBOL_QUALIFIED_LIMIT
    );
    assert_eq!(
        caps["limits"]["symbol_name_qualified_max_bytes"],
        MAX_SYMBOL_QUALIFIED_BYTES
    );
    assert_eq!(
        caps["limits"]["symbol_name_qualified_scan_rows"],
        MAX_SYMBOL_QUALIFIED_SCAN_ROWS
    );
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == ENDPOINT));
    assert_typed_error(
        port,
        &qualified_uri(&gen_a, "Outer", "run", Some(10)),
        409,
        "symbol_name_qualified_unavailable",
        "default disabled",
    );
    let (status, headers, body) = http_request(
        port,
        "HEAD",
        &qualified_uri(&gen_a, "Outer", "run", Some(10)),
    )
    .unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let (status, old_symbols) = http_get(
        port,
        &format!("/api/v1/symbols?name=run&snapshot_id={gen_a}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{old_symbols}");
    assert!(!old_symbols["symbols"].as_array().unwrap().is_empty());
    let (status, prefix) = http_get(
        port,
        &format!("/api/v1/symbols/name-prefix?snapshot_id={gen_a}&prefix=run&limit=10"),
    )
    .unwrap();
    assert_eq!(status, 200, "{prefix}");
    drop(server);

    // Explicit loopback opt-in enables the route and matches #118 oracle.
    let port = free_port();
    let enabled_args = ["--snapshot", gen_a.as_str(), "--symbol-name-qualified"];
    let server = start_server(binary, &index, &repo, port, &enabled_args, "127.0.0.1");
    let (status, caps) = http_get(port, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["symbol_name_qualified_top_k"], true);
    assert_eq!(caps["symbol_name_qualified"]["enabled"], true);
    let outer = assert_http_oracle(port, &oracle, "Outer", "run", None, "enabled Outer.run");
    assert_eq!(outer["outcome"], "complete");
    assert_eq!(outer["entries"].as_array().unwrap().len(), 1);
    let (status, headers, body) =
        http_request(port, "HEAD", &qualified_uri(&gen_a, "Outer", "run", None)).unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let (status, headers, body) = http_request(
        port,
        "HEAD",
        &format!("{ENDPOINT}?snapshot_id=x&container=%ZZ&limit=999"),
    )
    .unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    drop(server);
}

#[test]
fn cli_serve_symbol_name_qualified_real_git_two_generations_oracle_and_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, index, gen_a) = setup_real_git_a(&tmp);
    let oracle_a = Searcher::open_generation(Path::new(""), &index, &gen_a).unwrap();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let args_a = ["--snapshot", gen_a.as_str(), "--symbol-name-qualified"];
    let server_a = start_server(binary, &index, &repo, port_a, &args_a, "127.0.0.1");

    // Real Git Python tree-sitter containers populated by the pipeline.
    let a_outer = assert_http_oracle(port_a, &oracle_a, "Outer", "run", None, "A Outer.run");
    let a_other = assert_http_oracle(port_a, &oracle_a, "Other", "run", None, "A Other.run");
    let outer_id = a_outer["entries"][0]["symbol_id"].as_i64().unwrap();
    let other_id = a_other["entries"][0]["symbol_id"].as_i64().unwrap();
    assert_ne!(outer_id, other_id);
    assert_eq!(a_outer["entries"][0]["container"], "Outer");
    assert_eq!(a_other["entries"][0]["container"], "Other");
    let a_over = assert_http_oracle(port_a, &oracle_a, "Over", "tick", None, "A Over.tick K=20");
    assert_eq!(a_over["outcome"], "truncated");
    assert_eq!(a_over["entries"].as_array().unwrap().len(), 20);
    let a_over21 = assert_http_oracle(
        port_a,
        &oracle_a,
        "Over",
        "tick",
        Some(21),
        "A Over.tick K=21",
    );
    assert_eq!(a_over21["outcome"], "complete");
    assert_eq!(a_over21["entries"].as_array().unwrap().len(), 21);
    let a_over1 = assert_http_oracle(
        port_a,
        &oracle_a,
        "Over",
        "tick",
        Some(1),
        "A Over.tick K=1",
    );
    assert_eq!(a_over1["outcome"], "truncated");
    assert_eq!(a_over1["work"]["matches_seen"], 2);

    // Literal Unicode/case/URL encoding, raw plus single decode.
    let nfc = assert_http_oracle(
        port_a,
        &oracle_a,
        "Caf\u{e9}",
        "m\u{e9}todo",
        None,
        "A Cafe NFC",
    );
    assert_eq!(nfc["entries"].as_array().unwrap().len(), 1);
    let cafe_case = assert_http_oracle(port_a, &oracle_a, "Cafe", "m\u{e9}todo", None, "A Cafe");
    assert_eq!(cafe_case["entries"].as_array().unwrap().len(), 1);
    assert_ne!(
        nfc["entries"][0]["symbol_id"],
        cafe_case["entries"][0]["symbol_id"]
    );
    for (container, name, label) in [
        ("caf\u{e9}", "m\u{e9}todo", "lower cafe miss"),
        ("Caf\u{e9}", "metodo", "accent miss"),
        ("Outer.run", "run", "no dot split"),
        ("Missing", "run", "complete empty"),
    ] {
        let body = assert_http_oracle(port_a, &oracle_a, container, name, None, label);
        assert_eq!(body["outcome"], "complete", "{label}");
        assert!(body["entries"].as_array().unwrap().is_empty(), "{label}");
    }
    let encoded = assert_http_oracle(
        port_a,
        &oracle_a,
        "space name",
        "name+%_",
        None,
        "A encoded space plus percent",
    );
    assert_eq!(encoded["outcome"], "complete");
    assert_eq!(encoded["entries"].as_array().unwrap().len(), 1);
    assert_eq!(encoded["entries"][0]["container"], "space name");
    let (status, raw_plus) = http_get(
        port_a,
        &format!("{ENDPOINT}?snapshot_id={gen_a}&container=space+name&name=name%2B%25_"),
    )
    .unwrap();
    assert_eq!(status, 200, "{raw_plus}");
    assert_eq!(raw_plus["container"], "space name");
    assert_eq!(raw_plus["name"], "name+%_");
    assert_eq!(raw_plus["entries"].as_array().unwrap().len(), 1);

    // Missing container metadata explicit, not zero-result/complete.
    let missing = assert_http_oracle(
        port_a,
        &oracle_a,
        "Outer",
        "free_symbol",
        None,
        "A missing qualification metadata",
    );
    assert_eq!(missing["outcome"], "missing_qualification_metadata");
    assert!(missing["entries"].as_array().unwrap().is_empty());
    assert_eq!(missing["work"]["unqualified_container_rows"], 1);
    assert_eq!(missing["work"]["matches_seen"], 0);
    assert_eq!(missing["work"]["scanned_rows"], 1);

    // Publish generation B (remove Other.run, add Fresh.run and Outer.added_b).
    fs::remove_file(repo.join("a_other.py")).unwrap();
    write(
        &repo,
        "a_outer.py",
        "class Outer:\n    def run(self):\n        return 1\n    def added_b(self):\n        return 9\n",
    );
    write(
        &repo,
        "b_fresh.py",
        "class Fresh:\n    def run(self):\n        return 7\n",
    );
    commit_all(&repo, "generation B");
    let gen_b = build_generation(&repo, &index);
    assert_ne!(gen_a, gen_b);
    inject_extra_symbols(&index, &gen_b);
    let oracle_b = Searcher::open_generation(Path::new(""), &index, &gen_b).unwrap();
    let port_b = free_port();
    let args_b = ["--snapshot", gen_b.as_str(), "--symbol-name-qualified"];
    let server_b = start_server(binary, &index, &repo, port_b, &args_b, "127.0.0.1");
    let gens_after_b = generation_dirs(&index);

    // Dirty worktree is invisible to pinned servers.
    write(
        &repo,
        "dirty.py",
        "class Dirty:\n    def run(self):\n        return 9\n",
    );

    // Old A still returns A symbols; B returns new/removed correctly.
    let a_after_b = assert_http_oracle(port_a, &oracle_a, "Other", "run", None, "A after B");
    assert_eq!(a_after_b["outcome"], "complete");
    assert_eq!(a_after_b["entries"].as_array().unwrap().len(), 1);
    let a_fresh = assert_http_oracle(port_a, &oracle_a, "Fresh", "run", None, "A lacks Fresh");
    assert_eq!(a_fresh["outcome"], "complete");
    assert!(a_fresh["entries"].as_array().unwrap().is_empty());
    let b_fresh = assert_http_oracle(port_b, &oracle_b, "Fresh", "run", None, "B Fresh.run");
    assert_eq!(b_fresh["entries"].as_array().unwrap().len(), 1);
    let b_added = assert_http_oracle(
        port_b,
        &oracle_b,
        "Outer",
        "added_b",
        None,
        "B Outer.added_b",
    );
    assert_eq!(b_added["entries"].as_array().unwrap().len(), 1);
    let b_other = assert_http_oracle(port_b, &oracle_b, "Other", "run", None, "B removed Other");
    assert_eq!(b_other["outcome"], "complete");
    assert!(b_other["entries"].as_array().unwrap().is_empty());
    let b_dirty = assert_http_oracle(port_b, &oracle_b, "Dirty", "run", None, "B dirty absent");
    assert_eq!(b_dirty["outcome"], "complete");
    assert!(b_dirty["entries"].as_array().unwrap().is_empty());

    // Wrong pin is typed 409 and precedes input validation.
    assert_typed_error(
        port_a,
        &qualified_uri(&gen_b, "Outer", "run", None),
        409,
        "snapshot_mismatch",
        "server A with pin B",
    );
    assert_typed_error(
        port_b,
        &qualified_uri(&gen_a, "Outer", "run", None),
        409,
        "snapshot_mismatch",
        "server B with pin A",
    );
    assert_typed_error(
        port_a,
        &format!("{ENDPOINT}?snapshot_id={gen_b}&container=&name=&limit=0"),
        409,
        "snapshot_mismatch",
        "wrong pin before validation",
    );

    // Invalid/missing inputs and strict 4-key whitelist.
    let long = "x".repeat(MAX_SYMBOL_QUALIFIED_BYTES + 1);
    for uri in [
        format!("{ENDPOINT}?container=Outer&name=run"),
        format!("{ENDPOINT}?snapshot_id=&container=Outer&name=run"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&name=run"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&container=&name=run"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&container=Outer"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&container=Outer&name="),
        format!("{ENDPOINT}?snapshot_id={gen_b}&container=Outer%00x&name=run"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&container=Outer&name=run%00x"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&container={long}&name=run"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&container=Outer&name={long}"),
        qualified_uri(&gen_b, "Outer", "run", Some(0)),
        qualified_uri(&gen_b, "Outer", "run", Some(101)),
        format!("{ENDPOINT}?snapshot_id={gen_b}&container=Outer&name=run&limit=abc"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&container=Outer&name=run&limit=%2B1"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&container=Outer&name=run&limit=1&limit=2"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&container=Outer&name=run&prefix=run"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&container=Outer&name=bad%ZZ"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&container=%FF&name=run"),
        format!("{ENDPOINT}?snapshot_id={gen_b}&container=Outer&name=run&%FF=1"),
    ] {
        assert_typed_error(port_b, &uri, 400, "bad_request", "invalid qualified query");
    }

    // HEAD explicit 405 + Allow GET, body empty, subsequent GET unchanged.
    let (status, headers, body) = http_request(
        port_b,
        "HEAD",
        &qualified_uri(&gen_b, "Outer", "run", Some(1)),
    )
    .unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let (status, headers, body) = http_request(
        port_b,
        "HEAD",
        &format!("{ENDPOINT}?snapshot_id=x&container=%ZZ&limit=999"),
    )
    .unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let get_after_head =
        assert_http_oracle(port_b, &oracle_b, "Outer", "run", None, "GET after HEAD");
    assert_eq!(get_after_head["entries"].as_array().unwrap().len(), 1);

    // Old routes unchanged.
    let (status, b_symbols) = http_get(
        port_b,
        &format!("/api/v1/symbols?name=run&snapshot_id={gen_b}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{b_symbols}");
    assert!(b_symbols["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .any(|symbol| symbol["name"] == "run"));
    let (status, b_prefix) = http_get(
        port_b,
        &format!("/api/v1/symbols/name-prefix?snapshot_id={gen_b}&prefix=run&limit=10"),
    )
    .unwrap();
    assert_eq!(status, 200, "{b_prefix}");
    assert_eq!(b_prefix["snapshot_id"], gen_b.as_str());
    let (status, b_substring) = http_get(
        port_b,
        &format!("/api/v1/symbols/name-substring?snapshot_id={gen_b}&substring=run&limit=10"),
    )
    .unwrap();
    assert_eq!(status, 409, "{b_substring}");
    assert_eq!(b_substring["code"], "symbol_name_substring_unavailable");
    let seed_id: i64 = oracle_b
        .store()
        .conn()
        .query_row(
            "SELECT id FROM symbols WHERE name='run' AND container='Outer' LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let (status, location) = http_get(
        port_b,
        &format!("/api/v1/symbols/location?snapshot_id={gen_b}&symbol_id={seed_id}"),
    )
    .unwrap();
    assert_eq!(status, 200, "{location}");
    assert_eq!(location["snapshot_id"], gen_b.as_str());

    // Advance CURRENT to generation C; fixed servers ignore CURRENT and
    // reject pin C; A/B remain isolated.
    write(
        &repo,
        "a_outer.py",
        "class Outer:\n    def run(self):\n        return 10\n",
    );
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
        let fixed = assert_http_oracle(port, oracle, "Outer", "run", None, label);
        assert_eq!(fixed["snapshot_id"], snapshot.as_str());
        assert_typed_error(
            port,
            &qualified_uri(&gen_c, "Outer", "run", None),
            409,
            "snapshot_mismatch",
            "pin C on fixed server",
        );
    }
    let b_c_absent = assert_http_oracle(port_b, &oracle_b, "Fresh", "run", None, "B lacks C edit");
    assert_eq!(b_c_absent["entries"].as_array().unwrap().len(), 1);
    let mut expected_gens = gens_after_b;
    expected_gens.insert(gen_c.clone());
    assert_eq!(generation_dirs(&index), expected_gens);
    drop(server_a);
    drop(server_b);
}

#[test]
fn cli_serve_symbol_name_qualified_budget_exhausted_real_tcp() {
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
    let args_a = ["--snapshot", gen_a.as_str(), "--symbol-name-qualified"];
    let server_a = start_server(binary, &index, &repo, port_a, &args_a, "127.0.0.1");
    let a_empty = assert_http_oracle(port_a, &oracle_a, "Target", "hot", None, "A empty complete");
    assert_eq!(a_empty["outcome"], "complete");
    assert!(a_empty["entries"].as_array().unwrap().is_empty());

    write(
        &repo,
        "seed.c",
        "int seed_symbol(void) { return 0; }\nint second_symbol(void) { return 1; }\n",
    );
    commit_all(&repo, "generation B adds budget rows");
    let gen_b = build_generation(&repo, &index);
    assert_ne!(gen_a, gen_b);
    insert_mass_hot_symbols(&index, &gen_b);
    let oracle_b = Searcher::open_generation(Path::new(""), &index, &gen_b).unwrap();
    let port_b = free_port();
    let args_b = ["--snapshot", gen_b.as_str(), "--symbol-name-qualified"];
    let server_b = start_server(binary, &index, &repo, port_b, &args_b, "127.0.0.1");

    // Database truth: Target/hot exists strictly after the 4096-row budget.
    let conn = oracle_b.store().conn();
    let total_target: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM symbols WHERE name='hot' AND container='Target'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(total_target, 1);
    let oracle_late = oracle_b
        .symbol_name_qualified_top_k(&gen_b, "Target", "hot", None)
        .unwrap();
    assert_eq!(oracle_late.outcome, SymbolQualifiedOutcome::BudgetExhausted);
    assert!(oracle_late.entries.is_empty());
    assert_eq!(
        oracle_late.work.scanned_rows,
        MAX_SYMBOL_QUALIFIED_SCAN_ROWS
    );
    let b_late = assert_http_oracle(port_b, &oracle_b, "Target", "hot", None, "B budget empty");
    assert_eq!(b_late["outcome"], "budget_exhausted");
    assert_eq!(b_late["entries"], json!([]));
    assert_eq!(
        b_late["work"]["scanned_rows"],
        MAX_SYMBOL_QUALIFIED_SCAN_ROWS
    );
    assert_eq!(
        b_late["work"]["scan_budget"],
        MAX_SYMBOL_QUALIFIED_SCAN_ROWS
    );
    assert_eq!(b_late["work"]["matches_seen"], 0);
    assert_eq!(b_late["work"]["cursor_probes"], 1);
    assert_ne!(b_late["outcome"], "complete");
    assert_ne!(b_late["outcome"], "not_found");

    // Match at the very start before budget exhaustion still reports partial.
    let oracle_hit = oracle_b
        .symbol_name_qualified_top_k(&gen_b, "Other0000", "hot", None)
        .unwrap();
    assert_eq!(oracle_hit.outcome, SymbolQualifiedOutcome::BudgetExhausted);
    assert_eq!(oracle_hit.entries.len(), 1);
    assert_eq!(oracle_hit.entries[0].container, "Other0000");
    let b_hit = assert_http_oracle(
        port_b,
        &oracle_b,
        "Other0000",
        "hot",
        None,
        "B budget with hit",
    );
    assert_eq!(b_hit["outcome"], "budget_exhausted");
    assert_eq!(b_hit["entries"].as_array().unwrap().len(), 1);
    assert_eq!(b_hit["entries"][0]["container"], "Other0000");
    assert_eq!(b_hit["work"]["entries_returned"], 1);

    // Old A stays complete empty after B.
    let a_after_b = assert_http_oracle(port_a, &oracle_a, "Target", "hot", None, "A after B");
    assert_eq!(a_after_b["outcome"], "complete");
    assert!(a_after_b["entries"].as_array().unwrap().is_empty());
    drop(server_a);
    drop(server_b);
}
