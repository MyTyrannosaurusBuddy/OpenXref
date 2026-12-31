//! Retained opt-in fixed-generation HTTP tests for `GET /api/v1/symbols/name-prefix` (#225).
//!
//! Explicit 17-route retained constructor over real Git A/B/C prefix buckets
//! and SQLite-captured metadata, independent raw Git tree last-segment/path
//! byte-order + metadata oracle, same-generation default HTTP byte parity,
//! strict three-parameter query/raw-pin semantics, deadline constructor
//! compatibility, real TCP queue/timeout/queued RST/no-idle and deterministic
//! body-gate/HEAD/direct-drop/RST ownership release, plus a loadable
//! 100k-path dense-bucket real HTTP scale fixture.

use std::collections::{BTreeMap, BTreeSet};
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
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;
use tower::ServiceExt;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::SearcherPool;
use xref_index::store::Store;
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
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router_with_deadline,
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

const SYMBOL_PREFIX_ROUTE: &str = "/api/v1/symbols/name-prefix";
const CODE_PATH: &str = "src/code.c";
const SPECIAL_PATH: &str = "src/中文 空格+%2B.c";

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
        &["config", "user.email", "retained-prefix@example.com"],
    );
    git(root, &["config", "user.name", "Retained Basename Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    // Keep NFC/NFD literal path fixtures byte-faithful on macOS runners too.
    git(root, &["config", "core.precomposeunicode", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn write_bytes(root: &Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn write_text(root: &Path, rel: &str, content: &str) {
    write_bytes(root, rel, content.as_bytes());
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn build_generation(root: &Path, index: &Path, expected_commit: &str) -> String {
    assert!(
        git(root, &["status", "--porcelain"]).is_empty(),
        "fixture generation must be built from a clean commit"
    );
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    let generation = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let manifest: Value = serde_json::from_slice(
        &fs::read(
            index
                .join("generations")
                .join(&generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(manifest["source_revision"]["commit"], expected_commit);
    generation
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
            if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

fn symbol_prefix_url(
    snapshot_id: Option<&str>,
    prefix: Option<&str>,
    limit: Option<&str>,
    extra: &str,
) -> String {
    let mut params: Vec<String> = Vec::new();
    if let Some(snapshot_id) = snapshot_id {
        params.push(format!("snapshot_id={}", query_encode(snapshot_id)));
    }
    if let Some(prefix) = prefix {
        params.push(format!("prefix={}", query_encode(prefix)));
    }
    if let Some(limit) = limit {
        params.push(format!("limit={limit}"));
    }
    let mut url = if params.is_empty() {
        SYMBOL_PREFIX_ROUTE.to_string()
    } else {
        format!("{SYMBOL_PREFIX_ROUTE}?{}", params.join("&"))
    };
    url.push_str(extra);
    url
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SymbolRowOracle {
    symbol_id: i64,
    name: String,
    scheme: String,
    kind: String,
    lang: String,
    container: Option<String>,
}

fn sqlite_symbols(index: &Path, generation: &str) -> Vec<SymbolRowOracle> {
    let db = index
        .join("generations")
        .join(generation)
        .join("index.sqlite");
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut stmt = conn
        .prepare("SELECT id, name, scheme, kind, lang, container FROM symbols ORDER BY id ASC")
        .unwrap();
    let rows = stmt
        .query_map([], |row| {
            Ok(SymbolRowOracle {
                symbol_id: row.get(0)?,
                name: row.get(1)?,
                scheme: row.get(2)?,
                kind: row.get(3)?,
                lang: row.get(4)?,
                container: row.get(5)?,
            })
        })
        .unwrap();
    rows.map(|row| row.unwrap()).collect()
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

fn inject_symbols(index: &Path, generation: &str, variant: &str) {
    let db = index
        .join("generations")
        .join(generation)
        .join("index.sqlite");
    let mut store = Store::open_rw(&db).unwrap();
    for symbol_index in 0..101 {
        let (scheme, lang, kind, container) = match symbol_index {
            0 => ("scip", "", "external", Some("ns")),
            1 => ("l1", "cpp", "method", Some("ClassDup")),
            2 => ("l1", "c", "function", None),
            _ => ("l1", "c", "function", None),
        };
        add_symbol(
            &mut store,
            scheme,
            &format!("{variant}_dup_key_{symbol_index:03}"),
            lang,
            "dup",
            kind,
            container,
        );
    }
    for symbol_index in 0..100 {
        add_symbol(
            &mut store,
            "l1",
            &format!("{variant}_hundred_key_{symbol_index:03}"),
            "c",
            "hundred",
            "function",
            None,
        );
    }
    for symbol_index in 0..98 {
        add_symbol(
            &mut store,
            "l1",
            &format!("{variant}_cross_key_{symbol_index:03}"),
            "c",
            "cross",
            "function",
            None,
        );
    }
    for symbol_index in 0..2 {
        add_symbol(
            &mut store,
            "l1",
            &format!("{variant}_cross_extra_key_{symbol_index:03}"),
            "c",
            "cross_extra",
            "function",
            None,
        );
    }
    for symbol_index in 0..7 {
        add_symbol(
            &mut store,
            "l1",
            &format!("{variant}_seven_key_{symbol_index:02}"),
            "c",
            &format!("seven_{symbol_index}"),
            "function",
            None,
        );
    }
    for symbol_index in 0..8 {
        add_symbol(
            &mut store,
            "l1",
            &format!("{variant}_eight_key_{symbol_index:02}"),
            "c",
            &format!("eight_{symbol_index}"),
            "function",
            None,
        );
    }
    let extras = [
        ("c", "alpha", "function", None),
        ("c", "alpha_beta", "function", None),
        ("c", "Alpha", "function", None),
        ("c", "ALPHA", "function", None),
        ("c", "alph", "function", None),
        ("c", "alpha%_lit", "function", None),
        ("c", "alphaX", "function", None),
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
        ("c", "a b", "function", None),
        ("c", "a+b", "function", None),
        ("c", "a%2B", "function", None),
        ("c", "a%25", "function", None),
        ("c", " lead", "variable", None),
        ("c", "trail ", "variable", None),
        ("c", "nbsp\u{00a0}lead", "variable", None),
        ("c", "\u{00a0}lead", "variable", None),
        ("c", " ", "variable", None),
        ("c", "leading\u{00a0}nbsp", "variable", None),
    ];
    for (idx, (lang, name, kind, container)) in extras.into_iter().enumerate() {
        add_symbol(
            &mut store,
            "l1",
            &format!("{variant}_extra_key_{idx:02}"),
            lang,
            name,
            kind,
            container,
        );
    }
    add_symbol(
        &mut store,
        "l1",
        &format!("{variant}_only_key"),
        "c",
        &format!("{variant}_only"),
        "function",
        None,
    );
    // External placeholder identity with no symbol_locations row/orphan.
    store.upsert_external_symbol("scip", "ext_orphan").unwrap();
}

fn parse_oracle_limit(raw: Option<&str>) -> usize {
    let Some(raw) = raw else {
        return 20;
    };
    assert!(
        !raw.is_empty() && raw.bytes().all(|byte| byte.is_ascii_digit()),
        "oracle limit must be ASCII digits: {raw:?}"
    );
    let value: usize = raw.parse().unwrap();
    assert!(
        (1..=100).contains(&value),
        "oracle limit must be 1..=100: {raw:?}"
    );
    value
}

fn oracle_symbol_prefix(
    generation: &str,
    rows: &[SymbolRowOracle],
    prefix: &str,
    limit: usize,
) -> Value {
    let mut matches: Vec<&SymbolRowOracle> = rows
        .iter()
        .filter(|row| row.name.as_bytes().starts_with(prefix.as_bytes()))
        .collect();
    matches.sort_by(|a, b| {
        a.name
            .as_bytes()
            .cmp(b.name.as_bytes())
            .then_with(|| a.symbol_id.cmp(&b.symbol_id))
    });
    let truncated = matches.len() > limit;
    let entries: Vec<Value> = matches
        .iter()
        .take(limit)
        .map(|row| {
            json!({
                "symbol_id": row.symbol_id,
                "name": &row.name,
                "scheme": &row.scheme,
                "kind": &row.kind,
                "lang": &row.lang,
                "container": &row.container,
            })
        })
        .collect();
    json!({
        "snapshot_id": generation,
        "prefix": prefix,
        "limit": limit,
        "entries": entries,
        "truncated": truncated,
    })
}

struct SymbolPrefixFixture {
    _tmp: TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    gen_c: String,
    rows_a: Vec<SymbolRowOracle>,
    rows_b: Vec<SymbolRowOracle>,
    rows_c: Vec<SymbolRowOracle>,
    current_before: Vec<u8>,
    index_baseline: BTreeMap<String, String>,
    repo_baseline: BTreeMap<String, String>,
}

impl SymbolPrefixFixture {
    fn write_a(repo: &Path) {
        write_text(
            repo,
            "src/code.c",
            "int retained_basename_symbol(int value) { return value; }\n",
        );
        write_text(repo, SPECIAL_PATH, "needle\n");
        write_text(repo, "src/seed_a.c", "int seed_alpha(void) { return 0; }\n");
        write_text(
            repo,
            "src/seed_named.c",
            "int seed_named_alpha(void) { return 1; }\n",
        );
    }

    fn apply_b(repo: &Path) {
        write_text(
            repo,
            "src/seed_a.c",
            "int seed_alpha_b_changed(void) { return 2; }\n",
        );
        write_text(repo, "src/seed_b.c", "int seed_beta(void) { return 3; }\n");
    }

    fn apply_c(repo: &Path) {
        write_text(
            repo,
            "src/seed_named.c",
            "int seed_named_alpha_c_changed(void) { return 4; }\n",
        );
        write_text(
            repo,
            "src/c_only.c",
            "int seed_only_c(void) { return 5; }\n",
        );
    }

    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let repo = root.join("repo");
        let index = root.join("index");
        init_repo(&repo);
        Self::write_a(&repo);
        let commit_a = commit_all(&repo, "symbols A");
        let gen_a = build_generation(&repo, &index, &commit_a);
        inject_symbols(&index, &gen_a, "variant_a");
        std::thread::sleep(Duration::from_millis(15));
        Self::apply_b(&repo);
        let commit_b = commit_all(&repo, "symbols B");
        let gen_b = build_generation(&repo, &index, &commit_b);
        inject_symbols(&index, &gen_b, "variant_b");
        assert_ne!(gen_a, gen_b);
        std::thread::sleep(Duration::from_millis(15));
        Self::apply_c(&repo);
        let commit_c = commit_all(&repo, "symbols C");
        let gen_c = build_generation(&repo, &index, &commit_c);
        inject_symbols(&index, &gen_c, "variant_c");
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_a, gen_c);

        let rows_a = sqlite_symbols(&index, &gen_a);
        let rows_b = sqlite_symbols(&index, &gen_b);
        let rows_c = sqlite_symbols(&index, &gen_c);
        assert!(rows_a.iter().any(|row| row.name == "seed_alpha"));
        assert!(rows_b.iter().any(|row| row.name == "seed_alpha_b_changed"));
        assert!(rows_b.iter().any(|row| row.name == "seed_beta"));
        assert!(rows_c.iter().any(|row| row.name == "seed_only_c"));
        assert!(rows_a.iter().any(|row| row.name == "variant_a_only"));
        assert!(rows_b.iter().any(|row| row.name == "variant_b_only"));
        assert!(rows_c.iter().any(|row| row.name == "variant_c_only"));
        assert!(rows_a
            .iter()
            .any(|row| row.name == "ext_orphan" && row.container.is_none()));
        let dup_a = rows_a
            .iter()
            .find(|row| row.name == "dup")
            .unwrap()
            .symbol_id;
        let dup_b = rows_b
            .iter()
            .find(|row| row.name == "dup")
            .unwrap()
            .symbol_id;
        let dup_c = rows_c
            .iter()
            .find(|row| row.name == "dup")
            .unwrap()
            .symbol_id;
        assert_ne!(dup_a, dup_b);
        assert_ne!(dup_b, dup_c);
        assert_ne!(dup_a, dup_c);
        // Source symbols exist with locations; external orphan has none.
        let db_c = index.join("generations").join(&gen_c).join("index.sqlite");
        let conn = Connection::open_with_flags(&db_c, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let orphan_locations: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM symbol_locations sl JOIN symbols s ON s.id=sl.symbol_id WHERE s.name='ext_orphan'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(orphan_locations, 0);
        let source_locations: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM symbol_locations sl JOIN symbols s ON s.id=sl.symbol_id WHERE s.name LIKE 'seed_%'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(source_locations > 0, "source symbols must carry locations");

        // Dirty live worktree/untracked must never change captured SQLite rows.
        write_text(
            &repo,
            "src/seed_a.c",
            "int dirty_live_symbol(void) { return 99; }\n",
        );
        write_text(
            &repo,
            "dirty_untracked/live.c",
            "int dirty_live(void) { return 1; }\n",
        );
        assert_eq!(sqlite_symbols(&index, &gen_c), rows_c);
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&current_before).trim(),
            gen_c.as_str()
        );
        let index_baseline = fingerprint_tree(&index);
        let repo_baseline = tree_snapshot(&repo);
        Self {
            _tmp: tmp,
            repo,
            index,
            gen_a,
            gen_b,
            gen_c,
            rows_a,
            rows_b,
            rows_c,
            current_before,
            index_baseline,
            repo_baseline,
        }
    }

    fn rows_for(&self, gen: &str) -> &[SymbolRowOracle] {
        if gen == self.gen_a {
            &self.rows_a
        } else if gen == self.gen_b {
            &self.rows_b
        } else {
            assert_eq!(gen, self.gen_c);
            &self.rows_c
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

fn new_symbol_prefix_router(service: Arc<RetainedService>) -> axum::Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router(service)
}

fn new_symbol_prefix_router_with_deadline(
    service: Arc<RetainedService>,
    deadline: Duration,
) -> axum::Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_router_with_deadline(service, deadline)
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

fn assert_symbol_prefix_shape(payload: &Value) {
    let object = payload
        .as_object()
        .unwrap_or_else(|| panic!("symbol prefix payload is not an object: {payload}"));
    let keys: std::collections::BTreeSet<&str> = object.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        ["snapshot_id", "prefix", "limit", "entries", "truncated"]
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>(),
        "{payload}"
    );
    for forbidden in [
        "work",
        "next_cursor",
        "complete",
        "total",
        "cursor",
        "files",
        "path",
        "location",
        "next_offset",
        "doc_id",
        "file_id",
    ] {
        assert!(object.get(forbidden).is_none(), "{payload}");
    }
    let entries = payload["entries"].as_array().unwrap();
    for entry in entries {
        let entry_keys: std::collections::BTreeSet<&str> = entry
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            entry_keys,
            ["symbol_id", "name", "scheme", "kind", "lang", "container"]
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>(),
            "{entry}"
        );
        assert!(entry["symbol_id"].is_i64(), "{entry}");
    }
    assert!(payload["truncated"].is_boolean(), "{payload}");
}

fn result_names(payload: &Value) -> Vec<&str> {
    payload["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap())
        .collect()
}

async fn parity_raw(
    port: u16,
    default_port: u16,
    method: &str,
    target: &str,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let (status, headers, body) = http_raw(port, method, target).await;
    let (default_status, default_headers, default_body) =
        http_raw(default_port, method, target).await;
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
    (status, headers, body)
}

async fn parity_get(port: u16, default_port: u16, target: &str) -> (u16, Value, Vec<u8>) {
    let (status, _headers, body) = parity_raw(port, default_port, "GET", target).await;
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    };
    (status, value, body)
}

async fn parity_page(
    retained_port: u16,
    default_port: u16,
    fx: &SymbolPrefixFixture,
    generation: &str,
    prefix: &str,
    limit_raw: Option<&str>,
    extra: &str,
) -> (Value, Vec<u8>) {
    let url = symbol_prefix_url(Some(generation), Some(prefix), limit_raw, extra);
    let (status, payload, body) = parity_get(retained_port, default_port, &url).await;
    assert_eq!(status, 200, "{url}: {payload}");
    assert_symbol_prefix_shape(&payload);
    let limit = parse_oracle_limit(limit_raw);
    let expected = oracle_symbol_prefix(generation, fx.rows_for(generation), prefix, limit);
    assert_eq!(payload, expected, "{url}");
    assert_eq!(body, serde_json::to_vec(&expected).unwrap(), "{url}");
    (payload, body)
}

async fn assert_typed_error(
    port: u16,
    method: &str,
    target: &str,
    expected_status: u16,
    expected_code: &str,
) -> Value {
    let (status, _headers, body, _raw) = http_json(port, method, target).await;
    assert_error_envelope(status, &body, expected_status, expected_code);
    body
}

/// Same-generation typed-error parity: retained and default must agree on
/// status code and typed envelope (`error`/`code`/`retryable`), while the
/// pre-admission retained selector's human-readable `error` wording may
/// differ from the default handler's mismatch wording.
async fn parity_typed_error(
    port: u16,
    default_port: u16,
    target: &str,
    expected_status: u16,
    expected_code: &str,
) -> Value {
    let (status, _headers, body, _raw) = http_json(port, "GET", target).await;
    assert_error_envelope(status, &body, expected_status, expected_code);
    let (default_status, _default_headers, default_body, _raw) =
        http_json(default_port, "GET", target).await;
    assert_error_envelope(
        default_status,
        &default_body,
        expected_status,
        expected_code,
    );
    body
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

async fn gate_symbol_prefix_body_first_frame(
    AxumState(gate): AxumState<BodyGate>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let gate_this = request.method() == axum::http::Method::GET
        && request.uri().path() == SYMBOL_PREFIX_ROUTE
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

fn sqlite_symbol_id(index: &Path, generation: &str) -> i64 {
    let db = index
        .join("generations")
        .join(generation)
        .join("index.sqlite");
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    conn.query_row("SELECT id FROM symbols ORDER BY id LIMIT 1", [], |row| {
        row.get(0)
    })
    .unwrap()
}

fn relationships_url(snapshot_id: Option<&str>, symbol_id: i64) -> String {
    let mut params = vec![
        format!("symbol_id={symbol_id}"),
        "direction=outgoing".to_string(),
    ];
    if let Some(snapshot_id) = snapshot_id {
        params.insert(0, format!("snapshot_id={}", query_encode(snapshot_id)));
    }
    format!("/api/v1/relationships?{}", params.join("&"))
}

fn no_deadline_route_urls(
    generation: &str,
    symbol_id: i64,
    symbols_name_prefix_url: &str,
) -> Vec<(&'static str, String)> {
    let pin = query_encode(generation);
    vec![
        ("files", format!("/api/v1/files?path=src&snapshot_id={pin}")),
        (
            "symbols",
            format!("/api/v1/symbols?name=retained_basename_symbol&snapshot_id={pin}"),
        ),
        (
            "tree",
            format!("/api/v1/tree?path=src&depth=1&snapshot_id={pin}"),
        ),
        (
            "include",
            format!(
                "/api/v1/include?path={}&line=0&target=x.h&quoted=true&snapshot_id={pin}",
                query_encode(CODE_PATH)
            ),
        ),
        (
            "file_symbols",
            format!(
                "/api/v1/file/symbols?path={}&snapshot_id={pin}",
                query_encode(CODE_PATH)
            ),
        ),
        (
            "xref_spans",
            format!(
                "/api/v1/xref/spans?path={}&snapshot_id={pin}",
                query_encode(CODE_PATH)
            ),
        ),
        (
            "relationships",
            relationships_url(Some(generation), symbol_id),
        ),
        (
            "tree_descendants",
            format!("/api/v1/tree/descendants?snapshot_id={pin}&directory=src"),
        ),
        (
            "file_find",
            format!(
                "/api/v1/file/find?snapshot_id={pin}&path={}&needle=needle",
                query_encode(SPECIAL_PATH)
            ),
        ),
        (
            "files_prefix",
            format!(
                "/api/v1/files/prefix?snapshot_id={pin}&prefix={}",
                query_encode("src/")
            ),
        ),
        (
            "files_basename",
            format!("/api/v1/files/basename?snapshot_id={pin}&basename=dup.c"),
        ),
        (
            "files_basename_prefix",
            format!("/api/v1/files/basename-prefix?snapshot_id={pin}&prefix=dup"),
        ),
        ("symbols_name_prefix", symbols_name_prefix_url.to_string()),
    ]
}

async fn expect_symbol_prefix_queued_rst(
    service: &Arc<RetainedService>,
    port: u16,
    a_url: &str,
    b_url: &str,
) {
    let (holder, release_holder) = start_blocking_holder(Arc::clone(service)).await;
    let stats_holder = service.admission_stats();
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
                || stats.queue_cancelled_total > stats_holder.queue_cancelled_total
        },
        "queued files-prefix RST request waiting",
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
                && stats.queue_cancelled_total > stats_holder.queue_cancelled_total
        },
        "queued files-prefix RST cancellation cleanup",
    )
    .await;
    assert_eq!(
        service.admission_stats().executions_started_total,
        stats_holder.executions_started_total
    );
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    wait_admission_idle(service).await;
    let (status, _headers, b_payload, _) = http_json(port, "GET", b_url).await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(
        b_payload["snapshot_id"],
        service.registry_status().default_generation.unwrap()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_symbols_name_prefix_fixed_git_abc_oracle_routes_parity_and_queries() {
    let fx = SymbolPrefixFixture::new();
    assert_ne!(fx.gen_a, fx.gen_b);
    assert_ne!(fx.gen_b, fx.gen_c);
    assert_ne!(fx.gen_a, fx.gen_c);
    let symbol_a = sqlite_symbol_id(&fx.index, &fx.gen_a);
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

    let probe_url = symbol_prefix_url(Some(&fx.gen_a), Some("dup"), Some("20"), "");
    // All thirty previous constructors keep their exact path sets
    // (symbols/name-prefix still 404).
    for (label, app) in [
        ("file_xref", retained_file_xref_router(Arc::clone(&service))),
        (
            "file_xref_history",
            retained_file_xref_history_router(Arc::clone(&service)),
        ),
        (
            "file_xref_history_refs",
            retained_file_xref_history_refs_router(Arc::clone(&service)),
        ),
        (
            "file_xref_history_refs_blame",
            retained_file_xref_history_refs_blame_router(Arc::clone(&service)),
        ),
        (
            "search_default",
            retained_file_xref_history_refs_blame_search_router(Arc::clone(&service)),
        ),
        (
            "search_deadline",
            retained_file_xref_history_refs_blame_search_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "symbols_default",
            retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&service)),
        ),
        (
            "symbols_deadline",
            retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "files_default",
            retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(
                &service,
            )),
        ),
        (
            "files_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "tree_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_router(Arc::clone(
                &service,
            )),
        ),
        (
            "tree_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "include_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router(
                Arc::clone(&service),
            ),
        ),
        (
            "include_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "file_symbols_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router(
                Arc::clone(&service),
            ),
        ),
        (
            "file_symbols_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "xref_spans_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router(
                Arc::clone(&service),
            ),
        ),
        (
            "xref_spans_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "relationships_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router(
                Arc::clone(&service),
            ),
        ),
        (
            "relationships_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "tree_descendants_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router(
                Arc::clone(&service),
            ),
        ),
        (
            "tree_descendants_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "file_find_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router(
                Arc::clone(&service),
            ),
        ),
        (
            "file_find_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "files_prefix_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router(
                Arc::clone(&service),
            ),
        ),
        (
            "files_prefix_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "files_basename_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router(
                Arc::clone(&service),
            ),
        ),
        (
            "files_basename_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "files_basename_prefix_default",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router(
                Arc::clone(&service),
            ),
        ),
        (
            "files_basename_prefix_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
    ] {
        assert_eq!(
            oneshot_status(app, "GET", &probe_url).await,
            StatusCode::NOT_FOUND,
            "{label}"
        );
    }

    // The new constructor mounts all nineteen routes; non-mounted endpoints stay 404.
    let gen_a_pin = query_encode(&fx.gen_a);
    let mounted = vec![
        (
            "file",
            format!(
                "/api/v1/file?path={}&snapshot_id={gen_a_pin}",
                query_encode(CODE_PATH)
            ),
        ),
        (
            "xref",
            format!(
                "/api/v1/xref?path={}&line=0&character=0&snapshot_id={gen_a_pin}",
                query_encode(CODE_PATH)
            ),
        ),
        (
            "file_history_pages",
            "/api/v1/file/history/pages".to_string(),
        ),
        ("refs", "/api/v1/refs".to_string()),
        ("file_blame", "/api/v1/file/blame".to_string()),
        (
            "search",
            format!("/api/v1/search?q=retained_basename_symbol&snapshot_id={gen_a_pin}"),
        ),
        (
            "symbols",
            format!("/api/v1/symbols?name=retained_basename_symbol&snapshot_id={gen_a_pin}"),
        ),
        (
            "files",
            format!("/api/v1/files?path=src&snapshot_id={gen_a_pin}"),
        ),
        (
            "tree",
            format!("/api/v1/tree?path=src&depth=1&snapshot_id={gen_a_pin}"),
        ),
        (
            "include",
            format!(
                "/api/v1/include?path={}&line=0&target=x.h&quoted=true&snapshot_id={gen_a_pin}",
                query_encode(CODE_PATH)
            ),
        ),
        (
            "file_symbols",
            format!(
                "/api/v1/file/symbols?path={}&snapshot_id={gen_a_pin}",
                query_encode(CODE_PATH)
            ),
        ),
        (
            "xref_spans",
            format!(
                "/api/v1/xref/spans?path={}&snapshot_id={gen_a_pin}",
                query_encode(CODE_PATH)
            ),
        ),
        (
            "relationships",
            relationships_url(Some(&fx.gen_a), symbol_a),
        ),
        (
            "tree_descendants",
            format!("/api/v1/tree/descendants?snapshot_id={gen_a_pin}&directory=src"),
        ),
        (
            "file_find",
            format!(
                "/api/v1/file/find?snapshot_id={gen_a_pin}&path={}&needle=needle",
                query_encode(SPECIAL_PATH)
            ),
        ),
        (
            "files_prefix",
            format!(
                "/api/v1/files/prefix?snapshot_id={gen_a_pin}&prefix={}",
                query_encode("src/")
            ),
        ),
        (
            "files_basename",
            format!("/api/v1/files/basename?snapshot_id={gen_a_pin}&basename=dup.c"),
        ),
        (
            "files_basename_prefix",
            format!("/api/v1/files/basename-prefix?snapshot_id={gen_a_pin}&prefix=dup"),
        ),
        ("symbols_name_prefix", probe_url.clone()),
    ];
    for (label, uri) in &mounted {
        assert_ne!(
            oneshot_status(new_symbol_prefix_router(Arc::clone(&service)), "GET", uri).await,
            StatusCode::NOT_FOUND,
            "new constructor route {label} must be mounted"
        );
    }
    for unmounted in [
        "/api/v1/file/history?snapshot_id=x&path=src/code.c",
        "/api/v1/context",
        "/api/v1/health",
        "/api/v1/status",
        "/api/v1/symbols/name-prefix-extra?snapshot_id=x&prefix=a&limit=20",
    ] {
        assert_eq!(
            oneshot_status(
                new_symbol_prefix_router(Arc::clone(&service)),
                "GET",
                unmounted
            )
            .await,
            StatusCode::NOT_FOUND,
            "{unmounted}"
        );
    }

    let (port, server) = start_router(new_symbol_prefix_router(Arc::clone(&service))).await;
    let (c_port, c_server) = start_router(new_symbol_prefix_router(Arc::clone(&c_service))).await;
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

    let caps = http_json(default_a_port, "GET", "/api/v1/capabilities")
        .await
        .2;
    assert!(caps["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|endpoint| endpoint == "/api/v1/symbols/name-prefix"));
    assert_eq!(caps["features"]["symbol_name_prefix_top_k"], true);
    assert_eq!(caps["limits"]["symbol_name_prefix_limit_default"], 20);
    assert_eq!(caps["limits"]["symbol_name_prefix_limit_max"], 100);

    for gen in [fx.gen_a.clone(), fx.gen_b.clone(), fx.gen_c.clone()] {
        let retained_port = port_for(&gen);
        let default_port = default_for(&gen);
        let pin = query_encode(&gen);

        for (prefix, limit_raw, limit, entries, truncated) in [
            ("dup", None, 20usize, 20usize, true),
            ("dup", Some("1"), 1, 1, true),
            ("dup", Some("20"), 20, 20, true),
            ("dup", Some("99"), 99, 99, true),
            ("dup", Some("000100"), 100, 100, true),
            ("hundred", Some("99"), 99, 99, true),
            ("hundred", Some("100"), 100, 100, false),
            ("cross", Some("1"), 1, 1, true),
            ("cross", Some("20"), 20, 20, true),
            ("cross", Some("97"), 97, 97, true),
            ("cross", Some("98"), 98, 98, true),
            ("cross", Some("99"), 99, 99, true),
            ("cross", Some("100"), 100, 100, false),
            ("cross_extra", None, 20, 2, false),
            ("seven_", Some("6"), 6, 6, true),
            ("seven_", Some("7"), 7, 7, false),
            ("eight_", Some("7"), 7, 7, true),
            ("eight_", Some("8"), 8, 8, false),
        ] {
            let (payload, _) = parity_page(
                retained_port,
                default_port,
                &fx,
                &gen,
                prefix,
                limit_raw,
                "",
            )
            .await;
            let entries_len = payload["entries"].as_array().unwrap().len();
            assert_eq!(entries_len, entries, "{gen} {prefix}");
            assert_eq!(payload["limit"], limit, "{gen} {prefix}");
            assert_eq!(payload["truncated"], truncated, "{gen} {prefix}");
        }
        let (dup, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "dup",
            Some("100"),
            "",
        )
        .await;
        let dup_entries = dup["entries"].as_array().unwrap();
        let ids: BTreeSet<i64> = dup_entries
            .iter()
            .map(|entry| entry["symbol_id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids.len(), 100, "same-name identities must not merge");
        assert_eq!(dup_entries[0]["name"], "dup");
        assert_eq!(dup_entries[0]["scheme"], "scip");
        assert_eq!(dup_entries[0]["kind"], "external");
        assert_eq!(dup_entries[0]["container"], "ns");
        assert_eq!(dup_entries[1]["scheme"], "l1");
        assert_eq!(dup_entries[1]["kind"], "method");
        assert_eq!(dup_entries[1]["lang"], "cpp");
        assert_eq!(dup_entries[1]["container"], "ClassDup");
        assert_eq!(dup_entries[2]["container"], Value::Null);
        let mut order: Vec<(Vec<u8>, i64)> = dup_entries
            .iter()
            .map(|entry| {
                (
                    entry["name"].as_str().unwrap().as_bytes().to_vec(),
                    entry["symbol_id"].as_i64().unwrap(),
                )
            })
            .collect();
        let observed = order.clone();
        order.sort();
        assert_eq!(observed, order);
        let (cross98, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "cross",
            Some("98"),
            "",
        )
        .await;
        assert!(result_names(&cross98).iter().all(|name| *name == "cross"));
        let (cross99, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "cross",
            Some("99"),
            "",
        )
        .await;
        let cross99_names = result_names(&cross99);
        assert_eq!(cross99_names.len(), 99);
        assert_eq!(cross99_names[97], "cross");
        assert_eq!(cross99_names[98], "cross_extra");

        for prefix in [
            "seed",
            "seed_alpha",
            "seed_alpha_b_changed",
            "seed_beta",
            "seed_only_c",
            "alpha",
            "Alpha",
            "ALPHA",
            "al",
            "Al",
            "alph",
            "alpha%_",
            "%_",
            "%",
            "a_b",
            "a%b",
            "ax",
            "star*",
            "star",
            "foo+",
            "operator",
            "caf",
            "caf\u{e9}",
            "cafe",
            "cafe\u{0301}",
            "中文",
            "中文名",
            "中文 空格",
            "中文%_",
            "  spaces  ",
            "double%",
            "double%25",
            "a b",
            "a+b",
            "a%2B",
            "a%25",
            " lead",
            "trail ",
            "nbsp\u{00a0}lead",
            "leading\u{00a0}nbsp",
            "ext_orphan",
            "no_such_prefix",
        ] {
            parity_page(
                retained_port,
                default_port,
                &fx,
                &gen,
                prefix,
                Some("10"),
                "",
            )
            .await;
        }
        let (pct, _) =
            parity_page(retained_port, default_port, &fx, &gen, "%_", Some("10"), "").await;
        assert_eq!(result_names(&pct), vec!["%_literal", "%_next"]);
        let (under, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "a_b",
            Some("10"),
            "",
        )
        .await;
        assert_eq!(result_names(&under), vec!["a_b"]);
        let (star, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "star*",
            Some("10"),
            "",
        )
        .await;
        assert_eq!(result_names(&star), vec!["star*name"]);
        let (lower, _) =
            parity_page(retained_port, default_port, &fx, &gen, "al", Some("10"), "").await;
        assert!(result_names(&lower)
            .iter()
            .all(|name| *name != "Alpha" && *name != "ALPHA"));
        let (nfc, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "caf\u{e9}",
            Some("10"),
            "",
        )
        .await;
        assert_eq!(result_names(&nfc), vec!["caf\u{e9}"]);
        let (nfd, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "cafe\u{0301}",
            Some("10"),
            "",
        )
        .await;
        assert_eq!(result_names(&nfd), vec!["cafe\u{0301}"]);
        let (cafe, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "cafe",
            Some("10"),
            "",
        )
        .await;
        assert!(result_names(&cafe).contains(&"cafe\u{0301}"));
        assert!(!result_names(&cafe).contains(&"caf\u{e9}"));
        let (zh_space, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "中文 空格",
            Some("10"),
            "",
        )
        .await;
        assert_eq!(result_names(&zh_space), vec!["中文 空格"]);
        let (spaces, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "  spaces  ",
            Some("10"),
            "",
        )
        .await;
        assert_eq!(result_names(&spaces), vec!["  spaces  "]);
        let (trimmed, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            " spaces ",
            Some("10"),
            "",
        )
        .await;
        assert_eq!(trimmed["entries"], json!([]));
        let (lead, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            " lead",
            Some("10"),
            "",
        )
        .await;
        assert_eq!(result_names(&lead), vec![" lead"]);
        let (no_lead, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "lead",
            Some("10"),
            "",
        )
        .await;
        assert!(!result_names(&no_lead).contains(&" lead"));
        let (trail, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "trail ",
            Some("10"),
            "",
        )
        .await;
        assert_eq!(result_names(&trail), vec!["trail "]);
        let (trail2, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "trail  ",
            Some("10"),
            "",
        )
        .await;
        assert_eq!(trail2["entries"], json!([]));
        let (single_space, _) =
            parity_page(retained_port, default_port, &fx, &gen, " ", Some("20"), "").await;
        assert_eq!(
            result_names(&single_space),
            vec![" ", "  spaces  ", " lead"],
            "{gen}"
        );
        assert_eq!(single_space["truncated"], false);
        let raw_space_url = format!("{SYMBOL_PREFIX_ROUTE}?snapshot_id={pin}&prefix=+");
        let (status, raw_space, raw_space_body) =
            parity_get(retained_port, default_port, &raw_space_url).await;
        assert_eq!(status, 200, "{gen} {raw_space}");
        assert_eq!(raw_space, single_space);
        assert_eq!(raw_space_body, serde_json::to_vec(&single_space).unwrap());
        let (nbsp_lead, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "nbsp\u{00a0}lead",
            Some("10"),
            "",
        )
        .await;
        assert_eq!(result_names(&nbsp_lead), vec!["nbsp\u{00a0}lead"]);
        let (nbsp_plain, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "nbsp lead",
            Some("10"),
            "",
        )
        .await;
        assert_eq!(nbsp_plain["entries"], json!([]));
        let (orphan, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "ext_orphan",
            None,
            "",
        )
        .await;
        assert_eq!(orphan["entries"].as_array().unwrap().len(), 1);
        assert_eq!(orphan["entries"][0]["scheme"], "scip");
        assert_eq!(orphan["entries"][0]["kind"], "external");
        assert_eq!(orphan["entries"][0]["lang"], "");
        assert_eq!(orphan["entries"][0]["container"], Value::Null);
        let orphan_id = orphan["entries"][0]["symbol_id"].as_i64().unwrap();
        let db = fx.index.join("generations").join(&gen).join("index.sqlite");
        let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let location_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM symbol_locations WHERE symbol_id=?1",
                rusqlite::params![orphan_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(location_count, 0);
        let (seed, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "seed_",
            Some("20"),
            "",
        )
        .await;
        assert!(!seed["entries"].as_array().unwrap().is_empty());

        for (raw_prefix, decoded_prefix, expected_names) in [
            ("foo+bar", "foo bar", vec![]),
            ("foo%2Bbar", "foo+bar", vec!["foo+bar", "foo+bar2"]),
            ("operator%2B%2B", "operator++", vec!["operator++"]),
            ("a+b", "a b", vec!["a b"]),
            ("a%2Bb", "a+b", vec!["a+b"]),
            ("a%252B", "a%2B", vec!["a%2B"]),
            ("a%2525", "a%25", vec!["a%25"]),
            ("%C2%A0lead", "\u{00a0}lead", vec!["\u{00a0}lead"]),
            (
                "leading%C2%A0nbsp",
                "leading\u{00a0}nbsp",
                vec!["leading\u{00a0}nbsp"],
            ),
        ] {
            let raw_url = format!("{SYMBOL_PREFIX_ROUTE}?snapshot_id={pin}&prefix={raw_prefix}");
            let (status, payload, body) = parity_get(retained_port, default_port, &raw_url).await;
            assert_eq!(status, 200, "{gen} {raw_url}: {payload}");
            assert_symbol_prefix_shape(&payload);
            assert_eq!(payload["prefix"], decoded_prefix, "{gen} {raw_url}");
            assert_eq!(result_names(&payload), expected_names, "{gen} {raw_url}");
            let expected = oracle_symbol_prefix(&gen, fx.rows_for(&gen), decoded_prefix, 20);
            assert_eq!(payload, expected);
            assert_eq!(body, serde_json::to_vec(&expected).unwrap());
        }
        let encoded_key_url = format!("{SYMBOL_PREFIX_ROUTE}?snapshot_id={pin}&%70refix=alpha%5F");
        let (status, encoded_key, encoded_key_body) =
            parity_get(retained_port, default_port, &encoded_key_url).await;
        assert_eq!(status, 200, "{gen} {encoded_key}");
        assert_eq!(encoded_key["prefix"], "alpha_");
        assert_eq!(result_names(&encoded_key), vec!["alpha_beta"]);
        let expected_alpha = oracle_symbol_prefix(&gen, fx.rows_for(&gen), "alpha_", 20);
        assert_eq!(encoded_key, expected_alpha);
        assert_eq!(
            encoded_key_body,
            serde_json::to_vec(&expected_alpha).unwrap()
        );
        let double_encoded_url =
            format!("{SYMBOL_PREFIX_ROUTE}?snapshot_id={pin}&prefix=double%2525");
        let (status, double_encoded, double_body) =
            parity_get(retained_port, default_port, &double_encoded_url).await;
        assert_eq!(status, 200, "{gen} {double_encoded}");
        assert_eq!(double_encoded["prefix"], "double%25");
        assert_eq!(result_names(&double_encoded), vec!["double%25"]);
        let expected_double = oracle_symbol_prefix(&gen, fx.rows_for(&gen), "double%25", 20);
        assert_eq!(double_encoded, expected_double);
        assert_eq!(double_body, serde_json::to_vec(&expected_double).unwrap());

        let ascii_4096 = "x".repeat(4096);
        let unicode_4096 = format!("{}a", "中".repeat(1365));
        let unicode_4097 = format!("{}ab", "中".repeat(1365));
        assert_eq!(unicode_4096.len(), 4096);
        assert_eq!(unicode_4097.len(), 4097);
        for prefix in [ascii_4096.as_str(), unicode_4096.as_str()] {
            let (payload, _) = parity_page(
                retained_port,
                default_port,
                &fx,
                &gen,
                prefix,
                Some("20"),
                "",
            )
            .await;
            assert_eq!(payload["entries"], json!([]));
            assert_eq!(payload["truncated"], false);
        }
        for prefix in ["x".repeat(4097), unicode_4097.clone()] {
            let url = symbol_prefix_url(Some(&gen), Some(&prefix), Some("20"), "");
            let (status, payload, _) = parity_get(retained_port, default_port, &url).await;
            assert_eq!(status, 400, "{gen} {payload}");
            assert_error_envelope(status, &payload, 400, "bad_request");
        }
        let nul_url = symbol_prefix_url(Some(&gen), Some("a\0b"), Some("20"), "");
        let (status, payload, _) = parity_get(retained_port, default_port, &nul_url).await;
        assert_eq!(status, 400, "{gen} {payload}");
        assert_error_envelope(status, &payload, 400, "bad_request");
        for literal in ["a/b", "a\\b"] {
            let (payload, _) = parity_page(
                retained_port,
                default_port,
                &fx,
                &gen,
                literal,
                Some("20"),
                "",
            )
            .await;
            assert_eq!(payload["entries"], json!([]));
            assert_eq!(payload["truncated"], false);
        }

        let mut bad_urls: Vec<(String, &str)> = Vec::new();
        bad_urls.push((
            format!("{SYMBOL_PREFIX_ROUTE}?snapshot_id=x&snapshot_id=x"),
            "bad_request",
        ));
        bad_urls.push((
            format!("{SYMBOL_PREFIX_ROUTE}?snapshot_id=x&%73napshot_id=x"),
            "bad_request",
        ));
        for (label, raw) in [
            ("unknown offset", "offset=1"),
            ("unknown cursor", "cursor=x"),
            ("unknown path", "path=dup"),
            ("unknown name", "name=dup"),
            ("unknown role", "role=definition"),
            ("unknown max limit", "max%5Flimit=1"),
            ("encoded unknown", "%70ath=x"),
            ("malformed value", "prefix=bad%ZZ"),
            ("invalid utf8 value", "prefix=%FF"),
            ("malformed key", "%ZZ=1"),
            ("invalid utf8 key", "%FF=1"),
            ("truncated utf8", "prefix=%E4%B8"),
            ("duplicate prefix", "prefix=dup&prefix=dup"),
            ("duplicate limit", "limit=1&limit=2"),
            ("encoded duplicate limit", "limit=1&%6Cimit=2"),
            ("double encoded key", "%2570refix=dup"),
            ("empty key name", "=x"),
        ] {
            let _ = label;
            bad_urls.push((
                format!("{SYMBOL_PREFIX_ROUTE}?snapshot_id={pin}&{raw}"),
                "bad_request",
            ));
        }
        for raw_limit in [
            "",
            "0",
            "101",
            "-1",
            "+1",
            "%2B1",
            "1.0",
            "abc",
            "%EF%BC%91",
            "18446744073709551616",
            "1%20",
            "%20",
            "999",
        ] {
            bad_urls.push((
                format!("{SYMBOL_PREFIX_ROUTE}?snapshot_id={pin}&prefix=dup&limit={raw_limit}"),
                "bad_request",
            ));
        }
        for prefix in ["".to_string(), "a\0b".to_string(), "x".repeat(4097)] {
            bad_urls.push((
                symbol_prefix_url(Some(&gen), Some(&prefix), Some("20"), ""),
                "bad_request",
            ));
        }
        for (url, expected_code) in bad_urls {
            let (status, payload, _) = parity_get(retained_port, default_port, &url).await;
            assert_eq!(status, 400, "{gen} {url}: {payload}");
            assert_error_envelope(status, &payload, 400, expected_code);
        }
        let missing_prefix = format!("{SYMBOL_PREFIX_ROUTE}?snapshot_id={pin}&limit=20");
        let (status, payload, _) = parity_get(retained_port, default_port, &missing_prefix).await;
        assert_eq!(status, 400, "{payload}");
        assert_error_envelope(status, &payload, 400, "bad_request");
        let long_zeros = "0".repeat(5000);
        let valid_long =
            format!("{SYMBOL_PREFIX_ROUTE}?snapshot_id={pin}&prefix=dup&limit={long_zeros}100");
        let (status, payload, _) = parity_get(retained_port, default_port, &valid_long).await;
        assert_eq!(status, 200, "{gen} {payload}");
        assert_symbol_prefix_shape(&payload);
        assert_eq!(payload["limit"], 100);
        assert_eq!(payload["entries"].as_array().unwrap().len(), 100);
        assert_eq!(payload["truncated"], true);
        assert_eq!(
            payload,
            oracle_symbol_prefix(&gen, fx.rows_for(&gen), "dup", 100)
        );
        let invalid_long =
            format!("{SYMBOL_PREFIX_ROUTE}?snapshot_id={pin}&prefix=dup&limit={long_zeros}101");
        let (status, payload, _) = parity_get(retained_port, default_port, &invalid_long).await;
        assert_eq!(status, 400, "{gen} {payload}");
        assert_error_envelope(status, &payload, 400, "bad_request");

        let admission_before = service.admission_stats();
        let load_before = service.registry_status().load_attempts_total;
        for url in [
            symbol_prefix_url(None, Some("dup"), Some("20"), ""),
            symbol_prefix_url(Some(""), Some("dup"), Some("20"), ""),
            format!("{SYMBOL_PREFIX_ROUTE}?prefix=dup&limit=0"),
        ] {
            let (status, payload, _) = parity_get(retained_port, default_port, &url).await;
            assert_eq!(status, 400, "{url}: {payload}");
            assert_error_envelope(status, &payload, 400, "bad_request");
        }
        for wrong_pin in [
            "   ".to_string(),
            format!("  {}  ", gen),
            "CURRENT".to_string(),
            "gen_unknown".to_string(),
            format!("%20{}%20", gen),
            if gen == fx.gen_c {
                fx.gen_a.clone()
            } else {
                fx.gen_c.clone()
            },
        ] {
            if wrong_pin.starts_with("%20") {
                let raw_url =
                    format!("{SYMBOL_PREFIX_ROUTE}?snapshot_id={wrong_pin}&prefix=a%00b&limit=0");
                let payload = parity_typed_error(
                    retained_port,
                    default_port,
                    &raw_url,
                    409,
                    "snapshot_mismatch",
                )
                .await;
                assert!(payload.get("entries").is_none(), "{raw_url}: {payload}");
                continue;
            }
            for (prefix, limit) in [("dup", Some("20")), ("a\0b", Some("0")), ("", None)] {
                let url = symbol_prefix_url(Some(&wrong_pin), Some(prefix), limit, "");
                let error =
                    parity_typed_error(retained_port, default_port, &url, 409, "snapshot_mismatch")
                        .await;
                assert!(error.get("entries").is_none(), "{url}: {error}");
            }
        }
        for raw in [
            format!("{SYMBOL_PREFIX_ROUTE}?snapshot_id=wrong&prefix=dup&unknown=1"),
            format!("{SYMBOL_PREFIX_ROUTE}?snapshot_id=wrong&prefix=dup&prefix=x"),
            format!("{SYMBOL_PREFIX_ROUTE}?snapshot_id=wrong&prefix=%ZZ"),
        ] {
            let (status, payload, _) = parity_get(retained_port, default_port, &raw).await;
            assert_eq!(status, 400, "{raw}: {payload}");
            assert_error_envelope(status, &payload, 400, "bad_request");
        }
        assert_eq!(
            service.admission_stats().executions_started_total,
            admission_before.executions_started_total
        );
        assert_eq!(
            service.admission_stats().queue_entries_total,
            admission_before.queue_entries_total
        );
        if gen != fx.gen_c {
            assert_eq!(service.registry_status().load_attempts_total, load_before);
        }

        let head_before = service.admission_stats();
        let head_load_before = service.registry_status().load_attempts_total;
        let target = symbol_prefix_url(Some(&gen), Some("dup"), Some("1"), "");
        let (head_status, head_headers, head_body) = http_raw(retained_port, "HEAD", &target).await;
        assert_eq!(head_status, 405, "{gen}");
        assert_eq!(header_value(&head_headers, "allow"), Some("GET"));
        assert!(head_body.is_empty());
        for head_target in [
            symbol_prefix_url(Some(&gen), Some("dup"), Some("0"), ""),
            symbol_prefix_url(None, Some("dup"), Some("20"), ""),
            format!("{SYMBOL_PREFIX_ROUTE}?snapshot_id=wrong&prefix=%ZZ&limit=999"),
            symbol_prefix_url(Some(&gen), Some(&"x".repeat(4097)), Some("20"), ""),
        ] {
            let (status, headers, body) = http_raw(retained_port, "HEAD", &head_target).await;
            assert_eq!(status, 405, "{gen} {head_target}");
            assert_eq!(header_value(&headers, "allow"), Some("GET"));
            assert!(body.is_empty());
        }
        assert_eq!(
            service.admission_stats().executions_started_total,
            head_before.executions_started_total
        );
        assert_eq!(
            service.admission_stats().queue_entries_total,
            head_before.queue_entries_total
        );
        if gen != fx.gen_c {
            assert_eq!(
                service.registry_status().load_attempts_total,
                head_load_before
            );
        }
        for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
            let (status, _headers, _body) = http_raw(retained_port, method, &target).await;
            assert_eq!(status, 405, "{gen} {method}");
        }
        let (status, after_head, _) = parity_get(retained_port, default_port, &target).await;
        assert_eq!(status, 200, "{gen} {after_head}");
        assert_eq!(
            after_head,
            oracle_symbol_prefix(&gen, fx.rows_for(&gen), "dup", 1)
        );
    }

    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    for (pin_value, gen, default_port) in [
        (&fx.gen_a, &fx.gen_a, default_a_port),
        (&fx.gen_b, &fx.gen_b, default_b_port),
    ] {
        let (payload, _) = parity_page(port, default_port, &fx, gen, "dup", Some("20"), "").await;
        assert_eq!(payload["snapshot_id"], *pin_value);
    }
    for padded in [format!("  {}  ", fx.gen_a), format!("  {}  ", fx.gen_b)] {
        assert_typed_error(
            port,
            "GET",
            &symbol_prefix_url(Some(&padded), Some("dup"), Some("20"), ""),
            409,
            "snapshot_mismatch",
        )
        .await;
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
async fn retained_http_symbols_name_prefix_deadline_constructor_compatibility_and_no_default() {
    let fx = SymbolPrefixFixture::new();
    let symbol_a = sqlite_symbol_id(&fx.index, &fx.gen_a);
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (normal_port, normal_server) =
        start_router(new_symbol_prefix_router(Arc::clone(&service))).await;
    let (zero_port, zero_server) = start_router(new_symbol_prefix_router_with_deadline(
        Arc::clone(&service),
        Duration::ZERO,
    ))
    .await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let page_url = symbol_prefix_url(Some(&fx.gen_a), Some("dup"), Some("20"), "");
    let (status, payload, body) = parity_get(normal_port, default_a_port, &page_url).await;
    assert_eq!(status, 200, "{payload}");
    assert_symbol_prefix_shape(&payload);
    let expected = oracle_symbol_prefix(&fx.gen_a, fx.rows_for(&fx.gen_a), "dup", 20);
    assert_eq!(payload, expected);
    let (zero_status, zero_payload, zero_body) =
        parity_get(zero_port, default_a_port, &page_url).await;
    assert_eq!(zero_status, 200, "{zero_payload}");
    assert_eq!(zero_payload, payload);
    assert_eq!(zero_body, body);

    for (label, url) in no_deadline_route_urls(&fx.gen_a, symbol_a, &page_url) {
        if label == "tree_descendants" {
            let (status, route_payload, _) = parity_get(zero_port, normal_port, &url).await;
            assert_eq!(status, 200, "{label}: {route_payload}");
        } else {
            let (status, route_payload, _) = parity_get(zero_port, default_a_port, &url).await;
            assert_eq!(status, 200, "{label}: {route_payload}");
        }
    }

    let search_url = format!(
        "/api/v1/search?q={}&snapshot_id={}",
        query_encode("retained_basename_symbol"),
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
    assert_eq!(after.available_permits, service.max_concurrent_requests());
    let (status, zero_after, _) = parity_get(zero_port, default_a_port, &page_url).await;
    assert_eq!(status, 200, "{zero_after}");
    assert_eq!(zero_after, payload);

    for (label, app) in [
        (
            "old_search_zero",
            retained_file_xref_history_refs_blame_search_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
        ),
        (
            "old_relationships_zero",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
        ),
        (
            "old_descendants_zero",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
        ),
        (
            "old_file_find_zero",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
        ),
        (
            "old_files_prefix_zero",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
        ),
        (
            "old_files_basename_zero",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
        ),
        (
            "old_files_basename_prefix_zero",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
        ),
    ] {
        assert_eq!(
            oneshot_status(app, "GET", &page_url).await,
            StatusCode::NOT_FOUND,
            "{label}"
        );
    }

    // No-default service still requires the raw explicit pin; no Default
    // selector exists for this route and failures never load/capture.
    let no_default = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(no_default.pin_generation(&fx.gen_a).unwrap());
    let (nd_port, nd_server) =
        start_router(new_symbol_prefix_router(Arc::clone(&no_default))).await;
    let load_before = no_default.registry_status().load_attempts_total;
    let missing = assert_typed_error(
        nd_port,
        "GET",
        &symbol_prefix_url(None, Some("dup"), Some("20"), ""),
        400,
        "bad_request",
    )
    .await;
    assert!(missing["error"].as_str().unwrap().contains("snapshot_id"));
    assert_typed_error(
        nd_port,
        "GET",
        &symbol_prefix_url(Some(""), Some("dup"), Some("20"), ""),
        400,
        "bad_request",
    )
    .await;
    for bad in ["   ", "  gen  ", "unknown"] {
        assert_typed_error(
            nd_port,
            "GET",
            &symbol_prefix_url(Some(bad), Some("dup"), Some("0"), ""),
            409,
            "snapshot_mismatch",
        )
        .await;
    }
    assert_eq!(no_default.admission_stats().executions_started_total, 0);
    assert_eq!(no_default.admission_stats().queue_entries_total, 0);
    assert_eq!(
        no_default.registry_status().load_attempts_total,
        load_before
    );
    assert_eq!(no_default.registry_status().default_generation, None);
    let (status, nd_page, nd_body) = parity_get(nd_port, default_a_port, &page_url).await;
    assert_eq!(status, 200, "{nd_page}");
    assert_symbol_prefix_shape(&nd_page);
    assert_eq!(nd_page, expected);
    assert_eq!(nd_body, serde_json::to_vec(&expected).unwrap());
    assert_typed_error(
        nd_port,
        "GET",
        &symbol_prefix_url(Some("unknown"), Some("dup"), Some("20"), ""),
        409,
        "snapshot_mismatch",
    )
    .await;
    assert_eq!(
        no_default.registry_status().load_attempts_total,
        load_before
    );
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(no_default.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(normal_server).await;
    stop_router(zero_server).await;
    stop_router(nd_server).await;
    stop_router(default_a).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_symbols_name_prefix_queue_saturation_timeout_queued_rst_and_recovery_over_real_tcp(
) {
    let fx = SymbolPrefixFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 1, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) = start_router(new_symbol_prefix_router(Arc::clone(&service))).await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let a_url = symbol_prefix_url(Some(&fx.gen_a), Some("dup"), Some("20"), "");
    let b_url = symbol_prefix_url(Some(&fx.gen_b), Some("dup"), Some("20"), "");
    let invalid_limit_url = symbol_prefix_url(Some(&fx.gen_a), Some("dup"), Some("0"), "");
    let invalid_limit_text_url = symbol_prefix_url(Some(&fx.gen_a), Some("dup"), Some("abc"), "");
    let invalid_symbol_prefix_url =
        symbol_prefix_url(Some(&fx.gen_a), Some("a\0b"), Some("20"), "");
    let nonresident_c_invalid_url = symbol_prefix_url(Some(&fx.gen_c), Some("a\0b"), Some("0"), "");
    let unknown_url = format!(
        "{SYMBOL_PREFIX_ROUTE}?snapshot_id={}&prefix=dup.c&unknown=1",
        query_encode(&fx.gen_a)
    );
    let duplicate_url = format!(
        "{SYMBOL_PREFIX_ROUTE}?snapshot_id={}&prefix=dup.c&prefix=dup.c",
        query_encode(&fx.gen_a)
    );
    let malformed_url = format!(
        "{SYMBOL_PREFIX_ROUTE}?snapshot_id={}&prefix=%ZZ",
        query_encode(&fx.gen_a)
    );
    let missing_pin_url = format!("{SYMBOL_PREFIX_ROUTE}?prefix=dup.c&limit=20");
    let empty_pin_url = format!("{SYMBOL_PREFIX_ROUTE}?snapshot_id=&prefix=dup.c&limit=20");

    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let holder_started = service.admission_stats().executions_started_total;
    let holder_queue = service.admission_stats().queue_entries_total;
    for (url, expected_status, expected_code) in [
        (&unknown_url, 400, "bad_request"),
        (&duplicate_url, 400, "bad_request"),
        (&malformed_url, 400, "bad_request"),
        (&missing_pin_url, 400, "bad_request"),
        (&empty_pin_url, 400, "bad_request"),
        (&nonresident_c_invalid_url, 409, "snapshot_mismatch"),
        (
            &symbol_prefix_url(Some("   "), Some("a\0b"), Some("0"), ""),
            409,
            "snapshot_mismatch",
        ),
    ] {
        let _ = assert_typed_error(port, "GET", url, expected_status, expected_code).await;
        let stats = service.admission_stats();
        assert_eq!(stats.executions_started_total, holder_started, "{url}");
        assert_eq!(stats.queue_entries_total, holder_queue, "{url}");
        assert_eq!(service.status().waiting_queued_requests, 0, "{url}");
    }

    let invalid_cases = [
        (&invalid_limit_url, "bad_request"),
        (&invalid_limit_text_url, "bad_request"),
        (&invalid_symbol_prefix_url, "bad_request"),
    ];
    let mut current_holder = Some((holder, release_holder));
    for (case_index, (url, expected_code)) in invalid_cases.into_iter().enumerate() {
        let (case_holder, case_release) = current_holder.take().unwrap();
        let queue_before = service.admission_stats().queue_entries_total;
        let executions_before = service.admission_stats().executions_started_total;
        let queued = {
            let url = url.clone();
            tokio::spawn(async move { http_json(port, "GET", &url).await })
        };
        wait_until(
            Duration::from_secs(5),
            || service.status().waiting_queued_requests >= 1,
            "resident invalid files-prefix request queued",
        )
        .await;
        assert_eq!(
            service.admission_stats().queue_entries_total,
            queue_before + 1,
            "{url}"
        );
        case_release.send(()).unwrap();
        case_holder.await.unwrap();
        let (status, _headers, body, _) = queued.await.unwrap();
        assert_eq!(status, 400, "{url}: {body}");
        assert_error_envelope(status, &body, 400, expected_code);
        assert_eq!(
            service.admission_stats().executions_started_total,
            executions_before + 1,
            "{url}"
        );
        wait_admission_idle(&service).await;
        if case_index + 1 < invalid_cases.len() {
            current_holder = Some(start_blocking_holder(Arc::clone(&service)).await);
        }
    }

    // Valid fixed A request queued behind held worker; default A->B switch does
    // not change captured generation; saturation returns 503 busy.
    let (holder2, release_holder2) = start_blocking_holder(Arc::clone(&service)).await;
    let holder2_started = service.admission_stats().executions_started_total;
    let queued_task = {
        let url = a_url.clone();
        tokio::spawn(async move { http_json(port, "GET", &url).await })
    };
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "HTTP files-prefix A request queued",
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
        holder2_started
    );
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    release_holder2.send(()).unwrap();
    holder2.await.unwrap();
    let (queued_status, _queued_headers, queued_payload, queued_body) = queued_task.await.unwrap();
    assert_eq!(queued_status, 200, "{queued_payload}");
    assert_symbol_prefix_shape(&queued_payload);
    assert_eq!(queued_payload["snapshot_id"], fx.gen_a);
    let expected_a = oracle_symbol_prefix(&fx.gen_a, fx.rows_for(&fx.gen_a), "dup", 20);
    assert_eq!(queued_payload, expected_a);
    assert!(!queued_body.is_empty());

    for (url, expected_code) in [
        (&invalid_limit_url, "bad_request"),
        (&invalid_limit_text_url, "bad_request"),
        (&invalid_symbol_prefix_url, "bad_request"),
    ] {
        let (status, payload, _) = parity_get(port, default_a_port, url).await;
        assert_eq!(status, 400, "{url}: {payload}");
        assert_error_envelope(status, &payload, 400, expected_code);
    }

    // No idle connection: checkout occupies the generation pool's only reader.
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
    let (status, _headers, still_b, _) = http_json(port, "GET", &b_url).await;
    assert_eq!(status, 200, "{still_b}");
    assert_eq!(still_b["snapshot_id"], fx.gen_b);
    drop(checkout);
    drop(prepared_a);
    let (status, _headers, recovered_a, _) = http_json(port, "GET", &a_url).await;
    assert_eq!(status, 200, "{recovered_a}");
    assert_eq!(recovered_a["snapshot_id"], fx.gen_a);
    assert_eq!(recovered_a, expected_a);

    expect_symbol_prefix_queued_rst(&service, port, &a_url, &b_url).await;
    let (status, _headers, after_rst_b, _) = http_json(port, "GET", &b_url).await;
    assert_eq!(status, 200, "{after_rst_b}");
    assert_eq!(after_rst_b["snapshot_id"], fx.gen_b);

    // Zero search deadline constructor: resident invalid-limit request queues
    // behind a held worker and hits queue timeout 503 busy (NOT 504 deadline);
    // after release the same resident invalid input returns typed 400.
    let timeout_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_millis(150)),
    )
    .unwrap();
    drop(timeout_service.initialize_default(&fx.gen_a).unwrap());
    drop(timeout_service.pin_generation(&fx.gen_b).unwrap());
    let (timeout_port, timeout_server) = start_router(new_symbol_prefix_router_with_deadline(
        Arc::clone(&timeout_service),
        Duration::ZERO,
    ))
    .await;
    let (timeout_holder, release_timeout_holder) =
        start_blocking_holder(Arc::clone(&timeout_service)).await;
    let timeout_started = timeout_service.admission_stats().executions_started_total;
    let invalid_timeout = tokio::time::timeout(
        Duration::from_secs(5),
        http_json(timeout_port, "GET", &invalid_limit_url),
    )
    .await
    .expect("queue timeout response must arrive");
    assert_error_envelope(invalid_timeout.0, &invalid_timeout.2, 503, "busy");
    assert_eq!(header_value(&invalid_timeout.1, "retry-after"), Some("1"));
    assert!(invalid_timeout.2["error"]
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
    let (status, invalid_payload, _) =
        parity_get(timeout_port, default_a_port, &invalid_limit_url).await;
    assert_eq!(status, 400, "{invalid_payload}");
    assert_error_envelope(status, &invalid_payload, 400, "bad_request");
    let (timeout_holder2, release_timeout_holder2) =
        start_blocking_holder(Arc::clone(&timeout_service)).await;
    let timeout_started2 = timeout_service.admission_stats().executions_started_total;
    let valid_timeout = tokio::time::timeout(
        Duration::from_secs(5),
        http_json(timeout_port, "GET", &a_url),
    )
    .await
    .expect("valid queue timeout response must arrive");
    assert_error_envelope(valid_timeout.0, &valid_timeout.2, 503, "busy");
    assert_eq!(header_value(&valid_timeout.1, "retry-after"), Some("1"));
    assert!(valid_timeout.2["error"]
        .as_str()
        .unwrap()
        .contains("queue exceeded"));
    let timeout_stats2 = timeout_service.admission_stats();
    assert_eq!(timeout_stats2.executions_started_total, timeout_started2);
    assert_eq!(timeout_stats2.queue_timeouts_total, 2);
    release_timeout_holder2.send(()).unwrap();
    timeout_holder2.await.unwrap();
    wait_admission_idle(&timeout_service).await;
    let (status, _headers, timeout_b, _) = http_json(timeout_port, "GET", &b_url).await;
    assert_eq!(status, 200, "{timeout_b}");
    assert_eq!(timeout_b["snapshot_id"], fx.gen_b);

    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(timeout_service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(timeout_server).await;
    stop_router(default_a).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_symbols_name_prefix_body_gate_head_direct_drop_and_rst_ownership_release() {
    let fx = SymbolPrefixFixture::new();
    let held_url = symbol_prefix_url(Some(&fx.gen_a), Some("dup"), Some("20"), "");
    let b_url = symbol_prefix_url(Some(&fx.gen_b), Some("dup"), Some("20"), "");
    let c_url = symbol_prefix_url(Some(&fx.gen_c), Some("dup"), Some("20"), "");
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let gate = BodyGate::new();
    let app = new_symbol_prefix_router(Arc::clone(&service)).layer(
        axum::middleware::from_fn_with_state(gate.clone(), gate_symbol_prefix_body_first_frame),
    );
    let (port, server) = start_router(app).await;
    let (normal_status, normal_headers, normal_payload, normal_body) =
        http_json(port, "GET", &held_url).await;
    assert_eq!(normal_status, 200, "{normal_payload}");
    assert_eq!(
        header_value(&normal_headers, "content-type"),
        Some("application/json")
    );
    assert_symbol_prefix_shape(&normal_payload);
    let expected_a = oracle_symbol_prefix(&fx.gen_a, fx.rows_for(&fx.gen_a), "dup", 20);
    assert_eq!(normal_payload, expected_a);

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
        .expect("gated files-prefix response must produce its first body frame");
    let stats = service.admission_stats();
    assert_eq!(stats.in_flight_now, 0);
    assert_eq!(stats.executing_now, 0);
    assert_eq!(stats.available_permits, service.max_concurrent_requests());
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let (status, _headers, b_payload, _) = http_json(port, "GET", &b_url).await;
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
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);

    // Explicit HEAD 405/Allow GET/empty body: zero extraction/query/lease/
    // admission changes and the held GET still owns A.
    let before_head = service.admission_stats();
    let (head_status, head_headers, head_body) = http_raw(port, "HEAD", &held_url).await;
    assert_eq!(head_status, 405);
    assert_eq!(header_value(&head_headers, "allow"), Some("GET"));
    assert!(head_body.is_empty());
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_head.executions_started_total
    );
    assert_eq!(
        service.admission_stats().queue_entries_total,
        before_head.queue_entries_total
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
    .expect("draining gated files-prefix response must complete")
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
        "A release after gated files-prefix body drain",
    )
    .await;
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (status, _headers, c_payload, _) = http_json(port, "GET", &c_url).await;
    assert_eq!(status, 200, "{c_payload}");
    assert_eq!(c_payload["snapshot_id"], fx.gen_c);
    assert_symbol_prefix_shape(&c_payload);
    let expected_c = oracle_symbol_prefix(&fx.gen_c, fx.rows_for(&fx.gen_c), "dup", 20);
    assert_eq!(c_payload, expected_c);
    wait_until(
        Duration::from_secs(10),
        || matches!(service.release_resident(&fx.gen_c), Ok(true)),
        "C release after ordinary GET drain",
    )
    .await;
    wait_admission_idle(&service).await;
    assert_eq!(service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;

    // Direct Router unpolled Response drop releases ownership only on drop.
    let direct_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(direct_service.initialize_default(&fx.gen_a).unwrap());
    drop(direct_service.pin_generation(&fx.gen_b).unwrap());
    direct_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let direct_app =
        new_symbol_prefix_router_with_deadline(Arc::clone(&direct_service), Duration::from_secs(5));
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
    let (status, _headers, direct_c, _) = http_json(direct_port, "GET", &c_url).await;
    assert_eq!(status, 200, "{direct_c}");
    assert_eq!(direct_c["snapshot_id"], fx.gen_c);
    assert_symbol_prefix_shape(&direct_c);
    assert_eq!(direct_c, expected_c);
    assert_eq!(direct_service.history_stats().active_sessions, 0);
    stop_router(direct_server).await;

    // Zero-linger client RST at the body gate releases A only after RST.
    let rst_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(rst_service.initialize_default(&fx.gen_a).unwrap());
    drop(rst_service.pin_generation(&fx.gen_b).unwrap());
    let rst_gate = BodyGate::new();
    let rst_app = new_symbol_prefix_router(Arc::clone(&rst_service)).layer(
        axum::middleware::from_fn_with_state(rst_gate.clone(), gate_symbol_prefix_body_first_frame),
    );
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
        .expect("round2 gated files-prefix response must produce first body frame");
    rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after zero-linger client RST at files-prefix body gate",
    )
    .await;
    drop(rst_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _headers, rst_c, _) = http_json(rst_port, "GET", &c_url).await;
    assert_eq!(status, 200, "{rst_c}");
    assert_eq!(rst_c["snapshot_id"], fx.gen_c);
    assert_symbol_prefix_shape(&rst_c);
    assert_eq!(rst_c, expected_c);
    assert_eq!(rst_service.history_stats().active_sessions, 0);
    assert_eq!(rst_service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(rst_server).await;
}

struct ScaleFixture {
    _tmp: TempDir,
    repo: PathBuf,
    index: PathBuf,
    generation: String,
    rows: Vec<SymbolRowOracle>,
    current_before: Vec<u8>,
    index_baseline: BTreeMap<String, String>,
    repo_baseline: BTreeMap<String, String>,
}

impl ScaleFixture {
    fn new(total: usize) -> Self {
        assert!(total >= 207);
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let repo = root.join("repo");
        let index = root.join("index");
        init_repo(&repo);
        write_text(&repo, "seed.c", "int seed_symbol(void) { return 0; }\n");
        let seed_commit = commit_all(&repo, "scale seed");
        let generation = build_generation(&repo, &index, &seed_commit);

        // Loadable synthetic metadata fixture (honestly not a full Git-only
        // corpus): insert 100,000 raw symbols-table rows into the seed
        // generation SQLite. The real Searcher/symbol_prefix/HTTP adapter reads
        // these rows through idx_symbols_name with the bounded K+1 range query.
        let db = index
            .join("generations")
            .join(&generation)
            .join("index.sqlite");
        let mut conn = Connection::open(&db).unwrap();
        let tx = conn.transaction().unwrap();
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO symbols(scheme,key,lang,name,kind,container,origin) \
                     VALUES('l1',?1,'c',?2,'function',NULL,'l1')",
                )
                .unwrap();
            let mut key_id = 0usize;
            let mut insert = |name: &str| {
                let key = format!("scale_key_{key_id:06}");
                key_id += 1;
                stmt.execute(rusqlite::params![key, name]).unwrap();
            };
            for _ in 0..101 {
                insert("many");
            }
            for _ in 0..2 {
                insert("many_extra");
            }
            for _ in 0..100 {
                insert("hundred");
            }
            for _ in 0..3 {
                insert("mid");
            }
            insert("mid_extra");
            for index in 0..(total - 207) {
                insert(&format!("unrelated_{index:06}"));
            }
            assert_eq!(key_id, total);
        }
        tx.commit().unwrap();
        drop(conn);
        let rows = sqlite_symbols(&index, &generation);
        assert_eq!(rows.len(), total + 1); // + parsed seed_symbol row
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        let index_baseline = fingerprint_tree(&index);
        let repo_baseline = tree_snapshot(&repo);
        Self {
            _tmp: tmp,
            repo,
            index,
            generation,
            rows,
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
        assert_eq!(tree_snapshot(&self.repo), self.repo_baseline);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_symbols_name_prefix_real_http_100k_dense_bucket_top_k() {
    let fx = ScaleFixture::new(100_000);
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.generation).unwrap());
    let (port, server) = start_router(new_symbol_prefix_router(Arc::clone(&service))).await;
    let (default_port, default_server) = start_default_http(&fx.index, &fx.generation).await;

    for (prefix, limit_raw, limit, entries, truncated) in [
        ("many", None, 20usize, 20usize, true),
        ("many", Some("1"), 1, 1, true),
        ("many", Some("000020"), 20, 20, true),
        ("many", Some("100"), 100, 100, true),
        ("many_extra", None, 20, 2, false),
        ("many_extra_x", Some("1"), 1, 0, false),
        ("mid", Some("2"), 2, 2, true),
        ("mid", Some("3"), 3, 3, true),
        ("mid", Some("4"), 4, 4, false),
        ("mid_extra", None, 20, 1, false),
        ("hundred", Some("1"), 1, 1, true),
        ("hundred", None, 20, 20, true),
        ("hundred", Some("99"), 99, 99, true),
        ("hundred", Some("100"), 100, 100, false),
        ("hundred", Some("000100"), 100, 100, false),
        ("missing", Some("100"), 100, 0, false),
    ] {
        let url = symbol_prefix_url(Some(&fx.generation), Some(prefix), limit_raw, "");
        let (status, payload, body) = parity_get(port, default_port, &url).await;
        assert_eq!(status, 200, "{url}: {payload}");
        assert_symbol_prefix_shape(&payload);
        let expected = oracle_symbol_prefix(&fx.generation, &fx.rows, prefix, limit);
        assert_eq!(payload, expected, "{url}");
        assert_eq!(body, serde_json::to_vec(&expected).unwrap(), "{url}");
        assert_eq!(payload["limit"], limit, "{url}");
        let got_entries = payload["entries"].as_array().unwrap();
        assert_eq!(got_entries.len(), entries, "{url}");
        assert_eq!(payload["truncated"], truncated, "{url}");
        let mut order: Vec<(Vec<u8>, i64)> = got_entries
            .iter()
            .map(|entry| {
                (
                    entry["name"].as_str().unwrap().as_bytes().to_vec(),
                    entry["symbol_id"].as_i64().unwrap(),
                )
            })
            .collect();
        let observed = order.clone();
        order.sort();
        assert_eq!(observed, order, "{url}");
    }
    assert_eq!(service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(default_server).await;
}
