//! Retained opt-in fixed-generation HTTP tests for `GET /api/v1/files/prefix` (#219).
//!
//! Explicit 16-route retained constructor over real Git A/B/C path sets and
//! SQLite-captured metadata, independent raw Git tree/SQLite byte-order and
//! keyset/work oracle, same-generation default HTTP byte parity, optional raw
//! snapshot pin / Default selection and stateless legacy cursor behavior,
//! deadline constructor compatibility, real TCP queue/timeout/queued RST/no-idle
//! and deterministic body-gate/HEAD/direct-drop/RST ownership release, plus a
//! loadable 10k/100k-path real HTTP keyset scale fixture.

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
use http_body_util::BodyExt;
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

const PREFIX_ROUTE: &str = "/api/v1/files/prefix";
const ALGORITHM: &str = "sorted_path_prefix_binary_search";
const PINNED_PATH: &str = "src/中文 空格+%2B.c";
const NEIGHBOR_PATH: &str = "src/中文 空格++.c";
const CODE_PATH: &str = "src/code.c";
const NFC_PATH: &str = "src/nfc/caf\u{e9}+%2B name.txt";
const NFD_PATH: &str = "src/nfd/cafe\u{301}+%2B name.txt";
const PLUS_PATH: &str = "src/adj/use+plus.c";
const SPACE_PATH: &str = "src/adj/use space.c";
const PERCENT_PATH: &str = "src/adj/use%2B.c";
const PERCENT_MIX_PATH: &str = "src/adj/h%_+.h";
const CASE_UPPER_PATH: &str = "CaseA/file.c";
const CASE_LOWER_PATH: &str = "caseB/file.c";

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
    git(root, &["config", "user.name", "Retained Prefix Test"]);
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
            if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

fn prefix_url(
    snapshot_id: Option<&str>,
    prefix: Option<&str>,
    limit: Option<&str>,
    cursor: Option<&str>,
    extra: &str,
) -> String {
    let mut params: Vec<String> = Vec::new();
    if let Some(prefix) = prefix {
        params.push(format!("prefix={}", query_encode(prefix)));
    }
    if let Some(snapshot_id) = snapshot_id {
        params.push(format!("snapshot_id={}", query_encode(snapshot_id)));
    }
    if let Some(limit) = limit {
        params.push(format!("limit={limit}"));
    }
    if let Some(cursor) = cursor {
        params.push(format!("cursor={}", query_encode(cursor)));
    }
    let mut url = if params.is_empty() {
        PREFIX_ROUTE.to_string()
    } else {
        format!("{PREFIX_ROUTE}?{}", params.join("&"))
    };
    url.push_str(extra);
    url
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(raw: &str) -> Vec<u8> {
    (0..raw.len() / 2)
        .map(|index| u8::from_str_radix(&raw[index * 2..index * 2 + 2], 16).unwrap())
        .collect()
}

fn encode_cursor(snapshot_id: &str, prefix: &str, last_path: &str) -> String {
    // Match serde_json serialization of FilePrefixCursor declaration order.
    let json = format!(
        "{{\"v\":1,\"snapshot_id\":{},\"prefix\":{},\"last_path\":{}}}",
        serde_json::to_string(snapshot_id).unwrap(),
        serde_json::to_string(prefix).unwrap(),
        serde_json::to_string(last_path).unwrap()
    );
    hex_encode(json.as_bytes())
}

fn cursor_last_path(raw: &str) -> String {
    let bytes = hex_decode(raw);
    let value: Value = serde_json::from_slice(&bytes).expect("cursor JSON");
    value["last_path"].as_str().unwrap().to_string()
}

fn mutate_cursor(raw: &str, mutate: impl FnOnce(&mut Value)) -> String {
    let mut value: Value = serde_json::from_slice(&hex_decode(raw)).unwrap();
    mutate(&mut value);
    hex_encode(&serde_json::to_vec(&value).unwrap())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileRowOracle {
    lang: String,
    size: i64,
    mtime: i64,
}

fn sqlite_meta(index: &Path, generation: &str) -> BTreeMap<String, FileRowOracle> {
    let db = index
        .join("generations")
        .join(generation)
        .join("index.sqlite");
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut stmt = conn
        .prepare("SELECT path, lang, size, mtime FROM files")
        .unwrap();
    let mut out = BTreeMap::new();
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                FileRowOracle {
                    lang: row.get(1)?,
                    size: row.get(2)?,
                    mtime: row.get(3)?,
                },
            ))
        })
        .unwrap();
    for row in rows {
        let (path, meta) = row.unwrap();
        out.insert(path, meta);
    }
    out
}

fn git_tree_paths(repo: &Path, commit: &str) -> Vec<String> {
    let output = Command::new("git")
        .current_dir(repo)
        .args(["ls-tree", "-r", "--name-only", "-z", commit])
        .output()
        .expect("git ls-tree");
    assert!(
        output.status.success(),
        "git ls-tree {commit} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut paths: Vec<String> = output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| String::from_utf8(entry.to_vec()).expect("UTF-8 git path"))
        .collect();
    paths.sort();
    paths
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

fn oracle_page(
    generation: &str,
    paths: &[String],
    meta: &BTreeMap<String, FileRowOracle>,
    prefix: &str,
    limit: usize,
    after: Option<&str>,
) -> Value {
    let mut lo = 0usize;
    let mut hi = paths.len();
    let mut probes = 0usize;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        probes += 1;
        let path = paths[mid].as_str();
        let before = match after {
            Some(last) => path <= last,
            None => path < prefix,
        };
        if before {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let mut entries: Vec<Value> = Vec::new();
    let mut truncated = false;
    let mut sequential = 0usize;
    let mut index = lo;
    while index < paths.len() {
        sequential += 1;
        let path = &paths[index];
        if !path.starts_with(prefix) {
            break;
        }
        if entries.len() == limit {
            truncated = true;
            break;
        }
        let row = meta
            .get(path)
            .unwrap_or_else(|| panic!("missing oracle metadata for {path}"));
        entries.push(json!({
            "path": path,
            "lang": row.lang,
            "size": row.size,
            "mtime": row.mtime,
        }));
        index += 1;
    }
    let entries_returned = entries.len();
    let next_cursor = if truncated {
        let last_path = entries
            .last()
            .and_then(|entry| entry["path"].as_str())
            .expect("truncated page has last path");
        Some(encode_cursor(generation, prefix, last_path))
    } else {
        None
    };
    json!({
        "snapshot_id": generation,
        "prefix": prefix,
        "files": entries,
        "next_cursor": next_cursor,
        "truncated": truncated,
        "complete": !truncated,
        "work": {
            "algorithm": ALGORITHM,
            "binary_search_probes": probes,
            "sequential_paths_checked": sequential,
            "paths_accessed": probes + sequential,
            "entries_returned": entries_returned,
            "metadata_rows_read": 0,
        },
    })
}

struct FilesPrefixFixture {
    _tmp: TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    gen_c: String,
    paths_a: Vec<String>,
    paths_b: Vec<String>,
    paths_c: Vec<String>,
    meta_a: BTreeMap<String, FileRowOracle>,
    meta_b: BTreeMap<String, FileRowOracle>,
    meta_c: BTreeMap<String, FileRowOracle>,
    current_before: Vec<u8>,
    index_baseline: BTreeMap<String, String>,
    repo_baseline: BTreeMap<String, String>,
}

impl FilesPrefixFixture {
    fn write_a(repo: &Path) {
        write_text(
            repo,
            CODE_PATH,
            "int retained_prefix_symbol(int value) { return value; }\n",
        );
        write_text(repo, "a/keep.c", "int a_keep(void) { return 1; }\n");
        write_text(repo, "a/old.c", "int a_old(void) { return 2; }\n");
        write_text(repo, "a/z.c", "int a_z(void) { return 3; }\n");
        write_text(repo, "ab/file.c", "int ab_file(void) { return 4; }\n");
        write_text(repo, "src/alpha.c", "int alpha(void) { return 5; }\n");
        write_text(repo, "src/alphabet.c", "int alphabet(void) { return 6; }\n");
        write_text(
            repo,
            "vendor/src/alpha.c",
            "int vendor_alpha(void) { return 7; }\n",
        );
        write_text(repo, "src/dup.c", "int dup_src(void) { return 8; }\n");
        write_text(
            repo,
            "vendor/src/dup.c",
            "int dup_vendor(void) { return 9; }\n",
        );
        write_text(repo, PINNED_PATH, "pinned A needle\n");
        write_text(repo, NEIGHBOR_PATH, "neighbor A needle\n");
        write_text(repo, NFC_PATH, "nfc prefix A\n");
        write_text(repo, NFD_PATH, "nfd prefix A\n");
        write_text(repo, PLUS_PATH, "plus A\n");
        write_text(repo, SPACE_PATH, "space A\n");
        write_text(repo, PERCENT_PATH, "percent A\n");
        write_text(repo, PERCENT_MIX_PATH, "percent mix A\n");
        write_text(repo, CASE_UPPER_PATH, "case upper A\n");
        write_text(repo, CASE_LOWER_PATH, "case lower A\n");
        write_text(repo, "src/empty.txt", "");
        write_text(repo, "exact1/only.c", "int exact1(void) { return 10; }\n");
        for index in 0..20 {
            write_text(
                repo,
                &format!("exact20/f{index:02}.c"),
                &format!("int e20_{index}(void) {{ return {index}; }}\n"),
            );
        }
        for index in 0..100 {
            write_text(
                repo,
                &format!("exact100/f{index:03}.c"),
                &format!("int e100_{index}(void) {{ return {index}; }}\n"),
            );
        }
        for index in 0..101 {
            write_text(
                repo,
                &format!("many101/f{index:03}.c"),
                &format!("int m101_{index}(void) {{ return {index}; }}\n"),
            );
        }
    }

    fn apply_b(repo: &Path) {
        fs::rename(repo.join("a/old.c"), repo.join("a/new.c")).unwrap();
        write_text(repo, "a/aa.c", "int a_aa_b(void) { return 11; }\n");
        write_text(
            repo,
            "src/alpha.c",
            "int alpha_b_changed_longer(void) { return 12; }\n",
        );
        fs::remove_file(repo.join("src/dup.c")).unwrap();
        write_text(repo, "b_only/file.c", "int b_only(void) { return 13; }\n");
        write_text(
            repo,
            "src/nested/deep/leaf.c",
            "int leaf_b(void) { return 14; }\n",
        );
        write_text(repo, PINNED_PATH, "pinned B changed needle\n");
        write_text(repo, PLUS_PATH, "plus B changed\n");
    }

    fn apply_c(repo: &Path) {
        write_text(repo, "c_only/file.c", "int c_only(void) { return 15; }\n");
        fs::remove_file(repo.join("a/z.c")).unwrap();
        write_text(
            repo,
            "src/alphabet.c",
            "int alphabet_c_changed(void) { return 16; }\n",
        );
        write_text(repo, PINNED_PATH, "pinned C changed longer needle\n");
        write_text(
            repo,
            "src/c_only+caf\u{e9}.c",
            "int c_only_nfc(void) { return 17; }\n",
        );
    }

    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let repo = root.join("repo");
        let index = root.join("index");
        init_repo(&repo);
        Self::write_a(&repo);
        let commit_a = commit_all(&repo, "prefix A");
        let gen_a = build_generation(&repo, &index);
        let manifest_a: Value = serde_json::from_slice(
            &fs::read(index.join("generations").join(&gen_a).join("manifest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest_a["source_revision"]["commit"], commit_a.as_str());
        std::thread::sleep(Duration::from_millis(15));
        Self::apply_b(&repo);
        let commit_b = commit_all(&repo, "prefix B");
        let gen_b = build_generation(&repo, &index);
        let manifest_b: Value = serde_json::from_slice(
            &fs::read(index.join("generations").join(&gen_b).join("manifest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest_b["source_revision"]["commit"], commit_b.as_str());
        assert_ne!(gen_a, gen_b);
        std::thread::sleep(Duration::from_millis(15));
        Self::apply_c(&repo);
        let commit_c = commit_all(&repo, "prefix C");
        let gen_c = build_generation(&repo, &index);
        let manifest_c: Value = serde_json::from_slice(
            &fs::read(index.join("generations").join(&gen_c).join("manifest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest_c["source_revision"]["commit"], commit_c.as_str());
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_a, gen_c);

        let paths_a = git_tree_paths(&repo, &commit_a);
        let paths_b = git_tree_paths(&repo, &commit_b);
        let paths_c = git_tree_paths(&repo, &commit_c);
        let meta_a = sqlite_meta(&index, &gen_a);
        let meta_b = sqlite_meta(&index, &gen_b);
        let meta_c = sqlite_meta(&index, &gen_c);
        assert_eq!(paths_a, meta_a.keys().cloned().collect::<Vec<_>>());
        assert_eq!(paths_b, meta_b.keys().cloned().collect::<Vec<_>>());
        assert_eq!(paths_c, meta_c.keys().cloned().collect::<Vec<_>>());

        // Dirty live worktree/untracked must never change fixed metadata.
        write_text(
            &repo,
            "src/alpha.c",
            "dirty worktree content that is deliberately much longer than captured metadata\n",
        );
        write_text(&repo, "dirty_untracked/file.c", "dirty untracked\n");
        let live_len = fs::metadata(repo.join("src/alpha.c")).unwrap().len() as i64;
        assert_ne!(meta_c["src/alpha.c"].size, live_len);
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
            paths_a,
            paths_b,
            paths_c,
            meta_a,
            meta_b,
            meta_c,
            current_before,
            index_baseline,
            repo_baseline,
        }
    }

    fn paths_for(&self, gen: &str) -> &[String] {
        if gen == self.gen_a {
            &self.paths_a
        } else if gen == self.gen_b {
            &self.paths_b
        } else {
            assert_eq!(gen, self.gen_c);
            &self.paths_c
        }
    }

    fn meta_for(&self, gen: &str) -> &BTreeMap<String, FileRowOracle> {
        if gen == self.gen_a {
            &self.meta_a
        } else if gen == self.gen_b {
            &self.meta_b
        } else {
            assert_eq!(gen, self.gen_c);
            &self.meta_c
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

fn new_prefix_router(service: Arc<RetainedService>) -> axum::Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router(service)
}

fn new_prefix_router_with_deadline(
    service: Arc<RetainedService>,
    deadline: Duration,
) -> axum::Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_router_with_deadline(service, deadline)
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

fn assert_prefix_shape(payload: &Value) {
    let object = payload
        .as_object()
        .unwrap_or_else(|| panic!("prefix payload is not an object: {payload}"));
    let keys: Vec<&str> = object.keys().map(String::as_str).collect();
    let expected: std::collections::BTreeSet<&str> = [
        "snapshot_id",
        "prefix",
        "files",
        "next_cursor",
        "truncated",
        "complete",
        "work",
    ]
    .into_iter()
    .collect();
    assert_eq!(
        keys.into_iter().collect::<std::collections::BTreeSet<_>>(),
        expected,
        "{payload}"
    );
    let files = payload["files"].as_array().unwrap();
    for entry in files {
        let entry_keys: std::collections::BTreeSet<&str> = entry
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            entry_keys,
            ["path", "lang", "size", "mtime"]
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>(),
            "{entry}"
        );
    }
    let truncated = payload["truncated"].as_bool().unwrap();
    assert_eq!(
        payload["complete"].as_bool().unwrap(),
        !truncated,
        "{payload}"
    );
    assert_eq!(payload["next_cursor"].is_string(), truncated, "{payload}");
    let work = payload["work"].as_object().unwrap();
    let work_keys: std::collections::BTreeSet<&str> = work.keys().map(String::as_str).collect();
    assert_eq!(
        work_keys,
        [
            "algorithm",
            "binary_search_probes",
            "sequential_paths_checked",
            "paths_accessed",
            "entries_returned",
            "metadata_rows_read"
        ]
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>(),
        "{payload}"
    );
    assert_eq!(payload["work"]["algorithm"], ALGORITHM, "{payload}");
    assert_eq!(payload["work"]["metadata_rows_read"], 0, "{payload}");
    assert_eq!(
        payload["work"]["paths_accessed"].as_u64().unwrap(),
        payload["work"]["binary_search_probes"].as_u64().unwrap()
            + payload["work"]["sequential_paths_checked"]
                .as_u64()
                .unwrap(),
        "{payload}"
    );
    assert_eq!(
        payload["work"]["entries_returned"].as_u64().unwrap(),
        files.len() as u64,
        "{payload}"
    );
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

#[allow(clippy::too_many_arguments)]
async fn parity_page(
    retained_port: u16,
    default_port: u16,
    fx: &FilesPrefixFixture,
    generation: &str,
    prefix: &str,
    limit_raw: Option<&str>,
    cursor: Option<&str>,
    after: Option<&str>,
    extra: &str,
) -> (Value, Vec<u8>) {
    let url = prefix_url(Some(generation), Some(prefix), limit_raw, cursor, extra);
    let (status, payload, body) = parity_get(retained_port, default_port, &url).await;
    assert_eq!(status, 200, "{url}: {payload}");
    assert_prefix_shape(&payload);
    let limit = parse_oracle_limit(limit_raw);
    let expected = oracle_page(
        generation,
        fx.paths_for(generation),
        fx.meta_for(generation),
        prefix,
        limit,
        after,
    );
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

async fn gate_prefix_body_first_frame(
    AxumState(gate): AxumState<BodyGate>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let gate_this = request.method() == axum::http::Method::GET
        && request.uri().path() == PREFIX_ROUTE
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

async fn oneshot_json(app: axum::Router, uri: &str) -> (u16, Value) {
    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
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
    files_prefix_url: &str,
) -> Vec<(&'static str, String)> {
    let pin = query_encode(generation);
    vec![
        ("files", format!("/api/v1/files?path=src&snapshot_id={pin}")),
        (
            "symbols",
            format!("/api/v1/symbols?name=retained_prefix_symbol&snapshot_id={pin}"),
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
                query_encode(PINNED_PATH)
            ),
        ),
        ("files_prefix", files_prefix_url.to_string()),
    ]
}

async fn expect_prefix_queued_rst(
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
async fn retained_http_files_prefix_fixed_git_abc_oracle_routes_parity_and_queries() {
    let fx = FilesPrefixFixture::new();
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

    let probe_url = prefix_url(Some(&fx.gen_a), Some("a/"), Some("20"), None, "");
    // All twenty-four previous constructors keep their exact path sets
    // (files/prefix still 404).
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
    ] {
        assert_eq!(
            oneshot_status(app, "GET", &probe_url).await,
            StatusCode::NOT_FOUND,
            "{label}"
        );
    }

    // The new constructor mounts all sixteen routes; non-mounted endpoints stay 404.
    let gen_a_pin = query_encode(&fx.gen_a);
    let mounted = vec![
        (
            "file",
            format!(
                "/api/v1/file?path={}&snapshot_id={gen_a_pin}",
                query_encode(PINNED_PATH)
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
            format!("/api/v1/search?q=retained_prefix_symbol&snapshot_id={gen_a_pin}"),
        ),
        (
            "symbols",
            format!("/api/v1/symbols?name=retained_prefix_symbol&snapshot_id={gen_a_pin}"),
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
                query_encode(PINNED_PATH)
            ),
        ),
        (
            "files_prefix",
            prefix_url(Some(&fx.gen_a), Some("a/"), Some("20"), None, ""),
        ),
    ];
    for (label, uri) in &mounted {
        assert_ne!(
            oneshot_status(new_prefix_router(Arc::clone(&service)), "GET", uri).await,
            StatusCode::NOT_FOUND,
            "new constructor route {label} must be mounted"
        );
    }
    assert_eq!(
        oneshot_status(
            new_prefix_router(Arc::clone(&service)),
            "GET",
            "/api/v1/context"
        )
        .await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        oneshot_status(
            new_prefix_router(Arc::clone(&service)),
            "GET",
            "/api/v1/health"
        )
        .await,
        StatusCode::NOT_FOUND
    );

    let (port, server) = start_router(new_prefix_router(Arc::clone(&service))).await;
    let (c_port, c_server) = start_router(new_prefix_router(Arc::clone(&c_service))).await;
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
        let retained_port = port_for(&gen);
        let default_port = default_for(&gen);
        let pin = query_encode(&gen);

        for prefix in [
            PINNED_PATH,
            "src/中文 ",
            "src/nfc/",
            "src/nfd/",
            "src/adj/",
            "src/adj/use+",
            "src/adj/use ",
            "src/adj/use%",
            "src/adj/h%_",
            "Case",
            "case",
            "CaseA/",
            "caseB/",
            "a",
            "a/",
            "ab/",
            "src/al",
            "src/alpha.c",
            "vendor/src/alpha.c",
            "src/empty.txt",
            "absent/prefix",
        ] {
            let (payload, _) = parity_page(
                retained_port,
                default_port,
                &fx,
                &gen,
                prefix,
                Some("20"),
                None,
                None,
                "",
            )
            .await;
            assert_eq!(payload["prefix"], prefix, "{gen} {prefix}");
        }

        // K/K+1, default/1/20/100 boundaries and terminal cursor nullability.
        for (prefix, limit, entries, truncated) in [
            ("exact1/", None, 1usize, false),
            ("exact1/", Some("1"), 1, false),
            ("exact20/", None, 20, false),
            ("exact20/", Some("20"), 20, false),
            ("exact20/", Some("1"), 1, true),
            ("exact100/", Some("100"), 100, false),
            ("exact100/", Some("20"), 20, true),
            ("exact100/", Some("000100"), 100, false),
            ("many101/", Some("100"), 100, true),
            ("many101/", Some("1"), 1, true),
            ("many101/", None, 20, true),
            ("absent/prefix", Some("1"), 0, false),
            ("src/empty.txt", Some("1"), 1, false),
        ] {
            let (payload, _) = parity_page(
                retained_port,
                default_port,
                &fx,
                &gen,
                prefix,
                limit,
                None,
                None,
                "",
            )
            .await;
            assert_eq!(
                payload["files"].as_array().unwrap().len(),
                entries,
                "{gen} {prefix} limit={limit:?}: {payload}"
            );
            assert_eq!(payload["truncated"], truncated, "{gen} {prefix}");
            assert_eq!(payload["complete"], !truncated, "{gen} {prefix}");
            if truncated {
                assert!(payload["next_cursor"].is_string(), "{gen} {prefix}");
            } else {
                assert!(payload["next_cursor"].is_null(), "{gen} {prefix}");
            }
        }

        // Full cursor traversal: no duplicates/loss, exact cursor oracle each page.
        let mut cursor: Option<String> = None;
        let mut collected: Vec<String> = Vec::new();
        let mut pages = 0usize;
        loop {
            let after = cursor.as_deref().map(cursor_last_path);
            let (payload, _) = parity_page(
                retained_port,
                default_port,
                &fx,
                &gen,
                "a/",
                Some("1"),
                cursor.as_deref(),
                after.as_deref(),
                "",
            )
            .await;
            collected.extend(
                payload["files"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|entry| entry["path"].as_str().unwrap().to_string()),
            );
            cursor = payload["next_cursor"].as_str().map(str::to_string);
            pages += 1;
            assert!(pages < 20, "files prefix cursor did not terminate");
            if cursor.is_none() {
                break;
            }
        }
        let expected_a_paths: Vec<String> = fx
            .paths_for(&gen)
            .iter()
            .filter(|path| path.starts_with("a/"))
            .cloned()
            .collect();
        assert_eq!(collected, expected_a_paths, "{gen}");
        assert_eq!(pages, expected_a_paths.len());

        // Empty prefix traverses every path in byte order with limit=100.
        let mut cursor: Option<String> = None;
        let mut all_collected: Vec<String> = Vec::new();
        let mut pages = 0usize;
        loop {
            let after = cursor.as_deref().map(cursor_last_path);
            let (payload, _) = parity_page(
                retained_port,
                default_port,
                &fx,
                &gen,
                "",
                Some("100"),
                cursor.as_deref(),
                after.as_deref(),
                "",
            )
            .await;
            all_collected.extend(
                payload["files"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|entry| entry["path"].as_str().unwrap().to_string()),
            );
            cursor = payload["next_cursor"].as_str().map(str::to_string);
            pages += 1;
            assert!(pages < 20, "empty prefix cursor did not terminate");
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(all_collected, fx.paths_for(&gen), "{gen}");
        assert_eq!(pages, fx.paths_for(&gen).len().div_ceil(100), "{gen}");

        // Raw once-decoded adjacent +/space/%2B and double-encoded negative controls.
        for (raw_prefix, decoded_prefix, expected_count) in [
            ("src%2Fadj%2Fuse%2Bplus.c", PLUS_PATH, 1usize),
            ("src%2Fadj%2Fuse+space.c", SPACE_PATH, 1),
            ("src%2Fadj%2Fuse%252B.c", PERCENT_PATH, 1),
            (
                "src%2F%E4%B8%AD%E6%96%87+%E7%A9%BA%E6%A0%BC%2B%252B.c",
                PINNED_PATH,
                1,
            ),
            (
                "src%252Fadj%252Fuse%252Bplus.c",
                "src%2Fadj%2Fuse%2Bplus.c",
                0,
            ),
        ] {
            let raw_url = format!("{PREFIX_ROUTE}?prefix={raw_prefix}&snapshot_id={pin}&limit=20");
            let (status, payload, body) = parity_get(retained_port, default_port, &raw_url).await;
            assert_eq!(status, 200, "{gen} {raw_url}: {payload}");
            assert_prefix_shape(&payload);
            assert_eq!(payload["prefix"], decoded_prefix, "{gen} {raw_url}");
            let expected = oracle_page(
                &gen,
                fx.paths_for(&gen),
                fx.meta_for(&gen),
                decoded_prefix,
                20,
                None,
            );
            assert_eq!(payload, expected, "{gen} {raw_url}");
            assert_eq!(body, serde_json::to_vec(&expected).unwrap());
            assert_eq!(
                payload["files"].as_array().unwrap().len(),
                expected_count,
                "{gen} {raw_url}"
            );
        }

        // Unicode NFC/NFD literal prefixes stay distinct; flipped spelling is absent.
        let (nfc_payload, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            NFC_PATH,
            None,
            None,
            None,
            "",
        )
        .await;
        assert_eq!(nfc_payload["files"].as_array().unwrap().len(), 1);
        let (nfd_payload, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            NFD_PATH,
            None,
            None,
            None,
            "",
        )
        .await;
        assert_eq!(nfd_payload["files"].as_array().unwrap().len(), 1);
        for flipped in [
            NFC_PATH.replace("caf\u{e9}", "cafe\u{301}"),
            NFD_PATH.replace("cafe\u{301}", "caf\u{e9}"),
        ] {
            let (payload, _) = parity_page(
                retained_port,
                default_port,
                &fx,
                &gen,
                &flipped,
                None,
                None,
                None,
                "",
            )
            .await;
            assert_eq!(
                payload["files"].as_array().unwrap().len(),
                0,
                "{gen} {flipped}"
            );
        }

        // 4096/4097 UTF-8 byte prefix bounds, ASCII and multi-byte.
        let ascii_4096 = "x".repeat(4096);
        let ascii_4097 = "x".repeat(4097);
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
                None,
                None,
                "",
            )
            .await;
            assert_eq!(payload["files"].as_array().unwrap().len(), 0);
            assert_eq!(payload["complete"], true);
        }
        for prefix in [ascii_4097.as_str(), unicode_4097.as_str()] {
            let url = prefix_url(Some(&gen), Some(prefix), Some("20"), None, "");
            let (status, payload, _) = parity_get(retained_port, default_port, &url).await;
            assert_eq!(status, 400, "{gen} {url}: {payload}");
            assert_error_envelope(status, &payload, 400, "bad_request");
        }

        // Query extraction, duplicate/unknown handling, limits and same-gen error parity.
        for (bad_url, expected_code) in [
            (format!("{PREFIX_ROUTE}?snapshot_id={pin}"), "bad_request"),
            (
                format!("{PREFIX_ROUTE}?prefix=a/&snapshot_id={pin}&limit=0"),
                "bad_request",
            ),
            (
                format!("{PREFIX_ROUTE}?prefix=a/&snapshot_id={pin}&limit=101"),
                "bad_request",
            ),
            (
                format!("{PREFIX_ROUTE}?prefix=a/&snapshot_id={pin}&limit=abc"),
                "bad_request",
            ),
            (
                format!("{PREFIX_ROUTE}?prefix=a/&snapshot_id={pin}&limit=-1"),
                "bad_request",
            ),
            (
                format!("{PREFIX_ROUTE}?prefix=a/&snapshot_id={pin}&limit=1.0"),
                "bad_request",
            ),
            (
                format!("{PREFIX_ROUTE}?prefix=a/&snapshot_id={pin}&limit="),
                "bad_request",
            ),
            (
                format!("{PREFIX_ROUTE}?prefix=a/&snapshot_id={pin}&limit=18446744073709551616"),
                "bad_request",
            ),
            (
                format!("{PREFIX_ROUTE}?prefix=a/&snapshot_id={pin}&limit=0101"),
                "bad_request",
            ),
            (
                format!("{PREFIX_ROUTE}?prefix=a/&prefix=b/&snapshot_id={pin}"),
                "bad_request",
            ),
            (
                format!("{PREFIX_ROUTE}?prefix=a/&snapshot_id={gen_a_pin}&snapshot_id={gen_a_pin}"),
                "bad_request",
            ),
            (
                format!("{PREFIX_ROUTE}?prefix=a/&snapshot_id={pin}&limit=10&limit=20"),
                "bad_request",
            ),
            (
                format!("{PREFIX_ROUTE}?prefix=a/&snapshot_id={pin}&cursor=zz"),
                "invalid_cursor",
            ),
            (
                format!("{PREFIX_ROUTE}?prefix=a/&snapshot_id={pin}&cursor=zz&cursor=yy"),
                "bad_request",
            ),
        ] {
            let (status, payload, _) = parity_get(retained_port, default_port, &bad_url).await;
            assert_eq!(status, 400, "{gen} {bad_url}: {payload}");
            assert_error_envelope(status, &payload, 400, expected_code);
        }
        // Leading-zero valid limit normalizes in behavior; unknown params ignored.
        for (limit_raw, expected_limit) in [("0001", 1usize), ("0020", 20)] {
            let (payload, _) = parity_page(
                retained_port,
                default_port,
                &fx,
                &gen,
                "many101/",
                Some(limit_raw),
                None,
                None,
                "&future=1",
            )
            .await;
            assert_eq!(payload["files"].as_array().unwrap().len(), expected_limit);
        }
        let unknown_url = format!("{PREFIX_ROUTE}?prefix=a/&snapshot_id={pin}&future=1");
        let (status, unknown_payload, _) =
            parity_get(retained_port, default_port, &unknown_url).await;
        assert_eq!(status, 200, "{gen} {unknown_payload}");

        // GET/HEAD default parity; other methods 405.
        let target = prefix_url(Some(&gen), Some("a/"), Some("20"), None, "");
        let (head_status, head_headers, head_body) =
            parity_raw(retained_port, default_port, "HEAD", &target).await;
        assert_eq!(head_status, 200, "{gen}");
        assert_eq!(
            header_value(&head_headers, "content-type"),
            Some("application/json")
        );
        assert!(head_body.is_empty(), "{gen}");
        let (get_status, get_payload, get_body) =
            parity_get(retained_port, default_port, &target).await;
        assert_eq!(get_status, 200, "{gen} {get_payload}");
        assert_eq!(
            header_value(&head_headers, "content-length"),
            Some(get_body.len().to_string().as_str()),
            "{gen}"
        );
        for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
            let (status, _headers, _body) =
                parity_raw(retained_port, default_port, method, &target).await;
            assert_eq!(status, 405, "{gen} {method}");
        }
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
async fn retained_http_files_prefix_pin_default_selection_cursor_and_no_default() {
    let fx = FilesPrefixFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) = start_router(new_prefix_router(Arc::clone(&service))).await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let (default_b_port, default_b) = start_default_http(&fx.index, &fx.gen_b).await;
    let (first, _) = parity_page(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        "a/",
        Some("1"),
        None,
        None,
        "",
    )
    .await;
    let first_cursor = first["next_cursor"].as_str().unwrap().to_string();
    assert_eq!(first_cursor, encode_cursor(&fx.gen_a, "a/", "a/keep.c"));

    // Stateless valid cursor binds only snapshot/prefix/last_path; forged
    // last_path between real paths seeks by existing upper_bound semantics.
    let forged = encode_cursor(&fx.gen_a, "a/", "a/kz");
    let forged_url = prefix_url(Some(&fx.gen_a), Some("a/"), Some("1"), Some(&forged), "");
    let (status, forged_payload, forged_body) = parity_get(port, default_a_port, &forged_url).await;
    assert_eq!(status, 200, "{forged_payload}");
    let forged_expected = oracle_page(
        &fx.gen_a,
        fx.paths_for(&fx.gen_a),
        fx.meta_for(&fx.gen_a),
        "a/",
        1,
        Some("a/kz"),
    );
    assert_eq!(forged_payload, forged_expected);
    assert_eq!(forged_body, serde_json::to_vec(&forged_expected).unwrap());
    assert_eq!(
        forged_payload["files"][0]["path"], "a/old.c",
        "{forged_payload}"
    );

    // Invalid cursor forms are typed 400 and byte-equal to same-gen default HTTP.
    let too_long_cursor = "a".repeat(32 * 1024 + 1);
    let bad_cursors: Vec<(String, &str)> = vec![
        ("".to_string(), "invalid_cursor"),
        ("zz".to_string(), "invalid_cursor"),
        ("abc".to_string(), "invalid_cursor"),
        ("deadbeef".to_string(), "invalid_cursor"),
        (too_long_cursor, "invalid_cursor"),
        (
            mutate_cursor(&first_cursor, |value| value["v"] = json!(999)),
            "unsupported_cursor_version",
        ),
        (
            mutate_cursor(&first_cursor, |value| value["extra"] = json!(1)),
            "invalid_cursor",
        ),
        (
            mutate_cursor(&first_cursor, |value| {
                value["last_path"] = json!("b/keep.c")
            }),
            "invalid_cursor",
        ),
        (
            mutate_cursor(&first_cursor, |value| value["last_path"] = json!("")),
            "invalid_cursor",
        ),
        (
            mutate_cursor(&first_cursor, |value| value["snapshot_id"] = json!("")),
            "invalid_cursor",
        ),
        (
            mutate_cursor(&first_cursor, |value| {
                value.as_object_mut().unwrap().remove("last_path");
            }),
            "invalid_cursor",
        ),
    ];
    for (bad, expected_code) in bad_cursors {
        let url = prefix_url(Some(&fx.gen_a), Some("a/"), Some("1"), Some(&bad), "");
        if bad.len() > 16 * 1024 {
            let (status, payload) =
                oneshot_json(new_prefix_router(Arc::clone(&service)), &url).await;
            assert_eq!(status, 400, "{bad:?}: {payload}");
            assert_error_envelope(status, &payload, 400, expected_code);
        } else {
            let (status, payload, _) = parity_get(port, default_a_port, &url).await;
            assert_eq!(status, 400, "{bad:?}: {payload}");
            assert_error_envelope(status, &payload, 400, expected_code);
        }
    }
    let version_url = prefix_url(
        Some(&fx.gen_a),
        Some("a/"),
        Some("1"),
        Some(&mutate_cursor(&first_cursor, |value| {
            value["v"] = json!(999)
        })),
        "",
    );
    let (status, version_payload, _) = parity_get(port, default_a_port, &version_url).await;
    assert_eq!(status, 400, "{version_payload}");
    assert_error_envelope(status, &version_payload, 400, "unsupported_cursor_version");

    // Same pin wrong prefix -> 409 cursor_prefix_mismatch.
    let prefix_mismatch_url = prefix_url(
        Some(&fx.gen_a),
        Some("ab/"),
        Some("1"),
        Some(&first_cursor),
        "",
    );
    let (status, prefix_mismatch, _) = parity_get(port, default_a_port, &prefix_mismatch_url).await;
    assert_eq!(status, 409, "{prefix_mismatch}");
    assert_error_envelope(status, &prefix_mismatch, 409, "cursor_prefix_mismatch");

    // Extraction occurs before selector: wrong pin + missing/duplicate/bad
    // limit is 400; valid query wrong pin 409; nonresident pin fails before
    // business validation with zero admission/load.
    let load_before = service.registry_status().load_attempts_total;
    let admission_before = service.admission_stats();
    for url in [
        format!("{PREFIX_ROUTE}?snapshot_id=wrong"),
        format!("{PREFIX_ROUTE}?prefix=a/&prefix=b/&snapshot_id=wrong"),
        format!("{PREFIX_ROUTE}?prefix=a/&snapshot_id=wrong&limit=abc"),
    ] {
        let (status, payload, _) = parity_get(port, default_a_port, &url).await;
        assert_eq!(status, 400, "{url}: {payload}");
        assert_error_envelope(status, &payload, 400, "bad_request");
    }
    for url in [
        prefix_url(Some("wrong"), Some("a/"), Some("0"), None, ""),
        prefix_url(Some("wrong"), Some("a/"), Some("101"), None, ""),
        prefix_url(Some("wrong"), Some(&"x".repeat(4097)), Some("20"), None, ""),
        prefix_url(Some("wrong"), Some("a/"), Some("1"), Some("zz"), ""),
        prefix_url(Some(&fx.gen_c), Some("a/"), Some("0"), None, ""),
        prefix_url(
            Some(&fx.gen_c),
            Some(&fixture_long_prefix()),
            Some("20"),
            None,
            "",
        ),
        prefix_url(
            Some(&fx.gen_c),
            Some("a/"),
            Some("1"),
            Some(&first_cursor),
            "",
        ),
    ] {
        let error = assert_typed_error(port, "GET", &url, 409, "snapshot_mismatch").await;
        assert!(error.get("files").is_none(), "{url}: {error}");
    }
    for pinned in [
        format!("{PREFIX_ROUTE}?prefix=a/&snapshot_id="),
        format!("{PREFIX_ROUTE}?prefix=a/&snapshot_id=%20%20"),
        format!("{PREFIX_ROUTE}?prefix=a/&snapshot_id=%20{}%20", fx.gen_a),
        format!("{PREFIX_ROUTE}?prefix=a/&snapshot_id=CURRENT"),
        format!("{PREFIX_ROUTE}?prefix=a/&snapshot_id=unknown"),
    ] {
        assert_typed_error(port, "GET", &pinned, 409, "snapshot_mismatch").await;
    }
    let admission_after = service.admission_stats();
    assert_eq!(
        admission_after.executions_started_total,
        admission_before.executions_started_total
    );
    assert_eq!(
        admission_after.queue_entries_total,
        admission_before.queue_entries_total
    );
    assert_eq!(service.registry_status().load_attempts_total, load_before);

    // Default A, then A -> B while both remain resident.
    let (default_none, _) = parity_page(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        "a/",
        Some("1"),
        Some(&first_cursor),
        Some("a/keep.c"),
        "",
    )
    .await;
    assert_eq!(default_none["snapshot_id"], fx.gen_a);
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let old_cursor_none = prefix_url(None, Some("a/"), Some("1"), Some(&first_cursor), "");
    let (status, old_cursor_error, _) = parity_get(port, default_b_port, &old_cursor_none).await;
    assert_eq!(status, 409, "{old_cursor_error}");
    assert_error_envelope(status, &old_cursor_error, 409, "snapshot_mismatch");
    let (b_none, _) = parity_page(
        port,
        default_b_port,
        &fx,
        &fx.gen_b,
        "a/",
        Some("20"),
        None,
        None,
        "",
    )
    .await;
    assert_eq!(b_none["snapshot_id"], fx.gen_b);
    let (a_after_switch, _) = parity_page(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        "a/",
        Some("1"),
        Some(&first_cursor),
        Some("a/keep.c"),
        "",
    )
    .await;
    assert_eq!(a_after_switch["snapshot_id"], fx.gen_a);
    assert_eq!(a_after_switch["files"][0]["path"], "a/old.c");
    let (status, b_cursor_error, _) = parity_get(
        port,
        default_b_port,
        &prefix_url(
            Some(&fx.gen_b),
            Some("a/"),
            Some("1"),
            Some(&first_cursor),
            "",
        ),
    )
    .await;
    assert_eq!(status, 409, "{b_cursor_error}");
    assert_error_envelope(status, &b_cursor_error, 409, "snapshot_mismatch");
    let (status, a_with_b_pin, _) = parity_get(
        port,
        default_b_port,
        &prefix_url(
            Some(&fx.gen_b),
            Some("a/"),
            Some("1"),
            Some(&first_cursor),
            "",
        ),
    )
    .await;
    assert_eq!(status, 409, "{a_with_b_pin}");

    // Release resident A: nonresident explicit A fails without cold-load; None
    // still serves B; re-pin A resumes exact cursor continuation.
    assert!(service.release_resident(&fx.gen_a).unwrap());
    let load_before_release = service.registry_status().load_attempts_total;
    let admission_before_release = service.admission_stats();
    for url in [
        prefix_url(
            Some(&fx.gen_a),
            Some("a/"),
            Some("1"),
            Some(&first_cursor),
            "",
        ),
        prefix_url(Some(&fx.gen_a), Some("a/"), Some("20"), None, ""),
    ] {
        assert_typed_error(port, "GET", &url, 409, "snapshot_mismatch").await;
    }
    assert_eq!(
        service.admission_stats().executions_started_total,
        admission_before_release.executions_started_total
    );
    assert_eq!(
        service.admission_stats().queue_entries_total,
        admission_before_release.queue_entries_total
    );
    assert_eq!(
        service.registry_status().load_attempts_total,
        load_before_release
    );
    let (b_after_release, _) = parity_page(
        port,
        default_b_port,
        &fx,
        &fx.gen_b,
        "a/",
        Some("20"),
        None,
        None,
        "",
    )
    .await;
    assert_eq!(b_after_release["snapshot_id"], fx.gen_b);
    drop(service.pin_generation(&fx.gen_a).unwrap());
    let (a_resumed, _) = parity_page(
        port,
        default_a_port,
        &fx,
        &fx.gen_a,
        "a/",
        Some("1"),
        Some(&first_cursor),
        Some("a/keep.c"),
        "",
    )
    .await;
    assert_eq!(a_resumed["snapshot_id"], fx.gen_a);
    assert_eq!(a_resumed["files"][0]["path"], "a/old.c");

    // No-default service: None never secretly selects resident A or captures
    // a default; explicit A still serves; invalid pins reject before admission.
    let no_default = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(no_default.pin_generation(&fx.gen_a).unwrap());
    let (nd_port, nd_server) = start_router(new_prefix_router(Arc::clone(&no_default))).await;
    let nd_load_before = no_default.registry_status().load_attempts_total;
    let no_pin_url = prefix_url(None, Some("a/"), Some("20"), None, "");
    let (status, headers, error, _) = http_json(nd_port, "GET", &no_pin_url).await;
    assert_error_envelope(status, &error, 503, "busy");
    assert_eq!(header_value(&headers, "retry-after"), Some("1"));
    assert!(error["error"]
        .as_str()
        .unwrap()
        .contains("default generation"));
    assert_eq!(no_default.admission_stats().executions_started_total, 0);
    assert_eq!(no_default.admission_stats().queue_entries_total, 0);
    assert_eq!(
        no_default.registry_status().load_attempts_total,
        nd_load_before
    );
    assert_eq!(no_default.registry_status().default_generation, None);
    for url in [
        prefix_url(Some(""), Some("a/"), Some("20"), None, ""),
        prefix_url(Some("   "), Some("a/"), Some("20"), None, ""),
        prefix_url(
            Some(&format!("  {}  ", fx.gen_a)),
            Some("a/"),
            Some("20"),
            None,
            "",
        ),
        prefix_url(Some("unknown"), Some("a/"), Some("20"), None, ""),
    ] {
        assert_typed_error(nd_port, "GET", &url, 409, "snapshot_mismatch").await;
    }
    assert_eq!(no_default.admission_stats().executions_started_total, 0);
    assert_eq!(
        no_default.registry_status().load_attempts_total,
        nd_load_before
    );
    let (status, nd_page, nd_body) = parity_get(
        nd_port,
        default_a_port,
        &prefix_url(Some(&fx.gen_a), Some("a/"), Some("20"), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{nd_page}");
    let expected = oracle_page(
        &fx.gen_a,
        fx.paths_for(&fx.gen_a),
        fx.meta_for(&fx.gen_a),
        "a/",
        20,
        None,
    );
    assert_eq!(nd_page, expected);
    assert_eq!(nd_body, serde_json::to_vec(&expected).unwrap());
    assert_eq!(no_default.registry_status().default_generation, None);
    assert_eq!(
        no_default.registry_status().load_attempts_total,
        nd_load_before
    );
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(no_default.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(nd_server).await;
    stop_router(default_a).await;
    stop_router(default_b).await;
}

fn fixture_long_prefix() -> String {
    "x".repeat(4097)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_files_prefix_deadline_constructor_compatibility() {
    let fx = FilesPrefixFixture::new();
    let symbol_a = sqlite_symbol_id(&fx.index, &fx.gen_a);
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (normal_port, normal_server) = start_router(new_prefix_router(Arc::clone(&service))).await;
    let (zero_port, zero_server) = start_router(new_prefix_router_with_deadline(
        Arc::clone(&service),
        Duration::ZERO,
    ))
    .await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let page_url = prefix_url(Some(&fx.gen_a), Some("a/"), Some("20"), None, "");
    let (status, payload, body) = parity_get(normal_port, default_a_port, &page_url).await;
    assert_eq!(status, 200, "{payload}");
    assert_prefix_shape(&payload);
    let expected = oracle_page(
        &fx.gen_a,
        fx.paths_for(&fx.gen_a),
        fx.meta_for(&fx.gen_a),
        "a/",
        20,
        None,
    );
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
        query_encode("retained_prefix_symbol"),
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
    ] {
        assert_eq!(
            oneshot_status(app, "GET", &page_url).await,
            StatusCode::NOT_FOUND,
            "{label}"
        );
    }
    assert_eq!(service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(normal_server).await;
    stop_router(zero_server).await;
    stop_router(default_a).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_files_prefix_queue_saturation_timeout_queued_rst_and_recovery_over_real_tcp()
{
    let fx = FilesPrefixFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 1, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) = start_router(new_prefix_router(Arc::clone(&service))).await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let a_url = prefix_url(Some(&fx.gen_a), Some("a/"), Some("20"), None, "");
    let b_url = prefix_url(Some(&fx.gen_b), Some("a/"), Some("20"), None, "");
    let invalid_limit_url = prefix_url(Some(&fx.gen_a), Some("a/"), Some("0"), None, "");
    let invalid_prefix_url = prefix_url(
        Some(&fx.gen_a),
        Some(&"x".repeat(4097)),
        Some("20"),
        None,
        "",
    );
    let invalid_cursor_url = prefix_url(
        Some(&fx.gen_a),
        Some("a/"),
        Some("20"),
        Some("deadbeef"),
        "",
    );
    let nonresident_c_invalid_url = prefix_url(Some(&fx.gen_c), Some("a/"), Some("0"), None, "");
    let missing_prefix_url = format!("{PREFIX_ROUTE}?snapshot_id={}", query_encode(&fx.gen_a));
    let bad_limit_extraction_url = format!(
        "{PREFIX_ROUTE}?snapshot_id={}&prefix=a/&limit=abc",
        query_encode(&fx.gen_a)
    );
    let duplicate_prefix_url = format!(
        "{PREFIX_ROUTE}?snapshot_id={}&prefix=a/&prefix=b/",
        query_encode(&fx.gen_a)
    );

    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let holder_started = service.admission_stats().executions_started_total;
    let holder_queue = service.admission_stats().queue_entries_total;
    // Extraction/selector failures never queue while the sole worker is held.
    for (url, expected_status, expected_code) in [
        (&missing_prefix_url, 400, "bad_request"),
        (&bad_limit_extraction_url, 400, "bad_request"),
        (&duplicate_prefix_url, 400, "bad_request"),
        (&nonresident_c_invalid_url, 409, "snapshot_mismatch"),
        (
            &prefix_url(Some("   "), Some("a/"), Some("0"), None, ""),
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

    // Resident invalid business input is validated in the shared handler after
    // admission: it genuinely queues behind the held worker.
    let invalid_cases = [
        (&invalid_limit_url, "bad_request"),
        (&invalid_prefix_url, "bad_request"),
        (&invalid_cursor_url, "invalid_cursor"),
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
    assert_prefix_shape(&queued_payload);
    assert_eq!(queued_payload["snapshot_id"], fx.gen_a);
    let expected_a = oracle_page(
        &fx.gen_a,
        fx.paths_for(&fx.gen_a),
        fx.meta_for(&fx.gen_a),
        "a/",
        20,
        None,
    );
    assert_eq!(queued_payload, expected_a);
    assert!(!queued_body.is_empty());

    // Explicit resident A invalid inputs return typed 400 after release and
    // byte-parity with same-generation default HTTP.
    for (url, expected_code) in [
        (&invalid_limit_url, "bad_request"),
        (&invalid_prefix_url, "bad_request"),
        (&invalid_cursor_url, "invalid_cursor"),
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

    expect_prefix_queued_rst(&service, port, &a_url, &b_url).await;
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
    let (timeout_port, timeout_server) = start_router(new_prefix_router_with_deadline(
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
async fn retained_http_files_prefix_body_gate_head_direct_drop_and_rst_ownership_release() {
    let fx = FilesPrefixFixture::new();
    let held_url = prefix_url(Some(&fx.gen_a), Some("a/"), Some("20"), None, "");
    let b_url = prefix_url(Some(&fx.gen_b), Some("a/"), Some("20"), None, "");
    let c_url = prefix_url(Some(&fx.gen_c), Some("a/"), Some("20"), None, "");
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let gate = BodyGate::new();
    let app = new_prefix_router(Arc::clone(&service)).layer(axum::middleware::from_fn_with_state(
        gate.clone(),
        gate_prefix_body_first_frame,
    ));
    let (port, server) = start_router(app).await;
    let (normal_status, normal_headers, normal_payload, normal_body) =
        http_json(port, "GET", &held_url).await;
    assert_eq!(normal_status, 200, "{normal_payload}");
    assert_eq!(
        header_value(&normal_headers, "content-type"),
        Some("application/json")
    );
    assert_prefix_shape(&normal_payload);
    let expected_a = oracle_page(
        &fx.gen_a,
        fx.paths_for(&fx.gen_a),
        fx.meta_for(&fx.gen_a),
        "a/",
        20,
        None,
    );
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

    // HEAD uses the default GET-fallback: same headers/empty body, and its
    // zero-copy body stripping releases only its own ownership (the held GET
    // still owns A).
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
    assert_prefix_shape(&c_payload);
    let expected_c = oracle_page(
        &fx.gen_c,
        fx.paths_for(&fx.gen_c),
        fx.meta_for(&fx.gen_c),
        "a/",
        20,
        None,
    );
    assert_eq!(c_payload, expected_c);
    // A standalone HEAD does not leak ownership: release C succeeds after it.
    let (status, _headers, head_body) = http_raw(port, "HEAD", &c_url).await;
    assert_eq!(status, 200);
    assert!(head_body.is_empty());
    wait_until(
        Duration::from_secs(10),
        || matches!(service.release_resident(&fx.gen_c), Ok(true)),
        "C release after standalone HEAD",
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
        new_prefix_router_with_deadline(Arc::clone(&direct_service), Duration::from_secs(5));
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
    assert_prefix_shape(&direct_c);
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
    let rst_app = new_prefix_router(Arc::clone(&rst_service)).layer(
        axum::middleware::from_fn_with_state(rst_gate.clone(), gate_prefix_body_first_frame),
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
    assert_prefix_shape(&rst_c);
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
    paths: Vec<String>,
    meta: BTreeMap<String, FileRowOracle>,
    current_before: Vec<u8>,
    index_baseline: BTreeMap<String, String>,
    repo_baseline: BTreeMap<String, String>,
}

impl ScaleFixture {
    fn new(total: usize) -> Self {
        assert!(total >= 200);
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let repo = root.join("repo");
        let index = root.join("index");
        init_repo(&repo);
        write_text(&repo, "seed.txt", "seed\n");
        commit_all(&repo, "scale seed");
        let generation = build_generation(&repo, &index);

        // Loadable synthetic metadata fixture: content_length=0 rows are
        // accepted by immutable snapshot load without content packs, and the
        // real Searcher/PathDirectoryIndex/HTTP adapter sees the full sorted
        // path index (zero SQL metadata rows at query time).
        let db = index
            .join("generations")
            .join(&generation)
            .join("index.sqlite");
        let mut conn = Connection::open(&db).unwrap();
        let tx = conn.transaction().unwrap();
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO files(doc_id,path,path_key,repo,lang,size,mtime,hash,is_ascii,\
                     content_pack,content_offset,content_length,indexed_at)\
                     VALUES(?1,?2,?3,NULL,'c',?4,?5,?6,1,'',0,0,0)",
                )
                .unwrap();
            let mut doc_id: i64 = tx
                .query_row("SELECT COALESCE(MAX(doc_id), 0) FROM files", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap()
                + 1;
            let mut insert = |path: &str, size: i64, mtime: i64| {
                let hash = format!("{:064x}", doc_id as u128);
                stmt.execute(rusqlite::params![doc_id, path, path, size, mtime, hash])
                    .unwrap();
                doc_id += 1;
            };
            for index in 0..200 {
                insert(
                    &format!("target/d{:02}/f{index:04}.c", index % 10),
                    1000 + index as i64,
                    1_700_000_000 + index as i64,
                );
            }
            for index in 0..(total - 200) {
                insert(
                    &format!("unrelated/d{:03}/f{index:06}.c", index / 1000),
                    2000 + (index % 500) as i64,
                    1_700_100_000 + index as i64,
                );
            }
        }
        tx.commit().unwrap();
        drop(conn);
        let meta = sqlite_meta(&index, &generation);
        let mut paths: Vec<String> = meta.keys().cloned().collect();
        paths.sort();
        assert_eq!(paths.len(), total + 1); // + seed.txt
        let current_before = fs::read(index.join("CURRENT")).unwrap();
        let index_baseline = fingerprint_tree(&index);
        let repo_baseline = tree_snapshot(&repo);
        Self {
            _tmp: tmp,
            repo,
            index,
            generation,
            paths,
            meta,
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
async fn retained_http_files_prefix_deep_http_pages_scale_and_loadable_metadata() {
    let mut scale_work: Vec<(usize, Vec<Value>)> = Vec::new();
    for total in [10_000usize, 100_000usize] {
        let fx = ScaleFixture::new(total);
        let service = RetainedService::new(
            &fx.index,
            &fx.repo,
            service_options(1, 2, Duration::from_secs(2)),
        )
        .unwrap();
        drop(service.initialize_default(&fx.generation).unwrap());
        let (port, server) = start_router(new_prefix_router(Arc::clone(&service))).await;
        let (default_port, default_server) = start_default_http(&fx.index, &fx.generation).await;
        let limit = 7usize;
        let expected_paths: Vec<String> = fx
            .paths
            .iter()
            .filter(|path| path.starts_with("target/"))
            .cloned()
            .collect();
        assert_eq!(expected_paths.len(), 200);
        let pages = expected_paths.len().div_ceil(limit);
        assert_eq!(pages, 29);
        let mut cursor: Option<String> = None;
        let mut collected: Vec<String> = Vec::new();
        let mut works: Vec<Value> = Vec::new();
        for page_index in 0..pages {
            let after = cursor.as_deref().map(cursor_last_path);
            let url = prefix_url(
                Some(&fx.generation),
                Some("target/"),
                Some(&limit.to_string()),
                cursor.as_deref(),
                "",
            );
            let expected = oracle_page(
                &fx.generation,
                &fx.paths,
                &fx.meta,
                "target/",
                limit,
                after.as_deref(),
            );
            let (status, payload, body) = if [0usize, 14, pages - 1].contains(&page_index) {
                let (status, payload, body) = parity_get(port, default_port, &url).await;
                (status, payload, body)
            } else {
                let (status, _headers, payload, body) = http_json(port, "GET", &url).await;
                (status, payload, body)
            };
            assert_eq!(status, 200, "total={total} page={page_index}: {payload}");
            assert_prefix_shape(&payload);
            assert_eq!(payload, expected, "total={total} page={page_index}");
            assert_eq!(
                body,
                serde_json::to_vec(&expected).unwrap(),
                "total={total} page={page_index}"
            );
            let page_paths: Vec<String> = payload["files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| entry["path"].as_str().unwrap().to_string())
                .collect();
            if page_index + 1 == pages {
                assert_eq!(page_paths.len(), 4);
                assert_eq!(payload["truncated"], false);
                assert_eq!(payload["complete"], true);
                assert!(payload["next_cursor"].is_null());
            } else {
                assert_eq!(page_paths.len(), limit);
                assert_eq!(payload["truncated"], true);
                assert_eq!(payload["complete"], false);
                assert!(payload["next_cursor"].is_string());
            }
            let work = payload["work"].clone();
            assert_eq!(work["metadata_rows_read"], 0);
            assert_eq!(
                work["paths_accessed"].as_u64().unwrap(),
                work["binary_search_probes"].as_u64().unwrap()
                    + work["sequential_paths_checked"].as_u64().unwrap()
            );
            assert!(
                work["sequential_paths_checked"].as_u64().unwrap() <= (limit + 1) as u64,
                "{work}"
            );
            let max_probes = (usize::BITS - fx.paths.len().max(1).leading_zeros()) as u64;
            assert!(
                work["binary_search_probes"].as_u64().unwrap() <= max_probes,
                "{work}"
            );
            works.push(work);
            collected.extend(page_paths);
            cursor = payload["next_cursor"].as_str().map(str::to_string);
        }
        assert!(cursor.is_none());
        assert_eq!(collected, expected_paths, "total={total}");
        for page_index in [0usize, 14, pages - 1] {
            assert_eq!(
                works[page_index]["sequential_paths_checked"]
                    .as_u64()
                    .unwrap(),
                if page_index + 1 == pages { 5 } else { 8 },
                "total={total} page={page_index} sequential"
            );
        }
        assert_eq!(
            works[0]["sequential_paths_checked"],
            works[14]["sequential_paths_checked"]
        );
        assert_eq!(service.history_stats().active_sessions, 0);
        fx.assert_readonly_unchanged();
        scale_work.push((total, works));
        stop_router(server).await;
        stop_router(default_server).await;
    }
    let (_, ten_works) = &scale_work[0];
    let (_, hundred_works) = &scale_work[1];
    for page in [0usize, 14, 28] {
        assert_eq!(
            ten_works[page]["sequential_paths_checked"],
            hundred_works[page]["sequential_paths_checked"],
            "page {page}"
        );
        assert!(
            hundred_works[page]["binary_search_probes"]
                .as_u64()
                .unwrap()
                <= ten_works[page]["binary_search_probes"].as_u64().unwrap() + 4,
            "page {page}: 10k={} 100k={}",
            ten_works[page],
            hundred_works[page]
        );
        assert!(
            hundred_works[page]["paths_accessed"].as_u64().unwrap()
                <= ten_works[page]["paths_accessed"].as_u64().unwrap() + 4,
            "page {page}: 10k={} 100k={}",
            ten_works[page],
            hundred_works[page]
        );
    }
}
