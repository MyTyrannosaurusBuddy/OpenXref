//! Real `xref serve` TCP tests for `GET /api/v1/symbols/location` (#105).
//!
//! Exercises a real Git repository, two fixed generations with rename/remove/
//! add and CURRENT/worktree drift, #103 candidate IDs fed into the #105
//! location endpoint with exact #104 library oracle parity, located vs known
//! no-readable vs unknown separation, strict query errors, hard-limit mapping,
//! HEAD/Allow, capabilities and old-route regression.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{
    Searcher, SymbolLocationQueryError, SymbolLocationResolution, MAX_SYMBOL_LOCATION_ROWS,
};
use xref_index::store::Store;

const CRLF_UTF8_CONTENT: &str =
    "// é\r\n/* é */ int alpha(void) { return 1; }\r\nint beta(void) { return 2; }\r\n";
/// CRLF + emoji/CJK/é before `int gamma`, so the raw 1-based byte column
/// differs from the UTF-16 code-unit column.
const EMOJI_CJK_CONTENT: &str = "// 😀 CJK 中文\r\n/* 😀中é */ int gamma(void) { return 1; }\r\n";

fn git_blob(root: &Path, commit: &str, path: &str) -> Vec<u8> {
    let output = Command::new("git")
        .current_dir(root)
        .args(["show", &format!("{commit}:{path}")])
        .output()
        .unwrap_or_else(|error| panic!("git show {commit}:{path} failed to start: {error}"));
    assert!(
        output.status.success(),
        "git show {commit}:{path} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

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
        &["config", "user.email", "symbol-location-serve@example.test"],
    );
    git(root, &["config", "user.name", "Symbol Location Serve Test"]);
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

fn location_uri(snapshot: &str, symbol_id: i64) -> String {
    format!(
        "/api/v1/symbols/location?snapshot_id={}&symbol_id={symbol_id}",
        query_encode(snapshot)
    )
}

fn prefix_uri(snapshot: &str, prefix: &str) -> String {
    format!(
        "/api/v1/symbols/name-prefix?snapshot_id={}&prefix={}",
        query_encode(snapshot),
        query_encode(prefix)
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
    start_server_flags(binary, index, repo, port, snapshot, &[])
}

fn start_server_flags(
    binary: &str,
    index: &Path,
    repo: &Path,
    port: u16,
    snapshot: Option<&str>,
    extra_args: &[&str],
) -> Server {
    let mut command = Command::new(binary);
    command.args(["serve", "-i"]).arg(index).arg("-r").arg(repo);
    if let Some(snapshot) = snapshot {
        command.args(["--snapshot", snapshot]);
    }
    command.args(extra_args);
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

struct ControlledIds {
    decl: i64,
    crlf: i64,
    orphan: i64,
    empty: i64,
    limit: Option<i64>,
}

fn inject_symbols(index: &Path, generation: &str, with_limit: bool) -> ControlledIds {
    let db = index
        .join("generations")
        .join(generation)
        .join("index.sqlite");
    let mut store = Store::open_rw(&db).unwrap();
    let file_id =
        |store: &Store, path: &str| -> i64 { store.file_by_path(path).unwrap().unwrap().id };
    let dual_a = file_id(&store, "src/dual_a.c");
    let crlf = file_id(&store, "src/crlf_utf8.c");
    let decl = add_symbol(
        &mut store,
        "l1",
        "ctrl_decl",
        "c",
        "ctrl_decl",
        "function",
        None,
    );
    store
        .insert_symbol_location(decl, dual_a, 0, 3, 1, 1, 1, 4, "declaration")
        .unwrap();
    let alpha = CRLF_UTF8_CONTENT.find("int alpha").unwrap() as u32;
    let crlf_id = add_symbol(
        &mut store,
        "l1",
        "ctrl_crlf",
        "c",
        "ctrl_crlf",
        "function",
        None,
    );
    store
        .insert_symbol_location(crlf_id, crlf, alpha, alpha + 3, 2, 10, 2, 13, "definition")
        .unwrap();
    let orphan = store
        .upsert_external_symbol("scip", "ext_ctrl_orphan")
        .unwrap();
    let empty = add_symbol(
        &mut store,
        "l1",
        "ctrl_empty",
        "c",
        "ctrl_empty",
        "function",
        None,
    );
    let limit = with_limit.then(|| {
        let id = add_symbol(
            &mut store,
            "l1",
            "ctrl_limit",
            "c",
            "ctrl_limit",
            "function",
            None,
        );
        store.conn().execute_batch("BEGIN").unwrap();
        for _ in 0..=MAX_SYMBOL_LOCATION_ROWS {
            store
                .insert_symbol_location(id, dual_a, 0, 3, 1, 1, 1, 4, "declaration")
                .unwrap();
        }
        store.conn().execute_batch("COMMIT").unwrap();
        id
    });
    ControlledIds {
        decl,
        crlf: crlf_id,
        orphan,
        empty,
        limit,
    }
}

fn identity_json(identity: &xref_index::search::SymbolIdentity) -> Value {
    json!({
        "snapshot_id": &identity.snapshot_id,
        "symbol_id": identity.symbol_id,
        "name": &identity.name,
        "scheme": &identity.scheme,
        "kind": &identity.kind,
        "lang": &identity.lang,
        "container": &identity.container,
    })
}

fn expected_body(resolution: &SymbolLocationResolution) -> Value {
    match resolution {
        SymbolLocationResolution::Located {
            identity, location, ..
        } => {
            let mut body = identity_json(identity);
            let object = body.as_object_mut().unwrap();
            object.insert("status".to_string(), json!("located"));
            object.insert(
                "location".to_string(),
                json!({
                    "location_id": location.location_id,
                    "path": &location.path,
                    "role": &location.role,
                    "start_byte": location.start_byte,
                    "end_byte": location.end_byte,
                    "line": location.line,
                    "col": location.col,
                    "end_line": location.end_line,
                    "end_col": location.end_col,
                }),
            );
            body
        }
        SymbolLocationResolution::NoReadableLocation { identity, .. } => {
            let mut body = identity_json(identity);
            body.as_object_mut()
                .unwrap()
                .insert("status".to_string(), json!("no_readable_location"));
            body
        }
    }
}

fn assert_exact_response_contract(body: &Value, located: bool) {
    let mut expected: BTreeSet<&str> = [
        "snapshot_id",
        "symbol_id",
        "name",
        "scheme",
        "kind",
        "lang",
        "container",
        "status",
    ]
    .into_iter()
    .collect();
    if located {
        expected.insert("location");
        let location = body["location"].as_object().unwrap();
        assert_eq!(
            location.keys().cloned().collect::<BTreeSet<_>>(),
            [
                "location_id",
                "path",
                "role",
                "start_byte",
                "end_byte",
                "line",
                "col",
                "end_line",
                "end_col"
            ]
            .into_iter()
            .map(str::to_string)
            .collect::<BTreeSet<_>>()
        );
    } else {
        assert!(body.get("location").is_none());
    }
    assert_eq!(
        body.as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>(),
        expected
            .into_iter()
            .map(str::to_string)
            .collect::<BTreeSet<_>>()
    );
    assert!(body.get("work").is_none());
    assert!(body.get("total").is_none());
    assert!(body.get("cursor").is_none());
    assert!(body.get("next_cursor").is_none());
    assert!(body.get("symbol").is_none());
}

fn assert_http_oracle(port: u16, searcher: &Searcher, symbol_id: i64, label: &str) -> Value {
    let snapshot = searcher.snapshot_id();
    let resolution = searcher
        .symbol_location_by_id(snapshot, symbol_id)
        .unwrap_or_else(|error| panic!("{label}: library oracle failed for {symbol_id}: {error}"));
    let located = matches!(resolution, SymbolLocationResolution::Located { .. });
    let expected = expected_body(&resolution);
    let (status, body) = http_get(port, &location_uri(snapshot, symbol_id)).unwrap();
    assert_eq!(status, 200, "{label}: {body}");
    assert_eq!(
        body, expected,
        "{label}: HTTP vs #104 library for {symbol_id}"
    );
    assert_eq!(body["snapshot_id"], snapshot);
    assert_eq!(body["symbol_id"], symbol_id);
    assert_eq!(
        body["status"],
        if located {
            "located"
        } else {
            "no_readable_location"
        }
    );
    assert_exact_response_contract(&body, located);
    body
}

fn candidates(port: u16, snapshot: &str, prefix: &str, label: &str) -> Vec<Value> {
    let (status, body) = http_get(port, &prefix_uri(snapshot, prefix)).unwrap();
    assert_eq!(status, 200, "{label}: {body}");
    body["entries"].as_array().unwrap().clone()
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
    assert!(error.get("status").is_none(), "{label}: {error}");
    assert!(error.get("location").is_none(), "{label}: {error}");
    assert!(error.get("work").is_none(), "{label}: {error}");
    error
}

#[test]
fn cli_serve_symbols_location_real_git_two_generations_oracle_and_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(
        &repo,
        "src/dual_a.c",
        "int shared_name(void) { return 1; }\n",
    );
    write(
        &repo,
        "src/dual_b.c",
        "int shared_name(void) { return 2; }\n",
    );
    write(&repo, "include/api.h", "int api_fn(int x);\n");
    write(&repo, "src/api_impl.c", "int api_fn(int x) { return x; }\n");
    write(&repo, "src/crlf_utf8.c", CRLF_UTF8_CONTENT);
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
    commit_all(&repo, "generation A");
    let gen_a = build_generation(&repo, &index);
    let ctrl_a = inject_symbols(&index, &gen_a, true);
    let oracle_a = Searcher::open_generation(Path::new(""), &index, &gen_a).unwrap();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let server_a = start_server(binary, &index, &repo, port_a, Some(&gen_a));
    let gens_after_a = generation_dirs(&index);

    // #103 candidate IDs -> #105 location, item-by-item against #104.
    let shared_entries = candidates(port_a, &gen_a, "shared", "A shared candidates");
    assert_eq!(shared_entries.len(), 2);
    let mut paths = BTreeSet::new();
    let mut ids = BTreeSet::new();
    for entry in &shared_entries {
        let id = entry["symbol_id"].as_i64().unwrap();
        ids.insert(id);
        let body = assert_http_oracle(port_a, &oracle_a, id, "A shared location");
        assert_eq!(body["name"], "shared_name");
        assert_eq!(body["status"], "located");
        paths.insert(body["location"]["path"].as_str().unwrap().to_string());
    }
    assert_eq!(ids.len(), 2, "same-name distinct IDs stay distinct");
    assert_eq!(
        paths.into_iter().collect::<Vec<_>>(),
        vec!["src/dual_a.c", "src/dual_b.c"]
    );

    let api_entries = candidates(port_a, &gen_a, "api_fn", "A api_fn candidates");
    assert!(!api_entries.is_empty());
    let mut saw_api_definition = false;
    for entry in &api_entries {
        let id = entry["symbol_id"].as_i64().unwrap();
        let body = assert_http_oracle(port_a, &oracle_a, id, "A api_fn location");
        if body["location"]["path"] == "src/api_impl.c" {
            assert_eq!(body["location"]["role"], "definition");
            saw_api_definition = true;
        }
        if body["location"]["path"] == "include/api.h" {
            assert_eq!(body["location"]["role"], "declaration");
        }
    }
    assert!(saw_api_definition);

    let decl_entries = candidates(port_a, &gen_a, "ctrl_decl", "A decl candidates");
    assert_eq!(decl_entries.len(), 1);
    let decl_id = decl_entries[0]["symbol_id"].as_i64().unwrap();
    assert_eq!(decl_id, ctrl_a.decl);
    let decl_body = assert_http_oracle(port_a, &oracle_a, decl_id, "A declaration");
    assert_eq!(decl_body["location"]["role"], "declaration");

    // CRLF + multi-byte byte-column coordinates via real TCP.
    let crlf_entries = candidates(port_a, &gen_a, "ctrl_crlf", "A crlf candidates");
    assert_eq!(crlf_entries.len(), 1);
    let crlf_id = crlf_entries[0]["symbol_id"].as_i64().unwrap();
    assert_eq!(crlf_id, ctrl_a.crlf);
    let crlf_body = assert_http_oracle(port_a, &oracle_a, crlf_id, "A CRLF location");
    let alpha = CRLF_UTF8_CONTENT.find("int alpha").unwrap() as u64;
    assert_eq!(crlf_body["location"]["path"], "src/crlf_utf8.c");
    assert_eq!(crlf_body["location"]["start_byte"], alpha);
    assert_eq!(crlf_body["location"]["end_byte"], alpha + 3);
    assert_eq!(crlf_body["location"]["line"], 2);
    assert_eq!(crlf_body["location"]["col"], 10);
    assert_eq!(crlf_body["location"]["end_line"], 2);
    assert_eq!(crlf_body["location"]["end_col"], 13);

    // Known identities without readable location (orphan/external + empty).
    for prefix in ["ext_ctrl_orphan", "ctrl_empty"] {
        let entries = candidates(port_a, &gen_a, prefix, "A no-location candidates");
        assert_eq!(entries.len(), 1, "{prefix}");
        let id = entries[0]["symbol_id"].as_i64().unwrap();
        let body = assert_http_oracle(port_a, &oracle_a, id, "A no readable location");
        assert_eq!(body["status"], "no_readable_location");
        assert!(body.get("location").is_none());
    }
    let orphan_body = assert_http_oracle(port_a, &oracle_a, ctrl_a.orphan, "A orphan identity");
    assert_eq!(orphan_body["scheme"], "scip");
    assert_eq!(orphan_body["kind"], "external");
    assert_eq!(orphan_body["lang"], "");
    assert_eq!(orphan_body["container"], Value::Null);
    assert_http_oracle(port_a, &oracle_a, ctrl_a.empty, "A empty identity");

    // Unknown ID -> 404 not_found; hard limit -> separate 500 code.
    assert_typed_error(
        port_a,
        &location_uri(&gen_a, i64::MAX),
        404,
        "not_found",
        "A unknown symbol",
    );
    let limit_id = ctrl_a.limit.expect("limit fixture symbol");
    let limit_entries = candidates(port_a, &gen_a, "ctrl_limit", "A limit candidates");
    assert_eq!(limit_entries.len(), 1);
    assert_eq!(limit_entries[0]["symbol_id"].as_i64().unwrap(), limit_id);
    assert!(matches!(
        oracle_a.symbol_location_by_id(&gen_a, limit_id),
        Err(SymbolLocationQueryError::LocationLimitExceeded { .. })
    ));
    let limit_error = assert_typed_error(
        port_a,
        &location_uri(&gen_a, limit_id),
        500,
        "symbol_location_limit_exceeded",
        "A hard location limit",
    );
    let limit_message = limit_error["error"].as_str().unwrap();
    assert!(!limit_message.contains("4096"), "{limit_error}");
    assert!(!limit_message.contains("src/"), "{limit_error}");

    // Publish generation B (rename/remove/add), then publish C later.
    fs::rename(repo.join("a.c"), repo.join("renamed_a.c")).unwrap();
    write(
        &repo,
        "renamed_a.c",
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
    let ctrl_b = inject_symbols(&index, &gen_b, false);
    let oracle_b = Searcher::open_generation(Path::new(""), &index, &gen_b).unwrap();
    let port_b = free_port();
    let server_b = start_server(binary, &index, &repo, port_b, Some(&gen_b));
    let gens_after_b = generation_dirs(&index);

    // Dirty worktree after B is invisible to both fixed pinned servers.
    write(&repo, "dirty.c", "int alpha_dirty(void) { return 9; }\n");
    write(&repo, "c.c", "int alpha_dirty_edit(void) { return 10; }\n");

    let a_alpha = candidates(port_a, &gen_a, "alpha", "A alpha after B");
    let a_names: BTreeSet<String> = a_alpha
        .iter()
        .map(|entry| entry["name"].as_str().unwrap().to_string())
        .collect();
    assert!(a_names.contains("alpha_old"));
    assert!(a_names.contains("alpha_remove"));
    assert!(!a_names.contains("alpha_new"));
    for entry in &a_alpha {
        assert_http_oracle(
            port_a,
            &oracle_a,
            entry["symbol_id"].as_i64().unwrap(),
            "A alpha after B",
        );
    }
    let a_dirty = candidates(port_a, &gen_a, "alpha_dirty", "A dirty absent");
    assert!(a_dirty.is_empty());

    let b_alpha = candidates(port_b, &gen_b, "alpha", "B alpha");
    let b_names: BTreeSet<String> = b_alpha
        .iter()
        .map(|entry| entry["name"].as_str().unwrap().to_string())
        .collect();
    assert!(b_names.contains("alpha_new"));
    assert!(b_names.contains("alpha_added"));
    assert!(!b_names.contains("alpha_old"));
    assert!(!b_names.contains("alpha_remove"));
    for entry in &b_alpha {
        assert_http_oracle(
            port_b,
            &oracle_b,
            entry["symbol_id"].as_i64().unwrap(),
            "B alpha",
        );
    }
    let b_dirty = candidates(port_b, &gen_b, "alpha_dirty_edit", "B dirty absent");
    assert!(b_dirty.is_empty());
    let b_crlf = assert_http_oracle(port_b, &oracle_b, ctrl_b.crlf, "B CRLF");
    assert_eq!(b_crlf["location"]["line"], 2);
    assert_eq!(b_crlf["location"]["col"], 10);

    // Cross-generation pins are typed 409 snapshot_mismatch, never fallback.
    assert_typed_error(
        port_a,
        &location_uri(&gen_b, ctrl_a.crlf),
        409,
        "snapshot_mismatch",
        "server A with pin B",
    );
    assert_typed_error(
        port_b,
        &location_uri(&gen_a, ctrl_b.crlf),
        409,
        "snapshot_mismatch",
        "server B with pin A",
    );

    // Invalid/missing/duplicate/unknown query parameters actual TCP.
    for uri in [
        format!("/api/v1/symbols/location?symbol_id={crlf_id}"),
        format!("/api/v1/symbols/location?snapshot_id=&symbol_id={crlf_id}"),
        format!("/api/v1/symbols/location?snapshot_id={gen_b}"),
        format!("/api/v1/symbols/location?snapshot_id={gen_b}&symbol_id="),
        format!("/api/v1/symbols/location?snapshot_id={gen_b}&symbol_id=0"),
        format!("/api/v1/symbols/location?snapshot_id={gen_b}&symbol_id=-1"),
        format!("/api/v1/symbols/location?snapshot_id={gen_b}&symbol_id=%2B1"),
        format!("/api/v1/symbols/location?snapshot_id={gen_b}&symbol_id=1.0"),
        format!("/api/v1/symbols/location?snapshot_id={gen_b}&symbol_id=0x10"),
        format!("/api/v1/symbols/location?snapshot_id={gen_b}&symbol_id=%201"),
        format!("/api/v1/symbols/location?snapshot_id={gen_b}&symbol_id=1%20"),
        format!("/api/v1/symbols/location?snapshot_id={gen_b}&symbol_id=%FF"),
        format!("/api/v1/symbols/location?snapshot_id={gen_b}&symbol_id=bad%ZZ"),
        format!(
            "/api/v1/symbols/location?snapshot_id={gen_b}&symbol_id=999999999999999999999999999999"
        ),
        format!("/api/v1/symbols/location?snapshot_id={gen_b}&symbol_id={crlf_id}&limit=1"),
        format!("/api/v1/symbols/location?snapshot_id={gen_b}&symbol_id={crlf_id}&prefix=x"),
        format!("/api/v1/symbols/location?snapshot_id={gen_b}&symbol_id={crlf_id}&symbol_id=1"),
        format!("/api/v1/symbols/location?snapshot_id={gen_b}&symbol_id={crlf_id}&%73ymbol_id=1"),
        format!(
            "/api/v1/symbols/location?snapshot_id={gen_b}&%73napshot_id={gen_b}&symbol_id={crlf_id}"
        ),
        format!("/api/v1/symbols/location?snapshot_id={gen_b}&symbol_id={crlf_id}&%FF=1"),
    ] {
        assert_typed_error(port_b, &uri, 400, "bad_request", "invalid location query");
    }
    assert_typed_error(
        port_b,
        &format!("/api/v1/symbols/location?snapshot_id={gen_a}&symbol_id=bad"),
        409,
        "snapshot_mismatch",
        "wrong pin before symbol_id validation",
    );

    // HEAD actual TCP: 405 + Allow: GET, empty body, malformed query also 405,
    // then GET still matches the library oracle.
    let (status, headers, body) =
        http_request(port_b, "HEAD", &location_uri(&gen_b, crlf_id)).unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let (status, headers, body) = http_request(
        port_b,
        "HEAD",
        "/api/v1/symbols/location?snapshot_id=x&symbol_id=%ZZ&limit=1",
    )
    .unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let after_head = assert_http_oracle(port_b, &oracle_b, ctrl_b.crlf, "B after HEAD");
    assert_eq!(after_head, b_crlf);

    // Capabilities and old routes regression.
    let (status, caps) = http_get(port_b, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    let endpoints = caps["endpoints"].as_array().unwrap();
    assert!(endpoints
        .iter()
        .any(|endpoint| endpoint == "/api/v1/symbols/location"));
    assert!(endpoints
        .iter()
        .any(|endpoint| endpoint == "/api/v1/symbols/name-prefix"));
    assert_eq!(caps["features"]["symbol_location_by_id"], true);
    assert_eq!(caps["features"]["symbol_name_prefix_top_k"], true);
    assert_eq!(caps["limits"]["symbols_limit_max"], 500);
    assert_eq!(caps["limits"]["symbol_name_prefix_limit_default"], 20);
    assert_eq!(caps["limits"]["symbol_name_prefix_limit_max"], 100);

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
    let seed_id = shared_entries[0]["symbol_id"].as_i64().unwrap();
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

    // Advance CURRENT to generation C; both fixed pinned servers ignore it
    // and reject pin C without INDEX_FORMAT/schema changes.
    write(&repo, "a.c", "int alpha_c(void) { return 11; }\n");
    git(&repo, &["add", "a.c"]);
    git(&repo, &["commit", "-q", "-m", "generation C"]);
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
        let fixed = assert_http_oracle(port, oracle, ctrl_a.crlf, label);
        assert_eq!(fixed["snapshot_id"], snapshot.as_str());
        assert_typed_error(
            port,
            &location_uri(&gen_c, ctrl_a.crlf),
            409,
            "snapshot_mismatch",
            "pin C on fixed server",
        );
    }
    let b_c_absent = candidates(port_b, &gen_b, "alpha_c", "B c absent");
    assert!(b_c_absent.is_empty());

    // Generation dirs only from test builds A/B/C; CURRENT is C; no server
    // request rewrote CURRENT or created generations.
    let mut expected_gens = gens_after_b;
    expected_gens.insert(gen_c.clone());
    assert_eq!(generation_dirs(&index), expected_gens);
    assert!(gens_after_a.is_subset(&expected_gens));
    assert_eq!(
        fs::read_to_string(index.join("CURRENT")).unwrap().trim(),
        gen_c
    );
    drop(server_a);
    drop(server_b);
}

// ---------------------------------------------------------------------------
// #155 MCP stdio openxref_symbols_location acceptance helpers

struct ExtraIds {
    both: i64,
    unicode: i64,
}

fn inject_more_symbols(index: &Path, generation: &str) -> ExtraIds {
    let db = index
        .join("generations")
        .join(generation)
        .join("index.sqlite");
    let mut store = Store::open_rw(&db).unwrap();
    let dual_a = store.file_by_path("src/dual_a.c").unwrap().unwrap().id;
    let dual_b = store.file_by_path("src/dual_b.c").unwrap().unwrap().id;
    let emoji = store.file_by_path("src/emoji_cjk.c").unwrap().unwrap().id;
    // Declaration + definition rows: definition must win while the stored
    // role is returned verbatim.
    let both = add_symbol(
        &mut store,
        "l1",
        "ctrl_both",
        "c",
        "ctrl_both",
        "function",
        None,
    );
    store
        .insert_symbol_location(both, dual_a, 0, 3, 1, 1, 1, 4, "declaration")
        .unwrap();
    store
        .insert_symbol_location(both, dual_b, 0, 3, 1, 1, 1, 4, "definition")
        .unwrap();
    let gamma_start = EMOJI_CJK_CONTENT.find("int gamma").unwrap() as u32;
    let line2_start = EMOJI_CJK_CONTENT.find('\n').unwrap() as u32 + 1;
    let line = EMOJI_CJK_CONTENT.as_bytes()[..gamma_start as usize]
        .iter()
        .filter(|byte| **byte == b'\n')
        .count() as u32
        + 1;
    let col = gamma_start - line2_start + 1;
    let unicode = add_symbol(
        &mut store,
        "l1",
        "ctrl_unicode",
        "c",
        "ctrl_unicode",
        "function",
        None,
    );
    store
        .insert_symbol_location(
            unicode,
            emoji,
            gamma_start,
            gamma_start + 3,
            line,
            col,
            line,
            col + 3,
            "definition",
        )
        .unwrap();
    ExtraIds { both, unicode }
}

struct McpClient {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    rx: mpsc::Receiver<String>,
    reader: Option<thread::JoinHandle<()>>,
    stderr: Option<thread::JoinHandle<String>>,
    seen: Vec<String>,
    next_id: u64,
    expected_responses: usize,
}

impl McpClient {
    fn start(binary: &str, backend: &str) -> Self {
        let mut child = Command::new(binary)
            .args(["mcp", "--backend", backend])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn xref mcp");
        let stdin = child.stdin.take().expect("mcp stdin");
        let stdout = child.stdout.take().expect("mcp stdout");
        let stderr = child.stderr.take().expect("mcp stderr");
        let (tx, rx) = mpsc::channel();
        let reader = thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr = thread::spawn(move || {
            let mut text = String::new();
            let mut reader = BufReader::new(stderr);
            let _ = reader.read_to_string(&mut text);
            text
        });
        Self {
            child: Some(child),
            stdin: Some(stdin),
            rx,
            reader: Some(reader),
            stderr: Some(stderr),
            seen: Vec::new(),
            next_id: 0,
            expected_responses: 0,
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let mut message = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
        });
        if !params.is_null() {
            message["params"] = params;
        }
        self.expected_responses += 1;
        let stdin = self.stdin.as_mut().expect("mcp stdin open");
        writeln!(stdin, "{}", serde_json::to_string(&message).unwrap()).unwrap();
        stdin.flush().unwrap();
        let line = self
            .rx
            .recv_timeout(Duration::from_secs(15))
            .expect("timed out waiting for MCP stdout response");
        self.seen.push(line.clone());
        let value: Value = serde_json::from_str(&line)
            .unwrap_or_else(|error| panic!("MCP stdout line is not JSON: {error}: {line:?}"));
        assert_eq!(value["jsonrpc"], "2.0", "non JSON-RPC stdout line: {line}");
        assert_eq!(value["id"], id, "response id mismatch: {line}");
        value
    }

    fn notify(&mut self, method: &str, params: Value) {
        let mut message = json!({
            "jsonrpc": "2.0",
            "method": method,
        });
        if !params.is_null() {
            message["params"] = params;
        }
        let stdin = self.stdin.as_mut().expect("mcp stdin open");
        writeln!(stdin, "{}", serde_json::to_string(&message).unwrap()).unwrap();
        stdin.flush().unwrap();
    }

    fn init(&mut self) -> Value {
        let init = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "mcp-symbols-location-test", "version": "1.0"}
            }),
        );
        self.notify("notifications/initialized", json!({}));
        init
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
    }

    fn finish(mut self) -> (Vec<String>, String) {
        self.stdin.take();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut exited = false;
        while Instant::now() < deadline {
            if let Some(child) = self.child.as_mut() {
                if let Ok(Some(_)) = child.try_wait() {
                    exited = true;
                    break;
                }
            }
            thread::sleep(Duration::from_millis(25));
        }
        if !exited {
            if let Some(child) = self.child.as_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
            panic!("xref mcp did not exit after stdin close");
        }
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
        while let Ok(line) = self.rx.try_recv() {
            self.seen.push(line);
        }
        let stderr = self
            .stderr
            .take()
            .and_then(|handle| handle.join().ok())
            .unwrap_or_default();
        for line in &self.seen {
            let value: Value = serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("stdout contains non-JSON line {line:?}: {error}"));
            assert_eq!(value["jsonrpc"], "2.0");
            assert!(value.get("result").is_some() || value.get("error").is_some());
        }
        assert_eq!(self.seen.len(), self.expected_responses);
        (self.seen, stderr)
    }
}

struct RecordingProxy {
    port: u16,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl RecordingProxy {
    fn start(target_port: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_requests = Arc::clone(&requests);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut client, _)) => {
                        client.set_nonblocking(false).ok();
                        client.set_read_timeout(Some(Duration::from_secs(15))).ok();
                        client.set_write_timeout(Some(Duration::from_secs(15))).ok();
                        let mut raw = Vec::new();
                        let mut buf = [0u8; 4096];
                        let header_end = loop {
                            match client.read(&mut buf) {
                                Ok(0) => break None,
                                Ok(n) => {
                                    raw.extend_from_slice(&buf[..n]);
                                    if let Some(pos) = find_subsequence(&raw, b"\r\n\r\n") {
                                        break Some(pos);
                                    }
                                }
                                Err(_) => break None,
                            }
                        };
                        let Some(header_end) = header_end else {
                            continue;
                        };
                        let request_line = String::from_utf8_lossy(&raw[..header_end])
                            .lines()
                            .next()
                            .unwrap_or("")
                            .to_string();
                        thread_requests.lock().unwrap().push(request_line);
                        let Ok(mut upstream) = TcpStream::connect(("127.0.0.1", target_port))
                        else {
                            continue;
                        };
                        upstream
                            .set_read_timeout(Some(Duration::from_secs(15)))
                            .ok();
                        upstream
                            .set_write_timeout(Some(Duration::from_secs(15)))
                            .ok();
                        if upstream.write_all(&raw[..header_end + 4]).is_err()
                            || upstream.flush().is_err()
                        {
                            continue;
                        }
                        let mut response = Vec::new();
                        let mut rbuf = [0u8; 8192];
                        loop {
                            match upstream.read(&mut rbuf) {
                                Ok(0) => break,
                                Ok(n) => response.extend_from_slice(&rbuf[..n]),
                                Err(_) => break,
                            }
                        }
                        let _ = client.write_all(&response);
                        let _ = client.flush();
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn take_requests(&self) -> Vec<String> {
        let mut guard = self.requests.lock().unwrap();
        std::mem::take(&mut *guard)
    }
}

impl Drop for RecordingProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn percent_decode_once(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap();
            out.push(u8::from_str_radix(hex, 16).unwrap());
            i += 3;
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

fn parse_captured_get(request_line: &str) -> (String, String, Vec<(String, String)>) {
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();
    let (path, query) = target
        .split_once('?')
        .map(|(p, q)| (p.to_string(), q.to_string()))
        .unwrap_or_else(|| (target.clone(), String::new()));
    let mut pairs = Vec::new();
    if !query.is_empty() {
        for pair in query.split('&') {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            pairs.push((percent_decode_once(k), percent_decode_once(v)));
        }
    }
    (method, path, pairs)
}

fn query_value<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn assert_mcp_text_matches_structured(result: &Value) {
    let content = result["content"].as_array().unwrap();
    assert_eq!(content.len(), 1, "{result}");
    assert_eq!(content[0]["type"], "text");
    let text_json: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text_json, result["structuredContent"]);
}

fn mcp_qualified_symbol_id(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    pin: &str,
    container: &str,
    name: &str,
) -> i64 {
    let result = client.call_tool(
        "openxref_symbols_qualified",
        json!({"snapshot_id": pin, "container": container, "name": name}),
    );
    let requests = proxy.take_requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let (method, path, pairs) = parse_captured_get(&requests[0]);
    assert_eq!(method, "GET");
    assert_eq!(path, "/api/v1/symbols/name-qualified");
    assert_eq!(query_value(&pairs, "snapshot_id"), Some(pin));
    assert_eq!(query_value(&pairs, "container"), Some(container));
    assert_eq!(query_value(&pairs, "name"), Some(name));
    let outer = &result["result"];
    assert_eq!(outer["isError"], false, "{outer}");
    assert_mcp_text_matches_structured(outer);
    let response = &outer["structuredContent"]["response"];
    assert_eq!(response["snapshot_id"], pin);
    assert_eq!(response["container"], container);
    assert_eq!(response["name"], name);
    assert_eq!(response["outcome"], "complete");
    response["entries"][0]["symbol_id"].as_i64().unwrap()
}

#[allow(clippy::too_many_arguments)]
fn mcp_location_success(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: u16,
    oracle: &Searcher,
    pin: &str,
    symbol_id: i64,
    expected_status: &str,
    label: &str,
) -> Value {
    let result = client.call_tool(
        "openxref_symbols_location",
        json!({"snapshot_id": pin, "symbol_id": symbol_id}),
    );
    let requests = proxy.take_requests();
    assert_eq!(requests.len(), 1, "{label}: {requests:?}");
    let (method, path, pairs) = parse_captured_get(&requests[0]);
    assert_eq!(method, "GET", "{label}");
    assert_eq!(path, "/api/v1/symbols/location", "{label}");
    assert_eq!(query_value(&pairs, "snapshot_id"), Some(pin), "{label}");
    let symbol_id_text = symbol_id.to_string();
    assert_eq!(
        query_value(&pairs, "symbol_id"),
        Some(symbol_id_text.as_str()),
        "{label}"
    );
    let (status, direct) = http_get(port, &location_uri(pin, symbol_id)).unwrap();
    assert_eq!(status, 200, "{label}: {direct}");
    let resolution = oracle
        .symbol_location_by_id(pin, symbol_id)
        .unwrap_or_else(|error| panic!("{label}: #104 oracle failed for {symbol_id}: {error}"));
    let expected = expected_body(&resolution);
    assert_eq!(direct, expected, "{label}: direct HTTP vs #104 oracle");
    assert_eq!(direct["status"], expected_status, "{label}: {direct}");
    let outer = &result["result"];
    assert_eq!(outer["isError"], false, "{label}: {outer}");
    assert_mcp_text_matches_structured(outer);
    let structured = &outer["structuredContent"];
    assert_eq!(structured["snapshot_id"], pin, "{label}");
    assert_eq!(
        structured["requested"],
        json!({"symbol_id": symbol_id}),
        "{label}"
    );
    assert_eq!(
        structured["provenance"],
        json!({"endpoint": "/api/v1/symbols/location", "snapshot_id": pin}),
        "{label}"
    );
    assert_eq!(structured["status"], expected_status, "{label}");
    assert_eq!(structured["response"], direct, "{label}");
    for key in [
        "snapshot_id",
        "symbol_id",
        "name",
        "scheme",
        "kind",
        "lang",
        "container",
    ] {
        assert_eq!(structured["identity"][key], direct[key], "{label}: {key}");
    }
    if expected_status == "located" {
        assert_eq!(structured["location"], direct["location"], "{label}");
        assert_exact_response_contract(&direct, true);
    } else {
        assert!(
            structured.get("location").is_none(),
            "{label}: {structured}"
        );
        assert_exact_response_contract(&direct, false);
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn mcp_location_error(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: u16,
    args: Value,
    expected_status: u16,
    expected_code: &str,
    requests_allowed: usize,
    label: &str,
) -> Value {
    let result = client.call_tool("openxref_symbols_location", args);
    let requests = proxy.take_requests();
    assert_eq!(requests.len(), requests_allowed, "{label}: {requests:?}");
    let outer = &result["result"];
    assert_eq!(outer["isError"], true, "{label}: {outer}");
    assert_mcp_text_matches_structured(outer);
    assert!(
        outer["structuredContent"].get("response").is_none(),
        "{label}"
    );
    assert!(
        outer["structuredContent"].get("location").is_none(),
        "{label}"
    );
    if requests_allowed == 1 {
        let (method, path, _) = parse_captured_get(&requests[0]);
        assert_eq!(method, "GET", "{label}");
        assert_eq!(path, "/api/v1/symbols/location", "{label}");
        let target = requests[0].split_whitespace().nth(1).unwrap();
        let (status, direct) = http_get(port, target).unwrap();
        assert_eq!(status, expected_status, "{label}: {direct}");
        assert_eq!(direct["code"], expected_code, "{label}: {direct}");
        assert_eq!(outer["structuredContent"], direct, "{label}");
        assert_eq!(outer["_meta"]["http_status"], expected_status, "{label}");
        if expected_status == 409 {
            assert!(
                outer["_meta"]["hint"].as_str().unwrap().contains("re-pin"),
                "{label}: {outer}"
            );
        }
    } else {
        assert_eq!(requests_allowed, 0, "{label}");
        assert_eq!(
            outer["structuredContent"]["code"], expected_code,
            "{label}: {outer}"
        );
        assert_eq!(outer["structuredContent"]["retryable"], false, "{label}");
        assert_eq!(outer["_meta"]["http_status"], 400, "{label}");
    }
    result
}

#[test]
fn mcp_stdio_symbols_location_real_git_ab_proxy_states_and_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(
        &repo,
        "src/dual_a.c",
        "int shared_name(void) { return 1; }\n",
    );
    write(
        &repo,
        "src/dual_b.c",
        "int shared_name(void) { return 2; }\n",
    );
    write(&repo, "src/crlf_utf8.c", CRLF_UTF8_CONTENT);
    write(&repo, "src/emoji_cjk.c", EMOJI_CJK_CONTENT);
    write(&repo, "include/api.h", "int api_fn(int x);\n");
    write(&repo, "src/api_impl.c", "int api_fn(int x) { return x; }\n");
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
        "a.c",
        "int alpha_old(void) { return 1; }\nint alpha_keep(void) { return 2; }\n",
    );
    write(&repo, "b.c", "int alpha_remove(void) { return 3; }\n");
    write(
        &repo,
        "c.c",
        "int Alpha_case(void) { return 4; }\nint alpha_extra(void) { return 5; }\n",
    );
    commit_all(&repo, "generation A");
    let commit_a = git(&repo, &["rev-parse", "HEAD"]);
    let gen_a = build_generation(&repo, &index);
    let ctrl_a = inject_symbols(&index, &gen_a, true);
    let extra_a = inject_more_symbols(&index, &gen_a);
    let oracle_a = Searcher::open_generation(Path::new(""), &index, &gen_a).unwrap();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let _server_a = start_server_flags(
        binary,
        &index,
        &repo,
        port_a,
        Some(&gen_a),
        &["--symbol-name-qualified"],
    );
    let proxy_a = RecordingProxy::start(port_a);
    let mut client_a = McpClient::start(binary, &proxy_a.url());
    let init_a = client_a.init();
    let instructions = init_a["result"]["instructions"].as_str().unwrap();
    for needle in [
        "openxref_workspace",
        "openxref_file",
        "openxref_xref",
        "openxref_refs",
        "openxref_relationships",
        "openxref_context",
        "openxref_search",
        "openxref_symbols_qualified",
        "openxref_symbols_location",
        "openxref_symbols_prefix",
        "openxref_symbols_prefix_pages",
        "openxref_file_find",
    ] {
        assert!(instructions.contains(needle), "{needle}: {instructions}");
    }
    for needle in [
        "GET /api/v1/symbols/location",
        "no_readable_location",
        "snapshot_mismatch",
        "symbol_location_limit_exceeded",
        "UTF-16",
    ] {
        assert!(instructions.contains(needle), "{needle}: {instructions}");
    }
    let listed = client_a.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 29);
    let tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_symbols_location")
        .expect("openxref_symbols_location tool");
    assert_eq!(
        tool["inputSchema"]["required"],
        json!(["snapshot_id", "symbol_id"])
    );
    assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    assert_eq!(
        tool["inputSchema"]["properties"]["snapshot_id"]["type"],
        "string"
    );
    assert_eq!(
        tool["inputSchema"]["properties"]["snapshot_id"]["minLength"],
        1
    );
    assert_eq!(
        tool["inputSchema"]["properties"]["symbol_id"]["type"],
        "integer"
    );
    assert_eq!(tool["inputSchema"]["properties"]["symbol_id"]["minimum"], 1);
    assert_eq!(
        tool["inputSchema"]["properties"]["symbol_id"]["maximum"].as_i64(),
        Some(i64::MAX)
    );
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    assert_eq!(tool["annotations"]["destructiveHint"], false);
    assert_eq!(tool["annotations"]["idempotentHint"], true);
    assert_eq!(tool["annotations"]["openWorldHint"], false);
    let description = tool["description"].as_str().unwrap();
    for needle in [
        "GET /api/v1/symbols/location",
        "no_readable_location",
        "not_found",
        "snapshot_mismatch",
        "symbol_location_limit_exceeded",
        "0-based half-open UTF-8 byte offsets",
        "raw 1-based byte columns",
        "never converted to or claimed as UTF-16",
        "role definition/declaration preserved verbatim",
        "No capability preflight GET",
        "exactly one GET",
        "never retried",
        "text JSON equals structuredContent",
    ] {
        assert!(description.contains(needle), "{needle}: {description}");
    }

    // #153 same-name distinct identities in two containers -> distinct
    // qualified symbol IDs -> distinct located files through explicit pins.
    let outer_id = mcp_qualified_symbol_id(&mut client_a, &proxy_a, &gen_a, "Outer", "run");
    let other_id = mcp_qualified_symbol_id(&mut client_a, &proxy_a, &gen_a, "Other", "run");
    assert_ne!(outer_id, other_id);
    let outer_loc = mcp_location_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        outer_id,
        "located",
        "Outer.run location",
    );
    let other_loc = mcp_location_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        other_id,
        "located",
        "Other.run location",
    );
    assert_eq!(
        outer_loc["result"]["structuredContent"]["location"]["path"],
        "a_outer.py"
    );
    assert_eq!(
        outer_loc["result"]["structuredContent"]["location"]["role"],
        "definition"
    );
    assert_eq!(
        other_loc["result"]["structuredContent"]["location"]["path"],
        "a_other.py"
    );
    assert_eq!(
        other_loc["result"]["structuredContent"]["location"]["role"],
        "definition"
    );
    assert_ne!(
        outer_loc["result"]["structuredContent"]["location"]["path"],
        other_loc["result"]["structuredContent"]["location"]["path"]
    );

    // Declaration vs definition from the real C pipeline: declaration-only
    // keeps role "declaration"; api_fn declaration/definition identities stay
    // distinct with raw roles.
    let api_entries = candidates(port_a, &gen_a, "api_fn", "A api_fn candidates");
    assert!(!api_entries.is_empty());
    let mut saw_api_definition = false;
    let mut saw_api_declaration = false;
    for entry in &api_entries {
        let id = entry["symbol_id"].as_i64().unwrap();
        let res = mcp_location_success(
            &mut client_a,
            &proxy_a,
            port_a,
            &oracle_a,
            &gen_a,
            id,
            "located",
            "api_fn location",
        );
        let location = &res["result"]["structuredContent"]["location"];
        if location["path"] == "src/api_impl.c" {
            assert_eq!(location["role"], "definition");
            saw_api_definition = true;
        }
        if location["path"] == "include/api.h" {
            assert_eq!(location["role"], "declaration");
            saw_api_declaration = true;
        }
    }
    assert!(saw_api_definition && saw_api_declaration);

    // Controlled declaration-only, definition-only and definition-wins rows.
    let decl = mcp_location_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        ctrl_a.decl,
        "located",
        "declaration-only",
    );
    assert_eq!(
        decl["result"]["structuredContent"]["location"]["role"],
        "declaration"
    );
    assert_eq!(
        decl["result"]["structuredContent"]["location"]["path"],
        "src/dual_a.c"
    );
    let crlf = mcp_location_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        ctrl_a.crlf,
        "located",
        "CRLF definition",
    );
    let alpha = CRLF_UTF8_CONTENT.find("int alpha").unwrap() as u64;
    let crlf_location = &crlf["result"]["structuredContent"]["location"];
    assert_eq!(crlf_location["path"], "src/crlf_utf8.c");
    assert_eq!(crlf_location["role"], "definition");
    assert_eq!(crlf_location["start_byte"], alpha);
    assert_eq!(crlf_location["end_byte"], alpha + 3);
    assert_eq!(crlf_location["line"], 2);
    assert_eq!(crlf_location["col"], 10);
    assert_eq!(crlf_location["end_line"], 2);
    assert_eq!(crlf_location["end_col"], 13);
    // The same position is 1-based UTF-16 column 9; location keeps the raw
    // 1-based byte column 10 and never claims UTF-16 semantics.
    let crlf_line2 = CRLF_UTF8_CONTENT.split('\n').nth(1).unwrap();
    let crlf_prefix = &crlf_line2[..crlf_line2.find("int alpha").unwrap()];
    assert_eq!(crlf_prefix.encode_utf16().count() + 1, 9);
    assert_ne!(
        crlf_location["col"].as_u64().unwrap(),
        (crlf_prefix.encode_utf16().count() + 1) as u64
    );

    let both = mcp_location_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        extra_a.both,
        "located",
        "definition wins over declaration",
    );
    let both_location = &both["result"]["structuredContent"]["location"];
    assert_eq!(both_location["path"], "src/dual_b.c");
    assert_eq!(both_location["role"], "definition");
    assert_eq!(both_location["start_byte"], 0);
    assert_eq!(both_location["end_byte"], 3);

    // CRLF + emoji/CJK/é: expected bytes/columns derived independently from
    // the fixed Git blob; raw 1-based byte column differs from UTF-16.
    let blob_a = git_blob(&repo, &commit_a, "src/emoji_cjk.c");
    assert_eq!(blob_a, EMOJI_CJK_CONTENT.as_bytes());
    let gamma_pos = find_subsequence(&blob_a, b"int gamma").unwrap();
    let gamma_line2_start = blob_a.iter().position(|byte| *byte == b'\n').unwrap() + 1;
    let gamma_line = blob_a[..gamma_pos]
        .iter()
        .filter(|byte| **byte == b'\n')
        .count() as u64
        + 1;
    let gamma_col = (gamma_pos - gamma_line2_start) as u64 + 1;
    let gamma_utf16_col = std::str::from_utf8(&blob_a[gamma_line2_start..gamma_pos])
        .unwrap()
        .encode_utf16()
        .count() as u64
        + 1;
    assert_eq!(&blob_a[gamma_pos..gamma_pos + 3], b"int");
    assert_eq!(gamma_line, 2);
    assert_eq!(gamma_col, 17);
    assert_eq!(gamma_utf16_col, 12);
    assert_ne!(gamma_col, gamma_utf16_col);
    let unicode = mcp_location_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        extra_a.unicode,
        "located",
        "emoji/CJK/é byte column",
    );
    let unicode_location = &unicode["result"]["structuredContent"]["location"];
    assert_eq!(unicode_location["path"], "src/emoji_cjk.c");
    assert_eq!(unicode_location["role"], "definition");
    assert_eq!(unicode_location["start_byte"], gamma_pos as u64);
    assert_eq!(unicode_location["end_byte"], gamma_pos as u64 + 3);
    assert_eq!(unicode_location["line"], gamma_line);
    assert_eq!(unicode_location["col"], gamma_col);
    assert_eq!(unicode_location["end_line"], gamma_line);
    assert_eq!(unicode_location["end_col"], gamma_col + 3);

    // Known identities without readable location: 200 no_readable_location,
    // full identity/status, no location field anywhere.
    for (symbol_id, label) in [(ctrl_a.orphan, "orphan"), (ctrl_a.empty, "empty")] {
        let res = mcp_location_success(
            &mut client_a,
            &proxy_a,
            port_a,
            &oracle_a,
            &gen_a,
            symbol_id,
            "no_readable_location",
            label,
        );
        let structured = &res["result"]["structuredContent"];
        assert_eq!(structured["status"], "no_readable_location");
        assert!(structured.get("location").is_none());
        assert!(structured["response"].get("location").is_none());
        assert_eq!(structured["response"]["symbol_id"], symbol_id);
        if symbol_id == ctrl_a.orphan {
            assert_eq!(structured["identity"]["scheme"], "scip");
            assert_eq!(structured["identity"]["kind"], "external");
            assert_eq!(structured["identity"]["lang"], "");
            assert_eq!(structured["identity"]["container"], Value::Null);
        }
    }

    // Unknown ID -> 404 not_found; 4097 candidate rows -> distinct 500
    // symbol_location_limit_exceeded; both exactly one GET with direct parity.
    mcp_location_error(
        &mut client_a,
        &proxy_a,
        port_a,
        json!({"snapshot_id": gen_a, "symbol_id": 999_999_999i64}),
        404,
        "not_found",
        1,
        "unknown symbol id",
    );
    let limit_id = ctrl_a.limit.expect("limit fixture symbol");
    let limit_error = mcp_location_error(
        &mut client_a,
        &proxy_a,
        port_a,
        json!({"snapshot_id": gen_a, "symbol_id": limit_id}),
        500,
        "symbol_location_limit_exceeded",
        1,
        "hard location limit",
    );
    assert_eq!(
        limit_error["result"]["structuredContent"]["retryable"],
        false
    );
    let limit_message = limit_error["result"]["structuredContent"]["error"]
        .as_str()
        .unwrap();
    assert!(!limit_message.contains("4096"), "{limit_message}");
    assert!(!limit_message.contains("src/"), "{limit_message}");

    // Exact 64-bit integers (0, negative, > int64 up to u64::MAX) are
    // forwarded once and match backend typed 400. Wrong pin wins over such
    // forwarded invalid symbol_id (409 snapshot_mismatch + re-pin hint).
    for raw in [
        "0",
        "-1",
        "-9223372036854775808",
        "9223372036854775808",
        "18446744073709551615",
    ] {
        let symbol_id: Value = serde_json::from_str(raw).unwrap();
        let res = mcp_location_error(
            &mut client_a,
            &proxy_a,
            port_a,
            json!({"snapshot_id": gen_a, "symbol_id": symbol_id}),
            400,
            "bad_request",
            1,
            &format!("forwarded symbol_id {raw}"),
        );
        assert_eq!(res["result"]["structuredContent"]["retryable"], false);
    }
    let wrong_pin_priority = mcp_location_error(
        &mut client_a,
        &proxy_a,
        port_a,
        json!({"snapshot_id": "not-the-loaded-snapshot", "symbol_id": 0}),
        409,
        "snapshot_mismatch",
        1,
        "wrong pin priority over invalid symbol_id",
    );
    assert!(wrong_pin_priority["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));

    // Local structural errors: typed 400 bad_request, zero backend requests.
    let huge_over_u64: Value = serde_json::from_str("18446744073709551616").unwrap();
    for (args, label) in [
        (json!({"symbol_id": outer_id}), "missing snapshot_id"),
        (
            json!({"snapshot_id": "", "symbol_id": outer_id}),
            "empty pin",
        ),
        (
            json!({"snapshot_id": " ", "symbol_id": outer_id}),
            "blank pin",
        ),
        (
            json!({"snapshot_id": null, "symbol_id": outer_id}),
            "null pin",
        ),
        (
            json!({"snapshot_id": 7, "symbol_id": outer_id}),
            "non-string pin",
        ),
        (json!({"snapshot_id": gen_a}), "missing symbol_id"),
        (
            json!({"snapshot_id": gen_a, "symbol_id": null}),
            "null symbol_id",
        ),
        (
            json!({"snapshot_id": gen_a, "symbol_id": "1"}),
            "string symbol_id",
        ),
        (
            json!({"snapshot_id": gen_a, "symbol_id": 1.5}),
            "float symbol_id",
        ),
        (
            json!({"snapshot_id": gen_a, "symbol_id": 1.0}),
            "float-integral symbol_id",
        ),
        (
            json!({"snapshot_id": gen_a, "symbol_id": true}),
            "bool symbol_id",
        ),
        (
            json!({"snapshot_id": gen_a, "symbol_id": []}),
            "array symbol_id",
        ),
        (
            json!({"snapshot_id": gen_a, "symbol_id": {}}),
            "object symbol_id",
        ),
        (
            json!({"snapshot_id": gen_a, "symbol_id": outer_id, "extra": true}),
            "unknown extra field",
        ),
        (
            json!({"snapshot_id": gen_a, "symbol_id": outer_id, "path": "a_outer.py"}),
            "unknown path field",
        ),
        (
            json!({"snapshot_id": gen_a, "symbol_id": huge_over_u64}),
            "integer beyond u64",
        ),
    ] {
        mcp_location_error(
            &mut client_a,
            &proxy_a,
            port_a,
            args,
            400,
            "bad_request",
            0,
            label,
        );
    }

    // Generation B: rename/remove/add, then explicit pinned B server.
    fs::rename(repo.join("a.c"), repo.join("renamed_a.c")).unwrap();
    write(
        &repo,
        "renamed_a.c",
        "int alpha_new(void) { return 1; }\nint alpha_keep(void) { return 2; }\n",
    );
    write(&repo, "b.c", "int beta_only(void) { return 3; }\n");
    write(
        &repo,
        "c.c",
        "int Alpha_case(void) { return 4; }\nint alpha_extra(void) { return 5; }\nint alpha_added(void) { return 6; }\n",
    );
    commit_all(&repo, "generation B");
    let _commit_b = git(&repo, &["rev-parse", "HEAD"]);
    let gen_b = build_generation(&repo, &index);
    assert_ne!(gen_a, gen_b);
    let ctrl_b = inject_symbols(&index, &gen_b, false);
    let oracle_b = Searcher::open_generation(Path::new(""), &index, &gen_b).unwrap();
    let port_b = free_port();
    let _server_b = start_server_flags(
        binary,
        &index,
        &repo,
        port_b,
        Some(&gen_b),
        &["--symbol-name-qualified"],
    );
    let proxy_b = RecordingProxy::start(port_b);
    let mut client_b = McpClient::start(binary, &proxy_b.url());
    let _init_b = client_b.init();
    let b_crlf = mcp_location_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &oracle_b,
        &gen_b,
        ctrl_b.crlf,
        "located",
        "B CRLF definition",
    );
    assert_eq!(
        b_crlf["result"]["structuredContent"]["response"]["snapshot_id"],
        gen_b
    );
    assert_eq!(b_crlf["result"]["structuredContent"]["location"]["line"], 2);
    assert_eq!(b_crlf["result"]["structuredContent"]["location"]["col"], 10);
    let b_outer_id = mcp_qualified_symbol_id(&mut client_b, &proxy_b, &gen_b, "Outer", "run");
    let b_outer = mcp_location_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &oracle_b,
        &gen_b,
        b_outer_id,
        "located",
        "B Outer.run location",
    );
    assert_eq!(
        b_outer["result"]["structuredContent"]["location"]["path"],
        "a_outer.py"
    );
    mcp_location_error(
        &mut client_a,
        &proxy_a,
        port_a,
        json!({"snapshot_id": gen_b, "symbol_id": ctrl_a.crlf}),
        409,
        "snapshot_mismatch",
        1,
        "A server with B pin",
    );
    mcp_location_error(
        &mut client_b,
        &proxy_b,
        port_b,
        json!({"snapshot_id": gen_a, "symbol_id": ctrl_b.crlf}),
        409,
        "snapshot_mismatch",
        1,
        "B server with A pin",
    );
    mcp_location_error(
        &mut client_b,
        &proxy_b,
        port_b,
        json!({"snapshot_id": gen_a, "symbol_id": 0}),
        409,
        "snapshot_mismatch",
        1,
        "B server wrong pin priority over invalid symbol_id",
    );

    // Dirty live worktree after B: neither fixed pinned generation sees it.
    write(
        &repo,
        "a_outer.py",
        "class Outer:\n    def run(self):\n        return 99\n    def dirty_only(self):\n        return 0\n",
    );
    write(&repo, "dirty.c", "int alpha_dirty(void) { return 9; }\n");
    assert_eq!(
        fs::read_to_string(index.join("CURRENT")).unwrap().trim(),
        gen_b
    );
    let a_after_dirty = mcp_location_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        outer_id,
        "located",
        "A Outer.run after dirty",
    );
    assert_eq!(
        a_after_dirty["result"]["structuredContent"]["location"],
        outer_loc["result"]["structuredContent"]["location"]
    );
    assert!(!a_after_dirty["result"]["structuredContent"]["response"]
        .to_string()
        .contains("dirty_only"));
    let b_after_dirty = mcp_location_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &oracle_b,
        &gen_b,
        b_outer_id,
        "located",
        "B Outer.run after dirty",
    );
    assert_eq!(
        b_after_dirty["result"]["structuredContent"]["location"],
        b_outer["result"]["structuredContent"]["location"]
    );
    assert_eq!(
        fs::read_to_string(index.join("CURRENT")).unwrap().trim(),
        gen_b
    );

    let (stdout_a, stderr_a) = client_a.finish();
    assert!(!stdout_a.is_empty());
    assert!(stderr_a.is_empty(), "{stderr_a}");
    let (stdout_b, stderr_b) = client_b.finish();
    assert!(!stdout_b.is_empty());
    assert!(stderr_b.is_empty(), "{stderr_b}");
    drop(proxy_a);
    drop(proxy_b);
}
