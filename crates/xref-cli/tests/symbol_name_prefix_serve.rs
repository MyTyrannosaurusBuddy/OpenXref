//! Real `xref serve` TCP tests for `GET /api/v1/symbols/name-prefix` (#103).
//!
//! Exercises a real Git repository, two fixed generations with a rename and
//! CURRENT/worktree drift, per-generation #102 library oracle parity for
//! K/K+1, same-name distinct identities, Unicode, spaces, literal `+%_*` and
//! no hits, typed 400/409 errors, HEAD/Allow, capabilities and regression of
//! the old symbols/refs/relationships routes.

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
    Searcher, SymbolPrefixEntry, SymbolPrefixTopKPage, DEFAULT_SYMBOL_PREFIX_LIMIT,
    MAX_SYMBOL_PREFIX_LIMIT,
};
use xref_index::store::Store;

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
        &["config", "user.email", "symbol-prefix-serve@example.test"],
    );
    git(root, &["config", "user.name", "Symbol Prefix Serve Test"]);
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
        "/api/v1/symbols/name-prefix?snapshot_id={}&prefix={}",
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

/// Inject arbitrary symbol identities (same-name bucket, K boundaries,
/// Unicode/space/literal punctuation and an orphan identity without a
/// symbol_locations row) into a real built generation. #102 owns the full
/// arbitrary-name oracle; this real serve test uses the same library query.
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
            &format!("serve_dup_key_{index:02}"),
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
            &format!("serve_seven_key_{index:02}"),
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
            &format!("serve_eight_key_{index:02}"),
            "c",
            &format!("eight_{index}"),
            "function",
            None,
        );
    }
    let extras = [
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
        ("c", "caf\u{e9}", "function", None),
        ("c", "cafe\u{0301}", "function", None),
        ("c", "cafeteria", "function", None),
        ("c", "中文名字", "function", Some("模块")),
        ("c", "中文名", "function", None),
        ("c", "中文 空格", "function", None),
        ("c", "中文%_字面", "function", None),
        ("c", "  spaces  ", "variable", None),
        ("c", "double%", "function", None),
        ("c", "double%25", "function", None),
    ];
    for (index, (lang, name, kind, container)) in extras.into_iter().enumerate() {
        add_symbol(
            &mut store,
            "l1",
            &format!("serve_extra_key_{index:02}"),
            lang,
            name,
            kind,
            container,
        );
    }
    store.upsert_external_symbol("scip", "ext_orphan").unwrap();
}

fn entries_json(entries: &[SymbolPrefixEntry]) -> Vec<Value> {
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

fn expected_body(searcher: &Searcher, prefix: &str, limit: usize) -> Value {
    let snapshot = searcher.snapshot_id();
    let page: SymbolPrefixTopKPage = searcher
        .symbol_name_prefix_top_k(snapshot, prefix, Some(limit))
        .unwrap();
    assert_eq!(page.snapshot_id, snapshot);
    assert_eq!(page.prefix, prefix);
    assert_eq!(page.limit, limit);
    assert_eq!(page.work.algorithm, "sqlite_symbols_name_range_index");
    assert!(page.work.candidate_rows_accessed <= limit + 1);
    assert_eq!(page.work.entries_returned, page.entries.len());
    json!({
        "snapshot_id": snapshot,
        "prefix": prefix,
        "limit": limit,
        "entries": entries_json(&page.entries),
        "truncated": page.truncated,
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
    prefix: &str,
    limit: Option<usize>,
    label: &str,
) -> Value {
    let effective = limit.unwrap_or(DEFAULT_SYMBOL_PREFIX_LIMIT);
    let uri = prefix_uri(searcher.snapshot_id(), prefix, limit);
    let (status, body) = http_get(port, &uri).unwrap();
    assert_eq!(status, 200, "{label}: {body}");
    assert_eq!(
        body,
        expected_body(searcher, prefix, effective),
        "{label}: #102 library oracle parity"
    );
    assert_eq!(
        body.as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec!["entries", "limit", "prefix", "snapshot_id", "truncated"],
        "{label}: exact response fields"
    );
    assert!(body.get("work").is_none());
    assert!(body.get("total").is_none());
    assert!(body.get("next_cursor").is_none());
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
    assert!(error.get("work").is_none(), "{label}: {error}");
    error
}

#[test]
fn cli_serve_symbols_name_prefix_real_git_two_generations_oracle_and_errors() {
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
    let server_a = start_server(binary, &index, &repo, port_a, Some(&gen_a));

    // Generation A real source symbols and injected arbitrary identities all
    // match the #102 library oracle item by item.
    let a_alpha = assert_http_oracle(port_a, &oracle_a, "alpha", None, "A alpha");
    assert_eq!(
        names(&a_alpha),
        vec!["alpha_extra", "alpha_keep", "alpha_old", "alpha_remove"]
    );
    assert_eq!(a_alpha["truncated"], false);
    let a_upper = assert_http_oracle(port_a, &oracle_a, "Alpha", Some(10), "A Alpha");
    assert_eq!(names(&a_upper), vec!["Alpha_case"]);
    assert!(names(&a_alpha).iter().all(|name| name != "Alpha_case"));

    let dup_default = assert_http_oracle(port_a, &oracle_a, "dup", None, "A dup default");
    assert_eq!(dup_default["limit"], DEFAULT_SYMBOL_PREFIX_LIMIT);
    assert_eq!(dup_default["entries"].as_array().unwrap().len(), 20);
    assert_eq!(dup_default["truncated"], true);
    let dup_24 = assert_http_oracle(port_a, &oracle_a, "dup", Some(24), "A dup K=24");
    assert_eq!(dup_24["entries"].as_array().unwrap().len(), 24);
    assert_eq!(dup_24["truncated"], true);
    let dup_25 = assert_http_oracle(port_a, &oracle_a, "dup", Some(25), "A dup K=25");
    assert_eq!(dup_25["entries"].as_array().unwrap().len(), 25);
    assert_eq!(dup_25["truncated"], false);
    let dup_max = assert_http_oracle(
        port_a,
        &oracle_a,
        "dup",
        Some(MAX_SYMBOL_PREFIX_LIMIT),
        "A dup max",
    );
    assert_eq!(dup_max["entries"].as_array().unwrap().len(), 25);
    assert_eq!(dup_max["truncated"], false);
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
    assert_eq!(seven_7["entries"].as_array().unwrap().len(), 7);
    assert_eq!(seven_7["truncated"], false);
    let eight_7 = assert_http_oracle(port_a, &oracle_a, "eight_", Some(7), "A eight K+1");
    assert_eq!(eight_7["entries"].as_array().unwrap().len(), 7);
    assert_eq!(eight_7["truncated"], true);
    let eight_8 = assert_http_oracle(port_a, &oracle_a, "eight_", Some(8), "A eight exact K");
    assert_eq!(eight_8["entries"].as_array().unwrap().len(), 8);
    assert_eq!(eight_8["truncated"], false);

    // Unicode, spaces and literal punctuation (encoded once by the client).
    for prefix in [
        "%_",
        "a_b",
        "a%b",
        "star*",
        "foo+",
        "operator",
        "café",
        "cafe",
        "cafe\u{0301}",
        "中文",
        "中文名",
        "中文 空格",
        "中文%_",
        "  spaces  ",
        "double%",
        "double%25",
        "ext_orphan",
        "no_such_prefix",
    ] {
        assert_http_oracle(port_a, &oracle_a, prefix, Some(10), "A literal");
    }
    let pct = assert_http_oracle(port_a, &oracle_a, "%_", Some(10), "A literal %_");
    assert_eq!(names(&pct), vec!["%_literal", "%_next"]);
    let under = assert_http_oracle(port_a, &oracle_a, "a_b", Some(10), "A literal a_b");
    assert_eq!(names(&under), vec!["a_b"]);
    let star = assert_http_oracle(port_a, &oracle_a, "star*", Some(10), "A literal star*");
    assert_eq!(names(&star), vec!["star*name"]);
    let nfc = assert_http_oracle(port_a, &oracle_a, "café", Some(10), "A NFC café");
    assert_eq!(names(&nfc), vec!["café"]);
    let nfd = assert_http_oracle(port_a, &oracle_a, "cafe\u{0301}", Some(10), "A NFD cafe");
    assert_eq!(names(&nfd), vec!["cafe\u{0301}"]);
    let cafe = assert_http_oracle(port_a, &oracle_a, "cafe", Some(10), "A cafe prefix");
    assert!(names(&cafe).contains(&"cafe\u{0301}".to_string()));
    assert!(!names(&cafe).contains(&"café".to_string()));
    let zh_space = assert_http_oracle(port_a, &oracle_a, "中文 空格", Some(10), "A zh space");
    assert_eq!(names(&zh_space), vec!["中文 空格"]);
    let zh_pct = assert_http_oracle(port_a, &oracle_a, "中文%_", Some(10), "A zh %_");
    assert_eq!(names(&zh_pct), vec!["中文%_字面"]);
    let spaces = assert_http_oracle(
        port_a,
        &oracle_a,
        "  spaces  ",
        Some(10),
        "A literal spaces",
    );
    assert_eq!(names(&spaces), vec!["  spaces  "]);
    let trimmed = assert_http_oracle(port_a, &oracle_a, " spaces ", Some(10), "A not trimmed");
    assert_eq!(trimmed["entries"], json!([]));
    let double_pct = assert_http_oracle(port_a, &oracle_a, "double%", Some(10), "A double %");
    assert_eq!(names(&double_pct), vec!["double%", "double%25"]);
    let double_pct25 = assert_http_oracle(port_a, &oracle_a, "double%25", Some(10), "A double %25");
    assert_eq!(names(&double_pct25), vec!["double%25"]);
    let missing = assert_http_oracle(port_a, &oracle_a, "no_such_prefix", None, "A no hit");
    assert_eq!(missing["entries"], json!([]));
    assert_eq!(missing["truncated"], false);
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
        &format!("/api/v1/symbols/name-prefix?snapshot_id={gen_a}&prefix=foo+bar"),
    )
    .unwrap();
    assert_eq!(status, 200, "{raw_plus}");
    assert_eq!(raw_plus["prefix"], "foo bar");
    assert_eq!(raw_plus["entries"], json!([]));
    let (status, encoded_plus) = http_get(
        port_a,
        &format!("/api/v1/symbols/name-prefix?snapshot_id={gen_a}&prefix=foo%2Bbar"),
    )
    .unwrap();
    assert_eq!(status, 200, "{encoded_plus}");
    assert_eq!(encoded_plus["prefix"], "foo+bar");
    assert_eq!(names(&encoded_plus), vec!["foo+bar", "foo+bar2"]);
    let (status, encoded_key) = http_get(
        port_a,
        &format!("/api/v1/symbols/name-prefix?snapshot_id={gen_a}&%70refix=%25_"),
    )
    .unwrap();
    assert_eq!(status, 200, "{encoded_key}");
    assert_eq!(encoded_key["prefix"], "%_");
    assert_eq!(names(&encoded_key), vec!["%_literal", "%_next"]);
    let (status, double_encoded) = http_get(
        port_a,
        &format!("/api/v1/symbols/name-prefix?snapshot_id={gen_a}&prefix=double%2525"),
    )
    .unwrap();
    assert_eq!(status, 200, "{double_encoded}");
    assert_eq!(double_encoded["prefix"], "double%25");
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
    let server_b = start_server(binary, &index, &repo, port_b, Some(&gen_b));
    let gens_after_b = generation_dirs(&index);

    // Dirty worktree after B is invisible to both pinned servers.
    write(&repo, "dirty.c", "int alpha_dirty(void) { return 9; }\n");
    write(&repo, "a.c", "int alpha_dirty_edit(void) { return 10; }\n");

    let a_after_b = assert_http_oracle(port_a, &oracle_a, "alpha", None, "A alpha after B");
    assert_eq!(
        names(&a_after_b),
        vec!["alpha_extra", "alpha_keep", "alpha_old", "alpha_remove"]
    );
    let a_old_after_b =
        assert_http_oracle(port_a, &oracle_a, "alpha_old", None, "A alpha_old after B");
    assert_eq!(names(&a_old_after_b), vec!["alpha_old"]);
    let a_dirty = assert_http_oracle(port_a, &oracle_a, "alpha_dirty", None, "A dirty absent");
    assert_eq!(a_dirty["entries"], json!([]));
    let a_dup_after_b = assert_http_oracle(port_a, &oracle_a, "dup", None, "A dup after B");
    assert_eq!(a_dup_after_b["entries"].as_array().unwrap().len(), 20);
    assert_eq!(a_dup_after_b["truncated"], true);

    let b_alpha = assert_http_oracle(port_b, &oracle_b, "alpha", None, "B alpha");
    assert_eq!(
        names(&b_alpha),
        vec!["alpha_added", "alpha_extra", "alpha_keep", "alpha_new"]
    );
    assert!(!names(&b_alpha).contains(&"alpha_old".to_string()));
    assert!(!names(&b_alpha).contains(&"alpha_remove".to_string()));
    let b_new = assert_http_oracle(port_b, &oracle_b, "alpha_new", None, "B alpha_new");
    assert_eq!(names(&b_new), vec!["alpha_new"]);
    let b_old = assert_http_oracle(port_b, &oracle_b, "alpha_old", None, "B alpha_old removed");
    assert_eq!(b_old["entries"], json!([]));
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
    assert_eq!(names(&b_literal), vec!["%_literal", "%_next"]);

    // Cross-generation pins are typed 409 snapshot_mismatch, never fallback.
    assert_typed_error(
        port_a,
        &prefix_uri(&gen_b, "alpha", None),
        409,
        "snapshot_mismatch",
        "server A with pin B",
    );
    assert_typed_error(
        port_b,
        &prefix_uri(&gen_a, "alpha", None),
        409,
        "snapshot_mismatch",
        "server B with pin A",
    );

    // Invalid inputs actual TCP: missing/empty snapshot or prefix, NUL,
    // strict limits and strict three-key query whitelist.
    let long_prefix = "x".repeat(4097);
    for uri in [
        "/api/v1/symbols/name-prefix?prefix=alpha".to_string(),
        "/api/v1/symbols/name-prefix?snapshot_id=&prefix=alpha".to_string(),
        format!("/api/v1/symbols/name-prefix?snapshot_id={gen_b}"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={gen_b}&prefix="),
        format!("/api/v1/symbols/name-prefix?snapshot_id={gen_b}&prefix=alpha%00x"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={gen_b}&prefix={long_prefix}"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={gen_b}&prefix=dup&limit=0"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={gen_b}&prefix=dup&limit=101"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={gen_b}&prefix=dup&limit=abc"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={gen_b}&prefix=dup&limit=%2B1"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={gen_b}&prefix=dup&limit=1&limit=2"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={gen_b}&prefix=bad%ZZ"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={gen_b}&prefix=%FF"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={gen_b}&prefix=dup&offset=1"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={gen_b}&prefix=dup&cursor=x"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={gen_b}&prefix=dup&name=dup"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={gen_b}&prefix=dup&%70refix=dup"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={gen_b}&prefix=dup&path=x"),
        format!("/api/v1/symbols/name-prefix?snapshot_id={gen_b}&prefix=dup&%FF=1"),
    ] {
        assert_typed_error(
            port_b,
            &uri,
            400,
            "bad_request",
            "invalid symbols name prefix query",
        );
    }
    let (status, max_len) = http_get(
        port_b,
        &format!(
            "/api/v1/symbols/name-prefix?snapshot_id={gen_b}&prefix={}&limit=10",
            "x".repeat(4096)
        ),
    )
    .unwrap();
    assert_eq!(status, 200, "{max_len}");
    assert_eq!(max_len["entries"], json!([]));
    assert_eq!(max_len["truncated"], false);

    // Old symbols route is unchanged: A still has alpha_old, B does not, and
    // B has alpha_new; refs/relationships routes still respond for B.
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

    // Advance CURRENT again to generation C; both fixed servers ignore it and
    // reject pin C without opening/switching per request.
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
            &prefix_uri(&gen_c, "alpha", None),
            409,
            "snapshot_mismatch",
            "pin C on fixed server",
        );
    }
    let b_c_absent = assert_http_oracle(port_b, &oracle_b, "alpha_c", None, "B c absent");
    assert_eq!(b_c_absent["entries"], json!([]));

    // No HTTP request rewrote CURRENT or created/switched generations: the
    // generation directories are exactly A, B (fixture builds), and C.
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
fn cli_serve_symbols_name_prefix_head_405_and_capabilities() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, "seed.c", "int seed_symbol(void) { return 0; }\n");
    commit_all(&repo, "generation A");
    let gen_a = build_generation(&repo, &index);
    inject_symbols(&index, &gen_a);
    let oracle = Searcher::open_generation(Path::new(""), &index, &gen_a).unwrap();
    let binary = env!("CARGO_BIN_EXE_xref");
    let port = free_port();
    let _server = start_server(binary, &index, &repo, port, Some(&gen_a));

    let uri = prefix_uri(&gen_a, "dup", Some(1));
    let (status, headers, body) = http_request(port, "HEAD", &uri).unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let (status, headers, body) = http_request(
        port,
        "HEAD",
        "/api/v1/symbols/name-prefix?snapshot_id=x&prefix=%ZZ&limit=999",
    )
    .unwrap();
    assert_eq!(status, 405);
    assert_eq!(header_value(&headers, "allow"), Some("GET"));
    assert!(body.is_empty());
    let after_head = assert_http_oracle(port, &oracle, "dup", Some(1), "GET after HEAD");
    assert_eq!(after_head["entries"].as_array().unwrap().len(), 1);

    let (status, caps) = http_get(port, "/api/v1/capabilities").unwrap();
    assert_eq!(status, 200, "{caps}");
    let endpoints = caps["endpoints"].as_array().unwrap();
    assert!(endpoints
        .iter()
        .any(|endpoint| endpoint == "/api/v1/symbols/name-prefix"));
    assert!(endpoints
        .iter()
        .any(|endpoint| endpoint == "/api/v1/symbols"));
    assert_eq!(caps["features"]["symbol_name_prefix_top_k"], true);
    assert_eq!(caps["features"]["symbol_search"], true);
    assert_eq!(
        caps["limits"]["symbol_name_prefix_limit_default"],
        DEFAULT_SYMBOL_PREFIX_LIMIT
    );
    assert_eq!(
        caps["limits"]["symbol_name_prefix_limit_max"],
        MAX_SYMBOL_PREFIX_LIMIT
    );
    assert_eq!(caps["limits"]["symbols_limit_max"], 500);
}

// ---------------------------------------------------------------------------
// #157 MCP stdio openxref_symbols_prefix acceptance helpers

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
                "clientInfo": {"name": "mcp-symbols-prefix-test", "version": "1.0"}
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

#[allow(clippy::too_many_arguments)]
fn mcp_prefix_success(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: u16,
    oracle: &Searcher,
    pin: &str,
    prefix: &str,
    limit: Option<usize>,
    raw_fragment: Option<&str>,
    label: &str,
) -> Value {
    let mut args = json!({"snapshot_id": pin, "prefix": prefix});
    if let Some(limit) = limit {
        args["limit"] = json!(limit);
    }
    let result = client.call_tool("openxref_symbols_prefix", args);
    let requests = proxy.take_requests();
    assert_eq!(requests.len(), 1, "{label}: {requests:?}");
    if let Some(fragment) = raw_fragment {
        assert!(
            requests[0].contains(fragment),
            "{label}: raw request missing {fragment}: {}",
            requests[0]
        );
    }
    let (method, path, pairs) = parse_captured_get(&requests[0]);
    assert_eq!(method, "GET", "{label}");
    assert_eq!(path, "/api/v1/symbols/name-prefix", "{label}");
    assert_eq!(query_value(&pairs, "snapshot_id"), Some(pin), "{label}");
    assert_eq!(query_value(&pairs, "prefix"), Some(prefix), "{label}");
    let limit_text = limit.map(|value| value.to_string());
    assert_eq!(
        query_value(&pairs, "limit"),
        limit_text.as_deref(),
        "{label}"
    );
    let effective = limit.unwrap_or(DEFAULT_SYMBOL_PREFIX_LIMIT);
    let (status, direct) = http_get(port, &prefix_uri(pin, prefix, limit)).unwrap();
    assert_eq!(status, 200, "{label}: {direct}");
    assert_eq!(
        direct,
        expected_body(oracle, prefix, effective),
        "{label}: direct HTTP vs #102 library oracle"
    );
    let outer = &result["result"];
    assert_eq!(outer["isError"], false, "{label}: {outer}");
    assert_mcp_text_matches_structured(outer);
    let structured = &outer["structuredContent"];
    assert_eq!(structured["snapshot_id"], pin, "{label}");
    assert_eq!(
        structured["requested"],
        json!({"prefix": prefix, "limit": limit.map(|value| json!(value)).unwrap_or(Value::Null)}),
        "{label}"
    );
    assert_eq!(
        structured["provenance"],
        json!({"endpoint": "/api/v1/symbols/name-prefix", "snapshot_id": pin}),
        "{label}"
    );
    assert_eq!(structured["response"], direct, "{label}");
    for forbidden in [
        "work",
        "total",
        "cursor",
        "next_cursor",
        "location",
        "entries_extra",
    ] {
        assert!(structured.get(forbidden).is_none(), "{label}: {forbidden}");
        assert!(
            structured["response"].get(forbidden).is_none(),
            "{label}: {forbidden}"
        );
    }
    assert_eq!(
        structured["response"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec!["entries", "limit", "prefix", "snapshot_id", "truncated"],
        "{label}: exact response fields"
    );
    for entry in structured["response"]["entries"].as_array().unwrap() {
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
        assert!(entry.get("location").is_none(), "{label}");
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn mcp_prefix_error(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: u16,
    args: Value,
    expected_status: u16,
    expected_code: &str,
    requests_allowed: usize,
    expected_fragment: Option<&str>,
    label: &str,
) -> Value {
    let result = client.call_tool("openxref_symbols_prefix", args);
    let requests = proxy.take_requests();
    assert_eq!(requests.len(), requests_allowed, "{label}: {requests:?}");
    if let Some(fragment) = expected_fragment {
        assert!(
            requests[0].contains(fragment),
            "{label}: raw request missing {fragment}: {}",
            requests[0]
        );
    }
    let outer = &result["result"];
    assert_eq!(outer["isError"], true, "{label}: {outer}");
    assert_mcp_text_matches_structured(outer);
    assert!(
        outer["structuredContent"].get("entries").is_none(),
        "{label}"
    );
    assert!(
        outer["structuredContent"].get("response").is_none(),
        "{label}"
    );
    if requests_allowed == 1 {
        let (method, path, _) = parse_captured_get(&requests[0]);
        assert_eq!(method, "GET", "{label}");
        assert_eq!(path, "/api/v1/symbols/name-prefix", "{label}");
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
fn mcp_stdio_symbols_prefix_real_git_ab_proxy_states_errors_and_orphans() {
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
    let _server_a = start_server(binary, &index, &repo, port_a, Some(&gen_a));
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
        "GET /api/v1/symbols/name-prefix",
        "truncated is not a complete claim",
        "container null preserved",
        "no total/cursor/work/location fields",
    ] {
        assert!(instructions.contains(needle), "{needle}: {instructions}");
    }
    let listed = client_a.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 29);
    let tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_symbols_prefix")
        .expect("openxref_symbols_prefix tool");
    assert_eq!(
        tool["inputSchema"]["required"],
        json!(["snapshot_id", "prefix"])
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
        tool["inputSchema"]["properties"]["prefix"]["type"],
        "string"
    );
    assert_eq!(tool["inputSchema"]["properties"]["prefix"]["minLength"], 1);
    assert_eq!(
        tool["inputSchema"]["properties"]["prefix"]["maxLength"],
        4096
    );
    assert_eq!(
        tool["inputSchema"]["properties"]["limit"]["type"],
        "integer"
    );
    assert_eq!(tool["inputSchema"]["properties"]["limit"]["minimum"], 1);
    assert_eq!(tool["inputSchema"]["properties"]["limit"]["maximum"], 100);
    assert_eq!(tool["inputSchema"]["properties"]["limit"]["default"], 20);
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    assert_eq!(tool["annotations"]["destructiveHint"], false);
    assert_eq!(tool["annotations"]["idempotentHint"], true);
    assert_eq!(tool["annotations"]["openWorldHint"], false);
    let description = tool["description"].as_str().unwrap();
    for needle in [
        "GET /api/v1/symbols/name-prefix",
        "No capability preflight GET, implicit location/file fetch",
        "wildcard interpretation",
        "truncated proves a K+1 lookahead and is not a complete claim",
        "symbol_id/name/scheme/kind/lang/container (container null preserved)",
        "no total/cursor/work/location fields",
        "text JSON equals structuredContent",
    ] {
        assert!(description.contains(needle), "{needle}: {description}");
    }

    // Real Git A symbols + injected same-name/different-identity, literal
    // punctuation/Unicode and orphan identities through MCP stdio + proxy.
    let alpha = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        "alpha",
        None,
        None,
        "A alpha",
    );
    let alpha_body = &alpha["result"]["structuredContent"]["response"];
    assert_eq!(
        names(alpha_body),
        vec!["alpha_extra", "alpha_keep", "alpha_old", "alpha_remove"]
    );
    assert_eq!(alpha_body["truncated"], false);
    assert_eq!(alpha_body["limit"], DEFAULT_SYMBOL_PREFIX_LIMIT);
    let upper = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        "Alpha",
        Some(10),
        None,
        "A Alpha",
    );
    assert_eq!(
        names(&upper["result"]["structuredContent"]["response"]),
        vec!["Alpha_case"]
    );

    let dup_default = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        "dup",
        None,
        None,
        "A dup default",
    );
    let dup_default_body = &dup_default["result"]["structuredContent"]["response"];
    assert_eq!(dup_default_body["entries"].as_array().unwrap().len(), 20);
    assert_eq!(dup_default_body["truncated"], true);
    assert_eq!(dup_default_body["limit"], 20);
    let dup_one = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        "dup",
        Some(1),
        None,
        "A dup K=1",
    );
    let dup_one_body = &dup_one["result"]["structuredContent"]["response"];
    assert_eq!(dup_one_body["entries"].as_array().unwrap().len(), 1);
    assert_eq!(dup_one_body["truncated"], true);
    let dup_25 = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        "dup",
        Some(25),
        None,
        "A dup K=25",
    );
    let dup_25_body = &dup_25["result"]["structuredContent"]["response"];
    assert_eq!(dup_25_body["entries"].as_array().unwrap().len(), 25);
    assert_eq!(dup_25_body["truncated"], false);
    let dup_ids: BTreeSet<i64> = dup_25_body["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["symbol_id"].as_i64().unwrap())
        .collect();
    assert_eq!(dup_ids.len(), 25, "same-name identities stay distinct");
    assert_eq!(dup_25_body["entries"][0]["scheme"], "scip");
    assert_eq!(dup_25_body["entries"][0]["kind"], "external");
    assert_eq!(dup_25_body["entries"][0]["container"], "ns");
    assert_eq!(dup_25_body["entries"][1]["lang"], "cpp");
    assert_eq!(dup_25_body["entries"][1]["kind"], "method");
    assert_eq!(dup_25_body["entries"][1]["container"], "ClassDup");
    assert!(dup_25_body["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["container"].is_null()));
    let dup_max = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        "dup",
        Some(100),
        None,
        "A dup K=100",
    );
    assert_eq!(
        dup_max["result"]["structuredContent"]["response"]["entries"]
            .as_array()
            .unwrap()
            .len(),
        25
    );
    assert_eq!(
        dup_max["result"]["structuredContent"]["response"]["truncated"],
        false
    );

    let seven = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        "seven_",
        Some(7),
        None,
        "A seven exact K",
    );
    assert_eq!(
        seven["result"]["structuredContent"]["response"]["entries"]
            .as_array()
            .unwrap()
            .len(),
        7
    );
    assert_eq!(
        seven["result"]["structuredContent"]["response"]["truncated"],
        false
    );
    let eight_7 = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        "eight_",
        Some(7),
        None,
        "A eight K+1",
    );
    assert_eq!(
        eight_7["result"]["structuredContent"]["response"]["entries"]
            .as_array()
            .unwrap()
            .len(),
        7
    );
    assert_eq!(
        eight_7["result"]["structuredContent"]["response"]["truncated"],
        true
    );
    let eight_8 = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        "eight_",
        Some(8),
        None,
        "A eight exact K",
    );
    assert_eq!(
        eight_8["result"]["structuredContent"]["response"]["entries"]
            .as_array()
            .unwrap()
            .len(),
        8
    );
    assert_eq!(
        eight_8["result"]["structuredContent"]["response"]["truncated"],
        false
    );

    // Literal percent/plus/space/NFC/NFD/case and wildcard-looking characters
    // encoded exactly once; no trim/case-fold/Unicode normalization/wildcards.
    let pct = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        "%_",
        Some(10),
        Some("prefix=%25_"),
        "literal %_",
    );
    assert_eq!(
        names(&pct["result"]["structuredContent"]["response"]),
        vec!["%_literal", "%_next"]
    );
    let plus = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        "foo+bar",
        Some(10),
        Some("prefix=foo%2Bbar"),
        "literal +",
    );
    assert_eq!(
        names(&plus["result"]["structuredContent"]["response"]),
        vec!["foo+bar", "foo+bar2"]
    );
    let star = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        "star*",
        Some(10),
        None,
        "literal star*",
    );
    assert_eq!(
        names(&star["result"]["structuredContent"]["response"]),
        vec!["star*name"]
    );
    let nfc = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        "caf\u{e9}",
        Some(10),
        Some("prefix=caf%C3%A9"),
        "NFC literal",
    );
    assert_eq!(
        names(&nfc["result"]["structuredContent"]["response"]),
        vec!["caf\u{e9}"]
    );
    let nfd = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        "cafe\u{0301}",
        Some(10),
        Some("prefix=cafe%CC%81"),
        "NFD literal",
    );
    assert_eq!(
        names(&nfd["result"]["structuredContent"]["response"]),
        vec!["cafe\u{0301}"]
    );
    let zh = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        "中文 空格",
        Some(10),
        None,
        "CJK space literal",
    );
    assert_eq!(
        names(&zh["result"]["structuredContent"]["response"]),
        vec!["中文 空格"]
    );
    let spaces = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        "  spaces  ",
        Some(10),
        Some("prefix=%20%20spaces%20%20"),
        "not trimmed",
    );
    assert_eq!(
        names(&spaces["result"]["structuredContent"]["response"]),
        vec!["  spaces  "]
    );
    let trimmed_miss = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        " spaces ",
        Some(10),
        None,
        "trimmed miss",
    );
    assert_eq!(
        trimmed_miss["result"]["structuredContent"]["response"]["entries"],
        json!([])
    );
    let double_pct = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        "double%25",
        Some(10),
        Some("prefix=double%2525"),
        "single decode %25",
    );
    assert_eq!(
        names(&double_pct["result"]["structuredContent"]["response"]),
        vec!["double%25"]
    );
    let missing = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        "no_such_prefix",
        None,
        None,
        "no hit",
    );
    assert_eq!(
        missing["result"]["structuredContent"]["response"]["entries"],
        json!([])
    );
    assert_eq!(
        missing["result"]["structuredContent"]["response"]["truncated"],
        false
    );
    let long_4096 = "x".repeat(4096);
    let max_prefix = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        &long_4096,
        Some(10),
        None,
        "4096 byte prefix",
    );
    assert_eq!(
        max_prefix["result"]["structuredContent"]["response"]["entries"],
        json!([])
    );
    assert_eq!(
        max_prefix["result"]["structuredContent"]["response"]["truncated"],
        false
    );

    // Orphan identity without readable location: returned as identity only;
    // no location fields fabricated and no implicit location/file request.
    let orphan = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        "ext_orphan",
        None,
        None,
        "orphan identity",
    );
    let orphan_body = &orphan["result"]["structuredContent"]["response"];
    assert_eq!(names(orphan_body), vec!["ext_orphan"]);
    assert_eq!(orphan_body["entries"][0]["scheme"], "scip");
    assert_eq!(orphan_body["entries"][0]["kind"], "external");
    assert_eq!(orphan_body["entries"][0]["lang"], "");
    assert_eq!(orphan_body["entries"][0]["container"], Value::Null);
    assert!(orphan_body["entries"][0].get("location").is_none());
    assert!(orphan["result"]["structuredContent"]
        .get("location")
        .is_none());
    assert!(orphan_body.get("location").is_none());

    // Local structural errors: typed 400 bad_request, zero backend requests.
    let huge_over_u64: Value = serde_json::from_str("18446744073709551616").unwrap();
    for (args, label) in [
        (json!({"prefix": "dup"}), "missing snapshot_id"),
        (
            json!({"snapshot_id": "", "prefix": "dup"}),
            "empty snapshot_id",
        ),
        (
            json!({"snapshot_id": " ", "prefix": "dup"}),
            "blank snapshot_id",
        ),
        (
            json!({"snapshot_id": null, "prefix": "dup"}),
            "null snapshot_id",
        ),
        (
            json!({"snapshot_id": 7, "prefix": "dup"}),
            "non-string snapshot_id",
        ),
        (json!({"snapshot_id": gen_a}), "missing prefix"),
        (json!({"snapshot_id": gen_a, "prefix": null}), "null prefix"),
        (json!({"snapshot_id": gen_a, "prefix": 7}), "number prefix"),
        (json!({"snapshot_id": gen_a, "prefix": true}), "bool prefix"),
        (json!({"snapshot_id": gen_a, "prefix": []}), "array prefix"),
        (json!({"snapshot_id": gen_a, "prefix": {}}), "object prefix"),
        (
            json!({"snapshot_id": gen_a, "prefix": "dup", "limit": null}),
            "null limit",
        ),
        (
            json!({"snapshot_id": gen_a, "prefix": "dup", "limit": 1.5}),
            "float limit",
        ),
        (
            json!({"snapshot_id": gen_a, "prefix": "dup", "limit": 1.0}),
            "integral float limit",
        ),
        (
            json!({"snapshot_id": gen_a, "prefix": "dup", "limit": "10"}),
            "string limit",
        ),
        (
            json!({"snapshot_id": gen_a, "prefix": "dup", "limit": true}),
            "bool limit",
        ),
        (
            json!({"snapshot_id": gen_a, "prefix": "dup", "limit": []}),
            "array limit",
        ),
        (
            json!({"snapshot_id": gen_a, "prefix": "dup", "limit": {}}),
            "object limit",
        ),
        (
            json!({"snapshot_id": gen_a, "prefix": "dup", "limit": huge_over_u64}),
            "limit beyond u64",
        ),
        (
            json!({"snapshot_id": gen_a, "prefix": "dup", "extra": true}),
            "unknown extra field",
        ),
        (
            json!({"snapshot_id": gen_a, "prefix": "dup", "path": "a.c"}),
            "unknown path field",
        ),
    ] {
        mcp_prefix_error(
            &mut client_a,
            &proxy_a,
            port_a,
            args,
            400,
            "bad_request",
            0,
            None,
            label,
        );
    }

    // Exact 64-bit integer limits (0, negative, out-of-range) are forwarded
    // once unchanged and match backend typed 400.
    for raw in [
        "0",
        "-1",
        "101",
        "-9223372036854775808",
        "9223372036854775808",
        "18446744073709551615",
    ] {
        let limit: Value = serde_json::from_str(raw).unwrap();
        let result = mcp_prefix_error(
            &mut client_a,
            &proxy_a,
            port_a,
            json!({"snapshot_id": gen_a, "prefix": "dup", "limit": limit}),
            400,
            "bad_request",
            1,
            Some(&format!("limit={raw}")),
            &format!("forwarded limit {raw}"),
        );
        assert_eq!(result["result"]["structuredContent"]["retryable"], false);
    }

    // Literal invalid prefixes (empty/NUL/4097 bytes) forwarded once to backend
    // typed 400 (pin priority preserved).
    for (prefix, fragment) in [
        ("", Some("prefix=&")),
        ("a\0b", Some("prefix=a%00b")),
        (&"x".repeat(4097)[..], None),
    ] {
        let args = json!({"snapshot_id": gen_a, "prefix": prefix});
        let fragment = fragment.map(|value| {
            if value == "prefix=&" {
                // No trailing limit param, so the empty prefix is at query end.
                "prefix="
            } else {
                value
            }
        });
        mcp_prefix_error(
            &mut client_a,
            &proxy_a,
            port_a,
            args,
            400,
            "bad_request",
            1,
            fragment,
            "invalid literal prefix forwarded",
        );
    }

    // Wrong pin priority over empty/NUL/oversized prefix and invalid limit 0.
    let long_4097 = "x".repeat(4097);
    for args in [
        json!({"snapshot_id": "not-the-loaded-snapshot", "prefix": "dup"}),
        json!({"snapshot_id": "not-the-loaded-snapshot", "prefix": "", "limit": 0}),
        json!({"snapshot_id": "not-the-loaded-snapshot", "prefix": long_4097}),
    ] {
        let result = mcp_prefix_error(
            &mut client_a,
            &proxy_a,
            port_a,
            args,
            409,
            "snapshot_mismatch",
            1,
            None,
            "wrong pin priority",
        );
        assert!(result["result"]["_meta"]["hint"]
            .as_str()
            .unwrap()
            .contains("re-pin"));
    }

    // Generation B rename/add/remove; two fixed pinned servers + dirty tree.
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
    let _server_b = start_server(binary, &index, &repo, port_b, Some(&gen_b));
    let proxy_b = RecordingProxy::start(port_b);
    let mut client_b = McpClient::start(binary, &proxy_b.url());
    let _init_b = client_b.init();
    let gens_after_b = generation_dirs(&index);
    let current_before = fs::read(index.join("CURRENT")).unwrap();

    // Dirty live worktree after B is invisible to both fixed pinned servers.
    write(&repo, "dirty.c", "int alpha_dirty(void) { return 9; }\n");
    write(&repo, "a.c", "int alpha_dirty_edit(void) { return 10; }\n");

    let a_after_b = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        "alpha",
        None,
        None,
        "A alpha after B",
    );
    assert_eq!(
        names(&a_after_b["result"]["structuredContent"]["response"]),
        vec!["alpha_extra", "alpha_keep", "alpha_old", "alpha_remove"]
    );
    let a_dirty = mcp_prefix_success(
        &mut client_a,
        &proxy_a,
        port_a,
        &oracle_a,
        &gen_a,
        "alpha_dirty",
        None,
        None,
        "A dirty absent",
    );
    assert_eq!(
        a_dirty["result"]["structuredContent"]["response"]["entries"],
        json!([])
    );
    let b_alpha = mcp_prefix_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &oracle_b,
        &gen_b,
        "alpha",
        None,
        None,
        "B alpha",
    );
    assert_eq!(
        names(&b_alpha["result"]["structuredContent"]["response"]),
        vec!["alpha_added", "alpha_extra", "alpha_keep", "alpha_new"]
    );
    let b_old = mcp_prefix_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &oracle_b,
        &gen_b,
        "alpha_old",
        None,
        None,
        "B alpha_old removed",
    );
    assert_eq!(
        b_old["result"]["structuredContent"]["response"]["entries"],
        json!([])
    );
    let b_dirty = mcp_prefix_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &oracle_b,
        &gen_b,
        "alpha_dirty",
        None,
        None,
        "B dirty absent",
    );
    assert_eq!(
        b_dirty["result"]["structuredContent"]["response"]["entries"],
        json!([])
    );
    let b_orphan = mcp_prefix_success(
        &mut client_b,
        &proxy_b,
        port_b,
        &oracle_b,
        &gen_b,
        "ext_orphan",
        None,
        None,
        "B orphan",
    );
    assert_eq!(
        names(&b_orphan["result"]["structuredContent"]["response"]),
        vec!["ext_orphan"]
    );

    // Cross-generation / wrong pin priority on B and on A with B pin.
    mcp_prefix_error(
        &mut client_a,
        &proxy_a,
        port_a,
        json!({"snapshot_id": gen_b, "prefix": "alpha"}),
        409,
        "snapshot_mismatch",
        1,
        None,
        "A server with B pin",
    );
    mcp_prefix_error(
        &mut client_a,
        &proxy_a,
        port_a,
        json!({"snapshot_id": gen_b, "prefix": "", "limit": 0}),
        409,
        "snapshot_mismatch",
        1,
        None,
        "A server B pin priority over bad prefix/limit",
    );
    mcp_prefix_error(
        &mut client_b,
        &proxy_b,
        port_b,
        json!({"snapshot_id": gen_a, "prefix": "alpha"}),
        409,
        "snapshot_mismatch",
        1,
        None,
        "B server with A pin",
    );

    let (stdout_a, stderr_a) = client_a.finish();
    assert!(!stdout_a.is_empty());
    assert!(stderr_a.is_empty(), "{stderr_a}");
    let (stdout_b, stderr_b) = client_b.finish();
    assert!(!stdout_b.is_empty());
    assert!(stderr_b.is_empty(), "{stderr_b}");
    drop(proxy_a);
    drop(proxy_b);
    assert_eq!(generation_dirs(&index), gens_after_b);
    assert_eq!(fs::read(index.join("CURRENT")).unwrap(), current_before);
}
