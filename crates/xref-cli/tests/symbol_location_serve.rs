//! Real `xref serve` TCP tests for `GET /api/v1/symbols/location` (#105).
//!
//! Exercises a real Git repository, two fixed generations with rename/remove/
//! add and CURRENT/worktree drift, #103 candidate IDs fed into the #105
//! location endpoint with exact #104 library oracle parity, located vs known
//! no-readable vs unknown separation, strict query errors, hard-limit mapping,
//! HEAD/Allow, capabilities and old-route regression.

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
    Searcher, SymbolLocationQueryError, SymbolLocationResolution, MAX_SYMBOL_LOCATION_ROWS,
};
use xref_index::store::Store;

const CRLF_UTF8_CONTENT: &str =
    "// é\r\n/* é */ int alpha(void) { return 1; }\r\nint beta(void) { return 2; }\r\n";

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
