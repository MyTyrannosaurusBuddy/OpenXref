//! Real TCP `xref serve` + real Git A/B + two-origin SCIP fixture tests for the
//! bounded context `relationships` item (#128).
//!
//! Synthetic fixture only: compares one mixed context batch item-by-item with
//! same-pin direct HTTP routes, checks raw/flags/nullable source_file/order/
//! truncation/empty/error isolation across A/B pins, and covers the old
//! format-22 missing-origin-index typed error over real TCP.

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
    git(root, &["config", "user.email", "context-rel@example.test"]);
    git(root, &["config", "user.name", "Context Relationships Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn import_relationship_scip(root: &Path, scip_dir: &Path, idx: &Path, origin: &str) {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{
        Document, Index, Metadata, Occurrence, PositionEncoding, Relationship, SymbolInformation,
    };

    let doc = Document {
        relative_path: "demo.c".into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![Occurrence {
            range: vec![0, 0, 0, 7],
            symbol: "cxx . demo/ Source#".into(),
            symbol_roles: 1,
            ..Default::default()
        }],
        symbols: vec![SymbolInformation {
            symbol: "cxx . demo/ Source#".into(),
            relationships: vec![
                Relationship {
                    symbol: "cxx . demo/ Target#".into(),
                    is_reference: true,
                    ..Default::default()
                },
                Relationship {
                    symbol: "cxx . demo/ Other#".into(),
                    is_type_definition: true,
                    ..Default::default()
                },
                Relationship {
                    symbol: "local 0".into(),
                    is_type_definition: true,
                    ..Default::default()
                },
                Relationship {
                    symbol: "cxx . external/ Missing#".into(),
                    is_reference: true,
                    ..Default::default()
                },
                Relationship {
                    symbol: "cxx . demo/ Impl#".into(),
                    is_implementation: true,
                    ..Default::default()
                },
                Relationship {
                    symbol: "cxx . demo/ Def#".into(),
                    is_definition: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    fs::create_dir_all(scip_dir).unwrap();
    let scip_path = scip_dir.join(format!("relationships-{origin}.scip"));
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

fn null_source_file_edge(idx: &Path, origin: &str, target_raw: &str) {
    let db = db_path(idx);
    let store = xref_index::Store::open_rw(&db).unwrap();
    store
        .conn()
        .execute_batch(&format!(
            "PRAGMA foreign_keys=OFF;
             UPDATE symbol_relationships SET source_file_id=999999
             WHERE origin='{origin}' AND target_raw_symbol='{target_raw}';
             PRAGMA foreign_keys=ON;
             PRAGMA wal_checkpoint(TRUNCATE);"
        ))
        .unwrap();
    let changed: i64 = store
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM symbol_relationships \
             WHERE origin=?1 AND target_raw_symbol=?2 AND source_file_id=999999",
            [origin, target_raw],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(changed, 1);
}

#[derive(Clone, Copy, Debug)]
struct RelationshipIds {
    source: i64,
    target: i64,
    local_a: i64,
}

fn relationship_ids(root: &Path, idx: &Path) -> (String, RelationshipIds) {
    let searcher = Searcher::open(root, idx).unwrap();
    let snapshot = searcher.snapshot_id().to_string();
    let rows_a = searcher.store().scip_relationships(Some("A")).unwrap();
    let rows_b = searcher.store().scip_relationships(Some("B")).unwrap();
    let row_a = rows_a
        .iter()
        .find(|row| row.target_symbol == "local 0")
        .expect("origin A local edge");
    let row_b = rows_b
        .iter()
        .find(|row| row.target_symbol == "local 0")
        .expect("origin B local edge");
    let target = rows_a
        .iter()
        .find(|row| row.target_symbol == "cxx . demo/ Target#")
        .expect("target edge");
    assert_eq!(row_a.source_symbol_id, row_b.source_symbol_id);
    assert_ne!(row_a.target_symbol_id, row_b.target_symbol_id);
    (
        snapshot,
        RelationshipIds {
            source: row_a.source_symbol_id,
            target: target.target_symbol_id,
            local_a: row_a.target_symbol_id,
        },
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

fn relationship_uri(
    snapshot: &str,
    symbol_id: i64,
    direction: &str,
    origin: Option<&str>,
    limit: Option<usize>,
) -> String {
    let mut uri = format!(
        "/api/v1/relationships?snapshot_id={snapshot}&symbol_id={symbol_id}&direction={direction}"
    );
    if let Some(origin) = origin {
        uri.push_str(&format!("&origin={origin}"));
    }
    if let Some(limit) = limit {
        uri.push_str(&format!("&limit={limit}"));
    }
    uri
}

fn only_a_symbol_id(port: u16, snapshot: &str) -> i64 {
    let (status, body) = http_get(
        port,
        &format!("/api/v1/symbols?name=only_a_symbol_63&role=definition&snapshot_id={snapshot}"),
    );
    assert_eq!(status, 200, "{body}");
    body["symbols"][0]["symbol_id"]
        .as_i64()
        .expect("only_a_symbol_63 id")
}

#[test]
fn context_relationships_real_tcp_git_ab_two_origins_parity_errors_and_pins() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus = tmp.path().join("corpus");
    let idx_a = tmp.path().join("index-a");
    let idx_b = tmp.path().join("index-b");
    let scip_dir = tmp.path().join("scip");
    init_git(&corpus);
    write(
        &corpus,
        "demo.c",
        "int src(void) { return 0; }\nint use_src(void) { return src(); }\n",
    );
    let only_a_functions: String = (0..64)
        .map(|index| format!("int only_a_symbol_{index:02}(void) {{ return {index}; }}\n"))
        .collect();
    write(&corpus, "only_a.c", &only_a_functions);
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation A"]);
    build_index(&IndexOptions::new(&corpus, &idx_a)).unwrap();
    import_relationship_scip(&corpus, &scip_dir, &idx_a, "A");
    import_relationship_scip(&corpus, &scip_dir, &idx_a, "B");
    null_source_file_edge(&idx_a, "A", "cxx . external/ Missing#");

    // Real Git generation B removes only_a.c and changes demo.c.
    fs::remove_file(corpus.join("only_a.c")).unwrap();
    write(
        &corpus,
        "demo.c",
        "int src(void) { return 1; }\nint use_src(void) { return src(); }\n",
    );
    git(&corpus, &["add", "-A"]);
    git(&corpus, &["commit", "-q", "-m", "generation B"]);
    build_index(&IndexOptions::new(&corpus, &idx_b)).unwrap();
    import_relationship_scip(&corpus, &scip_dir, &idx_b, "A");
    import_relationship_scip(&corpus, &scip_dir, &idx_b, "B");

    let (expected_a, ids_a) = relationship_ids(&corpus, &idx_a);
    let (expected_b, ids_b) = relationship_ids(&corpus, &idx_b);
    assert_ne!(expected_a, expected_b);

    let binary = env!("CARGO_BIN_EXE_xref");
    let port_a = free_port();
    let server_a = start_server(binary, &corpus, &idx_a, port_a);
    let snap_a = stats_snapshot(port_a);
    assert_eq!(snap_a, expected_a);
    let port_b = free_port();
    let server_b = start_server(binary, &corpus, &idx_b, port_b);
    let snap_b = stats_snapshot(port_b);
    assert_eq!(snap_b, expected_b);

    for (port, snap, ids, is_a) in [
        (port_a, snap_a.as_str(), ids_a, true),
        (port_b, snap_b.as_str(), ids_b, false),
    ] {
        let direct_file = http_get(
            port,
            &format!("/api/v1/file?path=demo.c&start_line=0&end_line=2&snapshot_id={snap}"),
        );
        assert_eq!(direct_file.0, 200, "{}", direct_file.1);
        let direct_xref = http_get(
            port,
            &format!("/api/v1/xref?path=demo.c&line=0&character=4&snapshot_id={snap}"),
        );
        assert_eq!(direct_xref.0, 200, "{}", direct_xref.1);
        let direct_refs = http_get(
            port,
            &format!(
                "/api/v1/refs?symbol_id={}&limit=20&snapshot_id={snap}",
                ids.source
            ),
        );
        assert_eq!(direct_refs.0, 200, "{}", direct_refs.1);

        type RelCase<'a> = (&'a str, i64, &'a str, Option<&'a str>, Option<usize>);
        let cases: Vec<RelCase> = vec![
            (
                "outgoing A limit 2",
                ids.source,
                "outgoing",
                Some("A"),
                Some(2),
            ),
            (
                "outgoing B limit 2",
                ids.source,
                "outgoing",
                Some("B"),
                Some(2),
            ),
            (
                "outgoing A default",
                ids.source,
                "outgoing",
                Some("A"),
                None,
            ),
            (
                "incoming target no origin",
                ids.target,
                "incoming",
                None,
                None,
            ),
            ("incoming target B", ids.target, "incoming", Some("B"), None),
            (
                "outgoing target A empty",
                ids.target,
                "outgoing",
                Some("A"),
                None,
            ),
            (
                "incoming local_a B empty",
                ids.local_a,
                "incoming",
                Some("B"),
                None,
            ),
        ];
        let mut directs = Vec::new();
        for (label, symbol, direction, origin, limit) in &cases {
            let (status, direct) = http_get(
                port,
                &relationship_uri(snap, *symbol, direction, *origin, *limit),
            );
            assert_eq!(status, 200, "{label}: {direct}");
            directs.push((*label, direct));
        }
        assert_eq!(directs[2].1["limit"], 20);
        assert_eq!(directs[2].1["truncated"], false);
        assert_eq!(directs[2].1["edges"].as_array().unwrap().len(), 6);
        assert_eq!(directs[0].1["limit"], 2);
        assert_eq!(directs[0].1["truncated"], true);
        assert_eq!(directs[0].1["edges"].as_array().unwrap().len(), 2);
        assert_eq!(directs[1].1["limit"], 2);
        assert_eq!(directs[1].1["truncated"], true);
        assert_eq!(directs[1].1["edges"].as_array().unwrap().len(), 2);
        assert_eq!(directs[3].1["limit"], 20);
        assert_eq!(directs[3].1["truncated"], false);
        assert_eq!(directs[3].1["edges"].as_array().unwrap().len(), 2);
        assert_eq!(directs[5].1["edges"], json!([]));
        assert_eq!(directs[5].1["truncated"], false);
        assert_eq!(directs[6].1["edges"], json!([]));
        assert_eq!(directs[6].1["truncated"], false);

        let full_edges = directs[2].1["edges"].as_array().unwrap();
        let ids_order: Vec<i64> = full_edges
            .iter()
            .map(|edge| edge["relationship_id"].as_i64().unwrap())
            .collect();
        let mut sorted = ids_order.clone();
        sorted.sort_unstable();
        assert_eq!(ids_order, sorted, "relationship_id ascending");
        assert_eq!(full_edges[0]["source_symbol"], "cxx . demo/ Source#");
        assert!(full_edges.iter().all(|edge| edge["origin"] == "A"));
        for flag in [
            "is_reference",
            "is_implementation",
            "is_type_definition",
            "is_definition",
        ] {
            assert!(full_edges.iter().any(|edge| edge[flag] == true), "{flag}");
            assert!(full_edges.iter().any(|edge| edge[flag] == false), "{flag}");
        }
        let missing_edge = full_edges
            .iter()
            .find(|edge| edge["target_symbol"] == "cxx . external/ Missing#")
            .unwrap();
        if is_a {
            assert_eq!(missing_edge["source_file"], Value::Null);
            assert_eq!(missing_edge["source_file_id"], 999999);
        } else {
            assert_eq!(missing_edge["source_file"], "demo.c");
        }

        let mut items = vec![
            json!({"kind": "file", "path": "demo.c", "start_line": 0, "end_line": 2}),
            json!({"kind": "xref", "path": "demo.c", "line": 0, "character": 4}),
            json!({"kind": "refs", "symbol_id": ids.source, "limit": 20}),
        ];
        items.extend(cases.iter().map(|(_, symbol, direction, origin, limit)| {
            let mut item = json!({
                "kind": "relationships",
                "symbol_id": symbol,
                "direction": direction,
            });
            if let Some(origin) = origin {
                item["origin"] = json!(origin);
            }
            if let Some(limit) = limit {
                item["limit"] = json!(limit);
            }
            item
        }));
        items.extend([
            json!({"kind": "relationships", "symbol_id": 999_999_999i64, "direction": "outgoing"}),
            json!({"kind": "relationships", "symbol_id": ids.source, "direction": "sideways"}),
            json!({"kind": "relationships", "symbol_id": ids.source, "direction": "outgoing", "limit": 0}),
            json!({"kind": "relationships", "symbol_id": ids.source, "direction": "outgoing", "limit": 101}),
            json!({"kind": "relationships", "symbol_id": ids.source, "direction": "outgoing", "origin": "A", "limit": 1}),
        ]);
        assert_eq!(items.len(), 15);
        let (status, batch) = http_post(
            port,
            "/api/v1/context",
            &json!({"snapshot_id": snap, "items": items}),
        );
        assert_eq!(status, 200, "{batch}");
        assert_eq!(batch["snapshot_id"], snap);
        assert_eq!(batch["complete"], true);
        assert_eq!(batch["limit_status"]["hit"], false);
        let out = batch["items"].as_array().unwrap();
        assert_eq!(out.len(), 15);
        assert_eq!(out[0]["kind"], "file");
        assert_eq!(out[0]["ok"], true, "{}", out[0]);
        assert_eq!(out[0]["data"], direct_file.1);
        assert_eq!(out[1]["kind"], "xref");
        assert_eq!(out[1]["ok"], true, "{}", out[1]);
        assert_eq!(out[1]["data"], direct_xref.1);
        assert_eq!(out[2]["kind"], "refs");
        assert_eq!(out[2]["ok"], true, "{}", out[2]);
        assert_eq!(out[2]["data"], direct_refs.1);
        for (offset, (label, direct)) in directs.into_iter().enumerate() {
            let item = &out[3 + offset];
            assert_eq!(item["kind"], "relationships", "{label}");
            assert_eq!(item["ok"], true, "{label}: {item}");
            assert_eq!(item["data"], direct, "{label}: context vs direct TCP");
        }
        for (index, code) in [
            (10usize, "not_found"),
            (11, "bad_request"),
            (12, "bad_request"),
            (13, "bad_request"),
        ] {
            let item = &out[index];
            assert_eq!(item["kind"], "relationships");
            assert_eq!(item["ok"], false, "{item}");
            assert!(item.get("data").is_none(), "{item}");
            assert_eq!(item["error"]["code"], code, "{item}");
            assert_eq!(item["error"]["retryable"], false, "{item}");
        }
        assert_eq!(out[14]["ok"], true, "{}", out[14]);
        assert_eq!(out[14]["data"]["limit"], 1);
        assert_eq!(out[14]["data"]["truncated"], true);
        assert_eq!(out[14]["data"]["edges"].as_array().unwrap().len(), 1);
        let work = &batch["work"];
        assert_eq!(work["relationships_items_ok"], 8);
        assert_eq!(work["file_items_ok"], 1);
        assert_eq!(work["xref_items_ok"], 1);
        assert_eq!(work["refs_items_ok"], 1);
        assert_eq!(work["failed_items"], 4);
        assert_eq!(work["successful_items"], 11);
        assert!(work["file_bytes_read"].as_u64().unwrap() > 0);
    }

    // A-only symbol handle does not cross into generation B; sibling B items
    // still follow the per-item contract.
    let only_a_id = only_a_symbol_id(port_a, &snap_a);
    let (status, direct_b) = http_get(
        port_b,
        &relationship_uri(&snap_b, only_a_id, "outgoing", Some("A"), None),
    );
    assert_eq!(status, 404, "{direct_b}");
    assert_eq!(direct_b["code"], "not_found");
    let (status, cross) = http_post(
        port_b,
        "/api/v1/context",
        &json!({
            "snapshot_id": snap_b,
            "items": [
                {"kind": "relationships", "symbol_id": only_a_id, "direction": "outgoing", "origin": "A"},
                {"kind": "relationships", "symbol_id": ids_b.source, "direction": "outgoing", "origin": "A", "limit": 2},
                {"kind": "file", "path": "demo.c", "start_line": 0, "end_line": 1}
            ]
        }),
    );
    assert_eq!(status, 200, "{cross}");
    assert_eq!(cross["complete"], true);
    let cross_items = cross["items"].as_array().unwrap();
    assert_eq!(cross_items[0]["ok"], false);
    assert_eq!(cross_items[0]["error"]["code"], "not_found");
    assert!(cross_items[0].get("data").is_none());
    assert_eq!(cross_items[1]["ok"], true);
    let direct_b_rel = http_get(
        port_b,
        &relationship_uri(&snap_b, ids_b.source, "outgoing", Some("A"), Some(2)),
    );
    assert_eq!(direct_b_rel.0, 200);
    assert_eq!(cross_items[1]["data"], direct_b_rel.1);
    assert_eq!(cross_items[1]["data"]["truncated"], true);
    assert_eq!(cross_items[2]["ok"], true);

    // Wrong snapshot pin uses the existing batch-level typed 409 and never
    // falls back to CURRENT on either real server.
    for (port, wrong_snap, valid_id) in [
        (port_a, snap_b.as_str(), ids_a.source),
        (port_b, snap_a.as_str(), ids_b.source),
    ] {
        let (status, err) = http_post(
            port,
            "/api/v1/context",
            &json!({
                "snapshot_id": wrong_snap,
                "items": [{"kind": "relationships", "symbol_id": valid_id, "direction": "outgoing"}]
            }),
        );
        assert_eq!(status, 409, "{err}");
        assert_eq!(err["code"], "snapshot_mismatch");
        assert!(err.get("items").is_none());
    }

    // Old format-22 index with composite origin indexes removed: over real TCP
    // the filtered item is a typed 409 error (never empty success/fallback)
    // while sibling file/unfiltered items still succeed.
    drop(server_a);
    drop(server_b);
    {
        let db = db_path(&idx_b);
        let store = xref_index::Store::open_rw(&db).unwrap();
        store
            .conn()
            .execute_batch(
                "DROP INDEX idx_relationships_source_origin;
                 DROP INDEX idx_relationships_target_origin;",
            )
            .unwrap();
    }
    let port_c = free_port();
    let server_c = start_server(binary, &corpus, &idx_b, port_c);
    let snap_c = stats_snapshot(port_c);
    assert_eq!(snap_c, snap_b);
    let (status, direct_legacy) = http_get(
        port_c,
        &relationship_uri(&snap_c, ids_b.source, "outgoing", Some("A"), None),
    );
    assert_eq!(status, 409, "{direct_legacy}");
    assert_eq!(direct_legacy["code"], "relationship_origin_index_missing");
    let (status, legacy_batch) = http_post(
        port_c,
        "/api/v1/context",
        &json!({
            "snapshot_id": snap_c,
            "items": [
                {"kind": "file", "path": "demo.c", "start_line": 0, "end_line": 1},
                {"kind": "relationships", "symbol_id": ids_b.source, "direction": "outgoing", "origin": "A"},
                {"kind": "relationships", "symbol_id": ids_b.source, "direction": "outgoing"},
                {"kind": "relationships", "symbol_id": ids_b.target, "direction": "incoming", "origin": "A"},
                {"kind": "relationships", "symbol_id": ids_b.target, "direction": "incoming"}
            ]
        }),
    );
    assert_eq!(status, 200, "{legacy_batch}");
    assert_eq!(legacy_batch["complete"], true);
    assert_eq!(legacy_batch["limit_status"]["hit"], false);
    let legacy_items = legacy_batch["items"].as_array().unwrap();
    assert_eq!(legacy_items.len(), 5);
    assert_eq!(legacy_items[0]["ok"], true);
    for (index, expected_index) in [
        (1usize, "idx_relationships_source_origin"),
        (3, "idx_relationships_target_origin"),
    ] {
        let item = &legacy_items[index];
        assert_eq!(item["kind"], "relationships");
        assert_eq!(item["ok"], false, "{item}");
        assert!(item.get("data").is_none(), "{item}");
        assert_eq!(item["error"]["code"], direct_legacy["code"]);
        assert_eq!(item["error"]["retryable"], false);
        let message = item["error"]["error"].as_str().unwrap();
        assert!(message.contains(expected_index), "{message}");
        assert!(message.contains("fresh index"), "{message}");
        assert!(message.contains("re-import SCIP"), "{message}");
    }
    for index in [2usize, 4] {
        let item = &legacy_items[index];
        assert_eq!(item["ok"], true, "{item}");
        assert_eq!(item["data"]["limit"], 20);
        assert_eq!(item["data"]["truncated"], false);
    }
    assert_eq!(
        legacy_items[2]["data"]["edges"].as_array().unwrap().len(),
        12
    );
    assert_eq!(
        legacy_items[4]["data"]["edges"].as_array().unwrap().len(),
        2
    );
    assert_eq!(legacy_batch["work"]["relationships_items_ok"], 2);
    assert_eq!(legacy_batch["work"]["failed_items"], 2);
    assert_eq!(legacy_batch["work"]["successful_items"], 3);
    drop(server_c);
}
