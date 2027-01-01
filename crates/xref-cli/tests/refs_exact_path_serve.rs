//! Real TCP `xref serve` + real Git A/B + two-origin SCIP fixture tests for
//! opt-in exact_path refs filtering (#143).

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

fn http_post(port: u16, path: &str, body: &Value) -> (u16, Value) {
    let bytes = serde_json::to_vec(body).unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    );
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(&bytes).unwrap();
    stream.flush().unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let header_end = find_subsequence(&raw, b"\r\n\r\n").unwrap();
    let headers_text = String::from_utf8_lossy(&raw[..header_end]).to_string();
    let status = headers_text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap();
    let mut chunked = false;
    let mut content_length = None;
    for line in headers_text.lines().skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim().to_string();
            if name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
            if name == "content-length" {
                content_length = value.parse::<usize>().ok();
            }
        }
    }
    let mut response = raw[header_end + 4..].to_vec();
    if chunked {
        response = decode_chunked(&response).unwrap();
    } else if let Some(length) = content_length {
        response.truncate(length.min(response.len()));
    }
    let value = serde_json::from_slice(&response).unwrap_or(Value::Null);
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

// ---------------------------------------------------------------------------
// #148 MCP stdio exact_path adapter acceptance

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

    fn send_raw_expect_response(&mut self, line: &str) {
        self.send_raw_bytes_expect_response(line.as_bytes());
    }

    fn send_raw_bytes_expect_response(&mut self, bytes: &[u8]) {
        self.expected_responses += 1;
        let stdin = self.stdin.as_mut().expect("mcp stdin open");
        stdin.write_all(bytes).expect("write MCP request");
        stdin.write_all(b"\n").expect("write MCP request newline");
        stdin.flush().expect("flush MCP request");
    }

    fn read_line(&mut self) -> String {
        let line = self
            .rx
            .recv_timeout(Duration::from_secs(15))
            .expect("timed out waiting for MCP stdout response");
        self.seen.push(line.clone());
        line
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
        self.send_raw_expect_response(&serde_json::to_string(&message).unwrap());
        let line = self.read_line();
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
                "clientInfo": {"name": "mcp-refs-exact-path-test", "version": "1.0"}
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
        let mut status = None;
        while Instant::now() < deadline {
            if let Some(child) = self.child.as_mut() {
                if let Ok(Some(exited)) = child.try_wait() {
                    status = Some(exited);
                    break;
                }
            }
            thread::sleep(Duration::from_millis(25));
        }
        if status.is_none() {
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
            assert_eq!(
                value["jsonrpc"], "2.0",
                "stdout line is not JSON-RPC: {line}"
            );
            assert!(
                value.get("result").is_some() || value.get("error").is_some(),
                "stdout JSON is not a JSON-RPC response: {line}"
            );
        }
        assert_eq!(
            self.seen.len(),
            self.expected_responses,
            "stdout response count mismatch; stdout lines: {:?}",
            self.seen
        );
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
                        let headers = String::from_utf8_lossy(&raw[..header_end]).to_string();
                        let content_length = headers
                            .lines()
                            .skip(1)
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                if name.trim().eq_ignore_ascii_case("content-length") {
                                    value.trim().parse::<usize>().ok()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(0);
                        let total = header_end + 4 + content_length;
                        while raw.len() < total {
                            match client.read(&mut buf) {
                                Ok(0) => break,
                                Ok(n) => raw.extend_from_slice(&buf[..n]),
                                Err(_) => break,
                            }
                        }
                        thread_requests
                            .lock()
                            .unwrap()
                            .push(String::from_utf8_lossy(&raw).to_string());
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
                        let forwarded = &raw[..total.min(raw.len())];
                        if upstream.write_all(forwarded).is_err() || upstream.flush().is_err() {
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

    fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for RecordingProxy {
    fn drop(&mut self) {
        self.stop();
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

fn parse_captured_post(raw: &str) -> (String, String, Value) {
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw, ""));
    let request_line = head.lines().next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();
    let payload = serde_json::from_str::<Value>(body)
        .unwrap_or_else(|error| panic!("captured POST body is not JSON: {error}: {body:?}"));
    (method, target, payload)
}

fn assert_no_backend_requests(proxy: &RecordingProxy) {
    let requests = proxy.take_requests();
    assert!(
        requests.is_empty(),
        "locally rejected call must not open a backend request: {requests:?}"
    );
}

fn assert_mcp_text_matches_structured(result: &Value) {
    let content = result["content"].as_array().unwrap();
    assert_eq!(content.len(), 1, "{result}");
    assert_eq!(content[0]["type"], "text");
    let text_json: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text_json, result["structuredContent"]);
}

fn assert_mcp_http_error_parity(
    result: &Value,
    direct_status: u16,
    direct: &Value,
    expected_code: &str,
) {
    assert_eq!(result["isError"], true, "{result}");
    assert_eq!(
        result["structuredContent"], *direct,
        "MCP error envelope must equal direct HTTP oracle"
    );
    assert!(result["structuredContent"].get("response").is_none());
    assert_eq!(result["structuredContent"]["code"], expected_code);
    assert_eq!(result["_meta"]["http_status"], direct_status);
    assert_mcp_text_matches_structured(result);
}

fn assert_mcp_http_success_parity(
    result: &Value,
    direct: &Value,
    pin: &str,
    exact_path: Option<&str>,
) {
    assert_eq!(result["isError"], false, "{result}");
    assert_mcp_text_matches_structured(result);
    let structured = &result["structuredContent"];
    assert_eq!(structured["snapshot_id"], pin);
    assert_eq!(
        structured["provenance"],
        json!({"endpoint": "/api/v1/refs", "snapshot_id": pin})
    );
    assert_eq!(structured["response"], *direct);
    let requested = &structured["requested"];
    let limits = &structured["limits"];
    if let Some(path) = exact_path {
        assert_eq!(requested["exact_path"], path);
        assert_eq!(requested["offset"], Value::Null);
        assert_eq!(limits["terminal"], direct["terminal"]);
        assert_eq!(limits["complete"], direct["complete"]);
        assert_eq!(limits["truncated"], !direct["complete"].as_bool().unwrap());
        assert_eq!(limits["next_cursor"], direct["next_cursor"]);
        assert_eq!(limits["next_offset"], Value::Null);
        assert_eq!(limits["evidence_complete"], direct["evidence_complete"]);
        assert_eq!(
            limits["evidence_budget_reached"],
            direct["evidence_budget_reached"]
        );
        assert_eq!(limits["partial_reason"], direct["partial_reason"]);
        assert_eq!(
            limits["returned_references"],
            direct["references"].as_array().unwrap().len()
        );
    } else {
        assert!(requested.get("exact_path").is_none());
        assert!(limits.get("terminal").is_none());
        assert_eq!(limits["complete"], direct["complete"]);
        assert_eq!(limits["truncated"], !direct["complete"].as_bool().unwrap());
        assert_eq!(limits["next_cursor"], direct["next_cursor"]);
        assert_eq!(limits["next_offset"], direct["next_offset"]);
        assert_eq!(limits["evidence_complete"], direct["evidence_complete"]);
        assert_eq!(
            limits["evidence_budget_reached"],
            direct["evidence_budget_reached"]
        );
        assert_eq!(limits["partial_reason"], direct["partial_reason"]);
    }
}

#[allow(clippy::too_many_arguments)]
fn mcp_exact_call_direct(
    client: &mut McpClient,
    proxy: &RecordingProxy,
    port: u16,
    snapshot: &str,
    symbol_id: i64,
    exact_path: &str,
    origin: Option<&str>,
    limit: Option<usize>,
    cursor: Option<&str>,
) -> Value {
    let mut args = json!({
        "snapshot_id": snapshot,
        "symbol_id": symbol_id,
        "exact_path": exact_path,
    });
    if let Some(origin) = origin {
        args["origin"] = json!(origin);
    }
    if let Some(limit) = limit {
        args["limit"] = json!(limit);
    }
    if let Some(cursor) = cursor {
        args["cursor"] = json!(cursor);
    }
    let result = client.call_tool("openxref_refs", args);
    let requests = proxy.take_requests();
    assert_eq!(
        requests.len(),
        1,
        "expected one backend request: {requests:?}"
    );
    let (method, path, pairs) = parse_captured_get(&requests[0]);
    assert_eq!(method, "GET");
    assert_eq!(path, "/api/v1/refs");
    assert_eq!(query_value(&pairs, "snapshot_id"), Some(snapshot));
    assert_eq!(
        query_value(&pairs, "symbol_id"),
        Some(symbol_id.to_string().as_str())
    );
    assert_eq!(query_value(&pairs, "exact_path"), Some(exact_path));
    assert_eq!(query_value(&pairs, "origin"), origin);
    assert_eq!(query_value(&pairs, "cursor"), cursor);
    assert_eq!(query_value(&pairs, "offset"), None);
    if let Some(limit) = limit {
        assert_eq!(
            query_value(&pairs, "limit"),
            Some(limit.to_string().as_str())
        );
    }
    let uri = exact_uri(
        snapshot,
        symbol_id,
        exact_path,
        origin,
        limit.unwrap_or(100),
        cursor,
    );
    let (status, direct) = http_get(port, &uri);
    assert_eq!(status, 200, "{uri}: {direct}");
    assert_mcp_http_success_parity(&result["result"], &direct, snapshot, Some(exact_path));
    result
}

#[test]
fn mcp_stdio_refs_exact_path_literal_pages_origins_partial_cursors_schema_and_legacy() {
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
    write(
        &corpus,
        "src/big.c",
        &format!(
            "{big_comment}\nint big_use1(void) {{ return foo(); }}\nint big_use2(void) {{ return foo(); }}\n"
        ),
    );
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation A"]);
    build_index(&IndexOptions::new(&corpus, &idx_a)).unwrap();

    write(
        &corpus,
        "src/foo_def.c",
        "#include \"../include/foo.h\"\nint foo(void) { return 1; }\n",
    );
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation B"]);
    build_index(&IndexOptions::new(&corpus, &idx_b)).unwrap();

    // Two SCIP origins on generation B: ctx-a covers a.c + partial.c; ctx-b
    // contributes one overlapping occurrence on a.c. l1_fallback.c stays
    // L1-only so explicit origin ctx-a observes L1 fallback.
    let scip_foo = "cxx . src/a.c/ foo#";
    let doc_a = call_foo_occurrences(call_a, scip_foo, true);
    let doc_partial = foo_occurrences(partial_content, scip_foo, true);
    make_scip(
        &corpus,
        &scip_dir,
        &idx_b,
        "ctx-a",
        &[("src/a.c", doc_a.clone()), ("src/partial.c", doc_partial)],
    );
    make_scip(
        &corpus,
        &scip_dir,
        &idx_b,
        "ctx-b",
        &[("src/a.c", vec![doc_a[1]])],
    );

    // Inject >512 extra evidence targets into src/partial.c occurrence to
    // exercise real partial returned-row evidence (terminal=true vs
    // evidence_complete=false).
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
    let actual_cafe_paths = {
        let store = Searcher::open(&corpus, &idx_b).unwrap();
        let store = store.store();
        vec![
            store
                .conn()
                .query_row(
                    "SELECT path FROM files WHERE path LIKE 'src/nfc/%' LIMIT 1",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .unwrap(),
            store
                .conn()
                .query_row(
                    "SELECT path FROM files WHERE path LIKE 'src/nfd/%' LIMIT 1",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .unwrap(),
            store
                .conn()
                .query_row(
                    "SELECT path FROM files WHERE path LIKE 'src/中文%' LIMIT 1",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .unwrap(),
        ]
    };
    let cafe_alias_nfc = "src/nfc/cafe\u{0301}.c";
    let cafe_alias_nfd = "src/nfd/caf\u{00e9}.c";

    let binary = env!("CARGO_BIN_EXE_xref");
    let port_b = free_port();
    let server_b = start_server(binary, &corpus, &idx_b, port_b);
    let snap_b = snapshot_of(port_b);
    let port_a = free_port();
    let server_a = start_server(binary, &corpus, &idx_a, port_a);
    let snap_a = snapshot_of(port_a);
    assert_ne!(snap_a, snap_b);
    drop(searcher);

    let proxy_b = RecordingProxy::start(port_b);
    let proxy_a = RecordingProxy::start(port_a);
    let mut client_b = McpClient::start(binary, &proxy_b.url());
    let mut client_a = McpClient::start(binary, &proxy_a.url());
    let init_b = client_b.init();
    let init_a = client_a.init();
    assert_eq!(init_b["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(init_a["result"]["protocolVersion"], "2025-03-26");
    assert_no_backend_requests(&proxy_b);
    assert_no_backend_requests(&proxy_a);

    // Tool schema compatibility: seven tools, old required unchanged, new
    // optional literal exact_path property with strict documentation.
    let listed = client_b.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 27);
    let refs_tool = tools
        .iter()
        .find(|tool| tool["name"] == "openxref_refs")
        .expect("openxref_refs tool");
    assert_eq!(
        refs_tool["inputSchema"]["required"],
        json!(["snapshot_id", "symbol_id"])
    );
    assert_eq!(refs_tool["inputSchema"]["additionalProperties"], false);
    let exact_prop = &refs_tool["inputSchema"]["properties"]["exact_path"];
    assert_eq!(exact_prop["type"], "string");
    assert_eq!(exact_prop["minLength"], 1);
    assert_eq!(exact_prop["maxLength"], 4096);
    let exact_desc = exact_prop["description"].as_str().unwrap();
    for needle in [
        "literal",
        "never trimmed",
        "case-folded",
        "Unicode-normalized",
        "decoded",
        "typed bad_request",
        "at most one fixed loopback GET",
        "terminal/complete",
        "evidence_complete",
        "refs_exact_path_unavailable",
    ] {
        assert!(exact_desc.contains(needle), "{needle}: {exact_desc}");
    }
    let tool_desc = refs_tool["description"].as_str().unwrap();
    for needle in [
        "exact_path",
        "offset",
        "refs_exact_path_unavailable",
        "evidence_complete",
        "Legacy mode",
    ] {
        assert!(tool_desc.contains(needle), "{needle}: {tool_desc}");
    }
    assert_no_backend_requests(&proxy_b);

    // Positive literal paths for one L1 symbol covering prefix siblings,
    // space/+/%/CJK, portable NFC/NFD dirs, case and empty misses.
    let exact_paths = [
        "src/pair.c".to_string(),
        "src/pair.c.extra.c".to_string(),
        actual_cafe_paths[0].clone(),
        actual_cafe_paths[1].clone(),
        actual_cafe_paths[2].clone(),
        "src/Case.c".to_string(),
    ];
    for path in &exact_paths {
        let result = mcp_exact_call_direct(
            &mut client_b,
            &proxy_b,
            port_b,
            &snap_b,
            l1_foo,
            path,
            None,
            None,
            None,
        );
        let response = &result["result"]["structuredContent"]["response"];
        match path.as_str() {
            "src/pair.c" => assert_eq!(response["references"].as_array().unwrap().len(), 2),
            "src/pair.c.extra.c" => {
                assert_eq!(response["references"].as_array().unwrap().len(), 1)
            }
            p if p == actual_cafe_paths[2] => {
                assert_eq!(response["references"].as_array().unwrap().len(), 1)
            }
            p if p == actual_cafe_paths[0] || p == actual_cafe_paths[1] => {
                assert_eq!(response["references"].as_array().unwrap().len(), 1)
            }
            _ => assert_eq!(response["references"].as_array().unwrap().len(), 1),
        }
    }
    // The captured literal space/+/% request must be encoded once and carry
    // the exact raw path through single percent decoding.
    let ws_path = actual_cafe_paths[2].as_str();
    let raw_proxy = RecordingProxy::start(port_b);
    let mut raw_client = McpClient::start(binary, &raw_proxy.url());
    raw_client.init();
    let raw_call = raw_client.call_tool(
        "openxref_refs",
        json!({"snapshot_id": snap_b, "symbol_id": l1_foo, "exact_path": ws_path}),
    );
    assert_eq!(raw_call["result"]["isError"], false);
    let reqs = raw_proxy.take_requests();
    assert_eq!(reqs.len(), 1);
    assert!(reqs[0].starts_with("GET /api/v1/refs?"));
    assert!(reqs[0].contains("exact_path="));
    assert!(!reqs[0].contains("offset="));
    let (_, _, raw_pairs) = parse_captured_get(&reqs[0]);
    assert_eq!(query_value(&raw_pairs, "exact_path"), Some(ws_path));
    assert!(reqs[0].contains("%20"));
    assert!(reqs[0].contains("%2B"));
    assert!(reqs[0].contains("%25"));
    let (_, raw_client_stderr) = raw_client.finish();
    assert!(raw_client_stderr.is_empty(), "{raw_client_stderr}");

    // Normalization/case/prefix misses are literal empty terminals, never
    // fallback or normalized matches.
    for miss in [
        "src/case.c".to_string(),
        "src/a".to_string(),
        "src/missing.c".to_string(),
        cafe_alias_nfc.to_string(),
        cafe_alias_nfd.to_string(),
    ] {
        let result = mcp_exact_call_direct(
            &mut client_b,
            &proxy_b,
            port_b,
            &snap_b,
            l1_foo,
            &miss,
            None,
            None,
            None,
        );
        let response = &result["result"]["structuredContent"]["response"];
        assert_eq!(response["references"], json!([]), "{miss}");
        assert_eq!(response["terminal"], true, "{miss}");
        assert_eq!(response["complete"], true, "{miss}");
        assert_eq!(response["next_cursor"], Value::Null, "{miss}");
    }
    // Leading/trailing space is not trimmed: " src/pair.c" must not match pair.c.
    let space_miss = mcp_exact_call_direct(
        &mut client_b,
        &proxy_b,
        port_b,
        &snap_b,
        l1_foo,
        " src/pair.c",
        None,
        None,
        None,
    );
    assert_eq!(
        space_miss["result"]["structuredContent"]["response"]["references"],
        json!([])
    );

    // >200 two-page terminal path: 205 references in src/many.c with limit 200.
    let page_one = mcp_exact_call_direct(
        &mut client_b,
        &proxy_b,
        port_b,
        &snap_b,
        l1_foo,
        "src/many.c",
        None,
        Some(200),
        None,
    );
    let s1 = &page_one["result"]["structuredContent"];
    assert_eq!(s1["response"]["references"].as_array().unwrap().len(), 200);
    assert_eq!(s1["response"]["terminal"], false);
    assert_eq!(s1["response"]["complete"], false);
    assert_eq!(s1["limits"]["terminal"], false);
    assert_eq!(s1["limits"]["complete"], false);
    assert_eq!(s1["limits"]["truncated"], true);
    assert_eq!(s1["limits"]["next_offset"], Value::Null);
    let exact_cursor = s1["response"]["next_cursor"].as_str().unwrap().to_string();
    let page_two = mcp_exact_call_direct(
        &mut client_b,
        &proxy_b,
        port_b,
        &snap_b,
        l1_foo,
        "src/many.c",
        None,
        Some(200),
        Some(&exact_cursor),
    );
    let s2 = &page_two["result"]["structuredContent"];
    let rows2 = s2["response"]["references"].as_array().unwrap();
    assert_eq!(rows2.len(), 5);
    assert_eq!(s2["response"]["terminal"], true);
    assert_eq!(s2["response"]["complete"], true);
    assert_eq!(s2["response"]["next_cursor"], Value::Null);
    assert_eq!(s2["limits"]["terminal"], true);
    assert_eq!(s2["limits"]["complete"], true);
    assert_eq!(s2["limits"]["truncated"], false);
    let rows1 = s1["response"]["references"].as_array().unwrap();
    let mut keys = std::collections::BTreeSet::new();
    for row in rows1.iter().chain(rows2.iter()) {
        let key = format!("{}:{}-{}", row["path"], row["start_byte"], row["end_byte"]);
        assert!(keys.insert(key), "duplicate exact path row");
        assert_eq!(row["path"], "src/many.c");
    }
    assert_eq!(keys.len(), 205);

    // Explicit origins and default origin on real SCIP symbol + L1 fallback.
    for origin in [None, Some("ctx-a"), Some("ctx-b")] {
        let path = "src/a.c";
        let result = mcp_exact_call_direct(
            &mut client_b,
            &proxy_b,
            port_b,
            &snap_b,
            scip_symbol,
            path,
            origin,
            None,
            None,
        );
        let response = &result["result"]["structuredContent"]["response"];
        assert!(
            !response["references"].as_array().unwrap().is_empty(),
            "origin {origin:?} must return real SCIP rows"
        );
    }
    let fallback = mcp_exact_call_direct(
        &mut client_b,
        &proxy_b,
        port_b,
        &snap_b,
        l1_fallback,
        "src/l1_fallback.c",
        Some("ctx-a"),
        Some(10),
        None,
    );
    let fallback_response = &fallback["result"]["structuredContent"]["response"];
    assert_eq!(fallback_response["references"][0]["origins"], json!(["l1"]));
    assert_eq!(
        fallback["result"]["structuredContent"]["requested"]["origin"],
        "ctx-a"
    );

    // Partial returned-row evidence vs terminal occurrence enumeration.
    let partial = mcp_exact_call_direct(
        &mut client_b,
        &proxy_b,
        port_b,
        &snap_b,
        partial_symbol_id,
        "src/partial.c",
        Some("ctx-a"),
        Some(10),
        None,
    );
    let ps = &partial["result"]["structuredContent"];
    assert_eq!(ps["response"]["terminal"], true);
    assert_eq!(ps["response"]["complete"], true);
    assert_eq!(ps["limits"]["terminal"], true);
    assert_eq!(ps["limits"]["complete"], true);
    assert_eq!(ps["limits"]["next_cursor"], Value::Null);
    assert_eq!(ps["limits"]["evidence_budget_reached"], true);
    assert_eq!(ps["limits"]["evidence_complete"], false);
    assert_eq!(ps["response"]["references"][0]["evidence_partial"], true);
    assert_eq!(ps["response"]["references"][0]["primary_is_final"], false);

    // Legacy mode is untouched and still has real cursor continuation.
    let old_page1 = client_b.call_tool(
        "openxref_refs",
        json!({"snapshot_id": snap_b, "symbol_id": l1_foo, "limit": 20}),
    );
    let old_requests = proxy_b.take_requests();
    assert_eq!(old_requests.len(), 1, "{old_requests:?}");
    let (m, p, pairs) = parse_captured_get(&old_requests[0]);
    assert_eq!(m, "GET");
    assert_eq!(p, "/api/v1/refs");
    assert_eq!(query_value(&pairs, "exact_path"), None);
    assert_eq!(query_value(&pairs, "offset"), None);
    assert_eq!(query_value(&pairs, "limit"), Some("20"));
    let (status, old_direct1) = http_get(
        port_b,
        &format!("/api/v1/refs?snapshot_id={snap_b}&symbol_id={l1_foo}&limit=20"),
    );
    assert_eq!(status, 200);
    assert_mcp_http_success_parity(&old_page1["result"], &old_direct1, &snap_b, None);
    let old_requested = &old_page1["result"]["structuredContent"]["requested"];
    assert_eq!(
        old_requested,
        &json!({
            "symbol_id": l1_foo,
            "limit": 20,
            "offset": null,
            "cursor": null,
            "origin": null,
        })
    );
    let old_cursor = old_direct1["next_cursor"].as_str().unwrap().to_string();
    let old_page2 = client_b.call_tool(
        "openxref_refs",
        json!({
            "snapshot_id": snap_b,
            "symbol_id": l1_foo,
            "limit": 20,
            "cursor": old_cursor
        }),
    );
    let old_requests2 = proxy_b.take_requests();
    assert_eq!(old_requests2.len(), 1);
    let (_, _, pairs2) = parse_captured_get(&old_requests2[0]);
    assert_eq!(query_value(&pairs2, "cursor"), Some(old_cursor.as_str()));
    assert_eq!(query_value(&pairs2, "exact_path"), None);
    let (status, old_direct2) = http_get(
        port_b,
        &format!(
            "/api/v1/refs?snapshot_id={snap_b}&symbol_id={l1_foo}&limit=20&cursor={}",
            query_encode(&old_cursor)
        ),
    );
    assert_eq!(status, 200);
    assert_mcp_http_success_parity(&old_page2["result"], &old_direct2, &snap_b, None);

    // Cursor ownership/isolation negatives: cross path/origin/symbol,
    // old-in-exact and exact-in-old, wrong pin, malformed/empty/overlong/invalid
    // local paths, null/type/offset local rejects, and limit strict rejection.
    let exact_path = "src/many.c";
    let cross_cases = [
        ("cross path", "src/pair.c", None, l1_foo),
        ("cross origin", exact_path, Some("l1"), l1_foo),
        ("cross symbol", exact_path, None, l1_fallback),
    ];
    for (label, path, origin, symbol) in cross_cases {
        let mut args = json!({
            "snapshot_id": snap_b,
            "symbol_id": symbol,
            "exact_path": path,
            "limit": 20,
            "cursor": exact_cursor,
        });
        if let Some(origin) = origin {
            args["origin"] = json!(origin);
        }
        let result = client_b.call_tool("openxref_refs", args);
        let requests = proxy_b.take_requests();
        assert_eq!(requests.len(), 1, "{label}: {requests:?}");
        let (method, req_path, pairs) = parse_captured_get(&requests[0]);
        assert_eq!(method, "GET");
        assert_eq!(req_path, "/api/v1/refs");
        assert_eq!(query_value(&pairs, "exact_path"), Some(path));
        assert_eq!(query_value(&pairs, "offset"), None);
        let uri = exact_uri(&snap_b, symbol, path, origin, 20, Some(&exact_cursor));
        let (status, direct) = http_get(port_b, &uri);
        assert_eq!(status, 400, "{label}: {direct}");
        assert_mcp_http_error_parity(&result["result"], status, &direct, "bad_request");
    }
    // Old v1 cursor in exact mode.
    let old_cursor_in_exact = client_b.call_tool(
        "openxref_refs",
        json!({
            "snapshot_id": snap_b,
            "symbol_id": l1_foo,
            "exact_path": "src/pair.c",
            "limit": 2,
            "cursor": old_cursor
        }),
    );
    assert_eq!(proxy_b.take_requests().len(), 1);
    let old_in_exact_uri = exact_uri(&snap_b, l1_foo, "src/pair.c", None, 2, Some(&old_cursor));
    let (status, direct) = http_get(port_b, &old_in_exact_uri);
    assert_eq!(status, 400, "{direct}");
    assert_mcp_http_error_parity(
        &old_cursor_in_exact["result"],
        status,
        &direct,
        "bad_request",
    );
    // Exact v2 cursor in legacy mode.
    let exact_cursor_in_old = client_b.call_tool(
        "openxref_refs",
        json!({
            "snapshot_id": snap_b,
            "symbol_id": l1_foo,
            "limit": 2,
            "cursor": exact_cursor
        }),
    );
    assert_eq!(proxy_b.take_requests().len(), 1);
    let exact_in_old_uri = format!(
        "/api/v1/refs?snapshot_id={snap_b}&symbol_id={l1_foo}&limit=2&cursor={}",
        query_encode(&exact_cursor)
    );
    let (status, direct) = http_get(port_b, &exact_in_old_uri);
    assert_eq!(status, 400, "{direct}");
    assert_mcp_http_error_parity(
        &exact_cursor_in_old["result"],
        status,
        &direct,
        "bad_request",
    );
    // Wrong pin (A pin against B) typed 409 snapshot_mismatch + re-pin hint.
    let wrong_pin = client_b.call_tool(
        "openxref_refs",
        json!({
            "snapshot_id": snap_a,
            "symbol_id": l1_foo,
            "exact_path": "src/pair.c",
            "limit": 5
        }),
    );
    let requests = proxy_b.take_requests();
    assert_eq!(requests.len(), 1);
    let (_, _, pairs) = parse_captured_get(&requests[0]);
    assert_eq!(query_value(&pairs, "snapshot_id"), Some(snap_a.as_str()));
    assert_eq!(query_value(&pairs, "exact_path"), Some("src/pair.c"));
    let (status, direct) = http_get(
        port_b,
        &exact_uri(&snap_a, l1_foo, "src/pair.c", None, 5, None),
    );
    assert_eq!(status, 409, "{direct}");
    assert_mcp_http_error_parity(&wrong_pin["result"], status, &direct, "snapshot_mismatch");
    assert!(wrong_pin["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));
    // Cross-generation cursor: B's exact cursor against A's server/pin.
    let cross_gen = client_a.call_tool(
        "openxref_refs",
        json!({
            "snapshot_id": snap_a,
            "symbol_id": l1_foo,
            "exact_path": "src/many.c",
            "limit": 5,
            "cursor": exact_cursor
        }),
    );
    let requests_a = proxy_a.take_requests();
    assert_eq!(requests_a.len(), 1);
    let (_, _, pairs_a) = parse_captured_get(&requests_a[0]);
    assert_eq!(query_value(&pairs_a, "snapshot_id"), Some(snap_a.as_str()));
    assert_eq!(query_value(&pairs_a, "offset"), None);
    let (status_a, direct_a) = http_get(
        port_a,
        &exact_uri(&snap_a, l1_foo, "src/many.c", None, 5, Some(&exact_cursor)),
    );
    assert_eq!(status_a, 409, "{direct_a}");
    assert_mcp_http_error_parity(
        &cross_gen["result"],
        status_a,
        &direct_a,
        "snapshot_mismatch",
    );

    // Local validation rejects: zero backend requests, typed 400, same
    // message/code shape as HTTP where applicable.
    let local_bad_cases: Vec<(&str, Value)> = vec![
        (
            "empty",
            json!({"snapshot_id": snap_b, "symbol_id": l1_foo, "exact_path": ""}),
        ),
        (
            "null",
            json!({"snapshot_id": snap_b, "symbol_id": l1_foo, "exact_path": null}),
        ),
        (
            "number",
            json!({"snapshot_id": snap_b, "symbol_id": l1_foo, "exact_path": 7}),
        ),
        (
            "bool",
            json!({"snapshot_id": snap_b, "symbol_id": l1_foo, "exact_path": true}),
        ),
        (
            "array",
            json!({"snapshot_id": snap_b, "symbol_id": l1_foo, "exact_path": ["src/a.c"]}),
        ),
        (
            "offset conflict",
            json!({"snapshot_id": snap_b, "symbol_id": l1_foo, "exact_path": "src/pair.c", "offset": 1}),
        ),
        (
            "absolute",
            json!({"snapshot_id": snap_b, "symbol_id": l1_foo, "exact_path": "/abs.c"}),
        ),
        (
            "traversal",
            json!({"snapshot_id": snap_b, "symbol_id": l1_foo, "exact_path": "../escape.c"}),
        ),
        (
            "dot component",
            json!({"snapshot_id": snap_b, "symbol_id": l1_foo, "exact_path": "a/../b.c"}),
        ),
        (
            "empty component",
            json!({"snapshot_id": snap_b, "symbol_id": l1_foo, "exact_path": "a//b.c"}),
        ),
        (
            "backslash",
            json!({"snapshot_id": snap_b, "symbol_id": l1_foo, "exact_path": "a\\b.c"}),
        ),
        (
            "colon",
            json!({"snapshot_id": snap_b, "symbol_id": l1_foo, "exact_path": "a:b.c"}),
        ),
        (
            "nul",
            json!({"snapshot_id": snap_b, "symbol_id": l1_foo, "exact_path": "src/a.c\u{0000}"}),
        ),
        (
            "control",
            json!({"snapshot_id": snap_b, "symbol_id": l1_foo, "exact_path": "src/a\u{0001}.c"}),
        ),
        (
            "unknown arg",
            json!({"snapshot_id": snap_b, "symbol_id": l1_foo, "exact_path": "src/a.c", "extra": true}),
        ),
        (
            "missing pin",
            json!({"symbol_id": l1_foo, "exact_path": "src/a.c"}),
        ),
    ];
    for (label, args) in local_bad_cases {
        let result = client_b.call_tool("openxref_refs", args);
        assert_no_backend_requests(&proxy_b);
        assert_eq!(result["result"]["isError"], true, "{label}: {result}");
        assert_eq!(
            result["result"]["structuredContent"]["code"], "bad_request",
            "{label}: {result}"
        );
        assert_eq!(
            result["result"]["_meta"]["http_status"], 400,
            "{label}: {result}"
        );
        assert_mcp_text_matches_structured(&result["result"]);
    }
    // Non-UTF-8 raw stdin line is a protocol parse error (-32700), makes no
    // backend request, and keeps the stdio session usable for later calls.
    let mut bad_utf8_line = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":9999,\"method\":\"tools/call\",\"params\":{{\"name\":\"openxref_refs\",\"arguments\":{{\"snapshot_id\":\"{snap_b}\",\"symbol_id\":{l1_foo},\"exact_path\":\"src/a.c"
    )
    .into_bytes();
    bad_utf8_line.push(0xFF);
    bad_utf8_line.extend_from_slice(b"\"}}}}");
    client_b.send_raw_bytes_expect_response(&bad_utf8_line);
    let bad_utf8_response: Value = serde_json::from_str(&client_b.read_line()).unwrap();
    assert_eq!(bad_utf8_response["jsonrpc"], "2.0");
    assert_eq!(bad_utf8_response["error"]["code"], -32700);
    assert!(bad_utf8_response["id"].is_null());
    assert_no_backend_requests(&proxy_b);

    // Exact_path empty local error envelope equals direct HTTP bad_request.
    let empty_result = client_b.call_tool(
        "openxref_refs",
        json!({"snapshot_id": snap_b, "symbol_id": l1_foo, "exact_path": ""}),
    );
    let (status, direct_empty) = http_get(
        port_b,
        &format!("/api/v1/refs?snapshot_id={snap_b}&symbol_id={l1_foo}&exact_path="),
    );
    assert_eq!(status, 400);
    assert_mcp_http_error_parity(
        &empty_result["result"],
        status,
        &direct_empty,
        "bad_request",
    );
    assert_no_backend_requests(&proxy_b);
    // Offset conflict local error matches direct HTTP offset error.
    let offset_result = client_b.call_tool(
        "openxref_refs",
        json!({"snapshot_id": snap_b, "symbol_id": l1_foo, "exact_path": "src/pair.c", "offset": 1}),
    );
    let (status, direct_offset) = http_get(
        port_b,
        &format!(
            "/api/v1/refs?snapshot_id={snap_b}&symbol_id={l1_foo}&offset=1&exact_path={}",
            query_encode("src/pair.c")
        ),
    );
    assert_eq!(status, 400);
    assert_mcp_http_error_parity(
        &offset_result["result"],
        status,
        &direct_offset,
        "bad_request",
    );
    assert_no_backend_requests(&proxy_b);

    // Overlong 4097-byte path rejected locally; exact 4096-byte boundary
    // passes local validation, opens one backend GET and is a literal miss.
    let overlong = "a".repeat(4097);
    let overlong_result = client_b.call_tool(
        "openxref_refs",
        json!({"snapshot_id": snap_b, "symbol_id": l1_foo, "exact_path": overlong}),
    );
    assert_no_backend_requests(&proxy_b);
    assert_eq!(overlong_result["result"]["isError"], true);
    assert_eq!(
        overlong_result["result"]["structuredContent"]["code"],
        "bad_request"
    );
    assert!(overlong_result["result"]["structuredContent"]["error"]
        .as_str()
        .unwrap()
        .contains("invalid exact_path"));
    let boundary = "a".repeat(4096);
    let boundary_result = mcp_exact_call_direct(
        &mut client_b,
        &proxy_b,
        port_b,
        &snap_b,
        l1_foo,
        &boundary,
        None,
        Some(10),
        None,
    );
    assert_eq!(
        boundary_result["result"]["structuredContent"]["response"]["references"],
        json!([])
    );
    assert_eq!(
        boundary_result["result"]["structuredContent"]["response"]["terminal"],
        true
    );

    // Backend limit strictness in exact mode: 0 and 1001 are forwarded once
    // and preserved as typed 400 errors (no clamp, no retry).
    for bad_limit in [0usize, 1001] {
        let result = client_b.call_tool(
            "openxref_refs",
            json!({
                "snapshot_id": snap_b,
                "symbol_id": l1_foo,
                "exact_path": "src/pair.c",
                "limit": bad_limit
            }),
        );
        let requests = proxy_b.take_requests();
        assert_eq!(requests.len(), 1, "limit {bad_limit}: {requests:?}");
        let (_, _, pairs) = parse_captured_get(&requests[0]);
        assert_eq!(
            query_value(&pairs, "limit"),
            Some(bad_limit.to_string().as_str())
        );
        assert_eq!(query_value(&pairs, "offset"), None);
        let (status, direct) = http_get(
            port_b,
            &exact_uri(&snap_b, l1_foo, "src/pair.c", None, bad_limit, None),
        );
        assert_eq!(status, 400, "{direct}");
        assert_mcp_http_error_parity(&result["result"], status, &direct, "bad_request");
    }

    // #152 MCP openxref_context refs exact_path thin adapter over the single
    // POST /api/v1/context batch: schema, raw item-local forwarding, direct
    // same-pin HTTP response/body parity, continuation via openxref_refs GET,
    // structural boundary, wrong-pin batch error, request/work budgets.
    let ctx_listed = client_b.request("tools/list", json!({}));
    let ctx_tools = ctx_listed["result"]["tools"].as_array().unwrap();
    assert_eq!(ctx_tools.len(), 27);
    let context_tool = ctx_tools
        .iter()
        .find(|tool| tool["name"] == "openxref_context")
        .expect("openxref_context tool");
    let context_desc = context_tool["description"].as_str().unwrap();
    for needle in [
        "exact_path",
        "openxref_refs GET",
        "item-local",
        "first page",
    ] {
        assert!(context_desc.contains(needle), "{needle}: {context_desc}");
    }
    let ctx_branches = context_tool["inputSchema"]["properties"]["items"]["items"]["oneOf"]
        .as_array()
        .unwrap();
    assert_eq!(ctx_branches.len(), 8);
    let ctx_symbol_details_branch = ctx_branches
        .iter()
        .find(|branch| branch["properties"]["kind"]["const"] == "symbol_details")
        .expect("context symbol_details branch");
    assert_eq!(
        ctx_symbol_details_branch["required"],
        json!(["kind", "symbol_id"])
    );
    assert_eq!(ctx_symbol_details_branch["additionalProperties"], false);
    assert_eq!(
        ctx_symbol_details_branch["properties"]["location_limit"]["default"],
        20
    );
    assert_eq!(
        ctx_symbol_details_branch["properties"]["max_output_bytes"]["default"],
        262144
    );
    assert_eq!(
        ctx_symbol_details_branch["properties"]["max_source_read_bytes"]["default"],
        8388608
    );
    let ctx_search_branch = ctx_branches
        .iter()
        .find(|branch| branch["properties"]["kind"]["const"] == "search")
        .expect("context search branch");
    assert_eq!(ctx_search_branch["required"], json!(["kind", "q"]));
    assert_eq!(ctx_search_branch["additionalProperties"], false);
    assert_eq!(ctx_search_branch["properties"]["limit"]["maximum"], 200);
    assert_eq!(ctx_search_branch["properties"]["limit"]["default"], 100);
    let ctx_symbol_location_branch = ctx_branches
        .iter()
        .find(|branch| branch["properties"]["kind"]["const"] == "symbol_location")
        .expect("context symbol_location branch");
    assert_eq!(
        ctx_symbol_location_branch["required"],
        json!(["kind", "symbol_id"])
    );
    assert_eq!(ctx_symbol_location_branch["additionalProperties"], false);
    assert_eq!(
        ctx_symbol_location_branch["properties"]["symbol_id"]["type"],
        "integer"
    );
    assert_eq!(
        ctx_symbol_location_branch["properties"]["symbol_id"]["minimum"],
        json!(i64::MIN)
    );
    assert_eq!(
        ctx_symbol_location_branch["properties"]["symbol_id"]["maximum"],
        json!(i64::MAX)
    );
    let ctx_refs_branch = ctx_branches
        .iter()
        .find(|branch| branch["properties"]["kind"]["const"] == "refs")
        .unwrap();
    assert_eq!(ctx_refs_branch["additionalProperties"], false);
    let ctx_exact_prop = &ctx_refs_branch["properties"]["exact_path"];
    assert_eq!(ctx_exact_prop["type"], "string");
    assert_eq!(ctx_exact_prop["minLength"], 1);
    assert_eq!(ctx_exact_prop["maxLength"], 4096);
    let ctx_exact_desc = ctx_exact_prop["description"].as_str().unwrap();
    for needle in [
        "literal",
        "first page only",
        "openxref_refs GET",
        "exact v2 cursor",
        "item-local",
        "cursor",
        "automatic",
    ] {
        assert!(
            ctx_exact_desc.contains(needle),
            "{needle}: {ctx_exact_desc}"
        );
    }
    let ctx_cursor_prop = &ctx_refs_branch["properties"]["cursor"];
    assert_eq!(ctx_cursor_prop["type"], "string");
    assert!(
        !ctx_refs_branch["required"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == "cursor"),
        "refs branch cursor must stay optional: {ctx_refs_branch}"
    );
    assert!(
        ctx_refs_branch["allOf"]
            .as_array()
            .unwrap()
            .iter()
            .any(|condition| {
                condition["if"]["not"]["required"] == json!(["exact_path"])
                    && condition["then"] == json!({"not": {"required": ["cursor"]}})
            }),
        "legacy refs branch without exact_path must forbid cursor: {ctx_refs_branch}"
    );
    assert_no_backend_requests(&proxy_b);

    let huge_limit: Value = serde_json::from_str("18446744073709551616").unwrap();
    let batch1_items = vec![
        json!({"kind": "file", "path": "src/a.c", "start_line": 0, "end_line": 1}),
        json!({"kind": "xref", "path": "src/a.c", "line": 1, "character": 23}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": 5}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c", "limit": 5}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": actual_cafe_paths[2], "limit": 5}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": actual_cafe_paths[0], "limit": 5}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": actual_cafe_paths[1], "limit": 5}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": cafe_alias_nfc}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": cafe_alias_nfd}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/many.c", "limit": 200}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/missing.c"}),
        json!({"kind": "refs", "symbol_id": scip_symbol, "exact_path": "src/a.c", "origin": "ctx-a", "limit": 10}),
        json!({"kind": "refs", "symbol_id": scip_symbol, "exact_path": "src/a.c", "origin": "ctx-b", "limit": 10}),
        json!({"kind": "refs", "symbol_id": l1_fallback, "exact_path": "src/l1_fallback.c", "origin": "ctx-a", "limit": 10}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": null, "limit": 5}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c", "limit": -1}),
    ];
    assert_eq!(batch1_items.len(), 16);
    let batch1_args = json!({"snapshot_id": snap_b, "items": batch1_items});
    let batch1_mcp = client_b.call_tool("openxref_context", batch1_args.clone());
    let batch_reqs = proxy_b.take_requests();
    assert_eq!(batch_reqs.len(), 1, "{batch_reqs:?}");
    let (post_method, post_target, captured_body) = parse_captured_post(&batch_reqs[0]);
    assert_eq!(post_method, "POST");
    assert_eq!(post_target, "/api/v1/context");
    assert_eq!(captured_body, batch1_args);
    let (direct_status, direct_batch1) = http_post(port_b, "/api/v1/context", &batch1_args);
    assert_eq!(direct_status, 200, "{direct_batch1}");
    assert_eq!(batch1_mcp["result"]["isError"], false, "{batch1_mcp}");
    assert_mcp_text_matches_structured(&batch1_mcp["result"]);
    let structured1 = &batch1_mcp["result"]["structuredContent"];
    assert_eq!(structured1["snapshot_id"], snap_b);
    assert_eq!(
        structured1["provenance"],
        json!({"endpoint": "/api/v1/context", "snapshot_id": snap_b})
    );
    assert_eq!(structured1["response"], direct_batch1);
    assert_eq!(
        structured1["requested"],
        json!({"items": batch1_args["items"]})
    );
    assert_eq!(structured1["limits"]["complete"], direct_batch1["complete"]);
    assert_eq!(
        structured1["limits"]["response_bytes"],
        direct_batch1["response_bytes"]
    );
    for key in [
        "items_requested",
        "items_processed",
        "successful_items",
        "failed_items",
        "skipped_items",
        "file_bytes_read",
    ] {
        assert_eq!(
            structured1["limits"][key], direct_batch1["work"][key],
            "{key}"
        );
    }
    assert_eq!(
        structured1["limits"]["budget"],
        direct_batch1["work"]["budget"]
    );
    let batch1_out = direct_batch1["items"].as_array().unwrap();
    assert_eq!(batch1_out.len(), 16);
    for (index, item) in batch1_out.iter().enumerate().take(14) {
        assert_eq!(item["ok"], true, "{index}: {item}");
    }
    for index in [14usize, 15] {
        let item = &batch1_out[index];
        assert_eq!(item["ok"], false, "{item}");
        assert!(item.get("data").is_none(), "{item}");
        assert_eq!(item["error"]["code"], "bad_request", "{item}");
        assert_eq!(item["error"]["retryable"], false, "{item}");
    }
    assert_eq!(batch1_out[3]["data"]["exact_path"], "src/pair.c");
    assert_eq!(batch1_out[4]["data"]["exact_path"], actual_cafe_paths[2]);
    assert_eq!(batch1_out[5]["data"]["exact_path"], actual_cafe_paths[0]);
    assert_eq!(batch1_out[6]["data"]["exact_path"], actual_cafe_paths[1]);
    assert_eq!(batch1_out[7]["data"]["references"], json!([]));
    assert_eq!(batch1_out[8]["data"]["references"], json!([]));
    assert_eq!(batch1_out[7]["data"]["exact_path"], cafe_alias_nfc);
    assert_eq!(batch1_out[8]["data"]["exact_path"], cafe_alias_nfd);
    assert_eq!(
        batch1_out[9]["data"]["references"]
            .as_array()
            .unwrap()
            .len(),
        200
    );
    assert_eq!(batch1_out[9]["data"]["terminal"], false);
    let batch_cursor = batch1_out[9]["data"]["next_cursor"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(batch1_out[10]["data"]["references"], json!([]));
    assert_eq!(batch1_out[10]["data"]["terminal"], true);
    assert_eq!(batch1_out[11]["data"]["origin"], "ctx-a");
    assert_eq!(batch1_out[12]["data"]["origin"], "ctx-b");
    assert!(!batch1_out[13]["data"]["references"]
        .as_array()
        .unwrap()
        .is_empty());
    // Continuation through the existing single openxref_refs GET exact v2
    // cursor remains compatible; #269's additional context cursor thin
    // mapping is covered by mcp_context_exact_refs_cursor_serve.rs.
    let continuation = mcp_exact_call_direct(
        &mut client_b,
        &proxy_b,
        port_b,
        &snap_b,
        l1_foo,
        "src/many.c",
        None,
        Some(200),
        Some(&batch_cursor),
    );
    let cont_response = &continuation["result"]["structuredContent"]["response"];
    assert_eq!(cont_response["references"].as_array().unwrap().len(), 5);
    assert_eq!(cont_response["terminal"], true);
    assert_eq!(cont_response["complete"], true);

    let batch2_items = vec![
        json!({"kind": "file", "path": "src/a.c", "start_line": 0, "end_line": 1}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": "../escape.c"}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": "a".repeat(4097)}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c", "limit": 0}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c", "limit": 1001}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c", "limit": "10"}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c", "limit": null}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c", "limit": -1}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c", "limit": huge_limit}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c", "offset": 1}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c", "limit": 1.5}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": 7}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c", "limit": 5}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": 5}),
        json!({"kind": "file", "path": "src/a.c", "start_line": 0, "end_line": 1}),
        json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": ""}),
    ];
    let batch2_args = json!({"snapshot_id": snap_b, "items": batch2_items});
    let batch2_mcp = client_b.call_tool("openxref_context", batch2_args.clone());
    let batch2_reqs = proxy_b.take_requests();
    assert_eq!(batch2_reqs.len(), 1);
    let (m2, t2, body2) = parse_captured_post(&batch2_reqs[0]);
    assert_eq!(m2, "POST");
    assert_eq!(t2, "/api/v1/context");
    assert_eq!(body2, batch2_args);
    let (status2, direct_batch2) = http_post(port_b, "/api/v1/context", &batch2_args);
    assert_eq!(status2, 200, "{direct_batch2}");
    assert_eq!(batch2_mcp["result"]["isError"], false, "{batch2_mcp}");
    assert_mcp_text_matches_structured(&batch2_mcp["result"]);
    assert_eq!(
        batch2_mcp["result"]["structuredContent"]["response"],
        direct_batch2
    );
    assert_eq!(
        batch2_mcp["result"]["structuredContent"]["requested"]["items"],
        batch2_args["items"]
    );
    let batch2_out = direct_batch2["items"].as_array().unwrap();
    assert_eq!(batch2_out.len(), 16);
    for index in [0usize, 12, 13, 14] {
        assert_eq!(
            batch2_out[index]["ok"], true,
            "{index}: {}",
            batch2_out[index]
        );
    }
    for index in [1usize, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 15] {
        let item = &batch2_out[index];
        assert_eq!(item["ok"], false, "{index}: {item}");
        assert!(item.get("data").is_none(), "{item}");
        assert_eq!(item["error"]["code"], "bad_request", "{item}");
        assert_eq!(item["error"]["retryable"], false, "{item}");
    }

    // Legacy items without exact_path keep old local structural rejection with
    // zero backend requests; structural errors on exact items also stay local.
    for (label, args) in [
        (
            "exact unknown field",
            json!({"snapshot_id": snap_b, "items": [{"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c", "cursor": "x", "extra": 1}]}),
        ),
        (
            "legacy cursor string",
            json!({"snapshot_id": snap_b, "items": [{"kind": "refs", "symbol_id": l1_foo, "cursor": "x"}]}),
        ),
        (
            "legacy cursor null",
            json!({"snapshot_id": snap_b, "items": [{"kind": "refs", "symbol_id": l1_foo, "cursor": null}]}),
        ),
        (
            "legacy cursor false",
            json!({"snapshot_id": snap_b, "items": [{"kind": "refs", "symbol_id": l1_foo, "cursor": false}]}),
        ),
        (
            "legacy cursor mixed with exact item",
            json!({"snapshot_id": snap_b, "items": [
                {"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c"},
                {"kind": "refs", "symbol_id": l1_foo, "cursor": null}
            ]}),
        ),
        (
            "other item cursor",
            json!({"snapshot_id": snap_b, "items": [{"kind": "file", "path": "src/a.c", "cursor": "x"}]}),
        ),
        (
            "exact missing symbol",
            json!({"snapshot_id": snap_b, "items": [{"kind": "refs", "exact_path": "src/pair.c"}]}),
        ),
        (
            "exact invalid origin type",
            json!({"snapshot_id": snap_b, "items": [{"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c", "origin": 7}]}),
        ),
        (
            "legacy offset",
            json!({"snapshot_id": snap_b, "items": [{"kind": "refs", "symbol_id": l1_foo, "offset": 0}]}),
        ),
        (
            "legacy negative limit",
            json!({"snapshot_id": snap_b, "items": [{"kind": "refs", "symbol_id": l1_foo, "limit": -1}]}),
        ),
        (
            "legacy string limit",
            json!({"snapshot_id": snap_b, "items": [{"kind": "refs", "symbol_id": l1_foo, "limit": "x"}]}),
        ),
        (
            "mixed legacy invalid",
            json!({"snapshot_id": snap_b, "items": [
                {"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c"},
                {"kind": "refs", "symbol_id": l1_foo, "offset": 0}
            ]}),
        ),
    ] {
        let result = client_b.call_tool("openxref_context", args);
        assert_no_backend_requests(&proxy_b);
        assert_eq!(result["result"]["isError"], true, "{label}: {result}");
        assert_eq!(
            result["result"]["structuredContent"]["code"], "bad_request",
            "{label}: {result}"
        );
        assert!(result["result"]["structuredContent"]
            .get("response")
            .is_none());
        assert_eq!(
            result["result"]["_meta"]["http_status"], 400,
            "{label}: {result}"
        );
        assert_mcp_text_matches_structured(&result["result"]);
    }

    // Wrong top-level pin remains batch-level typed 409 snapshot_mismatch on
    // the single POST, preserving re-pin hint and direct HTTP error parity.
    let wrong_pin_args = json!({
        "snapshot_id": snap_a,
        "items": [
            {"kind": "file", "path": "src/a.c"},
            {"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/pair.c"}
        ]
    });
    let wrong_pin = client_b.call_tool("openxref_context", wrong_pin_args.clone());
    let wrong_reqs = proxy_b.take_requests();
    assert_eq!(wrong_reqs.len(), 1);
    let (_, _, wrong_body) = parse_captured_post(&wrong_reqs[0]);
    assert_eq!(wrong_body, wrong_pin_args);
    let (wrong_status, wrong_direct) = http_post(port_b, "/api/v1/context", &wrong_pin_args);
    assert_eq!(wrong_status, 409, "{wrong_direct}");
    assert_mcp_http_error_parity(
        &wrong_pin["result"],
        wrong_status,
        &wrong_direct,
        "snapshot_mismatch",
    );
    assert!(wrong_pin["result"]["_meta"]["hint"]
        .as_str()
        .unwrap()
        .contains("re-pin"));

    // Local request-size cap with exact_path item: >256 KiB returns typed 413
    // without opening the loopback backend; direct strong parity of message.
    let oversized_path = "a".repeat(260 * 1024);
    let oversized = client_b.call_tool(
        "openxref_context",
        json!({"snapshot_id": snap_b, "items": [{"kind": "refs", "symbol_id": l1_foo, "exact_path": oversized_path}]}),
    );
    assert_no_backend_requests(&proxy_b);
    assert_eq!(oversized["result"]["isError"], true, "{oversized}");
    assert_eq!(
        oversized["result"]["structuredContent"],
        json!({
            "error": "context request body exceeds 262144 bytes; no items were read",
            "code": "request_too_large",
            "retryable": false
        })
    );
    assert_eq!(oversized["result"]["_meta"]["http_status"], 413);
    assert_mcp_text_matches_structured(&oversized["result"]);

    // Shared real source-work budget: 16 exact_path items over src/big.c
    // (600 KiB source each) hit the existing 8 MiB work budget; response
    // complete/limit_status/item errors/accounting pass through identically.
    let big_items: Vec<Value> = (0..16)
        .map(|_| json!({"kind": "refs", "symbol_id": l1_foo, "exact_path": "src/big.c", "limit": 10}))
        .collect();
    let big_args = json!({"snapshot_id": snap_b, "items": big_items});
    let big_mcp = client_b.call_tool("openxref_context", big_args.clone());
    let big_reqs = proxy_b.take_requests();
    assert_eq!(big_reqs.len(), 1);
    let (bm, bt, bbody) = parse_captured_post(&big_reqs[0]);
    assert_eq!((bm.as_str(), bt.as_str()), ("POST", "/api/v1/context"));
    assert_eq!(bbody, big_args);
    let (big_status, direct_big) = http_post(port_b, "/api/v1/context", &big_args);
    assert_eq!(big_status, 200, "{direct_big}");
    assert_eq!(big_mcp["result"]["isError"], false, "{big_mcp}");
    assert_mcp_text_matches_structured(&big_mcp["result"]);
    let big_structured = &big_mcp["result"]["structuredContent"];
    assert_eq!(big_structured["response"], direct_big);
    assert_eq!(big_structured["requested"]["items"], big_args["items"]);
    assert_eq!(direct_big["complete"], false, "{direct_big}");
    assert_eq!(direct_big["limit_status"]["hit"], true, "{direct_big}");
    assert_eq!(
        direct_big["limit_status"]["kind"], "request_work_bytes",
        "{direct_big}"
    );
    assert_eq!(direct_big["limit_status"]["limit"], 8 * 1024 * 1024);
    let big_out = direct_big["items"].as_array().unwrap();
    assert_eq!(big_out.len(), 16);
    assert!(
        big_out.iter().any(|item| item["ok"] == true),
        "{direct_big}"
    );
    assert!(
        big_out
            .iter()
            .any(|item| item["ok"] == false && item["error"]["code"] == "batch_limit_exceeded"),
        "{direct_big}"
    );
    assert!(direct_big["work"]["file_bytes_read"].as_u64().unwrap() > 7 * 1024 * 1024);
    for key in [
        "items_requested",
        "items_processed",
        "successful_items",
        "failed_items",
        "skipped_items",
        "file_bytes_read",
    ] {
        assert_eq!(big_structured["limits"][key], direct_big["work"][key]);
    }
    assert_eq!(
        big_structured["limits"]["budget"],
        direct_big["work"]["budget"]
    );

    let (stdout_b, stderr_b) = client_b.finish();
    assert!(stdout_b.len() >= 20);
    assert!(stderr_b.is_empty(), "unexpected stderr: {stderr_b}");
    let (stdout_a, stderr_a) = client_a.finish();
    assert!(!stdout_a.is_empty());
    assert!(stderr_a.is_empty(), "unexpected stderr: {stderr_a}");
    drop(proxy_b);
    drop(proxy_a);
    drop(server_a);
    drop(server_b);

    // Legacy format-22 missing origin posting table/marker: exact origin is
    // typed 409 refs_exact_path_unavailable, never snapshot_mismatch/empty.
    // Default exact and old unfiltered origin queries remain usable, and the
    // adapter never implicitly rebuilds or writes postings.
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
    let proxy_c = RecordingProxy::start(port_c);
    let mut client_c = McpClient::start(binary, &proxy_c.url());
    client_c.init();
    let legacy_exact = client_c.call_tool(
        "openxref_refs",
        json!({
            "snapshot_id": snap_c,
            "symbol_id": scip_symbol,
            "exact_path": "src/a.c",
            "origin": "ctx-a",
            "limit": 10
        }),
    );
    let requests = proxy_c.take_requests();
    assert_eq!(requests.len(), 1);
    let (_, _, pairs) = parse_captured_get(&requests[0]);
    assert_eq!(query_value(&pairs, "exact_path"), Some("src/a.c"));
    assert_eq!(query_value(&pairs, "origin"), Some("ctx-a"));
    assert_eq!(query_value(&pairs, "offset"), None);
    let (status, direct) = http_get(
        port_c,
        &exact_uri(&snap_c, scip_symbol, "src/a.c", Some("ctx-a"), 10, None),
    );
    assert_eq!(status, 409, "{direct}");
    assert_eq!(direct["code"], "refs_exact_path_unavailable");
    assert_mcp_http_error_parity(
        &legacy_exact["result"],
        status,
        &direct,
        "refs_exact_path_unavailable",
    );
    assert!(legacy_exact["result"]["structuredContent"]
        .get("response")
        .is_none());
    // Default exact path still works; old unfiltered origin query still works.
    let default_exact = mcp_exact_call_direct(
        &mut client_c,
        &proxy_c,
        port_c,
        &snap_c,
        scip_symbol,
        "src/a.c",
        None,
        Some(10),
        None,
    );
    assert_eq!(
        default_exact["result"]["structuredContent"]["response"]["terminal"],
        true
    );
    let old_origin = client_c.call_tool(
        "openxref_refs",
        json!({
            "snapshot_id": snap_c,
            "symbol_id": scip_symbol,
            "origin": "ctx-a",
            "limit": 10
        }),
    );
    let requests = proxy_c.take_requests();
    assert_eq!(requests.len(), 1);
    let (_, _, pairs) = parse_captured_get(&requests[0]);
    assert_eq!(query_value(&pairs, "exact_path"), None);
    let (status, direct) = http_get(
        port_c,
        &format!("/api/v1/refs?snapshot_id={snap_c}&symbol_id={scip_symbol}&origin=ctx-a&limit=10"),
    );
    assert_eq!(status, 200, "{direct}");
    assert_mcp_http_success_parity(&old_origin["result"], &direct, &snap_c, None);

    // #152 context exact_path item on old missing-origin-postings snapshot:
    // item-local typed 409 refs_exact_path_unavailable preserves siblings and
    // never triggers implicit rebuild/write through the MCP adapter.
    let old_ctx_items = vec![
        json!({"kind": "file", "path": "src/a.c", "start_line": 0, "end_line": 1}),
        json!({"kind": "refs", "symbol_id": scip_symbol, "exact_path": "src/a.c", "origin": "ctx-a", "limit": 10}),
        json!({"kind": "refs", "symbol_id": l1_foo, "limit": 5}),
        json!({"kind": "file", "path": "src/a.c", "start_line": 0, "end_line": 1}),
    ];
    let old_ctx_args = json!({"snapshot_id": snap_c, "items": old_ctx_items});
    let old_ctx = client_c.call_tool("openxref_context", old_ctx_args.clone());
    let old_ctx_reqs = proxy_c.take_requests();
    assert_eq!(old_ctx_reqs.len(), 1);
    let (om, ot, obody) = parse_captured_post(&old_ctx_reqs[0]);
    assert_eq!((om.as_str(), ot.as_str()), ("POST", "/api/v1/context"));
    assert_eq!(obody, old_ctx_args);
    let (old_ctx_status, old_ctx_direct) = http_post(port_c, "/api/v1/context", &old_ctx_args);
    assert_eq!(old_ctx_status, 200, "{old_ctx_direct}");
    assert_eq!(old_ctx["result"]["isError"], false, "{old_ctx}");
    assert_mcp_text_matches_structured(&old_ctx["result"]);
    assert_eq!(
        old_ctx["result"]["structuredContent"]["response"],
        old_ctx_direct
    );
    let old_ctx_out = old_ctx_direct["items"].as_array().unwrap();
    assert_eq!(old_ctx_out.len(), 4);
    assert_eq!(old_ctx_out[0]["ok"], true, "{}", old_ctx_out[0]);
    assert_eq!(old_ctx_out[1]["ok"], false, "{}", old_ctx_out[1]);
    assert!(old_ctx_out[1].get("data").is_none());
    assert_eq!(
        old_ctx_out[1]["error"]["code"],
        "refs_exact_path_unavailable"
    );
    assert_eq!(old_ctx_out[1]["error"]["retryable"], false);
    assert_eq!(old_ctx_out[2]["ok"], true, "{}", old_ctx_out[2]);
    assert_eq!(old_ctx_out[3]["ok"], true, "{}", old_ctx_out[3]);
    // No implicit rebuild/write occurred.
    let searcher = Searcher::open(&corpus, &idx_b).unwrap();
    let table_count: i64 = searcher
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='ref_origin_occurrence_keys'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let marker_count: i64 = searcher
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM meta WHERE key='ref_origin_occurrence_keys'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(table_count, 0);
    assert_eq!(marker_count, 0);
    let (stdout_c, stderr_c) = client_c.finish();
    assert!(!stdout_c.is_empty());
    assert!(stderr_c.is_empty(), "unexpected stderr: {stderr_c}");
    drop(proxy_c);
    drop(server_c);
}
