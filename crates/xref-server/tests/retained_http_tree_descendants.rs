//! Retained opt-in fixed-generation HTTP tests for `GET /api/v1/tree/descendants` (#216).
//!
//! Exercises the explicit 14-route retained constructor over real Git A/B/C
//! directory trees, an independent raw `git ls-tree -r -z` ancestor-directory
//! oracle with independent UTF-8 sorting / lower-bound binary-search /
//! sequential access-count replay, raw query/pin/error precedence parity with
//! an enabled same-generation default HTTP server, old constructor path sets,
//! explicit HEAD 405 behavior, deadline/no-default compatibility, real TCP
//! queue/RST/timeout behavior, deterministic response-body ownership gates,
//! and a loadable noncanonical SQLite directory metadata fixture.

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

const TREE_DESCENDANTS_ROUTE: &str = "/api/v1/tree/descendants";
const RELATIONSHIPS_ROUTE: &str = "/api/v1/relationships";
const ROOT_FILE: &str = "root.c";
const AB_C: &str = "a/b/c/file.c";
const AB_D: &str = "a/b/d/file.c";
const ABC: &str = "a/bc/file.c";
const AB2: &str = "a/b2/file.c";
const ABANG: &str = "a/b!x/file.c";
const DEEP: &str = "deep/one/two/three/file.c";
const CN_FILE: &str = "src/cn 中文/子 目录/file.c";
const SPACE_FILE: &str = "src/space dir/sub dir/file.c";
const PLUS_FILE: &str = "src/literal+plus/child+dir/file.c";
const PERCENT_FILE: &str = "src/literal%2Fslash/child%2Fdir/file.c";
const NFC_FILE: &str = "src/norm/caf\u{e9}/nfc child/file.c";
const NFD_FILE: &str = "src/norm/cafe\u{301}/nfd child/file.c";
const ADJ_PLUS_FILE: &str = "src/adj/use+plus/sub/file.c";
const ADJ_SPACE_FILE: &str = "src/adj/use plus/sub/file.c";
const ADJ_PERCENT_FILE: &str = "src/adj/use%2Fslash/sub/file.c";
const ADJ_MIXED_FILE: &str = "src/adj/use+%2Fmix/sub/file.c";
const SAME_LEFT_FILE: &str = "same/common/left/file.c";
const SAME_RIGHT_FILE: &str = "same2/common/right/file.c";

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
    git(root, &["config", "user.email", "retained-tree@example.com"]);
    git(root, &["config", "user.name", "Retained Tree Test"]);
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

fn remove_rel(root: &Path, rel: &str) {
    let path = root.join(rel);
    if path.exists() {
        fs::remove_file(&path).unwrap();
    }
    let mut dir = path.parent().map(Path::to_path_buf);
    while let Some(current) = dir {
        if current == root || !current.starts_with(root) {
            break;
        }
        if fs::remove_dir(&current).is_ok() {
            dir = current.parent().map(Path::to_path_buf);
        } else {
            break;
        }
    }
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn build_generation(root: &Path, index: &Path) -> String {
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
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

fn clean_query_path(raw: &str) -> Option<String> {
    if raw.len() > 4096 || raw.contains('\0') {
        return None;
    }
    let normalized = raw.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for part in normalized.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

fn git_tree_directories(repo: &Path, commit: &str) -> Vec<String> {
    let output = Command::new("git")
        .current_dir(repo)
        .args(["ls-tree", "-r", "--name-only", "-z", commit])
        .output()
        .expect("git ls-tree");
    assert!(
        output.status.success(),
        "git ls-tree failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut dirs = BTreeSet::new();
    for raw in output.stdout.split(|byte| *byte == 0) {
        if raw.is_empty() {
            continue;
        }
        let path = std::str::from_utf8(raw).unwrap();
        let parts: Vec<&str> = path.split('/').collect();
        for end in 1..parts.len() {
            dirs.insert(parts[..end].join("/"));
        }
    }
    dirs.into_iter().collect()
}

fn directory_keys_from_stored_paths(paths: &[String]) -> Vec<String> {
    let mut keys = BTreeSet::new();
    for path in paths {
        if path.is_empty() {
            continue;
        }
        let parts: Vec<&str> = path.split('/').collect();
        let mut parent = String::new();
        for (index, segment) in parts.iter().enumerate() {
            if index + 1 == parts.len() {
                keys.insert(parent.clone());
                break;
            }
            keys.insert(parent.clone());
            if parent.is_empty() {
                parent = (*segment).to_string();
            } else {
                parent.push('/');
                parent.push_str(segment);
            }
        }
    }
    keys.into_iter().filter(|key| !key.is_empty()).collect()
}

fn parse_oracle_limit(raw: Option<&str>) -> usize {
    let Some(raw) = raw else {
        return 20;
    };
    assert!(
        !raw.is_empty() && raw.bytes().all(|byte| byte.is_ascii_digit()),
        "oracle limit must be ASCII digits: {raw:?}"
    );
    let significant = raw.trim_start_matches('0');
    let value = if significant.is_empty() {
        0usize
    } else {
        significant.parse::<usize>().unwrap()
    };
    assert!(
        (1..=100).contains(&value),
        "oracle limit must be 1..=100: {raw:?}"
    );
    value
}

fn oracle_page(gen: &str, dirs: &[String], raw_directory: &str, limit_raw: Option<&str>) -> Value {
    let canonical = clean_query_path(raw_directory).expect("oracle directory must be legal");
    let limit = parse_oracle_limit(limit_raw);
    let range_prefix = if canonical.is_empty() {
        String::new()
    } else {
        format!("{canonical}/")
    };
    let mut lo = 0usize;
    let mut hi = dirs.len();
    let mut probes = 0usize;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        probes += 1;
        if dirs[mid].as_str() < range_prefix.as_str() {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let mut entries: Vec<String> = Vec::new();
    let mut truncated = false;
    let mut sequential = 0usize;
    let mut index = lo;
    while index < dirs.len() {
        sequential += 1;
        let path = &dirs[index];
        if !path.starts_with(range_prefix.as_str()) {
            break;
        }
        if entries.len() == limit {
            truncated = true;
            break;
        }
        entries.push(path.clone());
        index += 1;
    }
    let entries_returned = entries.len();
    json!({
        "snapshot_id": gen,
        "directory": canonical,
        "limit": limit,
        "entries": entries.into_iter().map(|path| json!({"path": path})).collect::<Vec<_>>(),
        "truncated": truncated,
        "work": {
            "algorithm": "sorted_directory_paths_prefix_binary_search",
            "binary_search_probes": probes,
            "sequential_paths_checked": sequential,
            "paths_accessed": probes + sequential,
            "entries_returned": entries_returned,
        },
    })
}

fn descendants_url(
    snapshot_id: Option<&str>,
    directory: Option<&str>,
    limit: Option<&str>,
    extra: &str,
) -> String {
    let mut params: Vec<String> = Vec::new();
    if let Some(snapshot_id) = snapshot_id {
        params.push(format!("snapshot_id={}", query_encode(snapshot_id)));
    }
    if let Some(directory) = directory {
        params.push(format!("directory={}", query_encode(directory)));
    }
    if let Some(limit) = limit {
        params.push(format!("limit={limit}"));
    }
    let mut url = if params.is_empty() {
        TREE_DESCENDANTS_ROUTE.to_string()
    } else {
        format!("{TREE_DESCENDANTS_ROUTE}?{}", params.join("&"))
    };
    url.push_str(extra);
    url
}

fn relationships_url(snapshot_id: Option<&str>, symbol_id: i64) -> String {
    let mut params = vec![
        format!("symbol_id={symbol_id}"),
        "direction=outgoing".to_string(),
    ];
    if let Some(snapshot_id) = snapshot_id {
        params.insert(0, format!("snapshot_id={}", query_encode(snapshot_id)));
    }
    format!("{RELATIONSHIPS_ROUTE}?{}", params.join("&"))
}

fn sqlite_symbol_id(index: &Path, gen: &str) -> i64 {
    let db = index.join("generations").join(gen).join("index.sqlite");
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    conn.query_row("SELECT id FROM symbols ORDER BY id LIMIT 1", [], |row| {
        row.get(0)
    })
    .unwrap()
}

fn write_tree_files_a(repo: &Path) {
    write(repo, ROOT_FILE, "int root_a(void) { return 0; }\n");
    write(repo, "README.md", "# retained tree descendants A\n");
    write(repo, AB_C, "int abc_a(void) { return 1; }\n");
    write(repo, AB_D, "int abd_a(void) { return 2; }\n");
    write(repo, ABC, "int abc_sibling(void) { return 3; }\n");
    write(repo, AB2, "int ab2(void) { return 4; }\n");
    write(repo, ABANG, "int abang(void) { return 5; }\n");
    write(repo, "wide20x/file.c", "int wide20x(void) { return 6; }\n");
    write(
        repo,
        "wide100x/file.c",
        "int wide100x(void) { return 7; }\n",
    );
    write(repo, DEEP, "int deep(void) { return 8; }\n");
    write(repo, CN_FILE, "int cn(void) { return 9; }\n");
    write(repo, SPACE_FILE, "int space(void) { return 10; }\n");
    write(repo, PLUS_FILE, "int plus(void) { return 11; }\n");
    write(repo, PERCENT_FILE, "int percent(void) { return 12; }\n");
    write(repo, NFC_FILE, "int nfc(void) { return 13; }\n");
    write(repo, NFD_FILE, "int nfd(void) { return 14; }\n");
    write(repo, ADJ_PLUS_FILE, "int adj_plus(void) { return 15; }\n");
    write(repo, ADJ_SPACE_FILE, "int adj_space(void) { return 16; }\n");
    write(
        repo,
        ADJ_PERCENT_FILE,
        "int adj_percent(void) { return 17; }\n",
    );
    write(repo, ADJ_MIXED_FILE, "int adj_mixed(void) { return 18; }\n");
    write(repo, SAME_LEFT_FILE, "int same_left(void) { return 19; }\n");
    write(
        repo,
        SAME_RIGHT_FILE,
        "int same_right(void) { return 20; }\n",
    );
    for index in 0..20 {
        write(
            repo,
            &format!("wide20/v{index:02}/file.c"),
            &format!("int wide20_{index}(void) {{ return {index}; }}\n"),
        );
    }
    for index in 0..100 {
        write(
            repo,
            &format!("wide100/w{index:03}/file.c"),
            &format!("int wide100_{index}(void) {{ return {index}; }}\n"),
        );
    }
    for index in 0..101 {
        write(
            repo,
            &format!("wide101/u{index:03}/file.c"),
            &format!("int wide101_{index}(void) {{ return {index}; }}\n"),
        );
    }
}

fn apply_tree_b(repo: &Path) {
    remove_rel(repo, AB_D);
    remove_rel(repo, ABC);
    write(repo, ROOT_FILE, "int root_b(void) { return 30; }\n");
    write(repo, AB_C, "int abc_b(void) { return 31; }\n");
    write(repo, "a/b/e/file.c", "int abe(void) { return 32; }\n");
    write(repo, "a/b/f/g/file.c", "int abfg(void) { return 33; }\n");
    write(
        repo,
        "new dir/新 目录/file.c",
        "int new_dir(void) { return 34; }\n",
    );
    write(repo, "b_only/file.c", "int b_only(void) { return 35; }\n");
}

fn apply_tree_c(repo: &Path) {
    remove_rel(repo, AB_C);
    remove_rel(repo, "a/b/e/file.c");
    remove_rel(repo, "a/b/f/g/file.c");
    remove_rel(repo, "new dir/新 目录/file.c");
    write(repo, ROOT_FILE, "int root_c(void) { return 40; }\n");
    write(repo, "a/b/h/file.c", "int abh(void) { return 41; }\n");
    write(repo, "c_only/file.c", "int c_only(void) { return 42; }\n");
}

struct TreeFixture {
    _tmp: TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    gen_c: String,
    dirs_a: Vec<String>,
    dirs_b: Vec<String>,
    dirs_c: Vec<String>,
    current_before: Vec<u8>,
    index_baseline: BTreeMap<String, String>,
    repo_baseline: BTreeMap<String, String>,
}

impl TreeFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let repo = root.join("repo");
        let index = root.join("index");
        init_repo(&repo);
        write_tree_files_a(&repo);
        let commit_a = commit_all(&repo, "retained tree A");
        let gen_a = build_generation(&repo, &index);
        std::thread::sleep(Duration::from_millis(15));
        apply_tree_b(&repo);
        let commit_b = commit_all(&repo, "retained tree B");
        let gen_b = build_generation(&repo, &index);
        std::thread::sleep(Duration::from_millis(15));
        apply_tree_c(&repo);
        let commit_c = commit_all(&repo, "retained tree C");
        let gen_c = build_generation(&repo, &index);
        assert_ne!(gen_a, gen_b);
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_a, gen_c);
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), commit_c);
        let dirs_a = git_tree_directories(&repo, &commit_a);
        let dirs_b = git_tree_directories(&repo, &commit_b);
        let dirs_c = git_tree_directories(&repo, &commit_c);
        assert_ne!(dirs_a, dirs_b, "directories must change A/B");
        assert_ne!(dirs_b, dirs_c, "directories must change B/C");
        assert_ne!(dirs_a, dirs_c, "directories must change A/C");
        write(
            &repo,
            ROOT_FILE,
            "int root_live_dirty(void) { return 99; }\n",
        );
        write(
            &repo,
            "dirty/live/file.c",
            "int dirty_live(void) { return 98; }\n",
        );
        write(
            &repo,
            "dirty_untracked/untracked.c",
            "int untracked_live(void) { return 97; }\n",
        );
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
            dirs_a,
            dirs_b,
            dirs_c,
            current_before,
            index_baseline,
            repo_baseline,
        }
    }

    fn dirs_for(&self, gen: &str) -> &[String] {
        if gen == self.gen_a {
            &self.dirs_a
        } else if gen == self.gen_b {
            &self.dirs_b
        } else {
            assert_eq!(gen, self.gen_c);
            &self.dirs_c
        }
    }

    fn oracle(&self, gen: &str, directory: &str, limit: Option<&str>) -> Value {
        oracle_page(gen, self.dirs_for(gen), directory, limit)
    }

    fn sqlite_symbol_id(&self, gen: &str) -> i64 {
        sqlite_symbol_id(&self.index, gen)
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

fn assert_page_shape(payload: &Value) {
    let object = payload.as_object().unwrap();
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let mut expected = vec![
        "snapshot_id",
        "directory",
        "limit",
        "entries",
        "truncated",
        "work",
    ];
    expected.sort_unstable();
    assert_eq!(keys, expected, "{payload}");
    assert!(payload["snapshot_id"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));
    assert!(payload["directory"].is_string());
    let limit = payload["limit"].as_u64().unwrap();
    assert!((1..=100).contains(&limit), "{payload}");
    assert!(payload["truncated"].is_boolean());
    let entries = payload["entries"].as_array().unwrap();
    assert!(entries.len() <= limit as usize, "{payload}");
    let mut previous: Option<&str> = None;
    for entry in entries {
        let entry_obj = entry.as_object().unwrap();
        assert_eq!(entry_obj.len(), 1, "{entry}");
        let path = entry["path"].as_str().unwrap();
        assert!(!path.is_empty());
        if let Some(prev) = previous {
            assert!(
                prev < path,
                "not strictly ascending UTF-8 bytes: {prev:?} then {path:?}"
            );
        }
        previous = Some(path);
        assert!(entry.get("dir").is_none(), "{entry}");
        assert!(entry.get("lang").is_none(), "{entry}");
    }
    let work = payload["work"].as_object().unwrap();
    let mut work_keys: Vec<&str> = work.keys().map(String::as_str).collect();
    work_keys.sort_unstable();
    let mut expected_work = vec![
        "algorithm",
        "binary_search_probes",
        "sequential_paths_checked",
        "paths_accessed",
        "entries_returned",
    ];
    expected_work.sort_unstable();
    assert_eq!(work_keys, expected_work, "{payload}");
    assert_eq!(
        payload["work"]["algorithm"],
        "sorted_directory_paths_prefix_binary_search"
    );
    let probes = payload["work"]["binary_search_probes"].as_u64().unwrap();
    let sequential = payload["work"]["sequential_paths_checked"]
        .as_u64()
        .unwrap();
    let accessed = payload["work"]["paths_accessed"].as_u64().unwrap();
    let returned = payload["work"]["entries_returned"].as_u64().unwrap();
    assert_eq!(accessed, probes + sequential, "{payload}");
    assert_eq!(returned, entries.len() as u64, "{payload}");
    assert!(sequential <= limit + 1, "{payload}");
    if payload["truncated"].as_bool().unwrap() {
        assert_eq!(entries.len() as u64, limit, "{payload}");
        assert_eq!(sequential, limit + 1, "{payload}");
    }
}

async fn parity_descendants(
    retained_port: u16,
    default_port: u16,
    fx: &TreeFixture,
    gen: &str,
    directory: Option<&str>,
    limit: Option<&str>,
) -> Value {
    let url = descendants_url(Some(gen), directory, limit, "");
    let (status, payload, body) = parity_get(retained_port, default_port, &url).await;
    assert_eq!(status, 200, "{url}: {payload}");
    assert_page_shape(&payload);
    let expected = fx.oracle(gen, directory.unwrap_or(""), limit);
    assert_page_shape(&expected);
    assert_eq!(payload, expected, "{url}");
    assert_eq!(
        body,
        serde_json::to_vec(&expected).unwrap(),
        "{url}: canonical independent serialization"
    );
    payload
}

async fn assert_tree_error(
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
    if method == "HEAD" {
        assert_eq!(header_value(&headers, "allow"), Some("GET"));
        assert!(body.is_empty());
        return Value::Null;
    }
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json")
    );
    let error: Value = serde_json::from_slice(&body).unwrap();
    assert_error_envelope(status, &error, expected_status, expected_code);
    error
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

fn new_tree_descendants_router(service: Arc<RetainedService>) -> axum::Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router(service)
}

fn new_tree_descendants_router_with_deadline(
    service: Arc<RetainedService>,
    deadline: Duration,
) -> axum::Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_router_with_deadline(service, deadline)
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

async fn start_default_http(
    index: &Path,
    generation: &str,
    tree_descendants_enabled: bool,
) -> (u16, tokio::task::JoinHandle<()>) {
    let pool = SearcherPool::open_generation(index, generation, 2).unwrap();
    let app = if tree_descendants_enabled {
        xref_server::router_with_workers_and_tree_descendants(pool, None, 2, Vec::new(), None, true)
    } else {
        xref_server::router_with_workers_and_limits(pool, None, 2, Vec::new(), None, None)
    };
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

async fn gate_tree_descendants_body_first_frame(
    AxumState(gate): AxumState<BodyGate>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let gate_this = request.method() == axum::http::Method::GET
        && request.uri().path() == TREE_DESCENDANTS_ROUTE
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

fn alias_prefix(total_bytes: usize) -> String {
    let suffix = "a/b";
    let remaining = total_bytes - suffix.len();
    format!(
        "{}{}{suffix}",
        "./".repeat(remaining / 2),
        "/".repeat(remaining % 2)
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_tree_descendants_fixed_git_abc_oracle_routes_parity_and_pins() {
    let fx = TreeFixture::new();
    let symbol_a = fx.sqlite_symbol_id(&fx.gen_a);
    // Fixture sanity: real directory changes and independent oracle sets.
    assert!(fx.gen_a != fx.gen_b && fx.gen_b != fx.gen_c && fx.gen_a != fx.gen_c);
    assert!(fx.dirs_a.iter().any(|path| path == "a/b/c"));
    assert!(fx.dirs_a.iter().any(|path| path == "a/b/d"));
    assert!(fx.dirs_b.iter().any(|path| path == "a/b/e"));
    assert!(fx.dirs_b.iter().any(|path| path == "a/b/f/g"));
    assert!(fx.dirs_c.iter().any(|path| path == "a/b/h"));
    assert!(!fx.dirs_c.iter().any(|path| path == "a/b/c"));
    assert!(!fx.dirs_a.iter().any(|path| path == "dirty"));
    assert!(fx.dirs_a.iter().any(|path| path == "wide101/u100"));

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

    let probe = descendants_url(Some(&fx.gen_a), Some("a/b"), None, "");
    // All twenty previous constructors keep their exact path sets (descendants 404).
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
    ] {
        assert_eq!(
            oneshot_status(app, "GET", &probe).await,
            StatusCode::NOT_FOUND,
            "{label}"
        );
    }

    // The new constructor mounts all fourteen routes; non-mounted endpoints stay 404.
    let new_app = || new_tree_descendants_router(Arc::clone(&service));
    let mounted = [
        (
            "file",
            format!(
                "/api/v1/file?path={}&snapshot_id={}",
                query_encode(AB_C),
                query_encode(&fx.gen_a)
            ),
        ),
        (
            "xref",
            format!(
                "/api/v1/xref?path={}&line=0&character=0&snapshot_id={}",
                query_encode(AB_C),
                query_encode(&fx.gen_a)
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
            format!(
                "/api/v1/search?q=abc&snapshot_id={}",
                query_encode(&fx.gen_a)
            ),
        ),
        (
            "symbols",
            format!(
                "/api/v1/symbols?name=abc&snapshot_id={}",
                query_encode(&fx.gen_a)
            ),
        ),
        (
            "files",
            format!(
                "/api/v1/files?path=a&snapshot_id={}",
                query_encode(&fx.gen_a)
            ),
        ),
        (
            "tree",
            format!(
                "/api/v1/tree?path=a&snapshot_id={}",
                query_encode(&fx.gen_a)
            ),
        ),
        ("include", "/api/v1/include".to_string()),
        (
            "file_symbols",
            format!(
                "/api/v1/file/symbols?path={}&snapshot_id={}",
                query_encode(AB_C),
                query_encode(&fx.gen_a)
            ),
        ),
        (
            "xref_spans",
            format!(
                "/api/v1/xref/spans?path={}&snapshot_id={}",
                query_encode(AB_C),
                query_encode(&fx.gen_a)
            ),
        ),
        (
            "relationships",
            relationships_url(Some(&fx.gen_a), symbol_a),
        ),
        ("tree_descendants", probe.clone()),
    ];
    for (label, uri) in &mounted {
        assert_ne!(
            oneshot_status(new_app(), "GET", uri).await,
            StatusCode::NOT_FOUND,
            "new constructor route {label} must be mounted"
        );
    }
    assert_eq!(
        oneshot_status(new_app(), "GET", "/api/v1/context").await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        oneshot_status(new_app(), "GET", "/api/v1/health").await,
        StatusCode::NOT_FOUND
    );

    // Standalone default flag stays disabled unless explicitly opted in.
    let (disabled_port, disabled_server) = start_default_http(&fx.index, &fx.gen_a, false).await;
    assert_tree_error(
        disabled_port,
        "GET",
        &probe,
        409,
        "tree_descendant_unavailable",
    )
    .await;
    assert_tree_error(
        disabled_port,
        "GET",
        &format!("{TREE_DESCENDANTS_ROUTE}?snapshot_id=x&unknown=1"),
        400,
        "bad_request",
    )
    .await;
    let (head_status, head_headers, head_body) = http_raw(disabled_port, "HEAD", &probe).await;
    assert_eq!(head_status, 405);
    assert_eq!(header_value(&head_headers, "allow"), Some("GET"));
    assert!(head_body.is_empty());
    stop_router(disabled_server).await;

    let (port, server) = start_router(new_tree_descendants_router(Arc::clone(&service))).await;
    let (c_port, c_server) =
        start_router(new_tree_descendants_router(Arc::clone(&c_service))).await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a, true).await;
    let (default_b_port, default_b) = start_default_http(&fx.index, &fx.gen_b, true).await;
    let (default_c_port, default_c) = start_default_http(&fx.index, &fx.gen_c, true).await;
    fs::write(fx.index.join("CURRENT"), b"gen-current-tombstone\n").unwrap();
    let port_for = |gen: &str| {
        if gen == fx.gen_c {
            c_port
        } else {
            port
        }
    };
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
        let retained_port = port_for(&gen);
        let default_port = default_for(&gen);
        let pin = query_encode(&gen);

        let root_default =
            parity_descendants(retained_port, default_port, &fx, &gen, None, None).await;
        assert_eq!(root_default["directory"], "");
        assert_eq!(root_default["limit"], 20);
        assert_eq!(root_default["entries"].as_array().unwrap().len(), 20);
        assert_eq!(root_default["truncated"], true);
        assert_eq!(root_default["work"]["sequential_paths_checked"], 21);
        let root_100 =
            parity_descendants(retained_port, default_port, &fx, &gen, None, Some("100")).await;
        assert_eq!(root_100["limit"], 100);
        assert_eq!(root_100["entries"].as_array().unwrap().len(), 100);
        assert_eq!(root_100["truncated"], true);
        assert_eq!(root_100["work"]["sequential_paths_checked"], 101);
        for alias in ["", "/", "///", ".", "./", ".//", "a/.."] {
            let body = parity_descendants(
                retained_port,
                default_port,
                &fx,
                &gen,
                Some(alias),
                Some("100"),
            )
            .await;
            assert_eq!(body, root_100, "root alias {alias:?}");
            assert_eq!(body["directory"], "");
        }

        let a_b =
            parity_descendants(retained_port, default_port, &fx, &gen, Some("a/b"), None).await;
        let expected_a_b: Vec<&str> = if gen == fx.gen_a {
            vec!["a/b/c", "a/b/d"]
        } else if gen == fx.gen_b {
            vec!["a/b/c", "a/b/e", "a/b/f", "a/b/f/g"]
        } else {
            vec!["a/b/h"]
        };
        let actual_a_b: Vec<&str> = a_b["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect();
        assert_eq!(actual_a_b, expected_a_b, "{gen}");
        assert_eq!(a_b["truncated"], false);
        for alias in [
            "/a/b/", "a/b/", "a//b", "a/./b", "a/x/../b", "a/b/../b", "a/../a/b", "a\\\\b",
        ] {
            let body =
                parity_descendants(retained_port, default_port, &fx, &gen, Some(alias), None).await;
            assert_eq!(body, a_b, "alias {alias:?}");
            assert_eq!(body["directory"], "a/b");
        }
        for (directory, expected) in [
            ("same", vec!["same/common", "same/common/left"]),
            ("same2", vec!["same2/common", "same2/common/right"]),
        ] {
            let body = parity_descendants(
                retained_port,
                default_port,
                &fx,
                &gen,
                Some(directory),
                None,
            )
            .await;
            assert_eq!(
                body["entries"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|entry| entry["path"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                expected,
                "{directory}"
            );
        }

        for (directory, limit, exp_len, exp_trunc, exp_seq) in [
            ("wide20", None, 20usize, false, 21usize),
            ("wide20", Some("1"), 1, true, 2),
            ("wide20", Some("100"), 20, false, 21),
            ("wide100", Some("100"), 100, false, 101),
            ("wide100", Some("20"), 20, true, 21),
            ("wide100", Some("1"), 1, true, 2),
            ("wide101", Some("100"), 100, true, 101),
            ("wide101", Some("20"), 20, true, 21),
            ("wide101", Some("1"), 1, true, 2),
        ] {
            let body = parity_descendants(
                retained_port,
                default_port,
                &fx,
                &gen,
                Some(directory),
                limit,
            )
            .await;
            assert_eq!(
                body["entries"].as_array().unwrap().len(),
                exp_len,
                "{directory} {limit:?}"
            );
            assert_eq!(body["truncated"], exp_trunc, "{directory} {limit:?}");
            assert_eq!(
                body["work"]["sequential_paths_checked"], exp_seq,
                "{directory} {limit:?}"
            );
        }

        for directory in [
            "a/b/c",
            "a/b/d",
            "deep/one/two/three",
            "missing/dir",
            ROOT_FILE,
        ] {
            let body = parity_descendants(
                retained_port,
                default_port,
                &fx,
                &gen,
                Some(directory),
                None,
            )
            .await;
            assert_eq!(body["directory"], directory);
            assert_eq!(body["entries"], json!([]));
            assert_eq!(body["truncated"], false);
        }
        let end_empty = parity_descendants(
            retained_port,
            default_port,
            &fx,
            &gen,
            Some("zzzz_missing"),
            None,
        )
        .await;
        let boundary_empty = parity_descendants(
            retained_port,
            default_port,
            &fx,
            &gen,
            Some("a/zz_missing"),
            None,
        )
        .await;
        assert_eq!(end_empty["work"]["sequential_paths_checked"], 0);
        assert_eq!(boundary_empty["work"]["sequential_paths_checked"], 1);
        assert_eq!(end_empty["entries"], json!([]));
        assert_eq!(boundary_empty["entries"], json!([]));

        let deep = parity_descendants(
            retained_port,
            default_port,
            &fx,
            &gen,
            Some("deep/one"),
            None,
        )
        .await;
        assert_eq!(
            deep["entries"],
            json!([{"path": "deep/one/two"}, {"path": "deep/one/two/three"}])
        );
        for directory in [
            "src/cn 中文",
            "src/space dir",
            "src/literal+plus",
            "src/literal%2Fslash",
            "src/norm/caf\u{e9}",
            "src/norm/cafe\u{301}",
            "src/adj",
            " ",
        ] {
            parity_descendants(
                retained_port,
                default_port,
                &fx,
                &gen,
                Some(directory),
                None,
            )
            .await;
        }
        let adj = parity_descendants(
            retained_port,
            default_port,
            &fx,
            &gen,
            Some("src/adj"),
            None,
        )
        .await;
        let mut expected_adj = [
            "src/adj/use plus".to_string(),
            "src/adj/use plus/sub".to_string(),
            "src/adj/use%2Fslash".to_string(),
            "src/adj/use%2Fslash/sub".to_string(),
            "src/adj/use+%2Fmix".to_string(),
            "src/adj/use+%2Fmix/sub".to_string(),
            "src/adj/use+plus".to_string(),
            "src/adj/use+plus/sub".to_string(),
        ];
        expected_adj.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        assert_eq!(
            adj["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| entry["path"].as_str().unwrap())
                .collect::<Vec<_>>(),
            expected_adj.iter().map(String::as_str).collect::<Vec<_>>()
        );

        // Leading-zero strict limits are accepted and never clamped.
        let long_zero_limit = format!("{}20", "0".repeat(40));
        for (limit_value, expected_limit) in [
            ("0001", 1usize),
            ("0020", 20),
            ("0100", 100),
            (long_zero_limit.as_str(), 20),
        ] {
            let body = parity_descendants(
                retained_port,
                default_port,
                &fx,
                &gen,
                Some("wide101"),
                Some(limit_value),
            )
            .await;
            assert_eq!(body["limit"], expected_limit, "{limit_value}");
            assert_eq!(body["entries"].as_array().unwrap().len(), expected_limit);
            assert_eq!(body["truncated"], true);
        }

        // Raw once-decoded adjacent +/space/%2F paths and double-encoding negatives.
        for (encoded_query, decoded_directory) in [
            ("directory=src%2Fadj%2Fuse%2Bplus", "src/adj/use+plus"),
            ("directory=src%2Fadj%2Fuse+plus", "src/adj/use plus"),
            ("directory=src%2Fadj%2Fuse%252Fslash", "src/adj/use%2Fslash"),
            ("directory=src%2Fadj%2Fuse%2B%252Fmix", "src/adj/use+%2Fmix"),
            ("directory=src%2Fadj%2Fuse%252Bplus", "src/adj/use%2Bplus"),
            ("directory=src%252Fadj", "src%2Fadj"),
        ] {
            let raw_url = format!("{TREE_DESCENDANTS_ROUTE}?snapshot_id={pin}&{encoded_query}");
            let (status, payload, body) = parity_get(retained_port, default_port, &raw_url).await;
            assert_eq!(status, 200, "{raw_url}: {payload}");
            assert_page_shape(&payload);
            assert_eq!(payload["directory"], decoded_directory, "{raw_url}");
            let expected = fx.oracle(&gen, decoded_directory, None);
            assert_eq!(payload, expected, "{raw_url}");
            assert_eq!(body, serde_json::to_vec(&expected).unwrap(), "{raw_url}");
        }

        // ASCII + Unicode raw 4096/4097 UTF-8-byte directory bounds.
        let alias_4096 = alias_prefix(4096);
        assert_eq!(alias_4096.len(), 4096);
        let alias_page = parity_descendants(
            retained_port,
            default_port,
            &fx,
            &gen,
            Some(&alias_4096),
            Some("5"),
        )
        .await;
        assert_eq!(alias_page["directory"], "a/b");
        let alias_4097 = alias_prefix(4097);
        assert_eq!(alias_4097.len(), 4097);
        let (status, error, _) = parity_get(
            retained_port,
            default_port,
            &descendants_url(Some(&gen), Some(&alias_4097), Some("5"), ""),
        )
        .await;
        assert_eq!(status, 400);
        assert_eq!(error["code"], "bad_request");
        let ascii_4096 = "x".repeat(4096);
        let ascii_page = parity_descendants(
            retained_port,
            default_port,
            &fx,
            &gen,
            Some(&ascii_4096),
            Some("1"),
        )
        .await;
        assert_eq!(ascii_page["directory"], ascii_4096);
        assert_eq!(ascii_page["entries"], json!([]));
        let ascii_4097 = "x".repeat(4097);
        let (status, error, _) = parity_get(
            retained_port,
            default_port,
            &descendants_url(Some(&gen), Some(&ascii_4097), Some("1"), ""),
        )
        .await;
        assert_eq!(status, 400);
        assert_eq!(error["code"], "bad_request");
        let unicode_4096 = format!("{}a", "中".repeat(1365));
        assert_eq!(unicode_4096.len(), 4096);
        let unicode_page = parity_descendants(
            retained_port,
            default_port,
            &fx,
            &gen,
            Some(&unicode_4096),
            Some("1"),
        )
        .await;
        assert_eq!(unicode_page["directory"], unicode_4096);
        assert_eq!(unicode_page["entries"], json!([]));
        let unicode_4097 = format!("{}ab", "中".repeat(1365));
        assert_eq!(unicode_4097.len(), 4097);
        let (status, error, _) = parity_get(
            retained_port,
            default_port,
            &descendants_url(Some(&gen), Some(&unicode_4097), Some("1"), ""),
        )
        .await;
        assert_eq!(status, 400);
        assert_eq!(error["code"], "bad_request");

        // Same-generation GET error payloads match the enabled default HTTP server.
        let mut error_queries: Vec<String> = Vec::new();
        for raw_limit in [
            "",
            "0",
            "101",
            "-1",
            "%2B1",
            "+1",
            "1.0",
            "abc",
            "%EF%BC%91",
            "18446744073709551616",
        ] {
            error_queries.push(format!(
                "{TREE_DESCENDANTS_ROUTE}?snapshot_id={pin}&directory=a&limit={raw_limit}"
            ));
        }
        let too_long_directory = "x".repeat(4097);
        for raw_directory in [
            "..",
            "%2E%2E",
            "..%2Fa",
            "a%2F..%2F..",
            "a%00b",
            too_long_directory.as_str(),
        ] {
            error_queries.push(format!(
                "{TREE_DESCENDANTS_ROUTE}?snapshot_id={pin}&directory={raw_directory}"
            ));
        }
        error_queries.extend([
            format!("{TREE_DESCENDANTS_ROUTE}?snapshot_id={pin}&directory=a&unknown=1"),
            format!("{TREE_DESCENDANTS_ROUTE}?snapshot_id={pin}&directory=a&%70ath=a"),
            format!("{TREE_DESCENDANTS_ROUTE}?snapshot_id={pin}&directory=a&directory=b"),
            format!("{TREE_DESCENDANTS_ROUTE}?snapshot_id={pin}&directory=a&%64irectory=a"),
            format!("{TREE_DESCENDANTS_ROUTE}?snapshot_id={pin}&snapshot_id={pin}&directory=a"),
            format!("{TREE_DESCENDANTS_ROUTE}?snapshot_id={pin}&directory=a&limit=1&limit=2"),
            format!("{TREE_DESCENDANTS_ROUTE}?snapshot_id={pin}&directory=%ZZ"),
            format!("{TREE_DESCENDANTS_ROUTE}?snapshot_id={pin}&%ZZ=1"),
            format!("{TREE_DESCENDANTS_ROUTE}?snapshot_id={pin}&directory=%FF"),
            format!("{TREE_DESCENDANTS_ROUTE}?snapshot_id={pin}&%FF=1"),
            format!("{TREE_DESCENDANTS_ROUTE}?snapshot_id={pin}&directory=a&%2564irectory=a"),
            descendants_url(None, Some("a"), None, ""),
            descendants_url(Some(""), Some("a"), None, ""),
        ]);
        for query in &error_queries {
            let (status, error, _) = parity_get(retained_port, default_port, query).await;
            assert_eq!(status, 400, "{query}: {error}");
            assert_error_envelope(status, &error, 400, "bad_request");
        }
    }

    // Raw pin semantics: no trim, missing/empty 400 before capture, wrong pin
    // 409 before invalid limit/directory, extraction/whitelist 400 still first.
    let load_before = service.registry_status().load_attempts_total;
    for (query, (expected_status, expected_code)) in [
        (
            format!("{TREE_DESCENDANTS_ROUTE}?directory=a&limit=0"),
            (400, "bad_request"),
        ),
        (
            format!("{TREE_DESCENDANTS_ROUTE}?snapshot_id=&directory=..&limit=0"),
            (400, "bad_request"),
        ),
        (
            descendants_url(Some("wrong"), Some(".."), Some("0"), ""),
            (409, "snapshot_mismatch"),
        ),
        (
            descendants_url(Some("wrong"), Some("a"), Some("abc"), ""),
            (409, "snapshot_mismatch"),
        ),
        (
            descendants_url(Some("CURRENT"), Some("a"), None, ""),
            (409, "snapshot_mismatch"),
        ),
        (
            descendants_url(Some("..%2Fgen"), Some("a"), None, ""),
            (409, "snapshot_mismatch"),
        ),
        (
            descendants_url(Some(&fx.gen_c), Some("a"), None, ""),
            (409, "snapshot_mismatch"),
        ),
        (
            descendants_url(Some("   "), Some("a"), None, ""),
            (409, "snapshot_mismatch"),
        ),
        (
            descendants_url(Some(&format!("  {}  ", fx.gen_a)), Some("a"), None, ""),
            (409, "snapshot_mismatch"),
        ),
        (
            format!(
                "{TREE_DESCENDANTS_ROUTE}?snapshot_id=%20{}%20&directory=a",
                query_encode(&fx.gen_a)
            ),
            (409, "snapshot_mismatch"),
        ),
        (
            format!(
                "{TREE_DESCENDANTS_ROUTE}?snapshot_id=%2520%2520{}%2520%2520&directory=a",
                fx.gen_a
            ),
            (409, "snapshot_mismatch"),
        ),
        (
            format!("{TREE_DESCENDANTS_ROUTE}?snapshot_id=wrong&directory=a&path=x"),
            (400, "bad_request"),
        ),
        (
            format!("{TREE_DESCENDANTS_ROUTE}?snapshot_id=wrong&directory=a&directory=b"),
            (400, "bad_request"),
        ),
        (
            format!("{TREE_DESCENDANTS_ROUTE}?snapshot_id=wrong&directory=%ZZ"),
            (400, "bad_request"),
        ),
    ] {
        let before = service.admission_stats();
        let _error = assert_tree_error(port, "GET", &query, expected_status, expected_code).await;
        assert_eq!(
            service.admission_stats().executions_started_total,
            before.executions_started_total,
            "{query}"
        );
        assert_eq!(
            service.admission_stats().queue_entries_total,
            before.queue_entries_total,
            "{query}"
        );
    }
    assert_eq!(service.registry_status().load_attempts_total, load_before);
    // Valid pin + extraction/whitelist errors are worker-independent 400s and
    // match the default enabled server; invalid limit/directory run once after pin.
    for query in [
        format!(
            "{TREE_DESCENDANTS_ROUTE}?snapshot_id={}&directory=%ZZ",
            query_encode(&fx.gen_a)
        ),
        format!(
            "{TREE_DESCENDANTS_ROUTE}?snapshot_id={}&directory=a&unknown=1",
            query_encode(&fx.gen_a)
        ),
    ] {
        let error = assert_tree_error(port, "GET", &query, 400, "bad_request").await;
        assert_eq!(error["code"], "bad_request");
    }
    for query in [
        format!(
            "{TREE_DESCENDANTS_ROUTE}?snapshot_id={}&directory=..",
            query_encode(&fx.gen_a)
        ),
        format!(
            "{TREE_DESCENDANTS_ROUTE}?snapshot_id={}&directory=a&limit=0",
            query_encode(&fx.gen_a)
        ),
        format!(
            "{TREE_DESCENDANTS_ROUTE}?snapshot_id={}&directory=a&limit=101",
            query_encode(&fx.gen_a)
        ),
    ] {
        assert_tree_error(port, "GET", &query, 400, "bad_request").await;
    }

    // Switch default A -> B while keeping A resident. Raw padded A pin must
    // NOT trim and is 409 for descendants; the adjacent relationships adapter
    // keeps its existing trim contract and resolves padded A to A.
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let padded_a = format!("  {}  ", fx.gen_a);
    assert_tree_error(
        port,
        "GET",
        &descendants_url(Some(&padded_a), Some("a/b"), None, ""),
        409,
        "snapshot_mismatch",
    )
    .await;
    let rel_url = relationships_url(Some(&padded_a), symbol_a);
    let (rel_status, _rel_headers, rel_payload, _rel_body) = http_json(port, "GET", &rel_url).await;
    assert_eq!(rel_status, 200, "{rel_url}: {rel_payload}");
    assert_eq!(rel_payload["snapshot_id"], fx.gen_a);
    let a_after_switch =
        parity_descendants(port, default_a_port, &fx, &fx.gen_a, Some("a/b"), None).await;
    assert_eq!(a_after_switch["snapshot_id"], fx.gen_a);
    let b_after_switch =
        parity_descendants(port, default_b_port, &fx, &fx.gen_b, Some("a/b"), None).await;
    assert_eq!(b_after_switch["snapshot_id"], fx.gen_b);

    // Explicit HEAD: 405 + Allow: GET + empty body, zero extraction/query/lease/
    // capacity/admission changes; GET afterwards remains byte-identically valid.
    let before_head = service.admission_stats();
    let before_load = service.registry_status().load_attempts_total;
    for head_target in [
        descendants_url(Some(&fx.gen_a), Some("a/b"), None, ""),
        format!("{TREE_DESCENDANTS_ROUTE}?snapshot_id=x&directory=%ZZ&limit=999"),
        descendants_url(None, Some("a/b"), None, ""),
        descendants_url(Some("wrong"), Some(".."), Some("0"), ""),
        descendants_url(Some(&fx.gen_a), Some(&"x".repeat(4097)), Some("1"), ""),
    ] {
        let (status, headers, body) = http_raw(port, "HEAD", &head_target).await;
        assert_eq!(status, 405, "{head_target}");
        assert_eq!(header_value(&headers, "allow"), Some("GET"));
        assert!(body.is_empty(), "{head_target}");
    }
    let after_head = service.admission_stats();
    assert_eq!(
        after_head.executions_started_total,
        before_head.executions_started_total
    );
    assert_eq!(
        after_head.queue_entries_total,
        before_head.queue_entries_total
    );
    assert_eq!(service.registry_status().load_attempts_total, before_load);
    let after_head_page =
        parity_descendants(port, default_a_port, &fx, &fx.gen_a, Some("a/b"), None).await;
    assert_eq!(after_head_page, a_after_switch);
    for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
        let (status, _headers, _body) = http_raw(
            port,
            method,
            &descendants_url(Some(&fx.gen_a), Some("a/b"), None, ""),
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
async fn retained_http_tree_descendants_deadline_constructor_compatibility_and_no_default() {
    let fx = TreeFixture::new();
    let symbol_a = fx.sqlite_symbol_id(&fx.gen_a);
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (normal_port, normal_server) =
        start_router(new_tree_descendants_router(Arc::clone(&service))).await;
    let (zero_port, zero_server) = start_router(new_tree_descendants_router_with_deadline(
        Arc::clone(&service),
        Duration::ZERO,
    ))
    .await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a, true).await;
    let page_url = descendants_url(Some(&fx.gen_a), Some("wide100"), Some("20"), "");
    let (status, payload, body) = parity_get(normal_port, default_a_port, &page_url).await;
    assert_eq!(status, 200, "{payload}");
    assert_page_shape(&payload);
    assert_eq!(payload, fx.oracle(&fx.gen_a, "wide100", Some("20")));
    let (zero_status, zero_payload, zero_body) =
        parity_get(zero_port, default_a_port, &page_url).await;
    assert_eq!(zero_status, 200, "{zero_payload}");
    assert_eq!(zero_payload, payload);
    assert_eq!(zero_body, body);

    let search_url = format!(
        "/api/v1/search?q={}&snapshot_id={}",
        query_encode("root_a"),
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

    let (status, zero_page, _) = parity_get(zero_port, default_a_port, &page_url).await;
    assert_eq!(status, 200, "{zero_page}");
    assert_eq!(zero_page, payload);
    for (url, label) in [
        (
            format!(
                "/api/v1/files?path=a&snapshot_id={}",
                query_encode(&fx.gen_a)
            ),
            "files",
        ),
        (
            format!(
                "/api/v1/symbols?name=root_a&snapshot_id={}",
                query_encode(&fx.gen_a)
            ),
            "symbols",
        ),
        (
            format!(
                "/api/v1/tree?path=a&depth=1&snapshot_id={}",
                query_encode(&fx.gen_a)
            ),
            "tree",
        ),
        (
            format!(
                "/api/v1/include?path={}&line=0&target=x&quoted=true&snapshot_id={}",
                query_encode(AB_C),
                query_encode(&fx.gen_a)
            ),
            "include",
        ),
        (
            format!(
                "/api/v1/file/symbols?path={}&snapshot_id={}",
                query_encode(AB_C),
                query_encode(&fx.gen_a)
            ),
            "file_symbols",
        ),
        (
            format!(
                "/api/v1/xref/spans?path={}&snapshot_id={}",
                query_encode(AB_C),
                query_encode(&fx.gen_a)
            ),
            "xref_spans",
        ),
        (
            relationships_url(Some(&fx.gen_a), symbol_a),
            "relationships",
        ),
    ] {
        let (status, zero_route, _) = parity_get(zero_port, default_a_port, &url).await;
        assert_eq!(status, 200, "{label}: {zero_route}");
    }
    for (label, app) in [
        (
            "old_search_deadline",
            retained_file_xref_history_refs_blame_search_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
        ),
        (
            "old_relationships_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_router_with_deadline(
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

    // No-default service still accepts explicit resident pins and never
    // captures default, cold-loads, or trims raw pins.
    let no_default = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(no_default.pin_generation(&fx.gen_a).unwrap());
    let (no_default_port, no_default_server) =
        start_router(new_tree_descendants_router(Arc::clone(&no_default))).await;
    let load_before = no_default.registry_status().load_attempts_total;
    let missing = assert_tree_error(
        no_default_port,
        "GET",
        &descendants_url(None, Some("a"), None, ""),
        400,
        "bad_request",
    )
    .await;
    assert!(missing["error"].as_str().unwrap().contains("snapshot_id"));
    let empty = assert_tree_error(
        no_default_port,
        "GET",
        &descendants_url(Some(""), Some("a"), None, ""),
        400,
        "bad_request",
    )
    .await;
    assert!(empty["error"].as_str().unwrap().contains("snapshot_id"));
    assert_tree_error(
        no_default_port,
        "GET",
        &descendants_url(Some("   "), Some("a"), None, ""),
        409,
        "snapshot_mismatch",
    )
    .await;
    assert_tree_error(
        no_default_port,
        "GET",
        &descendants_url(Some(&format!("  {}  ", fx.gen_a)), Some("a"), None, ""),
        409,
        "snapshot_mismatch",
    )
    .await;
    let nd_stats = no_default.admission_stats();
    assert_eq!(nd_stats.executions_started_total, 0);
    assert_eq!(nd_stats.queue_entries_total, 0);
    assert_eq!(
        no_default.registry_status().load_attempts_total,
        load_before
    );
    let (status, pinned_payload, pinned_body) =
        parity_get(no_default_port, default_a_port, &page_url).await;
    assert_eq!(status, 200, "{pinned_payload}");
    assert_eq!(pinned_payload, payload);
    assert_eq!(pinned_body, body);
    assert_tree_error(
        no_default_port,
        "GET",
        &descendants_url(Some("gen_unknown"), Some("a"), None, ""),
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
    stop_router(zero_server).await;
    stop_router(normal_server).await;
    stop_router(no_default_server).await;
    stop_router(default_a).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_tree_descendants_queue_saturation_timeout_queued_rst_and_recovery_over_real_tcp(
) {
    let fx = TreeFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 1, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) = start_router(new_tree_descendants_router(Arc::clone(&service))).await;
    let a_url = descendants_url(Some(&fx.gen_a), Some("wide100"), Some("20"), "");
    let b_url = descendants_url(Some(&fx.gen_b), Some("wide100"), Some("20"), "");
    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let holder_started = service.admission_stats().executions_started_total;
    let queued_task = {
        let a_url = a_url.clone();
        tokio::spawn(async move { http_json(port, "GET", &a_url).await })
    };
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "HTTP tree-descendants request queued",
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
    let (queued_status, _headers, queued_payload, queued_body) = queued_task.await.unwrap();
    assert_eq!(queued_status, 200, "{queued_payload}");
    assert_page_shape(&queued_payload);
    assert_eq!(queued_payload["snapshot_id"], fx.gen_a);
    assert_eq!(queued_payload, fx.oracle(&fx.gen_a, "wide100", Some("20")));
    assert!(!queued_body.is_empty());
    assert_eq!(service.status().waiting_queued_requests, 0);
    assert_eq!(
        service.admission_stats().executions_started_total,
        holder_started + 1
    );
    let (status, _headers, b_payload, b_body) = http_json(port, "GET", &b_url).await;
    assert_eq!(status, 200, "{b_payload}");
    assert_page_shape(&b_payload);
    assert_eq!(b_payload["snapshot_id"], fx.gen_b);
    assert_eq!(b_payload, fx.oracle(&fx.gen_b, "wide100", Some("20")));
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
    let (status, _headers, still_b, _) = http_json(port, "GET", &b_url).await;
    assert_eq!(status, 200, "{still_b}");
    assert_eq!(still_b["snapshot_id"], fx.gen_b);
    drop(checkout);
    drop(prepared_a);
    let (status, _headers, recovered_a, _) = http_json(port, "GET", &a_url).await;
    assert_eq!(status, 200, "{recovered_a}");
    assert_eq!(recovered_a["snapshot_id"], fx.gen_a);
    assert_page_shape(&recovered_a);
    expect_tree_queued_rst(&service, port, &a_url, &b_url).await;
    let (status, _headers, after_rst_b, _) = http_json(port, "GET", &b_url).await;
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
    let (timeout_port, timeout_server) = start_router(new_tree_descendants_router_with_deadline(
        Arc::clone(&timeout_service),
        Duration::from_secs(5),
    ))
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
    let (status, _headers, timeout_b, _) = http_json(timeout_port, "GET", &b_url).await;
    assert_eq!(status, 200, "{timeout_b}");
    assert_eq!(timeout_b["snapshot_id"], fx.gen_b);
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(timeout_service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(timeout_server).await;
}

async fn expect_tree_queued_rst(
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
    let (status, _headers, b_payload, _) = http_json(port, "GET", b_url).await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(
        b_payload["snapshot_id"],
        service.registry_status().default_generation.unwrap()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_tree_descendants_body_gate_head_direct_drop_and_rst_ownership_release() {
    let fx = TreeFixture::new();
    let held_url = descendants_url(Some(&fx.gen_a), Some("wide100"), Some("20"), "");
    let b_url = descendants_url(Some(&fx.gen_b), Some("wide100"), Some("20"), "");
    let c_url = descendants_url(Some(&fx.gen_c), Some("wide100"), Some("20"), "");
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let gate = BodyGate::new();
    let app = new_tree_descendants_router(Arc::clone(&service)).layer(
        axum::middleware::from_fn_with_state(gate.clone(), gate_tree_descendants_body_first_frame),
    );
    let (port, server) = start_router(app).await;
    let (normal_status, normal_headers, normal_payload, normal_body) =
        http_json(port, "GET", &held_url).await;
    assert_eq!(normal_status, 200, "{normal_payload}");
    assert_eq!(
        header_value(&normal_headers, "content-type"),
        Some("application/json")
    );
    assert_page_shape(&normal_payload);
    assert_eq!(normal_payload, fx.oracle(&fx.gen_a, "wide100", Some("20")));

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
        .expect("gated tree-descendants response must produce its first body frame");
    let stats = service.admission_stats();
    assert_eq!(stats.in_flight_now, 0);
    assert_eq!(stats.executing_now, 0);
    assert_eq!(stats.available_permits, 1);
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let (status, _headers, b_payload, _) = http_json(port, "GET", &b_url).await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(b_payload["snapshot_id"], fx.gen_b);
    assert_eq!(b_payload, fx.oracle(&fx.gen_b, "wide100", Some("20")));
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
    assert_eq!(head_status, 405);
    assert_eq!(header_value(&head_headers, "allow"), Some("GET"));
    assert!(head_body.is_empty());
    assert_eq!(
        service.admission_stats().executions_started_total,
        admission_before_head.executions_started_total
    );
    assert_eq!(
        service.admission_stats().queue_entries_total,
        admission_before_head.queue_entries_total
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
    .expect("draining gated tree-descendants response must complete")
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
        "A release after gated tree-descendants body drain",
    )
    .await;
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (status, _headers, c_payload, _) = http_json(port, "GET", &c_url).await;
    assert_eq!(status, 200, "{c_payload}");
    assert_eq!(c_payload["snapshot_id"], fx.gen_c);
    assert_page_shape(&c_payload);
    assert_eq!(c_payload, fx.oracle(&fx.gen_c, "wide100", Some("20")));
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
    let direct_app = new_tree_descendants_router_with_deadline(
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
    let (status, _headers, direct_c, _) = http_json(direct_port, "GET", &c_url).await;
    assert_eq!(status, 200, "{direct_c}");
    assert_eq!(direct_c["snapshot_id"], fx.gen_c);
    assert_page_shape(&direct_c);
    assert_eq!(direct_c, fx.oracle(&fx.gen_c, "wide100", Some("20")));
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
    let rst_app = new_tree_descendants_router(Arc::clone(&rst_service)).layer(
        axum::middleware::from_fn_with_state(
            rst_gate.clone(),
            gate_tree_descendants_body_first_frame,
        ),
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
        .expect("round2 gated tree-descendants response must produce first body frame");
    rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after zero-linger client RST at tree-descendants body gate",
    )
    .await;
    drop(rst_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _headers, rst_c, _) = http_json(rst_port, "GET", &c_url).await;
    assert_eq!(status, 200, "{rst_c}");
    assert_eq!(rst_c["snapshot_id"], fx.gen_c);
    assert_page_shape(&rst_c);
    assert_eq!(rst_service.history_stats().active_sessions, 0);
    assert_eq!(rst_service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(rst_server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_tree_descendants_loadable_metadata_noncanonical_keys() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let repo = root.join("repo");
    let index = root.join("index");
    init_repo(&repo);
    let original_paths: Vec<String> = (0..6).map(|i| format!("orig/f{i}.c")).collect();
    for (number, rel) in original_paths.iter().enumerate() {
        write(
            &repo,
            rel,
            &format!("int orig_{number}(void) {{ return {number}; }}\n"),
        );
    }
    commit_all(&repo, "retained tree loader metadata");
    let gen = build_generation(&repo, &index);
    let weird_paths = [
        "weird//double/file.c",
        "weird\\back/file.c",
        "weird/./dot/../norm/file.c",
        "weird/trailing//file.c",
        "中文 空格/../literal+%2F/file.c",
        "opaque\r\nline/file.c",
    ];
    let db = index.join("generations").join(&gen).join("index.sqlite");
    {
        let conn = Connection::open(&db).unwrap();
        for (original, weird) in original_paths.iter().zip(weird_paths.iter()) {
            let changed = conn
                .execute(
                    "UPDATE files SET path=?1, path_key=?1 WHERE path=?2",
                    rusqlite::params![weird, original],
                )
                .unwrap();
            assert_eq!(changed, 1, "{original}");
        }
    }
    let stored: Vec<String> = {
        let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let mut stmt = conn.prepare("SELECT path FROM files ORDER BY id").unwrap();
        stmt.query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(
        stored,
        weird_paths
            .iter()
            .map(|value| value.to_string())
            .collect::<Vec<_>>()
    );
    let dirs = directory_keys_from_stored_paths(&stored);
    for expected_key in [
        "weird",
        "weird/",
        "weird//double",
        "weird\\back",
        "weird/.",
        "weird/./dot",
        "weird/./dot/..",
        "weird/./dot/../norm",
        "weird/trailing",
        "weird/trailing/",
        "中文 空格",
        "中文 空格/..",
        "中文 空格/../literal+%2F",
        "opaque\r\nline",
    ] {
        assert!(
            dirs.iter().any(|key| key == expected_key),
            "{expected_key}: {dirs:?}"
        );
    }
    let current_before = fs::read(index.join("CURRENT")).unwrap();
    let index_before = fingerprint_tree(&index);
    let repo_before = tree_snapshot(&repo);
    let service =
        RetainedService::new(&index, &repo, service_options(1, 4, Duration::from_secs(2))).unwrap();
    drop(service.initialize_default(&gen).unwrap());
    let (port, server) = start_router(new_tree_descendants_router(Arc::clone(&service))).await;
    let (default_port, default_server) = start_default_http(&index, &gen, true).await;
    fs::write(index.join("CURRENT"), b"gen-current-tombstone\n").unwrap();
    for (directory, limit) in [
        (None, Some("100")),
        (Some("weird"), None),
        (Some("weird/./dot/../norm"), None),
        (Some("weird\\back"), None),
        (Some("中文 空格"), None),
        (Some("opaque\r\nline"), None),
    ] {
        let url = descendants_url(Some(&gen), directory, limit, "");
        let (status, payload, body) = parity_get(port, default_port, &url).await;
        assert_eq!(status, 200, "{url}: {payload}");
        assert_page_shape(&payload);
        let expected = oracle_page(&gen, &dirs, directory.unwrap_or(""), limit);
        assert_eq!(payload, expected, "{url}");
        assert_eq!(body, serde_json::to_vec(&expected).unwrap(), "{url}");
    }
    let root_url = descendants_url(Some(&gen), None, Some("100"), "");
    let (_, _, root_payload, _) = http_json(port, "GET", &root_url).await;
    let root_paths: Vec<&str> = root_payload["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    for expected_entry in [
        "weird\\back",
        "weird/",
        "weird//double",
        "weird/./dot/../norm",
        "中文 空格/../literal+%2F",
        "opaque\r\nline",
    ] {
        assert!(
            root_paths.contains(&expected_entry),
            "{expected_entry}: {root_paths:?}"
        );
    }
    assert_eq!(
        root_paths,
        dirs.iter().map(String::as_str).collect::<Vec<_>>()
    );
    let weird_url = descendants_url(Some(&gen), Some("weird"), None, "");
    let (_, _, weird_payload, _) = http_json(port, "GET", &weird_url).await;
    assert_eq!(
        weird_payload["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec![
            "weird/",
            "weird/.",
            "weird/./dot",
            "weird/./dot/..",
            "weird/./dot/../norm",
            "weird//double",
            "weird/trailing",
            "weird/trailing/",
        ]
    );
    let stored_after: Vec<String> = {
        let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let mut stmt = conn.prepare("SELECT path FROM files ORDER BY id").unwrap();
        stmt.query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(stored_after, stored);
    fs::write(index.join("CURRENT"), &current_before).unwrap();
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(fs::read(index.join("CURRENT")).unwrap(), current_before);
    assert_eq!(fingerprint_tree(&index), index_before);
    assert_eq!(tree_snapshot(&repo), repo_before);
    stop_router(server).await;
    stop_router(default_server).await;
}
