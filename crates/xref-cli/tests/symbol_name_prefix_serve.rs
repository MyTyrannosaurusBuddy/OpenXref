//! Real `xref serve` TCP tests for `GET /api/v1/symbols/name-prefix` (#103).
//!
//! Exercises a real Git repository, two fixed generations with a rename and
//! CURRENT/worktree drift, per-generation #102 library oracle parity for
//! K/K+1, same-name distinct identities, Unicode, spaces, literal `+%_*` and
//! no hits, typed 400/409 errors, HEAD/Allow, capabilities and regression of
//! the old symbols/refs/relationships routes.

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
