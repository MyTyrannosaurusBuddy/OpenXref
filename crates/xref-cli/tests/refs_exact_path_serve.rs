//! Real TCP `xref serve` + real Git A/B + two-origin SCIP fixture tests for
//! opt-in exact_path refs filtering (#143).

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
    git(root, &["config", "user.email", "refs-exact@example.test"]);
    git(root, &["config", "user.name", "Refs Exact Path Test"]);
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
    // Return (start_line, start_col, end_line, end_col, symbol, roles).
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
    let scip_path = scip_dir.join(format!("refs-exact-{origin}.scip"));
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
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

fn http_request_raw(port: u16, method: &str, path: &str) -> io::Result<HttpResponse> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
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
    let mut chunked = false;
    let mut content_length = None;
    let mut headers = Vec::new();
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
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

fn http_get(port: u16, path: &str) -> (u16, Value) {
    let res = http_request_raw(port, "GET", path).unwrap();
    (res.status, res.json())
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
        if let Ok(res) = http_request_raw(port, "GET", "/api/v1/health") {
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
    limit: usize,
    cursor: Option<&str>,
) -> String {
    let mut uri = format!(
        "/api/v1/refs?snapshot_id={snapshot}&symbol_id={symbol_id}&limit={limit}&exact_path={}",
        query_encode(path)
    );
    if let Some(origin) = origin {
        uri.push_str(&format!("&origin={}", query_encode(origin)));
    }
    if let Some(cursor) = cursor {
        uri.push_str(&format!("&cursor={}", query_encode(cursor)));
    }
    uri
}

fn library_exact_rows(
    store: &Store,
    snapshot: &str,
    symbol_id: i64,
    origin: Option<&str>,
    path: &str,
) -> Vec<xref_index::store::XrefLocation> {
    let mut rows = Vec::new();
    let mut cursor: Option<xref_index::RefPathCursor> = None;
    loop {
        let page = match &cursor {
            None => store
                .refs_for_symbol_page_with_exact_path(snapshot, symbol_id, 1000, 0, origin, path)
                .unwrap(),
            Some(cursor) => store
                .refs_for_symbol_page_after_with_exact_path(
                    snapshot, symbol_id, 1000, origin, path, cursor,
                )
                .unwrap(),
        };
        rows.extend(page.locations.clone());
        if page.terminal {
            break;
        }
        cursor = page.next_cursor.clone();
        assert!(cursor.is_some());
    }
    rows
}

fn find_symbol_via_sql(store: &Store, sql: &str) -> i64 {
    store.conn().query_row(sql, [], |r| r.get(0)).unwrap()
}

fn target_symbol_on_path(store: &Store, path: &str) -> i64 {
    store
        .conn()
        .query_row(
            &format!(
                "SELECT t.symbol_id FROM refs r JOIN ref_targets t ON t.ref_id=r.id
                 JOIN files f ON f.id=r.file_id
                 WHERE f.path='{path}'
                   AND (r.origin!='l1' OR NOT EXISTS (
                       SELECT 1 FROM document_coverage dc WHERE dc.file_id=r.file_id))
                 ORDER BY CASE WHEN r.origin='l1' THEN 1 ELSE 0 END, t.rank LIMIT 1"
            ),
            [],
            |r| r.get(0),
        )
        .unwrap_or_else(|error| panic!("no visible target symbol on {path:?}: {error}"))
}

#[test]
fn refs_exact_path_real_tcp_git_ab_two_origins_scip_oracle_and_negatives() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let idx_a = tmp.path().join("index-a");
    let idx_b = tmp.path().join("index-b");
    let scip_dir = tmp.path().join("scip");
    init_git(&corpus);

    let foo_a = "int foo(void) { return 0; }\nint bar(void) { return foo(); }\nint baz(void) { return foo(); }\n";
    let foo_simple = "int foo(void) { return 0; }\nint bar(void) { foo(); foo(); return 1; }\n";
    write(&corpus, "src/a.c", foo_a);
    write(&corpus, "src/a.c.extra.c", foo_simple);
    write(&corpus, "src/中文 空格+100%.c", foo_simple);
    write(&corpus, "src/caf\u{00e9}.c", foo_simple);
    // Keep the NFD fixture in a distinct parent directory so NFC/NFD can
    // coexist even on normalization-insensitive filesystems (APFS).
    write(&corpus, "src/nfd/cafe\u{0301}.c", foo_simple);
    write(&corpus, "src/l1_fallback.c", foo_simple);
    write(&corpus, "src/Case.c", foo_simple);
    write(&corpus, "src/partial.c", foo_simple);
    write(
        &corpus,
        "src/rename_old.c",
        "int old_fn(void) { return 0; }\nint old_use(void) { return old_fn(); }\n",
    );
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation A"]);
    build_index(&IndexOptions::new(&corpus, &idx_a)).unwrap();

    // Generation B renames one file and adds a one-origin alias fixture file.
    let alias_source =
        "int alias_fn(void) { return 0; }\nint alias_use(void) { return alias_fn(); }\n";
    write(&corpus, "src/alias.c", alias_source);
    git(&corpus, &["mv", "src/rename_old.c", "src/rename_new.c"]);
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation B"]);
    build_index(&IndexOptions::new(&corpus, &idx_b)).unwrap();
    let (cafe_root, cafe_nfd_dir) = {
        let store = Store::open(&db_path(&idx_b)).unwrap();
        let root: String = store
            .conn()
            .query_row(
                "SELECT path FROM files WHERE path LIKE 'src/caf%' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let nfd: String = store
            .conn()
            .query_row(
                "SELECT path FROM files WHERE path LIKE 'src/nfd/%' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        (root, nfd)
    };
    let cafe_paths = [cafe_root.clone(), cafe_nfd_dir.clone()];
    let cafe_aliases = [
        flip_cafe_normalization(&cafe_root),
        flip_cafe_normalization(&cafe_nfd_dir),
    ];

    // Two SCIP origins with real definitions/references on covered paths.
    let scip_foo = "cxx . src/a.c/ foo#";
    let scip_alias = "cxx . src/alias.c/ alias_fn#";
    let doc_a = foo_occurrences(foo_a, scip_foo, true); // def + 2 refs
    let doc_simple = foo_occurrences(foo_simple, scip_foo, true);
    let doc_alias = name_occurrences(alias_source, "alias_fn", scip_alias, true);
    make_scip(
        &corpus,
        &scip_dir,
        &idx_b,
        "ctx-a",
        &[
            ("src/a.c", doc_a.clone()),
            ("src/partial.c", doc_simple.clone()),
            ("src/中文 空格+100%.c", doc_simple.clone()),
            ("src/alias.c", doc_alias.clone()),
        ],
    );
    make_scip(
        &corpus,
        &scip_dir,
        &idx_b,
        "ctx-b",
        &[
            ("src/a.c", vec![doc_a[2]]),
            (cafe_root.as_str(), doc_simple.clone()),
            (cafe_nfd_dir.as_str(), doc_simple.clone()),
        ],
    );

    // Inject >512 extra targets into the partial.c occurrence to exercise the
    // real HTTP partial-evidence path on the real generation.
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

    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let server_a = start_server(binary, &corpus, &idx_a, port_a);
    let snap_a = snapshot_of(port_a);
    let port_b = free_port();
    let server_b = start_server(binary, &corpus, &idx_b, port_b);
    let snap_b = snapshot_of(port_b);
    assert_ne!(snap_a, snap_b);

    let searcher = Searcher::open(&corpus, &idx_b).unwrap();
    let library_snapshot = searcher.snapshot_id().to_string();
    assert_eq!(library_snapshot, snap_b);
    let sym_a = find_symbol_via_sql(
        searcher.store(),
        "SELECT t.symbol_id FROM refs r JOIN ref_targets t ON t.ref_id=r.id
         JOIN files f ON f.id=r.file_id
         WHERE f.path='src/a.c' AND r.origin='ctx-a' LIMIT 1",
    );
    let sym_l1_a = find_symbol_via_sql(
        searcher.store(),
        "SELECT s.id FROM symbols s JOIN symbol_locations l ON l.symbol_id=s.id
         JOIN files f ON f.id=l.file_id
         WHERE s.scheme='l1' AND s.name='foo' AND f.path='src/a.c' LIMIT 1",
    );
    let sym_l1_fallback = find_symbol_via_sql(
        searcher.store(),
        "SELECT s.id FROM symbols s JOIN symbol_locations l ON l.symbol_id=s.id
         JOIN files f ON f.id=l.file_id
         WHERE s.scheme='l1' AND s.name='foo' AND f.path='src/l1_fallback.c' LIMIT 1",
    );
    let sym_old_fn = find_symbol_via_sql(
        searcher.store(),
        "SELECT s.id FROM symbols s JOIN symbol_locations l ON l.symbol_id=s.id
         JOIN files f ON f.id=l.file_id
         WHERE s.scheme='l1' AND s.name='old_fn' AND f.path='src/rename_new.c' LIMIT 1",
    );
    let sym_alias = find_symbol_via_sql(
        searcher.store(),
        "SELECT s.id FROM symbols s JOIN symbol_locations l ON l.symbol_id=s.id
         JOIN files f ON f.id=l.file_id
         WHERE s.scheme='l1' AND s.name='alias_fn' AND f.path='src/alias.c' LIMIT 1",
    );

    // Full row-by-row oracle: exact HTTP pages == old unfiltered HTTP rows
    // filtered by exact path, and exact work/order matches the #141 library.
    let mut paths: Vec<&str> = vec![
        "src/a.c",
        "src/a.c.extra.c",
        "src/中文 空格+100%.c",
        "src/Case.c",
        "src/case.c",
        "src/l1_fallback.c",
        "src/partial.c",
        "src/rename_old.c",
        "src/rename_new.c",
        "src/a",
        "src/missing.c",
    ];
    paths.extend(cafe_paths.iter().map(String::as_str));
    paths.extend(cafe_aliases.iter().map(String::as_str));
    let origins: [Option<&str>; 5] = [
        None,
        Some("ctx-a"),
        Some("ctx-b"),
        Some("l1"),
        Some("unknown-ctx"),
    ];
    let symbols: [i64; 3] = [sym_a, sym_l1_a, sym_l1_fallback];
    for symbol in symbols {
        let (old_status, old_body) = http_get(
            port_b,
            &format!("/api/v1/refs?snapshot_id={snap_b}&symbol_id={symbol}&limit=500"),
        );
        assert_eq!(old_status, 200, "{old_body}");
        for origin in origins {
            let mut old_uri =
                format!("/api/v1/refs?snapshot_id={snap_b}&symbol_id={symbol}&limit=1000");
            if let Some(o) = origin {
                old_uri.push_str(&format!("&origin={}", query_encode(o)));
            }
            let (status, old) = http_get(port_b, &old_uri);
            assert_eq!(status, 200, "{old}");
            let old_rows = old["references"].as_array().unwrap();
            let lib_rows = if symbol == sym_l1_fallback {
                library_exact_rows(
                    searcher.store(),
                    &snap_b,
                    symbol,
                    origin,
                    "src/l1_fallback.c",
                )
            } else {
                Vec::new()
            };
            for &path in &paths {
                let expected: Vec<Value> = old_rows
                    .iter()
                    .filter(|row| row["path"] == path)
                    .cloned()
                    .collect();
                let mut got: Vec<Value> = Vec::new();
                let mut cursor: Option<String> = None;
                let mut first_page = true;
                loop {
                    let uri = exact_uri(&snap_b, symbol, path, origin, 2, cursor.as_deref());
                    let (status, page) = http_get(port_b, &uri);
                    assert_eq!(status, 200, "{uri}: {page}");
                    assert_eq!(page["snapshot_id"], snap_b);
                    assert_eq!(page["exact_path"], path);
                    let rows = page["references"].as_array().unwrap();
                    if first_page {
                        assert!(page["work"]["sqlite_vm_steps"].is_u64());
                        let direct =
                            http_get(port_b, &exact_uri(&snap_b, symbol, path, origin, 500, None));
                        assert_eq!(direct.0, 200, "{}", direct.1);
                        let library_rows =
                            library_exact_rows(searcher.store(), &snap_b, symbol, origin, path);
                        let direct_rows = direct.1["references"].as_array().unwrap();
                        assert_eq!(direct_rows.len(), library_rows.len(), "{path}");
                        for (row, lib) in direct_rows.iter().zip(library_rows.iter()) {
                            assert_eq!(row["path"], lib.path);
                            assert_eq!(row["start_byte"], lib.start_byte);
                            assert_eq!(row["end_byte"], lib.end_byte);
                            assert_eq!(row["target_symbol_id"], json!(lib.target_symbol_id));
                            assert_eq!(row["origins"], json!(lib.origins));
                            assert_eq!(row["evidence_partial"], lib.evidence_partial);
                            assert_eq!(
                                row["evidence"].as_array().unwrap().len(),
                                lib.evidence.len()
                            );
                        }
                        first_page = false;
                    }
                    got.extend(rows.iter().cloned());
                    if page["terminal"] == true {
                        assert!(page["next_cursor"].is_null(), "{page}");
                        assert_eq!(page["complete"], true, "{page}");
                        break;
                    }
                    cursor = Some(
                        page["next_cursor"]
                            .as_str()
                            .unwrap_or_else(|| panic!("missing exact cursor: {page}"))
                            .to_string(),
                    );
                }
                assert_eq!(
                    serde_json::to_string(&got).unwrap(),
                    serde_json::to_string(&expected).unwrap(),
                    "real TCP oracle mismatch symbol={symbol} origin={origin:?} path={path}"
                );
            }
            if symbol == sym_l1_fallback {
                assert_eq!(
                    old_rows
                        .iter()
                        .filter(|r| r["path"] == "src/l1_fallback.c")
                        .count(),
                    lib_rows.len()
                );
            }
        }
    }
    // Alias, literal CJK/space/+/% path, rename isolation, prefix and NFC/NFD.
    let alias = http_get(
        port_b,
        &exact_uri(&snap_b, sym_alias, "src/alias.c", None, 100, None),
    );
    assert_eq!(alias.0, 200, "{}", alias.1);
    assert!(
        !alias.1["references"].as_array().unwrap().is_empty(),
        "L1 alias identity must expose overlapping SCIP occurrences: {}",
        alias.1
    );
    assert!(alias.1["references"][0]["evidence"][0].is_object());
    let mut hit_paths: Vec<&str> = vec![
        "src/a.c.extra.c",
        "src/中文 空格+100%.c",
        "src/Case.c",
        "src/rename_new.c",
        "src/alias.c",
    ];
    hit_paths.extend(cafe_paths.iter().map(String::as_str));
    for path in hit_paths {
        let sym = if path == "src/rename_new.c" {
            sym_old_fn
        } else {
            target_symbol_on_path(searcher.store(), path)
        };
        let (status, page) = http_get(port_b, &exact_uri(&snap_b, sym, path, None, 100, None));
        assert_eq!(status, 200, "{path}: {page}");
        assert!(
            !page["references"].as_array().unwrap().is_empty(),
            "{path} must return its real occurrences: {page}"
        );
    }
    let mut miss_paths: Vec<(&str, i64)> = vec![
        ("src/rename_old.c", sym_old_fn),
        (
            "src/case.c",
            target_symbol_on_path(searcher.store(), "src/Case.c"),
        ),
        ("src/a", sym_a),
        ("src/missing.c", sym_a),
    ];
    miss_paths.extend(cafe_aliases.iter().map(|p| (p.as_str(), sym_a)));
    for (path, sym) in miss_paths {
        let (status, page) = http_get(port_b, &exact_uri(&snap_b, sym, path, None, 100, None));
        assert_eq!(status, 200, "{path}: {page}");
        assert!(
            page["references"].as_array().unwrap().is_empty(),
            "{path} must not match by prefix/case/rename/normalization: {page}"
        );
    }
    // L1 fallback visible for explicit A and hidden default on L1-only file.
    let fallback = http_get(
        port_b,
        &exact_uri(
            &snap_b,
            sym_l1_fallback,
            "src/l1_fallback.c",
            Some("ctx-a"),
            10,
            None,
        ),
    );
    assert_eq!(fallback.0, 200, "{}", fallback.1);
    assert_eq!(fallback.1["references"][0]["origins"], json!(["l1"]));
    // Real partial occurrence: terminal enumeration complete but evidence partial.
    let partial = http_get(
        port_b,
        &exact_uri(
            &snap_b,
            partial_symbol_id,
            "src/partial.c",
            Some("ctx-a"),
            10,
            None,
        ),
    );
    assert_eq!(partial.0, 200, "{}", partial.1);
    assert_eq!(partial.1["terminal"], true, "{}", partial.1);
    assert_eq!(partial.1["complete"], true, "{}", partial.1);
    assert!(partial.1["next_cursor"].is_null());
    assert_eq!(partial.1["evidence_budget_reached"], true, "{}", partial.1);
    assert_eq!(partial.1["evidence_complete"], false, "{}", partial.1);
    assert_eq!(partial.1["references"][0]["evidence_partial"], true);
    assert_eq!(partial.1["references"][0]["primary_is_final"], false);

    // Dirty worktree after indexing must not change the pinned snapshot answer.
    let dirty_uri = exact_uri(&snap_b, sym_a, "src/a.c", None, 100, None);
    let before_dirty = http_get(port_b, &dirty_uri);
    write(
        &corpus,
        "src/a.c",
        "// dirty after indexing\nint changed(void) { return 9; }\n",
    );
    let after_dirty = http_get(port_b, &dirty_uri);
    assert_eq!(before_dirty.0, 200);
    assert_eq!(
        serde_json::to_string(&before_dirty.1).unwrap(),
        serde_json::to_string(&after_dirty.1).unwrap(),
        "pinned HTTP must not read live worktree"
    );

    // Cursor isolation, cross conditions/pins, malformed/encoding, HEAD.
    let first = http_get(port_b, &exact_uri(&snap_b, sym_a, "src/a.c", None, 1, None));
    assert_eq!(first.0, 200, "{}", first.1);
    let exact_cursor = first.1["next_cursor"].as_str().unwrap().to_string();
    let old_cursor = {
        let (status, old) = http_get(
            port_b,
            &format!("/api/v1/refs?snapshot_id={snap_b}&symbol_id={sym_a}&limit=1"),
        );
        assert_eq!(status, 200, "{old}");
        old["next_cursor"].as_str().unwrap().to_string()
    };
    for (label, uri, want_status) in [
        (
            "old cursor in exact mode",
            exact_uri(&snap_b, sym_a, "src/a.c", None, 1, Some(&old_cursor)),
            400,
        ),
        (
            "exact cursor in old mode",
            format!(
                "/api/v1/refs?snapshot_id={snap_b}&symbol_id={sym_a}&limit=1&cursor={}",
                query_encode(&exact_cursor)
            ),
            400,
        ),
        (
            "exact cursor cross path",
            exact_uri(&snap_b, sym_a, "src/a.c.extra.c", None, 1, Some(&exact_cursor)),
            400,
        ),
        (
            "exact cursor cross symbol",
            exact_uri(&snap_b, sym_l1_a, "src/a.c", None, 1, Some(&exact_cursor)),
            400,
        ),
        (
            "exact cursor cross origin",
            exact_uri(&snap_b, sym_a, "src/a.c", Some("ctx-a"), 1, Some(&exact_cursor)),
            400,
        ),
        (
            "wrong pin",
            exact_uri(&snap_a, sym_a, "src/a.c", None, 1, None),
            409,
        ),
        (
            "malformed percent",
            format!(
                "/api/v1/refs?snapshot_id={snap_b}&symbol_id={sym_a}&exact_path=src/a.c%ZZ"
            ),
            400,
        ),
        (
            "invalid utf8",
            format!(
                "/api/v1/refs?snapshot_id={snap_b}&symbol_id={sym_a}&exact_path=src/a.c%FF"
            ),
            400,
        ),
        (
            "duplicate exact_path",
            format!(
                "/api/v1/refs?snapshot_id={snap_b}&symbol_id={sym_a}&exact_path=src%2Fa.c&exact_path=src%2Fa.c"
            ),
            400,
        ),
        (
            "offset conflict",
            format!(
                "/api/v1/refs?snapshot_id={snap_b}&symbol_id={sym_a}&offset=1&exact_path=src%2Fa.c"
            ),
            400,
        ),
    ] {
        let (status, body) = http_get(port_b, &uri);
        assert_eq!(status, want_status, "{label}: {body}");
        assert_eq!(body["code"], if want_status == 409 { "snapshot_mismatch" } else { "bad_request" }, "{label}: {body}");
    }
    // Cross-pin cursor: cursor minted on B presented to A (with A's pin).
    let server_a_cross = http_get(
        port_a,
        &exact_uri(&snap_a, sym_a, "src/a.c", None, 1, Some(&exact_cursor)),
    );
    assert_eq!(
        server_a_cross.0, 409,
        "cross-pin cursor must be typed conflict: {}",
        server_a_cross.1
    );
    assert_eq!(server_a_cross.1["code"], "snapshot_mismatch");

    // HEAD is 405 + Allow: GET, empty body, no query side effects.
    let head_uri = exact_uri(&snap_b, sym_a, "src/a.c", None, 2, None);
    let head = http_request_raw(port_b, "HEAD", &head_uri).unwrap();
    assert_eq!(head.status, 405, "{}", String::from_utf8_lossy(&head.body));
    assert_eq!(head.header("allow"), Some("GET"));
    assert!(head.body.is_empty());
    let head_invalid = http_request_raw(
        port_b,
        "HEAD",
        "/api/v1/refs?symbol_id=bad&exact_path=../bad",
    )
    .unwrap();
    assert_eq!(head_invalid.status, 405);
    assert_eq!(head_invalid.header("allow"), Some("GET"));
    assert!(head_invalid.body.is_empty());

    // Literal plus/space/%/CJK through real TCP.
    let literal_sym = target_symbol_on_path(searcher.store(), "src/中文 空格+100%.c");
    let literal = http_get(
        port_b,
        &format!(
            "/api/v1/refs?snapshot_id={snap_b}&symbol_id={literal_sym}&exact_path=src%2F%E4%B8%AD%E6%96%87+%E7%A9%BA%E6%A0%BC%2B100%25.c"
        ),
    );
    assert_eq!(literal.0, 200, "{}", literal.1);
    assert_eq!(literal.1["exact_path"], "src/中文 空格+100%.c");
    assert!(!literal.1["references"].as_array().unwrap().is_empty());

    // Old format-22 missing origin posting table: exact origin is typed 409
    // unavailable with rebuild guidance; default exact and legacy unfiltered
    // queries keep working (no implicit rebuild).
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
    let legacy_exact = http_get(
        port_c,
        &exact_uri(&snap_c, sym_a, "src/a.c", Some("ctx-a"), 10, None),
    );
    assert_eq!(legacy_exact.0, 409, "{}", legacy_exact.1);
    assert_eq!(legacy_exact.1["code"], "refs_exact_path_unavailable");
    let msg = legacy_exact.1["error"].as_str().unwrap();
    assert!(msg.contains("ref_origin_occurrence_keys"), "{msg}");
    assert!(msg.contains("rebuild"), "{msg}");
    let default_exact = http_get(
        port_c,
        &exact_uri(&snap_c, sym_a, "src/a.c", None, 10, None),
    );
    assert_eq!(default_exact.0, 200, "{}", default_exact.1);
    let legacy_old = http_get(
        port_c,
        &format!("/api/v1/refs?snapshot_id={snap_c}&symbol_id={sym_a}&origin=ctx-a&limit=10"),
    );
    assert_eq!(legacy_old.0, 200, "{}", legacy_old.1);
    drop(server_c);
}
