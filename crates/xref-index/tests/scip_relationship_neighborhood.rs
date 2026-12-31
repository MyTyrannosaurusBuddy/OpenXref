//! Bounded fixed-snapshot raw SCIP relationship neighborhood tests (#282).
//!
//! Real public temporary Git repository + the existing SCIP importer produce
//! two origins with overlapping raw local names, external placeholders,
//! diamond/cycle/self-loop/parallel evidence and an origin replacement. The
//! query result is checked against an independent SQLite raw-row BFS oracle.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use protobuf::Message;
use scip::types::{
    Document, Index, Metadata, Occurrence, PositionEncoding, Relationship, SymbolInformation,
};
use serde_json::{json, Value};
use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};
use xref_index::relationship_neighborhood::{
    RelationshipNeighborhood, RelationshipNeighborhoodError, RelationshipNeighborhoodOptions,
    RelationshipNeighborhoodPartialReason, MAX_RELATIONSHIP_NEIGHBORHOOD_EDGES,
    MAX_RELATIONSHIP_NEIGHBORHOOD_NODES, MAX_RELATIONSHIP_NEIGHBORHOOD_OUTPUT_BYTES,
};
use xref_index::search::Searcher;
use xref_index::store::{RelationshipDirection, RelationshipEdge, MAX_RELATIONSHIP_LIMIT};

const ORIGIN_A: &str = "producer-a@1";
const ORIGIN_B: &str = "producer-b@1";
const UNKNOWN_ORIGIN: &str = "producer-unknown@9";
const GRAPH_PATH: &str = "src/graph.c";
const UNICODE_PATH: &str = "src/中文 空格 +a+%2B.c";
const RAW_ROOT: &str = "cxx . src/graph.c/ root_sym#";
const RAW_M1: &str = "local 0";
const RAW_M2: &str = "local 1";
const RAW_TARGET: &str = "local 2";
const RAW_UNICODE_EXTERNAL: &str = "cxx . external/ 中文 空格 + %2B#";
const COMMIT_SHA: &str = "bbc849bbd26db9e36013e9b68e989228818d0177";

const GRAPH_BYTES: &[u8] =
    b"int root_sym(void) { return 0; }\r\nint helper_one(void) { return 1; }\r\nint helper_two(void) { return 2; }\r\nint target_sym(void) { return 3; }\r\n";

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
    // Persisted byte-exact cross-platform settings.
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
    ACleared,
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
                // Parallel raw evidence: same endpoints, different flags.
                rel(RAW_TARGET, true, true, false, false),
                rel(RAW_TARGET, true, false, true, false),
            ],
            vec![rel(RAW_TARGET, false, true, false, false)],
            vec![
                // Cycle back edge plus a real self-loop.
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
        GraphVariant::ACleared => (Vec::new(), Vec::new(), Vec::new(), Vec::new()),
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
    source_file_id: Option<i64>,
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
            source_file_id: self.source_file_id,
            source_file: self.source_file.clone(),
            is_reference: self.is_reference,
            is_implementation: self.is_implementation,
            is_type_definition: self.is_type_definition,
            is_definition: self.is_definition,
        }
    }
}

fn generation_path(index: &Path, generation: &str) -> PathBuf {
    index
        .join("generations")
        .join(generation)
        .join("index.sqlite")
}

fn read_raw_edges(index: &Path, generation: &str) -> Vec<RawEdge> {
    let conn = rusqlite::Connection::open(generation_path(index, generation)).unwrap();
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

fn raw_edge_id(rows: &[RawEdge], origin: &str, source: &str, target: &str) -> i64 {
    rows.iter()
        .find(|row| {
            row.origin == origin && row.source_symbol == source && row.target_symbol == target
        })
        .unwrap_or_else(|| panic!("missing raw edge {origin} {source} -> {target}"))
        .relationship_id
}

fn raw_edges_matching<'a>(
    rows: &'a [RawEdge],
    origin: &str,
    source: &str,
    target: &str,
) -> Vec<&'a RawEdge> {
    rows.iter()
        .filter(|row| {
            row.origin == origin && row.source_symbol == source && row.target_symbol == target
        })
        .collect()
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

struct Fixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    index: PathBuf,
    commit: String,
    generation_ab: String,
    generation_current: String,
    rows_ab: Vec<RawEdge>,
    rows_current: Vec<RawEdge>,
    root_a: i64,
    root_b: i64,
    m1_a: i64,
    m1_b: i64,
    m2_a: i64,
    target_a: i64,
    target_b: i64,
    external_a: i64,
    external_b: i64,
    long_external_a: i64,
}

fn build_fixture(replace_a: bool) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    let commit = create_git_fixture(&repo);
    assert_eq!(commit, COMMIT_SHA, "fixed Git fixture commit SHA");
    assert_eq!(
        fs::read(repo.join(GRAPH_PATH)).unwrap(),
        GRAPH_BYTES,
        "CRLF fixture bytes must be pinned verbatim"
    );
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
    let generation_ab = report_b.generation;
    let rows_ab = read_raw_edges(&index, &generation_ab);
    assert!(!rows_ab.is_empty());

    let root_a = rows_ab
        .iter()
        .find(|row| row.origin == ORIGIN_A && row.source_symbol == RAW_ROOT)
        .unwrap()
        .source_symbol_id;
    let root_b = rows_ab
        .iter()
        .find(|row| row.origin == ORIGIN_B && row.source_symbol == RAW_ROOT)
        .unwrap()
        .source_symbol_id;
    assert_eq!(root_a, root_b, "shared global SCIP source handle");
    let m1_a = rows_ab
        .iter()
        .find(|row| {
            row.origin == ORIGIN_A && row.source_symbol == RAW_ROOT && row.target_symbol == RAW_M1
        })
        .unwrap()
        .target_symbol_id;
    let m1_b = rows_ab
        .iter()
        .find(|row| {
            row.origin == ORIGIN_B && row.source_symbol == RAW_ROOT && row.target_symbol == RAW_M1
        })
        .unwrap()
        .target_symbol_id;
    assert_ne!(m1_a, m1_b, "same raw local name is origin-scoped");
    let m2_a = rows_ab
        .iter()
        .find(|row| {
            row.origin == ORIGIN_A && row.source_symbol == RAW_ROOT && row.target_symbol == RAW_M2
        })
        .unwrap()
        .target_symbol_id;
    let target_a = rows_ab
        .iter()
        .find(|row| {
            row.origin == ORIGIN_A && row.source_symbol == RAW_M1 && row.target_symbol == RAW_TARGET
        })
        .unwrap()
        .target_symbol_id;
    let target_b = rows_ab
        .iter()
        .find(|row| {
            row.origin == ORIGIN_B && row.source_symbol == RAW_M1 && row.target_symbol == RAW_TARGET
        })
        .unwrap()
        .target_symbol_id;
    assert_ne!(target_a, target_b, "same raw local target is origin-scoped");
    let external_a = rows_ab
        .iter()
        .find(|row| {
            row.origin == ORIGIN_A
                && row.source_symbol == RAW_ROOT
                && row.target_symbol == RAW_UNICODE_EXTERNAL
        })
        .unwrap()
        .target_symbol_id;
    let external_b = rows_ab
        .iter()
        .find(|row| {
            row.origin == ORIGIN_B
                && row.source_symbol == RAW_ROOT
                && row.target_symbol == RAW_UNICODE_EXTERNAL
        })
        .unwrap()
        .target_symbol_id;
    let long_external_a = rows_ab
        .iter()
        .find(|row| {
            row.origin == ORIGIN_A
                && row.source_symbol == RAW_ROOT
                && row.target_symbol == raw_long_external()
        })
        .unwrap()
        .target_symbol_id;

    let generation_current = if replace_a {
        let scip_cleared = tmp.path().join("a-cleared.scip");
        fs::write(
            &scip_cleared,
            scip_index_bytes(&repo, GraphVariant::ACleared),
        )
        .unwrap();
        let report = import(&scip_cleared, ORIGIN_A);
        assert_ne!(report.generation, generation_ab);
        report.generation
    } else {
        generation_ab.clone()
    };
    let rows_current = if generation_current == generation_ab {
        rows_ab.clone()
    } else {
        read_raw_edges(&index, &generation_current)
    };

    Fixture {
        _tmp: tmp,
        repo,
        index,
        commit,
        generation_ab,
        generation_current,
        rows_ab,
        rows_current,
        root_a,
        root_b,
        m1_a,
        m1_b,
        m2_a,
        target_a,
        target_b,
        external_a,
        external_b,
        long_external_a,
    }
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

fn projection_bytes(
    root_symbol_id: i64,
    nodes: &[(i64, usize)],
    edges: &[RelationshipEdge],
) -> usize {
    let value = json!({
        "root_symbol_id": root_symbol_id,
        "nodes": nodes
            .iter()
            .map(|(symbol_id, depth)| json!({"symbol_id": symbol_id, "depth": depth}))
            .collect::<Vec<_>>(),
        "edges": edges.iter().map(edge_json).collect::<Vec<_>>(),
    });
    serde_json::to_vec(&value).unwrap().len()
}

fn result_projection_bytes(result: &RelationshipNeighborhood) -> usize {
    let nodes: Vec<(i64, usize)> = result
        .nodes
        .iter()
        .map(|node| (node.symbol_id, node.depth))
        .collect();
    projection_bytes(result.root_symbol_id, &nodes, &result.edges)
}

fn assert_invariants(result: &RelationshipNeighborhood) {
    assert_eq!(result.output_bytes, result_projection_bytes(result));
    assert!(result.output_bytes <= result.max_output_bytes);
    assert!(result.nodes.len() <= result.max_nodes);
    assert!(result.edges.len() <= result.max_edges);
    assert_eq!(
        result.nodes.first().unwrap().symbol_id,
        result.root_symbol_id
    );
    assert_eq!(result.nodes.first().unwrap().depth, 0);
    let mut node_ids = BTreeSet::new();
    for node in &result.nodes {
        assert!(
            node_ids.insert(node.symbol_id),
            "duplicate node {}",
            node.symbol_id
        );
        assert!(node.depth <= result.depth);
    }
    let mut edge_ids = BTreeSet::new();
    for edge in &result.edges {
        assert!(
            edge_ids.insert(edge.relationship_id),
            "duplicate edge {}",
            edge.relationship_id
        );
        assert_eq!(edge.origin, result.origin);
        assert_eq!(edge.source_file_id.is_some(), edge.source_file.is_some());
        assert!(node_ids.contains(&edge.source_symbol_id));
        assert!(node_ids.contains(&edge.target_symbol_id));
    }
    assert_eq!(
        result.work.expanded_nodes + result.work.unexpanded_nodes,
        result
            .nodes
            .iter()
            .filter(|node| node.depth < result.depth)
            .count(),
        "expanded + unexpanded must cover every in-scope non-leaf node"
    );
    assert!(result.work.expanded_nodes <= result.nodes.len());
    assert_eq!(result.work.adjacency_queries, result.work.expanded_nodes);
    if let Some(partial) = &result.partial {
        assert_eq!(partial.expanded_nodes, result.work.expanded_nodes);
        assert_eq!(partial.unexpanded_nodes, result.work.unexpanded_nodes);
    } else {
        assert_eq!(result.work.unexpanded_nodes, 0);
    }
}

#[test]
fn two_origin_fixed_generation_neighborhood_matches_raw_sqlite_bfs_oracle() {
    let fx = build_fixture(true);
    let old = Searcher::open_generation(&fx.repo, &fx.index, &fx.generation_ab).unwrap();
    let current = Searcher::open(&fx.repo, &fx.index).unwrap();
    assert_eq!(current.snapshot_id(), fx.generation_current);
    assert_ne!(fx.generation_ab, fx.generation_current);

    // Raw local names are origin-scoped; shared external placeholders may be
    // shared by raw identity, but edges are always origin-filtered.
    assert_ne!(fx.external_a, fx.m1_a);
    let _ = fx.external_b; // exact sharing behavior is checked by the oracle.

    let old_rows_a: Vec<RawEdge> = fx
        .rows_ab
        .iter()
        .filter(|row| row.origin == ORIGIN_A)
        .cloned()
        .collect();
    let old_rows_b: Vec<RawEdge> = fx
        .rows_ab
        .iter()
        .filter(|row| row.origin == ORIGIN_B)
        .cloned()
        .collect();
    assert_eq!(old_rows_a.len(), 9, "origin A graph rows");
    assert_eq!(old_rows_b.len(), 3, "origin B graph rows");
    assert_eq!(
        raw_edges_matching(&fx.rows_ab, ORIGIN_A, RAW_M1, RAW_TARGET).len(),
        2,
        "parallel evidence rows"
    );
    let fact = |row: &RawEdge| {
        (
            row.source_symbol.clone(),
            row.target_symbol.clone(),
            row.is_reference,
            row.is_implementation,
            row.is_type_definition,
            row.is_definition,
        )
    };
    let long_raw = raw_long_external();
    let expected_a = BTreeSet::from([
        (
            RAW_ROOT.to_string(),
            RAW_M1.to_string(),
            false,
            false,
            true,
            false,
        ),
        (
            RAW_ROOT.to_string(),
            RAW_M2.to_string(),
            true,
            false,
            false,
            false,
        ),
        (
            RAW_ROOT.to_string(),
            RAW_UNICODE_EXTERNAL.to_string(),
            true,
            true,
            false,
            false,
        ),
        (
            RAW_ROOT.to_string(),
            long_raw.clone(),
            true,
            false,
            false,
            false,
        ),
        (
            RAW_M1.to_string(),
            RAW_TARGET.to_string(),
            true,
            true,
            false,
            false,
        ),
        (
            RAW_M1.to_string(),
            RAW_TARGET.to_string(),
            true,
            false,
            true,
            false,
        ),
        (
            RAW_M2.to_string(),
            RAW_TARGET.to_string(),
            false,
            true,
            false,
            false,
        ),
        (
            RAW_TARGET.to_string(),
            RAW_M1.to_string(),
            true,
            false,
            false,
            false,
        ),
        (
            RAW_TARGET.to_string(),
            RAW_TARGET.to_string(),
            false,
            false,
            false,
            true,
        ),
    ]);
    let expected_b = BTreeSet::from([
        (
            RAW_ROOT.to_string(),
            RAW_M1.to_string(),
            false,
            true,
            false,
            false,
        ),
        (
            RAW_ROOT.to_string(),
            RAW_UNICODE_EXTERNAL.to_string(),
            true,
            false,
            false,
            false,
        ),
        (
            RAW_M1.to_string(),
            RAW_TARGET.to_string(),
            true,
            false,
            false,
            true,
        ),
    ]);
    assert_eq!(
        old_rows_a.iter().map(fact).collect::<BTreeSet<_>>(),
        expected_a,
        "origin A fixed SCIP facts/flags"
    );
    assert_eq!(
        old_rows_b.iter().map(fact).collect::<BTreeSet<_>>(),
        expected_b,
        "origin B fixed SCIP facts/flags"
    );
    assert!(fx
        .rows_ab
        .iter()
        .all(|row| row.source_file.as_deref() == Some(GRAPH_PATH) && row.source_file_id.is_some()));
    assert_eq!(fx.commit, COMMIT_SHA);

    // Depth 1 matches #63's existing one-hop projection and order exactly,
    // in both directions and for both origins.
    let depth1 = RelationshipNeighborhoodOptions {
        depth: 1,
        ..Default::default()
    };
    let cases = [
        (ORIGIN_A, fx.root_a, RelationshipDirection::Outgoing),
        (ORIGIN_A, fx.target_a, RelationshipDirection::Incoming),
        (ORIGIN_B, fx.root_b, RelationshipDirection::Outgoing),
        (ORIGIN_B, fx.target_b, RelationshipDirection::Incoming),
    ];
    for (origin, root, direction) in cases {
        let pin = old.snapshot_id().to_string();
        let one_hop = old
            .relationships_one_hop(
                &pin,
                root,
                direction,
                Some(origin),
                Some(MAX_RELATIONSHIP_LIMIT),
            )
            .unwrap();
        assert!(!one_hop.truncated, "fixture graph fits the one-hop limit");
        let hood = old
            .relationship_neighborhood(&pin, root, origin, direction, depth1)
            .unwrap();
        assert_eq!(hood.edges, one_hop.edges, "{origin} {direction:?} depth1");
        assert_eq!(hood.partial, None);
        assert_eq!(hood.snapshot_id, pin);
        assert_eq!(hood.root_symbol_id, root);
        assert_eq!(hood.origin, origin);
        assert_eq!(hood.direction, direction);
        assert_eq!(hood.depth, 1);
        assert_eq!(hood.work.expanded_nodes, 1);
        assert_eq!(hood.work.unexpanded_nodes, 0);
        assert_eq!(hood.work.adjacency_queries, 1);
        assert_eq!(
            hood.work.candidate_rows_read,
            one_hop.edges.len(),
            "{origin} {direction:?} complete depth1 rows read"
        );
        assert_invariants(&hood);
    }

    // Default options are depth 1.
    let default_hood = old
        .relationship_neighborhood(
            old.snapshot_id(),
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            RelationshipNeighborhoodOptions::default(),
        )
        .unwrap();
    assert_eq!(default_hood.depth, 1);
    assert_eq!(
        default_hood.edges,
        old.relationships_one_hop(
            old.snapshot_id(),
            fx.root_a,
            RelationshipDirection::Outgoing,
            Some(ORIGIN_A),
            Some(MAX_RELATIONSHIP_LIMIT),
        )
        .unwrap()
        .edges
    );

    // Depth 2 matches the independent raw SQLite BFS oracle exactly for both
    // origins and both directions, including diamond/cycle/self-loop/parallel
    // edges and external endpoints.
    let depth2 = RelationshipNeighborhoodOptions {
        depth: 2,
        ..Default::default()
    };
    let deep_cases = [
        (ORIGIN_A, fx.root_a, RelationshipDirection::Outgoing),
        (ORIGIN_A, fx.target_a, RelationshipDirection::Incoming),
        (ORIGIN_A, fx.target_a, RelationshipDirection::Outgoing),
        (ORIGIN_B, fx.root_b, RelationshipDirection::Outgoing),
        (ORIGIN_B, fx.target_b, RelationshipDirection::Incoming),
    ];
    for (origin, root, direction) in deep_cases {
        let (oracle_nodes, oracle_edges) = oracle_bfs(&fx.rows_ab, root, origin, direction, 2);
        let hood = old
            .relationship_neighborhood(old.snapshot_id(), root, origin, direction, depth2)
            .unwrap();
        assert_eq!(hood.partial, None, "{origin} {direction:?} depth2 complete");
        assert_eq!(
            hood.edges, oracle_edges,
            "{origin} {direction:?} depth2 edges"
        );
        let nodes: Vec<(i64, usize)> = hood
            .nodes
            .iter()
            .map(|node| (node.symbol_id, node.depth))
            .collect();
        assert_eq!(nodes, oracle_nodes, "{origin} {direction:?} depth2 nodes");
        assert_invariants(&hood);

        // Every returned edge is origin-pure and is a real raw row; no
        // cross-origin pseudo edge and no fabricated endpoint location.
        let oracle_ids: BTreeSet<i64> = oracle_edges.iter().map(|e| e.relationship_id).collect();
        for edge in &hood.edges {
            assert_eq!(edge.origin, origin);
            let raw = fx
                .rows_ab
                .iter()
                .find(|row| row.relationship_id == edge.relationship_id)
                .expect("edge exists in raw sqlite rows");
            assert_eq!(raw.origin, origin);
            assert_eq!(edge, &raw.to_edge());
            assert_eq!(edge.source_file.as_deref(), Some(GRAPH_PATH));
        }
        assert_eq!(
            hood.edges
                .iter()
                .map(|edge| edge.relationship_id)
                .collect::<BTreeSet<_>>(),
            oracle_ids
        );
    }

    // Origin A depth 2 root S includes the real self-loop on local target?
    // Target is depth 2 and therefore not expanded; root T depth 2 covers the
    // self-loop + cycle + parallel evidence directly.
    let target_out = old
        .relationship_neighborhood(
            old.snapshot_id(),
            fx.target_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            depth2,
        )
        .unwrap();
    assert!(target_out
        .edges
        .iter()
        .any(|edge| edge.source_symbol_id == fx.target_a && edge.target_symbol_id == fx.target_a));
    assert!(target_out
        .edges
        .iter()
        .any(|edge| edge.source_symbol_id == fx.target_a && edge.target_symbol_id == fx.m1_a));
    assert_eq!(
        target_out
            .edges
            .iter()
            .filter(|edge| {
                edge.source_symbol_id == fx.m1_a && edge.target_symbol_id == fx.target_a
            })
            .count(),
        2,
        "both parallel evidence rows are retained as back edges"
    );
    assert_eq!(
        target_out
            .nodes
            .iter()
            .filter(|node| node.symbol_id == fx.m1_a)
            .count(),
        1,
        "a reached cycle node is not duplicated"
    );

    // External placeholder endpoints are real handles with raw evidence but
    // no fabricated local location; the long Unicode raw spelling survives.
    let external_in = old
        .relationship_neighborhood(
            old.snapshot_id(),
            fx.external_a,
            ORIGIN_A,
            RelationshipDirection::Incoming,
            depth1,
        )
        .unwrap();
    assert_eq!(external_in.edges.len(), 1);
    assert_eq!(external_in.edges[0].target_symbol, RAW_UNICODE_EXTERNAL);
    assert_eq!(external_in.edges[0].source_symbol, RAW_ROOT);
    assert_eq!(
        external_in.edges[0].source_file.as_deref(),
        Some(GRAPH_PATH)
    );
    let long_raw = raw_long_external();
    let root_out = old
        .relationship_neighborhood(
            old.snapshot_id(),
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            depth1,
        )
        .unwrap();
    assert!(root_out
        .edges
        .iter()
        .any(|edge| edge.target_symbol == long_raw && edge.target_symbol_id == fx.long_external_a));
    assert!(root_out
        .edges
        .iter()
        .all(|edge| edge.source_file_id.is_some() && edge.source_file.is_some()));

    // Replacing origin A removes its edges only in the new generation; the
    // old pinned generation still serves old A/B edges and B is unchanged.
    let current_rows_b: Vec<RawEdge> = fx
        .rows_current
        .iter()
        .filter(|row| row.origin == ORIGIN_B)
        .cloned()
        .collect();
    assert_eq!(current_rows_b, old_rows_b);
    assert!(fx.rows_current.iter().all(|row| row.origin != ORIGIN_A));
    let current_a = current
        .relationship_neighborhood(
            current.snapshot_id(),
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            depth2,
        )
        .unwrap();
    assert!(current_a.edges.is_empty());
    assert_eq!(current_a.nodes.len(), 1);
    assert_eq!(current_a.nodes[0].symbol_id, fx.root_a);
    assert_eq!(current_a.partial, None);
    assert_eq!(current_a.work.expanded_nodes, 1);
    assert_eq!(current_a.work.candidate_rows_read, 0);
    assert_invariants(&current_a);

    let current_b = current
        .relationship_neighborhood(
            current.snapshot_id(),
            fx.root_b,
            ORIGIN_B,
            RelationshipDirection::Outgoing,
            depth2,
        )
        .unwrap();
    let old_b = old
        .relationship_neighborhood(
            old.snapshot_id(),
            fx.root_b,
            ORIGIN_B,
            RelationshipDirection::Outgoing,
            depth2,
        )
        .unwrap();
    assert_eq!(current_b.edges, old_b.edges);
    assert_eq!(current_b.nodes, old_b.nodes);
    assert_eq!(current_b.partial, None);

    let old_a_after = old
        .relationship_neighborhood(
            old.snapshot_id(),
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            depth2,
        )
        .unwrap();
    assert_eq!(old_a_after.edges.len(), 7);

    // Wrong pins never fall back to the loaded snapshot or CURRENT.
    match current
        .relationship_neighborhood(
            &fx.generation_ab,
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            depth1,
        )
        .unwrap_err()
    {
        RelationshipNeighborhoodError::SnapshotMismatch { requested, loaded } => {
            assert_eq!(requested, fx.generation_ab);
            assert_eq!(loaded, fx.generation_current);
        }
        other => panic!("expected SnapshotMismatch, got {other:?}"),
    }
    match old
        .relationship_neighborhood(
            &fx.generation_current,
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            depth1,
        )
        .unwrap_err()
    {
        RelationshipNeighborhoodError::SnapshotMismatch { requested, loaded } => {
            assert_eq!(requested, fx.generation_current);
            assert_eq!(loaded, fx.generation_ab);
        }
        other => panic!("expected SnapshotMismatch, got {other:?}"),
    }
    let _ = fx.m2_a;
}

#[test]
fn budgets_partial_reasons_and_projection_bytes_are_exact_without_truncation() {
    let fx = build_fixture(false);
    let searcher = Searcher::open_generation(&fx.repo, &fx.index, &fx.generation_ab).unwrap();
    let pin = searcher.snapshot_id().to_string();
    let full = RelationshipNeighborhoodOptions::default();
    assert_eq!(full.depth, 1);
    assert_eq!(full.max_nodes, MAX_RELATIONSHIP_NEIGHBORHOOD_NODES);
    assert_eq!(full.max_edges, MAX_RELATIONSHIP_NEIGHBORHOOD_EDGES);
    assert_eq!(
        full.max_output_bytes,
        MAX_RELATIONSHIP_NEIGHBORHOOD_OUTPUT_BYTES
    );
    assert_eq!(MAX_RELATIONSHIP_NEIGHBORHOOD_NODES, 64);
    assert_eq!(MAX_RELATIONSHIP_NEIGHBORHOOD_EDGES, 100);
    assert_eq!(MAX_RELATIONSHIP_NEIGHBORHOOD_OUTPUT_BYTES, 256 * 1024);

    let depth1 = RelationshipNeighborhoodOptions {
        depth: 1,
        ..Default::default()
    };
    let full1 = searcher
        .relationship_neighborhood(
            &pin,
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            depth1,
        )
        .unwrap();
    assert_eq!(full1.partial, None);
    assert_eq!(full1.edges.len(), 4);
    assert_eq!(full1.nodes.len(), 5);
    assert_invariants(&full1);
    let full1_nodes: Vec<(i64, usize)> = full1
        .nodes
        .iter()
        .map(|node| (node.symbol_id, node.depth))
        .collect();
    assert_eq!(
        full1.output_bytes,
        projection_bytes(fx.root_a, &full1_nodes, &full1.edges)
    );

    // Node budget exact K and K+1 at depth 2.
    let depth2 = RelationshipNeighborhoodOptions {
        depth: 2,
        ..Default::default()
    };
    let full2 = searcher
        .relationship_neighborhood(
            &pin,
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            depth2,
        )
        .unwrap();
    assert_eq!(full2.partial, None);
    let oracle_nodes = oracle_bfs(
        &fx.rows_ab,
        fx.root_a,
        ORIGIN_A,
        RelationshipDirection::Outgoing,
        2,
    )
    .0;
    assert_eq!(full2.nodes.len(), oracle_nodes.len());
    let exact_nodes = RelationshipNeighborhoodOptions {
        depth: 2,
        max_nodes: full2.nodes.len(),
        ..Default::default()
    };
    let exact_nodes_result = searcher
        .relationship_neighborhood(
            &pin,
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            exact_nodes,
        )
        .unwrap();
    assert_eq!(exact_nodes_result.partial, None);
    assert_eq!(exact_nodes_result.nodes, full2.nodes);
    assert_eq!(exact_nodes_result.edges, full2.edges);
    let over_nodes = RelationshipNeighborhoodOptions {
        depth: 2,
        max_nodes: full2.nodes.len() - 1,
        ..Default::default()
    };
    let over_nodes_result = searcher
        .relationship_neighborhood(
            &pin,
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            over_nodes,
        )
        .unwrap();
    let partial = over_nodes_result.partial.expect("node partial");
    assert_eq!(
        partial.reason,
        RelationshipNeighborhoodPartialReason::NodeBudget
    );
    assert!(over_nodes_result.nodes.len() <= over_nodes.max_nodes);
    assert!(over_nodes_result.nodes.len() < full2.nodes.len());
    assert_eq!(partial.expanded_nodes, 2);
    assert_eq!(partial.unexpanded_nodes, 3);
    assert_eq!(over_nodes_result.work.candidate_rows_read, 6);
    assert_eq!(over_nodes_result.work.candidate_rows_evaluated, 5);
    assert_invariants(&over_nodes_result);

    let root_only_nodes = RelationshipNeighborhoodOptions {
        depth: 1,
        max_nodes: 1,
        ..Default::default()
    };
    let root_only = searcher
        .relationship_neighborhood(
            &pin,
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            root_only_nodes,
        )
        .unwrap();
    assert_eq!(
        root_only.partial.as_ref().unwrap().reason,
        RelationshipNeighborhoodPartialReason::NodeBudget
    );
    assert_eq!(root_only.nodes.len(), 1);
    assert!(root_only.edges.is_empty());
    assert_eq!(root_only.work.candidate_rows_read, 4);
    assert_eq!(root_only.work.candidate_rows_evaluated, 1);
    assert_invariants(&root_only);

    // Edge budget exact K and K+1 with lookahead row accounting.
    let exact_edges = RelationshipNeighborhoodOptions {
        depth: 1,
        max_edges: full1.edges.len(),
        ..Default::default()
    };
    let exact_edges_result = searcher
        .relationship_neighborhood(
            &pin,
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            exact_edges,
        )
        .unwrap();
    assert_eq!(exact_edges_result.partial, None);
    assert_eq!(exact_edges_result.edges, full1.edges);
    assert_eq!(
        exact_edges_result.work.candidate_rows_read,
        full1.edges.len()
    );
    let over_edges = RelationshipNeighborhoodOptions {
        depth: 1,
        max_edges: full1.edges.len() - 1,
        ..Default::default()
    };
    let over_edges_result = searcher
        .relationship_neighborhood(
            &pin,
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            over_edges,
        )
        .unwrap();
    let partial = over_edges_result.partial.expect("edge partial");
    assert_eq!(
        partial.reason,
        RelationshipNeighborhoodPartialReason::EdgeBudget
    );
    assert_eq!(
        over_edges_result.edges,
        full1.edges[..full1.edges.len() - 1]
    );
    assert_eq!(
        over_edges_result.work.candidate_rows_read,
        full1.edges.len()
    );
    assert_eq!(
        over_edges_result.work.candidate_rows_evaluated,
        full1.edges.len() - 1
    );
    assert_eq!(over_edges_result.work.adjacency_queries, 1);
    assert_invariants(&over_edges_result);
    let k_plus_one = RelationshipNeighborhoodOptions {
        depth: 1,
        max_edges: 1,
        ..Default::default()
    };
    let k_plus_one_result = searcher
        .relationship_neighborhood(
            &pin,
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            k_plus_one,
        )
        .unwrap();
    assert_eq!(
        k_plus_one_result.partial.as_ref().unwrap().reason,
        RelationshipNeighborhoodPartialReason::EdgeBudget
    );
    assert_eq!(k_plus_one_result.edges, full1.edges[..1]);
    assert_eq!(k_plus_one_result.work.candidate_rows_read, 2);
    assert_invariants(&k_plus_one_result);

    // Depth 2 edge budget eats into the expansion frontier; remaining nodes
    // are counted as unexpanded and a zero-remaining lookahead proves more
    // edges exist without presenting them as zero.
    let depth2_over = RelationshipNeighborhoodOptions {
        depth: 2,
        max_edges: full2.edges.len() - 1,
        ..Default::default()
    };
    let depth2_over_result = searcher
        .relationship_neighborhood(
            &pin,
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            depth2_over,
        )
        .unwrap();
    let partial = depth2_over_result.partial.expect("depth2 edge partial");
    assert_eq!(
        partial.reason,
        RelationshipNeighborhoodPartialReason::EdgeBudget
    );
    assert_eq!(partial.expanded_nodes, 3);
    assert_eq!(partial.unexpanded_nodes, 2);
    assert_eq!(depth2_over_result.edges.len(), full2.edges.len() - 1);
    assert_eq!(depth2_over_result.work.candidate_rows_read, 7);
    assert_eq!(depth2_over_result.work.candidate_rows_evaluated, 6);
    assert_invariants(&depth2_over_result);

    let depth2_exact = RelationshipNeighborhoodOptions {
        depth: 2,
        max_edges: full2.edges.len(),
        ..Default::default()
    };
    let depth2_exact_result = searcher
        .relationship_neighborhood(
            &pin,
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            depth2_exact,
        )
        .unwrap();
    assert_eq!(depth2_exact_result.partial, None);
    assert_eq!(depth2_exact_result.edges, full2.edges);
    assert_eq!(depth2_exact_result.nodes, full2.nodes);
    assert_eq!(depth2_exact_result.work.expanded_nodes, 5);
    assert_eq!(depth2_exact_result.work.candidate_rows_read, 7);
    assert_invariants(&depth2_exact_result);

    // Byte budget: exact full boundary, one byte under, root-only boundary,
    // budget below root-only projection, and a huge raw edge that cannot fit.
    let exact_bytes = RelationshipNeighborhoodOptions {
        depth: 1,
        max_output_bytes: full1.output_bytes,
        ..Default::default()
    };
    let exact_bytes_result = searcher
        .relationship_neighborhood(
            &pin,
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            exact_bytes,
        )
        .unwrap();
    assert_eq!(exact_bytes_result.partial, None);
    assert_eq!(exact_bytes_result.edges, full1.edges);
    assert_eq!(exact_bytes_result.output_bytes, full1.output_bytes);

    let one_byte_under = RelationshipNeighborhoodOptions {
        depth: 1,
        max_output_bytes: full1.output_bytes - 1,
        ..Default::default()
    };
    let one_byte_under_result = searcher
        .relationship_neighborhood(
            &pin,
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            one_byte_under,
        )
        .unwrap();
    assert_eq!(
        one_byte_under_result.partial.as_ref().unwrap().reason,
        RelationshipNeighborhoodPartialReason::OutputByteBudget
    );
    assert!(one_byte_under_result.output_bytes <= one_byte_under_result.max_output_bytes);
    assert_eq!(one_byte_under_result.edges.len(), full1.edges.len() - 1);
    assert_eq!(
        one_byte_under_result.edges,
        full1.edges[..full1.edges.len() - 1]
    );
    assert_invariants(&one_byte_under_result);

    let root_bytes = projection_bytes(fx.root_a, &[(fx.root_a, 0)], &[]);
    let root_boundary = RelationshipNeighborhoodOptions {
        depth: 1,
        max_output_bytes: root_bytes,
        ..Default::default()
    };
    let root_boundary_result = searcher
        .relationship_neighborhood(
            &pin,
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            root_boundary,
        )
        .unwrap();
    assert_eq!(
        root_boundary_result.partial.as_ref().unwrap().reason,
        RelationshipNeighborhoodPartialReason::OutputByteBudget
    );
    assert_eq!(root_boundary_result.output_bytes, root_bytes);
    assert!(root_boundary_result.edges.is_empty());
    assert_eq!(root_boundary_result.nodes.len(), 1);
    assert_eq!(root_boundary_result.work.candidate_rows_read, 4);
    assert_eq!(root_boundary_result.work.candidate_rows_evaluated, 1);
    assert_invariants(&root_boundary_result);

    let below_root = RelationshipNeighborhoodOptions {
        depth: 1,
        max_output_bytes: root_bytes - 1,
        ..Default::default()
    };
    match searcher
        .relationship_neighborhood(
            &pin,
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            below_root,
        )
        .unwrap_err()
    {
        RelationshipNeighborhoodError::OutputByteBudgetTooSmall {
            required_bytes,
            limit,
        } => {
            assert_eq!(required_bytes, root_bytes);
            assert_eq!(limit, root_bytes - 1);
        }
        other => panic!("expected OutputByteBudgetTooSmall, got {other:?}"),
    }

    // Budget sufficient for exactly the first three edges rejects the fourth
    // (the long Unicode raw evidence edge) as a typed partial instead of
    // truncating or corrupting raw values. The full result retains it intact.
    let long_raw = raw_long_external();
    assert!(full1
        .edges
        .iter()
        .any(|edge| edge.target_symbol == long_raw));
    let long_edge = full1
        .edges
        .iter()
        .find(|edge| edge.target_symbol == long_raw)
        .unwrap();
    assert_eq!(long_edge.target_symbol_id, fx.long_external_a);
    assert_eq!(
        full1.edges.last().unwrap().relationship_id,
        long_edge.relationship_id
    );
    let prefix_nodes: Vec<(i64, usize)> = full1.nodes[..4]
        .iter()
        .map(|node| (node.symbol_id, node.depth))
        .collect();
    let prefix_edges = &full1.edges[..3];
    let prefix_bytes = projection_bytes(fx.root_a, &prefix_nodes, prefix_edges);
    let prefix_budget = RelationshipNeighborhoodOptions {
        depth: 1,
        max_output_bytes: prefix_bytes,
        ..Default::default()
    };
    let prefix_result = searcher
        .relationship_neighborhood(
            &pin,
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            prefix_budget,
        )
        .unwrap();
    assert_eq!(
        prefix_result.partial.as_ref().unwrap().reason,
        RelationshipNeighborhoodPartialReason::OutputByteBudget
    );
    assert_eq!(prefix_result.output_bytes, prefix_bytes);
    assert_eq!(prefix_result.edges, prefix_edges);
    assert_eq!(prefix_result.nodes, full1.nodes[..4]);
    assert!(prefix_result
        .edges
        .iter()
        .all(|edge| edge.target_symbol != long_raw));
    assert_invariants(&prefix_result);
    let _ = fx.m2_a;
}

#[test]
fn validation_unknown_origin_zero_edges_and_missing_origin_index_fail_closed() {
    let fx = build_fixture(false);
    let new_pin = fx.generation_ab.clone();
    let depth1 = RelationshipNeighborhoodOptions {
        depth: 1,
        ..Default::default()
    };

    {
        let searcher = Searcher::open_generation(&fx.repo, &fx.index, &new_pin).unwrap();
        // Pin validation has precedence and never consults another generation.
        let invalid_budget = RelationshipNeighborhoodOptions {
            depth: 0,
            max_nodes: 0,
            max_edges: 0,
            max_output_bytes: 0,
        };
        match searcher
            .relationship_neighborhood(
                "wrong-pin",
                fx.root_a,
                "",
                RelationshipDirection::Outgoing,
                invalid_budget,
            )
            .unwrap_err()
        {
            RelationshipNeighborhoodError::SnapshotMismatch { requested, loaded } => {
                assert_eq!(requested, "wrong-pin");
                assert_eq!(loaded, new_pin);
            }
            other => panic!("expected SnapshotMismatch, got {other:?}"),
        }

        match searcher
            .relationship_neighborhood(
                &new_pin,
                fx.root_a,
                "",
                RelationshipDirection::Outgoing,
                depth1,
            )
            .unwrap_err()
        {
            RelationshipNeighborhoodError::InvalidOrigin { .. } => {}
            other => panic!("expected InvalidOrigin, got {other:?}"),
        }
        match searcher
            .relationship_neighborhood(
                &new_pin,
                fx.root_a,
                "bad\0origin",
                RelationshipDirection::Outgoing,
                depth1,
            )
            .unwrap_err()
        {
            RelationshipNeighborhoodError::InvalidOrigin { .. } => {}
            other => panic!("expected InvalidOrigin for NUL, got {other:?}"),
        }

        let bad_depths = [0usize, 3, usize::MAX];
        for depth in bad_depths {
            let options = RelationshipNeighborhoodOptions {
                depth,
                ..Default::default()
            };
            match searcher
                .relationship_neighborhood(
                    &new_pin,
                    fx.root_a,
                    ORIGIN_A,
                    RelationshipDirection::Outgoing,
                    options,
                )
                .unwrap_err()
            {
                RelationshipNeighborhoodError::InvalidDepth { depth: got, max } => {
                    assert_eq!(got, depth);
                    assert_eq!(max, 2);
                }
                other => panic!("expected InvalidDepth for {depth}, got {other:?}"),
            }
        }
        for value in [0usize, MAX_RELATIONSHIP_NEIGHBORHOOD_NODES + 1] {
            let options = RelationshipNeighborhoodOptions {
                max_nodes: value,
                ..Default::default()
            };
            match searcher
                .relationship_neighborhood(
                    &new_pin,
                    fx.root_a,
                    ORIGIN_A,
                    RelationshipDirection::Outgoing,
                    options,
                )
                .unwrap_err()
            {
                RelationshipNeighborhoodError::InvalidMaxNodes { value: got, max } => {
                    assert_eq!(got, value);
                    assert_eq!(max, MAX_RELATIONSHIP_NEIGHBORHOOD_NODES);
                }
                other => panic!("expected InvalidMaxNodes for {value}, got {other:?}"),
            }
        }
        for value in [0usize, MAX_RELATIONSHIP_NEIGHBORHOOD_EDGES + 1] {
            let options = RelationshipNeighborhoodOptions {
                max_edges: value,
                ..Default::default()
            };
            match searcher
                .relationship_neighborhood(
                    &new_pin,
                    fx.root_a,
                    ORIGIN_A,
                    RelationshipDirection::Outgoing,
                    options,
                )
                .unwrap_err()
            {
                RelationshipNeighborhoodError::InvalidMaxEdges { value: got, max } => {
                    assert_eq!(got, value);
                    assert_eq!(max, MAX_RELATIONSHIP_NEIGHBORHOOD_EDGES);
                }
                other => panic!("expected InvalidMaxEdges for {value}, got {other:?}"),
            }
        }
        for value in [0usize, MAX_RELATIONSHIP_NEIGHBORHOOD_OUTPUT_BYTES + 1] {
            let options = RelationshipNeighborhoodOptions {
                max_output_bytes: value,
                ..Default::default()
            };
            match searcher
                .relationship_neighborhood(
                    &new_pin,
                    fx.root_a,
                    ORIGIN_A,
                    RelationshipDirection::Outgoing,
                    options,
                )
                .unwrap_err()
            {
                RelationshipNeighborhoodError::InvalidMaxOutputBytes { value: got, max } => {
                    assert_eq!(got, value);
                    assert_eq!(max, MAX_RELATIONSHIP_NEIGHBORHOOD_OUTPUT_BYTES);
                }
                other => panic!("expected InvalidMaxOutputBytes for {value}, got {other:?}"),
            }
        }

        let unknown = i64::MAX / 2;
        match searcher
            .relationship_neighborhood(
                &new_pin,
                unknown,
                ORIGIN_A,
                RelationshipDirection::Outgoing,
                depth1,
            )
            .unwrap_err()
        {
            RelationshipNeighborhoodError::UnknownSymbol {
                snapshot_id,
                symbol_id,
            } => {
                assert_eq!(snapshot_id, new_pin);
                assert_eq!(symbol_id, unknown);
            }
            other => panic!("expected UnknownSymbol, got {other:?}"),
        }

        // Unknown origin follows the existing empty-result semantics: root
        // remains at depth 0, no edges, complete.
        let unknown_origin = searcher
            .relationship_neighborhood(
                &new_pin,
                fx.root_a,
                UNKNOWN_ORIGIN,
                RelationshipDirection::Outgoing,
                RelationshipNeighborhoodOptions {
                    depth: 2,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(unknown_origin.partial, None);
        assert_eq!(unknown_origin.edges.len(), 0);
        assert_eq!(unknown_origin.nodes.len(), 1);
        assert_eq!(unknown_origin.nodes[0].symbol_id, fx.root_a);
        assert_eq!(unknown_origin.nodes[0].depth, 0);
        assert_eq!(unknown_origin.work.expanded_nodes, 1);
        assert_eq!(unknown_origin.work.unexpanded_nodes, 0);
        assert_eq!(unknown_origin.work.candidate_rows_read, 0);
        assert_invariants(&unknown_origin);

        // A real known symbol with no outgoing edges is complete too.
        let zero_edges = searcher
            .relationship_neighborhood(
                &new_pin,
                fx.external_a,
                ORIGIN_A,
                RelationshipDirection::Outgoing,
                RelationshipNeighborhoodOptions::default(),
            )
            .unwrap();
        assert_eq!(zero_edges.partial, None);
        assert_eq!(zero_edges.edges.len(), 0);
        assert_eq!(zero_edges.nodes.len(), 1);
        assert_eq!(zero_edges.nodes[0].symbol_id, fx.external_a);
        assert_eq!(zero_edges.work.expanded_nodes, 1);
        assert_eq!(zero_edges.work.candidate_rows_read, 0);
        assert_invariants(&zero_edges);
    }

    // Simulate an old format-22 snapshot lacking the composite origin
    // indexes. Explicit origin fails closed with typed MissingOriginIndex for
    // both directions; no silent slow fallback is allowed.
    let db_path = generation_path(&fx.index, &fx.generation_ab);
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "DROP INDEX idx_relationships_source_origin;
         DROP INDEX idx_relationships_target_origin;",
    )
    .unwrap();
    drop(conn);
    let old = Searcher::open_generation(&fx.repo, &fx.index, &fx.generation_ab).unwrap();
    match old
        .relationship_neighborhood(
            &new_pin,
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            depth1,
        )
        .unwrap_err()
    {
        RelationshipNeighborhoodError::MissingOriginIndex { index } => {
            assert_eq!(index, "idx_relationships_source_origin");
        }
        other => panic!("expected MissingOriginIndex obvious outgoing, got {other:?}"),
    }
    match old
        .relationship_neighborhood(
            &new_pin,
            fx.target_a,
            ORIGIN_A,
            RelationshipDirection::Incoming,
            depth1,
        )
        .unwrap_err()
    {
        RelationshipNeighborhoodError::MissingOriginIndex { index } => {
            assert_eq!(index, "idx_relationships_target_origin");
        }
        other => panic!("expected MissingOriginIndex for incoming, got {other:?}"),
    }
    let msg = old
        .relationship_neighborhood(
            &new_pin,
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            depth1,
        )
        .unwrap_err()
        .to_string();
    assert!(
        msg.contains("idx_relationships_source_origin")
            && msg.contains("fresh index")
            && msg.contains("re-import SCIP"),
        "{msg}"
    );
    // Invalid options still validate before the index probe, and unknown
    // handles still use the existing symbol-existence error precedence.
    match old
        .relationship_neighborhood(
            &new_pin,
            fx.root_a,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            RelationshipNeighborhoodOptions {
                depth: 3,
                ..Default::default()
            },
        )
        .unwrap_err()
    {
        RelationshipNeighborhoodError::InvalidDepth { .. } => {}
        other => panic!("expected InvalidDepth before index probe, got {other:?}"),
    }
    match old
        .relationship_neighborhood(
            &new_pin,
            i64::MAX / 2,
            ORIGIN_A,
            RelationshipDirection::Outgoing,
            depth1,
        )
        .unwrap_err()
    {
        RelationshipNeighborhoodError::UnknownSymbol { .. } => {}
        other => panic!("expected UnknownSymbol before index probe, got {other:?}"),
    }
    // Existing one-hop behavior remains the same fail-closed typed error.
    match old
        .relationships_one_hop(
            &new_pin,
            fx.root_a,
            RelationshipDirection::Outgoing,
            Some(ORIGIN_A),
            None,
        )
        .unwrap_err()
    {
        xref_index::store::RelationshipQueryError::MissingOriginIndex { index } => {
            assert_eq!(index, "idx_relationships_source_origin");
        }
        other => panic!("expected one-hop MissingOriginIndex, got {other:?}"),
    }
    let _ = fx.root_b;
    let _ = fx.m1_b;
}

struct FanoutSpec<'a> {
    origin: &'a str,
    source_id: i64,
    target_id: i64,
    source_raw: &'a str,
    target_prefix: &'a str,
    file_id: i64,
}

fn insert_synthetic_fanout(
    conn: &rusqlite::Connection,
    spec: &FanoutSpec<'_>,
    start: usize,
    count: usize,
) {
    let mut stmt = conn
        .prepare(
            "INSERT INTO symbol_relationships(
                origin, source_symbol_id, target_symbol_id,
                source_raw_symbol, target_raw_symbol, source_file_id,
                is_reference, is_implementation, is_type_definition, is_definition
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, 1, 0, 0, 0)",
        )
        .unwrap();
    for index in start..start + count {
        let target_raw = format!("{}-{index:06}", spec.target_prefix);
        stmt.execute(rusqlite::params![
            spec.origin,
            spec.source_id,
            spec.target_id,
            spec.source_raw,
            target_raw,
            spec.file_id
        ])
        .unwrap();
    }
}

#[test]
fn high_fanout_work_is_bounded_for_unrelated_origin_and_endpoint() {
    let fx = build_fixture(false);
    let file_id: i64 = {
        let conn =
            rusqlite::Connection::open(generation_path(&fx.index, &fx.generation_ab)).unwrap();
        conn.query_row("SELECT id FROM files WHERE path=?1", [GRAPH_PATH], |r| {
            r.get(0)
        })
        .unwrap()
    };
    // Existing B rows: root(shared source) -> local 0_B, root -> unicode
    // external, local 0_B -> local 2_B. Use local 0_B as the target root with
    // exactly one outgoing B row, and local 2_B as the target root with
    // exactly one incoming B row.
    let b_root_out = fx.m1_b;
    let b_edge_target = fx.target_b;
    let b_root_in = fx.target_b;
    let b_edge_source = fx.m1_b;
    let unrelated_source = fx.m2_a;
    let unrelated_target = fx.target_a;
    let unrelated_for_incoming = fx.target_a; // B edges into another target
    let a_out_spec = FanoutSpec {
        origin: ORIGIN_A,
        source_id: b_root_out,
        target_id: unrelated_target,
        source_raw: "fanout-a-out-source",
        target_prefix: "fanout-a-out-target",
        file_id,
    };
    let a_in_spec = FanoutSpec {
        origin: ORIGIN_A,
        source_id: unrelated_source,
        target_id: b_root_in,
        source_raw: "fanout-a-in-source",
        target_prefix: "fanout-a-in-target",
        file_id,
    };
    let b_unrelated_spec = FanoutSpec {
        origin: ORIGIN_B,
        source_id: unrelated_source,
        target_id: unrelated_for_incoming,
        source_raw: "fanout-b-unrelated-source",
        target_prefix: "fanout-b-unrelated-target",
        file_id,
    };

    let measure = |searcher: &Searcher, label: &str| {
        let pin = searcher.snapshot_id();
        let opts1 = RelationshipNeighborhoodOptions::default();
        let opts2 = RelationshipNeighborhoodOptions {
            depth: 2,
            ..Default::default()
        };
        let out1 = searcher
            .relationship_neighborhood(
                pin,
                b_root_out,
                ORIGIN_B,
                RelationshipDirection::Outgoing,
                opts1,
            )
            .unwrap();
        let out2 = searcher
            .relationship_neighborhood(
                pin,
                b_root_out,
                ORIGIN_B,
                RelationshipDirection::Outgoing,
                opts2,
            )
            .unwrap();
        let in1 = searcher
            .relationship_neighborhood(
                pin,
                b_root_in,
                ORIGIN_B,
                RelationshipDirection::Incoming,
                opts1,
            )
            .unwrap();
        let in2 = searcher
            .relationship_neighborhood(
                pin,
                b_root_in,
                ORIGIN_B,
                RelationshipDirection::Incoming,
                opts2,
            )
            .unwrap();
        for (case, result, expected_edges, expected_rows) in [
            ("out1", &out1, 1usize, 1usize),
            ("out2", &out2, 1, 1),
            ("in1", &in1, 1, 1),
            ("in2", &in2, 2, 2),
        ] {
            assert_invariants(result);
            assert_eq!(
                result.edges.len(),
                expected_edges,
                "{label} {case} {result:?}: exactly the B edges"
            );
            assert!(result.edges.iter().all(|edge| edge.origin == ORIGIN_B));
            assert_eq!(result.partial, None);
            assert_eq!(
                result.work.candidate_rows_read, expected_rows,
                "{label} {case} {result:?}: rows read"
            );
            assert!(
                result.work.sqlite_vm_steps < 2_000,
                "{label}: vm steps {}",
                result.work.sqlite_vm_steps
            );
        }
        assert_eq!(out1.work.expanded_nodes, 1);
        assert_eq!(out1.work.adjacency_queries, 1);
        assert_eq!(out2.work.expanded_nodes, 2);
        assert_eq!(out2.work.adjacency_queries, 2);
        assert_eq!(in1.work.expanded_nodes, 1);
        assert_eq!(in1.work.adjacency_queries, 1);
        assert_eq!(in2.work.expanded_nodes, 2);
        assert_eq!(in2.work.adjacency_queries, 2);
        (out1.work, out2.work, in1.work, in2.work)
    };

    // 10k synthetic fanout: unrelated A origin on the queried endpoints,
    // unrelated B endpoint on the same origin, and unrelated B target.
    {
        let conn =
            rusqlite::Connection::open(generation_path(&fx.index, &fx.generation_ab)).unwrap();
        conn.execute_batch("BEGIN").unwrap();
        insert_synthetic_fanout(&conn, &a_out_spec, 0, 10_000);
        insert_synthetic_fanout(&conn, &a_in_spec, 0, 10_000);
        insert_synthetic_fanout(&conn, &b_unrelated_spec, 0, 10_000);
        conn.execute_batch("COMMIT").unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .unwrap();
    }
    let small = {
        let searcher = Searcher::open(&fx.repo, &fx.index).unwrap();
        measure(&searcher, "small(10k)")
    };

    // Grow to 100k unrelated fanout rows in each category.
    {
        let conn =
            rusqlite::Connection::open(generation_path(&fx.index, &fx.generation_ab)).unwrap();
        conn.execute_batch("BEGIN").unwrap();
        insert_synthetic_fanout(&conn, &a_out_spec, 10_000, 90_000);
        insert_synthetic_fanout(&conn, &a_in_spec, 10_000, 90_000);
        insert_synthetic_fanout(&conn, &b_unrelated_spec, 10_000, 90_000);
        conn.execute_batch("COMMIT").unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .unwrap();
    }
    let large = {
        let searcher = Searcher::open(&fx.repo, &fx.index).unwrap();
        measure(&searcher, "large(100k)")
    };

    // Actual SQLite work stays bounded and independent of unrelated fanout;
    // this synthetic fixture proves SQL work only, not production latency.
    assert_eq!(small.0.candidate_rows_read, large.0.candidate_rows_read);
    assert_eq!(small.1.candidate_rows_read, large.1.candidate_rows_read);
    assert_eq!(small.2.candidate_rows_read, large.2.candidate_rows_read);
    assert_eq!(small.3.candidate_rows_read, large.3.candidate_rows_read);
    assert_eq!(small.0.adjacency_queries, large.0.adjacency_queries);
    assert_eq!(small.1.adjacency_queries, large.1.adjacency_queries);
    assert_eq!(small.2.adjacency_queries, large.2.adjacency_queries);
    assert_eq!(small.3.adjacency_queries, large.3.adjacency_queries);
    assert!(large.0.sqlite_vm_steps <= small.0.sqlite_vm_steps + 100);
    assert!(large.1.sqlite_vm_steps <= small.1.sqlite_vm_steps + 100);
    assert!(large.2.sqlite_vm_steps <= small.2.sqlite_vm_steps + 100);
    assert!(large.3.sqlite_vm_steps <= small.3.sqlite_vm_steps + 100);
    eprintln!(
        "fanout 10k->100k B outgoing depth1 rows={}->{} queries={}->{} vm={}->{}; depth2 rows={}->{} queries={}->{} vm={}->{}; incoming depth1 rows={}->{} queries={}->{} vm={}->{}; depth2 rows={}->{} queries={}->{} vm={}->{}",
        small.0.candidate_rows_read,
        large.0.candidate_rows_read,
        small.0.adjacency_queries,
        large.0.adjacency_queries,
        small.0.sqlite_vm_steps,
        large.0.sqlite_vm_steps,
        small.1.candidate_rows_read,
        large.1.candidate_rows_read,
        small.1.adjacency_queries,
        large.1.adjacency_queries,
        small.1.sqlite_vm_steps,
        large.1.sqlite_vm_steps,
        small.2.candidate_rows_read,
        large.2.candidate_rows_read,
        small.2.adjacency_queries,
        large.2.adjacency_queries,
        small.2.sqlite_vm_steps,
        large.2.sqlite_vm_steps,
        small.3.candidate_rows_read,
        large.3.candidate_rows_read,
        small.3.adjacency_queries,
        large.3.adjacency_queries,
        small.3.sqlite_vm_steps,
        large.3.sqlite_vm_steps
    );
    let _ = (
        b_edge_target,
        b_edge_source,
        raw_edge_id(&fx.rows_ab, ORIGIN_B, RAW_M1, RAW_TARGET),
    );
}
