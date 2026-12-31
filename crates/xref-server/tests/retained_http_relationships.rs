//! #214: opt-in retained fixed-generation GET /api/v1/relationships HTTP
//! adapter over real Git A/B/C + two real SCIP protobuf origins, independent
//! SCIP facts/SQLite/file oracle, trimmed required pin contract, default HTTP
//! and context data parity, old-layout missing origin index + dangling
//! source_file_id loadable metadata, and deterministic ownership barriers.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Request as AxumRequest, State as AxumState};
use axum::http::{Request, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use futures_util::StreamExt;
use rusqlite::{params, Connection, OpenFlags};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;
use tower::ServiceExt;

use xref_index::pipeline::{build_index, import_scip, IndexOptions, ScipImportOptions};
use xref_index::search::SearcherPool;
use xref_index::{PoolRegistryError, RetainedPoolRegistryOptions};
use xref_server::{
    retained_file_xref_history_refs_blame_router,
    retained_file_xref_history_refs_blame_search_router,
    retained_file_xref_history_refs_blame_search_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_router,
    retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_router,
    retained_file_xref_history_refs_blame_search_symbols_router_with_deadline,
    retained_file_xref_history_refs_router, retained_file_xref_history_router,
    retained_file_xref_router, FileHistoryPagesOptions, RequestGenerationSelector, RetainedService,
    RetainedServiceError, RetainedServiceOptions,
};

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
        &["config", "user.email", "retained-files@example.com"],
    );
    git(root, &["config", "user.name", "Retained Files Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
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
            if path.is_dir() {
                walk(root, &path, out);
                continue;
            }
            let name_string = name.to_string_lossy();
            if name_string.ends_with("-wal") || name_string.ends_with("-shm") {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let bytes = fs::read(&path).unwrap();
            out.insert(rel, blake3::hash(&bytes).to_hex().to_string());
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn tree_snapshot(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let file_type = entry.file_type().unwrap();
            assert!(!file_type.is_symlink(), "unexpected symlink: {path:?}");
            let rel = path.strip_prefix(root).unwrap().to_string_lossy();
            let rel = rel.replace('\\', "/");
            if file_type.is_dir() {
                out.insert(format!("{rel}/"), "dir".to_string());
                walk(root, &path, out);
            } else {
                let digest = blake3::hash(&fs::read(&path).unwrap()).to_hex().to_string();
                out.insert(rel, digest);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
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

const RELATIONSHIPS_ROUTE: &str = "/api/v1/relationships";
const FILE_ROUTE: &str = "/api/v1/file";
const SOURCE_FILE: &str = "src/中文 空格%2B.c";
const OTHER_FILE: &str = "src/other.c";
const ORIGIN_A: &str = "ctx +%2B";
const ORIGIN_B: &str = "ctx-b";
const SOURCE_RAW: &str = "cxx . demo/ Source#";
const MANY_RAW: &str = "cxx . demo/ Many#";
const EMPTY_RAW: &str = "cxx . demo/ Empty#";
const OTHER_SOURCE_RAW: &str = "cxx . demo/ OtherSource#";
const REL_REF: [bool; 4] = [true, false, false, false];
const REL_IMPL: [bool; 4] = [false, true, false, false];
const REL_TYPE: [bool; 4] = [false, false, true, false];
const REL_DEF: [bool; 4] = [false, false, false, true];
const EDGE_KEYS: [&str; 12] = [
    "relationship_id",
    "origin",
    "source_symbol",
    "target_symbol",
    "source_symbol_id",
    "target_symbol_id",
    "source_file_id",
    "source_file",
    "is_reference",
    "is_implementation",
    "is_type_definition",
    "is_definition",
];
type EdgeKey = (String, String, i64, i64, i64, i64);

const PAGE_KEYS: [&str; 7] = [
    "snapshot_id",
    "symbol_id",
    "direction",
    "origin",
    "limit",
    "edges",
    "truncated",
];

fn source_content(variant: &str) -> String {
    let value = match variant {
        "A" => 0,
        "B" => 1,
        "C" => 2,
        _ => panic!("unknown variant"),
    };
    format!(
        "int source_{}(void) {{ return {value}; }}\n// {variant} fixed body\n",
        variant.to_lowercase()
    )
}

fn other_content(variant: &str) -> String {
    format!(
        "int other_{}(void) {{ return {}; }}\n",
        variant.to_lowercase(),
        variant.as_bytes()[0]
    )
}

fn source_edge_plan(variant: &str, origin: &str) -> Vec<(&'static str, [bool; 4])> {
    if origin == ORIGIN_A {
        match variant {
            "A" => vec![
                ("cxx . demo/ Target#", REL_REF),
                ("cxx . demo/ Other#", REL_TYPE),
                ("cxx . demo/ Impl#", REL_IMPL),
                ("cxx . demo/ Def#", REL_DEF),
                ("local 0", REL_TYPE),
                ("cxx . external/ Missing#", REL_REF),
                (SOURCE_RAW, REL_DEF),
                ("cxx . pkg1 . Dup#", REL_REF),
                ("cxx . pkg2 . Dup#", REL_IMPL),
                ("cxx . external/ Target#", REL_DEF),
            ],
            "B" => vec![
                ("cxx . demo/ Target#", REL_REF),
                ("cxx . demo/ BAdded#", REL_DEF),
                ("local 0", REL_TYPE),
                (SOURCE_RAW, REL_DEF),
                ("cxx . pkg1 . Dup#", REL_REF),
            ],
            "C" => vec![
                ("cxx . demo/ Target#", REL_REF),
                ("cxx . demo/ CAdded#", REL_IMPL),
                ("local 0", REL_DEF),
                ("cxx . external/ Missing#", REL_REF),
                ("cxx . pkg2 . Dup#", REL_IMPL),
            ],
            _ => panic!("unknown variant"),
        }
    } else {
        match variant {
            "A" => vec![
                ("cxx . demo/ Target#", REL_DEF),
                ("cxx . demo/ BOnly#", REL_REF),
                ("local 0", REL_IMPL),
                ("cxx . external/ Missing#", REL_IMPL),
                (SOURCE_RAW, REL_REF),
            ],
            "B" => vec![
                ("cxx . demo/ Target#", REL_TYPE),
                ("cxx . demo/ BOnly#", REL_REF),
                ("local 0", REL_IMPL),
                ("cxx . external/ Target#", REL_IMPL),
            ],
            "C" => vec![
                ("cxx . demo/ Target#", REL_IMPL),
                ("local 0", REL_REF),
                (SOURCE_RAW, REL_DEF),
                ("cxx . demo/ CAdded#", REL_REF),
                ("cxx . demo/ CType#", REL_TYPE),
            ],
            _ => panic!("unknown variant"),
        }
    }
}

fn scip_relationships_bytes(repo: &Path, variant: &str, origin: &str) -> Vec<u8> {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{
        Document, Index, Metadata, Occurrence, PositionEncoding, Relationship, SymbolInformation,
    };
    let rel = |target: &str, flags: [bool; 4]| Relationship {
        symbol: target.to_string(),
        is_reference: flags[0],
        is_implementation: flags[1],
        is_type_definition: flags[2],
        is_definition: flags[3],
        ..Default::default()
    };
    let source_edges = source_edge_plan(variant, origin);
    let source_relationships: Vec<Relationship> = source_edges
        .into_iter()
        .map(|(target, flags)| rel(target, flags))
        .collect();
    let many_count = if origin == ORIGIN_A { 101 } else { 100 };
    let many_relationships: Vec<Relationship> = (0..many_count)
        .map(|index| {
            let target = if origin == ORIGIN_A {
                format!("cxx . demo/ ManyTarget{index:03}#")
            } else {
                format!("cxx . demo/ ManyB{index:03}#")
            };
            rel(&target, REL_REF)
        })
        .collect();
    let occ = |start: u32, end: u32, symbol: &str, role: i32| Occurrence {
        range: vec![0, start as i32, 0, end as i32],
        symbol: symbol.to_string(),
        symbol_roles: role,
        ..Default::default()
    };
    let doc_source = Document {
        relative_path: SOURCE_FILE.into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![
            occ(0, 3, SOURCE_RAW, 1),
            occ(4, 7, MANY_RAW, 1),
            occ(8, 11, EMPTY_RAW, 1),
            Occurrence {
                range: vec![1, 0, 1, 1],
                symbol: "cxx . pkg1 . Dup#".into(),
                symbol_roles: 1,
                ..Default::default()
            },
            Occurrence {
                range: vec![1, 2, 1, 3],
                symbol: "cxx . pkg2 . Dup#".into(),
                symbol_roles: 1,
                ..Default::default()
            },
        ],
        symbols: vec![
            SymbolInformation {
                symbol: SOURCE_RAW.into(),
                relationships: source_relationships,
                ..Default::default()
            },
            SymbolInformation {
                symbol: MANY_RAW.into(),
                relationships: many_relationships,
                ..Default::default()
            },
            SymbolInformation {
                symbol: EMPTY_RAW.into(),
                relationships: Vec::new(),
                ..Default::default()
            },
            SymbolInformation {
                symbol: "cxx . pkg1 . Dup#".into(),
                relationships: Vec::new(),
                ..Default::default()
            },
            SymbolInformation {
                symbol: "cxx . pkg2 . Dup#".into(),
                relationships: Vec::new(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let doc_other = Document {
        relative_path: OTHER_FILE.into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![occ(0, 4, OTHER_SOURCE_RAW, 1)],
        symbols: vec![SymbolInformation {
            symbol: OTHER_SOURCE_RAW.into(),
            relationships: vec![rel("cxx . demo/ Target#", REL_IMPL)],
            ..Default::default()
        }],
        ..Default::default()
    };
    let index = Index {
        metadata: Some(Metadata {
            project_root: format!("file://{}", repo.display()),
            ..Default::default()
        })
        .into(),
        documents: vec![doc_source, doc_other],
        ..Default::default()
    };
    index.write_to_bytes().unwrap()
}

fn build_generation_with_scip(
    repo: &Path,
    index: &Path,
    scip_dir: &Path,
    variant: &str,
) -> (String, Value) {
    let report = build_index(&IndexOptions::new(repo, index)).unwrap();
    assert!(!report.noop, "fixture expects a published base generation");
    for (label, origin) in [("a", ORIGIN_A), ("b", ORIGIN_B)] {
        let scip_path = scip_dir.join(format!("relationships-{variant}-{label}.scip"));
        fs::write(&scip_path, scip_relationships_bytes(repo, variant, origin)).unwrap();
        import_scip(&ScipImportOptions {
            index_dir: index.to_path_buf(),
            scip_path,
            origin: origin.to_string(),
            strict: false,
            trusted: false,
            source_manifest: None,
        })
        .unwrap();
    }
    let generation = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let manifest = serde_json::from_slice(
        &fs::read(
            index
                .join("generations")
                .join(&generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    (generation, manifest)
}

struct RelationshipsFixture {
    _tmp: TempDir,
    _scip_dir: PathBuf,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    gen_c: String,
    current_before: Vec<u8>,
    index_baseline: BTreeMap<String, String>,
    repo_baseline: BTreeMap<String, String>,
}

impl RelationshipsFixture {
    fn write_initial(repo: &Path) {
        write(repo, SOURCE_FILE, &source_content("A"));
        write(repo, OTHER_FILE, &other_content("A"));
    }

    fn apply_b(repo: &Path) {
        write(repo, SOURCE_FILE, &source_content("B"));
        write(repo, OTHER_FILE, &other_content("B"));
    }

    fn apply_c(repo: &Path) {
        write(repo, SOURCE_FILE, &source_content("C"));
        write(repo, OTHER_FILE, &other_content("C"));
    }

    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let repo = root.join("repo");
        let index = root.join("index");
        let scip_dir = root.join("scip");
        fs::create_dir_all(&scip_dir).unwrap();
        init_repo(&repo);
        Self::write_initial(&repo);
        let commit_a = commit_all(&repo, "relationships A");
        let (gen_a, manifest_a) = build_generation_with_scip(&repo, &index, &scip_dir, "A");
        assert_eq!(manifest_a["source_revision"]["commit"], commit_a.as_str());
        std::thread::sleep(Duration::from_millis(15));
        Self::apply_b(&repo);
        let commit_b = commit_all(&repo, "relationships B");
        let (gen_b, manifest_b) = build_generation_with_scip(&repo, &index, &scip_dir, "B");
        assert_eq!(manifest_b["source_revision"]["commit"], commit_b.as_str());
        std::thread::sleep(Duration::from_millis(15));
        Self::apply_c(&repo);
        let commit_c = commit_all(&repo, "relationships C");
        let (gen_c, manifest_c) = build_generation_with_scip(&repo, &index, &scip_dir, "C");
        assert_eq!(manifest_c["source_revision"]["commit"], commit_c.as_str());
        assert_ne!(gen_a, gen_b);
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_a, gen_c);
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), commit_c);
        write(
            &repo,
            SOURCE_FILE,
            "int live_dirty_only(void) { return 99; }\n",
        );
        write(&repo, OTHER_FILE, "int live_other(void) { return 1; }\n");
        write(
            &repo,
            "src/untracked.c",
            "int untracked(void) { return 0; }\n",
        );
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        assert_eq!(String::from_utf8_lossy(&current_before).trim(), gen_c);
        let index_baseline = fingerprint_tree(&index);
        let repo_baseline = tree_snapshot(&repo);
        Self {
            _tmp: tmp,
            _scip_dir: scip_dir,
            repo,
            index,
            gen_a,
            gen_b,
            gen_c,
            current_before,
            index_baseline,
            repo_baseline,
        }
    }

    fn sqlite(&self, gen: &str) -> Connection {
        let db = self
            .index
            .join("generations")
            .join(gen)
            .join("index.sqlite");
        Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    fn source_symbol_id(&self, gen: &str, raw: &str) -> i64 {
        let conn = self.sqlite(gen);
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT source_symbol_id FROM symbol_relationships
                 WHERE source_raw_symbol=?1 ORDER BY source_symbol_id",
            )
            .unwrap();
        let ids: Vec<i64> = stmt
            .query_map([raw], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        if ids.len() == 1 {
            return ids[0];
        }
        let mut stmt = conn
            .prepare("SELECT id FROM symbols WHERE raw_symbol=?1 ORDER BY id")
            .unwrap();
        let symbol_ids: Vec<i64> = stmt
            .query_map([raw], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            symbol_ids.len(),
            1,
            "{gen}: symbol ids for {raw}: relationships={ids:?} symbols={symbol_ids:?}"
        );
        symbol_ids[0]
    }

    fn target_symbol_id(&self, gen: &str, origin: &str, raw: &str) -> i64 {
        let conn = self.sqlite(gen);
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT target_symbol_id FROM symbol_relationships
                 WHERE origin=?1 AND target_raw_symbol=?2 ORDER BY target_symbol_id",
            )
            .unwrap();
        let ids: Vec<i64> = stmt
            .query_map(params![origin, raw], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            ids.len(),
            1,
            "{gen}: target ids for {origin}/{raw}: {ids:?}"
        );
        ids[0]
    }

    fn oracle_page(
        &self,
        gen: &str,
        symbol_id: i64,
        direction: &str,
        origin: Option<&str>,
        limit: Option<usize>,
    ) -> Value {
        let effective_limit = limit.unwrap_or(20);
        assert!((1..=100).contains(&effective_limit));
        let conn = self.sqlite(gen);
        let sql = if direction == "outgoing" {
            if origin.is_some() {
                "SELECT r.id, r.origin, r.source_raw_symbol, r.target_raw_symbol,
                        r.source_symbol_id, r.target_symbol_id, r.source_file_id, f.path,
                        r.is_reference, r.is_implementation, r.is_type_definition, r.is_definition
                 FROM symbol_relationships r LEFT JOIN files f ON f.id=r.source_file_id
                 WHERE r.source_symbol_id=?1 AND r.origin=?2 ORDER BY r.id LIMIT ?3"
            } else {
                "SELECT r.id, r.origin, r.source_raw_symbol, r.target_raw_symbol,
                        r.source_symbol_id, r.target_symbol_id, r.source_file_id, f.path,
                        r.is_reference, r.is_implementation, r.is_type_definition, r.is_definition
                 FROM symbol_relationships r LEFT JOIN files f ON f.id=r.source_file_id
                 WHERE r.source_symbol_id=?1 ORDER BY r.id LIMIT ?2"
            }
        } else if origin.is_some() {
            "SELECT r.id, r.origin, r.source_raw_symbol, r.target_raw_symbol,
                    r.source_symbol_id, r.target_symbol_id, r.source_file_id, f.path,
                    r.is_reference, r.is_implementation, r.is_type_definition, r.is_definition
             FROM symbol_relationships r LEFT JOIN files f ON f.id=r.source_file_id
             WHERE r.target_symbol_id=?1 AND r.origin=?2 ORDER BY r.id LIMIT ?3"
        } else {
            "SELECT r.id, r.origin, r.source_raw_symbol, r.target_raw_symbol,
                    r.source_symbol_id, r.target_symbol_id, r.source_file_id, f.path,
                    r.is_reference, r.is_implementation, r.is_type_definition, r.is_definition
             FROM symbol_relationships r LEFT JOIN files f ON f.id=r.source_file_id
             WHERE r.target_symbol_id=?1 ORDER BY r.id LIMIT ?2"
        };
        type Row = (
            i64,
            String,
            String,
            String,
            i64,
            i64,
            Option<i64>,
            Option<String>,
            i64,
            i64,
            i64,
            i64,
        );
        let fetch = effective_limit + 1;
        let rows: Vec<Row> = match (origin, direction) {
            (Some(origin), _) => {
                let mut stmt = conn.prepare(sql).unwrap();
                stmt.query_map(params![symbol_id, origin, fetch as i64], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                        row.get(8)?,
                        row.get(9)?,
                        row.get(10)?,
                        row.get(11)?,
                    ))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect()
            }
            (None, _) => {
                let mut stmt = conn.prepare(sql).unwrap();
                stmt.query_map(params![symbol_id, fetch as i64], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                        row.get(8)?,
                        row.get(9)?,
                        row.get(10)?,
                        row.get(11)?,
                    ))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect()
            }
        };
        let truncated = rows.len() > effective_limit;
        let edges: Vec<Value> = rows
            .into_iter()
            .take(effective_limit)
            .map(|row| {
                json!({
                    "relationship_id": row.0,
                    "origin": row.1,
                    "source_symbol": row.2,
                    "target_symbol": row.3,
                    "source_symbol_id": row.4,
                    "target_symbol_id": row.5,
                    "source_file_id": row.6,
                    "source_file": row.7,
                    "is_reference": row.8 != 0,
                    "is_implementation": row.9 != 0,
                    "is_type_definition": row.10 != 0,
                    "is_definition": row.11 != 0,
                })
            })
            .collect();
        json!({
            "snapshot_id": gen,
            "symbol_id": symbol_id,
            "direction": direction,
            "origin": origin,
            "limit": effective_limit,
            "edges": edges,
            "truncated": truncated,
        })
    }

    fn assert_page_shape(&self, payload: &Value) {
        let object = payload.as_object().unwrap();
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        let mut expected: Vec<&str> = PAGE_KEYS.to_vec();
        expected.sort_unstable();
        assert_eq!(keys, expected, "{payload}");
        assert!(payload["snapshot_id"].is_string());
        assert!(payload["symbol_id"].as_i64().is_some());
        assert!(matches!(
            payload["direction"].as_str(),
            Some("incoming" | "outgoing")
        ));
        assert!(payload["origin"].is_null() || payload["origin"].is_string());
        assert!((1..=100).contains(&payload["limit"].as_u64().unwrap()));
        assert!(payload["truncated"].is_boolean());
        for edge in payload["edges"].as_array().unwrap() {
            let edge_obj = edge.as_object().unwrap();
            let mut edge_keys: Vec<&str> = edge_obj.keys().map(String::as_str).collect();
            edge_keys.sort_unstable();
            let mut expected_edge: Vec<&str> = EDGE_KEYS.to_vec();
            expected_edge.sort_unstable();
            assert_eq!(edge_keys, expected_edge, "{edge}");
            assert!(edge["relationship_id"].as_i64().is_some());
            assert!(edge["origin"].is_string());
            assert!(edge["source_symbol"].is_string());
            assert!(edge["target_symbol"].is_string());
            assert!(edge["source_symbol_id"].as_i64().is_some());
            assert!(edge["target_symbol_id"].as_i64().is_some());
            assert!(edge["source_file_id"].as_i64().is_some());
            assert!(edge["source_file"].is_null() || edge["source_file"].is_string());
            for flag in [
                "is_reference",
                "is_implementation",
                "is_type_definition",
                "is_definition",
            ] {
                assert!(edge[flag].is_boolean(), "{edge}");
            }
            for forbidden in ["span", "range", "location", "start_line", "start_byte"] {
                assert!(edge.get(forbidden).is_none(), "{edge}");
            }
        }
    }

    fn assert_readonly_unchanged(&self) {
        assert_eq!(
            fs::read(self.index.join("CURRENT")).unwrap(),
            self.current_before
        );
        assert_eq!(fingerprint_tree(&self.index), self.index_baseline);
        assert_eq!(tree_snapshot(&self.repo), self.repo_baseline);
        assert!(!self.repo.join(".git").join("index.lock").exists());
    }
}

fn relationships_url(
    snapshot_id: Option<&str>,
    symbol_id: Option<i64>,
    direction: Option<&str>,
    origin: Option<&str>,
    limit: Option<usize>,
    extra: &str,
) -> String {
    let mut params: Vec<String> = Vec::new();
    if let Some(snapshot_id) = snapshot_id {
        params.push(format!("snapshot_id={}", query_encode(snapshot_id)));
    }
    if let Some(symbol_id) = symbol_id {
        params.push(format!("symbol_id={symbol_id}"));
    }
    if let Some(direction) = direction {
        params.push(format!("direction={}", query_encode(direction)));
    }
    if let Some(origin) = origin {
        params.push(format!("origin={}", query_encode(origin)));
    }
    if let Some(limit) = limit {
        params.push(format!("limit={limit}"));
    }
    let mut url = if params.is_empty() {
        RELATIONSHIPS_ROUTE.to_string()
    } else {
        format!("{RELATIONSHIPS_ROUTE}?{}", params.join("&"))
    };
    url.push_str(extra);
    url
}

#[allow(clippy::too_many_arguments)]
async fn parity_relationships(
    retained_port: u16,
    default_port: u16,
    fx: &RelationshipsFixture,
    gen: &str,
    symbol_id: i64,
    direction: &str,
    origin: Option<&str>,
    limit: Option<usize>,
) -> Value {
    let url = relationships_url(
        Some(gen),
        Some(symbol_id),
        Some(direction),
        origin,
        limit,
        "",
    );
    let (status, payload, body) = parity_get(retained_port, default_port, &url).await;
    assert_eq!(status, 200, "{url}: {payload}");
    fx.assert_page_shape(&payload);
    let expected = fx.oracle_page(gen, symbol_id, direction, origin, limit);
    assert_eq!(payload, expected, "{url}");
    assert!(!body.is_empty());
    payload
}

async fn http_post_json(port: u16, target: &str, body: &Value) -> (u16, Value, Vec<u8>) {
    let encoded = serde_json::to_vec(body).unwrap();
    let raw = tokio::time::timeout(Duration::from_secs(20), async move {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let request = format!(
            "POST {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            encoded.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        stream.write_all(&encoded).await.unwrap();
        stream.flush().await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        raw
    })
    .await
    .expect("POST request timed out");
    let (status, _headers, body_bytes) = parse_http_response("POST", &raw);
    let value = if body_bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body_bytes).unwrap_or_else(|error| {
            panic!(
                "invalid JSON ({error}) for POST {target}: {}",
                String::from_utf8_lossy(&body_bytes)
            )
        })
    };
    (status, value, body_bytes)
}

async fn assert_context_relationships_parity(
    default_port: u16,
    gen: &str,
    symbol_id: i64,
    direction: &str,
    origin: Option<&str>,
    limit: Option<usize>,
    expected_page: &Value,
) {
    let mut item = serde_json::Map::new();
    item.insert("kind".into(), json!("relationships"));
    item.insert("symbol_id".into(), json!(symbol_id));
    item.insert("direction".into(), json!(direction));
    if let Some(origin) = origin {
        item.insert("origin".into(), json!(origin));
    }
    if let Some(limit) = limit {
        item.insert("limit".into(), json!(limit));
    }
    let request = json!({
        "snapshot_id": gen,
        "items": [Value::Object(item)],
    });
    let (status, payload, _body) = http_post_json(default_port, "/api/v1/context", &request).await;
    assert_eq!(status, 200, "{payload}");
    assert_eq!(payload["items"][0]["ok"], true, "{payload}");
    assert_eq!(
        payload["items"][0]["data"], *expected_page,
        "context relationships data must match one-hop GET contract"
    );
}

async fn assert_relationship_error(
    port: u16,
    method: &str,
    query: &str,
    expected_status: u16,
    expected_code: &str,
) -> Value {
    let (status, headers, body) = http_raw(port, method, query).await;
    assert_eq!(
        status,
        expected_status,
        "{method} {query}: {}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json")
    );
    if method == "HEAD" {
        assert!(body.is_empty());
        return Value::Null;
    }
    let error: Value = serde_json::from_slice(&body).unwrap();
    assert_error_envelope(status, &error, expected_status, expected_code);
    error
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_relationships_fixed_generations_scip_oracle_routes_parity_and_chain() {
    let fx = RelationshipsFixture::new();
    let source_a = fx.source_symbol_id(&fx.gen_a, SOURCE_RAW);
    let many_a = fx.source_symbol_id(&fx.gen_a, MANY_RAW);
    let empty_a = fx.source_symbol_id(&fx.gen_a, EMPTY_RAW);
    let _ = (many_a, empty_a);
    // Fixture sanity: real SCIP facts, two origins, same-name identities,
    // local ids per origin, all flags, self-loop, >100 rows for Many.
    {
        let conn = fx.sqlite(&fx.gen_a);
        let distinct_sources: i64 = conn
            .query_row(
                "SELECT COUNT(DISTINCT source_symbol_id) FROM symbol_relationships WHERE source_raw_symbol=?1",
                [SOURCE_RAW],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            distinct_sources, 1,
            "same raw source key shares one id across origins"
        );
        let local_a = fx.target_symbol_id(&fx.gen_a, ORIGIN_A, "local 0");
        let local_b = fx.target_symbol_id(&fx.gen_a, ORIGIN_B, "local 0");
        assert_ne!(
            local_a, local_b,
            "local 0 is origin-scoped distinct identity"
        );
        let dup_a = fx.target_symbol_id(&fx.gen_a, ORIGIN_A, "cxx . pkg1 . Dup#");
        let dup_b = fx.target_symbol_id(&fx.gen_a, ORIGIN_A, "cxx . pkg2 . Dup#");
        assert_ne!(dup_a, dup_b);
        let name_a: String = conn
            .query_row("SELECT name FROM symbols WHERE id=?1", [dup_a], |r| {
                r.get(0)
            })
            .unwrap();
        let name_b: String = conn
            .query_row("SELECT name FROM symbols WHERE id=?1", [dup_b], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(name_a, name_b, "same display name, different identity");
        let (local_a_raw, local_a_key): (String, String) = conn
            .query_row(
                "SELECT raw_symbol, key FROM symbols WHERE id=?1",
                [local_a],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let (local_b_raw, local_b_key): (String, String) = conn
            .query_row(
                "SELECT raw_symbol, key FROM symbols WHERE id=?1",
                [local_b],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(local_a_raw, "local 0");
        assert_eq!(local_b_raw, "local 0");
        assert_ne!(local_a_key, local_b_key);
        let self_loop: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM symbol_relationships WHERE source_symbol_id=?1 AND target_symbol_id=?1",
                [source_a],
                |r| r.get(0),
            )
            .unwrap();
        assert!(self_loop >= 1, "legal self-loop edge");
        let source_file_id: i64 = conn
            .query_row("SELECT id FROM files WHERE path=?1", [SOURCE_FILE], |r| {
                r.get(0)
            })
            .unwrap();
        let provenance: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM symbol_relationships WHERE source_file_id=?1 AND source_raw_symbol=?2",
                params![source_file_id, SOURCE_RAW],
                |r| r.get(0),
            )
            .unwrap();
        assert!(provenance > 0);
        for flag in [
            "is_reference",
            "is_implementation",
            "is_type_definition",
            "is_definition",
        ] {
            let count: i64 = conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM symbol_relationships WHERE {flag}=1"),
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(count > 0, "missing true flag {flag}");
        }
        let many_a_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM symbol_relationships WHERE source_symbol_id=(SELECT DISTINCT source_symbol_id FROM symbol_relationships WHERE source_raw_symbol=?1) AND origin=?2",
                params![MANY_RAW, ORIGIN_A],
                |r| r.get(0),
            )
            .unwrap();
        let many_b_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM symbol_relationships WHERE source_symbol_id=(SELECT DISTINCT source_symbol_id FROM symbol_relationships WHERE source_raw_symbol=?1) AND origin=?2",
                params![MANY_RAW, ORIGIN_B],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(many_a_rows, 101);
        assert_eq!(many_b_rows, 100);
    }
    let edge_sets: Vec<Vec<EdgeKey>> = [&fx.gen_a, &fx.gen_b, &fx.gen_c]
        .iter()
        .map(|gen| {
            let conn = fx.sqlite(gen);
            let mut stmt = conn
                .prepare(
                    "SELECT origin, target_raw_symbol, is_reference, is_implementation, is_type_definition, is_definition
                     FROM symbol_relationships WHERE source_raw_symbol=?1 ORDER BY origin, target_raw_symbol, id",
                )
                .unwrap();
            stmt.query_map([SOURCE_RAW], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect()
        })
        .collect();
    assert_ne!(edge_sets[0], edge_sets[1], "A/B edge changes");
    assert_ne!(edge_sets[1], edge_sets[2], "B/C edge changes");
    assert_ne!(edge_sets[0], edge_sets[2]);
    // Independent original SCIP relationship facts vs persisted rows.
    for origin in [ORIGIN_A, ORIGIN_B] {
        let conn = fx.sqlite(&fx.gen_a);
        let mut stmt = conn
            .prepare(
                "SELECT target_raw_symbol, is_reference, is_implementation, is_type_definition, is_definition
                 FROM symbol_relationships WHERE source_raw_symbol=?1 AND origin=?2 ORDER BY id",
            )
            .unwrap();
        let rows: Vec<(String, i64, i64, i64, i64)> = stmt
            .query_map(params![SOURCE_RAW, origin], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let expected = source_edge_plan("A", origin);
        assert_eq!(rows.len(), expected.len(), "{origin}");
        for (row, (target, flags)) in rows.iter().zip(expected.iter()) {
            assert_eq!(row.0, *target, "{origin}");
            assert_eq!(
                (row.1 != 0, row.2 != 0, row.3 != 0, row.4 != 0),
                (flags[0], flags[1], flags[2], flags[3]),
                "{origin}: {target}"
            );
        }
    }

    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let c_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(c_service.pin_generation(&fx.gen_c).unwrap());

    let probe = relationships_url(
        Some(&fx.gen_a),
        Some(source_a),
        Some("outgoing"),
        Some(ORIGIN_A),
        Some(2),
        "",
    );
    // All eighteen previous constructors keep their path sets (relationships 404).
    for (label, app) in [
        ("file_xref", retained_file_xref_router(Arc::clone(&service))),
        ("file_xref_history", retained_file_xref_history_router(Arc::clone(&service))),
        ("file_xref_history_refs", retained_file_xref_history_refs_router(Arc::clone(&service))),
        ("file_xref_history_refs_blame", retained_file_xref_history_refs_blame_router(Arc::clone(&service))),
        ("search_default", retained_file_xref_history_refs_blame_search_router(Arc::clone(&service))),
        ("search_deadline", retained_file_xref_history_refs_blame_search_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("symbols_default", retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&service))),
        ("symbols_deadline", retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("files_default", retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(&service))),
        ("files_deadline", retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("tree_default", retained_file_xref_history_refs_blame_search_symbols_files_tree_router(Arc::clone(&service))),
        ("tree_deadline", retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("include_default", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(Arc::clone(&service))),
        ("include_deadline", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("file_symbols_default", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router(Arc::clone(&service))),
        ("file_symbols_deadline", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
        ("xref_spans_default", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router(Arc::clone(&service))),
        ("xref_spans_deadline", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router_with_deadline(Arc::clone(&service), Duration::from_secs(5))),
    ] {
        assert_eq!(oneshot_status(app, "GET", &probe).await, StatusCode::NOT_FOUND, "{label}");
    }
    let new_app = || {
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router(
            Arc::clone(&service),
        )
    };
    for (label, uri, expected) in [
        ("relationships mounted", probe.clone(), StatusCode::OK),
        (
            "file mounted",
            format!(
                "{FILE_ROUTE}?path={}&snapshot_id={}",
                query_encode(SOURCE_FILE),
                query_encode(&fx.gen_a)
            ),
            StatusCode::OK,
        ),
        (
            "file symbols mounted",
            format!(
                "/api/v1/file/symbols?path={}&snapshot_id={}",
                query_encode(SOURCE_FILE),
                query_encode(&fx.gen_a)
            ),
            StatusCode::OK,
        ),
        (
            "xref spans mounted",
            format!(
                "/api/v1/xref/spans?path={}&snapshot_id={}",
                query_encode(SOURCE_FILE),
                query_encode(&fx.gen_a)
            ),
            StatusCode::OK,
        ),
        (
            "include mounted",
            format!(
                "/api/v1/include?path={}&target=x&line=0&quoted=true&snapshot_id={}",
                query_encode(SOURCE_FILE),
                query_encode(&fx.gen_a)
            ),
            StatusCode::OK,
        ),
        (
            "tree mounted",
            format!(
                "/api/v1/tree?path=src&snapshot_id={}",
                query_encode(&fx.gen_a)
            ),
            StatusCode::OK,
        ),
        (
            "context absent",
            "/api/v1/context".to_string(),
            StatusCode::NOT_FOUND,
        ),
        (
            "health absent",
            "/api/v1/health".to_string(),
            StatusCode::NOT_FOUND,
        ),
    ] {
        let method = if label == "context absent" {
            "POST"
        } else {
            "GET"
        };
        assert_eq!(
            oneshot_status(new_app(), method, &uri).await,
            expected,
            "{label}"
        );
    }

    let (port, server) = start_router(new_app()).await;
    let (c_port, c_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router(
            Arc::clone(&c_service),
        ),
    )
    .await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let (default_b_port, default_b) = start_default_http(&fx.index, &fx.gen_b).await;
    let (default_c_port, default_c) = start_default_http(&fx.index, &fx.gen_c).await;
    fs::write(fx.index.join("CURRENT"), b"gen-current-tombstone\n").unwrap();
    let port_for = |gen: &str| if gen == fx.gen_c { c_port } else { port };
    let default_for = |gen: &str| {
        if gen == fx.gen_a {
            default_a_port
        } else if gen == fx.gen_b {
            default_b_port
        } else {
            default_c_port
        }
    };

    for gen in [fx.gen_a.clone(), fx.gen_b.clone(), fx.gen_c.clone()] {
        let source_id = fx.source_symbol_id(&gen, SOURCE_RAW);
        let many_id = fx.source_symbol_id(&gen, MANY_RAW);
        let empty_id = fx.source_symbol_id(&gen, EMPTY_RAW);
        let other_source_id = fx.source_symbol_id(&gen, OTHER_SOURCE_RAW);
        let local_a = fx.target_symbol_id(&gen, ORIGIN_A, "local 0");
        let local_b = fx.target_symbol_id(&gen, ORIGIN_B, "local 0");
        let target_id = fx.target_symbol_id(&gen, ORIGIN_A, "cxx . demo/ Target#");
        // Real merged/filter/incoming/outgoing/self-loop/empty/provenance pages.
        let merged = parity_relationships(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            source_id,
            "outgoing",
            None,
            None,
        )
        .await;
        let merged_a = parity_relationships(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            source_id,
            "outgoing",
            Some(ORIGIN_A),
            None,
        )
        .await;
        let merged_b = parity_relationships(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            source_id,
            "outgoing",
            Some(ORIGIN_B),
            Some(20),
        )
        .await;
        assert!(
            merged["edges"].as_array().unwrap().len()
                >= merged_a["edges"].as_array().unwrap().len()
        );
        assert!(merged_a["edges"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["origin"] == ORIGIN_A));
        assert!(merged_b["edges"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["origin"] == ORIGIN_B));
        assert!(merged["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["source_symbol"] == SOURCE_RAW
                && e["target_symbol"] == SOURCE_RAW
                && e["source_symbol_id"] == e["target_symbol_id"]));
        let every_flag = [
            ("is_reference", "cxx . demo/ Target#"),
            ("is_type_definition", "cxx . demo/ Other#"),
            ("is_implementation", "cxx . demo/ Impl#"),
            ("is_definition", "cxx . demo/ Def#"),
        ];
        if gen == fx.gen_a {
            for (flag, target) in every_flag {
                let found = merged_a["edges"].as_array().unwrap().iter().any(|e| {
                    e["origin"] == ORIGIN_A
                        && e["target_symbol"] == target
                        && e[flag] == true
                        && e["source_file_id"].as_i64().is_some()
                        && e["source_file"] == SOURCE_FILE
                });
                assert!(found, "{gen}: missing {flag} edge to {target}: {merged_a}");
            }
        } else {
            for flag in [
                "is_reference",
                "is_implementation",
                "is_type_definition",
                "is_definition",
            ] {
                assert!(
                    merged["edges"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|edge| edge[flag] == true),
                    "{gen}: missing any true {flag} edge: {merged}"
                );
            }
        }
        assert!(merged_a["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["source_file"] == SOURCE_FILE && e["source_file_id"].as_i64().is_some()));
        let other = parity_relationships(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            other_source_id,
            "outgoing",
            None,
            None,
        )
        .await;
        assert_eq!(other["edges"].as_array().unwrap().len(), 2);
        assert!(other["edges"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["source_file"] == OTHER_FILE
                && (e["origin"] == ORIGIN_A || e["origin"] == ORIGIN_B)));
        let local_a_in = parity_relationships(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            local_a,
            "incoming",
            Some(ORIGIN_A),
            None,
        )
        .await;
        let local_b_in = parity_relationships(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            local_b,
            "incoming",
            Some(ORIGIN_B),
            None,
        )
        .await;
        assert!(!local_a_in["edges"].as_array().unwrap().is_empty());
        assert!(!local_b_in["edges"].as_array().unwrap().is_empty());
        let target_in = parity_relationships(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            target_id,
            "incoming",
            None,
            None,
        )
        .await;
        assert!(target_in["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["source_symbol"] == SOURCE_RAW));
        let empty = parity_relationships(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            empty_id,
            "outgoing",
            Some(ORIGIN_A),
            None,
        )
        .await;
        assert_eq!(empty["edges"], json!([]));
        assert_eq!(empty["truncated"], false);
        let empty_in = parity_relationships(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            empty_id,
            "incoming",
            None,
            None,
        )
        .await;
        assert_eq!(empty_in["edges"], json!([]));
        // limit boundary with real >100 rows.
        let many_a = parity_relationships(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            many_id,
            "outgoing",
            Some(ORIGIN_A),
            Some(100),
        )
        .await;
        assert_eq!(many_a["edges"].as_array().unwrap().len(), 100);
        assert_eq!(many_a["truncated"], true);
        let many_b = parity_relationships(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            many_id,
            "outgoing",
            Some(ORIGIN_B),
            Some(100),
        )
        .await;
        assert_eq!(many_b["edges"].as_array().unwrap().len(), 100);
        assert_eq!(many_b["truncated"], false);
        let many_merged = parity_relationships(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            many_id,
            "outgoing",
            None,
            Some(100),
        )
        .await;
        assert_eq!(many_merged["edges"].as_array().unwrap().len(), 100);
        assert_eq!(many_merged["truncated"], true);
        let many_default = parity_relationships(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            many_id,
            "outgoing",
            None,
            None,
        )
        .await;
        assert_eq!(many_default["edges"].as_array().unwrap().len(), 20);
        assert_eq!(many_default["limit"], 20);
        assert_eq!(many_default["truncated"], true);
        let many_one = parity_relationships(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            many_id,
            "outgoing",
            None,
            Some(1),
        )
        .await;
        assert_eq!(many_one["edges"].as_array().unwrap().len(), 1);
        assert_eq!(many_one["limit"], 1);
        assert_eq!(many_one["truncated"], true);
        let two = parity_relationships(
            port_for(&gen),
            default_for(&gen),
            &fx,
            &gen,
            source_id,
            "outgoing",
            None,
            Some(2),
        )
        .await;
        assert_eq!(two["edges"].as_array().unwrap().len(), 2);
        assert_eq!(two["truncated"], true);
        // Default context data contract parity for representative queries.
        assert_context_relationships_parity(
            default_for(&gen),
            &gen,
            source_id,
            "outgoing",
            None,
            None,
            &merged,
        )
        .await;
        assert_context_relationships_parity(
            default_for(&gen),
            &gen,
            source_id,
            "outgoing",
            Some(ORIGIN_A),
            None,
            &merged_a,
        )
        .await;
        assert_context_relationships_parity(
            default_for(&gen),
            &gen,
            target_id,
            "incoming",
            None,
            None,
            &target_in,
        )
        .await;
        assert_context_relationships_parity(
            default_for(&gen),
            &gen,
            many_id,
            "outgoing",
            Some(ORIGIN_A),
            Some(100),
            &many_a,
        )
        .await;
        assert_context_relationships_parity(
            default_for(&gen),
            &gen,
            empty_id,
            "outgoing",
            Some(ORIGIN_A),
            None,
            &empty,
        )
        .await;
        // Special raw origin once-decode and double-encoded negative.
        let encoded_url = relationships_url(
            Some(&gen),
            Some(source_id),
            Some("outgoing"),
            Some(ORIGIN_A),
            Some(3),
            "",
        );
        let raw_origin_url = format!(
            "{RELATIONSHIPS_ROUTE}?snapshot_id={}&symbol_id={source_id}&direction=outgoing&origin=ctx+%2B%252B&limit=3",
            query_encode(&gen)
        );
        let (status, _h, bytes) = http_raw(port_for(&gen), "GET", &raw_origin_url).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
        let decoded: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(decoded["origin"], ORIGIN_A);
        let (_, encoded_payload, encoded_bytes) =
            parity_get(port_for(&gen), default_for(&gen), &encoded_url).await;
        assert_eq!(decoded, encoded_payload);
        assert_eq!(bytes, encoded_bytes);
        let double_url = format!(
            "{RELATIONSHIPS_ROUTE}?snapshot_id={}&symbol_id={source_id}&direction=outgoing&origin=ctx%2520%252B%25252B",
            query_encode(&gen)
        );
        let (status, _h, double_bytes) = http_raw(port_for(&gen), "GET", &double_url).await;
        assert_eq!(status, 200);
        let double_payload: Value = serde_json::from_slice(&double_bytes).unwrap();
        assert_ne!(double_payload["origin"], ORIGIN_A);
        assert_eq!(double_payload["edges"], json!([]));
    }
    // Padded resident pin trims to A; default HTTP parity; no default capture.
    let trimmed_pin = format!("  {}  ", fx.gen_a);
    let padded_url = relationships_url(
        Some(&trimmed_pin),
        Some(source_a),
        Some("outgoing"),
        Some(ORIGIN_A),
        Some(2),
        "",
    );
    let (padded_status, padded_payload, padded_body) =
        parity_get(port, default_a_port, &padded_url).await;
    assert_eq!(padded_status, 200, "{padded_payload}");
    assert_eq!(padded_payload["snapshot_id"], fx.gen_a);
    assert_eq!(
        padded_payload,
        fx.oracle_page(&fx.gen_a, source_a, "outgoing", Some(ORIGIN_A), Some(2))
    );
    assert!(!padded_body.is_empty());
    let raw_plus_padded = format!(
        "{RELATIONSHIPS_ROUTE}?snapshot_id=++{}++&symbol_id={source_a}&direction=outgoing&origin=ctx+%2B%252B&limit=2",
        fx.gen_a
    );
    let (status, headers, body) = http_raw(port, "GET", &raw_plus_padded).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(body, padded_body);
    let double_pin = format!("snapshot_id=%2520%2520{}%2520%2520", fx.gen_a);
    let double_pin_url =
        format!("{RELATIONSHIPS_ROUTE}?{double_pin}&symbol_id={source_a}&direction=outgoing");
    assert_relationship_error(port, "GET", &double_pin_url, 409, "snapshot_mismatch").await;

    // Missing/empty/whitespace pin -> 400 (never default capture/409); wrong
    // pin precedence before direction/limit/symbol; extraction 400 before pin;
    // no admission/cold-load on failures.
    let load_before = service.registry_status().load_attempts_total;
    let base = format!("symbol_id={source_a}&direction=outgoing");
    for query in [
        format!("{RELATIONSHIPS_ROUTE}?{base}"),
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id=&{base}"),
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id=+++&{base}"),
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id=+++&symbol_id={source_a}&direction=sideways"),
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id=wrong&symbol_id={source_a}&direction=sideways"),
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id=wrong&symbol_id={source_a}&direction=outgoing&limit=0"),
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id=wrong&symbol_id=999999999&direction=outgoing"),
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id=CURRENT&{base}"),
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id=..%2Fgen&{base}"),
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id=gen_unknown&{base}"),
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id={}&{base}", fx.gen_c),
    ] {
        let before = service.admission_stats();
        let expected = if query.contains("snapshot_id=wrong")
            || query.contains("snapshot_id=CURRENT")
            || query.contains("snapshot_id=..")
            || query.contains("snapshot_id=gen_unknown")
            || query.contains(&fx.gen_c)
        {
            (409, "snapshot_mismatch")
        } else if query.contains("symbol_id=999999999") {
            (404, "not_found")
        } else {
            (400, "bad_request")
        };
        let error = assert_relationship_error(port, "GET", &query, expected.0, expected.1).await;
        if expected.0 == 400 && query.contains("snapshot_id=+++") {
            assert!(error["error"].as_str().unwrap().contains("snapshot_id"));
        }
        assert_eq!(service.admission_stats().executions_started_total, before.executions_started_total, "{query}");
    }
    assert_eq!(service.registry_status().load_attempts_total, load_before);
    // Extraction errors run before handler pin; valid-pin typed errors.
    for query in [
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id={}&direction=outgoing", query_encode(&fx.gen_a)),
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id={}&symbol_id={source_a}", query_encode(&fx.gen_a)),
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id={}&symbol_id=abc&direction=outgoing", query_encode(&fx.gen_a)),
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id={}&symbol_id={source_a}&direction=outgoing&limit=-1", query_encode(&fx.gen_a)),
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id={}&symbol_id={source_a}&direction=outgoing&limit=abc", query_encode(&fx.gen_a)),
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id={}&symbol_id={source_a}&direction=outgoing&limit=0", query_encode(&fx.gen_a)),
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id={}&symbol_id={source_a}&direction=outgoing&limit=101", query_encode(&fx.gen_a)),
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id={}&symbol_id={source_a}&direction=outgoing&limit=18446744073709551616", query_encode(&fx.gen_a)),
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id={}&symbol_id=999999999&direction=outgoing&limit=0", query_encode(&fx.gen_a)),
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id={}&symbol_id=999999999&direction=outgoing&limit=101", query_encode(&fx.gen_a)),
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id=wrong&symbol_id={source_a}&direction=outgoing&limit=abc"),
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id={}&snapshot_id={}&symbol_id={source_a}&direction=outgoing", query_encode(&fx.gen_a), query_encode(&fx.gen_a)),
        format!("{RELATIONSHIPS_ROUTE}?snapshot_id={}&symbol_id={source_a}&direction=outgoing&origin=a&origin=b", query_encode(&fx.gen_a)),
    ] {
        assert_relationship_error(port, "GET", &query, 400, "bad_request").await;
    }
    let huge_direction = "x".repeat(5000);
    let huge_url = relationships_url(
        Some(&fx.gen_a),
        Some(source_a),
        Some(&huge_direction),
        None,
        None,
        "",
    );
    let (status, _h, huge_body) = http_raw(port, "GET", &huge_url).await;
    assert_eq!(status, 400);
    assert!(huge_body.len() < 1000);
    assert!(!String::from_utf8_lossy(&huge_body).contains(&huge_direction));
    // Unknown query ignored byte-identically.
    let base_url = relationships_url(
        Some(&fx.gen_a),
        Some(source_a),
        Some("outgoing"),
        Some(ORIGIN_A),
        Some(3),
        "",
    );
    let (status, _h, base_bytes) = http_raw(port, "GET", &base_url).await;
    assert_eq!(status, 200);
    for extra in [
        "&future=1",
        "&repo=/etc/passwd",
        "&root=/elsewhere",
        "&deadline_ms=0",
    ] {
        let (status, _h, bytes) = http_raw(port, "GET", &format!("{base_url}{extra}")).await;
        assert_eq!(status, 200, "{extra}");
        assert_eq!(bytes, base_bytes, "{extra}");
    }
    // Unknown symbol and empty/unknown origin semantics.
    let unknown_symbol = relationships_url(
        Some(&fx.gen_a),
        Some(999_999_999),
        Some("outgoing"),
        None,
        None,
        "",
    );
    assert_relationship_error(port, "GET", &unknown_symbol, 404, "not_found").await;
    let empty_origin = parity_relationships(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        source_a,
        "outgoing",
        Some(""),
        None,
    )
    .await;
    assert_eq!(empty_origin["edges"], json!([]));
    assert_eq!(empty_origin["origin"], "");
    let unknown_origin = parity_relationships(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        source_a,
        "outgoing",
        Some("nothing"),
        None,
    )
    .await;
    assert_eq!(unknown_origin["edges"], json!([]));

    // HEAD fallback and 405 methods.
    for target in [
        relationships_url(
            Some(&fx.gen_a),
            Some(source_a),
            Some("outgoing"),
            Some(ORIGIN_A),
            Some(2),
            "",
        ),
        relationships_url(None, Some(source_a), Some("outgoing"), None, None, ""),
        relationships_url(
            Some(&fx.gen_a),
            Some(999_999_999),
            Some("outgoing"),
            None,
            None,
            "",
        ),
        relationships_url(
            Some(&fx.gen_a),
            Some(source_a),
            Some("sideways"),
            None,
            None,
            "",
        ),
        relationships_url(
            Some("wrong"),
            Some(source_a),
            Some("outgoing"),
            None,
            None,
            "",
        ),
    ] {
        let (gs, gh, gb) = http_raw(port, "GET", &target).await;
        let (hs, hh, hb) = http_raw(port, "HEAD", &target).await;
        assert_eq!(hs, gs, "{target}");
        assert_eq!(hb, b"", "{target}");
        assert_eq!(header_value(&hh, "content-type"), Some("application/json"));
        assert_eq!(
            header_value(&hh, "content-type"),
            header_value(&gh, "content-type")
        );
        if let Some(length) = header_value(&gh, "content-length") {
            assert_eq!(
                header_value(&hh, "content-length"),
                Some(length),
                "{target}"
            );
        }
        if gs == 200 {
            assert_eq!(
                header_value(&gh, "content-length"),
                Some(gb.len().to_string().as_str())
            );
        }
    }
    for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
        let (status, _h, _b) = http_raw(
            port,
            method,
            &relationships_url(
                Some(&fx.gen_a),
                Some(source_a),
                Some("outgoing"),
                None,
                None,
                "",
            ),
        )
        .await;
        assert_eq!(status, 405, "{method}");
    }

    fs::write(fx.index.join("CURRENT"), &fx.current_before).unwrap();
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    assert_eq!(c_service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(c_server).await;
    stop_router(default_a).await;
    stop_router(default_b).await;
    stop_router(default_c).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_relationships_deadline_constructor_compatibility_and_no_default() {
    let fx = RelationshipsFixture::new();
    let source_a = fx.source_symbol_id(&fx.gen_a, SOURCE_RAW);
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (normal_port, normal_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router(Arc::clone(&service)),
    )
    .await;
    let (zero_port, zero_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router_with_deadline(
            Arc::clone(&service),
            Duration::ZERO,
        ),
    )
    .await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let rel_url = relationships_url(
        Some(&fx.gen_a),
        Some(source_a),
        Some("outgoing"),
        Some(ORIGIN_A),
        Some(2),
        "",
    );
    let (status, payload, body) = parity_get(normal_port, default_a_port, &rel_url).await;
    assert_eq!(status, 200, "{payload}");
    fx.assert_page_shape(&payload);
    assert_eq!(
        payload,
        fx.oracle_page(&fx.gen_a, source_a, "outgoing", Some(ORIGIN_A), Some(2))
    );
    assert!(!body.is_empty());
    let search_url = format!(
        "/api/v1/search?q={}&snapshot_id={}",
        query_encode("source_a"),
        query_encode(&fx.gen_a)
    );
    let (status, normal_search, _) = parity_get(normal_port, default_a_port, &search_url).await;
    assert_eq!(status, 200, "{normal_search}");
    let before = service.admission_stats();
    let (status, headers, error, _) = http_json(zero_port, "GET", &search_url).await;
    assert_eq!(status, 504, "{error}");
    assert_error_envelope(status, &error, 504, "search_deadline_exceeded");
    assert_eq!(header_value(&headers, "retry-after"), None);
    let after = service.admission_stats();
    assert_eq!(
        after.executions_started_total,
        before.executions_started_total + 1
    );
    assert_eq!(
        after.executions_finished_total,
        before.executions_finished_total + 1
    );
    assert_eq!(
        after.executions_errored_total,
        before.executions_errored_total + 1
    );
    assert_eq!(after.search_cancelled_executions_total, 0);
    assert_eq!(after.executing_now, 0);
    assert_eq!(after.in_flight_now, 0);
    assert_eq!(after.available_permits, 1);
    assert_eq!(service.history_stats().active_sessions, 0);
    let (status, zero_payload, zero_body) = parity_get(zero_port, default_a_port, &rel_url).await;
    assert_eq!(status, 200, "{zero_payload}");
    assert_eq!(zero_payload, payload);
    assert_eq!(zero_body, body);
    for (url, label) in [
        (
            format!(
                "/api/v1/files?path=src&snapshot_id={}",
                query_encode(&fx.gen_a)
            ),
            "files",
        ),
        (
            format!(
                "/api/v1/symbols?name=source_a&snapshot_id={}",
                query_encode(&fx.gen_a)
            ),
            "symbols",
        ),
        (
            format!(
                "/api/v1/tree?path=src&depth=1&snapshot_id={}",
                query_encode(&fx.gen_a)
            ),
            "tree",
        ),
        (
            format!(
                "/api/v1/include?path={}&line=0&target=x&quoted=true&snapshot_id={}",
                query_encode(SOURCE_FILE),
                query_encode(&fx.gen_a)
            ),
            "include",
        ),
        (
            format!(
                "/api/v1/file/symbols?path={}&snapshot_id={}",
                query_encode(SOURCE_FILE),
                query_encode(&fx.gen_a)
            ),
            "file_symbols",
        ),
        (
            format!(
                "/api/v1/xref/spans?path={}&snapshot_id={}",
                query_encode(SOURCE_FILE),
                query_encode(&fx.gen_a)
            ),
            "xref_spans",
        ),
    ] {
        let (status, payload, _) = parity_get(zero_port, default_a_port, &url).await;
        assert_eq!(status, 200, "{label}: {payload}");
    }
    for (label, app) in [
        ("old_xref_spans_default", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router(Arc::clone(&service))),
        ("old_xref_spans_deadline", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router_with_deadline(Arc::clone(&service), Duration::ZERO)),
        ("old_include_default", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(Arc::clone(&service))),
        ("old_file_symbols_default", retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router(Arc::clone(&service))),
        ("old_search_deadline", retained_file_xref_history_refs_blame_search_router_with_deadline(Arc::clone(&service), Duration::ZERO)),
    ] {
        assert_eq!(oneshot_status(app, "GET", &rel_url).await, StatusCode::NOT_FOUND, "{label}");
    }
    let no_default = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(no_default.pin_generation(&fx.gen_a).unwrap());
    let (no_default_port, no_default_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router(Arc::clone(&no_default)),
    )
    .await;
    let load_before = no_default.registry_status().load_attempts_total;
    let no_pin_url = relationships_url(
        None,
        Some(source_a),
        Some("outgoing"),
        Some(ORIGIN_A),
        Some(2),
        "",
    );
    let error =
        assert_relationship_error(no_default_port, "GET", &no_pin_url, 400, "bad_request").await;
    assert!(error["error"].as_str().unwrap().contains("snapshot_id"));
    let empty_pin = relationships_url(
        Some("   "),
        Some(source_a),
        Some("outgoing"),
        None,
        None,
        "",
    );
    assert_relationship_error(no_default_port, "GET", &empty_pin, 400, "bad_request").await;
    let nd_stats = no_default.admission_stats();
    assert_eq!(nd_stats.executions_started_total, 0);
    assert_eq!(nd_stats.queue_entries_total, 0);
    assert_eq!(
        no_default.registry_status().load_attempts_total,
        load_before
    );
    let (status, pinned_payload, pinned_body) =
        parity_get(no_default_port, default_a_port, &rel_url).await;
    assert_eq!(status, 200, "{pinned_payload}");
    assert_eq!(pinned_payload, payload);
    assert_eq!(pinned_body, body);
    let (status, _headers, error, _) = http_json(
        no_default_port,
        "GET",
        &relationships_url(
            Some("gen_unknown"),
            Some(source_a),
            Some("outgoing"),
            None,
            None,
            "",
        ),
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    assert_eq!(
        no_default.registry_status().load_attempts_total,
        load_before
    );
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(no_default.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(zero_server).await;
    stop_router(normal_server).await;
    stop_router(no_default_server).await;
    stop_router(default_a).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_relationships_queue_saturation_timeout_queued_rst_and_recovery_over_real_tcp(
) {
    let fx = RelationshipsFixture::new();
    let source_a = fx.source_symbol_id(&fx.gen_a, SOURCE_RAW);
    let source_b = fx.source_symbol_id(&fx.gen_b, SOURCE_RAW);
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 1, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router(Arc::clone(&service)),
    )
    .await;
    let a_url = relationships_url(
        Some(&fx.gen_a),
        Some(source_a),
        Some("outgoing"),
        Some(ORIGIN_A),
        Some(2),
        "",
    );
    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let holder_started = service.admission_stats().executions_started_total;
    let queued_task = {
        let a_url = a_url.clone();
        tokio::spawn(async move { http_json(port, "GET", &a_url).await })
    };
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "HTTP relationships request queued",
    )
    .await;
    let (sat_status, sat_headers, sat_error, _) = http_json(port, "GET", &a_url).await;
    assert_error_envelope(sat_status, &sat_error, 503, "busy");
    assert_eq!(header_value(&sat_headers, "retry-after"), Some("1"));
    assert!(
        sat_error["error"].as_str().unwrap().contains("saturated"),
        "{sat_error}"
    );
    assert_eq!(
        service.admission_stats().executions_started_total,
        holder_started
    );
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    let (queued_status, _, queued_payload, queued_body) = queued_task.await.unwrap();
    assert_eq!(queued_status, 200, "{queued_payload}");
    assert_eq!(queued_payload["snapshot_id"], fx.gen_a);
    fx.assert_page_shape(&queued_payload);
    assert_eq!(
        queued_payload,
        fx.oracle_page(&fx.gen_a, source_a, "outgoing", Some(ORIGIN_A), Some(2))
    );
    assert!(!queued_body.is_empty());
    assert_eq!(service.status().waiting_queued_requests, 0);
    assert_eq!(
        service.admission_stats().executions_started_total,
        holder_started + 1
    );
    let b_url = relationships_url(
        Some(&fx.gen_b),
        Some(source_b),
        Some("outgoing"),
        Some(ORIGIN_A),
        Some(2),
        "",
    );
    let (status, _, b_payload, b_body) = http_json(port, "GET", &b_url).await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(b_payload["snapshot_id"], fx.gen_b);
    assert_eq!(
        b_payload,
        fx.oracle_page(&fx.gen_b, source_b, "outgoing", Some(ORIGIN_A), Some(2))
    );
    assert!(!b_body.is_empty());
    let prepared_a = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let checkout = prepared_a.acquire_checkout().unwrap();
    let admission_before_no_idle = service.admission_stats();
    let (status, headers, error, _) = http_json(port, "GET", &a_url).await;
    assert_error_envelope(status, &error, 503, "busy");
    assert_eq!(header_value(&headers, "retry-after"), Some("1"));
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("idle SQLite connection"),
        "{error}"
    );
    assert_eq!(
        service.admission_stats().executions_started_total,
        admission_before_no_idle.executions_started_total
    );
    let (status, _, still_b, _) = http_json(port, "GET", &b_url).await;
    assert_eq!(status, 200, "{still_b}");
    assert_eq!(still_b["snapshot_id"], fx.gen_b);
    drop(checkout);
    drop(prepared_a);
    let (status, _, recovered_a, _) = http_json(port, "GET", &a_url).await;
    assert_eq!(status, 200, "{recovered_a}");
    assert_eq!(recovered_a["snapshot_id"], fx.gen_a);
    expect_send_recv_queued_rst(&service, port, &a_url, &b_url).await;
    let (status, _, after_rst_b, _) = http_json(port, "GET", &b_url).await;
    assert_eq!(status, 200, "{after_rst_b}");
    assert_eq!(after_rst_b["snapshot_id"], fx.gen_b);

    let timeout_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_millis(150)),
    )
    .unwrap();
    drop(timeout_service.initialize_default(&fx.gen_a).unwrap());
    drop(timeout_service.pin_generation(&fx.gen_b).unwrap());
    let (timeout_port, timeout_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router_with_deadline(
            Arc::clone(&timeout_service),
            Duration::from_secs(5),
        ),
    )
    .await;
    let (timeout_holder, release_timeout_holder) =
        start_blocking_holder(Arc::clone(&timeout_service)).await;
    let timeout_started = timeout_service.admission_stats().executions_started_total;
    let timeout_result = tokio::time::timeout(
        Duration::from_secs(5),
        http_json(timeout_port, "GET", &a_url),
    )
    .await
    .expect("queue timeout response must arrive");
    assert_error_envelope(timeout_result.0, &timeout_result.2, 503, "busy");
    assert_eq!(header_value(&timeout_result.1, "retry-after"), Some("1"));
    assert!(timeout_result.2["error"]
        .as_str()
        .unwrap()
        .contains("queue exceeded"));
    let timeout_stats = timeout_service.admission_stats();
    assert_eq!(timeout_stats.executions_started_total, timeout_started);
    assert_eq!(timeout_stats.queue_timeouts_total, 1);
    assert_eq!(timeout_stats.waiting_now, 0);
    release_timeout_holder.send(()).unwrap();
    timeout_holder.await.unwrap();
    wait_admission_idle(&timeout_service).await;
    let (status, _, timeout_b, _) = http_json(timeout_port, "GET", &b_url).await;
    assert_eq!(status, 200, "{timeout_b}");
    assert_eq!(timeout_b["snapshot_id"], fx.gen_b);
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(timeout_service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(timeout_server).await;
}

async fn expect_send_recv_queued_rst(
    service: &Arc<RetainedService>,
    port: u16,
    a_url: &str,
    b_url: &str,
) {
    let (holder, release_holder) = start_blocking_holder(Arc::clone(service)).await;
    let stats_holder_rst = service.admission_stats();
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_zero_linger().unwrap();
    let mut client = socket
        .connect(format!("127.0.0.1:{port}").parse().unwrap())
        .await
        .unwrap();
    let rst_request = format!(
        "GET {a_url} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    client.write_all(rst_request.as_bytes()).await.unwrap();
    client.flush().await.unwrap();
    wait_until(
        Duration::from_secs(5),
        || {
            let stats = service.admission_stats();
            stats.waiting_now >= 1
                || stats.queue_cancelled_total > stats_holder_rst.queue_cancelled_total
        },
        "queued RST request waiting",
    )
    .await;
    if service.admission_stats().waiting_now >= 1 {
        drop(client);
    }
    wait_until(
        Duration::from_secs(5),
        || {
            let stats = service.admission_stats();
            stats.waiting_now == 0
                && stats.queue_cancelled_total > stats_holder_rst.queue_cancelled_total
        },
        "queued RST cancellation cleanup",
    )
    .await;
    assert_eq!(
        service.admission_stats().executions_started_total,
        stats_holder_rst.executions_started_total
    );
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    wait_admission_idle(service).await;
    let (status, _, b_payload, _) = http_json(port, "GET", b_url).await;
    assert_eq!(status, 200, "{b_payload}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_relationships_body_gate_head_direct_drop_and_rst_ownership_release() {
    let fx = RelationshipsFixture::new();
    let source_a = fx.source_symbol_id(&fx.gen_a, SOURCE_RAW);
    let source_b = fx.source_symbol_id(&fx.gen_b, SOURCE_RAW);
    let source_c = fx.source_symbol_id(&fx.gen_c, SOURCE_RAW);
    let held_url = relationships_url(
        Some(&fx.gen_a),
        Some(source_a),
        Some("outgoing"),
        Some(ORIGIN_A),
        Some(2),
        "",
    );
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let gate = BodyGate::new();
    let app = retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router(Arc::clone(&service))
        .layer(axum::middleware::from_fn_with_state(gate.clone(), gate_relationships_body_first_frame));
    let (port, server) = start_router(app).await;
    let (normal_status, normal_headers, normal_payload, normal_body) =
        http_json(port, "GET", &held_url).await;
    assert_eq!(normal_status, 200, "{normal_payload}");
    assert_eq!(
        header_value(&normal_headers, "content-type"),
        Some("application/json")
    );
    fx.assert_page_shape(&normal_payload);
    assert_eq!(
        normal_payload,
        fx.oracle_page(&fx.gen_a, source_a, "outgoing", Some(ORIGIN_A), Some(2))
    );
    let mut held_client = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let held_request = format!(
        "GET {held_url} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nx-test-body-gate: 1\r\nConnection: close\r\n\r\n"
    );
    held_client
        .write_all(held_request.as_bytes())
        .await
        .unwrap();
    held_client.flush().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
        .await
        .expect("gated relationships response must produce its first real body frame");
    let stats = service.admission_stats();
    assert_eq!(stats.in_flight_now, 0);
    assert_eq!(stats.executing_now, 0);
    assert_eq!(stats.available_permits, 1);
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let b_url = relationships_url(
        Some(&fx.gen_b),
        Some(source_b),
        Some("outgoing"),
        Some(ORIGIN_A),
        Some(2),
        "",
    );
    let (status, _, b_payload, _) = http_json(port, "GET", &b_url).await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(b_payload["snapshot_id"], fx.gen_b);
    assert_eq!(
        b_payload,
        fx.oracle_page(&fx.gen_b, source_b, "outgoing", Some(ORIGIN_A), Some(2))
    );
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    assert!(matches!(
        service.pin_generation(&fx.gen_c).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    let admission_before_head = service.admission_stats();
    let (head_status, head_headers, head_body) = http_raw(port, "HEAD", &held_url).await;
    assert_eq!(head_status, 200);
    assert_eq!(
        header_value(&head_headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(
        header_value(&head_headers, "content-length"),
        Some(normal_body.len().to_string().as_str())
    );
    assert!(head_body.is_empty());
    assert_eq!(
        service.admission_stats().executions_started_total,
        admission_before_head.executions_started_total + 1
    );
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    gate.resume.notify_one();
    let mut held_raw = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(15),
        held_client.read_to_end(&mut held_raw),
    )
    .await
    .expect("draining gated relationships response must complete")
    .unwrap();
    let (held_status, held_headers, held_body) = parse_http_response("GET", &held_raw);
    assert_eq!(held_status, 200);
    assert_eq!(
        header_value(&held_headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(held_body, normal_body);
    wait_until(
        Duration::from_secs(10),
        || matches!(service.release_resident(&fx.gen_a), Ok(true)),
        "A release after gated relationships body drain",
    )
    .await;
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let c_url = relationships_url(
        Some(&fx.gen_c),
        Some(source_c),
        Some("outgoing"),
        Some(ORIGIN_A),
        Some(2),
        "",
    );
    let (status, _, c_payload, _) = http_json(port, "GET", &c_url).await;
    assert_eq!(status, 200, "{c_payload}");
    assert_eq!(c_payload["snapshot_id"], fx.gen_c);
    assert_eq!(
        c_payload,
        fx.oracle_page(&fx.gen_c, source_c, "outgoing", Some(ORIGIN_A), Some(2))
    );
    assert_eq!(service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;

    let direct_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(direct_service.initialize_default(&fx.gen_a).unwrap());
    drop(direct_service.pin_generation(&fx.gen_b).unwrap());
    direct_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let direct_app = retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router_with_deadline(
        Arc::clone(&direct_service),
        Duration::from_secs(5),
    );
    let (direct_port, direct_server) = start_router(direct_app.clone()).await;
    let held_direct = direct_app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(&held_url)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(held_direct.status(), StatusCode::OK);
    assert!(matches!(
        direct_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(held_direct);
    wait_until(
        Duration::from_secs(10),
        || matches!(direct_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after dropping direct unpolled Response",
    )
    .await;
    drop(direct_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, direct_c, _) = http_json(direct_port, "GET", &c_url).await;
    assert_eq!(status, 200, "{direct_c}");
    assert_eq!(direct_c["snapshot_id"], fx.gen_c);
    assert_eq!(
        direct_c,
        fx.oracle_page(&fx.gen_c, source_c, "outgoing", Some(ORIGIN_A), Some(2))
    );
    assert_eq!(direct_service.history_stats().active_sessions, 0);
    stop_router(direct_server).await;

    let rst_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(rst_service.initialize_default(&fx.gen_a).unwrap());
    drop(rst_service.pin_generation(&fx.gen_b).unwrap());
    let rst_gate = BodyGate::new();
    let rst_app = retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router(Arc::clone(&rst_service))
        .layer(axum::middleware::from_fn_with_state(rst_gate.clone(), gate_relationships_body_first_frame));
    let (rst_port, rst_server) = start_router(rst_app).await;
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_zero_linger().unwrap();
    let mut rst_client = socket
        .connect(format!("127.0.0.1:{rst_port}").parse().unwrap())
        .await
        .unwrap();
    let rst_request = format!(
        "GET {held_url} HTTP/1.1\r\nHost: 127.0.0.1:{rst_port}\r\nAccept: application/json\r\nx-test-body-gate: 1\r\nConnection: close\r\n\r\n"
    );
    rst_client.write_all(rst_request.as_bytes()).await.unwrap();
    rst_client.flush().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), rst_gate.entered.notified())
        .await
        .expect("round2 gated relationships response must produce first body frame");
    rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after zero-linger client RST at relationships body gate",
    )
    .await;
    drop(rst_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, rst_c, _) = http_json(rst_port, "GET", &c_url).await;
    assert_eq!(status, 200, "{rst_c}");
    assert_eq!(rst_c["snapshot_id"], fx.gen_c);
    assert_eq!(rst_service.history_stats().active_sessions, 0);
    assert_eq!(rst_service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(rst_server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_relationships_old_layout_missing_origin_index_and_dangling_source_file() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let repo = root.join("repo");
    let index = root.join("index");
    let scip_dir = root.join("scip");
    fs::create_dir_all(&scip_dir).unwrap();
    init_repo(&repo);
    write(&repo, SOURCE_FILE, &source_content("A"));
    write(&repo, OTHER_FILE, &other_content("A"));
    let commit = commit_all(&repo, "relationships old layout");
    let (gen, manifest) = build_generation_with_scip(&repo, &index, &scip_dir, "A");
    assert_eq!(manifest["source_revision"]["commit"], commit.as_str());
    // Mutate only loadable metadata: one dangling source_file_id and drop the
    // two composite origin indexes (old layout).
    let db = index.join("generations").join(&gen).join("index.sqlite");
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys=OFF;
             UPDATE symbol_relationships SET source_file_id=999999
             WHERE origin='ctx +%2B' AND target_raw_symbol='cxx . demo/ Target#' AND is_reference=1;
             PRAGMA foreign_keys=ON;",
        )
        .unwrap();
        let changed: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM symbol_relationships WHERE origin=?1 AND source_file_id=999999",
                [ORIGIN_A],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(changed, 1);
        conn.execute_batch(
            "DROP INDEX idx_relationships_source_origin;
             DROP INDEX idx_relationships_target_origin;",
        )
        .unwrap();
    }
    {
        let conn = Connection::open(&db).unwrap();
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name IN ('idx_relationships_source_origin','idx_relationships_target_origin')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            count, 0,
            "composite origin indexes must be gone before service open"
        );
    }
    let current_before = fs::read(index.join("CURRENT")).unwrap();
    let index_before = fingerprint_tree(&index);
    let repo_before = tree_snapshot(&repo);
    let fx = RelationshipsFixture {
        _tmp: tmp,
        _scip_dir: scip_dir,
        repo: repo.clone(),
        index: index.clone(),
        gen_a: gen.clone(),
        gen_b: gen.clone(),
        gen_c: gen.clone(),
        current_before: current_before.clone(),
        index_baseline: index_before.clone(),
        repo_baseline: repo_before.clone(),
    };
    let source_id = fx.source_symbol_id(&gen, SOURCE_RAW);
    let target_id = fx.target_symbol_id(&gen, ORIGIN_A, "cxx . demo/ Target#");
    let service =
        RetainedService::new(&index, &repo, service_options(1, 4, Duration::from_secs(2))).unwrap();
    drop(service.initialize_default(&gen).unwrap());
    let (port, server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router(Arc::clone(&service)),
    )
    .await;
    let (default_port, default_server) = start_default_http(&index, &gen).await;
    // Unfiltered old-layout query still works and preserves dangling i64 id
    // with source_file=null.
    let unfiltered = parity_relationships(
        port,
        default_port,
        &fx,
        &gen,
        source_id,
        "outgoing",
        None,
        None,
    )
    .await;
    let dangling: Vec<&Value> = unfiltered["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|edge| edge["source_file_id"] == 999999)
        .collect();
    assert_eq!(dangling.len(), 1, "{unfiltered}");
    assert_eq!(dangling[0]["source_file_id"], json!(999999));
    assert!(dangling[0]["source_file"].is_null());
    assert_eq!(dangling[0]["source_file_id"].as_i64(), Some(999999));
    for edge in unfiltered["edges"].as_array().unwrap() {
        if edge["source_file_id"] != 999999 {
            assert_eq!(
                edge["source_file_id"].as_i64(),
                Some(
                    fx.sqlite(&gen)
                        .query_row("SELECT id FROM files WHERE path=?1", [SOURCE_FILE], |r| r
                            .get(0))
                        .unwrap()
                )
            );
            assert_eq!(edge["source_file"], SOURCE_FILE);
        }
    }
    // Presence of origin (including empty or unknown) requires the missing
    // composite index: typed 409 with recovery message, never empty success;
    // default HTTP returns the same typed error.
    for direction in ["outgoing", "incoming"] {
        let symbol = if direction == "outgoing" {
            source_id
        } else {
            target_id
        };
        for origin in [ORIGIN_A, "", "unknown"] {
            let url = relationships_url(
                Some(&gen),
                Some(symbol),
                Some(direction),
                Some(origin),
                None,
                "",
            );
            let error = assert_relationship_error(
                port,
                "GET",
                &url,
                409,
                "relationship_origin_index_missing",
            )
            .await;
            let default_error = assert_relationship_error(
                default_port,
                "GET",
                &url,
                409,
                "relationship_origin_index_missing",
            )
            .await;
            assert_eq!(error, default_error, "default/retained missing-index error");
            assert!(error.get("edges").is_none());
            let message = error["error"].as_str().unwrap();
            let expected_index = if direction == "outgoing" {
                "idx_relationships_source_origin"
            } else {
                "idx_relationships_target_origin"
            };
            assert!(message.contains(expected_index), "{message}");
            assert!(message.contains("fresh index"), "{message}");
            assert!(message.contains("re-import SCIP"), "{message}");
        }
        // Unfiltered direction still uses the old single-column index.
        let unfiltered_url =
            relationships_url(Some(&gen), Some(symbol), Some(direction), None, None, "");
        let (status, _h, body) = http_raw(port, "GET", &unfiltered_url).await;
        assert_eq!(
            status,
            200,
            "{direction}: {}",
            String::from_utf8_lossy(&body)
        );
    }
    // Error precedence on old layout: wrong pin before missing index; invalid
    // direction/limit/unknown symbol before origin index.
    let wrong_pin = relationships_url(
        Some("wrong"),
        Some(source_id),
        Some("outgoing"),
        Some(ORIGIN_A),
        None,
        "",
    );
    assert_relationship_error(port, "GET", &wrong_pin, 409, "snapshot_mismatch").await;
    let invalid_direction = relationships_url(
        Some(&gen),
        Some(source_id),
        Some("sideways"),
        Some(ORIGIN_A),
        None,
        "",
    );
    assert_relationship_error(port, "GET", &invalid_direction, 400, "bad_request").await;
    let invalid_limit = relationships_url(
        Some(&gen),
        Some(source_id),
        Some("outgoing"),
        Some(ORIGIN_A),
        Some(101),
        "",
    );
    assert_relationship_error(port, "GET", &invalid_limit, 400, "bad_request").await;
    let unknown_symbol = relationships_url(
        Some(&gen),
        Some(999_999_999),
        Some("outgoing"),
        Some(ORIGIN_A),
        None,
        "",
    );
    assert_relationship_error(port, "GET", &unknown_symbol, 404, "not_found").await;
    assert_eq!(fs::read(index.join("CURRENT")).unwrap(), current_before);
    assert_eq!(fingerprint_tree(&index), index_before);
    assert_eq!(tree_snapshot(&repo), repo_before);
    let conn = Connection::open(&db).unwrap();
    let remaining_origin_indexes: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name IN ('idx_relationships_source_origin','idx_relationships_target_origin')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        remaining_origin_indexes, 0,
        "no implicit rebuild/index creation"
    );
    assert_eq!(service.history_stats().active_sessions, 0);
    stop_router(server).await;
    stop_router(default_server).await;
}

fn service_options(
    workers: usize,
    max_queued: usize,
    queue_timeout: Duration,
) -> RetainedServiceOptions {
    RetainedServiceOptions {
        registry: RetainedPoolRegistryOptions {
            max_resident_generations: 2,
            workers_per_generation: 1,
        },
        workers,
        max_queued_requests: max_queued,
        queue_timeout,
        history: FileHistoryPagesOptions::default(),
    }
}

async fn start_router(app: axum::Router) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (port, handle)
}

async fn stop_router(handle: tokio::task::JoinHandle<()>) {
    handle.abort();
    let _ = handle.await;
}

async fn start_default_http(index: &Path, generation: &str) -> (u16, tokio::task::JoinHandle<()>) {
    let pool = SearcherPool::open_generation(index, generation, 2).unwrap();
    let app = xref_server::router_with_workers_and_limits(pool, None, 2, Vec::new(), None, None);
    start_router(app).await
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

fn parse_http_response(method: &str, raw: &[u8]) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let header_end = find_subsequence(raw, b"\r\n\r\n").expect("HTTP headers");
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

async fn http_raw(port: u16, method: &str, target: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
    tokio::time::timeout(Duration::from_secs(20), async move {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let request = format!(
            "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        let parsed = parse_http_response(method, &raw);
        if method == "HEAD" {
            assert!(parsed.2.is_empty(), "HEAD body must be empty: {raw:?}");
        }
        parsed
    })
    .await
    .expect("HTTP request timed out")
}

async fn http_json(
    port: u16,
    method: &str,
    target: &str,
) -> (u16, Vec<(String, String)>, Value, Vec<u8>) {
    let (status, headers, body) = http_raw(port, method, target).await;
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap_or_else(|error| {
            panic!(
                "invalid JSON ({error}) for {target}: {}",
                String::from_utf8_lossy(&body)
            )
        })
    };
    (status, headers, value, body)
}

fn assert_error_envelope(status: u16, body: &Value, expected_status: u16, expected_code: &str) {
    assert_eq!(status, expected_status, "{body}");
    let object = body
        .as_object()
        .unwrap_or_else(|| panic!("not object: {body}"));
    assert_eq!(object.len(), 3, "{body}");
    for key in ["error", "code", "retryable"] {
        assert!(object.contains_key(key), "{body}");
    }
    assert!(
        body["error"].as_str().is_some_and(|text| !text.is_empty()),
        "{body}"
    );
    assert_eq!(body["code"], expected_code, "{body}");
    assert_eq!(body["retryable"], expected_code == "busy", "{body}");
}

async fn parity_get(port: u16, default_port: u16, target: &str) -> (u16, Value, Vec<u8>) {
    let (status, headers, body) = http_raw(port, "GET", target).await;
    let (default_status, default_headers, default_body) =
        http_raw(default_port, "GET", target).await;
    assert_eq!(
        status,
        default_status,
        "{target}: status mismatch retained_body={} default_body={}",
        String::from_utf8_lossy(&body),
        String::from_utf8_lossy(&default_body)
    );
    assert_eq!(
        header_value(&headers, "content-type"),
        header_value(&default_headers, "content-type"),
        "{target}: content-type mismatch"
    );
    assert_eq!(
        header_value(&headers, "content-length"),
        header_value(&default_headers, "content-length"),
        "{target}: content-length mismatch"
    );
    assert_eq!(
        body,
        default_body,
        "{target}: retained/default bytes differ\nretained={}\ndefault={}",
        String::from_utf8_lossy(&body),
        String::from_utf8_lossy(&default_body)
    );
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    };
    (status, value, body)
}

async fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool, label: &str) {
    let deadline = Instant::now() + timeout;
    loop {
        if predicate() {
            return;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for {label}");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_admission_idle(service: &RetainedService) {
    wait_until(
        Duration::from_secs(10),
        || {
            let stats = service.admission_stats();
            stats.executing_now == 0
                && stats.in_flight_now == 0
                && stats.waiting_now == 0
                && stats.available_permits == service.max_concurrent_requests()
        },
        "retained admission idle",
    )
    .await;
}

async fn start_blocking_holder(
    service: Arc<RetainedService>,
) -> (tokio::task::JoinHandle<()>, std::sync::mpsc::Sender<()>) {
    let prepared = service
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder = tokio::spawn(async move {
        service
            .execute_prepared(prepared, move |_searcher| {
                let _ = entered_tx.send(());
                release_rx.recv().expect("holder release");
                Ok(json!({"holder": true}))
            })
            .await
            .unwrap();
    });
    entered_rx.await.expect("blocking holder must enter worker");
    (holder, release_tx)
}

#[derive(Clone)]
struct BodyGate {
    entered: Arc<Notify>,
    resume: Arc<Notify>,
}

impl BodyGate {
    fn new() -> Self {
        Self {
            entered: Arc::new(Notify::new()),
            resume: Arc::new(Notify::new()),
        }
    }
}

async fn gate_relationships_body_first_frame(
    AxumState(gate): AxumState<BodyGate>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let gate_this = request.method() == axum::http::Method::GET
        && request.uri().path() == RELATIONSHIPS_ROUTE
        && request.headers().contains_key("x-test-body-gate");
    let response = next.run(request).await;
    if !gate_this {
        return response;
    }
    let (parts, body) = response.into_parts();
    let gate = gate.clone();
    let stream = futures_util::stream::unfold(
        (body.into_data_stream(), true),
        move |(mut original, first)| {
            let gate = gate.clone();
            async move {
                let frame = original.next().await?;
                if first {
                    gate.entered.notify_one();
                    gate.resume.notified().await;
                }
                Some((frame, (original, false)))
            }
        },
    );
    Response::from_parts(parts, Body::from_stream(stream))
}

async fn oneshot_status(app: axum::Router, method: &str, uri: &str) -> StatusCode {
    app.oneshot(
        Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .unwrap()
    .status()
}
