//! Real TCP `xref serve` + real Git A/B + two-origin SCIP fixture tests for
//! the optional literal `exact_path` on the bounded context `refs` item
//! (#150). Synthetic public fixture only; compares mixed context batches with
//! same-pin single GET `/api/v1/refs` responses field-for-field and covers
//! pages, partial/empty, literal paths, cursor binding, item-local errors,
//! shared budgets and legacy missing-postings typed 409 isolation.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};
use xref_index::search::Searcher;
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

fn init_git(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(
        root,
        &["config", "user.email", "context-exact@example.test"],
    );
    git(root, &["config", "user.name", "Context Exact Path Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn flip_cafe_normalization(path: &str) -> String {
    if path.contains("caf\u{00e9}") {
        path.replace("caf\u{00e9}", "cafe\u{0301}")
    } else {
        path.replace("cafe\u{0301}", "caf\u{00e9}")
    }
}

fn query_encode(raw: &str) -> String {
    raw.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.~/".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

fn byte_line_col(content: &str, offset: usize) -> (u32, u32) {
    let before = &content[..offset];
    let line = before.matches('\n').count() as u32;
    let col = before.rsplit('\n').next().unwrap_or("").len() as u32;
    (line, col)
}

type ScipOccRef = (u32, u32, u32, u32, &'static str, u32);

fn name_occurrences(
    content: &str,
    needle: &str,
    symbol: &'static str,
    definition_first: bool,
) -> Vec<ScipOccRef> {
    content
        .match_indices(needle)
        .enumerate()
        .map(|(index, (offset, _))| {
            let (line, col) = byte_line_col(content, offset);
            let roles = if definition_first && index == 0 { 1 } else { 0 };
            (line, col, line, col + needle.len() as u32, symbol, roles)
        })
        .collect()
}

fn foo_occurrences(content: &str, symbol: &'static str, definition_first: bool) -> Vec<ScipOccRef> {
    name_occurrences(content, "foo", symbol, definition_first)
}

fn call_foo_occurrences(
    content: &str,
    symbol: &'static str,
    definition_first: bool,
) -> Vec<ScipOccRef> {
    content
        .match_indices("foo()")
        .enumerate()
        .map(|(index, (offset, _))| {
            let (line, col) = byte_line_col(content, offset);
            let roles = if definition_first && index == 0 { 1 } else { 0 };
            (line, col, line, col + 3, symbol, roles)
        })
        .collect()
}

fn make_scip(
    root: &Path,
    scip_dir: &Path,
    idx: &Path,
    origin: &str,
    docs: &[(&str, Vec<ScipOccRef>)],
) {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{Document, Index, Metadata, Occurrence, PositionEncoding};
    let documents = docs
        .iter()
        .map(|(relative, occurrences)| Document {
            relative_path: (*relative).into(),
            position_encoding: EnumOrUnknown::new(
                PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
            ),
            occurrences: occurrences
                .iter()
                .map(
                    |(start_line, start, end_line, end, symbol, roles)| Occurrence {
                        range: vec![
                            *start_line as i32,
                            *start as i32,
                            *end_line as i32,
                            *end as i32,
                        ],
                        symbol: (*symbol).into(),
                        symbol_roles: *roles as i32,
                        ..Default::default()
                    },
                )
                .collect(),
            ..Default::default()
        })
        .collect();
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.display()),
            ..Default::default()
        })
        .into(),
        documents,
        ..Default::default()
    };
    fs::create_dir_all(scip_dir).unwrap();
    let scip_path = scip_dir.join(format!("context-exact-{origin}.scip"));
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();
    import_scip(&ScipImportOptions {
        index_dir: idx.to_path_buf(),
        scip_path,
        origin: origin.into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();
}

fn db_path(idx: &Path) -> std::path::PathBuf {
    let current = fs::read_to_string(idx.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    idx.join("generations").join(current).join("index.sqlite")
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

struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

impl HttpResponse {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

fn http_request_raw(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> io::Result<HttpResponse> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let request = if let Some(bytes) = body {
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
    if let Some(bytes) = body {
        stream.write_all(bytes)?;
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
    Ok(HttpResponse { status, body })
}

fn http_get(port: u16, path: &str) -> (u16, Value) {
    let res = http_request_raw(port, "GET", path, None).unwrap();
    (res.status, res.json())
}

fn http_post_raw(port: u16, path: &str, body: &Value) -> (u16, Value, usize) {
    let bytes = serde_json::to_vec(body).unwrap();
    let res = http_request_raw(port, "POST", path, Some(&bytes)).unwrap();
    let len = res.body.len();
    (res.status, res.json(), len)
}

fn http_post(port: u16, path: &str, body: &Value) -> (u16, Value) {
    let (status, value, _) = http_post_raw(port, path, body);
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
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(Some(status)) = server.0.as_mut().unwrap().try_wait() {
            panic!("xref serve exited early: {status}");
        }
        if let Ok(res) = http_request_raw(port, "GET", "/api/v1/health", None) {
            if res.status == 200 {
                return server;
            }
        }
        assert!(
            Instant::now() < deadline,
            "xref serve did not become healthy on port {port}"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn snapshot_of(port: u16) -> String {
    let (status, stats) = http_get(port, "/api/v1/stats");
    assert_eq!(status, 200, "{stats}");
    stats["snapshot_id"].as_str().unwrap().to_string()
}

fn exact_uri(
    snapshot: &str,
    symbol_id: i64,
    path: &str,
    origin: Option<&str>,
    limit: Option<usize>,
    cursor: Option<&str>,
) -> String {
    let mut uri = format!(
        "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path={}",
        query_encode(snapshot),
        symbol_id,
        query_encode(path)
    );
    if let Some(limit) = limit {
        uri.push_str(&format!("&limit={limit}"));
    }
    if let Some(origin) = origin {
        uri.push_str(&format!("&origin={}", query_encode(origin)));
    }
    if let Some(cursor) = cursor {
        uri.push_str(&format!("&cursor={}", query_encode(cursor)));
    }
    uri
}

fn find_symbol_via_sql(store: &Store, sql: &str) -> i64 {
    store.conn().query_row(sql, [], |r| r.get(0)).unwrap()
}

fn decode_cursor(raw: &str) -> Value {
    let hex = raw.strip_prefix("refs1:").expect("refs1 prefix");
    assert!(hex.len().is_multiple_of(2), "cursor hex");
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    serde_json::from_slice(&bytes).unwrap()
}

type ExactCaseSpec = (String, i64, String, Option<String>, Option<usize>);

fn assert_exact_cases_parity(port: u16, snapshot: &str, cases: &[ExactCaseSpec]) -> Vec<Value> {
    let mut all = vec![Value::Null; cases.len()];
    for (chunk_index, chunk) in cases.chunks(16).enumerate() {
        let items: Vec<Value> = chunk
            .iter()
            .map(|(_, symbol_id, path, origin, limit)| {
                let mut item = json!({
                    "kind": "refs",
                    "symbol_id": symbol_id,
                    "exact_path": path,
                });
                if let Some(limit) = limit {
                    item["limit"] = json!(limit);
                }
                if let Some(origin) = origin {
                    item["origin"] = json!(origin);
                }
                item
            })
            .collect();
        let (status, batch, len) = http_post_raw(
            port,
            "/api/v1/context",
            &json!({"snapshot_id": snapshot, "items": items}),
        );
        assert_eq!(status, 200, "{batch}");
        assert_eq!(batch["complete"], true, "{batch}");
        assert_eq!(batch["limit_status"]["hit"], false, "{batch}");
        assert_eq!(batch["response_bytes"].as_u64().unwrap() as usize, len);
        let out = batch["items"].as_array().unwrap();
        assert_eq!(out.len(), chunk.len());
        for (offset, (label, symbol_id, path, origin, limit)) in chunk.iter().enumerate() {
            let item = &out[offset];
            assert_eq!(item["index"], offset as u64);
            assert_eq!(item["kind"], "refs");
            assert_eq!(item["ok"], true, "{label}: {item}");
            let uri = exact_uri(snapshot, *symbol_id, path, origin.as_deref(), *limit, None);
            let (status, direct) = http_get(port, &uri);
            assert_eq!(status, 200, "{label}: {direct}");
            assert_eq!(item["data"], direct, "{label}");
            assert_eq!(item["data"]["exact_path"], path.as_str());
            assert_eq!(item["data"]["limit"], limit.unwrap_or(100));
            assert_eq!(
                item["data"]["origin"],
                origin.as_deref().map(Value::from).unwrap_or(Value::Null)
            );
            assert!(item["data"].get("next_offset").is_none());
            assert!(item["data"]["terminal"].is_boolean());
            assert_eq!(item["data"]["complete"], item["data"]["terminal"]);
            assert!(item["data"]["evidence_budget_reached"].is_boolean());
            assert!(item["data"]["evidence_complete"].is_boolean());
            all[chunk_index * 16 + offset] = item["data"].clone();
        }
    }
    all
}

#[test]
fn context_refs_exact_path_real_tcp_git_ab_two_origins_oracle_pages_errors_cursors_budgets_and_old_postings(
) {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let idx_a = tmp.path().join("index-a");
    let idx_b = tmp.path().join("index-b");
    let scip_dir = tmp.path().join("scip");
    init_git(&corpus);

    write(&corpus, "include/foo.h", "int foo(void);\n");
    write(
        &corpus,
        "src/foo_def.c",
        "#include \"../include/foo.h\"\nint foo(void) { return 0; }\n",
    );
    let call_a = "#include \"../include/foo.h\"\nint bar(void) { return foo(); }\nint baz(void) { return foo(); }\n";
    let call_one = "#include \"../include/foo.h\"\nint extra(void) { return foo(); }\n";
    let nested_one = "#include \"../../include/foo.h\"\nint nested(void) { return foo(); }\n";
    write(&corpus, "src/a.c", call_a);
    write(
        &corpus,
        "src/pair.c",
        "#include \"../include/foo.h\"\nint pair_one(void) { return foo(); }\nint pair_two(void) { return foo(); }\n",
    );
    write(&corpus, "src/pair.c.extra.c", call_one);
    write(&corpus, "src/中文 空格+100%.c", call_one);
    write(&corpus, "src/nfc/caf\u{00e9}.c", nested_one);
    write(&corpus, "src/nfd/cafe\u{0301}.c", nested_one);
    write(&corpus, "src/Case.c", call_one);
    write(
        &corpus,
        "src/l1_fallback.c",
        "int fallback_fn(void) { return 0; }\nint fallback_use(void) { return fallback_fn(); }\n",
    );
    let partial_content = "int foo(void) { return 0; }\nint p(void) { return foo(); }\n";
    write(&corpus, "src/partial.c", partial_content);
    let mut many = String::from("#include \"../include/foo.h\"\n");
    for i in 0..205 {
        many.push_str(&format!("int many_{i:03}(void) {{ return foo(); }}\n"));
    }
    write(&corpus, "src/many.c", &many);
    let big_comment = format!("/*{}*/", "x".repeat(600 * 1024));
    let big_content = format!(
        "{big_comment}\nint big_target(void) {{ return 0; }}\nint big_use1(void) {{ return big_target(); }}\nint big_use2(void) {{ return big_target(); }}\n"
    );
    write(&corpus, "src/big.c", &big_content);
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation A"]);
    build_index(&IndexOptions::new(&corpus, &idx_a)).unwrap();

    // Two SCIP origins on generation B (and the same public docs on A so both
    // real fixed generations serve real two-origin SCIP data).
    let scip_foo = "cxx . src/a.c/ foo#";
    let doc_a = call_foo_occurrences(call_a, scip_foo, true);
    let doc_partial = foo_occurrences(partial_content, scip_foo, true);
    let scip_docs = vec![
        (
            "ctx-a",
            vec![("src/a.c", doc_a.clone()), ("src/partial.c", doc_partial)],
        ),
        ("ctx-b", vec![("src/a.c", vec![doc_a[1]])]),
    ];
    for (origin, docs) in &scip_docs {
        make_scip(&corpus, &scip_dir, &idx_a, origin, docs.as_slice());
    }

    // Generation B changes foo_def.c only, then rebuilds + re-imports SCIP.
    write(
        &corpus,
        "src/foo_def.c",
        "#include \"../include/foo.h\"\nint foo(void) { return 1; }\n",
    );
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation B"]);
    build_index(&IndexOptions::new(&corpus, &idx_b)).unwrap();
    for (origin, docs) in &scip_docs {
        make_scip(&corpus, &scip_dir, &idx_b, origin, docs.as_slice());
    }

    // Inject >512 extra targets into src/partial.c occurrence to exercise the
    // real partial-evidence path (terminal=true + evidence_complete=false).
    let partial_symbol_id = {
        let mut store = Store::open_rw(&db_path(&idx_b)).unwrap();
        let conn = store.conn();
        let fid: i64 = conn
            .query_row("SELECT id FROM files WHERE path='src/partial.c'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let rid: i64 = conn
            .query_row(
                &format!("SELECT id FROM refs WHERE file_id={fid} AND origin='ctx-a' LIMIT 1"),
                [],
                |r| r.get(0),
            )
            .unwrap();
        let symbol_id: i64 = conn
            .query_row(
                &format!(
                    "SELECT symbol_id FROM ref_targets WHERE ref_id={rid} ORDER BY rank LIMIT 1"
                ),
                [],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute_batch(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<600)
             INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence)
             SELECT 'scip','partial-ev-'||x,NULL,'c','partial_ev_'||x,'function','ctx-a','heuristic' FROM n;",
        )
        .unwrap();
        conn.execute_batch(&format!(
            "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence)
             SELECT {rid}, id, 1, 'ctx-a', 'heuristic'
             FROM symbols WHERE scheme='scip' AND key LIKE 'partial-ev-%';"
        ))
        .unwrap();
        store.rebuild_ref_occurrence_keys().unwrap();
        symbol_id
    };

    let searcher = Searcher::open(&corpus, &idx_b).unwrap();
    let l1_foo = find_symbol_via_sql(
        searcher.store(),
        "SELECT s.id FROM symbols s JOIN symbol_locations l ON l.symbol_id=s.id
         JOIN files f ON f.id=l.file_id
         WHERE s.scheme='l1' AND s.name='foo' AND f.path='src/foo_def.c' LIMIT 1",
    );
    let l1_fallback = find_symbol_via_sql(
        searcher.store(),
        "SELECT s.id FROM symbols s JOIN symbol_locations l ON l.symbol_id=s.id
         JOIN files f ON f.id=l.file_id
         WHERE s.scheme='l1' AND s.name='fallback_fn' AND f.path='src/l1_fallback.c' LIMIT 1",
    );
    let scip_symbol = find_symbol_via_sql(
        searcher.store(),
        "SELECT t.symbol_id FROM refs r JOIN ref_targets t ON t.ref_id=r.id
         JOIN files f ON f.id=r.file_id
         WHERE f.path='src/a.c' AND r.origin='ctx-a' LIMIT 1",
    );
    let big_target = find_symbol_via_sql(
        searcher.store(),
        "SELECT s.id FROM symbols s JOIN symbol_locations l ON l.symbol_id=s.id
         JOIN files f ON f.id=l.file_id
         WHERE s.scheme='l1' AND s.name='big_target' AND f.path='src/big.c' LIMIT 1",
    );
    let actual_cafe_paths: Vec<String> = [
        "SELECT path FROM files WHERE path LIKE 'src/nfc/%' LIMIT 1",
        "SELECT path FROM files WHERE path LIKE 'src/nfd/%' LIMIT 1",
        "SELECT path FROM files WHERE path LIKE 'src/中文%' LIMIT 1",
    ]
    .iter()
    .map(|sql| {
        searcher
            .store()
            .conn()
            .query_row(sql, [], |r| r.get::<_, String>(0))
            .unwrap()
    })
    .collect();
    let cafe_alias_nfc = flip_cafe_normalization(&actual_cafe_paths[0]);
    let cafe_alias_nfd = flip_cafe_normalization(&actual_cafe_paths[1]);
    drop(searcher);

    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let server_a = start_server(binary, &corpus, &idx_a, port_a);
    let snap_a = snapshot_of(port_a);
    let port_b = free_port();
    let server_b = start_server(binary, &corpus, &idx_b, port_b);
    let snap_b = snapshot_of(port_b);
    assert_ne!(snap_a, snap_b);

    // Real HTTP on generation A too: exact items match A's direct GET oracle.
    let a_cases: Vec<ExactCaseSpec> = vec![
        (
            "A l1_foo pair".to_string(),
            l1_foo,
            "src/pair.c".to_string(),
            None,
            None,
        ),
        (
            "A scip ctx-a".to_string(),
            scip_symbol,
            "src/a.c".to_string(),
            Some("ctx-a".to_string()),
            None,
        ),
    ];
    let a_data = assert_exact_cases_parity(port_a, &snap_a, &a_cases);
    assert!(!a_data[0]["references"].as_array().unwrap().is_empty());
    assert!(!a_data[1]["references"].as_array().unwrap().is_empty());

    let mut cases: Vec<ExactCaseSpec> = vec![
        (
            "pair default".to_string(),
            l1_foo,
            "src/pair.c".to_string(),
            None,
            None,
        ),
        (
            "pair literal cjk".to_string(),
            l1_foo,
            actual_cafe_paths[2].clone(),
            None,
            None,
        ),
        (
            "nfc actual".to_string(),
            l1_foo,
            actual_cafe_paths[0].clone(),
            None,
            None,
        ),
        (
            "nfd dir actual".to_string(),
            l1_foo,
            actual_cafe_paths[1].clone(),
            None,
            None,
        ),
        (
            "nfc flipped alias miss".to_string(),
            l1_foo,
            cafe_alias_nfc,
            None,
            None,
        ),
        (
            "nfd flipped alias miss".to_string(),
            l1_foo,
            cafe_alias_nfd,
            None,
            None,
        ),
        (
            "prefix sibling".to_string(),
            l1_foo,
            "src/pair.c.extra.c".to_string(),
            None,
            None,
        ),
        (
            "case exact".to_string(),
            l1_foo,
            "src/Case.c".to_string(),
            None,
            None,
        ),
        (
            "case miss".to_string(),
            l1_foo,
            "src/case.c".to_string(),
            None,
            None,
        ),
        (
            "prefix dir miss".to_string(),
            l1_foo,
            "src/nfc".to_string(),
            None,
            None,
        ),
        (
            "leading space miss".to_string(),
            l1_foo,
            " src/pair.c".to_string(),
            None,
            None,
        ),
        (
            "empty miss".to_string(),
            l1_foo,
            "src/missing.c".to_string(),
            None,
            None,
        ),
    ];
    for origin in [Some("ctx-a".to_string()), Some("ctx-b".to_string())] {
        cases.push((
            format!("scip src/a.c {origin:?}"),
            scip_symbol,
            "src/a.c".to_string(),
            origin,
            None,
        ));
    }
    cases.push((
        "scip default".to_string(),
        scip_symbol,
        "src/a.c".to_string(),
        None,
        None,
    ));
    cases.push((
        "l1 fallback explicit ctx-a".to_string(),
        l1_fallback,
        "src/l1_fallback.c".to_string(),
        Some("ctx-a".to_string()),
        Some(10),
    ));
    cases.push((
        "partial evidence".to_string(),
        partial_symbol_id,
        "src/partial.c".to_string(),
        Some("ctx-a".to_string()),
        Some(10),
    ));
    let data = assert_exact_cases_parity(port_b, &snap_b, &cases);
    let by_label = |label: &str| -> &Value {
        let index = cases
            .iter()
            .position(|(name, ..)| name == label)
            .unwrap_or_else(|| panic!("missing case {label}"));
        &data[index]
    };
    assert!(!by_label("pair default")["references"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        by_label("pair literal cjk")["exact_path"],
        actual_cafe_paths[2]
    );
    assert!(!by_label("pair literal cjk")["references"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(by_label("nfc actual")["exact_path"], actual_cafe_paths[0]);
    assert_eq!(
        by_label("nfd dir actual")["exact_path"],
        actual_cafe_paths[1]
    );
    assert!(!by_label("nfc actual")["references"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(!by_label("nfd dir actual")["references"]
        .as_array()
        .unwrap()
        .is_empty());
    for miss in [
        "nfc flipped alias miss",
        "nfd flipped alias miss",
        "case miss",
        "prefix dir miss",
        "leading space miss",
        "empty miss",
    ] {
        let row = by_label(miss);
        assert_eq!(row["references"], json!([]), "{miss}: {row}");
        assert_eq!(row["terminal"], true, "{miss}: {row}");
        assert_eq!(row["complete"], true, "{miss}: {row}");
        assert_eq!(row["response_bytes"], 0, "{miss}: {row}");
    }
    for origin in [None, Some("ctx-a"), Some("ctx-b")] {
        let key = match origin {
            None => "scip default".to_string(),
            Some(origin) => format!("scip src/a.c Some(\"{origin}\")"),
        };
        let row = by_label(&key);
        assert!(
            !row["references"].as_array().unwrap().is_empty(),
            "{key}: {row}"
        );
    }
    assert_eq!(
        by_label("l1 fallback explicit ctx-a")["references"][0]["origins"],
        json!(["l1"])
    );
    let partial = by_label("partial evidence");
    assert_eq!(partial["terminal"], true, "{partial}");
    assert_eq!(partial["complete"], true, "{partial}");
    assert!(partial["next_cursor"].is_null(), "{partial}");
    assert_eq!(partial["evidence_budget_reached"], true, "{partial}");
    assert_eq!(partial["evidence_complete"], false, "{partial}");
    assert_eq!(
        partial["references"][0]["evidence_partial"], true,
        "{partial}"
    );
    assert_eq!(
        partial["references"][0]["primary_is_final"], false,
        "{partial}"
    );

    // 205 references in src/many.c: limit=200 page one from context, page two
    // via its v2 cursor through direct GET; limit=1000 single terminal page.
    let many_cases: Vec<ExactCaseSpec> = vec![
        (
            "many page 1".to_string(),
            l1_foo,
            "src/many.c".to_string(),
            None,
            Some(200),
        ),
        (
            "many terminal".to_string(),
            l1_foo,
            "src/many.c".to_string(),
            None,
            Some(1000),
        ),
        (
            "many empty".to_string(),
            l1_foo,
            "src/does-not-exist.c".to_string(),
            None,
            Some(10),
        ),
    ];
    let many_data = assert_exact_cases_parity(port_b, &snap_b, &many_cases);
    let many_page1 = &many_data[0];
    assert_eq!(many_page1["references"].as_array().unwrap().len(), 200);
    assert_eq!(many_page1["terminal"], false);
    assert_eq!(many_page1["complete"], false);
    let many_cursor = many_page1["next_cursor"].as_str().unwrap();
    let cursor_payload = decode_cursor(many_cursor);
    assert_eq!(cursor_payload["v"], 2);
    assert_eq!(cursor_payload["snapshot_id"], snap_b);
    assert_eq!(cursor_payload["symbol_id"], l1_foo);
    assert_eq!(cursor_payload["exact_path"], "src/many.c");
    let (status, direct_page2) = http_get(
        port_b,
        &exact_uri(
            &snap_b,
            l1_foo,
            "src/many.c",
            None,
            Some(200),
            Some(many_cursor),
        ),
    );
    assert_eq!(status, 200, "{direct_page2}");
    let page2_rows = direct_page2["references"].as_array().unwrap();
    assert_eq!(page2_rows.len(), 5);
    assert_eq!(direct_page2["terminal"], true);
    assert_eq!(direct_page2["complete"], true);
    let mut keys = BTreeSet::new();
    for row in many_page1["references"]
        .as_array()
        .unwrap()
        .iter()
        .chain(page2_rows.iter())
    {
        let key = format!("{}:{}-{}", row["path"], row["start_byte"], row["end_byte"]);
        assert!(keys.insert(key), "duplicate row across pages");
    }
    assert_eq!(keys.len(), 205);
    assert_eq!(many_data[1]["references"].as_array().unwrap().len(), 205);
    assert_eq!(many_data[1]["terminal"], true);
    assert_eq!(many_data[2]["references"], json!([]));
    assert_eq!(many_data[2]["terminal"], true);

    // Cursor binding through real TCP: exact v2 cursor minted by context works
    // on same-pin GET; wrong path/origin/symbol/mode/pin and old v1 <-> v2 are
    // typed rejected without implicit fallback/repin.
    let (status, context_first_batch) = http_post(
        port_b,
        "/api/v1/context",
        &json!({
            "snapshot_id": snap_b,
            "items": [
                {"kind": "refs", "symbol_id": l1_foo, "limit": 1, "exact_path": "src/pair.c"},
                {"kind": "refs", "symbol_id": l1_foo, "limit": 1}
            ]
        }),
    );
    assert_eq!(status, 200, "{context_first_batch}");
    let first_exact = &context_first_batch["items"][0];
    assert_eq!(first_exact["ok"], true, "{first_exact}");
    let first_exact_cursor = first_exact["data"]["next_cursor"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, page2) = http_get(
        port_b,
        &exact_uri(
            &snap_b,
            l1_foo,
            "src/pair.c",
            None,
            Some(1),
            Some(&first_exact_cursor),
        ),
    );
    assert_eq!(status, 200, "{page2}");
    assert_eq!(page2["references"].as_array().unwrap().len(), 1);
    assert_eq!(page2["terminal"], true);
    let first_legacy = &context_first_batch["items"][1];
    assert_eq!(first_legacy["ok"], true, "{first_legacy}");
    let legacy_cursor = first_legacy["data"]["next_cursor"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(decode_cursor(&legacy_cursor)["v"], 1);
    let (status, legacy_page2) = http_get(
        port_b,
        &format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&limit=1&cursor={}",
            query_encode(&snap_b),
            l1_foo,
            query_encode(&legacy_cursor)
        ),
    );
    assert_eq!(status, 200, "{legacy_page2}");
    assert_eq!(legacy_page2["references"].as_array().unwrap().len(), 1);
    for (label, uri, want_status, needle) in [
        (
            "v2 cursor in legacy mode",
            format!(
                "/api/v1/refs?snapshot_id={}&symbol_id={}&limit=1&cursor={}",
                query_encode(&snap_b),
                l1_foo,
                query_encode(&first_exact_cursor)
            ),
            400,
            "exact_path cursor",
        ),
        (
            "v1 cursor in exact mode",
            exact_uri(
                &snap_b,
                l1_foo,
                "src/pair.c",
                None,
                Some(1),
                Some(&legacy_cursor),
            ),
            400,
            "not an exact_path cursor",
        ),
        (
            "v2 cursor wrong path",
            exact_uri(
                &snap_b,
                l1_foo,
                "src/pair.c.extra.c",
                None,
                Some(1),
                Some(&first_exact_cursor),
            ),
            400,
            "exact_path",
        ),
        (
            "v2 cursor wrong origin",
            exact_uri(
                &snap_b,
                l1_foo,
                "src/pair.c",
                Some("ctx-a"),
                Some(1),
                Some(&first_exact_cursor),
            ),
            400,
            "symbol/origin",
        ),
        (
            "v2 cursor wrong symbol",
            exact_uri(
                &snap_b,
                scip_symbol,
                "src/pair.c",
                None,
                Some(1),
                Some(&first_exact_cursor),
            ),
            400,
            "symbol/origin",
        ),
    ] {
        let (status, err) = http_get(port_b, &uri);
        assert_eq!(status, want_status, "{label}: {err}");
        assert_eq!(err["code"], "bad_request", "{label}: {err}");
        assert!(
            err["error"].as_str().unwrap().contains(needle),
            "{label}: {err}"
        );
    }
    let (status, cross_pin) = http_get(
        port_a,
        &exact_uri(
            &snap_a,
            l1_foo,
            "src/pair.c",
            None,
            Some(1),
            Some(&first_exact_cursor),
        ),
    );
    assert_eq!(status, 409, "{cross_pin}");
    assert_eq!(cross_pin["code"], "snapshot_mismatch");

    // Wrong top-level pin stays batch-level typed 409 on both real servers.
    for (port, wrong_snap) in [(port_b, snap_a.as_str()), (port_a, snap_b.as_str())] {
        let (status, err) = http_post(
            port,
            "/api/v1/context",
            &json!({
                "snapshot_id": wrong_snap,
                "items": [{"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c"}]
            }),
        );
        assert_eq!(status, 409, "{err}");
        assert_eq!(err["code"], "snapshot_mismatch");
        assert!(err.get("items").is_none());
    }

    // Mixed valid/error/valid batch <=16 over real TCP: item-local typed
    // errors never destroy preceding/following legal items or their order.
    let (status, direct_valid) = http_get(
        port_b,
        &exact_uri(&snap_b, l1_foo, "src/pair.c", None, Some(10), None),
    );
    assert_eq!(status, 200, "{direct_valid}");
    let (status, direct_valid_tail) = http_get(
        port_b,
        &exact_uri(&snap_b, l1_foo, "src/pair.c.extra.c", None, Some(10), None),
    );
    assert_eq!(status, 200, "{direct_valid_tail}");
    let (status, direct_legacy) = http_get(
        port_b,
        &format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&limit=5",
            query_encode(&snap_b),
            l1_foo
        ),
    );
    assert_eq!(status, 200, "{direct_legacy}");
    let mixed_items = vec![
        json!({"kind": "file", "path": "src/pair.c", "start_line": 0, "end_line": 1}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": 10, "exact_path": "src/pair.c"}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": null}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": 7}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": false}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": []}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": {}}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": ""}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": "../escape.c"}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": "/abs/path.c"}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": 0, "exact_path": "src/pair.c"}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": 1001, "exact_path": "src/pair.c"}),
        json!({"kind": "refs", "symbol_id": l1_foo, "offset": 1, "exact_path": "src/pair.c"}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": 10, "exact_path": "src/pair.c.extra.c"}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": 5}),
        json!({"kind": "file", "path": "src/pair.c.extra.c", "start_line": 0, "end_line": 1}),
    ];
    assert_eq!(mixed_items.len(), 16);
    let (status, mixed, mixed_len) = http_post_raw(
        port_b,
        "/api/v1/context",
        &json!({"snapshot_id": snap_b, "items": mixed_items}),
    );
    assert_eq!(status, 200, "{mixed}");
    assert_eq!(mixed["complete"], true, "{mixed}");
    assert_eq!(mixed["limit_status"]["hit"], false, "{mixed}");
    assert_eq!(
        mixed["response_bytes"].as_u64().unwrap() as usize,
        mixed_len
    );
    let mixed_out = mixed["items"].as_array().unwrap();
    assert_eq!(mixed_out.len(), 16);
    for (index, item) in mixed_out.iter().enumerate() {
        assert_eq!(item["index"], index as u64);
        assert_eq!(
            item["kind"],
            if index == 0 || index == 15 {
                "file"
            } else {
                "refs"
            }
        );
    }
    assert_eq!(mixed_out[0]["ok"], true);
    assert_eq!(mixed_out[1]["ok"], true, "{}", mixed_out[1]);
    assert_eq!(mixed_out[1]["data"], direct_valid);
    for item in &mixed_out[2..=6] {
        assert_eq!(item["ok"], false, "{item}");
        assert!(item.get("data").is_none());
        assert_eq!(item["error"]["code"], "bad_request");
        assert_eq!(item["error"]["retryable"], false);
        assert_eq!(
            item["error"]["error"],
            "exact_path must be a string when provided; null or non-string values are not accepted"
        );
    }
    let direct_empty = {
        let (s, v) = http_get(
            port_b,
            &format!(
                "/api/v1/refs?snapshot_id={}&symbol_id={}&exact_path=",
                query_encode(&snap_b),
                l1_foo
            ),
        );
        assert_eq!(s, 400, "{v}");
        v
    };
    assert_eq!(mixed_out[7]["error"]["error"], direct_empty["error"]);
    let direct_invalid = {
        let (s, v) = http_get(
            port_b,
            &exact_uri(&snap_b, l1_foo, "../escape.c", None, Some(10), None),
        );
        assert_eq!(s, 400, "{v}");
        v
    };
    assert_eq!(mixed_out[8]["error"]["error"], direct_invalid["error"]);
    assert_eq!(
        mixed_out[8]["error"]["error"],
        mixed_out[9]["error"]["error"]
    );
    let direct_limit0 = {
        let (s, v) = http_get(
            port_b,
            &exact_uri(&snap_b, l1_foo, "src/pair.c", None, Some(0), None),
        );
        assert_eq!(s, 400, "{v}");
        v
    };
    assert_eq!(mixed_out[10]["error"]["error"], direct_limit0["error"]);
    let direct_limit1001 = {
        let (s, v) = http_get(
            port_b,
            &exact_uri(&snap_b, l1_foo, "src/pair.c", None, Some(1001), None),
        );
        assert_eq!(s, 400, "{v}");
        v
    };
    assert_eq!(mixed_out[11]["error"]["error"], direct_limit1001["error"]);
    let direct_offset = {
        let (s, v) = http_get(
            port_b,
            &format!(
                "/api/v1/refs?snapshot_id={}&symbol_id={}&offset=1&exact_path={}",
                query_encode(&snap_b),
                l1_foo,
                query_encode("src/pair.c")
            ),
        );
        assert_eq!(s, 400, "{v}");
        v
    };
    assert_eq!(mixed_out[12]["error"]["error"], direct_offset["error"]);
    assert_eq!(mixed_out[13]["ok"], true, "{}", mixed_out[13]);
    assert_eq!(mixed_out[13]["data"], direct_valid_tail);
    assert_eq!(mixed_out[14]["ok"], true, "{}", mixed_out[14]);
    assert_eq!(mixed_out[14]["data"], direct_legacy);
    assert!(mixed_out[14]["data"].get("exact_path").is_none());
    assert_eq!(mixed_out[15]["ok"], true);
    assert_eq!(mixed["work"]["successful_items"], 5);
    assert_eq!(mixed["work"]["failed_items"], 11);
    assert_eq!(mixed["work"]["skipped_items"], 0);
    assert_eq!(mixed["work"]["refs_items_ok"], 3);

    // Exact-mode invalid integer/range/wrong-type limits are item-local typed
    // 400 over real TCP; preceding/following legal items remain intact. Legacy
    // refs without exact_path keeps request-level schema rejection.
    let huge_limit: Value = serde_json::from_str("18446744073709551616").unwrap();
    let limit_items = vec![
        json!({"kind": "file", "path": "src/pair.c", "start_line": 0, "end_line": 1}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": -1, "exact_path": "src/pair.c"}),
        json!({"kind": "file", "path": "src/pair.c", "start_line": 0, "end_line": 1}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": "10", "exact_path": "src/pair.c"}),
        json!({"kind": "file", "path": "src/pair.c", "start_line": 0, "end_line": 1}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": null, "exact_path": "src/pair.c"}),
        json!({"kind": "file", "path": "src/pair.c", "start_line": 0, "end_line": 1}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": huge_limit, "exact_path": "src/pair.c"}),
        json!({"kind": "file", "path": "src/pair.c", "start_line": 0, "end_line": 1}),
    ];
    let (status, limit_batch) = http_post(
        port_b,
        "/api/v1/context",
        &json!({"snapshot_id": snap_b, "items": limit_items}),
    );
    assert_eq!(status, 200, "{limit_batch}");
    assert_eq!(limit_batch["complete"], true, "{limit_batch}");
    let limit_out = limit_batch["items"].as_array().unwrap();
    assert_eq!(limit_out.len(), 9);
    for index in [1usize, 3, 5, 7] {
        let err = &limit_out[index];
        assert_eq!(err["index"], index as u64, "{err}");
        assert_eq!(err["kind"], "refs", "{err}");
        assert_eq!(err["ok"], false, "{err}");
        assert!(err.get("data").is_none(), "{err}");
        assert_eq!(err["error"]["code"], "bad_request", "{err}");
        assert_eq!(err["error"]["retryable"], false, "{err}");
    }
    assert_eq!(
        limit_out[1]["error"]["error"],
        "limit -1 must be between 1 and 1000; values are not clamped for exact_path"
    );
    for index in [0usize, 2, 4, 6, 8] {
        assert_eq!(
            limit_out[index]["ok"], true,
            "{index}: {}",
            limit_out[index]
        );
    }
    assert_eq!(limit_batch["work"]["successful_items"], 5);
    assert_eq!(limit_batch["work"]["failed_items"], 4);
    assert_eq!(limit_batch["work"]["refs_items_ok"], 0);
    let (status, legacy_negative) = http_post(
        port_b,
        "/api/v1/context",
        &json!({
            "snapshot_id": snap_b,
            "items": [
                {"kind": "file", "path": "src/pair.c", "start_line": 0, "end_line": 1},
                {"kind": "refs", "symbol_id": l1_foo, "limit": -1},
                {"kind": "file", "path": "src/pair.c", "start_line": 0, "end_line": 1}
            ]
        }),
    );
    assert_eq!(status, 400, "{legacy_negative}");
    assert_eq!(legacy_negative["code"], "bad_request");
    assert!(legacy_negative.get("items").is_none());

    // Byte/UTF-8 path boundaries and control chars over real TCP: 4096 bytes
    // accepted (empty terminal), 4097 or multi-byte >4096/control rejected;
    // siblings remain intact.
    let invalid_paths: Vec<String> = vec![
        "a/../b.c".to_string(),
        "a//b.c".to_string(),
        "a\\b.c".to_string(),
        "a:b.c".to_string(),
        "src/a.c\u{0000}".to_string(),
        "src/a.c\u{0001}".to_string(),
        "中".repeat(1366),
        "a".repeat(4097),
    ];
    let mut items = vec![
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": 10, "exact_path": "src/pair.c"}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": 10, "exact_path": "a".repeat(4096)}),
    ];
    for path in &invalid_paths {
        items.push(json!({
            "kind": "refs",
            "symbol_id": l1_foo,
            "limit": 10,
            "exact_path": path
        }));
    }
    items.push(json!({
        "kind": "refs",
        "symbol_id": l1_foo,
        "limit": 10,
        "exact_path": "src/pair.c.extra.c"
    }));
    assert_eq!(items.len(), 11);
    let (status, batch) = http_post(
        port_b,
        "/api/v1/context",
        &json!({"snapshot_id": snap_b, "items": items}),
    );
    assert_eq!(status, 200, "{batch}");
    assert_eq!(batch["complete"], true, "{batch}");
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out.len(), 11);
    assert_eq!(out[0]["ok"], true);
    assert_eq!(out[0]["data"], direct_valid);
    let (status, direct_4096) = http_get(
        port_b,
        &exact_uri(&snap_b, l1_foo, &"a".repeat(4096), None, Some(10), None),
    );
    assert_eq!(status, 200, "{direct_4096}");
    assert_eq!(out[1]["ok"], true, "{}", out[1]);
    assert_eq!(out[1]["data"], direct_4096);
    assert_eq!(out[1]["data"]["references"], json!([]));
    assert_eq!(out[1]["data"]["terminal"], true);
    let invalid_message = "invalid exact_path: path must be a normalized index-relative path (non-empty, <=4096 bytes, no control/backslash/colon/absolute/traversal/empty component)";
    for (offset, path) in invalid_paths.iter().enumerate() {
        let item = &out[2 + offset];
        assert_eq!(item["ok"], false, "{path:?}: {item}");
        assert!(item.get("data").is_none());
        assert_eq!(item["error"]["code"], "bad_request");
        assert_eq!(item["error"]["retryable"], false);
        assert_eq!(item["error"]["error"], invalid_message, "{path:?}");
        let (direct_status, direct) = http_get(
            port_b,
            &exact_uri(&snap_b, l1_foo, path, None, Some(10), None),
        );
        assert_eq!(direct_status, 400, "{path:?}: {direct}");
        assert_eq!(item["error"]["code"], direct["code"], "{path:?}");
        assert_eq!(item["error"]["error"], direct["error"], "{path:?}");
    }
    assert_eq!(out[10]["ok"], true, "{}", out[10]);
    assert_eq!(out[10]["data"], direct_valid_tail);

    // Request-level legacy schema checks remain before any item is read.
    for (label, body, want_status, want_code) in [
        (
            "legacy offset unknown field",
            json!({
                "snapshot_id": snap_b,
                "items": [
                    {"kind": "file", "path": "src/pair.c"},
                    {"kind": "refs", "symbol_id": l1_foo, "offset": 1}
                ]
            }),
            400,
            "bad_request",
        ),
        (
            "legacy cursor unknown field",
            json!({
                "snapshot_id": snap_b,
                "items": [{"kind": "refs", "symbol_id": l1_foo, "cursor": "refs1:00"}]
            }),
            400,
            "bad_request",
        ),
        (
            "exact_path with cursor field",
            json!({
                "snapshot_id": snap_b,
                "items": [{"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c", "cursor": "refs1:00"}]
            }),
            400,
            "bad_request",
        ),
    ] {
        let (status, err) = http_post(port_b, "/api/v1/context", &body);
        assert_eq!(status, want_status, "{label}: {err}");
        assert_eq!(err["code"], want_code, "{label}: {err}");
        assert!(err.get("items").is_none(), "{label}: {err}");
    }

    // Shared real batch work budget with mixed valid/error items: exact_path
    // items read src/big.c through the same 8 MiB source-work budget; earlier
    // successes (before and after an item error) must not be lost.
    let (status, direct_big) = http_get(
        port_b,
        &exact_uri(&snap_b, big_target, "src/big.c", None, Some(100), None),
    );
    assert_eq!(status, 200, "{direct_big}");
    assert!(
        !direct_big["references"].as_array().unwrap().is_empty(),
        "fixture must have refs on src/big.c: {direct_big}"
    );
    let mut budget_items = vec![
        json!({"kind": "file", "path": "src/a.c", "start_line": 0, "end_line": 1}),
        json!({"kind": "refs", "symbol_id": big_target, "limit": 100, "exact_path": "src/big.c"}),
        json!({"kind": "refs", "symbol_id": big_target, "limit": 100, "exact_path": null}),
    ];
    for _ in 0..13 {
        budget_items.push(json!({
            "kind": "refs",
            "symbol_id": big_target,
            "limit": 100,
            "exact_path": "src/big.c"
        }));
    }
    assert_eq!(budget_items.len(), 16);
    let (status, budget, budget_len) = http_post_raw(
        port_b,
        "/api/v1/context",
        &json!({"snapshot_id": snap_b, "items": budget_items}),
    );
    assert_eq!(status, 200, "{budget}");
    assert_eq!(budget["complete"], false, "{budget}");
    assert_eq!(budget["limit_status"]["hit"], true, "{budget}");
    assert_eq!(
        budget["limit_status"]["kind"], "request_work_bytes",
        "{budget}"
    );
    assert_eq!(budget["limit_status"]["limit"], 8 * 1024 * 1024);
    assert_eq!(
        budget["response_bytes"].as_u64().unwrap() as usize,
        budget_len
    );
    let budget_out = budget["items"].as_array().unwrap();
    assert_eq!(budget_out.len(), 16);
    for (index, item) in budget_out.iter().enumerate() {
        assert_eq!(item["index"], index as u64);
    }
    assert_eq!(budget_out[0]["ok"], true);
    assert_eq!(budget_out[1]["ok"], true, "{}", budget_out[1]);
    assert_eq!(budget_out[1]["data"], direct_big);
    assert_eq!(budget_out[2]["ok"], false, "{}", budget_out[2]);
    assert_eq!(budget_out[2]["error"]["code"], "bad_request");
    for item in &budget_out[3..15] {
        assert_eq!(item["ok"], true, "{item}");
        assert_eq!(item["kind"], "refs");
        assert_eq!(item["data"], direct_big, "{item}");
    }
    let limit_item = &budget_out[15];
    assert_eq!(limit_item["ok"], false, "{limit_item}");
    assert!(limit_item.get("data").is_none());
    assert_eq!(limit_item["error"]["code"], "batch_limit_exceeded");
    assert_eq!(limit_item["error"]["retryable"], false);
    assert_eq!(limit_item["error"]["limit"]["kind"], "request_work_bytes");
    assert!(limit_item["error"]["error"]
        .as_str()
        .unwrap()
        .contains("source-file read"));
    let used = budget["work"]["file_bytes_read"].as_u64().unwrap();
    assert!(used <= 8 * 1024 * 1024, "{used}");
    assert!(used > 7 * 1024 * 1024, "{used}");
    assert_eq!(budget["limit_status"]["used"], used);
    assert_eq!(budget["work"]["successful_items"], 14);
    assert_eq!(budget["work"]["failed_items"], 2);
    assert_eq!(budget["work"]["refs_items_ok"], 13);

    // Old snapshot missing explicit-origin postings: exact origin item gets
    // typed 409 refs_exact_path_unavailable (isolated), default exact/legacy
    // refs/file siblings still succeed, and no implicit rebuild/write occurs.
    drop(server_b);
    drop(server_a);
    {
        let store = Store::open_rw(&db_path(&idx_b)).unwrap();
        store
            .conn()
            .execute_batch(
                "DELETE FROM meta WHERE key='ref_origin_occurrence_keys';
                 DROP TABLE ref_origin_occurrence_keys;",
            )
            .unwrap();
    }
    let port_c = free_port();
    let server_c = start_server(binary, &corpus, &idx_b, port_c);
    let snap_c = snapshot_of(port_c);
    assert_eq!(snap_c, snap_b);
    let (status, direct_legacy_exact) = http_get(
        port_c,
        &exact_uri(
            &snap_c,
            scip_symbol,
            "src/a.c",
            Some("ctx-a"),
            Some(10),
            None,
        ),
    );
    assert_eq!(status, 409, "{direct_legacy_exact}");
    assert_eq!(direct_legacy_exact["code"], "refs_exact_path_unavailable");
    let legacy_message = direct_legacy_exact["error"].as_str().unwrap();
    assert!(legacy_message.contains("ref_origin_occurrence_keys"));
    assert!(legacy_message.contains("rebuild"));
    assert!(legacy_message.contains("new output directory"));
    let (status, direct_default_exact) = http_get(
        port_c,
        &exact_uri(&snap_c, scip_symbol, "src/a.c", None, Some(10), None),
    );
    assert_eq!(status, 200, "{direct_default_exact}");
    let (status, direct_legacy_refs) = http_get(
        port_c,
        &format!(
            "/api/v1/refs?snapshot_id={}&symbol_id={}&origin=ctx-a&limit=10",
            query_encode(&snap_c),
            scip_symbol
        ),
    );
    assert_eq!(status, 200, "{direct_legacy_refs}");
    let (status, legacy_batch) = http_post(
        port_c,
        "/api/v1/context",
        &json!({
            "snapshot_id": snap_c,
            "items": [
                {"kind": "file", "path": "src/a.c", "start_line": 0, "end_line": 1},
                {"kind": "refs", "symbol_id": scip_symbol, "limit": 10, "origin": "ctx-a", "exact_path": "src/a.c"},
                {"kind": "refs", "symbol_id": scip_symbol, "limit": 10, "exact_path": "src/a.c"},
                {"kind": "refs", "symbol_id": scip_symbol, "limit": 10, "origin": "ctx-a"},
                {"kind": "file", "path": "src/pair.c", "start_line": 0, "end_line": 1}
            ]
        }),
    );
    assert_eq!(status, 200, "{legacy_batch}");
    assert_eq!(legacy_batch["complete"], true, "{legacy_batch}");
    assert_eq!(legacy_batch["limit_status"]["hit"], false, "{legacy_batch}");
    let legacy_out = legacy_batch["items"].as_array().unwrap();
    assert_eq!(legacy_out.len(), 5);
    assert_eq!(legacy_out[0]["ok"], true);
    assert_eq!(legacy_out[1]["ok"], false, "{}", legacy_out[1]);
    assert!(legacy_out[1].get("data").is_none());
    assert_eq!(
        legacy_out[1]["error"]["code"],
        "refs_exact_path_unavailable"
    );
    assert_eq!(legacy_out[1]["error"]["retryable"], false);
    assert_eq!(
        legacy_out[1]["error"]["error"],
        direct_legacy_exact["error"]
    );
    assert_eq!(legacy_out[2]["ok"], true, "{}", legacy_out[2]);
    assert_eq!(legacy_out[2]["data"], direct_default_exact);
    assert_eq!(legacy_out[3]["ok"], true, "{}", legacy_out[3]);
    assert_eq!(legacy_out[3]["data"], direct_legacy_refs);
    assert_eq!(legacy_out[4]["ok"], true);
    assert_eq!(legacy_batch["work"]["successful_items"], 4);
    assert_eq!(legacy_batch["work"]["failed_items"], 1);
    let verify = Searcher::open(&corpus, &idx_b).unwrap();
    let origin_table: i64 = verify
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='ref_origin_occurrence_keys'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(origin_table, 0);
    let origin_marker: i64 = verify
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM meta WHERE key='ref_origin_occurrence_keys'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(origin_marker, 0);
    drop(verify);
    drop(server_c);
}
