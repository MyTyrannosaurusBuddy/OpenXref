//! #248: opt-in retained fixed-generation `POST /api/v1/context` HTTP adapter
//! tests over real Git A/B/C + two SCIP origins, independent refs/SCIP SQLite
//! oracles, default HTTP byte parity, shared request parser/deadline/ownership
//! gates, dense work/output caps, queue/RST/body gates and read-only checks.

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
use xref_index::store::{Resolution, Store, STATUS_RESOLVED};
use xref_index::{PoolRegistryError, RetainedPoolRegistryOptions};
use xref_server::{
    FileHistoryPagesOptions, RequestGenerationSelector, RetainedService, RetainedServiceError,
    RetainedServiceOptions,
};
// aliases and old constructor matrix are inserted below
use xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_router as ctx_router;
use xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_router_with_context_deadline as ctx_router_expired;
use xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_router_with_deadline as ctx_router_deadline;
fn old_constructor_apps_49(service: &Arc<RetainedService>) -> Vec<(&'static str, axum::Router)> {
    vec![
        ("old_00", xref_server::retained_file_xref_history_refs_blame_router(Arc::clone(service))),
        ("old_01", xref_server::retained_file_xref_history_refs_blame_search_router(Arc::clone(service))),
        ("old_02", xref_server::retained_file_xref_history_refs_blame_search_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_03", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(service))),
        ("old_04", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_05", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router(Arc::clone(service))),
        ("old_06", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_07", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router(Arc::clone(service))),
        ("old_08", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_09", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router(Arc::clone(service))),
        ("old_10", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_11", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router(Arc::clone(service))),
        ("old_12", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_13", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_router(Arc::clone(service))),
        ("old_14", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_15", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_router(Arc::clone(service))),
        ("old_16", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_17", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_router(Arc::clone(service), "gen-old", "gen-new").unwrap()),
        ("old_18", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_router_with_deadline(Arc::clone(service), "gen-old", "gen-new", Duration::from_secs(5)).unwrap()),
        ("old_19", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_router(Arc::clone(service), "gen-old", "gen-new").unwrap()),
        ("old_20", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_router_with_deadline(Arc::clone(service), "gen-old", "gen-new", Duration::from_secs(5)).unwrap()),
        ("old_21", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_router(Arc::clone(service))),
        ("old_22", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_23", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_router(Arc::clone(service))),
        ("old_24", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_25", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_router(Arc::clone(service))),
        ("old_26", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_27", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router(Arc::clone(service))),
        ("old_28", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_29", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router(Arc::clone(service))),
        ("old_30", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_31", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router(Arc::clone(service))),
        ("old_32", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_33", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router(Arc::clone(service))),
        ("old_34", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_35", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router(Arc::clone(service))),
        ("old_36", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_37", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(Arc::clone(service))),
        ("old_38", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_39", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_router(Arc::clone(service))),
        ("old_40", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_41", xref_server::retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(service))),
        ("old_42", xref_server::retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(Arc::clone(service), Duration::from_secs(5))),
        ("old_43", xref_server::retained_file_xref_history_refs_router(Arc::clone(service))),
        ("old_44", xref_server::retained_file_xref_history_router(Arc::clone(service))),
        ("old_45", xref_server::retained_file_xref_router(Arc::clone(service))),
        ("old_46", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_router(Arc::clone(service), "gen-old", "gen-new").unwrap()),
        ("old_47", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_router_with_deadline(Arc::clone(service), "gen-old", "gen-new", Duration::from_secs(5)).unwrap()),
        ("old_48", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_router_with_deadline_and_budget(Arc::clone(service), "gen-old", "gen-new", Duration::from_secs(5), xref_index::search::AstPlannerBudget::default()).unwrap()),
    ]
}

const CONTEXT_ROUTE: &str = "/api/v1/context";
const SOURCE_FILE: &str = "src/main.c";
const OTHER_FILE: &str = "src/other.c";
const UNICODE_FILE: &str = "src/unicode.c";
const SPECIAL_FILE: &str = "src/中文 空格+%2B.c";
const NFC_FILE: &str = "src/nfc/caf\u{00e9}.c";
const NFD_FILE: &str = "src/nfd/cafe\u{0301}.c";
const WORK_FILE: &str = "src/work.txt";
const HUGE_FILE: &str = "src/huge.txt";
const ORIGIN_A: &str = "scip-a";
const ORIGIN_B: &str = "scip-b";
const SOURCE_RAW: &str = "cxx . demo/ Source#";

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
        &["config", "user.email", "retained-context@example.test"],
    );
    git(root, &["config", "user.name", "Retained Context Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    git(root, &["config", "core.precomposeunicode", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn write(root: &Path, rel: &str, content: &[u8]) {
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

fn tree_snapshot_excluding(root: &Path, excluded: &[&str]) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, excluded: &[&str], out: &mut BTreeMap<String, Vec<u8>>) {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .unwrap_or_else(|error| panic!("read_dir {}: {error}", dir.display()))
            .map(|entry| entry.unwrap())
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name();
            let name_text = name.to_string_lossy();
            if excluded
                .iter()
                .any(|ex| name_text == *ex || name_text.ends_with(ex))
            {
                continue;
            }
            let path = entry.path();
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let ty = entry.file_type().unwrap();
            if ty.is_dir() {
                walk(root, &path, excluded, out);
            } else {
                out.insert(rel, fs::read(path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, excluded, &mut out);
    out
}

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

fn special_content(variant: &str) -> String {
    format!(
        "// special {variant}\nint special_{}(void) {{ return 0; }}\n",
        variant.to_lowercase()
    )
}

fn scip_bytes(repo: &Path, variant: &str, origin: &str) -> Vec<u8> {
    use protobuf::EnumOrUnknown;
    use protobuf::Message;
    use scip::types::{
        Document, Index, Metadata, Occurrence, PositionEncoding, Relationship, SymbolInformation,
    };
    let rel = |target: &str, is_reference: bool, is_implementation: bool| Relationship {
        symbol: target.to_string(),
        is_reference,
        is_implementation,
        ..Default::default()
    };
    let target_origin = if origin == ORIGIN_A {
        "cxx . demo/ TargetA#"
    } else {
        "cxx . demo/ TargetB#"
    };
    let source = Document {
        relative_path: SOURCE_FILE.into(),
        position_encoding: EnumOrUnknown::new(PositionEncoding::UTF8CodeUnitOffsetFromLineStart),
        occurrences: vec![Occurrence {
            range: vec![0, 0, 0, 4],
            symbol: SOURCE_RAW.to_string(),
            symbol_roles: 1,
            ..Default::default()
        }],
        symbols: vec![SymbolInformation {
            symbol: SOURCE_RAW.into(),
            relationships: vec![
                rel(target_origin, origin == ORIGIN_A, origin == ORIGIN_B),
                rel(&format!("cxx . demo/ {variant}{origin}#"), true, false),
            ],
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
        documents: vec![source],
        ..Default::default()
    };
    index.write_to_bytes().unwrap()
}

fn add_file_occ(
    store: &mut Store,
    file_id: i64,
    start: u32,
    end: u32,
    origin: &str,
    symbol_id: i64,
) -> i64 {
    let rid = store
        .insert_ref(
            file_id,
            start,
            end,
            1,
            start + 1,
            1,
            end + 1,
            "exact_target",
            "function",
            None,
            STATUS_RESOLVED,
        )
        .unwrap();
    store
        .conn()
        .execute(
            "UPDATE refs SET origin=?1 WHERE id=?2",
            params![origin, rid],
        )
        .unwrap();
    store
        .apply_resolutions(&[Resolution {
            ref_id: rid,
            symbol_id,
            rank: 0,
            status: STATUS_RESOLVED,
            candidate_count: Some(1),
            truncated: false,
        }])
        .unwrap();
    rid
}

fn build_generation_with_scip_and_refs(
    repo: &Path,
    index: &Path,
    scip_dir: &Path,
    variant: &str,
) -> (String, i64, i64) {
    let report = build_index(&IndexOptions::new(repo, index)).unwrap();
    assert!(!report.noop, "fixture expects a published base generation");
    for (label, origin) in [("a", ORIGIN_A), ("b", ORIGIN_B)] {
        let scip_path = scip_dir.join(format!("context-{variant}-{label}.scip"));
        fs::write(&scip_path, scip_bytes(repo, variant, origin)).unwrap();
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
    let db = index
        .join("generations")
        .join(&generation)
        .join("index.sqlite");
    let mut store = Store::open_rw(&db).unwrap();
    let target = store
        .upsert_symbol(
            "l1",
            "ctx::target",
            None,
            "c",
            "ctx_target",
            "function",
            None,
            None,
            None,
            None,
            false,
            "l1",
        )
        .unwrap();
    let file_id = |store: &Store, path: &str| -> i64 {
        store
            .conn()
            .query_row("SELECT id FROM files WHERE path=?1", params![path], |r| {
                r.get(0)
            })
            .unwrap_or_else(|error| panic!("missing fixture file path {path:?}: {error}"))
    };
    let main_id = file_id(&store, SOURCE_FILE);
    let special_id = file_id(&store, SPECIAL_FILE);
    // Multiple legacy/exact references on the same path plus origin diversity.
    for (path_id, start, origin) in [
        (main_id, 1u32, "l1"),
        (main_id, 4, "ctx-a"),
        (main_id, 7, "l1"),
        (special_id, 1, "ctx-a"),
        (special_id, 3, "ctx-b"),
    ] {
        add_file_occ(&mut store, path_id, start, start + 1, origin, target);
    }
    store.rebuild_ref_occurrence_keys().unwrap();
    drop(store);
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let source_id: i64 = conn
        .query_row(
            "SELECT DISTINCT source_symbol_id FROM symbol_relationships
             WHERE source_raw_symbol=?1",
            [SOURCE_RAW],
            |row| row.get(0),
        )
        .unwrap();
    (generation, target, source_id)
}

struct ContextFixture {
    _tmp: TempDir,
    _scip_dir: PathBuf,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    gen_c: String,
    target_a: i64,
    target_b: i64,
    target_c: i64,
    source_a: i64,
    source_b: i64,
    source_c: i64,
    current_before: Vec<u8>,
    index_baseline: BTreeMap<String, String>,
    repo_baseline: BTreeMap<String, Vec<u8>>,
}

impl ContextFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let repo = root.join("repo");
        let index = root.join("index");
        let scip_dir = root.join("scip");
        fs::create_dir_all(&scip_dir).unwrap();
        init_repo(&repo);
        write(&repo, SOURCE_FILE, source_content("A").as_bytes());
        write(&repo, OTHER_FILE, other_content("A").as_bytes());
        write(
            &repo,
            UNICODE_FILE,
            "/* 😀 */ int alpha(void) { return 1; }\nint beta(void) { return alpha(); }\n"
                .as_bytes(),
        );
        write(&repo, SPECIAL_FILE, special_content("A").as_bytes());
        write(&repo, NFC_FILE, b"int nfc(void) { return 0; }\n");
        write(&repo, NFD_FILE, b"int nfd(void) { return 0; }\n");
        let work_line = "x".repeat(1000);
        let work_file = format!("{}\n", vec![work_line.as_str(); 2200].join("\n"));
        let huge_line = "y".repeat(100);
        let huge_file = format!("{}\n", vec![huge_line.as_str(); 5000].join("\n"));
        write(&repo, WORK_FILE, work_file.as_bytes());
        write(&repo, HUGE_FILE, huge_file.as_bytes());
        let _commit_a = commit_all(&repo, "context A");
        let (gen_a, target_a, source_a) =
            build_generation_with_scip_and_refs(&repo, &index, &scip_dir, "A");
        std::thread::sleep(Duration::from_millis(15));

        write(&repo, SOURCE_FILE, source_content("B").as_bytes());
        write(&repo, OTHER_FILE, other_content("B").as_bytes());
        write(&repo, SPECIAL_FILE, special_content("B").as_bytes());
        let _commit_b = commit_all(&repo, "context B");
        let (gen_b, target_b, source_b) =
            build_generation_with_scip_and_refs(&repo, &index, &scip_dir, "B");
        std::thread::sleep(Duration::from_millis(15));

        write(&repo, SOURCE_FILE, source_content("C").as_bytes());
        write(&repo, OTHER_FILE, other_content("C").as_bytes());
        write(&repo, SPECIAL_FILE, special_content("C").as_bytes());
        let _commit_c = commit_all(&repo, "context C");
        let (gen_c, target_c, source_c) =
            build_generation_with_scip_and_refs(&repo, &index, &scip_dir, "C");
        assert_ne!(gen_a, gen_b);
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_a, gen_c);
        assert_eq!(
            fs::read_to_string(index.join("CURRENT")).unwrap().trim(),
            gen_c.as_str()
        );

        // Live HEAD D and dirty/untracked worktree after all pinned builds.
        write(
            &repo,
            SOURCE_FILE,
            b"int live_dirty_only(void) { return 99; }\n",
        );
        write(
            &repo,
            "src/untracked.c",
            b"int untracked(void) { return 0; }\n",
        );
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        let index_baseline = fingerprint_tree(&index);
        let repo_baseline = tree_snapshot_excluding(&repo, &[".git"]);
        Self {
            _tmp: tmp,
            _scip_dir: scip_dir,
            repo,
            index,
            gen_a,
            gen_b,
            gen_c,
            target_a,
            target_b,
            target_c,
            source_a,
            source_b,
            source_c,
            current_before,
            index_baseline,
            repo_baseline,
        }
    }

    fn assert_readonly_unchanged(&self) {
        assert_eq!(
            fs::read(self.index.join("CURRENT")).unwrap(),
            self.current_before
        );
        assert_eq!(fingerprint_tree(&self.index), self.index_baseline);
        assert_eq!(
            tree_snapshot_excluding(&self.repo, &[".git"]),
            self.repo_baseline
        );
    }
}

fn service_options(
    max_resident: usize,
    workers: usize,
    max_queued: usize,
    queue_timeout: Duration,
) -> RetainedServiceOptions {
    RetainedServiceOptions {
        registry: RetainedPoolRegistryOptions {
            max_resident_generations: max_resident,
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

async fn start_default_context_http(
    index: &Path,
    generation: &str,
) -> (u16, tokio::task::JoinHandle<()>) {
    let pool = SearcherPool::open_generation(index, generation, 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    start_router(app).await
}

fn start_context_router(service: &Arc<RetainedService>, old: &str, new: &str) -> axum::Router {
    ctx_router(Arc::clone(service), old, new).unwrap()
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
        let line_end = find_subsequence(data, b"\r\n").expect("chunk size line must be complete");
        let line = std::str::from_utf8(&data[..line_end]).expect("chunk size line must be UTF-8");
        let size = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)
            .unwrap_or_else(|_| panic!("invalid chunk size line: {line:?}"));
        data = &data[line_end + 2..];
        if size == 0 {
            assert!(
                data.len() >= 2 && &data[..2] == b"\r\n",
                "truncated zero chunk terminator: {data:?}"
            );
            return out;
        }
        let total = size.checked_add(2).expect("chunk size overflow");
        assert!(
            data.len() >= total,
            "truncated chunk body: expected {size} bytes plus CRLF"
        );
        assert_eq!(&data[size..total], b"\r\n", "chunk missing CRLF");
        out.extend_from_slice(&data[..size]);
        data = &data[total..];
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
            assert!(
                body.len() >= length,
                "truncated HTTP body: content-length={length}, received={}",
                body.len()
            );
            body.truncate(length);
        } else {
            panic!(
                "HTTP response missing both Content-Length and Transfer-Encoding: {headers_text:?}"
            );
        }
    } else {
        assert!(
            body.is_empty(),
            "HEAD response must have empty body: {body:?}"
        );
    }
    (status, headers, body)
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn raw_request_header_bytes(
    port: u16,
    method: &str,
    target: &str,
    content_type: Option<&str>,
    content_length: Option<usize>,
) -> String {
    let mut headers = format!(
        "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n"
    );
    if let Some(content_type) = content_type {
        headers.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    if let Some(content_length) = content_length {
        headers.push_str(&format!("Content-Length: {content_length}\r\n"));
    }
    headers.push_str("\r\n");
    headers
}

async fn read_http_raw_response(
    stream: &mut tokio::net::TcpStream,
    method: &str,
    label: &str,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match tokio::io::AsyncReadExt::read(stream, &mut buf).await {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(error) => panic!(
                "HTTP raw read failed ({label}): error={error:?} kind={:?} raw_os_error={:?} bytes_received={} raw_prefix={:?}",
                error.kind(),
                error.raw_os_error(),
                raw.len(),
                String::from_utf8_lossy(&raw[..raw.len().min(512)])
            ),
        }
    }
    let parsed = parse_http_response(method, &raw);
    if method == "HEAD" {
        assert!(parsed.2.is_empty(), "HEAD body must be empty: {raw:?}");
    }
    parsed
}

async fn http_raw_request(
    port: u16,
    method: &str,
    target: &str,
    content_type: Option<&str>,
    body: &[u8],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let content_length = (method == "POST" || method == "PUT").then_some(body.len());
    let headers = raw_request_header_bytes(port, method, target, content_type, content_length);
    let label = format!(
        "method={method} target={target} content_type={content_type:?} body_len={} sent_body=true",
        body.len()
    );
    let timeout_label = label.clone();
    let body = body.to_vec();
    tokio::time::timeout(Duration::from_secs(20), async move {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap_or_else(|error| panic!("HTTP connect failed ({label}): {error:?}"));
        stream
            .write_all(headers.as_bytes())
            .await
            .unwrap_or_else(|error| panic!("HTTP header write failed ({label}): {error:?}"));
        if !body.is_empty() {
            stream
                .write_all(&body)
                .await
                .unwrap_or_else(|error| panic!("HTTP body write failed ({label}): {error:?}"));
        }
        stream
            .flush()
            .await
            .unwrap_or_else(|error| panic!("HTTP flush failed ({label}): {error:?}"));
        read_http_raw_response(&mut stream, method, &label).await
    })
    .await
    .unwrap_or_else(|_| panic!("HTTP request timed out ({timeout_label})"))
}

async fn http_raw_headers_only_request(
    port: u16,
    method: &str,
    target: &str,
    content_type: Option<&str>,
    declared_content_length: usize,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let headers = raw_request_header_bytes(
        port,
        method,
        target,
        content_type,
        Some(declared_content_length),
    );
    let label = format!(
        "method={method} target={target} content_type={content_type:?} declared_body_len={declared_content_length} sent_body=false"
    );
    let timeout_label = label.clone();
    tokio::time::timeout(Duration::from_secs(20), async move {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap_or_else(|error| panic!("HTTP connect failed ({label}): {error:?}"));
        stream
            .write_all(headers.as_bytes())
            .await
            .unwrap_or_else(|error| panic!("HTTP header write failed ({label}): {error:?}"));
        stream
            .flush()
            .await
            .unwrap_or_else(|error| panic!("HTTP flush failed ({label}): {error:?}"));
        read_http_raw_response(&mut stream, method, &label).await
    })
    .await
    .unwrap_or_else(|_| panic!("HTTP request timed out ({timeout_label})"))
}

async fn post_context_raw(
    port: u16,
    content_type: Option<&str>,
    body: &[u8],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    http_raw_request(port, "POST", CONTEXT_ROUTE, content_type, body).await
}

async fn post_context_headers_only(
    port: u16,
    content_type: Option<&str>,
    declared_body_len: usize,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    http_raw_headers_only_request(port, "POST", CONTEXT_ROUTE, content_type, declared_body_len)
        .await
}

async fn post_context(port: u16, body: &Value) -> (u16, Vec<(String, String)>, Vec<u8>, Value) {
    let bytes = serde_json::to_vec(body).unwrap();
    let (status, headers, raw) = post_context_raw(port, Some("application/json"), &bytes).await;
    let value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    (status, headers, raw, value)
}

async fn parity_context(
    retained_port: u16,
    default_port: u16,
    body: &Value,
) -> (u16, Value, Vec<u8>) {
    let bytes = serde_json::to_vec(body).unwrap();
    let (status, headers, raw) =
        post_context_raw(retained_port, Some("application/json"), &bytes).await;
    let (default_status, default_headers, default_raw) =
        post_context_raw(default_port, Some("application/json"), &bytes).await;
    assert_eq!(status, default_status, "status mismatch");
    assert_eq!(
        header_value(&headers, "content-type"),
        header_value(&default_headers, "content-type")
    );
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(raw, default_raw, "retained/default context bytes differ");
    let value: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(
        value["response_bytes"].as_u64().unwrap() as usize,
        raw.len(),
        "response_bytes must equal serialized body length"
    );
    (status, value, raw)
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

async fn oneshot_status_with_body(
    app: axum::Router,
    method: &str,
    uri: &str,
    body: &Value,
) -> StatusCode {
    let bytes = serde_json::to_vec(body).unwrap();
    app.oneshot(
        Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(bytes))
            .unwrap(),
    )
    .await
    .unwrap()
    .status()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_context_real_git_ab_parity_routes_pins_and_validation() {
    let fx = ContextFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 2, 8, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    assert!(matches!(
        service
            .prepare_request(RequestGenerationSelector::Pinned(fx.gen_c.clone()))
            .unwrap_err(),
        RetainedServiceError::PinNotResident { .. }
    ));
    // Invalid fixed-pair syntax is rejected by the new constructor before state.
    match ctx_router(Arc::clone(&service), "bad/pin", &fx.gen_b).unwrap_err() {
        RetainedServiceError::Registry(PoolRegistryError::InvalidGeneration { reason, .. }) => {
            assert!(reason.contains("old_snapshot_id"), "{reason}");
        }
        other => panic!("unexpected constructor error: {other:?}"),
    }
    let app = start_context_router(&service, &fx.gen_a, &fx.gen_b);
    let probe_body = json!({
        "snapshot_id": fx.gen_a,
        "items": [{"kind": "file", "path": SOURCE_FILE}]
    });
    // All 27 previous GET routes plus POST context are mounted.
    for path in [
        "/api/v1/file",
        "/api/v1/xref",
        "/api/v1/file/diff",
        "/api/v1/file/history",
        "/api/v1/directory/history",
        "/api/v1/file/history/pages",
        "/api/v1/directory/history/pages",
        "/api/v1/search/ast",
        "/api/v1/refs",
        "/api/v1/file/blame",
        "/api/v1/search",
        "/api/v1/symbols",
        "/api/v1/files",
        "/api/v1/tree",
        "/api/v1/include",
        "/api/v1/file/symbols",
        "/api/v1/xref/spans",
        "/api/v1/relationships",
        "/api/v1/tree/descendants",
        "/api/v1/file/find",
        "/api/v1/files/prefix",
        "/api/v1/files/basename",
        "/api/v1/files/basename-prefix",
        "/api/v1/symbols/name-prefix",
        "/api/v1/symbols/location",
        "/api/v1/symbols/name-substring",
        "/api/v1/symbols/name-qualified",
    ] {
        let status = oneshot_status_with_body(app.clone(), "GET", path, &json!({})).await;
        assert_ne!(
            status,
            StatusCode::NOT_FOUND,
            "new route set missing {path}"
        );
    }
    assert_eq!(
        oneshot_status_with_body(app.clone(), "POST", CONTEXT_ROUTE, &probe_body).await,
        StatusCode::OK
    );
    // Non-POST/HEAD incl GET are 405 on the new route.
    for method in ["GET", "HEAD"] {
        assert_eq!(
            oneshot_status_with_body(app.clone(), method, CONTEXT_ROUTE, &probe_body).await,
            StatusCode::METHOD_NOT_ALLOWED,
            "{method}"
        );
    }
    // All 49 old constructors keep /api/v1/context absent (404).
    for (label, old_app) in old_constructor_apps_49(&service) {
        assert_eq!(
            oneshot_status_with_body(old_app, "POST", CONTEXT_ROUTE, &probe_body).await,
            StatusCode::NOT_FOUND,
            "old constructor {label} must keep context absent"
        );
    }

    let (port, server) = start_router(app).await;
    let (default_a_port, default_a) = start_default_context_http(&fx.index, &fx.gen_a).await;
    let (default_b_port, default_b) = start_default_context_http(&fx.index, &fx.gen_b).await;
    let (default_c_port, default_c) = start_default_context_http(&fx.index, &fx.gen_c).await;

    // Fixed A batch with file/xref/legacy refs/exact_path refs/relationships
    // and failing siblings; compare full bytes with default HTTP A and each
    // successful item data with the existing single-route HTTP endpoint.
    let batch_a = json!({
        "snapshot_id": fx.gen_a,
        "items": [
            {"kind": "file", "path": SOURCE_FILE, "start_line": 0, "end_line": 1},
            {"kind": "file", "path": UNICODE_FILE},
            {"kind": "file", "path": SPECIAL_FILE},
            {"kind": "file", "path": NFC_FILE},
            {"kind": "file", "path": NFD_FILE},
            {"kind": "xref", "path": UNICODE_FILE, "line": 0, "character": 13, "origin": "l1"},
            {"kind": "refs", "symbol_id": fx.target_a, "limit": 1},
            {"kind": "refs", "symbol_id": fx.target_a, "limit": 1, "exact_path": SPECIAL_FILE},
            {"kind": "relationships", "symbol_id": fx.source_a, "direction": "outgoing", "origin": ORIGIN_A, "limit": 2},
            {"kind": "file", "path": "src/missing.c"},
            {"kind": "relationships", "symbol_id": fx.source_a, "direction": "sideways"},
            {"kind": "refs", "symbol_id": fx.target_a, "limit": 1, "exact_path": ""}
        ]
    });
    let (status, payload_a, _raw_a) = parity_context(port, default_a_port, &batch_a).await;
    assert_eq!(status, 200, "{payload_a}");
    assert_eq!(payload_a["snapshot_id"], fx.gen_a);
    assert_eq!(payload_a["schema_version"], 1);
    assert_eq!(payload_a["complete"], true, "{payload_a}");
    let items = payload_a["items"].as_array().unwrap();
    assert_eq!(items.len(), 12);
    assert_eq!(items[5]["data"]["status"], "resolved", "{}", items[5]);
    assert_eq!(items[6]["data"]["snapshot_id"], fx.gen_a);
    assert_eq!(items[7]["data"]["snapshot_id"], fx.gen_a);
    assert_eq!(items[8]["data"]["snapshot_id"], fx.gen_a);
    assert_eq!(items[9]["ok"], false);
    assert_eq!(items[9]["error"]["code"], "not_found");
    assert_eq!(items[10]["ok"], false);
    assert_eq!(items[10]["error"]["code"], "bad_request");
    assert_eq!(items[11]["ok"], false);
    assert_eq!(items[11]["error"]["code"], "bad_request");

    let direct_get = |path: &str| format!("{path}&snapshot_id={}", query_encode(&fx.gen_a));
    let (s, _h, file_direct) = http_raw_request(
        default_a_port,
        "GET",
        &direct_get(&format!(
            "/api/v1/file?path={}&start_line=0&end_line=1",
            query_encode(SOURCE_FILE)
        )),
        None,
        &[],
    )
    .await;
    assert_eq!(s, 200);
    assert_eq!(
        items[0]["data"],
        serde_json::from_slice::<Value>(&file_direct).unwrap()
    );
    let (s, _h, xref_direct) = http_raw_request(
        default_a_port,
        "GET",
        &direct_get(&format!(
            "/api/v1/xref?path={}&line=0&character=13&origin=l1",
            query_encode(UNICODE_FILE)
        )),
        None,
        &[],
    )
    .await;
    assert_eq!(s, 200);
    assert_eq!(
        items[5]["data"],
        serde_json::from_slice::<Value>(&xref_direct).unwrap()
    );
    let (s, _h, refs_direct) = http_raw_request(
        default_a_port,
        "GET",
        &direct_get(&format!("/api/v1/refs?symbol_id={}&limit=1", fx.target_a)),
        None,
        &[],
    )
    .await;
    assert_eq!(s, 200);
    assert_eq!(
        items[6]["data"],
        serde_json::from_slice::<Value>(&refs_direct).unwrap()
    );
    assert!(
        items[6]["data"]["next_cursor"].is_string(),
        "refs cursor expected: {}",
        items[6]
    );
    let (s, _h, exact_direct) = http_raw_request(
        default_a_port,
        "GET",
        &direct_get(&format!(
            "/api/v1/refs?symbol_id={}&limit=1&exact_path={}",
            fx.target_a,
            query_encode(SPECIAL_FILE)
        )),
        None,
        &[],
    )
    .await;
    assert_eq!(s, 200);
    assert_eq!(
        items[7]["data"],
        serde_json::from_slice::<Value>(&exact_direct).unwrap()
    );
    let exact_cursor = items[7]["data"]["next_cursor"]
        .as_str()
        .expect("exact fixture must have a second page cursor");
    let continuation_body = json!({
        "snapshot_id": fx.gen_a,
        "items": [
            {"kind": "refs", "symbol_id": fx.target_a, "limit": 1, "exact_path": SPECIAL_FILE, "cursor": exact_cursor},
            {"kind": "refs", "symbol_id": fx.target_a, "limit": 1, "exact_path": SPECIAL_FILE, "cursor": null},
            {"kind": "file", "path": SOURCE_FILE, "start_line": 0, "end_line": 1}
        ]
    });
    let (status, continuation, continuation_raw) =
        parity_context(port, default_a_port, &continuation_body).await;
    assert_eq!(status, 200, "{continuation}");
    assert_eq!(continuation["complete"], true, "{continuation}");
    assert_eq!(
        continuation["response_bytes"].as_u64().unwrap() as usize,
        continuation_raw.len()
    );
    let cont_out = continuation["items"].as_array().unwrap();
    assert_eq!(cont_out[0]["ok"], true, "{}", cont_out[0]);
    assert_eq!(cont_out[0]["data"]["terminal"], true);
    assert!(cont_out[0]["data"]["next_cursor"].is_null());
    assert_eq!(cont_out[1]["ok"], false, "{}", cont_out[1]);
    assert_eq!(cont_out[1]["error"]["code"], "bad_request");
    assert_eq!(cont_out[2]["ok"], true, "{}", cont_out[2]);
    let direct_continuation_uri = format!(
        "/api/v1/refs?snapshot_id={}&symbol_id={}&limit=1&exact_path={}&cursor={}",
        query_encode(&fx.gen_a),
        fx.target_a,
        query_encode(SPECIAL_FILE),
        query_encode(exact_cursor)
    );
    let (s, _h, direct_continuation_raw) =
        http_raw_request(default_a_port, "GET", &direct_continuation_uri, None, &[]).await;
    assert_eq!(s, 200);
    let direct_continuation: Value = serde_json::from_slice(&direct_continuation_raw).unwrap();
    assert_eq!(cont_out[0]["data"], direct_continuation);
    let (s, _h, rel_direct) = http_raw_request(
        default_a_port,
        "GET",
        &direct_get(&format!(
            "/api/v1/relationships?symbol_id={}&direction=outgoing&origin={}&limit=2",
            fx.source_a,
            query_encode(ORIGIN_A)
        )),
        None,
        &[],
    )
    .await;
    assert_eq!(s, 200);
    assert_eq!(
        items[8]["data"],
        serde_json::from_slice::<Value>(&rel_direct).unwrap()
    );
    assert!(
        items[8]["data"]["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|edge| edge["origin"] == ORIGIN_A),
        "{}",
        items[8]
    );
    // Unicode UTF-16 point xref position is resolved and field-equal direct.
    assert_eq!(
        items[5]["data"]["targets"][0]["definition"]["start_character"],
        13
    );

    // B parity while CURRENT points at C and live worktree is dirty.
    let batch_b = json!({
        "snapshot_id": fx.gen_b,
        "items": [
            {"kind": "file", "path": SOURCE_FILE},
            {"kind": "refs", "symbol_id": fx.target_b, "limit": 1, "exact_path": SPECIAL_FILE},
            {"kind": "relationships", "symbol_id": fx.source_b, "direction": "outgoing", "origin": ORIGIN_B}
        ]
    });
    let (status, payload_b, raw_b) = parity_context(port, default_b_port, &batch_b).await;
    assert!(!raw_b.is_empty());
    assert_eq!(status, 200, "{payload_b}");
    assert_eq!(payload_b["snapshot_id"], fx.gen_b);
    assert_eq!(payload_b["complete"], true);
    assert_ne!(payload_a["items"][0]["data"], payload_b["items"][0]["data"]);
    let (status, _h, _raw, payload_c) = post_context(
        default_c_port,
        &json!({"snapshot_id": fx.gen_c, "items": [
            {"kind": "file", "path": SOURCE_FILE},
            {"kind": "refs", "symbol_id": fx.target_c, "limit": 1},
            {"kind": "relationships", "symbol_id": fx.source_c, "direction": "outgoing"}
        ]}),
    )
    .await;
    assert_eq!(status, 200, "{payload_c}");
    assert_eq!(payload_c["snapshot_id"], fx.gen_c);
    assert_eq!(payload_c["items"].as_array().unwrap().len(), 3);
    assert_eq!(payload_c["items"][1]["data"]["snapshot_id"], fx.gen_c);
    assert_eq!(payload_c["items"][2]["data"]["snapshot_id"], fx.gen_c);

    // Read-only behavior and fixed pin; CURRENT is replaced by a tombstone only
    // while servers remain alive, then restored byte-exactly for fingerprint.
    fs::write(fx.index.join("CURRENT"), b"gen-current-tombstone\n").unwrap();
    let before_pin_stats = service.admission_stats();
    let (status, _, _, err) = post_context(
        port,
        &json!({"snapshot_id": " genA ", "items": [{"kind": "file", "path": SOURCE_FILE}]}),
    )
    .await;
    assert_error_envelope(status, &err, 409, "snapshot_mismatch");
    let (status, _, _, err) = post_context(
        port,
        &json!({"snapshot_id": fx.gen_c, "items": [{"kind": "file", "path": SOURCE_FILE}]}),
    )
    .await;
    assert_error_envelope(status, &err, 409, "snapshot_mismatch");
    let (status, _, _, err) = post_context(
        port,
        &json!({"snapshot_id": "unknown-pin", "items": [{"kind": "file", "path": SOURCE_FILE}]}),
    )
    .await;
    assert_error_envelope(status, &err, 409, "snapshot_mismatch");
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_pin_stats.executions_started_total
    );
    let (status, _, _, still_a) = post_context(
        port,
        &json!({"snapshot_id": fx.gen_a, "items": [{"kind": "file", "path": SOURCE_FILE}]}),
    )
    .await;
    assert_eq!(status, 200, "{still_a}");
    assert_eq!(still_a["snapshot_id"], fx.gen_a);
    fs::write(fx.index.join("CURRENT"), &fx.current_before).unwrap();

    // Request-level validation/error priority: all errors happen before any
    // item read/admission and match default HTTP bytes for shared parser cases.
    let before_invalid = service.admission_stats();
    for (label, body, expected_status, expected_code) in [
        (
            "missing pin",
            json!({"items": [{"kind": "file", "path": SOURCE_FILE}]}),
            400,
            "bad_request",
        ),
        (
            "empty pin",
            json!({"snapshot_id": "", "items": [{"kind": "file", "path": SOURCE_FILE}]}),
            400,
            "bad_request",
        ),
        (
            "whitespace pin",
            json!({"snapshot_id": "  ", "items": [{"kind": "file", "path": SOURCE_FILE}]}),
            400,
            "bad_request",
        ),
        (
            "empty items",
            json!({"snapshot_id": fx.gen_a, "items": []}),
            400,
            "bad_request",
        ),
        (
            "17 items",
            json!({"snapshot_id": fx.gen_a, "items": vec![json!({"kind":"file","path":SOURCE_FILE});17]}),
            400,
            "bad_request",
        ),
        (
            "unknown item kind",
            json!({"snapshot_id": fx.gen_a, "items": [{"kind":"graph","q":"x"}]}),
            400,
            "bad_request",
        ),
        (
            "unknown top field",
            json!({"snapshot_id": fx.gen_a, "items": [{"kind":"file","path":SOURCE_FILE}], "extra": true}),
            400,
            "bad_request",
        ),
        (
            "unknown item field",
            json!({"snapshot_id": fx.gen_a, "items": [{"kind":"file","path":SOURCE_FILE,"extra":true}]}),
            400,
            "bad_request",
        ),
        (
            "legacy refs bad limit",
            json!({"snapshot_id": fx.gen_a, "items": [{"kind":"refs","symbol_id":fx.target_a,"limit":-1}]}),
            400,
            "bad_request",
        ),
        (
            "legacy refs offset",
            json!({"snapshot_id": fx.gen_a, "items": [{"kind":"refs","symbol_id":fx.target_a,"offset":1}]}),
            400,
            "bad_request",
        ),
        (
            "legacy refs cursor",
            json!({"snapshot_id": fx.gen_a, "items": [{"kind":"refs","symbol_id":fx.target_a,"cursor":"refs1:00"}]}),
            400,
            "bad_request",
        ),
    ] {
        let bytes = serde_json::to_vec(&body).unwrap();
        let (rs, rh, rb) = post_context_raw(port, Some("application/json"), &bytes).await;
        let (ds, dh, db) = post_context_raw(default_a_port, Some("application/json"), &bytes).await;
        assert_eq!(rs, ds, "{label}");
        assert_eq!(
            header_value(&rh, "content-type"),
            header_value(&dh, "content-type")
        );
        assert_eq!(rb, db, "{label}: parser error body parity");
        let value: Value = serde_json::from_slice(&rb).unwrap();
        assert_error_envelope(rs, &value, expected_status, expected_code);
    }
    // Malformed JSON and duplicate JSON fields.
    for raw in [
        b"{not json".as_slice(),
        br#"{"snapshot_id":"a","snapshot_id":"b","items":[]}"#.as_slice(),
    ] {
        let (rs, _rh, rb) = post_context_raw(port, Some("application/json"), raw).await;
        let (ds, _dh, db) = post_context_raw(default_a_port, Some("application/json"), raw).await;
        assert_eq!(rs, ds);
        assert_eq!(rb, db);
        let err: Value = serde_json::from_slice(&rb).unwrap();
        assert_error_envelope(rs, &err, 400, "bad_request");
    }
    // Content-Type matrix. These are header-only preflight rejections by the
    // shared parser (415 before reading any body). Send only headers with a
    // non-zero declared Content-Length: sending an unread body and then waiting
    // for EOF is an HTTP-client framing race on macOS (OS 54 RST after 415),
    // not the production preflight contract. The helper still requires a
    // complete framed response (headers + Content-Length/body) and never
    // swallows reset/truncation; later ordinary requests below send full bodies
    // and verify complete responses/typed codes/admission unchanged.
    let body_bytes = serde_json::to_vec(
        &json!({"snapshot_id": fx.gen_a, "items": [{"kind":"file","path":SOURCE_FILE}]}),
    )
    .unwrap();
    for ct in [
        None,
        Some(""),
        Some("text/plain"),
        Some("application/x-www-form-urlencoded"),
        Some("application/json-patch+json"),
    ] {
        let (s, h, raw) = post_context_headers_only(port, ct, body_bytes.len()).await;
        let (ds, dh, draw) = post_context_headers_only(default_a_port, ct, body_bytes.len()).await;
        assert_eq!(s, ds, "Content-Type {ct:?} status parity");
        assert_eq!(
            header_value(&h, "content-type"),
            header_value(&dh, "content-type"),
            "Content-Type {ct:?} content-type parity"
        );
        assert_eq!(
            header_value(&h, "content-type"),
            Some("application/json"),
            "Content-Type {ct:?} typed envelope content-type"
        );
        assert_eq!(
            header_value(&h, "content-length").and_then(|value| value.parse::<usize>().ok()),
            Some(raw.len()),
            "Content-Type {ct:?} full response body length"
        );
        assert_eq!(raw, draw, "Content-Type {ct:?} typed 415 body parity");
        let err: Value = serde_json::from_slice(&raw).unwrap();
        assert_error_envelope(s, &err, 415, "unsupported_media_type");
    }
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_invalid.executions_started_total,
        "header-only 415 preflight must not admit/execute any worker"
    );
    for ct in [
        "application/json; charset=UTF-8",
        "APPLICATION/JSON;charset=utf-8",
    ] {
        let (s, h, raw) = post_context_raw(port, Some(ct), &body_bytes).await;
        assert_eq!(s, 200, "{}", String::from_utf8_lossy(&raw));
        assert_eq!(header_value(&h, "content-type"), Some("application/json"));
    }
    // 262144 accepted; 262145 pre-rejected by Content-Length and also rejected
    // when sent as chunked; valid chunked body accepted.
    let mut exact_cap = body_bytes.clone();
    exact_cap.resize(262_144, b' ');
    let (s, _, raw) = post_context_raw(port, Some("application/json"), &exact_cap).await;
    assert_eq!(s, 200, "{}", String::from_utf8_lossy(&raw));
    let mut over_cap = body_bytes.clone();
    over_cap.resize(262_145, b' ');
    // Content-Length > cap must be rejected from headers before reading body;
    // send only headers so the Windows early-close RST race is not exercised.
    let declared_over = tokio::time::timeout(Duration::from_secs(10), async {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let header = format!(
            "POST {CONTEXT_ROUTE} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nContent-Type: application/json\r\nContent-Length: 262145\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(header.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        parse_http_response("POST", &raw)
    })
    .await
    .expect("declared oversize response");
    let err: Value = serde_json::from_slice(&declared_over.2).unwrap();
    assert_error_envelope(declared_over.0, &err, 413, "request_too_large");
    // Chunked oversized body.
    let chunked_over = {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let header = format!(
            "POST {CONTEXT_ROUTE} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(header.as_bytes()).await.unwrap();
        let chunk_size = 64 * 1024;
        let mut remaining = 262_145usize;
        while remaining > 0 {
            let n = remaining.min(chunk_size);
            // Write valid-looking JSON bytes padded with spaces.
            let content = &over_cap[..n];
            stream
                .write_all(format!("{n:X}\r\n").as_bytes())
                .await
                .unwrap();
            stream.write_all(content).await.unwrap();
            stream.write_all(b"\r\n").await.unwrap();
            remaining -= n;
        }
        stream.write_all(b"0\r\n\r\n").await.unwrap();
        stream.flush().await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        parse_http_response("POST", &raw)
    };
    let err: Value = serde_json::from_slice(&chunked_over.2).unwrap();
    assert_error_envelope(chunked_over.0, &err, 413, "request_too_large");
    // Valid chunked small JSON.
    let chunked_ok = {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let header = format!(
            "POST {CONTEXT_ROUTE} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(header.as_bytes()).await.unwrap();
        stream
            .write_all(format!("{:X}\r\n", body_bytes.len()).as_bytes())
            .await
            .unwrap();
        stream.write_all(&body_bytes).await.unwrap();
        stream.write_all(b"\r\n0\r\n\r\n").await.unwrap();
        stream.flush().await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        parse_http_response("POST", &raw)
    };
    assert_eq!(chunked_ok.0, 200);
    // Only exact-cap, two accepted Content-Type variants and valid chunked
    // requests above executed; all invalid/oversize requests sent zero work.
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_invalid.executions_started_total + 4
    );
    // Slow body timeout (5s) holds no worker/pin; typed 400.
    let slow_body = body_bytes.clone();
    let slow_result = {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let header = format!(
            "POST {CONTEXT_ROUTE} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            slow_body.len()
        );
        stream.write_all(header.as_bytes()).await.unwrap();
        stream
            .write_all(&slow_body[..slow_body.len() / 2])
            .await
            .unwrap();
        stream.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(5_500)).await;
        let mut raw = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut raw)).await;
        let _ = stream.shutdown().await;
        raw
    };
    let slow_parsed = parse_http_response("POST", &slow_result);
    let slow_err: Value = serde_json::from_slice(&slow_parsed.2).unwrap_or(Value::Null);
    assert_error_envelope(slow_parsed.0, &slow_err, 400, "bad_request");
    assert!(slow_err["error"]
        .as_str()
        .unwrap_or("")
        .contains("timed out"));
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_invalid.executions_started_total + 4
    );
    wait_admission_idle(&service).await;
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    stop_router(server).await;
    stop_router(default_a).await;
    stop_router(default_b).await;
    stop_router(default_c).await;
    fx.assert_readonly_unchanged();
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

async fn gate_context_response_first_frame(
    AxumState(gate): AxumState<BodyGate>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let gate_this = request.method() == axum::http::Method::POST
        && request.uri().path() == CONTEXT_ROUTE
        && request.headers().contains_key("x-test-body-gate");
    let response = next.run(request).await;
    if !gate_this {
        return response;
    }
    let (parts, body) = response.into_parts();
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

async fn raw_post_with_extra_header(
    port: u16,
    body: &[u8],
    extra_header: &str,
) -> tokio::net::TcpStream {
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let extra_header = extra_header.trim_end_matches(['\r', '\n']);
    let header = format!(
        "POST {CONTEXT_ROUTE} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nContent-Type: application/json\r\n{extra_header}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).await.unwrap();
    stream.write_all(body).await.unwrap();
    stream.flush().await.unwrap();
    stream
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_context_body_gate_head_direct_drop_and_rst_ownership_release() {
    let fx = ContextFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let gate = BodyGate::new();
    let app = start_context_router(&service, &fx.gen_a, &fx.gen_b).layer(
        axum::middleware::from_fn_with_state(gate.clone(), gate_context_response_first_frame),
    );
    let (port, server) = start_router(app).await;
    let held_body = serde_json::to_vec(&json!({
        "snapshot_id": fx.gen_a,
        "items": [{"kind": "file", "path": SOURCE_FILE}]
    }))
    .unwrap();
    let (normal_status, _h, normal_raw, normal_payload) = post_context(
        port,
        &json!({"snapshot_id": fx.gen_a, "items": [{"kind": "file", "path": SOURCE_FILE}]}),
    )
    .await;
    assert_eq!(normal_status, 200, "{normal_payload}");
    assert_eq!(normal_payload["complete"], true);

    // Response-body gate holds A ownership after worker exit; default switch
    // A->B allowed; B works; A cannot release; C cannot load; HEAD is 405.
    let mut held_client =
        raw_post_with_extra_header(port, &held_body, "x-test-body-gate: 1\r\n").await;
    tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
        .await
        .expect("gated context response must produce first body frame");
    let stats = service.admission_stats();
    assert_eq!(stats.in_flight_now, 0);
    assert_eq!(stats.executing_now, 0);
    assert_eq!(stats.available_permits, 1);
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let (status, _h, _raw, b_payload) = post_context(
        port,
        &json!({"snapshot_id": fx.gen_b, "items": [{"kind": "file", "path": SOURCE_FILE}]}),
    )
    .await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(b_payload["snapshot_id"], fx.gen_b);
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    assert!(matches!(
        service.pin_generation(&fx.gen_c).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));
    let before_head = service.admission_stats();
    let (head_status, _head_headers, head_body) =
        http_raw_request(port, "HEAD", CONTEXT_ROUTE, None, &[]).await;
    assert_eq!(head_status, 405);
    assert!(head_body.is_empty());
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_head.executions_started_total
    );
    gate.resume.notify_one();
    let mut held_raw = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(15),
        held_client.read_to_end(&mut held_raw),
    )
    .await
    .expect("draining gated context response must complete")
    .unwrap();
    let (held_status, held_headers, held_response_body) = parse_http_response("POST", &held_raw);
    assert_eq!(held_status, 200);
    assert_eq!(
        header_value(&held_headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(held_response_body, normal_raw);
    wait_until(
        Duration::from_secs(10),
        || matches!(service.release_resident(&fx.gen_a), Ok(true)),
        "A release after gated context body drain",
    )
    .await;
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (status, _h, _raw, c_payload) = post_context(
        port,
        &json!({"snapshot_id": fx.gen_c, "items": [{"kind": "file", "path": SOURCE_FILE}]}),
    )
    .await;
    assert_eq!(status, 200, "{c_payload}");
    assert_eq!(c_payload["snapshot_id"], fx.gen_c);
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    stop_router(server).await;

    // Direct Router unpolled response drop holds A until dropped.
    let direct_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(direct_service.initialize_default(&fx.gen_a).unwrap());
    drop(direct_service.pin_generation(&fx.gen_b).unwrap());
    direct_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let direct_app = start_context_router(&direct_service, &fx.gen_a, &fx.gen_b);
    let held_direct = direct_app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(CONTEXT_ROUTE)
                .header("content-type", "application/json")
                .body(Body::from(held_body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    if held_direct.status() != StatusCode::OK {
        let (parts, body) = held_direct.into_parts();
        let debug = axum::body::to_bytes(body, 4096).await.unwrap();
        panic!(
            "direct unpolled context response status {} body {}",
            parts.status,
            String::from_utf8_lossy(&debug)
        );
    }
    assert!(matches!(
        direct_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(held_direct);
    wait_until(
        Duration::from_secs(10),
        || matches!(direct_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after direct unpolled context response drop",
    )
    .await;
    drop(direct_service.pin_generation(&fx.gen_c).unwrap());

    // Zero-linger RST at first body frame releases ownership.
    let rst_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(rst_service.initialize_default(&fx.gen_a).unwrap());
    drop(rst_service.pin_generation(&fx.gen_b).unwrap());
    let rst_gate = BodyGate::new();
    let rst_app = start_context_router(&rst_service, &fx.gen_a, &fx.gen_b).layer(
        axum::middleware::from_fn_with_state(rst_gate.clone(), gate_context_response_first_frame),
    );
    let (rst_port, rst_server) = start_router(rst_app).await;
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_zero_linger().unwrap();
    let mut rst_client = socket
        .connect(format!("127.0.0.1:{rst_port}").parse().unwrap())
        .await
        .unwrap();
    let rst_header = format!(
        "POST {CONTEXT_ROUTE} HTTP/1.1\r\nHost: 127.0.0.1:{rst_port}\r\nAccept: application/json\r\nContent-Type: application/json\r\nx-test-body-gate: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        held_body.len()
    );
    rst_client.write_all(rst_header.as_bytes()).await.unwrap();
    rst_client.write_all(&held_body).await.unwrap();
    rst_client.flush().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), rst_gate.entered.notified())
        .await
        .expect("RST gated context response must produce first frame");
    rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after zero-linger RST at context body gate",
    )
    .await;
    drop(rst_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _h, _raw, rst_c) = post_context(
        rst_port,
        &json!({"snapshot_id": fx.gen_c, "items": [{"kind": "file", "path": SOURCE_FILE}]}),
    )
    .await;
    assert_eq!(status, 200, "{rst_c}");
    assert_eq!(rst_c["snapshot_id"], fx.gen_c);
    assert_eq!(rst_service.history_stats().active_sessions, 0);
    assert_eq!(rst_service.history_stats().pending_initial, 0);
    stop_router(rst_server).await;
    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_context_queue_saturation_timeout_queued_rst_slow_body_and_no_idle() {
    let fx = ContextFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, Duration::from_secs(3)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let app = start_context_router(&service, &fx.gen_a, &fx.gen_b);
    let (port, server) = start_router(app).await;

    // Hold sole worker; pinned A captures A before admission and queues.
    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let holder_started = service.admission_stats().executions_started_total;
    let queued_body =
        json!({"snapshot_id": fx.gen_a, "items": [{"kind": "file", "path": SOURCE_FILE}]});
    let queued_bytes = serde_json::to_vec(&queued_body).unwrap();
    let queued_task = {
        let bytes = queued_bytes.clone();
        tokio::spawn(async move { post_context_raw(port, Some("application/json"), &bytes).await })
    };
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "context request queued",
    )
    .await;
    let (sat_status, sat_headers, sat_raw) = {
        let sat_body = serde_json::to_vec(
            &json!({"snapshot_id": fx.gen_b, "items": [{"kind": "file", "path": SOURCE_FILE}]}),
        )
        .unwrap();
        post_context_raw(port, Some("application/json"), &sat_body).await
    };
    let sat_error: Value = serde_json::from_slice(&sat_raw).unwrap();
    assert_error_envelope(sat_status, &sat_error, 503, "busy");
    assert_eq!(header_value(&sat_headers, "retry-after"), Some("1"));
    assert_eq!(
        service.admission_stats().executions_started_total,
        holder_started
    );
    // Queued request already holds A ownership, so switching default does not
    // release A while the queued request still needs it.
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    let (queued_status, _qh, queued_raw) = queued_task.await.unwrap();
    assert_eq!(
        queued_status,
        200,
        "{}",
        String::from_utf8_lossy(&queued_raw)
    );
    let queued_payload: Value = serde_json::from_slice(&queued_raw).unwrap();
    assert_eq!(queued_payload["snapshot_id"], fx.gen_a, "{queued_payload}");
    assert_eq!(queued_payload["complete"], true);
    assert!(queued_payload["items"][0]["data"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .any(|line| line.as_str().unwrap_or("").contains("source_a")));
    let (status, _h, _raw, b_payload) = post_context(
        port,
        &json!({"snapshot_id": fx.gen_b, "items": [{"kind": "file", "path": SOURCE_FILE}]}),
    )
    .await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(b_payload["snapshot_id"], fx.gen_b);
    wait_until(
        Duration::from_secs(10),
        || matches!(service.release_resident(&fx.gen_a), Ok(true)),
        "A release after queued context completes",
    )
    .await;

    // External checkout holds A's sole connection: pinned A 503 busy
    // Retry-After:1 zero execution; B still readable; A recovers after drop.
    drop(service.pin_generation(&fx.gen_a).unwrap());
    let prepared_a = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let checkout = prepared_a.acquire_checkout().unwrap();
    let before_no_idle = service.admission_stats();
    let (no_idle_status, no_idle_headers, no_idle_raw) = {
        let bytes = serde_json::to_vec(
            &json!({"snapshot_id": fx.gen_a, "items": [{"kind": "file", "path": SOURCE_FILE}]}),
        )
        .unwrap();
        post_context_raw(port, Some("application/json"), &bytes).await
    };
    let no_idle_error: Value = serde_json::from_slice(&no_idle_raw).unwrap();
    assert_error_envelope(no_idle_status, &no_idle_error, 503, "busy");
    assert_eq!(header_value(&no_idle_headers, "retry-after"), Some("1"));
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_no_idle.executions_started_total
    );
    let (status, _h, _raw, still_b) = post_context(
        port,
        &json!({"snapshot_id": fx.gen_b, "items": [{"kind": "file", "path": SOURCE_FILE}]}),
    )
    .await;
    assert_eq!(status, 200, "{still_b}");
    drop(checkout);
    drop(prepared_a);
    let (status, _h, _raw, recovered_a) = post_context(
        port,
        &json!({"snapshot_id": fx.gen_a, "items": [{"kind": "file", "path": SOURCE_FILE}]}),
    )
    .await;
    assert_eq!(status, 200, "{recovered_a}");

    // Queued zero-linger RST cleans waiter without execution.
    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let stats_holder_rst = service.admission_stats();
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_zero_linger().unwrap();
    let mut rst_client = socket
        .connect(format!("127.0.0.1:{port}").parse().unwrap())
        .await
        .unwrap();
    let rst_header = format!(
        "POST {CONTEXT_ROUTE} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        queued_bytes.len()
    );
    rst_client.write_all(rst_header.as_bytes()).await.unwrap();
    rst_client.write_all(&queued_bytes).await.unwrap();
    rst_client.flush().await.unwrap();
    wait_until(
        Duration::from_secs(5),
        || {
            let stats = service.admission_stats();
            stats.waiting_now >= 1
                || stats.queue_cancelled_total > stats_holder_rst.queue_cancelled_total
        },
        "queued context RST waiting",
    )
    .await;
    if service.admission_stats().waiting_now >= 1 {
        drop(rst_client);
    }
    wait_until(
        Duration::from_secs(5),
        || {
            let stats = service.admission_stats();
            stats.waiting_now == 0
                && stats.queue_cancelled_total > stats_holder_rst.queue_cancelled_total
        },
        "queued context RST cancellation cleanup",
    )
    .await;
    assert_eq!(
        service.admission_stats().executions_started_total,
        stats_holder_rst.executions_started_total
    );
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    wait_admission_idle(&service).await;

    // Slow body does not occupy the worker/pin: partial body held while a
    // separate pinned request completes, then finishing body succeeds.
    let slow_request_body = serde_json::to_vec(&json!({
        "snapshot_id": fx.gen_b,
        "items": [{"kind": "file", "path": SOURCE_FILE}]
    }))
    .unwrap();
    let mut slow_stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let slow_header = format!(
        "POST {CONTEXT_ROUTE} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        slow_request_body.len()
    );
    slow_stream.write_all(slow_header.as_bytes()).await.unwrap();
    slow_stream
        .write_all(&slow_request_body[..slow_request_body.len() / 2])
        .await
        .unwrap();
    slow_stream.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let before_fast = service.admission_stats().executions_started_total;
    let (fast_status, _h, _raw, fast_b) = post_context(
        port,
        &json!({"snapshot_id": fx.gen_a, "items": [{"kind": "file", "path": SOURCE_FILE}]}),
    )
    .await;
    assert_eq!(fast_status, 200, "{fast_b}");
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_fast + 1
    );
    slow_stream
        .write_all(&slow_request_body[slow_request_body.len() / 2..])
        .await
        .unwrap();
    slow_stream.flush().await.unwrap();
    let mut slow_raw = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(10),
        slow_stream.read_to_end(&mut slow_raw),
    )
    .await
    .expect("slow body completion")
    .unwrap();
    let slow_parsed = parse_http_response("POST", &slow_raw);
    assert_eq!(slow_parsed.0, 200);
    wait_admission_idle(&service).await;

    // Queue timeout 503 busy Retry-After:1 zero execution and recovery.
    let timeout_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, Duration::from_millis(150)),
    )
    .unwrap();
    drop(timeout_service.initialize_default(&fx.gen_a).unwrap());
    drop(timeout_service.pin_generation(&fx.gen_b).unwrap());
    let timeout_app = start_context_router(&timeout_service, &fx.gen_a, &fx.gen_b);
    let (timeout_port, timeout_server) = start_router(timeout_app).await;
    let (timeout_holder, release_timeout_holder) =
        start_blocking_holder(Arc::clone(&timeout_service)).await;
    let timeout_started = timeout_service.admission_stats().executions_started_total;
    let timeout_result = tokio::time::timeout(
        Duration::from_secs(5),
        post_context_raw(timeout_port, Some("application/json"), &queued_bytes),
    )
    .await
    .expect("queue timeout response must arrive");
    let timeout_error: Value = serde_json::from_slice(&timeout_result.2).unwrap();
    assert_error_envelope(timeout_result.0, &timeout_error, 503, "busy");
    assert_eq!(header_value(&timeout_result.1, "retry-after"), Some("1"));
    let timeout_stats = timeout_service.admission_stats();
    assert_eq!(timeout_stats.executions_started_total, timeout_started);
    assert_eq!(timeout_stats.queue_timeouts_total, 1);
    assert_eq!(timeout_stats.waiting_now, 0);
    release_timeout_holder.send(()).unwrap();
    timeout_holder.await.unwrap();
    wait_admission_idle(&timeout_service).await;
    let (status, _h, _raw, timeout_b) = post_context(
        timeout_port,
        &json!({"snapshot_id": fx.gen_b, "items": [{"kind": "file", "path": SOURCE_FILE}]}),
    )
    .await;
    assert_eq!(status, 200, "{timeout_b}");
    assert_eq!(timeout_service.history_stats().active_sessions, 0);
    assert_eq!(timeout_service.history_stats().pending_initial, 0);
    stop_router(server).await;
    stop_router(timeout_server).await;
    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_context_work_output_caps_and_expired_deadline_partial() {
    let fx = ContextFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 2, 8, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let normal_app = start_context_router(&service, &fx.gen_a, &fx.gen_b);
    let zero_search_deadline_app =
        ctx_router_deadline(Arc::clone(&service), &fx.gen_a, &fx.gen_b, Duration::ZERO).unwrap();
    let expired_app = ctx_router_expired(
        Arc::clone(&service),
        &fx.gen_a,
        &fx.gen_b,
        Instant::now() - Duration::from_millis(1),
    )
    .unwrap();
    let (port, server) = start_router(normal_app).await;
    let (zero_search_port, zero_search_server) = start_router(zero_search_deadline_app).await;
    let (expired_port, expired_server) = start_router(expired_app).await;
    let (default_a_port, default_a) = start_default_context_http(&fx.index, &fx.gen_a).await;

    // Output-byte cap: 6 huge file windows, parity with default HTTP, 200
    // partial with explicit skipped/unprocessed items and exact response_bytes.
    let huge_items: Vec<Value> = (0..6)
        .map(|_| json!({"kind": "file", "path": HUGE_FILE, "start_line": 0, "end_line": 5000}))
        .collect();
    let output_body = json!({"snapshot_id": fx.gen_a, "items": huge_items});
    let (status, output, output_raw) = parity_context(port, default_a_port, &output_body).await;
    assert_eq!(status, 200, "{output}");
    assert_eq!(output["complete"], false);
    assert_eq!(output["limit_status"]["hit"], true);
    assert_eq!(output["limit_status"]["kind"], "response_bytes");
    assert_eq!(output["limit_status"]["limit"], 2 * 1024 * 1024);
    let output_items = output["items"].as_array().unwrap();
    assert_eq!(output_items.len(), 6);
    let successful = output_items.iter().filter(|i| i["ok"] == true).count();
    let skipped = output["work"]["skipped_items"].as_u64().unwrap();
    assert!(successful >= 1, "{output}");
    assert!(skipped >= 1, "{output}");
    assert_eq!(
        output["work"]["items_processed"].as_u64().unwrap(),
        6 - skipped
    );
    assert_eq!(
        output["response_bytes"].as_u64().unwrap() as usize,
        output_raw.len()
    );
    assert!(output_raw.len() <= 2 * 1024 * 1024);
    assert!(output_items.iter().any(|i| i["ok"] == false
        && i["error"]["code"] == "batch_limit_exceeded"
        && i["error"]["limit"]["kind"] == "response_bytes"));

    // Work-byte cap: repeated file windows over a ~2.2 MiB source file stop
    // before more source reads, leave later items skipped and stay 200 partial.
    let work_items: Vec<Value> = (0..5)
        .map(|_| json!({"kind": "file", "path": WORK_FILE, "start_line": 0, "end_line": 1}))
        .collect();
    let work_body = json!({"snapshot_id": fx.gen_a, "items": work_items});
    let (status, work, work_raw) = parity_context(port, default_a_port, &work_body).await;
    assert_eq!(status, 200, "{work}");
    assert_eq!(work["complete"], false);
    assert_eq!(work["limit_status"]["kind"], "request_work_bytes");
    assert_eq!(work["limit_status"]["limit"], 8 * 1024 * 1024);
    assert!(work["work"]["file_bytes_read"].as_u64().unwrap() <= 8 * 1024 * 1024);
    assert!(work["work"]["items_processed"].as_u64().unwrap() < 5);
    assert!(work["work"]["skipped_items"].as_u64().unwrap() >= 1);
    assert_eq!(
        work["response_bytes"].as_u64().unwrap() as usize,
        work_raw.len()
    );
    assert!(work["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["ok"] == false
            && i["error"]["code"] == "batch_limit_exceeded"
            && i["error"]["limit"]["kind"] == "request_work_bytes"));

    // Context batch deadline is independent from search_deadline: zero search
    // deadline still gives a complete context batch, while expired context
    // deadline returns HTTP 200 typed batch partial (never top-level 504).
    let deadline_body = json!({
        "snapshot_id": fx.gen_a,
        "items": [
            {"kind": "file", "path": SOURCE_FILE},
            {"kind": "xref", "path": UNICODE_FILE, "line": 0, "character": 13, "origin": "l1"},
            {"kind": "refs", "symbol_id": fx.target_a, "limit": 1},
            {"kind": "refs", "symbol_id": fx.target_a, "limit": 1, "exact_path": SPECIAL_FILE, "cursor": "refs1:00"}
        ]
    });
    let (status, zero_search_payload, _) = {
        let bytes = serde_json::to_vec(&deadline_body).unwrap();
        let (s, _h, raw) =
            post_context_raw(zero_search_port, Some("application/json"), &bytes).await;
        (s, serde_json::from_slice::<Value>(&raw).unwrap(), raw)
    };
    assert_eq!(status, 200, "{zero_search_payload}");
    assert_eq!(zero_search_payload["complete"], true);
    assert_eq!(zero_search_payload["work"]["successful_items"], 3);

    let before_deadline = service.admission_stats();
    let deadline_bytes = serde_json::to_vec(&deadline_body).unwrap();
    let (status, headers, expired_raw) =
        post_context_raw(expired_port, Some("application/json"), &deadline_bytes).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&expired_raw));
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(header_value(&headers, "retry-after"), None);
    let expired: Value = serde_json::from_slice(&expired_raw).unwrap();
    assert_eq!(expired["snapshot_id"], fx.gen_a);
    assert_eq!(expired["complete"], false);
    assert_eq!(expired["limit_status"]["hit"], true);
    assert_eq!(expired["limit_status"]["kind"], "deadline");
    assert_eq!(expired["limit_status"]["limit"], 5000);
    assert_eq!(expired["work"]["items_requested"], 4);
    assert_eq!(expired["work"]["items_processed"], 0);
    assert_eq!(expired["work"]["successful_items"], 0);
    assert_eq!(expired["work"]["failed_items"], 0);
    assert_eq!(expired["work"]["skipped_items"], 4);
    assert_eq!(
        expired["response_bytes"].as_u64().unwrap() as usize,
        expired_raw.len()
    );
    assert!(expired["partial_reason"]
        .as_str()
        .unwrap()
        .contains("deadline"));
    for (index, item) in expired["items"].as_array().unwrap().iter().enumerate() {
        assert_eq!(item["index"], index as u64);
        assert_eq!(item["ok"], false);
        assert_eq!(item["error"]["code"], "batch_deadline_exceeded");
        assert_eq!(item["error"]["retryable"], true);
        assert_eq!(item["error"]["limit"]["kind"], "deadline");
        assert_eq!(item["error"]["limit"]["limit"], 5000);
        assert!(item.get("data").is_none());
    }
    let after_deadline = service.admission_stats();
    assert_eq!(
        after_deadline.executions_started_total,
        before_deadline.executions_started_total + 1
    );
    assert_eq!(
        after_deadline.executions_finished_total,
        before_deadline.executions_finished_total + 1
    );
    assert_eq!(after_deadline.executing_now, 0);
    assert_eq!(after_deadline.in_flight_now, 0);
    assert_eq!(after_deadline.available_permits, 2);

    // Wrong pin on expired-deadline constructor still fails 409 before worker.
    let before_wrong = service.admission_stats();
    let (status, _h, raw) = post_context_raw(
        expired_port,
        Some("application/json"),
        &serde_json::to_vec(&json!({"snapshot_id": "unknown-pin", "items": [{"kind": "file", "path": SOURCE_FILE}]})).unwrap(),
    )
    .await;
    let wrong: Value = serde_json::from_slice(&raw).unwrap();
    assert_error_envelope(status, &wrong, 409, "snapshot_mismatch");
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_wrong.executions_started_total
    );
    // Normal constructor still sees absolute C nonresident and CURRENT C unchanged.
    let (status, _h, _raw, normal_b) = post_context(
        port,
        &json!({"snapshot_id": fx.gen_b, "items": [{"kind": "file", "path": SOURCE_FILE}]}),
    )
    .await;
    assert_eq!(status, 200, "{normal_b}");
    assert_eq!(normal_b["snapshot_id"], fx.gen_b);
    wait_admission_idle(&service).await;
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    stop_router(server).await;
    stop_router(zero_search_server).await;
    stop_router(expired_server).await;
    stop_router(default_a).await;
    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_context_search_item_parity_errors_work_and_expired_deadline() {
    let fx = ContextFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 2, 8, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let normal_app = start_context_router(&service, &fx.gen_a, &fx.gen_b);
    let expired_app = ctx_router_expired(
        Arc::clone(&service),
        &fx.gen_a,
        &fx.gen_b,
        Instant::now() - Duration::from_millis(1),
    )
    .unwrap();
    let (port, server) = start_router(normal_app).await;
    let (expired_port, expired_server) = start_router(expired_app).await;
    let (default_b_port, default_b) = start_default_context_http(&fx.index, &fx.gen_b).await;

    // Fixed gen_b query matches only committed B content (not dirty/untracked
    // live worktree text). Retained and default context bytes must match, and
    // search data must equal direct GET /api/v1/search for the same pin.
    let (get_status, get_headers, get_raw) = http_raw_request(
        default_b_port,
        "GET",
        &format!(
            "/api/v1/search?snapshot_id={}&q={}&limit=10",
            query_encode(&fx.gen_b),
            query_encode("source_b")
        ),
        None,
        &[],
    )
    .await;
    assert_eq!(get_status, 200);
    assert_eq!(
        header_value(&get_headers, "content-type"),
        Some("application/json")
    );
    let direct_get: Value = serde_json::from_slice(&get_raw).unwrap();
    assert!(
        !direct_get["hits"].as_array().unwrap().is_empty(),
        "{direct_get}"
    );
    let body = json!({
        "snapshot_id": fx.gen_b,
        "items": [
            {"kind": "file", "path": SOURCE_FILE},
            {"kind": "search", "q": "source_b", "limit": 10},
            {"kind": "search", "q": "source_b", "limit": 10},
            {"kind": "search", "q": ""},
            {"kind": "search", "q": "source_a"},
            {"kind": "search", "q": "source_b", "limit": 0},
            {"kind": "search", "q": "source_b", "limit": 201}
        ]
    });
    let (status, batch, raw) = parity_context(port, default_b_port, &body).await;
    assert_eq!(status, 200, "{batch}");
    assert_eq!(batch["complete"], true, "{batch}");
    assert_eq!(
        batch["response_bytes"].as_u64().unwrap() as usize,
        raw.len()
    );
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out[0]["ok"], true, "{}", out[0]);
    assert_eq!(out[1]["ok"], true, "{}", out[1]);
    assert_eq!(out[1]["data"], direct_get);
    assert_eq!(out[2]["data"], direct_get);
    assert_eq!(out[3]["error"]["code"], "bad_request", "{}", out[3]);
    assert_eq!(out[4]["ok"], true, "{}", out[4]);
    assert_eq!(out[4]["data"]["hits"], json!([]));
    assert_eq!(out[5]["error"]["code"], "bad_request", "{}", out[5]);
    assert_eq!(out[6]["error"]["code"], "bad_request", "{}", out[6]);
    assert_eq!(batch["work"]["search_items_ok"], 3);
    assert!(batch["work"]["file_bytes_read"].as_u64().unwrap() > 0);
    assert_eq!(batch["work"]["failed_items"], 3);
    assert_eq!(batch["work"]["successful_items"], 4);

    // Expired retained/injected batch deadline skips search items with typed
    // deadline partial and performs no search/content reads or byte charges.
    let expired_body = json!({
        "snapshot_id": fx.gen_a,
        "items": [
            {"kind": "search", "q": "source_a"},
            {"kind": "file", "path": SOURCE_FILE}
        ]
    });
    let expired_bytes = serde_json::to_vec(&expired_body).unwrap();
    let (status, headers, expired_raw) =
        post_context_raw(expired_port, Some("application/json"), &expired_bytes).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&expired_raw));
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json")
    );
    let expired: Value = serde_json::from_slice(&expired_raw).unwrap();
    assert_eq!(expired["complete"], false);
    assert_eq!(expired["limit_status"]["kind"], "deadline");
    assert_eq!(expired["work"]["items_processed"], 0);
    assert_eq!(expired["work"]["skipped_items"], 2);
    assert_eq!(expired["work"]["search_items_ok"], 0);
    assert_eq!(expired["work"]["file_bytes_read"], 0);
    for (index, item) in expired["items"].as_array().unwrap().iter().enumerate() {
        assert_eq!(item["index"], index);
        assert_eq!(item["ok"], false);
        assert_eq!(item["error"]["code"], "batch_deadline_exceeded");
        assert!(item.get("data").is_none());
    }
    assert_eq!(
        expired["response_bytes"].as_u64().unwrap() as usize,
        expired_raw.len()
    );

    wait_admission_idle(&service).await;
    stop_router(server).await;
    stop_router(expired_server).await;
    stop_router(default_b).await;
    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_context_symbol_location_item_parity_errors_and_expired_deadline() {
    let fx = ContextFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 2, 8, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let normal_app = start_context_router(&service, &fx.gen_a, &fx.gen_b);
    let expired_app = ctx_router_expired(
        Arc::clone(&service),
        &fx.gen_a,
        &fx.gen_b,
        Instant::now() - Duration::from_millis(1),
    )
    .unwrap();
    let (port, server) = start_router(normal_app).await;
    let (expired_port, expired_server) = start_router(expired_app).await;
    let (default_b_port, default_b) = start_default_context_http(&fx.index, &fx.gen_b).await;

    let db_b = fx
        .index
        .join("generations")
        .join(&fx.gen_b)
        .join("index.sqlite");
    let conn = Connection::open_with_flags(&db_b, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let located_id: i64 = conn
        .query_row(
            "SELECT s.id FROM symbols s
             JOIN symbol_locations l ON l.symbol_id=s.id
             JOIN files f ON f.id=l.file_id
             WHERE s.scheme='l1' AND s.name='source_b' AND f.path=?1
             ORDER BY s.id ASC LIMIT 1",
            params![SOURCE_FILE],
            |row| row.get(0),
        )
        .unwrap();
    let source_file_size: i64 = conn
        .query_row(
            "SELECT size FROM files WHERE path=?1",
            params![SOURCE_FILE],
            |row| row.get(0),
        )
        .unwrap();
    drop(conn);

    // Direct GET /api/v1/symbols/location on the retained router matches the
    // default fixed-generation router byte-for-byte.
    let direct_target = format!(
        "/api/v1/symbols/location?snapshot_id={}&symbol_id={located_id}",
        query_encode(&fx.gen_b)
    );
    let (get_status, get_headers, get_raw) =
        http_raw_request(port, "GET", &direct_target, None, &[]).await;
    let (default_get_status, _, default_get_raw) =
        http_raw_request(default_b_port, "GET", &direct_target, None, &[]).await;
    assert_eq!(get_status, 200, "{}", String::from_utf8_lossy(&get_raw));
    assert_eq!(get_status, default_get_status);
    assert_eq!(
        header_value(&get_headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(
        get_raw, default_get_raw,
        "retained/default GET location bytes differ"
    );
    let direct_location: Value = serde_json::from_slice(&get_raw).unwrap();
    assert_eq!(direct_location["status"], "located", "{direct_location}");
    assert_eq!(
        direct_location["location"]["path"], SOURCE_FILE,
        "{direct_location}"
    );

    let body = json!({
        "snapshot_id": fx.gen_b,
        "items": [
            {"kind": "symbol_location", "symbol_id": located_id},
            {"kind": "symbol_location", "symbol_id": fx.target_b},
            {"kind": "symbol_location", "symbol_id": 0},
            {"kind": "symbol_location", "symbol_id": i64::MAX},
            {"kind": "symbol_location", "symbol_id": located_id}
        ]
    });
    let (status, batch, raw) = parity_context(port, default_b_port, &body).await;
    assert_eq!(status, 200, "{batch}");
    assert_eq!(batch["complete"], true, "{batch}");
    assert_eq!(
        batch["response_bytes"].as_u64().unwrap() as usize,
        raw.len()
    );
    let out = batch["items"].as_array().unwrap();
    assert_eq!(out[0]["ok"], true, "{}", out[0]);
    assert_eq!(out[0]["kind"], "symbol_location");
    assert_eq!(out[0]["data"], direct_location);
    assert_eq!(out[1]["ok"], true, "{}", out[1]);
    assert_eq!(out[1]["data"]["status"], "no_readable_location");
    assert!(out[1]["data"].get("location").is_none());
    assert_eq!(out[2]["ok"], false, "{}", out[2]);
    assert_eq!(out[2]["error"]["code"], "bad_request");
    assert_eq!(out[2]["error"]["retryable"], false);
    assert!(out[2].get("data").is_none());
    assert_eq!(out[3]["ok"], false, "{}", out[3]);
    assert_eq!(out[3]["error"]["code"], "not_found");
    assert_eq!(out[3]["error"]["retryable"], false);
    assert!(out[3].get("data").is_none());
    assert_eq!(out[4]["data"], direct_location);
    assert_eq!(batch["work"]["symbol_location_items_ok"], 3, "{batch}");
    assert_eq!(batch["work"]["successful_items"], 3, "{batch}");
    assert_eq!(batch["work"]["failed_items"], 2, "{batch}");
    assert_eq!(batch["work"]["skipped_items"], 0, "{batch}");
    // located_id appears twice, each item builds its own line index over the
    // pinned SOURCE_FILE (2x real byte scan); external/<=0/unknown scan none.
    assert_eq!(
        batch["work"]["file_bytes_read"],
        2 * source_file_size as u64,
        "{batch}"
    );

    // Expired retained/injected batch deadline skips symbol_location/file
    // items with typed deadline partial and no source bytes read.
    let expired_body = json!({
        "snapshot_id": fx.gen_a,
        "items": [
            {"kind": "symbol_location", "symbol_id": located_id},
            {"kind": "file", "path": SOURCE_FILE}
        ]
    });
    let expired_bytes = serde_json::to_vec(&expired_body).unwrap();
    let (status, headers, expired_raw) =
        post_context_raw(expired_port, Some("application/json"), &expired_bytes).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&expired_raw));
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json")
    );
    let expired: Value = serde_json::from_slice(&expired_raw).unwrap();
    assert_eq!(expired["complete"], false);
    assert_eq!(expired["limit_status"]["kind"], "deadline");
    assert_eq!(expired["work"]["items_processed"], 0);
    assert_eq!(expired["work"]["skipped_items"], 2);
    assert_eq!(expired["work"]["symbol_location_items_ok"], 0);
    assert_eq!(expired["work"]["file_bytes_read"], 0);
    for (index, item) in expired["items"].as_array().unwrap().iter().enumerate() {
        assert_eq!(item["index"], index);
        assert_eq!(item["ok"], false);
        assert_eq!(item["error"]["code"], "batch_deadline_exceeded");
        assert_eq!(item["error"]["retryable"], true);
        assert!(item.get("data").is_none());
    }
    assert_eq!(
        expired["response_bytes"].as_u64().unwrap() as usize,
        expired_raw.len()
    );

    wait_admission_idle(&service).await;
    stop_router(server).await;
    stop_router(expired_server).await;
    stop_router(default_b).await;
    fx.assert_readonly_unchanged();
}
