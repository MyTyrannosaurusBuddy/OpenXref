//! Retained opt-in fixed-generation HTTP tests for `GET /api/v1/files/basename-prefix` (#224).
//!
//! Explicit 17-route retained constructor over real Git A/B/C prefix buckets
//! and SQLite-captured metadata, independent raw Git tree last-segment/path
//! byte-order + metadata oracle, same-generation default HTTP byte parity,
//! strict three-parameter query/raw-pin semantics, deadline constructor
//! compatibility, real TCP queue/timeout/queued RST/no-idle and deterministic
//! body-gate/HEAD/direct-drop/RST ownership release, plus a loadable
//! 100k-path dense-bucket real HTTP scale fixture.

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
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router_with_deadline,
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

const PREFIX_ROUTE: &str = "/api/v1/files/basename-prefix";
const CODE_PATH: &str = "src/code.c";
const SPECIAL_PATH: &str = "src/中文 空格+%2B.c";
const SPECIAL_NEIGHBOR: &str = "src/中文 空格++.c";
const NFC_PATH: &str = "u1/caf\u{e9}.c";
const NFD_PATH: &str = "u2/cafe\u{301}.c";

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

fn prefix_url(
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
        PREFIX_ROUTE.to_string()
    } else {
        format!("{PREFIX_ROUTE}?{}", params.join("&"))
    };
    url.push_str(extra);
    url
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

fn oracle_prefix(
    generation: &str,
    paths: &[String],
    meta: &BTreeMap<String, FileRowOracle>,
    prefix: &str,
    limit: usize,
) -> Value {
    let mut matches: Vec<&String> = paths
        .iter()
        .filter(|path| {
            let base = path.rsplit('/').next().unwrap_or("");
            base.as_bytes().starts_with(prefix.as_bytes())
        })
        .collect();
    matches.sort_by(|a, b| {
        let a_base = a.rsplit('/').next().unwrap_or("");
        let b_base = b.rsplit('/').next().unwrap_or("");
        a_base
            .as_bytes()
            .cmp(b_base.as_bytes())
            .then_with(|| a.as_bytes().cmp(b.as_bytes()))
    });
    let truncated = matches.len() > limit;
    let files: Vec<Value> = matches
        .iter()
        .take(limit)
        .map(|path| {
            let row = meta
                .get(path.as_str())
                .unwrap_or_else(|| panic!("missing oracle metadata for {path}"));
            json!({
                "path": path,
                "lang": row.lang,
                "size": row.size,
                "mtime": row.mtime,
            })
        })
        .collect();
    json!({
        "snapshot_id": generation,
        "prefix": prefix,
        "limit": limit,
        "files": files,
        "truncated": truncated,
    })
}

struct PrefixFixture {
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

impl PrefixFixture {
    fn write_a(repo: &Path) {
        write_text(
            repo,
            CODE_PATH,
            "int retained_basename_symbol(int value) { return value; }\n",
        );
        write_text(repo, "root.c", "int root(void) { return 0; }\n");
        write_text(repo, "a/dup.c", "int dup_a(void) { return 1; }\n");
        write_text(repo, "b/dup.c", "int dup_b(void) { return 2; }\n");
        write_text(repo, "z/deep/dup.c", "int dup_z(void) { return 3; }\n");
        write_text(
            repo,
            "a/dup_extra.c",
            "int dup_extra(void) { return 30; }\n",
        );
        write_text(repo, "z/alpha.c", "int alpha_a(void) { return 31; }\n");
        write_text(
            repo,
            "a/alphabet.c",
            "int alphabet_a(void) { return 32; }\n",
        );
        write_text(repo, "a/cross.c", "int cross_a(void) { return 35; }\n");
        write_text(repo, "m/deep/cross.c", "int cross_m(void) { return 36; }\n");
        write_text(repo, "z/cross.c", "int cross_z(void) { return 37; }\n");
        write_text(
            repo,
            "x/cross_extra.c",
            "int cross_extra(void) { return 38; }\n",
        );
        write_text(repo, "CaseA/File.c", "int file_upper(void) { return 4; }\n");
        write_text(repo, "caseB/file.c", "int file_lower(void) { return 5; }\n");
        write_text(repo, NFC_PATH, "nfc literal\n");
        write_text(repo, NFD_PATH, "nfd literal\n");
        write_text(repo, "sp/space name.c", "int space(void) { return 6; }\n");
        write_text(
            repo,
            "lit/100%_literal.c",
            "int literal(void) { return 7; }\n",
        );
        write_text(repo, "lit/a_b.c", "int underscore(void) { return 8; }\n");
        write_text(repo, "lit/axb.c", "int adjacent(void) { return 9; }\n");
        write_text(repo, "lit/a+b.c", "int plus(void) { return 90; }\n");
        write_text(repo, "lit/a b.c", "int space_lit(void) { return 91; }\n");
        write_text(
            repo,
            "lit/double%25.c",
            "int double25(void) { return 10; }\n",
        );
        write_text(repo, "lit/double%.c", "int double(void) { return 11; }\n");
        write_text(repo, "lit/starX.c", "int star(void) { return 12; }\n");
        write_text(repo, "sp2/spaceX.c", "int space2(void) { return 60; }\n");
        write_text(repo, "zh/中文 文件.c", "int zh(void) { return 61; }\n");
        write_text(repo, "srcdir/child.c", "int child(void) { return 62; }\n");
        write_text(
            repo,
            "other/srcdir_file.c",
            "int srcdir_file(void) { return 63; }\n",
        );
        write_text(repo, SPECIAL_PATH, "special A\n");
        write_text(repo, SPECIAL_NEIGHBOR, "neighbor A\n");
        write_text(repo, "exact1/one.c", "int one(void) { return 13; }\n");
        for index in 0..20 {
            write_text(
                repo,
                &format!("exact20/d{index:02}/e20.c"),
                &format!("int e20_{index}(void) {{ return {index}; }}\n"),
            );
        }
        for index in 0..100 {
            write_text(
                repo,
                &format!("exact100/d{index:03}/e100.c"),
                &format!("int e100_{index}(void) {{ return {index}; }}\n"),
            );
        }
        for index in 0..101 {
            write_text(
                repo,
                &format!("many101/d{index:03}/m101.c"),
                &format!("int m101_{index}(void) {{ return {index}; }}\n"),
            );
        }
        write_text(
            repo,
            "extra/m101_extra.c",
            "int m101_extra(void) { return 101; }\n",
        );
    }

    fn apply_b(repo: &Path) {
        fs::remove_file(repo.join("b/dup.c")).unwrap();
        write_text(
            repo,
            "a/dup.c",
            "int dup_a_b_changed_longer(void) { return 21; }\n",
        );
        write_text(repo, "src/b_only.c", "int b_only(void) { return 22; }\n");
        write_text(
            repo,
            "z/alpha.c",
            "int alpha_b_changed_longer(void) { return 33; }\n",
        );
        write_text(repo, SPECIAL_PATH, "special B changed\n");
        write_text(
            repo,
            "CaseA/File.c",
            "int file_upper_b(void) { return 23; }\n",
        );
    }

    fn apply_c(repo: &Path) {
        write_text(repo, "c_only/c.c", "int c_only(void) { return 24; }\n");
        write_text(
            repo,
            "a/alphabet.c",
            "int alphabet_c_changed_longer(void) { return 34; }\n",
        );
        write_text(
            repo,
            "z/deep/dup.c",
            "int dup_z_c_changed_longer(void) { return 25; }\n",
        );
        write_text(repo, SPECIAL_PATH, "special C changed longer\n");
        write_text(
            repo,
            "src/c_only_caf\u{e9}.c",
            "int c_nfc(void) { return 26; }\n",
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
        let gen_a = build_generation(&repo, &index, &commit_a);
        let manifest_a: Value = serde_json::from_slice(
            &fs::read(index.join("generations").join(&gen_a).join("manifest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest_a["source_revision"]["commit"], commit_a.as_str());
        std::thread::sleep(Duration::from_millis(15));
        Self::apply_b(&repo);
        let commit_b = commit_all(&repo, "prefix B");
        let gen_b = build_generation(&repo, &index, &commit_b);
        let manifest_b: Value = serde_json::from_slice(
            &fs::read(index.join("generations").join(&gen_b).join("manifest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest_b["source_revision"]["commit"], commit_b.as_str());
        assert_ne!(gen_a, gen_b);
        std::thread::sleep(Duration::from_millis(15));
        Self::apply_c(&repo);
        let commit_c = commit_all(&repo, "prefix C");
        let gen_c = build_generation(&repo, &index, &commit_c);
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

        // Dirty live worktree/untracked must never change captured metadata.
        write_text(
            &repo,
            "a/dup.c",
            "dirty worktree content deliberately much longer than captured metadata\n",
        );
        write_text(&repo, "dirty_untracked/dup.c", "dirty untracked\n");
        let live_len = fs::metadata(repo.join("a/dup.c")).unwrap().len() as i64;
        assert_ne!(meta_c["a/dup.c"].size, live_len);
        // Captured A and B metadata likewise never comes from the live
        // worktree: B changed a/dup.c, then the worktree was dirtied longer.
        assert_ne!(meta_a["a/dup.c"].size, live_len);
        assert_ne!(meta_b["a/dup.c"].size, live_len);
        assert_ne!(meta_a["a/dup.c"].size, meta_b["a/dup.c"].size);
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
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router(service)
}

fn new_prefix_router_with_deadline(
    service: Arc<RetainedService>,
    deadline: Duration,
) -> axum::Router {
    retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_router_with_deadline(service, deadline)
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
    let keys: std::collections::BTreeSet<&str> = object.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        ["snapshot_id", "prefix", "limit", "files", "truncated"]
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
        "file_id",
        "doc_id",
    ] {
        assert!(object.get(forbidden).is_none(), "{payload}");
    }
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
    assert!(payload["truncated"].is_boolean(), "{payload}");
}

fn result_paths(payload: &Value) -> Vec<&str> {
    payload["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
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
    fx: &PrefixFixture,
    generation: &str,
    prefix: &str,
    limit_raw: Option<&str>,
    extra: &str,
) -> (Value, Vec<u8>) {
    let url = prefix_url(Some(generation), Some(prefix), limit_raw, extra);
    let (status, payload, body) = parity_get(retained_port, default_port, &url).await;
    assert_eq!(status, 200, "{url}: {payload}");
    assert_prefix_shape(&payload);
    let limit = parse_oracle_limit(limit_raw);
    let expected = oracle_prefix(
        generation,
        fx.paths_for(generation),
        fx.meta_for(generation),
        prefix,
        limit,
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
        ("files_basename_prefix", files_prefix_url.to_string()),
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
async fn retained_http_files_basename_prefix_fixed_git_abc_oracle_routes_parity_and_queries() {
    let fx = PrefixFixture::new();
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

    let probe_url = prefix_url(Some(&fx.gen_a), Some("root.c"), Some("20"), "");
    // All twenty-eight previous constructors keep their exact path sets
    // (files/basename-prefix still 404).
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
    ] {
        assert_eq!(
            oneshot_status(app, "GET", &probe_url).await,
            StatusCode::NOT_FOUND,
            "{label}"
        );
    }

    // The new constructor mounts all eighteen routes; non-mounted endpoints stay 404.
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
        ("files_basename_prefix", probe_url.clone()),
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
    // #224 must not mount #220 file/history or any non-18th route.
    for unmounted in [
        "/api/v1/file/history?snapshot_id=x&path=src/code.c",
        "/api/v1/status",
        "/api/v1/files/basename-prefix-extra?snapshot_id=x&prefix=a&limit=20",
    ] {
        assert_eq!(
            oneshot_status(new_prefix_router(Arc::clone(&service)), "GET", unmounted).await,
            StatusCode::NOT_FOUND,
            "{unmounted}"
        );
    }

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
            "root.c",
            "dup.c",
            "File.c",
            "file.c",
            "caf\u{e9}.c",
            "cafe\u{301}.c",
            "cafe.c",
            "space name.c",
            "100%_literal.c",
            "a_b.c",
            "axb.c",
            "double%25.c",
            "double%.c",
            "starX.c",
            "star*.c",
            "dup*",
            "*",
            "one.c",
            "e20.c",
            "e100.c",
            "m101.c",
            "missing.c",
            "中文 空格+%2B.c",
            "中文 空格++.c",
            "c_only_caf\u{e9}.c",
            "c_only_cafe\u{301}.c",
            "c_only_cafe.c",
        ] {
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
            assert_eq!(payload["prefix"], prefix, "{gen} {prefix}");
            assert_eq!(payload["limit"], 20, "{gen} {prefix}");
        }
        // Raw byte availability differs per generation: C-only NFC has no
        // NFD spelling match and A/B (without that C-only prefix) have none.
        if gen == fx.gen_c {
            let (nfc_only, _) = parity_page(
                retained_port,
                default_port,
                &fx,
                &gen,
                "c_only_caf\u{e9}.c",
                Some("20"),
                "",
            )
            .await;
            assert_eq!(nfc_only["files"].as_array().unwrap().len(), 1, "{gen}");
            let (flipped, _) = parity_page(
                retained_port,
                default_port,
                &fx,
                &gen,
                "c_only_cafe\u{301}.c",
                Some("20"),
                "",
            )
            .await;
            assert_eq!(flipped["files"].as_array().unwrap().len(), 0, "{gen}");
        }
        for (prefix, limit, entries, truncated) in [
            ("one.c", None, 1usize, false),
            ("one.c", Some("1"), 1, false),
            ("dup.c", Some("1"), 1, true),
            ("e20.c", None, 20, false),
            ("e20.c", Some("19"), 19, true),
            ("e20.c", Some("100"), 20, false),
            ("e100.c", Some("100"), 100, false),
            ("e100.c", Some("20"), 20, true),
            ("e100.c", Some("000100"), 100, false),
            ("m101.c", Some("100"), 100, true),
            ("m101.c", Some("1"), 1, true),
            ("m101.c", None, 20, true),
            ("missing.c", Some("1"), 0, false),
        ] {
            let (payload, _) =
                parity_page(retained_port, default_port, &fx, &gen, prefix, limit, "").await;
            assert_eq!(
                payload["files"].as_array().unwrap().len(),
                entries,
                "{gen} {prefix} limit={limit:?}: {payload}"
            );
            assert_eq!(payload["truncated"], truncated, "{gen} {prefix}");
        }
        // #224 final-segment basename byte order comes FIRST, then full path
        // bytes: z/alpha.c precedes a/alphabet.c despite full path order.
        let (alpha_one, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "alpha",
            Some("1"),
            "",
        )
        .await;
        assert_eq!(result_paths(&alpha_one), vec!["z/alpha.c"], "{gen}");
        assert_eq!(alpha_one["truncated"], true);
        let (alpha_two, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "alpha",
            Some("2"),
            "",
        )
        .await;
        assert_eq!(
            result_paths(&alpha_two),
            vec!["z/alpha.c", "a/alphabet.c"],
            "{gen}"
        );
        assert_eq!(alpha_two["truncated"], false);

        // Prefix "dup" spans key dup.c bucket (full-path ordered) and the next
        // key dup_extra.c; K boundaries inside bucket, across keys and EOF.
        let dup_cases: Vec<(usize, Vec<&str>, bool)> = if gen == fx.gen_a {
            vec![
                (1, vec!["a/dup.c"], true),
                (2, vec!["a/dup.c", "b/dup.c"], true),
                (3, vec!["a/dup.c", "b/dup.c", "z/deep/dup.c"], true),
                (
                    4,
                    vec!["a/dup.c", "b/dup.c", "z/deep/dup.c", "a/dup_extra.c"],
                    false,
                ),
            ]
        } else {
            vec![
                (1, vec!["a/dup.c"], true),
                (2, vec!["a/dup.c", "z/deep/dup.c"], true),
                (3, vec!["a/dup.c", "z/deep/dup.c", "a/dup_extra.c"], false),
            ]
        };
        for (limit, expected_paths, expected_truncated) in dup_cases {
            let limit_raw = limit.to_string();
            let (payload, _) = parity_page(
                retained_port,
                default_port,
                &fx,
                &gen,
                "dup",
                Some(&limit_raw),
                "",
            )
            .await;
            assert_eq!(result_paths(&payload), expected_paths, "{gen} K={limit}");
            assert_eq!(payload["truncated"], expected_truncated, "{gen} K={limit}");
        }

        // Full 101-row same-basename bucket: K=1/100 stay inside the bucket and
        // truncation is the K+1 lookahead; max limit 100 cannot cross keys.
        for (limit, entries, truncated, last_path) in [
            (1usize, 1usize, true, "many101/d000/m101.c"),
            (100, 100, true, "many101/d099/m101.c"),
        ] {
            let limit_raw = limit.to_string();
            let (payload, _) = parity_page(
                retained_port,
                default_port,
                &fx,
                &gen,
                "m101",
                Some(&limit_raw),
                "",
            )
            .await;
            assert_eq!(payload["files"].as_array().unwrap().len(), entries);
            assert_eq!(payload["truncated"], truncated, "{gen} K={limit}");
            let paths = result_paths(&payload);
            assert_eq!(*paths.last().unwrap(), last_path, "{gen} K={limit}");
        }
        let (m101_extra, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "m101_extra",
            Some("20"),
            "",
        )
        .await;
        assert_eq!(
            result_paths(&m101_extra),
            vec!["extra/m101_extra.c"],
            "{gen}"
        );
        assert_eq!(m101_extra["truncated"], false);

        // Prefix "cross" spans a 3-row cross.c bucket (ordered by full path)
        // then the next key cross_extra.c: K inside bucket, across next key and
        // exact EOF with 4 matches.
        for (limit, expected_paths, expected_truncated) in [
            (1usize, vec!["a/cross.c"], true),
            (2, vec!["a/cross.c", "m/deep/cross.c"], true),
            (3, vec!["a/cross.c", "m/deep/cross.c", "z/cross.c"], true),
            (
                4,
                vec![
                    "a/cross.c",
                    "m/deep/cross.c",
                    "z/cross.c",
                    "x/cross_extra.c",
                ],
                false,
            ),
        ] {
            let limit_raw = limit.to_string();
            let (payload, _) = parity_page(
                retained_port,
                default_port,
                &fx,
                &gen,
                "cross",
                Some(&limit_raw),
                "",
            )
            .await;
            assert_eq!(result_paths(&payload), expected_paths, "{gen} K={limit}");
            assert_eq!(payload["truncated"], expected_truncated, "{gen} K={limit}");
        }

        // Parent-directory name never matches; only the final segment counts.
        let (srcdir_payload, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "srcdir",
            Some("20"),
            "",
        )
        .await;
        assert_eq!(
            result_paths(&srcdir_payload),
            vec!["other/srcdir_file.c"],
            "{gen}"
        );
        assert_eq!(srcdir_payload["truncated"], false);

        // Prefix spaces are literal (never trimmed): trailing "space " matches
        // only basenames starting with "space ", leading " space name.c" is a
        // valid 200 no-hit; bare "space" orders "space name.c" before "spaceX.c".
        let (space_prefix, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "space",
            Some("20"),
            "",
        )
        .await;
        assert_eq!(
            result_paths(&space_prefix),
            vec!["sp/space name.c", "sp2/spaceX.c"],
            "{gen}"
        );
        let (trailing_space, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "space ",
            Some("20"),
            "",
        )
        .await;
        assert_eq!(
            result_paths(&trailing_space),
            vec!["sp/space name.c"],
            "{gen}"
        );
        assert_eq!(trailing_space["prefix"], "space ");
        assert_eq!(trailing_space["truncated"], false);
        let (leading_space, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            " space name.c",
            Some("20"),
            "",
        )
        .await;
        assert_eq!(leading_space["files"], json!([]), "{gen}");
        assert_eq!(leading_space["prefix"], " space name.c");
        assert_eq!(leading_space["truncated"], false);

        // Basename paths are sorted by full path UTF-8 byte order.
        let (dup_payload, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "dup.c",
            Some("20"),
            "",
        )
        .await;
        let dup_paths: Vec<&str> = dup_payload["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect();
        let mut sorted = dup_paths.clone();
        sorted.sort();
        assert_eq!(dup_paths, sorted);
        if gen == fx.gen_a {
            assert_eq!(dup_paths, vec!["a/dup.c", "b/dup.c", "z/deep/dup.c"]);
        } else {
            assert_eq!(dup_paths, vec!["a/dup.c", "z/deep/dup.c"]);
        }

        // Raw URL once-decoded adjacent space/+/literal %2B, encoded key and
        // double-encoding negative controls.
        for (raw_basename, decoded_basename, expected_count) in [
            ("space+name.c", "space name.c", 1usize),
            ("space%20name.c", "space name.c", 1),
            (
                "%E4%B8%AD%E6%96%87+%E7%A9%BA%E6%A0%BC%2B%252B.c",
                "中文 空格+%2B.c",
                1,
            ),
            ("100%25_literal.c", "100%_literal.c", 1),
            ("a%5Fb.c", "a_b.c", 1),
            ("%2A", "*", 0),
            ("dup%252Ec", "dup%2Ec", 0),
        ] {
            let raw_url = format!("{PREFIX_ROUTE}?snapshot_id={pin}&prefix={raw_basename}");
            let (status, payload, body) = parity_get(retained_port, default_port, &raw_url).await;
            assert_eq!(status, 200, "{gen} {raw_url}: {payload}");
            assert_prefix_shape(&payload);
            assert_eq!(payload["prefix"], decoded_basename, "{gen} {raw_url}");
            let expected = oracle_prefix(
                &gen,
                fx.paths_for(&gen),
                fx.meta_for(&gen),
                decoded_basename,
                20,
            );
            assert_eq!(payload, expected);
            assert_eq!(body, serde_json::to_vec(&expected).unwrap());
            assert_eq!(
                payload["files"].as_array().unwrap().len(),
                expected_count,
                "{gen} {raw_url}"
            );
        }
        for (raw_prefix, decoded_prefix, expected_paths) in [
            ("a+b", "a b", vec!["lit/a b.c"]),
            ("a%2Bb", "a+b", vec!["lit/a+b.c"]),
        ] {
            let raw_url = format!("{PREFIX_ROUTE}?snapshot_id={pin}&prefix={raw_prefix}");
            let (status, payload, body) = parity_get(retained_port, default_port, &raw_url).await;
            assert_eq!(status, 200, "{gen} {raw_url}: {payload}");
            assert_prefix_shape(&payload);
            assert_eq!(payload["prefix"], decoded_prefix, "{gen} {raw_url}");
            assert_eq!(result_paths(&payload), expected_paths, "{gen} {raw_url}");
            let expected = oracle_prefix(
                &gen,
                fx.paths_for(&gen),
                fx.meta_for(&gen),
                decoded_prefix,
                20,
            );
            assert_eq!(payload, expected);
            assert_eq!(body, serde_json::to_vec(&expected).unwrap());
        }
        let double_encoded_prefix_url = format!("{PREFIX_ROUTE}?snapshot_id={pin}&prefix=dup%252E");
        let (status, double_payload, double_body) =
            parity_get(retained_port, default_port, &double_encoded_prefix_url).await;
        assert_eq!(status, 200, "{gen} {double_payload}");
        assert_prefix_shape(&double_payload);
        assert_eq!(double_payload["prefix"], "dup%2E");
        assert_eq!(double_payload["files"], json!([]));
        assert_eq!(double_payload["truncated"], false);
        let double_expected =
            oracle_prefix(&gen, fx.paths_for(&gen), fx.meta_for(&gen), "dup%2E", 20);
        assert_eq!(double_payload, double_expected);
        assert_eq!(double_body, serde_json::to_vec(&double_expected).unwrap());
        let encoded_key_url = format!("{PREFIX_ROUTE}?snapshot_id={pin}&%70refix=dup%2Ec");
        let (status, encoded_key, encoded_key_body) =
            parity_get(retained_port, default_port, &encoded_key_url).await;
        assert_eq!(status, 200, "{gen} {encoded_key}");
        let expected_dup = oracle_prefix(&gen, fx.paths_for(&gen), fx.meta_for(&gen), "dup.c", 20);
        assert_eq!(encoded_key, expected_dup);
        assert_eq!(encoded_key_body, serde_json::to_vec(&expected_dup).unwrap());

        // Literal raw-byte NFC/NFD equality: each spelling matches only its
        // own stored path, never a normalized equivalent.
        let (nfc, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "caf\u{e9}.c",
            Some("20"),
            "",
        )
        .await;
        assert_eq!(nfc["files"].as_array().unwrap().len(), 1);
        assert_eq!(nfc["files"][0]["path"], NFC_PATH);
        let (nfd, _) = parity_page(
            retained_port,
            default_port,
            &fx,
            &gen,
            "cafe\u{301}.c",
            Some("20"),
            "",
        )
        .await;
        assert_eq!(nfd["files"].as_array().unwrap().len(), 1);
        assert_eq!(nfd["files"][0]["path"], NFD_PATH);

        // 4096/4097 UTF-8 byte prefix bounds, ASCII and multi-byte.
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
            assert_eq!(payload["files"], json!([]));
            assert_eq!(payload["truncated"], false);
        }
        for prefix in ["x".repeat(4097), unicode_4097.clone()] {
            let url = prefix_url(Some(&gen), Some(&prefix), Some("20"), "");
            let (status, payload, _) = parity_get(retained_port, default_port, &url).await;
            assert_eq!(status, 400, "{gen} {payload}");
            assert_error_envelope(status, &payload, 400, "bad_request");
        }

        // Strict query whitelist, duplicates, malformed percent/UTF-8 and
        // resident business errors: byte parity with same-generation default.
        let mut bad_urls: Vec<(String, &str)> = Vec::new();
        bad_urls.push((
            format!("{PREFIX_ROUTE}?snapshot_id=x&snapshot_id=x"),
            "bad_request",
        ));
        bad_urls.push((
            format!("{PREFIX_ROUTE}?snapshot_id=x&%73napshot_id=x"),
            "bad_request",
        ));
        for (label, raw) in [
            ("unknown offset", "offset=1"),
            ("unknown cursor", "cursor=x"),
            ("unknown basename", "basename=dup"),
            ("unknown path", "path=dup.c"),
            ("unknown max limit", "max%5Flimit=1"),
            ("encoded unknown", "%70ath=x"),
            ("malformed value", "prefix=bad%ZZ"),
            ("invalid utf8 value", "prefix=%FF"),
            ("malformed key", "%ZZ=1"),
            ("invalid utf8 key", "%FF=1"),
            ("truncated utf8", "prefix=%E4%B8"),
            ("duplicate prefix", "prefix=dup.c&prefix=dup.c"),
            ("duplicate limit", "limit=1&limit=2"),
            ("encoded duplicate limit", "limit=1&%6Cimit=2"),
            ("double encoded key", "%2570refix=dup"),
            ("empty key name", "=x"),
        ] {
            let _ = label;
            bad_urls.push((
                format!("{PREFIX_ROUTE}?snapshot_id={pin}&{raw}"),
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
                format!("{PREFIX_ROUTE}?snapshot_id={pin}&prefix=dup.c&limit={raw_limit}"),
                "bad_request",
            ));
        }
        for prefix in [
            "".to_string(),
            "a/dup.c".to_string(),
            "a\\dup.c".to_string(),
            "dup\0.c".to_string(),
        ] {
            bad_urls.push((
                prefix_url(Some(&gen), Some(&prefix), Some("20"), ""),
                "bad_request",
            ));
        }
        for (url, expected_code) in bad_urls {
            let (status, payload, _) = parity_get(retained_port, default_port, &url).await;
            assert_eq!(status, 400, "{gen} {url}: {payload}");
            assert_error_envelope(status, &payload, 400, expected_code);
        }
        let missing_basename = format!("{PREFIX_ROUTE}?snapshot_id={pin}&limit=20");
        let (status, payload, _) = parity_get(retained_port, default_port, &missing_basename).await;
        assert_eq!(status, 400, "{payload}");
        assert_error_envelope(status, &payload, 400, "bad_request");

        // Raw pin: missing/empty 400 before admission; whitespace/padded/
        // CURRENT/unknown/nonresident 409 before business validation.
        let admission_before = service.admission_stats();
        let load_before = service.registry_status().load_attempts_total;
        for url in [
            prefix_url(None, Some("dup.c"), Some("20"), ""),
            prefix_url(Some(""), Some("dup.c"), Some("20"), ""),
            format!("{PREFIX_ROUTE}?prefix=dup.c&limit=0"),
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
                let raw_url = format!("{PREFIX_ROUTE}?snapshot_id={wrong_pin}&prefix=..&limit=0");
                let payload = parity_typed_error(
                    retained_port,
                    default_port,
                    &raw_url,
                    409,
                    "snapshot_mismatch",
                )
                .await;
                assert!(payload.get("files").is_none(), "{raw_url}: {payload}");
                continue;
            }
            for (prefix, limit) in [("dup.c", Some("20")), ("..", Some("0")), ("", None)] {
                let url = prefix_url(Some(&wrong_pin), Some(prefix), limit, "");
                let error =
                    parity_typed_error(retained_port, default_port, &url, 409, "snapshot_mismatch")
                        .await;
                assert!(error.get("files").is_none(), "{url}: {error}");
            }
        }
        // Extraction/whitelist 400 still precedes pin checks.
        for raw in [
            format!("{PREFIX_ROUTE}?snapshot_id=wrong&prefix=dup.c&unknown=1"),
            format!("{PREFIX_ROUTE}?snapshot_id=wrong&prefix=dup.c&prefix=x"),
            format!("{PREFIX_ROUTE}?snapshot_id=wrong&prefix=%ZZ"),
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

        // Explicit HEAD 405 Allow GET empty body, zero extraction/admission/
        // load; other methods 405.
        let head_before = service.admission_stats();
        let head_load_before = service.registry_status().load_attempts_total;
        let target = prefix_url(Some(&gen), Some("dup.c"), Some("1"), "");
        let (head_status, head_headers, head_body) = http_raw(retained_port, "HEAD", &target).await;
        assert_eq!(head_status, 405, "{gen}");
        assert_eq!(header_value(&head_headers, "allow"), Some("GET"));
        assert!(head_body.is_empty());
        for head_target in [
            prefix_url(Some(&gen), Some("dup.c"), Some("0"), ""),
            prefix_url(None, Some("dup.c"), Some("20"), ""),
            format!("{PREFIX_ROUTE}?snapshot_id=wrong&prefix=%ZZ&limit=999"),
            prefix_url(Some(&gen), Some(&"x".repeat(4097)), Some("20"), ""),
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
            oracle_prefix(&gen, fx.paths_for(&gen), fx.meta_for(&gen), "dup.c", 1,)
        );
    }

    // Switch default A -> B: raw required pins stay byte-literal and fixed.
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    for (pin_value, gen, default_port) in [
        (&fx.gen_a, &fx.gen_a, default_a_port),
        (&fx.gen_b, &fx.gen_b, default_b_port),
    ] {
        let (payload, _) = parity_page(port, default_port, &fx, gen, "dup.c", Some("20"), "").await;
        assert_eq!(payload["snapshot_id"], *pin_value);
    }
    for padded in [format!("  {}  ", fx.gen_a), format!("  {}  ", fx.gen_b)] {
        assert_typed_error(
            port,
            "GET",
            &prefix_url(Some(&padded), Some("dup.c"), Some("20"), ""),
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
async fn retained_http_files_basename_prefix_deadline_constructor_compatibility_and_no_default() {
    let fx = PrefixFixture::new();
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
    let page_url = prefix_url(Some(&fx.gen_a), Some("dup.c"), Some("20"), "");
    let (status, payload, body) = parity_get(normal_port, default_a_port, &page_url).await;
    assert_eq!(status, 200, "{payload}");
    assert_prefix_shape(&payload);
    let expected = oracle_prefix(
        &fx.gen_a,
        fx.paths_for(&fx.gen_a),
        fx.meta_for(&fx.gen_a),
        "dup.c",
        20,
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
    let (nd_port, nd_server) = start_router(new_prefix_router(Arc::clone(&no_default))).await;
    let load_before = no_default.registry_status().load_attempts_total;
    let missing = assert_typed_error(
        nd_port,
        "GET",
        &prefix_url(None, Some("dup.c"), Some("20"), ""),
        400,
        "bad_request",
    )
    .await;
    assert!(missing["error"].as_str().unwrap().contains("snapshot_id"));
    assert_typed_error(
        nd_port,
        "GET",
        &prefix_url(Some(""), Some("dup.c"), Some("20"), ""),
        400,
        "bad_request",
    )
    .await;
    for bad in ["   ", "  gen  ", "unknown"] {
        assert_typed_error(
            nd_port,
            "GET",
            &prefix_url(Some(bad), Some("dup.c"), Some("0"), ""),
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
    assert_prefix_shape(&nd_page);
    assert_eq!(nd_page, expected);
    assert_eq!(nd_body, serde_json::to_vec(&expected).unwrap());
    assert_typed_error(
        nd_port,
        "GET",
        &prefix_url(Some("unknown"), Some("dup.c"), Some("20"), ""),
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
async fn retained_http_files_basename_prefix_queue_saturation_timeout_queued_rst_and_recovery_over_real_tcp(
) {
    let fx = PrefixFixture::new();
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
    let a_url = prefix_url(Some(&fx.gen_a), Some("dup.c"), Some("20"), "");
    let b_url = prefix_url(Some(&fx.gen_b), Some("dup.c"), Some("20"), "");
    let invalid_limit_url = prefix_url(Some(&fx.gen_a), Some("dup.c"), Some("0"), "");
    let invalid_limit_text_url = prefix_url(Some(&fx.gen_a), Some("dup.c"), Some("abc"), "");
    let invalid_prefix_url = prefix_url(Some(&fx.gen_a), Some("bad/name.c"), Some("20"), "");
    let nonresident_c_invalid_url = prefix_url(Some(&fx.gen_c), Some("bad/name.c"), Some("0"), "");
    let unknown_url = format!(
        "{PREFIX_ROUTE}?snapshot_id={}&prefix=dup.c&unknown=1",
        query_encode(&fx.gen_a)
    );
    let duplicate_url = format!(
        "{PREFIX_ROUTE}?snapshot_id={}&prefix=dup.c&prefix=dup.c",
        query_encode(&fx.gen_a)
    );
    let malformed_url = format!(
        "{PREFIX_ROUTE}?snapshot_id={}&prefix=%ZZ",
        query_encode(&fx.gen_a)
    );
    let missing_pin_url = format!("{PREFIX_ROUTE}?prefix=dup.c&limit=20");
    let empty_pin_url = format!("{PREFIX_ROUTE}?snapshot_id=&prefix=dup.c&limit=20");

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
            &prefix_url(Some("   "), Some("bad/name.c"), Some("0"), ""),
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
        (&invalid_prefix_url, "bad_request"),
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
    let expected_a = oracle_prefix(
        &fx.gen_a,
        fx.paths_for(&fx.gen_a),
        fx.meta_for(&fx.gen_a),
        "dup.c",
        20,
    );
    assert_eq!(queued_payload, expected_a);
    assert!(!queued_body.is_empty());

    for (url, expected_code) in [
        (&invalid_limit_url, "bad_request"),
        (&invalid_limit_text_url, "bad_request"),
        (&invalid_prefix_url, "bad_request"),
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
async fn retained_http_files_basename_prefix_body_gate_head_direct_drop_and_rst_ownership_release()
{
    let fx = PrefixFixture::new();
    let held_url = prefix_url(Some(&fx.gen_a), Some("dup.c"), Some("20"), "");
    let b_url = prefix_url(Some(&fx.gen_b), Some("dup.c"), Some("20"), "");
    let c_url = prefix_url(Some(&fx.gen_c), Some("dup.c"), Some("20"), "");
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
    let expected_a = oracle_prefix(
        &fx.gen_a,
        fx.paths_for(&fx.gen_a),
        fx.meta_for(&fx.gen_a),
        "dup.c",
        20,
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
    assert_prefix_shape(&c_payload);
    let expected_c = oracle_prefix(
        &fx.gen_c,
        fx.paths_for(&fx.gen_c),
        fx.meta_for(&fx.gen_c),
        "dup.c",
        20,
    );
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
        assert!(total >= 207);
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let repo = root.join("repo");
        let index = root.join("index");
        init_repo(&repo);
        write_text(&repo, "seed.txt", "seed\n");
        let seed_commit = commit_all(&repo, "scale seed");
        let generation = build_generation(&repo, &index, &seed_commit);

        // Loadable synthetic metadata fixture (honestly not a full Git tree):
        // content_length=0 rows are accepted by immutable snapshot load, and
        // the real Searcher/PathDirectoryIndex/HTTP adapter sees the full
        // sorted prefix buckets with zero metadata-row reads at query time.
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
            for index in 0..101 {
                insert(
                    &format!("target/d{index:03}/many.c"),
                    1000 + index as i64,
                    1_700_000_000 + index as i64,
                );
            }
            for index in 0..2 {
                insert(
                    &format!("target/extra{index}/many_extra.c"),
                    1500 + index as i64,
                    1_700_050_000 + index as i64,
                );
            }
            for index in 0..100 {
                insert(
                    &format!("exact/d{index:02}/hundred.c"),
                    2000 + index as i64,
                    1_700_100_000 + index as i64,
                );
            }
            for index in 0..3 {
                insert(
                    &format!("mid/d{index}/mid.c"),
                    2500 + index as i64,
                    1_700_150_000 + index as i64,
                );
            }
            insert("mid_extra/mid_extra.c", 2600, 1_700_160_000);
            for index in 0..(total - 207) {
                insert(
                    &format!("unrelated/d{:03}/f{index:06}.c", index / 1000),
                    3000 + (index % 500) as i64,
                    1_700_200_000 + index as i64,
                );
            }
        }
        tx.commit().unwrap();
        drop(conn);
        let meta = sqlite_meta(&index, &generation);
        let paths: Vec<String> = meta.keys().cloned().collect();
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
async fn retained_http_files_basename_prefix_real_http_100k_dense_bucket_top_k() {
    let fx = ScaleFixture::new(100_000);
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.generation).unwrap());
    let (port, server) = start_router(new_prefix_router(Arc::clone(&service))).await;
    let (default_port, default_server) = start_default_http(&fx.index, &fx.generation).await;

    for (prefix, limit_raw, limit, entries, truncated) in [
        ("many.c", None, 20usize, 20usize, true),
        ("many", None, 20, 20, true),
        ("many", Some("1"), 1, 1, true),
        ("many", Some("000020"), 20, 20, true),
        ("many", Some("100"), 100, 100, true),
        ("many_extra", None, 20, 2, false),
        ("many_extra.c", Some("1"), 1, 1, true),
        ("mid", Some("2"), 2, 2, true),
        ("mid", Some("3"), 3, 3, true),
        ("mid", Some("4"), 4, 4, false),
        ("mid.c", None, 20, 3, false),
        ("hundred", Some("1"), 1, 1, true),
        ("hundred", None, 20, 20, true),
        ("hundred", Some("99"), 99, 99, true),
        ("hundred", Some("100"), 100, 100, false),
        ("hundred", Some("000100"), 100, 100, false),
        ("missing", Some("100"), 100, 0, false),
    ] {
        let url = prefix_url(Some(&fx.generation), Some(prefix), limit_raw, "");
        let (status, payload, body) = parity_get(port, default_port, &url).await;
        assert_eq!(status, 200, "{url}: {payload}");
        assert_prefix_shape(&payload);
        let expected = oracle_prefix(&fx.generation, &fx.paths, &fx.meta, prefix, limit);
        assert_eq!(payload, expected, "{url}");
        assert_eq!(body, serde_json::to_vec(&expected).unwrap(), "{url}");
        assert_eq!(payload["limit"], limit, "{url}");
        assert_eq!(payload["files"].as_array().unwrap().len(), entries, "{url}");
        assert_eq!(payload["truncated"], truncated, "{url}");
        let paths: Vec<&str> = payload["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect();
        let mut sorted = paths.clone();
        sorted.sort_by(|a, b| {
            let a_base = a.rsplit('/').next().unwrap_or("");
            let b_base = b.rsplit('/').next().unwrap_or("");
            a_base
                .as_bytes()
                .cmp(b_base.as_bytes())
                .then_with(|| a.as_bytes().cmp(b.as_bytes()))
        });
        assert_eq!(paths, sorted, "{url}");
    }
    assert_eq!(service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(default_server).await;
}
