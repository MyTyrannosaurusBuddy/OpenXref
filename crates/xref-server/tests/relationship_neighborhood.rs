//! #293 real Git + SCIP two-origin fixed-snapshot HTTP tests for the default
//! read-only `GET /api/v1/symbols/relationship-neighborhood` route.
//!
//! Fixture: one public temporary Git repository with the #282 fixed CRLF
//! graph commit, the existing SCIP importer producing two origins A/B with
//! overlapping raw local names, external placeholders, Unicode/long raw
//! evidence, diamond/cycle/self-loop/parallel flags, fixed generations A/B,
//! and a dirty unindexed live worktree. Raw SQLite/BFS oracle + depth-1
//! #63 one-hop parity + real loopback TCP parity with #282 library JSON.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use protobuf::Message;
use rusqlite::Connection;
use scip::types::{
    Document, Index, Metadata, Occurrence, PositionEncoding, Relationship, SymbolInformation,
};
use serde::Serialize;
use serde_json::{json, Value};
use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};
use xref_index::relationship_neighborhood::RelationshipNeighborhoodOptions;
use xref_index::search::{Searcher, SearcherPool};
use xref_index::store::{RelationshipDirection, RelationshipEdge};
use xref_server::RELATIONSHIP_NEIGHBORHOOD_ENDPOINT;

const ORIGIN_A: &str = "producer-a@1";
const ORIGIN_B: &str = "producer-b@1";
const UNKNOWN_ORIGIN: &str = "producer-unknown@9";
const GRAPH_PATH: &str = "src/graph.c";
const UNICODE_PATH: &str = "src/中文 空格 +a+%2B.c";
const EXTRA_PATH: &str = "src/extra.txt";
const RAW_ROOT: &str = "cxx . src/graph.c/ root_sym#";
const RAW_M1: &str = "local 0";
const RAW_M2: &str = "local 1";
const RAW_TARGET: &str = "local 2";
const RAW_UNICODE_EXTERNAL: &str = "cxx . external/ 中文 空格 + %2B#";
const GRAPH_BYTES: &[u8] = b"int root_sym(void) { return 0; }\r\nint helper_one(void) { return 1; }\r\nint helper_two(void) { return 2; }\r\nint target_sym(void) { return 3; }\r\n";

fn raw_long_external() -> String {
    format!("cxx . external/ 长证据-{}-#", "证".repeat(300))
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

fn git_with_env(root: &Path, args: &[&str], env: &[(&str, &str)]) -> String {
    let mut command = Command::new("git");
    command.current_dir(root).args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    let output = command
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
    git(root, &["config", "user.name", "Neighborhood Fixture"]);
    git(root, &["config", "user.email", "neighborhood@example.test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.safecrlf", "false"]);
    git(root, &["config", "core.precomposeunicode", "false"]);
    git(root, &["config", "core.ignorecase", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    git(root, &["symbolic-ref", "HEAD", "refs/heads/main"]);
}

fn commit_all(root: &Path, message: &str, timestamp: u64) -> String {
    git(root, &["add", "-A"]);
    let date = format!("{timestamp} +0000");
    git_with_env(
        root,
        &["commit", "-q", "-m", message],
        &[
            ("GIT_AUTHOR_DATE", &date),
            ("GIT_COMMITTER_DATE", &date),
            ("GIT_AUTHOR_NAME", "Neighborhood Fixture"),
            ("GIT_AUTHOR_EMAIL", "neighborhood@example.test"),
            ("GIT_COMMITTER_NAME", "Neighborhood Fixture"),
            ("GIT_COMMITTER_EMAIL", "neighborhood@example.test"),
        ],
    );
    git(root, &["rev-parse", "HEAD"])
}

fn create_git_fixture(root: &Path) -> String {
    init_repo(root);
    let graph = root.join(GRAPH_PATH);
    fs::create_dir_all(graph.parent().unwrap()).unwrap();
    fs::write(&graph, GRAPH_BYTES).unwrap();
    let unicode = root.join(UNICODE_PATH);
    fs::create_dir_all(unicode.parent().unwrap()).unwrap();
    fs::write(
        &unicode,
        "int unicode_marker(void) { return 4; }\nint 中文函数(void) { return 5; }\n",
    )
    .unwrap();
    let extra = root.join(EXTRA_PATH);
    fs::create_dir_all(extra.parent().unwrap()).unwrap();
    fs::write(&extra, "generation A unrelated content\n").unwrap();
    commit_all(root, "fixed #282 graph fixture", 1_700_010_000)
}

fn rel(
    symbol: &str,
    is_reference: bool,
    is_implementation: bool,
    is_type_definition: bool,
    is_definition: bool,
) -> Relationship {
    Relationship {
        symbol: symbol.into(),
        is_reference,
        is_implementation,
        is_type_definition,
        is_definition,
        ..Default::default()
    }
}

#[derive(Debug, Clone, Copy)]
enum GraphVariant {
    A,
    B,
}

fn scip_index_bytes(root: &Path, variant: GraphVariant) -> Vec<u8> {
    let long_external = raw_long_external();
    let (root_rels, m1_rels, m2_rels, target_rels) = match variant {
        GraphVariant::A => (
            vec![
                rel(RAW_M1, false, false, true, false),
                rel(RAW_M2, true, false, false, false),
                rel(RAW_UNICODE_EXTERNAL, true, true, false, false),
                rel(&long_external, true, false, false, false),
            ],
            vec![
                rel(RAW_TARGET, true, true, false, false),
                rel(RAW_TARGET, true, false, true, false),
            ],
            vec![rel(RAW_TARGET, false, true, false, false)],
            vec![
                rel(RAW_M1, true, false, false, false),
                rel(RAW_TARGET, false, false, false, true),
            ],
        ),
        GraphVariant::B => (
            vec![
                rel(RAW_M1, false, true, false, false),
                rel(RAW_UNICODE_EXTERNAL, true, false, false, false),
            ],
            vec![rel(RAW_TARGET, true, false, false, true)],
            Vec::new(),
            Vec::new(),
        ),
    };
    let symbols = vec![
        SymbolInformation {
            symbol: RAW_ROOT.into(),
            relationships: root_rels,
            ..Default::default()
        },
        SymbolInformation {
            symbol: RAW_M1.into(),
            relationships: m1_rels,
            ..Default::default()
        },
        SymbolInformation {
            symbol: RAW_M2.into(),
            relationships: m2_rels,
            ..Default::default()
        },
        SymbolInformation {
            symbol: RAW_TARGET.into(),
            relationships: target_rels,
            ..Default::default()
        },
    ];
    let occurrences = vec![
        Occurrence {
            range: vec![0, 4, 0, 12],
            symbol: RAW_ROOT.into(),
            symbol_roles: 1,
            ..Default::default()
        },
        Occurrence {
            range: vec![1, 4, 1, 14],
            symbol: RAW_M1.into(),
            symbol_roles: 1,
            ..Default::default()
        },
        Occurrence {
            range: vec![2, 4, 2, 14],
            symbol: RAW_M2.into(),
            symbol_roles: 1,
            ..Default::default()
        },
        Occurrence {
            range: vec![3, 4, 3, 14],
            symbol: RAW_TARGET.into(),
            symbol_roles: 1,
            ..Default::default()
        },
    ];
    let doc = Document {
        relative_path: GRAPH_PATH.into(),
        position_encoding: protobuf::EnumOrUnknown::new(
            PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
        ),
        occurrences,
        symbols,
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
    index.write_to_bytes().unwrap()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RawEdge {
    relationship_id: i64,
    origin: String,
    source_symbol: String,
    target_symbol: String,
    source_symbol_id: i64,
    target_symbol_id: i64,
    source_file_id: i64,
    source_file: Option<String>,
    is_reference: bool,
    is_implementation: bool,
    is_type_definition: bool,
    is_definition: bool,
}

impl RawEdge {
    fn to_edge(&self) -> RelationshipEdge {
        RelationshipEdge {
            relationship_id: self.relationship_id,
            origin: self.origin.clone(),
            source_symbol: self.source_symbol.clone(),
            target_symbol: self.target_symbol.clone(),
            source_symbol_id: self.source_symbol_id,
            target_symbol_id: self.target_symbol_id,
            source_file_id: Some(self.source_file_id),
            source_file: self.source_file.clone(),
            is_reference: self.is_reference,
            is_implementation: self.is_implementation,
            is_type_definition: self.is_type_definition,
            is_definition: self.is_definition,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Handles {
    root: i64,
    m1: i64,
    target: i64,
    external: i64,
    long_external: i64,
}

fn origin_a_handles(rows: &[RawEdge]) -> Handles {
    let root = rows
        .iter()
        .find(|row| row.origin == ORIGIN_A && row.source_symbol == RAW_ROOT)
        .unwrap()
        .source_symbol_id;
    let m1 = rows
        .iter()
        .find(|row| {
            row.origin == ORIGIN_A && row.source_symbol == RAW_ROOT && row.target_symbol == RAW_M1
        })
        .unwrap()
        .target_symbol_id;
    let target = rows
        .iter()
        .find(|row| {
            row.origin == ORIGIN_A && row.source_symbol == RAW_M1 && row.target_symbol == RAW_TARGET
        })
        .unwrap()
        .target_symbol_id;
    let external = rows
        .iter()
        .find(|row| {
            row.origin == ORIGIN_A
                && row.source_symbol == RAW_ROOT
                && row.target_symbol == RAW_UNICODE_EXTERNAL
        })
        .unwrap()
        .target_symbol_id;
    let long_external = rows
        .iter()
        .find(|row| {
            row.origin == ORIGIN_A
                && row.source_symbol == RAW_ROOT
                && row.target_symbol == raw_long_external()
        })
        .unwrap()
        .target_symbol_id;
    Handles {
        root,
        m1,
        target,
        external,
        long_external,
    }
}

fn generation_db(index: &Path, generation: &str) -> PathBuf {
    index
        .join("generations")
        .join(generation)
        .join("index.sqlite")
}

fn read_raw_edges(index: &Path, generation: &str) -> Vec<RawEdge> {
    let conn = Connection::open(generation_db(index, generation)).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT r.id, r.origin, r.source_raw_symbol, r.target_raw_symbol,
                    r.source_symbol_id, r.target_symbol_id, r.source_file_id, f.path,
                    r.is_reference, r.is_implementation, r.is_type_definition, r.is_definition
             FROM symbol_relationships r
             LEFT JOIN files f ON f.id = r.source_file_id
             ORDER BY r.id",
        )
        .unwrap();
    let rows = stmt
        .query_map([], |r| {
            Ok(RawEdge {
                relationship_id: r.get(0)?,
                origin: r.get(1)?,
                source_symbol: r.get(2)?,
                target_symbol: r.get(3)?,
                source_symbol_id: r.get(4)?,
                target_symbol_id: r.get(5)?,
                source_file_id: r.get(6)?,
                source_file: r.get(7)?,
                is_reference: r.get::<_, i64>(8)? != 0,
                is_implementation: r.get::<_, i64>(9)? != 0,
                is_type_definition: r.get::<_, i64>(10)? != 0,
                is_definition: r.get::<_, i64>(11)? != 0,
            })
        })
        .unwrap();
    rows.collect::<rusqlite::Result<Vec<_>>>().unwrap()
}

fn oracle_bfs(
    rows: &[RawEdge],
    root: i64,
    origin: &str,
    direction: RelationshipDirection,
    depth: usize,
) -> (Vec<(i64, usize)>, Vec<RelationshipEdge>) {
    let filtered: Vec<&RawEdge> = rows.iter().filter(|row| row.origin == origin).collect();
    let mut nodes: Vec<(i64, usize)> = vec![(root, 0)];
    let mut depths: BTreeMap<i64, usize> = BTreeMap::from([(root, 0)]);
    let mut edges: Vec<RelationshipEdge> = Vec::new();
    let mut edge_ids: BTreeSet<i64> = BTreeSet::new();
    let mut next = 0usize;
    while next < nodes.len() {
        let (current, current_depth) = nodes[next];
        next += 1;
        if current_depth >= depth {
            continue;
        }
        for row in &filtered {
            let incident = match direction {
                RelationshipDirection::Outgoing => row.source_symbol_id == current,
                RelationshipDirection::Incoming => row.target_symbol_id == current,
            };
            if !incident {
                continue;
            }
            let other = match direction {
                RelationshipDirection::Outgoing => row.target_symbol_id,
                RelationshipDirection::Incoming => row.source_symbol_id,
            };
            if let std::collections::btree_map::Entry::Vacant(entry) = depths.entry(other) {
                entry.insert(current_depth + 1);
                nodes.push((other, current_depth + 1));
            }
            if edge_ids.insert(row.relationship_id) {
                edges.push(row.to_edge());
            }
        }
    }
    (nodes, edges)
}

fn edge_json(edge: &RelationshipEdge) -> Value {
    json!({
        "relationship_id": edge.relationship_id,
        "origin": edge.origin,
        "source_symbol": edge.source_symbol,
        "target_symbol": edge.target_symbol,
        "source_symbol_id": edge.source_symbol_id,
        "target_symbol_id": edge.target_symbol_id,
        "source_file_id": edge.source_file_id,
        "source_file": edge.source_file,
        "is_reference": edge.is_reference,
        "is_implementation": edge.is_implementation,
        "is_type_definition": edge.is_type_definition,
        "is_definition": edge.is_definition,
    })
}

#[derive(Serialize)]
struct ProjectedNode {
    symbol_id: i64,
    depth: usize,
}

#[derive(Serialize)]
struct ProjectedEdge<'a> {
    relationship_id: i64,
    origin: &'a str,
    source_symbol: &'a str,
    target_symbol: &'a str,
    source_symbol_id: i64,
    target_symbol_id: i64,
    source_file_id: Option<i64>,
    source_file: Option<&'a str>,
    is_reference: bool,
    is_implementation: bool,
    is_type_definition: bool,
    is_definition: bool,
}

#[derive(Serialize)]
struct ProjectedCore<'a> {
    root_symbol_id: i64,
    nodes: Vec<ProjectedNode>,
    edges: Vec<ProjectedEdge<'a>>,
}

fn core_projection_bytes(
    root_symbol_id: i64,
    nodes: &[(i64, usize)],
    edges: &[RelationshipEdge],
) -> usize {
    let core = ProjectedCore {
        root_symbol_id,
        nodes: nodes
            .iter()
            .map(|(symbol_id, depth)| ProjectedNode {
                symbol_id: *symbol_id,
                depth: *depth,
            })
            .collect(),
        edges: edges
            .iter()
            .map(|edge| ProjectedEdge {
                relationship_id: edge.relationship_id,
                origin: &edge.origin,
                source_symbol: &edge.source_symbol,
                target_symbol: &edge.target_symbol,
                source_symbol_id: edge.source_symbol_id,
                target_symbol_id: edge.target_symbol_id,
                source_file_id: edge.source_file_id,
                source_file: edge.source_file.as_deref(),
                is_reference: edge.is_reference,
                is_implementation: edge.is_implementation,
                is_type_definition: edge.is_type_definition,
                is_definition: edge.is_definition,
            })
            .collect(),
    };
    serde_json::to_vec(&core).unwrap().len()
}

fn json_core_bytes(body: &Value) -> usize {
    let nodes: Vec<(i64, usize)> = body["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| {
            (
                node["symbol_id"].as_i64().unwrap(),
                node["depth"].as_u64().unwrap() as usize,
            )
        })
        .collect();
    let edges: Vec<RelationshipEdge> = body["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|edge| RelationshipEdge {
            relationship_id: edge["relationship_id"].as_i64().unwrap(),
            origin: edge["origin"].as_str().unwrap().to_string(),
            source_symbol: edge["source_symbol"].as_str().unwrap().to_string(),
            target_symbol: edge["target_symbol"].as_str().unwrap().to_string(),
            source_symbol_id: edge["source_symbol_id"].as_i64().unwrap(),
            target_symbol_id: edge["target_symbol_id"].as_i64().unwrap(),
            source_file_id: edge["source_file_id"].as_i64(),
            source_file: edge["source_file"].as_str().map(str::to_string),
            is_reference: edge["is_reference"].as_bool().unwrap(),
            is_implementation: edge["is_implementation"].as_bool().unwrap(),
            is_type_definition: edge["is_type_definition"].as_bool().unwrap(),
            is_definition: edge["is_definition"].as_bool().unwrap(),
        })
        .collect();
    core_projection_bytes(body["root_symbol_id"].as_i64().unwrap(), &nodes, &edges)
}

struct Fixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    rows_a: Vec<RawEdge>,
    rows_b: Vec<RawEdge>,
    handles_a: Handles,
    handles_b: Handles,
    current_before: Vec<u8>,
}

fn build_fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    let commit_a = create_git_fixture(&repo);
    assert_eq!(commit_a.len(), 40, "fixed Git fixture A commit SHA");
    assert_eq!(fs::read(repo.join(GRAPH_PATH)).unwrap(), GRAPH_BYTES);
    build_index(&IndexOptions::new(&repo, &index)).unwrap();

    let scip_a = tmp.path().join("a.scip");
    let scip_b = tmp.path().join("b.scip");
    fs::write(&scip_a, scip_index_bytes(&repo, GraphVariant::A)).unwrap();
    fs::write(&scip_b, scip_index_bytes(&repo, GraphVariant::B)).unwrap();
    let import = |path: &Path, origin: &str| {
        import_scip(&ScipImportOptions {
            index_dir: index.clone(),
            scip_path: path.to_path_buf(),
            origin: origin.into(),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
        .unwrap()
    };
    import(&scip_a, ORIGIN_A);
    let report_b = import(&scip_b, ORIGIN_B);
    let gen_a = report_b.generation;
    let rows_a = read_raw_edges(&index, &gen_a);
    assert!(!rows_a.is_empty());

    let handles_a = origin_a_handles(&rows_a);

    // Generation B changes only an unrelated file, so SCIP-covered graph
    // documents and both origins are inherited while commit/snapshot pin moves.
    let extra = repo.join(EXTRA_PATH);
    fs::write(&extra, "generation B unrelated content\n").unwrap();
    let commit_b = commit_all(&repo, "fixed #293 extra file B", 1_700_010_100);
    assert_ne!(commit_a, commit_b);
    build_index(&IndexOptions::new(&repo, &index)).unwrap();
    let gen_b = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(gen_a, gen_b);
    let rows_b = read_raw_edges(&index, &gen_b);
    for origin in [ORIGIN_A, ORIGIN_B] {
        assert!(
            rows_b.iter().any(|row| row.origin == origin),
            "origin {origin} inherited into generation B"
        );
    }

    // Dirty live worktree content is never committed/indexed and must never
    // leak into either fixed generation or served responses.
    fs::write(
        repo.join(GRAPH_PATH),
        "int dirty_live_neighborhood(void) { return 99; }\n",
    )
    .unwrap();
    fs::write(
        repo.join(UNICODE_PATH),
        "int dirty_unicode_live(void) { return 88; }\n",
    )
    .unwrap();
    let current_before = fs::read(index.join("CURRENT")).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&current_before).trim(),
        gen_b.as_str()
    );

    let handles_b = origin_a_handles(&rows_b);
    Fixture {
        _tmp: tmp,
        repo,
        index,
        gen_a,
        gen_b,
        rows_a,
        rows_b,
        handles_a,
        handles_b,
        current_before,
    }
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn decode_chunked(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(line_end) = find_subsequence(data, b"\r\n") else {
            return out;
        };
        let line = std::str::from_utf8(&data[..line_end]).unwrap_or("");
        let Ok(size) = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)
        else {
            return out;
        };
        data = &data[line_end + 2..];
        if size == 0 || data.len() < size + 2 {
            return out;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

fn raw_http(port: u16, method: &str, path: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).unwrap();
    stream.flush().unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let header_end = find_subsequence(&raw, b"\r\n\r\n").expect("HTTP headers");
    let headers_text = std::str::from_utf8(&raw[..header_end]).unwrap();
    let status = headers_text
        .split("\r\n")
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .expect("HTTP status");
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
            body = decode_chunked(&body);
        } else if let Some(length) = content_length {
            body.truncate(length.min(body.len()));
        }
    }
    (status, headers, body)
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn get_json(port: u16, path: &str) -> (u16, Vec<(String, String)>, Value) {
    let (status, headers, body) = raw_http(port, "GET", path);
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body)
            .unwrap_or_else(|e| panic!("invalid JSON ({e}): {}", String::from_utf8_lossy(&body)))
    };
    (status, headers, value)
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

fn neighborhood_uri(
    snapshot_id: &str,
    symbol_id: i64,
    origin: &str,
    direction: &str,
    extra: &str,
) -> String {
    format!(
        "{RELATIONSHIP_NEIGHBORHOOD_ENDPOINT}?snapshot_id={}&symbol_id={symbol_id}&origin={}&direction={direction}{extra}",
        query_encode(snapshot_id),
        query_encode(origin),
    )
}

struct TestServer {
    port: u16,
    task: tokio::task::JoinHandle<()>,
}

impl TestServer {
    async fn start(app: axum::Router) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { port, task }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn library_json(
    searcher: &Searcher,
    snapshot_id: &str,
    symbol_id: i64,
    origin: &str,
    direction: RelationshipDirection,
    options: RelationshipNeighborhoodOptions,
) -> Value {
    let result = searcher
        .relationship_neighborhood(snapshot_id, symbol_id, origin, direction, options)
        .unwrap();
    let partial = result.partial.as_ref().map(|partial| {
        json!({
            "reason": partial.reason.as_str(),
            "expanded_nodes": partial.expanded_nodes,
            "unexpanded_nodes": partial.unexpanded_nodes,
        })
    });
    json!({
        "snapshot_id": result.snapshot_id,
        "root_symbol_id": result.root_symbol_id,
        "origin": result.origin,
        "direction": result.direction.as_str(),
        "depth": result.depth,
        "max_nodes": result.max_nodes,
        "max_edges": result.max_edges,
        "max_output_bytes": result.max_output_bytes,
        "nodes": result.nodes.iter().map(|node| json!({"symbol_id": node.symbol_id, "depth": node.depth})).collect::<Vec<_>>(),
        "edges": result.edges.iter().map(edge_json).collect::<Vec<_>>(),
        "output_bytes": result.output_bytes,
        "partial": partial,
        "work": {
            "algorithm": result.work.algorithm,
            "expanded_nodes": result.work.expanded_nodes,
            "unexpanded_nodes": result.work.unexpanded_nodes,
            "adjacency_queries": result.work.adjacency_queries,
            "candidate_rows_read": result.work.candidate_rows_read,
            "candidate_rows_evaluated": result.work.candidate_rows_evaluated,
            "sqlite_vm_steps": result.work.sqlite_vm_steps,
        },
    })
}

fn assert_error(
    status: u16,
    body: &Value,
    expected_status: u16,
    expected_code: &str,
    forbidden: &[&str],
) {
    assert_eq!(status, expected_status, "{body}");
    assert_eq!(body["code"], expected_code, "{body}");
    let retryable = body["retryable"].as_bool().expect("retryable bool");
    assert_eq!(retryable, expected_code == "busy", "{body}");
    assert_eq!(body.as_object().unwrap().len(), 3, "{body}");
    for key in [
        "root_symbol_id",
        "nodes",
        "edges",
        "partial",
        "work",
        "output_bytes",
    ] {
        assert!(
            body.get(key).is_none(),
            "error leaked success field {key}: {body}"
        );
    }
    let text = body.to_string();
    for needle in forbidden {
        assert!(!text.contains(needle), "error leaked {needle:?}: {text}");
    }
}

fn fingerprint_tree(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => panic!("read_dir {}: {error}", dir.display()),
        };
        for entry in entries {
            let entry = entry.unwrap();
            let name = entry.file_name();
            if name == ".reader-leases" {
                continue;
            }
            let path = entry.path();
            let file_type = entry.file_type().unwrap();
            if file_type.is_dir() {
                walk(root, &path, out);
                continue;
            }
            let name = name.to_string_lossy();
            if name.ends_with("-wal") || name.ends_with("-shm") || name == ".lock.sqlite" {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            out.insert(
                rel,
                blake3::hash(&fs::read(&path).unwrap()).to_hex().to_string(),
            );
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn copy_tree(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == ".reader-leases" {
            continue;
        }
        let target = dst.join(&name);
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relationship_neighborhood_http_real_git_scip_two_origins_ab_oracle_and_errors() {
    let fx = build_fixture();
    let pin_a = fx.gen_a.clone();
    let pin_b = fx.gen_b.clone();
    let searcher_b = Searcher::open_generation(&fx.repo, &fx.index, &pin_b).unwrap();
    let searcher_a = Searcher::open_generation(&fx.repo, &fx.index, &pin_a).unwrap();
    let pool_b = SearcherPool::open_generation(&fx.index, &pin_b, 2).unwrap();
    assert!(pool_b.has_reader_lease());
    let app = xref_server::router_with_workers(std::sync::Arc::clone(&pool_b), None, 2, Vec::new());
    let server = TestServer::start(app).await;
    let forbidden_paths = [
        fx._tmp.path().to_string_lossy().into_owned(),
        fx.repo.to_string_lossy().into_owned(),
        fx.index.to_string_lossy().into_owned(),
    ];
    let forbidden_refs: Vec<&str> = forbidden_paths.iter().map(String::as_str).collect();

    // Capabilities: default inventory now 35 endpoints / 33 features / 76 limits.
    let (status, _, caps) = get_json(server.port, "/api/v1/capabilities");
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["snapshot_id"], pin_b.as_str());
    assert_eq!(caps["features"]["relationship_neighborhood"], true);
    assert_eq!(caps["features"]["relationships"], true);
    assert_eq!(caps["endpoints"].as_array().unwrap().len(), 35);
    assert_eq!(caps["features"].as_object().unwrap().len(), 33);
    assert_eq!(caps["limits"].as_object().unwrap().len(), 76);
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == RELATIONSHIP_NEIGHBORHOOD_ENDPOINT));
    assert_eq!(caps["limits"]["relationship_neighborhood_depth_default"], 1);
    assert_eq!(caps["limits"]["relationship_neighborhood_depth_max"], 2);
    assert_eq!(caps["limits"]["relationship_neighborhood_nodes_max"], 64);
    assert_eq!(caps["limits"]["relationship_neighborhood_edges_max"], 100);
    assert_eq!(
        caps["limits"]["relationship_neighborhood_output_bytes_max"],
        262_144
    );
    let caps_text = caps.to_string();
    for forbidden in &forbidden_refs {
        assert!(
            !caps_text.contains(forbidden),
            "capabilities leaked {forbidden}"
        );
    }

    let index_before = fingerprint_tree(&fx.index);
    let repo_before = fingerprint_tree(&fx.repo);

    // Every direction/origin/root/depth combination matches both the #282
    // library JSON and the independent raw SQLite BFS oracle; depth 1 matches
    // #63 relationships_one_hop exactly.
    for (root_id, root_label) in [
        (fx.handles_b.root, "root"),
        (fx.handles_b.m1, "mid"),
        (fx.handles_b.target, "target"),
        (fx.handles_b.external, "external"),
        (fx.handles_b.long_external, "long_external"),
    ] {
        for origin in [ORIGIN_A, ORIGIN_B] {
            for direction in [
                RelationshipDirection::Outgoing,
                RelationshipDirection::Incoming,
            ] {
                for depth in [1usize, 2usize] {
                    let options = RelationshipNeighborhoodOptions {
                        depth,
                        ..Default::default()
                    };
                    let (status, _, body) = get_json(
                        server.port,
                        &neighborhood_uri(
                            &pin_b,
                            root_id,
                            origin,
                            direction.as_str(),
                            if depth == 1 { "" } else { "&depth=2" },
                        ),
                    );
                    assert_eq!(
                        status, 200,
                        "{root_label} {origin} {direction:?} depth={depth}: {body}"
                    );
                    let expected =
                        library_json(&searcher_b, &pin_b, root_id, origin, direction, options);
                    assert_eq!(
                        body, expected,
                        "{root_label} {origin} {direction:?} depth={depth}"
                    );
                    assert_eq!(
                        body["output_bytes"].as_u64().unwrap() as usize,
                        json_core_bytes(&body)
                    );
                    let (oracle_nodes, oracle_edges) =
                        oracle_bfs(&fx.rows_b, root_id, origin, direction, depth);
                    let body_nodes: Vec<(i64, usize)> = body["nodes"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|node| {
                            (
                                node["symbol_id"].as_i64().unwrap(),
                                node["depth"].as_u64().unwrap() as usize,
                            )
                        })
                        .collect();
                    assert_eq!(
                        body_nodes, oracle_nodes,
                        "{root_label} {origin} {direction:?}"
                    );
                    let body_edges: Vec<Value> = body["edges"].as_array().unwrap().clone();
                    let expected_edges: Vec<Value> = oracle_edges.iter().map(edge_json).collect();
                    assert_eq!(
                        body_edges, expected_edges,
                        "{root_label} {origin} {direction:?}"
                    );
                    if depth == 1 {
                        let one_hop = searcher_b
                            .relationships_one_hop(
                                &pin_b,
                                root_id,
                                direction,
                                Some(origin),
                                Some(100),
                            )
                            .unwrap();
                        assert_eq!(
                            body["edges"],
                            json!(one_hop.edges.iter().map(edge_json).collect::<Vec<_>>()),
                            "{root_label} {origin} {direction:?} depth1 one-hop parity"
                        );
                    }
                }
            }
        }
    }

    // Direct HTTP /api/v1/relationships regression and depth-1 edge parity.
    let (status, _, one_hop_http) = get_json(
        server.port,
        &format!(
            "/api/v1/relationships?snapshot_id={}&symbol_id={}&direction=outgoing&origin={}&limit=100",
            query_encode(&pin_b),
            fx.handles_b.root,
            query_encode(ORIGIN_A)
        ),
    );
    assert_eq!(status, 200, "{one_hop_http}");
    let (_, _, depth1) = get_json(
        server.port,
        &neighborhood_uri(&pin_b, fx.handles_b.root, ORIGIN_A, "outgoing", ""),
    );
    assert_eq!(depth1["edges"], one_hop_http["edges"]);
    assert_eq!(one_hop_http["truncated"], false);

    // Unknown origin is a complete root-only 200 result (not partial/error).
    let (status, _, unknown_origin) = get_json(
        server.port,
        &neighborhood_uri(
            &pin_b,
            fx.handles_b.root,
            UNKNOWN_ORIGIN,
            "outgoing",
            "&depth=2",
        ),
    );
    assert_eq!(status, 200, "{unknown_origin}");
    assert_eq!(
        unknown_origin,
        library_json(
            &searcher_b,
            &pin_b,
            fx.handles_b.root,
            UNKNOWN_ORIGIN,
            RelationshipDirection::Outgoing,
            RelationshipNeighborhoodOptions {
                depth: 2,
                ..Default::default()
            }
        )
    );
    assert_eq!(
        unknown_origin["nodes"],
        json!([{"symbol_id": fx.handles_b.root, "depth": 0}])
    );
    assert_eq!(unknown_origin["edges"], json!([]));
    assert_eq!(unknown_origin["partial"], Value::Null);
    assert_eq!(unknown_origin["work"]["expanded_nodes"], 1);
    assert_eq!(unknown_origin["work"]["adjacency_queries"], 1);
    assert_eq!(unknown_origin["work"]["candidate_rows_read"], 0);
    assert_eq!(unknown_origin["work"]["candidate_rows_evaluated"], 0);
    assert_eq!(
        unknown_origin["output_bytes"],
        json_core_bytes(&unknown_origin)
    );

    // Unknown positive handle is typed 404; >2^53 exact decimal is parsed as
    // i64 and reaches unknown-handle 404 (never float rounded to an existing id).
    for raw_symbol in ["999999", "9007199254740993", "9223372036854775807"] {
        let uri = format!(
            "{}?snapshot_id={}&symbol_id={raw_symbol}&origin={}&direction=outgoing",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b),
            query_encode(ORIGIN_A)
        );
        let (status, _, err) = get_json(server.port, &uri);
        assert_error(status, &err, 404, "not_found", &forbidden_refs);
    }

    // K/K+1 node, edge and exact compact-byte budgets.
    let full = library_json(
        &searcher_b,
        &pin_b,
        fx.handles_b.root,
        ORIGIN_A,
        RelationshipDirection::Outgoing,
        RelationshipNeighborhoodOptions {
            depth: 2,
            ..Default::default()
        },
    );
    let full_nodes = full["nodes"].as_array().unwrap().len();
    let full_edges = full["edges"].as_array().unwrap().len();
    let full_bytes = full["output_bytes"].as_u64().unwrap() as usize;
    assert!(full_nodes > 2 && full_edges > 2);
    assert_eq!(full_bytes, json_core_bytes(&full));
    assert_eq!(full["partial"], Value::Null);

    let (status, _, exact_nodes) = get_json(
        server.port,
        &neighborhood_uri(
            &pin_b,
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            &format!("&depth=2&max_nodes={full_nodes}"),
        ),
    );
    assert_eq!(status, 200, "{exact_nodes}");
    assert_eq!(exact_nodes["max_nodes"], full_nodes);
    for key in [
        "snapshot_id",
        "root_symbol_id",
        "origin",
        "direction",
        "depth",
        "nodes",
        "edges",
        "output_bytes",
        "partial",
        "work",
    ] {
        assert_eq!(exact_nodes[key], full[key], "exact_nodes {key}");
    }
    assert_eq!(exact_nodes["partial"], Value::Null);

    let (status, _, over_nodes) = get_json(
        server.port,
        &neighborhood_uri(
            &pin_b,
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            &format!("&depth=2&max_nodes={}", full_nodes - 1),
        ),
    );
    assert_eq!(status, 200, "{over_nodes}");
    assert_eq!(over_nodes["partial"]["reason"], "node_budget");
    assert_eq!(
        over_nodes["nodes"].as_array().unwrap().len(),
        full_nodes - 1
    );
    assert_eq!(over_nodes["output_bytes"], json_core_bytes(&over_nodes));

    let (status, _, exact_edges) = get_json(
        server.port,
        &neighborhood_uri(
            &pin_b,
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            &format!("&depth=2&max_edges={full_edges}"),
        ),
    );
    assert_eq!(status, 200, "{exact_edges}");
    assert_eq!(exact_edges["max_edges"], full_edges);
    for key in [
        "snapshot_id",
        "root_symbol_id",
        "origin",
        "direction",
        "depth",
        "nodes",
        "edges",
        "output_bytes",
        "partial",
        "work",
    ] {
        assert_eq!(exact_edges[key], full[key], "exact_edges {key}");
    }
    assert_eq!(exact_edges["partial"], Value::Null);

    let (status, _, over_edges) = get_json(
        server.port,
        &neighborhood_uri(
            &pin_b,
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            &format!("&depth=2&max_edges={}", full_edges - 1),
        ),
    );
    assert_eq!(status, 200, "{over_edges}");
    assert_eq!(over_edges["partial"]["reason"], "edge_budget");
    assert_eq!(
        over_edges["edges"].as_array().unwrap().len(),
        full_edges - 1
    );
    assert_eq!(over_edges["output_bytes"], json_core_bytes(&over_edges));

    let (status, _, exact_bytes) = get_json(
        server.port,
        &neighborhood_uri(
            &pin_b,
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            &format!("&depth=2&max_output_bytes={full_bytes}"),
        ),
    );
    assert_eq!(status, 200, "{exact_bytes}");
    assert_eq!(exact_bytes["max_output_bytes"], full_bytes);
    for key in [
        "snapshot_id",
        "root_symbol_id",
        "origin",
        "direction",
        "depth",
        "max_nodes",
        "max_edges",
        "nodes",
        "edges",
        "output_bytes",
        "partial",
        "work",
    ] {
        assert_eq!(exact_bytes[key], full[key], "exact_bytes {key}");
    }
    assert_eq!(exact_bytes["partial"], Value::Null);

    let (status, _, over_bytes) = get_json(
        server.port,
        &neighborhood_uri(
            &pin_b,
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            &format!("&depth=2&max_output_bytes={}", full_bytes - 1),
        ),
    );
    assert_eq!(status, 200, "{over_bytes}");
    assert_eq!(over_bytes["partial"]["reason"], "output_byte_budget");
    assert!((over_bytes["output_bytes"].as_u64().unwrap() as usize) < full_bytes);
    assert_eq!(over_bytes["output_bytes"], json_core_bytes(&over_bytes));

    let root_only_bytes = core_projection_bytes(fx.handles_b.root, &[(fx.handles_b.root, 0)], &[]);
    let (status, _, too_small) = get_json(
        server.port,
        &neighborhood_uri(
            &pin_b,
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            &format!("&max_output_bytes={}", root_only_bytes - 1),
        ),
    );
    assert_error(status, &too_small, 400, "bad_request", &forbidden_refs);
    assert!(too_small["error"]
        .as_str()
        .unwrap()
        .contains("smaller than the required root projection"));

    // Pins: exact raw byte-literal compare, wrong/padded/CURRENT rejected 409
    // before symbol/origin/direction/option parsing; generation A pool serves
    // pin A and rejects pin B; dirty live worktree never leaks.
    for bad_pin in [
        pin_a.clone(),
        format!(" {pin_b}"),
        format!("{pin_b} "),
        "CURRENT".to_string(),
        "wrong".to_string(),
    ] {
        let uri = format!(
            "{}?snapshot_id={}&symbol_id={}&origin={}&direction=outgoing",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&bad_pin),
            fx.handles_b.root,
            query_encode(ORIGIN_A)
        );
        let (status, _, err) = get_json(server.port, &uri);
        assert_error(status, &err, 409, "snapshot_mismatch", &forbidden_refs);
    }
    // Query syntax/whitelist errors reject 400 before admission; a valid
    // whitelist with wrong pin wins 409 inside the admission worker over
    // missing/malformed other fields.
    let (status, _, err) = get_json(
        server.port,
        &format!(
            "{}?snapshot_id={}&symbol_id=0&origin=&direction=both&depth=9",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_a)
        ),
    );
    assert_error(status, &err, 409, "snapshot_mismatch", &forbidden_refs);
    let (status, _, err) = get_json(
        server.port,
        &format!(
            "{}?snapshot_id={}&unknown=1",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_a)
        ),
    );
    assert_error(status, &err, 400, "bad_request", &forbidden_refs);
    let (status, _, missing_pin) = get_json(
        server.port,
        &format!(
            "{}?symbol_id=1&origin={}&direction=outgoing",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(ORIGIN_A)
        ),
    );
    assert_error(status, &missing_pin, 400, "bad_request", &forbidden_refs);
    let (status, _, empty_pin) = get_json(
        server.port,
        &format!(
            "{}?snapshot_id=&symbol_id=1&origin={}&direction=outgoing",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(ORIGIN_A)
        ),
    );
    assert_error(status, &empty_pin, 400, "bad_request", &forbidden_refs);

    let pool_a = SearcherPool::open_generation(&fx.index, &pin_a, 2).unwrap();
    let app_a = xref_server::router_with_workers(pool_a, None, 2, Vec::new());
    let server_a = TestServer::start(app_a).await;
    let (status, _, body_a) = get_json(
        server_a.port,
        &neighborhood_uri(&pin_a, fx.handles_a.root, ORIGIN_A, "outgoing", "&depth=2"),
    );
    assert_eq!(status, 200, "{body_a}");
    assert_eq!(
        body_a,
        library_json(
            &searcher_a,
            &pin_a,
            fx.handles_a.root,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            RelationshipNeighborhoodOptions {
                depth: 2,
                ..Default::default()
            }
        )
    );
    let (oracle_nodes_a, oracle_edges_a) = oracle_bfs(
        &fx.rows_a,
        fx.handles_a.root,
        ORIGIN_A,
        RelationshipDirection::Outgoing,
        2,
    );
    let nodes_a: Vec<(i64, usize)> = body_a["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| {
            (
                node["symbol_id"].as_i64().unwrap(),
                node["depth"].as_u64().unwrap() as usize,
            )
        })
        .collect();
    assert_eq!(nodes_a, oracle_nodes_a);
    assert_eq!(
        body_a["edges"],
        json!(oracle_edges_a.iter().map(edge_json).collect::<Vec<_>>())
    );
    assert!(!body_a.to_string().contains("dirty_live_neighborhood"));
    assert!(!body_a.to_string().contains("dirty_unicode_live"));
    assert!(!body_a
        .to_string()
        .contains("generation B unrelated content"));
    let (status, _, err) = get_json(
        server_a.port,
        &neighborhood_uri(&pin_b, fx.handles_a.root, ORIGIN_A, "outgoing", ""),
    );
    assert_error(status, &err, 409, "snapshot_mismatch", &forbidden_refs);

    // Strict query/parameter/option/encoding negative controls -> typed 400.
    let invalid_queries = vec![
        RELATIONSHIP_NEIGHBORHOOD_ENDPOINT.to_string(),
        format!("{}?snapshot_id={pin_b}", RELATIONSHIP_NEIGHBORHOOD_ENDPOINT),
        format!(
            "{}?snapshot_id={}&symbol_id={}&origin={}&direction=outgoing",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b),
            fx.handles_b.root,
            ""
        ),
        format!(
            "{}?snapshot_id={}&symbol_id={}&origin={}&direction=both",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b),
            fx.handles_b.root,
            query_encode(ORIGIN_A)
        ),
        format!(
            "{}?snapshot_id={}&symbol_id={}&origin={}&direction=OUTGOING",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b),
            fx.handles_b.root,
            query_encode(ORIGIN_A)
        ),
        format!(
            "{}?snapshot_id={}&symbol_id={}&origin={}&direction=outgoing&%6Frigin=dup",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b),
            fx.handles_b.root,
            query_encode(ORIGIN_A)
        ),
        format!(
            "{}?snapshot_id={}&symbol_id={}&origin={}&direction=outgoing&symbol_id={}",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b),
            fx.handles_b.root,
            query_encode(ORIGIN_A),
            fx.handles_b.root
        ),
        format!(
            "{}?snapshot_id={}&symbol_id={}&origin={}&direction=outgoing&depth=0",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b),
            fx.handles_b.root,
            query_encode(ORIGIN_A)
        ),
        format!(
            "{}?snapshot_id={}&symbol_id={}&origin={}&direction=outgoing&depth=3",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b),
            fx.handles_b.root,
            query_encode(ORIGIN_A)
        ),
        format!(
            "{}?snapshot_id={}&symbol_id={}&origin={}&direction=outgoing&max_nodes=65",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b),
            fx.handles_b.root,
            query_encode(ORIGIN_A)
        ),
        format!(
            "{}?snapshot_id={}&symbol_id={}&origin={}&direction=outgoing&max_edges=101",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b),
            fx.handles_b.root,
            query_encode(ORIGIN_A)
        ),
        format!(
            "{}?snapshot_id={}&symbol_id={}&origin={}&direction=outgoing&max_output_bytes=262145",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b),
            fx.handles_b.root,
            query_encode(ORIGIN_A)
        ),
        format!(
            "{}?snapshot_id={}&symbol_id={}&origin={}&direction=outgoing&max_nodes=1.5",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b),
            fx.handles_b.root,
            query_encode(ORIGIN_A)
        ),
        format!(
            "{}?snapshot_id={}&symbol_id={}&origin={}&direction=outgoing&max_nodes=+1",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b),
            fx.handles_b.root,
            query_encode(ORIGIN_A)
        ),
        format!(
            "{}?snapshot_id={}&symbol_id={}&origin={}&direction=outgoing&cursor=x",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b),
            fx.handles_b.root,
            query_encode(ORIGIN_A)
        ),
        format!(
            "{}?snapshot_id={}&symbol_id={}&origin={}&direction=outgoing&path=%ZZ",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b),
            fx.handles_b.root,
            query_encode(ORIGIN_A)
        ),
        format!(
            "{}?snapshot_id={}&symbol_id={}&origin={}&direction=outgoing&%72oot=x",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b),
            fx.handles_b.root,
            query_encode(ORIGIN_A)
        ),
    ];
    for uri in invalid_queries {
        let (status, _, err) = get_json(server.port, &uri);
        assert_error(status, &err, 400, "bad_request", &forbidden_refs);
    }
    // Origin NUL is rejected as 400.
    let (status, _, err) = get_json(
        server.port,
        &format!(
            "{}?snapshot_id={}&symbol_id={}&origin=%00&direction=outgoing",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b),
            fx.handles_b.root
        ),
    );
    assert_error(status, &err, 400, "bad_request", &forbidden_refs);
    for raw_symbol in [
        "0",
        "-1",
        "%2B1",
        "1.0",
        "1e2",
        "abc",
        "9223372036854775808",
        "%201",
    ] {
        let uri = format!(
            "{}?snapshot_id={}&symbol_id={raw_symbol}&origin={}&direction=outgoing",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b),
            query_encode(ORIGIN_A)
        );
        let (status, _, err) = get_json(server.port, &uri);
        assert_error(status, &err, 400, "bad_request", &forbidden_refs);
    }
    let (status, _, leading_zero) = get_json(
        server.port,
        &format!(
            "{}?snapshot_id={}&symbol_id=000{}&origin={}&direction=outgoing",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b),
            fx.handles_b.root,
            query_encode(ORIGIN_A)
        ),
    );
    assert_eq!(status, 200, "{leading_zero}");
    assert_eq!(leading_zero["root_symbol_id"], fx.handles_b.root);

    // Method behavior: every non-GET method returns 405 + Allow: GET + empty
    // body with zero query extraction, admission or DB work, even with a
    // malformed query string. Structural query syntax errors also reject 400
    // before admission.
    let (status, _, health_before) = get_json(server.port, "/api/v1/health");
    assert_eq!(status, 200);
    let queue_before = health_before["admission"]["queue_entries_total"]
        .as_u64()
        .unwrap();
    for method in ["HEAD", "POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
        for extra in ["", "&depth=bad&%ZZ"] {
            let uri = format!(
                "{}?snapshot_id={}&symbol_id={}&origin={}&direction=outgoing{extra}",
                RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
                query_encode(&pin_b),
                fx.handles_b.root,
                query_encode(ORIGIN_A)
            );
            let (status, headers, body) = raw_http(server.port, method, &uri);
            assert_eq!(status, 405, "{method} {extra}");
            assert_eq!(header_value(&headers, "allow"), Some("GET"), "{method}");
            assert!(body.is_empty(), "{method} must return an empty body");
        }
    }
    for uri in [
        format!(
            "{}?snapshot_id={}&unknown=1",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b)
        ),
        format!(
            "{}?snapshot_id={}&snapshot_id={}",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b),
            query_encode(&pin_b)
        ),
        format!(
            "{}?snapshot_id={}&%ZZ=1",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b)
        ),
        format!(
            "{}?snapshot_id={}&depth=%ZZ",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
            query_encode(&pin_b)
        ),
    ] {
        let (status, _, err) = get_json(server.port, &uri);
        assert_error(status, &err, 400, "bad_request", &forbidden_refs);
    }
    let (status, _, health_after) = get_json(server.port, "/api/v1/health");
    assert_eq!(status, 200);
    assert_eq!(
        health_after["admission"]["queue_entries_total"]
            .as_u64()
            .unwrap(),
        queue_before,
        "non-GET and structural query syntax errors must not enter admission queue"
    );

    // Worker-side field/value validation runs after pin validation and each
    // ordinary request consumes exactly one admission queue entry; wrong pin
    // keeps 409 snapshot_mismatch priority over malformed selector/options.
    let mut expected_queue = queue_before;
    for extra in [
        "&depth=",
        "&depth=abc",
        "&depth=0",
        "&depth=999999999999999999999999",
        "&max_nodes=0",
        "&max_edges=1.5",
        "&max_output_bytes=262145",
    ] {
        let uri = neighborhood_uri(&pin_b, fx.handles_b.root, ORIGIN_A, "outgoing", extra);
        let (status, _, err) = get_json(server.port, &uri);
        assert_error(status, &err, 400, "bad_request", &forbidden_refs);
        expected_queue += 1;
        let (status, _, health) = get_json(server.port, "/api/v1/health");
        assert_eq!(status, 200);
        assert_eq!(
            health["admission"]["queue_entries_total"].as_u64().unwrap(),
            expected_queue,
            "worker-side semantic 400 must consume one admission entry: {extra}"
        );
    }
    let (status, _, err) = get_json(
        server.port,
        &format!(
            "{}?snapshot_id=wrong&symbol_id=0&origin=&direction=both&depth=9",
            RELATIONSHIP_NEIGHBORHOOD_ENDPOINT
        ),
    );
    assert_error(status, &err, 409, "snapshot_mismatch", &forbidden_refs);
    expected_queue += 1;
    let (status, _, health) = get_json(server.port, "/api/v1/health");
    assert_eq!(status, 200);
    assert_eq!(
        health["admission"]["queue_entries_total"].as_u64().unwrap(),
        expected_queue,
        "wrong pin wins 409 after entering the shared admission worker"
    );

    // Reader/pool lifecycle: every success/error/non-GET leaves both connections.
    assert_eq!(pool_b.available_connections(), 2);
    for _ in 0..2 {
        let (status, _, _) = get_json(
            server.port,
            &neighborhood_uri(&pin_b, fx.handles_b.root, ORIGIN_A, "outgoing", ""),
        );
        assert_eq!(status, 200);
        assert_eq!(pool_b.available_connections(), 2);
    }
    let _ = get_json(
        server.port,
        &neighborhood_uri(&pin_b, 999999, ORIGIN_A, "outgoing", ""),
    );
    assert_eq!(pool_b.available_connections(), 2);

    // Old format-22 copy missing required outgoing/incoming composite origin
    // indexes: fail-closed typed 409 with recovery guidance, no empty success
    // or slow scan; pin priority and unknown handle remain distinct.
    let old_index = fx._tmp.path().join("old-index");
    copy_tree(&fx.index, &old_index);
    {
        let conn = Connection::open(generation_db(&old_index, &pin_b)).unwrap();
        conn.execute("DROP INDEX idx_relationships_source_origin", [])
            .unwrap();
        conn.execute("DROP INDEX idx_relationships_target_origin", [])
            .unwrap();
    }
    let old_pool = SearcherPool::open_generation(&old_index, &pin_b, 2).unwrap();
    let old_app = xref_server::router_with_workers(old_pool, None, 2, Vec::new());
    let old_server = TestServer::start(old_app).await;
    for direction in ["outgoing", "incoming"] {
        let (status, _, err) = get_json(
            old_server.port,
            &neighborhood_uri(&pin_b, fx.handles_b.root, ORIGIN_A, direction, ""),
        );
        assert_error(
            status,
            &err,
            409,
            "relationship_origin_index_missing",
            &forbidden_refs,
        );
        let message = err["error"].as_str().unwrap();
        let expected_index = if direction == "outgoing" {
            "idx_relationships_source_origin"
        } else {
            "idx_relationships_target_origin"
        };
        assert!(message.contains(expected_index), "{message}");
        assert!(message.contains("build a fresh index"), "{message}");
        assert!(message.contains("re-import SCIP"), "{message}");
    }
    let (status, _, err) = get_json(
        old_server.port,
        &neighborhood_uri(&pin_b, 999999, ORIGIN_A, "outgoing", ""),
    );
    assert_error(status, &err, 404, "not_found", &forbidden_refs);
    let (status, _, err) = get_json(
        old_server.port,
        &neighborhood_uri(&pin_a, fx.handles_b.root, ORIGIN_A, "outgoing", ""),
    );
    assert_error(status, &err, 409, "snapshot_mismatch", &forbidden_refs);
    let (status, _, err) = get_json(
        old_server.port,
        &neighborhood_uri(&pin_b, fx.handles_b.root, ORIGIN_A, "both", ""),
    );
    assert_error(status, &err, 400, "bad_request", &forbidden_refs);

    // Serving never mutates CURRENT/index/repo; dirty worktree was not indexed.
    assert_eq!(
        fs::read(fx.index.join("CURRENT")).unwrap(),
        fx.current_before
    );
    assert_eq!(fingerprint_tree(&fx.index), index_before);
    assert_eq!(fingerprint_tree(&fx.repo), repo_before);
}

fn post_raw(port: u16, path: &str, body: &[u8]) -> (u16, Vec<u8>) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body).unwrap();
    stream.flush().unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let header_end = find_subsequence(&raw, b"\r\n\r\n").expect("HTTP headers");
    let headers_text = std::str::from_utf8(&raw[..header_end]).unwrap();
    let status = headers_text
        .split("\r\n")
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .expect("HTTP status");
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
    let mut out = raw[header_end + 4..].to_vec();
    if chunked {
        out = decode_chunked(&out);
    } else if let Some(length) = content_length {
        out.truncate(length.min(out.len()));
    }
    (status, out)
}

fn post_context_tcp(port: u16, snapshot: &str, items: &[Value]) -> (u16, Vec<u8>, Value) {
    let payload = json!({"snapshot_id": snapshot, "items": items});
    let body = serde_json::to_vec(&payload).unwrap();
    let (status, raw) = post_raw(port, "/api/v1/context", &body);
    let value = if raw.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&raw)
            .unwrap_or_else(|e| panic!("invalid JSON ({e}): {}", String::from_utf8_lossy(&raw)))
    };
    (status, raw, value)
}

fn neighborhood_item(
    symbol_id: i64,
    origin: &str,
    direction: &str,
    depth: Option<usize>,
    max_nodes: Option<usize>,
    max_edges: Option<usize>,
    max_output_bytes: Option<usize>,
) -> Value {
    let mut item = json!({
        "kind": "relationship_neighborhood",
        "symbol_id": symbol_id,
        "origin": origin,
        "direction": direction,
    });
    if let Some(depth) = depth {
        item["depth"] = json!(depth);
    }
    if let Some(max_nodes) = max_nodes {
        item["max_nodes"] = json!(max_nodes);
    }
    if let Some(max_edges) = max_edges {
        item["max_edges"] = json!(max_edges);
    }
    if let Some(max_output_bytes) = max_output_bytes {
        item["max_output_bytes"] = json!(max_output_bytes);
    }
    item
}

#[allow(clippy::too_many_arguments)]
fn direct_neighborhood(
    port: u16,
    pin: &str,
    symbol_id: i64,
    origin: &str,
    direction: &str,
    depth: Option<usize>,
    max_nodes: Option<usize>,
    max_edges: Option<usize>,
    max_output_bytes: Option<usize>,
) -> Value {
    let mut extra = String::new();
    if let Some(depth) = depth {
        extra.push_str(&format!("&depth={depth}"));
    }
    if let Some(max_nodes) = max_nodes {
        extra.push_str(&format!("&max_nodes={max_nodes}"));
    }
    if let Some(max_edges) = max_edges {
        extra.push_str(&format!("&max_edges={max_edges}"));
    }
    if let Some(max_output_bytes) = max_output_bytes {
        extra.push_str(&format!("&max_output_bytes={max_output_bytes}"));
    }
    let (status, _, body) = get_json(
        port,
        &neighborhood_uri(pin, symbol_id, origin, direction, &extra),
    );
    assert_eq!(status, 200, "direct neighborhood: {body}");
    body
}

fn assert_batch_envelope(port_bytes: &[u8], batch: &Value, pin: &str) {
    assert_eq!(batch["schema_version"], 1, "{batch}");
    assert_eq!(batch["snapshot_id"], pin, "{batch}");
    assert_eq!(
        batch["response_bytes"].as_u64().unwrap() as usize,
        port_bytes.len(),
        "{batch}"
    );
    let items = batch["items"].as_array().unwrap();
    assert_eq!(
        batch["work"]["items_requested"].as_u64().unwrap() as usize,
        items.len()
    );
    let work = &batch["work"];
    let partition = work["successful_items"].as_u64().unwrap()
        + work["failed_items"].as_u64().unwrap()
        + work["skipped_items"].as_u64().unwrap();
    assert_eq!(partition, items.len() as u64, "{batch}");
    for (index, item) in items.iter().enumerate() {
        assert_eq!(item["index"], index as u64, "{batch}");
        if item["ok"] == true {
            assert!(item.get("data").is_some(), "{batch}");
            assert!(item.get("error").is_none(), "{batch}");
        } else {
            assert!(item.get("data").is_none(), "{batch}");
            assert_eq!(item["error"]["retryable"], false, "{batch}");
        }
    }
}

fn assert_item_error(item: &Value, code: &str) {
    assert_eq!(item["ok"], false, "{item}");
    assert!(item.get("data").is_none(), "{item}");
    assert_eq!(item["error"]["code"], code, "{item}");
    assert_eq!(item["error"]["retryable"], false, "{item}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn context_relationship_neighborhood_real_git_scip_parity_oracle_errors_work() {
    let fx = build_fixture();
    let pin_b = fx.gen_b.clone();
    let pin_a = fx.gen_a.clone();
    let searcher_b = Searcher::open_generation(&fx.repo, &fx.index, &pin_b).unwrap();
    let pool_b = SearcherPool::open_generation(&fx.index, &pin_b, 4).unwrap();
    let app_b =
        xref_server::router_with_workers(std::sync::Arc::clone(&pool_b), None, 4, Vec::new());
    let server_b = TestServer::start(app_b).await;
    let port = server_b.port;
    let forbidden_paths = [
        fx._tmp.path().to_string_lossy().into_owned(),
        fx.repo.to_string_lossy().into_owned(),
        fx.index.to_string_lossy().into_owned(),
    ];
    let forbidden_refs: Vec<&str> = forbidden_paths.iter().map(String::as_str).collect();

    // Independent raw SQLite/BFS oracle and #282 library parity for the full
    // depth-2 root neighborhood used by K/K+1 adjacent bounds below.
    let full = library_json(
        &searcher_b,
        &pin_b,
        fx.handles_b.root,
        ORIGIN_A,
        RelationshipDirection::Outgoing,
        RelationshipNeighborhoodOptions {
            depth: 2,
            ..Default::default()
        },
    );
    let full_nodes = full["nodes"].as_array().unwrap().len();
    let full_edges = full["edges"].as_array().unwrap().len();
    let full_bytes = full["output_bytes"].as_u64().unwrap() as usize;
    let (oracle_nodes, oracle_edges) = oracle_bfs(
        &fx.rows_b,
        fx.handles_b.root,
        ORIGIN_A,
        RelationshipDirection::Outgoing,
        2,
    );
    assert_eq!(full_nodes, oracle_nodes.len(), "{full}");
    assert_eq!(full_edges, oracle_edges.len(), "{full}");
    assert!(full_bytes > 0);
    assert_eq!(full_bytes, json_core_bytes(&full));
    assert!(full_nodes > 2 && full_edges > 2);
    let root_only_bytes = core_projection_bytes(fx.handles_b.root, &[(fx.handles_b.root, 0)], &[]);

    // Mixed batch within the fixed 16-item cap: file + xref + refs +
    // relationships + valid neighborhood parity (incoming/outgoing, depth 1/2,
    // both origins/roots, external handle, unknown origin root-only, and
    // K-1 partial controls). Successful data must equal the same-pin direct
    // GET route field-for-field and the library/oracle projections.
    let mixed_items = vec![
        json!({"kind": "file", "path": GRAPH_PATH, "start_line": 0, "end_line": 2}),
        json!({"kind": "xref", "path": GRAPH_PATH, "line": 0, "character": 4}),
        json!({"kind": "refs", "symbol_id": fx.handles_b.root, "limit": 20}),
        json!({
            "kind": "relationships",
            "symbol_id": fx.handles_b.root,
            "direction": "outgoing",
            "origin": ORIGIN_A,
            "limit": 100
        }),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            None,
            None,
            None,
            None,
        ),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            Some(2),
            None,
            None,
            None,
        ),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "incoming",
            Some(2),
            None,
            None,
            None,
        ),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_B,
            "outgoing",
            None,
            None,
            None,
            None,
        ),
        neighborhood_item(
            fx.handles_b.m1,
            ORIGIN_A,
            "outgoing",
            Some(2),
            None,
            None,
            None,
        ),
        neighborhood_item(
            fx.handles_b.m1,
            ORIGIN_A,
            "incoming",
            Some(2),
            None,
            None,
            None,
        ),
        neighborhood_item(
            fx.handles_b.target,
            ORIGIN_A,
            "outgoing",
            Some(2),
            None,
            None,
            None,
        ),
        neighborhood_item(
            fx.handles_b.external,
            ORIGIN_A,
            "outgoing",
            Some(2),
            None,
            None,
            None,
        ),
        neighborhood_item(
            fx.handles_b.root,
            UNKNOWN_ORIGIN,
            "outgoing",
            Some(2),
            None,
            None,
            None,
        ),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            Some(2),
            Some(full_nodes - 1),
            None,
            None,
        ),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            Some(2),
            None,
            Some(full_edges - 1),
            None,
        ),
        neighborhood_item(
            fx.handles_b.target,
            ORIGIN_A,
            "incoming",
            Some(2),
            None,
            None,
            None,
        ),
    ];
    assert_eq!(mixed_items.len(), 16);
    let (status, raw, batch) = post_context_tcp(port, &pin_b, &mixed_items);
    assert_eq!(status, 200, "{batch}");
    assert_batch_envelope(&raw, &batch, &pin_b);
    assert_eq!(batch["complete"], true, "{batch}");
    assert_eq!(batch["limit_status"]["hit"], false, "{batch}");
    let out = batch["items"].as_array().unwrap();
    // Non-neighborhood pre-existing kinds still match their direct routes.
    let (_, _, direct_file) = get_json(
        port,
        &format!(
            "/api/v1/file?path={}&start_line=0&end_line=2&snapshot_id={}",
            query_encode(GRAPH_PATH),
            query_encode(&pin_b)
        ),
    );
    let (_, _, direct_xref) = get_json(
        port,
        &format!(
            "/api/v1/xref?path={}&line=0&character=4&snapshot_id={}",
            query_encode(GRAPH_PATH),
            query_encode(&pin_b)
        ),
    );
    let (_, _, direct_refs) = get_json(
        port,
        &format!(
            "/api/v1/refs?symbol_id={}&limit=20&snapshot_id={}",
            fx.handles_b.root,
            query_encode(&pin_b)
        ),
    );
    let (_, _, direct_rel) = get_json(
        port,
        &format!(
            "/api/v1/relationships?symbol_id={}&direction=outgoing&origin={}&limit=100&snapshot_id={}",
            fx.handles_b.root,
            query_encode(ORIGIN_A),
            query_encode(&pin_b)
        ),
    );
    assert_eq!(out[0]["data"], direct_file, "{batch}");
    assert_eq!(out[1]["data"], direct_xref, "{batch}");
    assert_eq!(out[2]["data"], direct_refs, "{batch}");
    assert_eq!(out[3]["data"], direct_rel, "{batch}");
    let neighborhood_cases = [
        (
            "root/out/A/default",
            4usize,
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            None,
            None,
            None,
            None,
        ),
        (
            "root/out/A/d2",
            5,
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            Some(2),
            None,
            None,
            None,
        ),
        (
            "root/in/A/d2",
            6,
            fx.handles_b.root,
            ORIGIN_A,
            "incoming",
            Some(2),
            None,
            None,
            None,
        ),
        (
            "root/out/B/d1",
            7,
            fx.handles_b.root,
            ORIGIN_B,
            "outgoing",
            None,
            None,
            None,
            None,
        ),
        (
            "m1/out/A/d2",
            8,
            fx.handles_b.m1,
            ORIGIN_A,
            "outgoing",
            Some(2),
            None,
            None,
            None,
        ),
        (
            "m1/in/A/d2",
            9,
            fx.handles_b.m1,
            ORIGIN_A,
            "incoming",
            Some(2),
            None,
            None,
            None,
        ),
        (
            "target/out/A/d2",
            10,
            fx.handles_b.target,
            ORIGIN_A,
            "outgoing",
            Some(2),
            None,
            None,
            None,
        ),
        (
            "external/out/A/d2",
            11,
            fx.handles_b.external,
            ORIGIN_A,
            "outgoing",
            Some(2),
            None,
            None,
            None,
        ),
        (
            "unknown-origin complete root-only",
            12,
            fx.handles_b.root,
            UNKNOWN_ORIGIN,
            "outgoing",
            Some(2),
            None,
            None,
            None,
        ),
        (
            "node K-1 partial",
            13,
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            Some(2),
            Some(full_nodes - 1),
            None,
            None,
        ),
        (
            "edge K-1 partial",
            14,
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            Some(2),
            None,
            Some(full_edges - 1),
            None,
        ),
        (
            "target/in/A/d2",
            15,
            fx.handles_b.target,
            ORIGIN_A,
            "incoming",
            Some(2),
            None,
            None,
            None,
        ),
    ];
    for (label, index, symbol, origin, direction, depth, nodes, edges, bytes) in neighborhood_cases
    {
        let item = &out[index];
        assert_eq!(item["kind"], "relationship_neighborhood", "{label}: {item}");
        assert_eq!(item["ok"], true, "{label}: {item}");
        let direct = direct_neighborhood(
            port, &pin_b, symbol, origin, direction, depth, nodes, edges, bytes,
        );
        assert_eq!(item["data"], direct, "{label}: context vs direct GET");
        assert_eq!(
            item["data"].as_object().unwrap().len(),
            13,
            "{label}: {item}"
        );
        let lib = library_json(
            &searcher_b,
            &pin_b,
            symbol,
            origin,
            if direction == "incoming" {
                RelationshipDirection::Incoming
            } else {
                RelationshipDirection::Outgoing
            },
            RelationshipNeighborhoodOptions {
                depth: depth.unwrap_or(1),
                max_nodes: nodes.unwrap_or(64),
                max_edges: edges.unwrap_or(100),
                max_output_bytes: bytes.unwrap_or(262_144),
            },
        );
        assert_eq!(item["data"], lib, "{label}: context vs library");
        if !origin.is_empty()
            && origin == ORIGIN_A
            && nodes.is_none()
            && edges.is_none()
            && bytes.is_none()
        {
            let (oracle_nodes, oracle_edges) = oracle_bfs(
                &fx.rows_b,
                symbol,
                origin,
                if direction == "incoming" {
                    RelationshipDirection::Incoming
                } else {
                    RelationshipDirection::Outgoing
                },
                depth.unwrap_or(1),
            );
            let got_nodes: Vec<(i64, usize)> = item["data"]["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|node| {
                    (
                        node["symbol_id"].as_i64().unwrap(),
                        node["depth"].as_u64().unwrap() as usize,
                    )
                })
                .collect();
            assert_eq!(got_nodes, oracle_nodes, "{label}: raw SQLite BFS oracle");
            assert_eq!(
                item["data"]["edges"],
                json!(oracle_edges.iter().map(edge_json).collect::<Vec<_>>()),
                "{label}: raw edge oracle"
            );
        }
        if label == "unknown-origin complete root-only" {
            assert_eq!(
                item["data"]["nodes"],
                json!([{"symbol_id": fx.handles_b.root, "depth": 0}])
            );
            assert_eq!(item["data"]["edges"], json!([]));
            assert_eq!(item["data"]["partial"], Value::Null);
            assert_eq!(item["data"]["origin"], UNKNOWN_ORIGIN);
        }
    }
    let work = &batch["work"];
    assert_eq!(work["file_items_ok"], 1, "{work}");
    assert_eq!(work["xref_items_ok"], 1, "{work}");
    assert_eq!(work["refs_items_ok"], 1, "{work}");
    assert_eq!(work["relationships_items_ok"], 1, "{work}");
    assert_eq!(work["relationship_neighborhood_items_ok"], 12, "{work}");
    assert_eq!(work["successful_items"], 16, "{work}");
    assert_eq!(work["failed_items"], 0, "{work}");
    // Neighborhood metadata reads zero source bytes; mixed batch source work
    // comes only from file/xref/refs (still non-zero here).
    assert!(work["file_bytes_read"].as_u64().unwrap() > 0, "{work}");

    // Neighborhood-only batch: zero source-work bytes and additive per-kind
    // success counter, including an exact raw whitespace/Unicode unknown
    // origin echoed byte-literally without trimming.
    let raw_origin = "  origin raw + 中文@1  ";
    let (status, raw, batch) = post_context_tcp(
        port,
        &pin_b,
        &[
            neighborhood_item(
                fx.handles_b.root,
                ORIGIN_A,
                "outgoing",
                Some(2),
                None,
                None,
                None,
            ),
            neighborhood_item(
                fx.handles_b.root,
                ORIGIN_A,
                "incoming",
                Some(2),
                None,
                None,
                None,
            ),
            neighborhood_item(
                fx.handles_b.root,
                raw_origin,
                "outgoing",
                Some(2),
                None,
                None,
                None,
            ),
        ],
    );
    assert_eq!(status, 200, "{batch}");
    assert_batch_envelope(&raw, &batch, &pin_b);
    assert_eq!(batch["complete"], true, "{batch}");
    assert_eq!(
        batch["work"]["relationship_neighborhood_items_ok"], 3,
        "{batch}"
    );
    assert_eq!(batch["work"]["file_bytes_read"], 0, "{batch}");
    assert_eq!(batch["work"]["successful_items"], 3, "{batch}");
    assert_eq!(batch["items"][2]["data"]["origin"], raw_origin, "{batch}");
    assert_eq!(
        batch["items"][2]["data"]["nodes"].as_array().unwrap().len(),
        1
    );
    assert_eq!(batch["items"][2]["data"]["partial"], Value::Null);

    // Exact K/K+1 node/edge/byte adjacent valid/partial controls plus
    // root-projection-too-small and typed item-local semantic error isolation
    // with valid siblings before and after.
    let root_item = neighborhood_item(
        fx.handles_b.root,
        ORIGIN_A,
        "outgoing",
        Some(2),
        Some(full_nodes),
        None,
        None,
    );
    let k_items = vec![
        root_item.clone(),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            Some(2),
            Some(full_nodes - 1),
            None,
            None,
        ),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            Some(2),
            None,
            Some(full_edges),
            None,
        ),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            Some(2),
            None,
            Some(full_edges - 1),
            None,
        ),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            Some(2),
            None,
            None,
            Some(full_bytes),
        ),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            Some(2),
            None,
            None,
            Some(full_bytes - 1),
        ),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            Some(1),
            None,
            None,
            Some(root_only_bytes - 1),
        ),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            Some(1),
            None,
            None,
            Some(root_only_bytes),
        ),
        neighborhood_item(0, ORIGIN_A, "outgoing", None, None, None, None),
        neighborhood_item(-1, ORIGIN_A, "outgoing", None, None, None, None),
        neighborhood_item(i64::MIN, ORIGIN_A, "outgoing", None, None, None, None),
        neighborhood_item(i64::MAX, ORIGIN_A, "outgoing", None, None, None, None),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "sideways",
            None,
            None,
            None,
            None,
        ),
        neighborhood_item(fx.handles_b.root, ORIGIN_A, "", None, None, None, None),
        neighborhood_item(fx.handles_b.root, "", "outgoing", None, None, None, None),
        neighborhood_item(
            fx.handles_b.root,
            "bad\0origin",
            "outgoing",
            None,
            None,
            None,
            None,
        ),
    ];
    assert_eq!(k_items.len(), 16);
    let (status, raw, batch) = post_context_tcp(port, &pin_b, &k_items);
    assert_eq!(status, 200, "{batch}");
    assert_batch_envelope(&raw, &batch, &pin_b);
    assert_eq!(batch["complete"], true, "{batch}");
    let out = batch["items"].as_array().unwrap();
    for index in [0usize, 1, 2, 3, 4, 5, 7] {
        assert_eq!(out[index]["ok"], true, "index {index}: {}", out[index]);
        let direct = direct_neighborhood(
            port,
            &pin_b,
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            if index == 7 { Some(1) } else { Some(2) },
            match index {
                0 => Some(full_nodes),
                1 => Some(full_nodes - 1),
                _ => None,
            },
            match index {
                2 => Some(full_edges),
                3 => Some(full_edges - 1),
                _ => None,
            },
            match index {
                4 => Some(full_bytes),
                5 => Some(full_bytes - 1),
                6 => Some(root_only_bytes - 1),
                7 => Some(root_only_bytes),
                _ => None,
            },
        );
        assert_eq!(out[index]["data"], direct, "index {index}");
    }
    assert_eq!(out[1]["data"]["partial"]["reason"], "node_budget");
    assert_eq!(out[3]["data"]["partial"]["reason"], "edge_budget");
    assert_eq!(out[5]["data"]["partial"]["reason"], "output_byte_budget");
    assert_eq!(out[7]["data"]["nodes"].as_array().unwrap().len(), 1);
    assert_eq!(out[7]["data"]["edges"], json!([]));
    let too_small = &out[6];
    assert_item_error(too_small, "bad_request");
    assert!(too_small["error"]["error"]
        .as_str()
        .unwrap()
        .contains("smaller than the required root projection"));
    for item in &out[8..11] {
        assert_item_error(item, "bad_request");
    }
    assert_item_error(&out[11], "not_found");
    for item in &out[12..16] {
        assert_item_error(item, "bad_request");
    }
    assert_eq!(
        batch["work"]["relationship_neighborhood_items_ok"], 7,
        "{batch}"
    );
    assert_eq!(batch["work"]["successful_items"], 7, "{batch}");
    assert_eq!(batch["work"]["failed_items"], 9, "{batch}");
    assert_eq!(batch["work"]["file_bytes_read"], 0, "{batch}");

    // Option range strictness: valid/partial boundaries and item-local
    // 0/>max rejections preserving a valid sibling; depth 1/2 both work.
    let option_items = vec![
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            Some(1),
            Some(1),
            Some(1),
            Some(262_144),
        ),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            Some(2),
            Some(64),
            Some(100),
            Some(262_144),
        ),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            Some(0),
            None,
            None,
            None,
        ),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            Some(3),
            None,
            None,
            None,
        ),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            None,
            Some(0),
            None,
            None,
        ),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            None,
            Some(65),
            None,
            None,
        ),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            None,
            None,
            Some(0),
            None,
        ),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            None,
            None,
            Some(101),
            None,
        ),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            None,
            None,
            None,
            Some(0),
        ),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            None,
            None,
            None,
            Some(262_145),
        ),
        neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            Some(1),
            None,
            None,
            None,
        ),
    ];
    let (status, raw, batch) = post_context_tcp(port, &pin_b, &option_items);
    assert_eq!(status, 200, "{batch}");
    assert_batch_envelope(&raw, &batch, &pin_b);
    assert_eq!(batch["complete"], true, "{batch}");
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out[0]["ok"], true, "{out:?}");
    assert_eq!(out[0]["data"]["depth"], 1);
    assert_eq!(out[0]["data"]["max_nodes"], 1);
    assert_eq!(out[0]["data"]["max_edges"], 1);
    assert_eq!(out[0]["data"]["nodes"].as_array().unwrap().len(), 1);
    assert_eq!(out[0]["data"]["partial"]["reason"], "node_budget");
    assert_eq!(out[1]["ok"], true, "{out:?}");
    assert_eq!(out[1]["data"]["depth"], 2);
    assert_eq!(out[1]["data"]["max_nodes"], 64);
    assert_eq!(out[1]["data"]["max_edges"], 100);
    assert_eq!(out[1]["data"]["max_output_bytes"], 262_144);
    for item in &out[2..10] {
        assert_item_error(item, "bad_request");
    }
    assert_eq!(out[10]["ok"], true, "{out:?}");
    assert_eq!(out[10]["data"]["depth"], 1);
    assert_eq!(out[10]["data"]["max_nodes"], 64);
    assert_eq!(out[10]["data"]["max_edges"], 100);
    assert_eq!(out[10]["data"]["max_output_bytes"], 262_144);
    assert_eq!(
        batch["work"]["relationship_neighborhood_items_ok"], 3,
        "{batch}"
    );

    // Structural request-level errors reject the whole batch 400 with no items
    // and never pollute sibling validation; unknown pin is 409 snapshot_mismatch
    // before any item work (never CURRENT fallback).
    for bad_item in [
        json!({"kind": "relationship_neighborhood", "symbol_id": fx.handles_b.root, "direction": "outgoing"}),
        json!({"kind": "relationship_neighborhood", "origin": ORIGIN_A, "direction": "outgoing"}),
        json!({"kind": "relationship_neighborhood", "symbol_id": fx.handles_b.root, "origin": ORIGIN_A}),
        json!({"kind": "relationship_neighborhood", "symbol_id": fx.handles_b.root, "origin": ORIGIN_A, "direction": "outgoing", "depth": null}),
        json!({"kind": "relationship_neighborhood", "symbol_id": fx.handles_b.root, "origin": ORIGIN_A, "direction": "outgoing", "max_nodes": null}),
        json!({"kind": "relationship_neighborhood", "symbol_id": fx.handles_b.root, "origin": ORIGIN_A, "direction": "outgoing", "max_edges": "100"}),
        json!({"kind": "relationship_neighborhood", "symbol_id": fx.handles_b.root, "origin": ORIGIN_A, "direction": "outgoing", "max_output_bytes": 1.5}),
        json!({"kind": "relationship_neighborhood", "symbol_id": fx.handles_b.root, "origin": ORIGIN_A, "direction": "outgoing", "depth": -1}),
        json!({"kind": "relationship_neighborhood", "symbol_id": fx.handles_b.root, "origin": 1, "direction": "outgoing"}),
        json!({"kind": "relationship_neighborhood", "symbol_id": "1", "origin": ORIGIN_A, "direction": "outgoing"}),
        json!({"kind": "relationship_neighborhood", "symbol_id": fx.handles_b.root, "origin": ORIGIN_A, "direction": 1}),
        json!({"kind": "relationship_neighborhood", "symbol_id": fx.handles_b.root, "origin": ORIGIN_A, "direction": "outgoing", "snapshot_id": pin_b}),
        json!({"kind": "relationship_neighborhood", "symbol_id": fx.handles_b.root, "origin": ORIGIN_A, "direction": "outgoing", "root": "/tmp"}),
        json!({"kind": "relationship_neighborhood", "symbol_id": fx.handles_b.root, "origin": ORIGIN_A, "direction": "outgoing", "cursor": "x"}),
        json!({"kind": "relationship_neighborhood", "symbol_id": fx.handles_b.root, "origin": ORIGIN_A, "direction": "outgoing", "pin": pin_b}),
        json!({"kind": "relationship_neighborhood", "symbol_id": fx.handles_b.root, "origin": ORIGIN_A, "direction": "outgoing", "extra": 1}),
    ] {
        let (status, raw, err) = post_context_tcp(port, &pin_b, &[bad_item]);
        assert_eq!(status, 400, "{}", String::from_utf8_lossy(&raw));
        assert_eq!(err["code"], "bad_request", "{err}");
        assert!(err.get("items").is_none(), "{err}");
    }
    // Raw wire float/exponent/out-of-i64 symbol id rejected before item work.
    for raw_item in [
        format!(
            r#"{{"snapshot_id":"{pin_b}","items":[{{"kind":"relationship_neighborhood","symbol_id":1.0,"origin":"{ORIGIN_A}","direction":"outgoing"}}]}}"#
        ),
        format!(
            r#"{{"snapshot_id":"{pin_b}","items":[{{"kind":"relationship_neighborhood","symbol_id":1e2,"origin":"{ORIGIN_A}","direction":"outgoing"}}]}}"#
        ),
        format!(
            r#"{{"snapshot_id":"{pin_b}","items":[{{"kind":"relationship_neighborhood","symbol_id":9223372036854775808,"origin":"{ORIGIN_A}","direction":"outgoing"}}]}}"#
        ),
    ] {
        let (status, raw) = post_raw(port, "/api/v1/context", raw_item.as_bytes());
        let err: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(status, 400, "{raw_item}: {err}");
        assert_eq!(err["code"], "bad_request", "{err}");
        assert!(err.get("items").is_none(), "{err}");
    }
    for bad_pin in [
        pin_a.clone(),
        format!(" {pin_b}"),
        format!("{pin_b} "),
        "CURRENT".to_string(),
        "wrong".to_string(),
    ] {
        let (status, raw, err) = post_context_tcp(
            port,
            &bad_pin,
            &[
                json!({"kind": "file", "path": GRAPH_PATH}),
                neighborhood_item(
                    fx.handles_b.root,
                    ORIGIN_A,
                    "sideways",
                    None,
                    None,
                    None,
                    None,
                ),
            ],
        );
        assert_eq!(status, 409, "{}", String::from_utf8_lossy(&raw));
        assert_eq!(err["code"], "snapshot_mismatch", "{err}");
        assert!(err.get("items").is_none(), "{err}");
        for forbidden in &forbidden_refs {
            assert!(!err.to_string().contains(forbidden), "{err}");
        }
    }

    // Generation A server serves the same context item parity for pin A and
    // rejects pin B with batch 409 snapshot_mismatch (never crosses generations).
    let searcher_a = Searcher::open_generation(&fx.repo, &fx.index, &pin_a).unwrap();
    let pool_a = SearcherPool::open_generation(&fx.index, &pin_a, 2).unwrap();
    let app_a = xref_server::router_with_workers(pool_a, None, 2, Vec::new());
    let server_a = TestServer::start(app_a).await;
    let (status, raw, batch_a) = post_context_tcp(
        server_a.port,
        &pin_a,
        &[neighborhood_item(
            fx.handles_a.root,
            ORIGIN_A,
            "outgoing",
            Some(2),
            None,
            None,
            None,
        )],
    );
    assert_eq!(status, 200, "{batch_a}");
    assert_batch_envelope(&raw, &batch_a, &pin_a);
    let direct_a = direct_neighborhood(
        server_a.port,
        &pin_a,
        fx.handles_a.root,
        ORIGIN_A,
        "outgoing",
        Some(2),
        None,
        None,
        None,
    );
    assert_eq!(batch_a["items"][0]["data"], direct_a, "{batch_a}");
    assert_eq!(
        batch_a["items"][0]["data"],
        library_json(
            &searcher_a,
            &pin_a,
            fx.handles_a.root,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            RelationshipNeighborhoodOptions {
                depth: 2,
                ..Default::default()
            }
        )
    );
    let (status, raw, err) = post_context_tcp(
        server_a.port,
        &pin_b,
        &[neighborhood_item(
            fx.handles_a.root,
            ORIGIN_A,
            "outgoing",
            None,
            None,
            None,
            None,
        )],
    );
    assert_eq!(status, 409, "{}", String::from_utf8_lossy(&raw));
    assert_eq!(err["code"], "snapshot_mismatch", "{err}");
    assert!(err.get("items").is_none(), "{err}");

    // Old format-22 copy missing both composite origin indexes: neighborhood
    // items fail closed item-locally 409 relationship_origin_index_missing
    // without fallback/empty success, while file sibling succeeds; wrong pin
    // stays batch 409 before any item work.
    let old_index = fx._tmp.path().join("old-context-index");
    copy_tree(&fx.index, &old_index);
    {
        let conn = Connection::open(generation_db(&old_index, &pin_b)).unwrap();
        conn.execute("DROP INDEX idx_relationships_source_origin", [])
            .unwrap();
        conn.execute("DROP INDEX idx_relationships_target_origin", [])
            .unwrap();
    }
    let old_pool = SearcherPool::open_generation(&old_index, &pin_b, 2).unwrap();
    let old_app = xref_server::router_with_workers(old_pool, None, 2, Vec::new());
    let old_server = TestServer::start(old_app).await;
    let (status, raw, old_batch) = post_context_tcp(
        old_server.port,
        &pin_b,
        &[
            json!({"kind": "file", "path": GRAPH_PATH, "start_line": 0, "end_line": 1}),
            neighborhood_item(
                fx.handles_b.root,
                ORIGIN_A,
                "outgoing",
                None,
                None,
                None,
                None,
            ),
            neighborhood_item(
                fx.handles_b.root,
                ORIGIN_A,
                "incoming",
                None,
                None,
                None,
                None,
            ),
            neighborhood_item(
                fx.handles_b.root,
                UNKNOWN_ORIGIN,
                "outgoing",
                None,
                None,
                None,
                None,
            ),
            neighborhood_item(
                fx.handles_b.root,
                ORIGIN_A,
                "sideways",
                None,
                None,
                None,
                None,
            ),
            neighborhood_item(999999, ORIGIN_A, "outgoing", None, None, None, None),
            json!({"kind": "file", "path": GRAPH_PATH, "start_line": 0, "end_line": 1}),
        ],
    );
    assert_eq!(status, 200, "{old_batch}");
    assert_batch_envelope(&raw, &old_batch, &pin_b);
    assert_eq!(old_batch["complete"], true, "{old_batch}");
    let out = old_batch["items"].as_array().unwrap();
    assert_eq!(out[0]["ok"], true, "{out:?}");
    assert_eq!(out[6]["ok"], true, "{out:?}");
    for (index, direction) in [(1usize, "outgoing"), (2, "incoming"), (3, "outgoing")] {
        let item = &out[index];
        assert_item_error(item, "relationship_origin_index_missing");
        let message = item["error"]["error"].as_str().unwrap();
        let expected_index = if direction == "outgoing" {
            "idx_relationships_source_origin"
        } else {
            "idx_relationships_target_origin"
        };
        assert!(message.contains(expected_index), "{message}");
        assert!(message.contains("fresh index"), "{message}");
        assert!(message.contains("re-import SCIP"), "{message}");
        for forbidden in &forbidden_refs {
            assert!(!item.to_string().contains(forbidden), "{item}");
        }
    }
    assert_item_error(&out[4], "bad_request");
    assert_item_error(&out[5], "not_found");
    assert_eq!(old_batch["work"]["relationship_neighborhood_items_ok"], 0);
    assert_eq!(old_batch["work"]["file_items_ok"], 2);
    let (status, raw, err) = post_context_tcp(
        old_server.port,
        &pin_a,
        &[neighborhood_item(
            fx.handles_b.root,
            ORIGIN_A,
            "outgoing",
            None,
            None,
            None,
            None,
        )],
    );
    assert_eq!(status, 409, "{}", String::from_utf8_lossy(&raw));
    assert_eq!(err["code"], "snapshot_mismatch", "{err}");
    assert!(err.get("items").is_none(), "{err}");

    // Capabilities remain unchanged by the additive HTTP item kind/counter.
    let (status, _, caps) = get_json(port, "/api/v1/capabilities");
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["features"]["context_batch"], true);
    assert_eq!(caps["features"]["relationship_neighborhood"], true);
    assert!(caps["features"]
        .get("context_relationship_neighborhood")
        .is_none());
    assert!(caps["limits"]
        .get("context_relationship_neighborhood_items_max")
        .is_none());
}

fn build_dense_neighborhood_fixture() -> (tempfile::TempDir, tempfile::TempDir, String, i64) {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write_dense_file(root.path(), "demo.c", "int src(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let source = format!("cxx . demo/ Source_{}#", "s".repeat(12_000));
    let target_prefix = format!("cxx . demo/ Target_{}_", "t".repeat(12_000));
    let relationships: Vec<Relationship> = (0..105)
        .map(|index| Relationship {
            symbol: format!("{target_prefix}{index:03}#"),
            is_reference: true,
            ..Default::default()
        })
        .collect();
    let doc = Document {
        relative_path: "demo.c".into(),
        position_encoding: protobuf::EnumOrUnknown::new(
            PositionEncoding::UTF8CodeUnitOffsetFromLineStart,
        ),
        occurrences: vec![Occurrence {
            range: vec![0, 4, 0, 7],
            symbol: source.clone(),
            symbol_roles: 1,
            ..Default::default()
        }],
        symbols: vec![SymbolInformation {
            symbol: source,
            relationships,
            ..Default::default()
        }],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", root.path().display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc],
        ..Default::default()
    };
    let scip_path = root.path().join("dense-neighborhood.scip");
    fs::write(&scip_path, index.write_to_bytes().unwrap()).unwrap();
    import_scip(&ScipImportOptions {
        index_dir: idx.path().to_path_buf(),
        scip_path,
        origin: "A".into(),
        strict: false,
        trusted: false,
        source_manifest: None,
    })
    .unwrap();
    let pool = SearcherPool::open(idx.path(), 4).unwrap();
    let snapshot = pool.snapshot_id().to_string();
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    let rows = searcher.store().scip_relationships(Some("A")).unwrap();
    let source_id = rows
        .first()
        .expect("dense neighborhood relationship row")
        .source_symbol_id;
    // Drop the pool before moving ownership to caller? Keep index open by
    // reopening in caller; return snapshot/source only.
    drop(pool);
    (root, idx, snapshot, source_id)
}

fn write_dense_file(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn context_relationship_neighborhood_dense_large_fields_hit_batch_response_cap_with_zero_source_work(
) {
    let (_root, idx, snapshot, source_id) = build_dense_neighborhood_fixture();
    let pool = SearcherPool::open(idx.path(), 4).unwrap();
    let app = xref_server::router_with_workers(pool, None, 4, Vec::new());
    let server = TestServer::start(app).await;
    let port = server.port;

    let item = neighborhood_item(source_id, "A", "outgoing", None, None, None, Some(262_144));
    // Single direct GET and library projection confirm the large raw-field
    // output stays inside the per-item graph byte cap (never truncated).
    let direct = direct_neighborhood(
        port,
        &snapshot,
        source_id,
        "A",
        "outgoing",
        None,
        None,
        None,
        Some(262_144),
    );
    assert_eq!(direct.as_object().unwrap().len(), 13, "{direct}");
    assert_eq!(direct["output_bytes"], json_core_bytes(&direct));
    assert!(
        direct["output_bytes"].as_u64().unwrap() as usize > 200_000,
        "dense item must exercise a large near-256 KiB output: {}",
        direct["output_bytes"]
    );
    assert!(
        direct["partial"].is_object(),
        "dense raw fields must report partial: {direct}"
    );
    let searcher = Searcher::open(_root.path(), idx.path()).unwrap();
    let lib = library_json(
        &searcher,
        &snapshot,
        source_id,
        "A",
        RelationshipDirection::Outgoing,
        RelationshipNeighborhoodOptions {
            max_output_bytes: 262_144,
            ..Default::default()
        },
    );
    assert_eq!(direct, lib, "direct GET vs library");
    assert!(
        direct["output_bytes"].as_u64().unwrap() as usize <= 262_144,
        "{direct}"
    );

    // 16 identical high-output items: earlier legal siblings succeed, the full
    // serialized item that would exceed the remaining shared 2 MiB response
    // budget becomes the existing typed batch_limit_exceeded (no data, never
    // truncated fake success), later items are typed skipped; source work is 0.
    let items = vec![item; 16];
    let (status, raw, batch) = post_context_tcp(port, &snapshot, &items);
    assert_eq!(status, 200, "{batch}");
    assert_batch_envelope(&raw, &batch, &snapshot);
    assert_eq!(batch["complete"], false, "{batch}");
    assert_eq!(batch["limit_status"]["hit"], true, "{batch}");
    assert_eq!(batch["limit_status"]["kind"], "response_bytes", "{batch}");
    assert_eq!(batch["limit_status"]["limit"], 2 * 1024 * 1024, "{batch}");
    assert!(batch["response_bytes"].as_u64().unwrap() <= 2 * 1024 * 1024);
    assert_eq!(
        batch["response_bytes"].as_u64().unwrap() as usize,
        raw.len()
    );
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out.len(), 16);
    let successes: Vec<usize> = out
        .iter()
        .enumerate()
        .filter(|(_, item)| item["ok"] == true)
        .map(|(index, _)| index)
        .collect();
    assert!(!successes.is_empty(), "{out:?}");
    assert!(successes.len() < 16, "{out:?}");
    for index in &successes {
        let data = &out[*index]["data"];
        assert_eq!(
            data, &direct,
            "successful item {index} data equals direct GET"
        );
        assert_eq!(out[*index]["kind"], "relationship_neighborhood");
    }
    let limited = out
        .iter()
        .find(|item| item["ok"] == false && item["error"]["code"] == "batch_limit_exceeded")
        .expect("typed response_bytes limit item");
    assert_item_error_code_retryable(limited, "batch_limit_exceeded", false);
    assert_eq!(limited["error"]["limit"]["kind"], "response_bytes");
    assert_eq!(limited["error"]["limit"]["limit"], 2 * 1024 * 1024);
    let skipped = out.iter().skip(successes.len()).all(|item| {
        item["ok"] == false
            && item["error"]["code"] == "batch_limit_exceeded"
            && item.get("data").is_none()
    });
    assert!(skipped, "{out:?}");
    assert_eq!(
        batch["work"]["relationship_neighborhood_items_ok"],
        successes.len() as u64
    );
    assert_eq!(batch["work"]["successful_items"], successes.len() as u64);
    assert!(batch["work"]["failed_items"].as_u64().unwrap() >= 1);
    assert!(batch["work"]["skipped_items"].as_u64().unwrap() >= 1);
    assert_eq!(batch["work"]["file_bytes_read"], 0, "{batch}");
}

fn assert_item_error_code_retryable(item: &Value, code: &str, retryable: bool) {
    assert_eq!(item["ok"], false, "{item}");
    assert!(item.get("data").is_none(), "{item}");
    assert_eq!(item["error"]["code"], code, "{item}");
    assert_eq!(item["error"]["retryable"], retryable, "{item}");
}
