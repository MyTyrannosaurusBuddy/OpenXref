//! #252: opt-in retained fixed-generation `GET /api/v1/workspace` HTTP
//! adapter tests over real multi-mount Git A/B/C generations, independent
//! raw Git/SQLite/manifest oracle, standalone-HTTP byte parity, GET/HEAD/query
//! /pin parity, legacy and malformed metadata fallback controls, ownership
//! gates, queue/RST/no-idle recovery and read-only checks.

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
use xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_stats_workspace_router as workspace_router;
use xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_stats_workspace_router_with_deadline as workspace_router_deadline;
use xref_server::{
    FileHistoryPagesOptions, RequestGenerationSelector, RetainedService, RetainedServiceError,
    RetainedServiceOptions,
};

const WORKSPACE_ROUTE: &str = "/api/v1/workspace";
const STATS_ROUTE: &str = "/api/v1/stats";
const MOUNT_ONE: &str = "mount-one";
const MOUNT_TWO: &str = "mount-two";
const MOUNT_THREE: &str = "mount-three";
const PROJECT_ONE: &str = "project/one";
const PROJECT_SHARED: &str = "shared/project";
const REL_SAME_C: &str = "src/same.c";
const REL_UNTRACKED_B: &str = "src/untracked_b.c";
const CONTENT_ONE_A: &str = "int one_a(void) { return 1; }\n";
const CONTENT_TWO_A: &str = "int two_a(void) { return 2; }\n";
const CONTENT_THREE_A: &str = "int three_a(void) { return 3; }\n";
const CONTENT_ONE_B_DIRTY: &str = "int one_b_dirty(void) { return 10; }\n";
const CONTENT_ONE_B_UNTRACKED: &str = "int untracked_b(void) { return 11; }\n";
const CONTENT_TWO_B: &str = "int two_b(void) { return 20; }\n";
const CONTENT_THREE_C: &str = "int three_c(void) { return 30; }\n";
const CONTENT_TWO_LIVE: &str = "int two_live_head(void) { return 900; }\n";
const CONTENT_ONE_LIVE_DIRTY: &str = "int one_live_dirty(void) { return 901; }\n";
const CONTENT_LIVE_UNTRACKED: &str = "int live_untracked(void) { return 902; }\n";

const TOP_LEVEL_KEYS: [&str; 6] = [
    "snapshot_id",
    "generation",
    "repositories",
    "selection",
    "source_revision",
    "runtime_build",
];
const REPO_KEYS: [&str; 10] = [
    "name",
    "mount",
    "files",
    "revision",
    "revision_status",
    "observed_head",
    "dirty",
    "reason",
    "revision_override",
    "source_revision",
];
const UNKNOWN_SOURCE_KEYS: [&str; 7] = [
    "schema_version",
    "kind",
    "status",
    "commit",
    "observed_head",
    "dirty",
    "reason",
];
const CAPTURED_SOURCE_KEYS: [&str; 8] = [
    "schema_version",
    "kind",
    "status",
    "commit",
    "observed_head",
    "dirty",
    "reason",
    "capture",
];
const FULL_CAPTURE_KEYS: [&str; 16] = [
    "captured_files",
    "matched_head_blobs",
    "modified_in_index_count",
    "modified_in_index",
    "modified_in_index_truncated",
    "untracked_in_index_count",
    "untracked_in_index",
    "untracked_in_index_truncated",
    "worktree_dirty_count",
    "worktree_dirty_sample",
    "worktree_dirty_sample_truncated",
    "head_before",
    "head_after",
    "head_changed_during_capture",
    "worktree_changed_during_capture",
    "source_fingerprint",
];
const REVISION_OVERRIDE_KEYS: [&str; 3] = ["source", "form", "declared_revision"];
const SELECTION_KEYS: [&str; 5] = [
    "schema_version",
    "kind",
    "mode",
    "selected_mounts",
    "captured_files",
];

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

fn git_bytes(root: &Path, args: &[&str]) -> Vec<u8> {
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
    output.stdout
}

fn init_repo(root: &Path, branch: &str) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "retained-ws@example.test"]);
    git(root, &["config", "user.name", "Retained Workspace Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    git(root, &["config", "core.precomposeunicode", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    git(
        root,
        &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
    );
}

fn write(root: &Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn remove(root: &Path, rel: &str) {
    let path = root.join(rel);
    if path.exists() {
        fs::remove_file(path).unwrap();
    }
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
            if entry.file_type().unwrap().is_dir() {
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

fn current_generation(index: &Path) -> String {
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn copy_dir_all(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            copy_dir_all(&path, &dst.join(entry.file_name()))?;
        } else {
            fs::copy(&path, dst.join(entry.file_name()))?;
        }
    }
    Ok(())
}

fn sqlite_rows(index: &Path, generation: &str) -> Vec<(String, String, i64, String)> {
    let db = index
        .join("generations")
        .join(generation)
        .join("index.sqlite");
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut stmt = conn
        .prepare("SELECT path, lang, size, hash FROM files ORDER BY path")
        .unwrap();
    stmt.query_map([], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

fn manifest_of(index: &Path, generation: &str) -> Value {
    let path = index
        .join("generations")
        .join(generation)
        .join("manifest.json");
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn exact_keys(value: &Value, keys: &[&str]) -> bool {
    value.as_object().is_some_and(|object| {
        object.len() == keys.len() && keys.iter().all(|key| object.contains_key(*key))
    })
}

fn source_fingerprint(files: &[(String, String)]) -> String {
    let mut sorted: Vec<&(String, String)> = files.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = blake3::Hasher::new();
    for (path, hash) in sorted {
        hasher.update(path.as_bytes());
        hasher.update(b"\0");
        hasher.update(hash.as_bytes());
        hasher.update(b"\n");
    }
    hasher.finalize().to_hex().to_string()
}

#[derive(Clone)]
struct RepoExpectation {
    mount: &'static str,
    name: &'static str,
    mode: RepoMode,
}

#[derive(Clone)]
enum RepoMode {
    Clean {
        commit: String,
    },
    Dirty {
        observed_head: String,
        modified: Vec<(String, String)>,
        untracked: Vec<(String, String)>,
        dirty_entries: Vec<String>,
    },
}

struct WorkspaceFixture {
    _tmp: TempDir,
    root: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    gen_c: String,
    commit_one_a: String,
    commit_two_a: String,
    commit_three_a: String,
    commit_two_b: String,
    commit_three_c: String,
    commit_two_live: String,
    current_before: Vec<u8>,
    index_baseline: BTreeMap<String, String>,
    workspace_baseline: BTreeMap<String, Vec<u8>>,
}

impl WorkspaceFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("workspace");
        let index = tmp.path().join("index");
        fs::create_dir_all(&root).unwrap();
        write(
            &root,
            ".repo/manifest.xml",
            br#"<manifest>
                 <project name="project/one" path="mount-one" revision="declared/main-one"/>
                 <project name="shared/project" path="mount-two" revision="declared/shared-two"/>
                 <project name="shared/project" path="mount-three" revision="declared/shared-three"/>
               </manifest>"#,
        );
        write(
            &root,
            ".repo/local_manifests/local.xml",
            br#"<manifest>
                 <extend-project name="project/one" revision="local/override-one"/>
               </manifest>"#,
        );

        let mount_one = root.join(MOUNT_ONE);
        init_repo(&mount_one, "actual-one");
        write(&mount_one, REL_SAME_C, CONTENT_ONE_A.as_bytes());
        let commit_one_a = commit_all(&mount_one, "mount-one A");

        let mount_two = root.join(MOUNT_TWO);
        init_repo(&mount_two, "actual-two");
        write(&mount_two, REL_SAME_C, CONTENT_TWO_A.as_bytes());
        let commit_two_a = commit_all(&mount_two, "mount-two A");

        let mount_three = root.join(MOUNT_THREE);
        init_repo(&mount_three, "actual-three");
        write(&mount_three, REL_SAME_C, CONTENT_THREE_A.as_bytes());
        let commit_three_a = commit_all(&mount_three, "mount-three A");

        // Generation A: clean three-mount full workspace (local override for
        // project/one; shared/project appears at two mounts with distinct real
        // commits).
        build_index(&IndexOptions::new(&root, &index)).unwrap();
        let gen_a = current_generation(&index);

        // Generation B: mount-one captured dirty (modified tracked + untracked
        // entering the index), mount-two clean new commit, mount-three clean
        // unchanged. Built in a fresh index so its immutable manifest has no
        // inherited parent import/selection metadata, then copied in.
        write(&mount_one, REL_SAME_C, CONTENT_ONE_B_DIRTY.as_bytes());
        write(
            &mount_one,
            REL_UNTRACKED_B,
            CONTENT_ONE_B_UNTRACKED.as_bytes(),
        );
        write(&mount_two, REL_SAME_C, CONTENT_TWO_B.as_bytes());
        let commit_two_b = commit_all(&mount_two, "mount-two B");
        let index_b_build = tmp.path().join("index-b-build");
        build_index(&IndexOptions::new(&root, &index_b_build)).unwrap();
        let gen_b = current_generation(&index_b_build);
        let current_b_before = fs::read(index_b_build.join("CURRENT")).unwrap();
        let src_b = index_b_build.join("generations").join(&gen_b);
        let dst_b = index.join("generations").join(&gen_b);
        copy_dir_all(&src_b, &dst_b).unwrap();
        fs::write(index.join("CURRENT"), &current_b_before).unwrap();

        // Restore mount-one, then Generation C: explicit mount subset
        // [mount-one, mount-three] with mount-three at a new real commit.
        git(&mount_one, &["checkout", "--", REL_SAME_C]);
        remove(&mount_one, REL_UNTRACKED_B);
        write(&mount_three, REL_SAME_C, CONTENT_THREE_C.as_bytes());
        let commit_three_c = commit_all(&mount_three, "mount-three C");
        let index_c_build = tmp.path().join("index-c-build");
        let mut options_c = IndexOptions::new(&root, &index_c_build);
        options_c.selected_mounts = Some(vec![MOUNT_ONE.to_string(), MOUNT_THREE.to_string()]);
        build_index(&options_c).unwrap();
        let gen_c = current_generation(&index_c_build);
        let src_c = index_c_build.join("generations").join(&gen_c);
        let dst_c = index.join("generations").join(&gen_c);
        copy_dir_all(&src_c, &dst_c).unwrap();
        fs::write(index.join("CURRENT"), &current_b_before).unwrap();
        assert_ne!(gen_a, gen_b);
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_a, gen_c);

        // Live HEAD/worktree changes after every build must never alter any
        // already captured generation. mount-two gets a new committed HEAD,
        // mount-one becomes dirty, and CURRENT stays at B while default A is
        // served by the retained service.
        write(&mount_two, REL_SAME_C, CONTENT_TWO_LIVE.as_bytes());
        let commit_two_live = commit_all(&mount_two, "mount-two live HEAD");
        write(&mount_one, REL_SAME_C, CONTENT_ONE_LIVE_DIRTY.as_bytes());
        write(
            &mount_one,
            "src/live_untracked.c",
            CONTENT_LIVE_UNTRACKED.as_bytes(),
        );
        assert_eq!(current_generation(&index), gen_b);
        let index_baseline = fingerprint_tree(&index);
        let workspace_baseline = tree_snapshot_excluding(&root, &[".git"]);
        Self {
            _tmp: tmp,
            root,
            index,
            gen_a,
            gen_b,
            gen_c,
            commit_one_a,
            commit_two_a,
            commit_three_a,
            commit_two_b,
            commit_three_c,
            commit_two_live,
            current_before: current_b_before,
            index_baseline,
            workspace_baseline,
        }
    }

    fn expectations(&self) -> BTreeMap<String, Vec<RepoExpectation>> {
        let mut a = BTreeMap::new();
        a.insert(
            self.gen_a.clone(),
            vec![
                RepoExpectation {
                    mount: MOUNT_ONE,
                    name: PROJECT_ONE,
                    mode: RepoMode::Clean {
                        commit: self.commit_one_a.clone(),
                    },
                },
                RepoExpectation {
                    mount: MOUNT_THREE,
                    name: PROJECT_SHARED,
                    mode: RepoMode::Clean {
                        commit: self.commit_three_a.clone(),
                    },
                },
                RepoExpectation {
                    mount: MOUNT_TWO,
                    name: PROJECT_SHARED,
                    mode: RepoMode::Clean {
                        commit: self.commit_two_a.clone(),
                    },
                },
            ],
        );
        a.insert(
            self.gen_b.clone(),
            vec![
                RepoExpectation {
                    mount: MOUNT_ONE,
                    name: PROJECT_ONE,
                    mode: RepoMode::Dirty {
                        observed_head: self.commit_one_a.clone(),
                        modified: vec![(
                            REL_SAME_C.to_string(),
                            blake3::hash(CONTENT_ONE_B_DIRTY.as_bytes())
                                .to_hex()
                                .to_string(),
                        )],
                        untracked: vec![(
                            REL_UNTRACKED_B.to_string(),
                            blake3::hash(CONTENT_ONE_B_UNTRACKED.as_bytes())
                                .to_hex()
                                .to_string(),
                        )],
                        dirty_entries: vec![
                            format!(" M {REL_SAME_C}"),
                            format!("?? {REL_UNTRACKED_B}"),
                        ],
                    },
                },
                RepoExpectation {
                    mount: MOUNT_THREE,
                    name: PROJECT_SHARED,
                    mode: RepoMode::Clean {
                        commit: self.commit_three_a.clone(),
                    },
                },
                RepoExpectation {
                    mount: MOUNT_TWO,
                    name: PROJECT_SHARED,
                    mode: RepoMode::Clean {
                        commit: self.commit_two_b.clone(),
                    },
                },
            ],
        );
        a.insert(
            self.gen_c.clone(),
            vec![
                RepoExpectation {
                    mount: MOUNT_ONE,
                    name: PROJECT_ONE,
                    mode: RepoMode::Clean {
                        commit: self.commit_one_a.clone(),
                    },
                },
                RepoExpectation {
                    mount: MOUNT_THREE,
                    name: PROJECT_SHARED,
                    mode: RepoMode::Clean {
                        commit: self.commit_three_c.clone(),
                    },
                },
            ],
        );
        a
    }

    fn assert_readonly_unchanged(&self) {
        assert_eq!(
            fs::read(self.index.join("CURRENT")).unwrap(),
            self.current_before
        );
        assert_eq!(fingerprint_tree(&self.index), self.index_baseline);
        assert_eq!(
            tree_snapshot_excluding(&self.root, &[".git"]),
            self.workspace_baseline
        );
    }

    fn assert_live_drifted(&self) {
        assert_eq!(
            git(&self.root.join(MOUNT_TWO), &["rev-parse", "HEAD"]),
            self.commit_two_live
        );
        assert_ne!(self.commit_two_live, self.commit_two_b);
        assert_eq!(
            git(&self.root.join(MOUNT_ONE), &["rev-parse", "HEAD"]),
            self.commit_one_a
        );
        assert!(!git(
            &self.root.join(MOUNT_ONE),
            &["status", "--porcelain=v1", "--untracked-files=all"]
        )
        .is_empty());
        assert_eq!(current_generation(&self.index), self.gen_b);
    }
}

fn parse_unknown_source_reason(value: &Value, expected_reason_part: &str) {
    assert!(
        exact_keys(value, &UNKNOWN_SOURCE_KEYS),
        "unknown source shape: {value}"
    );
    assert_eq!(value["schema_version"], 1, "{value}");
    assert_eq!(value["kind"], "unknown", "{value}");
    assert_eq!(value["status"], "unknown", "{value}");
    assert!(value["commit"].is_null(), "{value}");
    assert!(value["observed_head"].is_null(), "{value}");
    assert!(value["dirty"].is_null(), "{value}");
    assert!(
        value["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains(expected_reason_part)),
        "{value}"
    );
}

fn expected_clean_source(commit: &str, files: &[(String, String)]) -> Value {
    let modified: Vec<String> = Vec::new();
    let untracked: Vec<String> = Vec::new();
    json!({
        "schema_version": 1,
        "kind": "git",
        "status": "clean",
        "commit": commit,
        "observed_head": commit,
        "dirty": false,
        "reason": "captured indexed files match HEAD tree blobs; worktree stayed clean before and after capture",
        "capture": {
            "captured_files": files.len(),
            "matched_head_blobs": files.len(),
            "modified_in_index_count": modified.len(),
            "modified_in_index": modified,
            "modified_in_index_truncated": false,
            "untracked_in_index_count": untracked.len(),
            "untracked_in_index": untracked,
            "untracked_in_index_truncated": false,
            "worktree_dirty_count": 0,
            "worktree_dirty_sample": Vec::<String>::new(),
            "worktree_dirty_sample_truncated": false,
            "head_before": commit,
            "head_after": commit,
            "head_changed_during_capture": false,
            "worktree_changed_during_capture": false,
            "source_fingerprint": source_fingerprint(files),
        }
    })
}

fn expected_dirty_source(
    observed_head: &str,
    all_files: &[(String, String)],
    modified: &[(String, String)],
    untracked: &[(String, String)],
    dirty_entries: &[String],
) -> Value {
    let modified_paths: Vec<String> = modified.iter().map(|(path, _)| path.clone()).collect();
    let untracked_paths: Vec<String> = untracked.iter().map(|(path, _)| path.clone()).collect();
    let reason = format!(
        "git worktree has {} dirty status entries; {} untracked file(s) entered the index; {} indexed file(s) differ from HEAD blobs",
        dirty_entries.len(),
        untracked.len(),
        modified.len()
    );
    json!({
        "schema_version": 1,
        "kind": "git",
        "status": "dirty",
        "commit": null,
        "observed_head": observed_head,
        "dirty": true,
        "reason": reason,
        "capture": {
            "captured_files": all_files.len(),
            "matched_head_blobs": all_files.len() - modified.len() - untracked.len(),
            "modified_in_index_count": modified.len(),
            "modified_in_index": modified_paths,
            "modified_in_index_truncated": false,
            "untracked_in_index_count": untracked.len(),
            "untracked_in_index": untracked_paths,
            "untracked_in_index_truncated": false,
            "worktree_dirty_count": dirty_entries.len(),
            "worktree_dirty_sample": dirty_entries,
            "worktree_dirty_sample_truncated": false,
            "head_before": observed_head,
            "head_after": observed_head,
            "head_changed_during_capture": false,
            "worktree_changed_during_capture": false,
            "source_fingerprint": source_fingerprint(all_files),
        }
    })
}

/// Independent workspace oracle built from the immutable generation manifest,
/// raw SQLite file rows and raw Git commit objects / recorded captured bytes.
/// Never reads or derives from an HTTP payload.
fn workspace_oracle(fx: &WorkspaceFixture, generation: &str) -> Value {
    let manifest = manifest_of(&fx.index, generation);
    let rows = sqlite_rows(&fx.index, generation);
    let all_files: Vec<(String, String)> = rows
        .iter()
        .map(|(path, _lang, _size, hash)| (path.clone(), hash.clone()))
        .collect();
    assert_eq!(
        manifest["files"].as_u64().unwrap() as usize,
        rows.len(),
        "manifest/SQLite file count mismatch"
    );
    let expectations = fx.expectations();
    let expected_repos = expectations.get(generation).unwrap_or_else(|| {
        panic!("unknown fixture generation {generation}");
    });
    let expected_mounts: Vec<&str> = expected_repos.iter().map(|repo| repo.mount).collect();

    // Root itself is deliberately not a Git work tree.
    assert!(!fx.root.join(".git").exists());
    let expected_root_source = json!({
        "schema_version": 1,
        "kind": "directory",
        "status": "unknown",
        "commit": null,
        "observed_head": null,
        "dirty": null,
        "reason": "not a git work tree; no source revision provenance was captured",
        "capture": {
            "captured_files": all_files.len(),
            "matched_head_blobs": 0,
            "modified_in_index_count": 0,
            "modified_in_index": Vec::<String>::new(),
            "modified_in_index_truncated": false,
            "untracked_in_index_count": 0,
            "untracked_in_index": Vec::<String>::new(),
            "untracked_in_index_truncated": false,
            "worktree_dirty_count": 0,
            "worktree_dirty_sample": Vec::<String>::new(),
            "worktree_dirty_sample_truncated": false,
            "head_before": null,
            "head_after": null,
            "head_changed_during_capture": false,
            "worktree_changed_during_capture": false,
            "source_fingerprint": source_fingerprint(&all_files),
        }
    });
    assert_eq!(
        manifest["source_revision"], expected_root_source,
        "manifest root source_revision must match raw directory/SQLite oracle"
    );

    let manifest_meta = &manifest["workspace_repositories"];
    assert_eq!(manifest_meta["schema_version"], 1, "{manifest_meta}");
    assert_eq!(
        manifest_meta["kind"], "openxref-workspace-repositories",
        "{manifest_meta}"
    );
    assert_eq!(
        manifest_meta["mode"], "repo_manifest_mounts",
        "{manifest_meta}"
    );
    let manifest_entries = manifest_meta["repositories"].as_array().unwrap();
    assert_eq!(
        manifest_entries.len(),
        expected_repos.len(),
        "manifest repository count"
    );

    let mut repositories = Vec::new();
    for (index, expected) in expected_repos.iter().enumerate() {
        let entry = &manifest_entries[index];
        assert_eq!(entry["mount"], expected.mount, "{entry}");
        assert_eq!(entry["name"], expected.name, "{entry}");
        let prefix = format!("{}/", expected.mount);
        let mount_rows: Vec<&(String, String, i64, String)> = rows
            .iter()
            .filter(|(path, ..)| path.starts_with(&prefix))
            .collect();
        let mount_files: Vec<(String, String)> = mount_rows
            .iter()
            .map(|(path, _lang, _size, hash)| {
                (
                    path.strip_prefix(&prefix).unwrap().to_string(),
                    hash.clone(),
                )
            })
            .collect();
        assert_eq!(
            entry["files"].as_u64().unwrap() as usize,
            mount_rows.len(),
            "manifest files mismatch for {}",
            expected.mount
        );
        assert_eq!(
            entry["source_revision"],
            match &expected.mode {
                RepoMode::Clean { commit } => expected_clean_source(commit, &mount_files),
                RepoMode::Dirty {
                    observed_head,
                    modified,
                    untracked,
                    dirty_entries,
                } => expected_dirty_source(
                    observed_head,
                    &mount_files,
                    modified,
                    untracked,
                    dirty_entries,
                ),
            },
            "manifest source_revision mismatch for {}",
            expected.mount
        );
        let expected_override = if expected.mount == MOUNT_ONE {
            json!({
                "source": "local_manifest",
                "form": "extend_project",
                "declared_revision": "local/override-one",
            })
        } else {
            Value::Null
        };
        assert_eq!(
            entry["revision_override"], expected_override,
            "manifest revision_override mismatch for {}",
            expected.mount
        );
        let source = entry["source_revision"].clone();
        let status = source["status"].as_str().unwrap();
        let revision = if status == "clean" {
            source["commit"].clone()
        } else {
            Value::String("unknown".to_string())
        };
        // Raw Git verification of clean captured blobs against the exact
        // commit recorded in the generation manifest.
        if let RepoMode::Clean { ref commit } = expected.mode {
            assert_eq!(
                git(
                    &fx.root.join(expected.mount),
                    &["rev-parse", &format!("{commit}^{{commit}}")]
                ),
                *commit,
                "recorded commit must exist in the real git repository"
            );
            for (rel, hash) in &mount_files {
                let blob = git_bytes(
                    &fx.root.join(expected.mount),
                    &["show", &format!("{commit}:{rel}")],
                );
                assert_eq!(
                    blake3::hash(&blob).to_hex().as_str(),
                    hash.as_str(),
                    "raw Git blob mismatch for {}@{commit}:{rel}",
                    expected.mount
                );
                let size = mount_rows
                    .iter()
                    .find(|(path, ..)| path == &format!("{prefix}{rel}"))
                    .unwrap()
                    .2;
                assert_eq!(blob.len() as i64, size, "blob size mismatch");
            }
        }
        // Dirty captured mount: verify SQLite hashes against the recorded
        // captured bytes (untracked/modified content never committed).
        if let RepoMode::Dirty {
            ref observed_head,
            ref modified,
            ref untracked,
            ..
        } = expected.mode
        {
            if expected.mount == MOUNT_ONE {
                let modified_row = mount_rows
                    .iter()
                    .find(|(path, ..)| path == &format!("{prefix}{REL_SAME_C}"))
                    .unwrap();
                assert_eq!(
                    blake3::hash(CONTENT_ONE_B_DIRTY.as_bytes())
                        .to_hex()
                        .as_str(),
                    modified_row.3
                );
                assert_eq!(CONTENT_ONE_B_DIRTY.len() as i64, modified_row.2);
                let untracked_row = mount_rows
                    .iter()
                    .find(|(path, ..)| path == &format!("{prefix}{REL_UNTRACKED_B}"))
                    .unwrap();
                assert_eq!(
                    blake3::hash(CONTENT_ONE_B_UNTRACKED.as_bytes())
                        .to_hex()
                        .as_str(),
                    untracked_row.3
                );
                assert_eq!(CONTENT_ONE_B_UNTRACKED.len() as i64, untracked_row.2);
                assert_eq!(modified.len(), 1);
                assert_eq!(untracked.len(), 1);
            }
            assert!(git(
                &fx.root.join(expected.mount),
                &["cat-file", "-e", &format!("{observed_head}^{{commit}}")]
            )
            .is_empty());
        }
        repositories.push(json!({
            "name": expected.name,
            "mount": expected.mount,
            "files": mount_rows.len(),
            "revision": revision,
            "revision_status": status,
            "observed_head": source["observed_head"].clone(),
            "dirty": source["dirty"].clone(),
            "reason": source["reason"].clone(),
            "revision_override": expected_override,
            "source_revision": source,
        }));
    }

    let expected_selection = if generation == fx.gen_c {
        json!({
            "schema_version": 1,
            "kind": "openxref-manifest-mount-subset",
            "mode": "explicit_mounts",
            "selected_mounts": [MOUNT_ONE, MOUNT_THREE],
            "captured_files": rows.len(),
        })
    } else {
        Value::Null
    };
    if generation == fx.gen_c {
        assert_eq!(
            manifest_meta["selection"], expected_selection,
            "manifest selection must match explicit mount subset oracle"
        );
        let mut selected: Vec<&str> = expected_mounts.clone();
        selected.sort();
        assert_eq!(
            selected,
            vec![MOUNT_ONE, MOUNT_THREE],
            "selection covers only captured mounts"
        );
    } else {
        assert!(
            manifest_meta.get("selection").is_none(),
            "full-workspace generations carry no selection block"
        );
    }
    let _: BTreeSet<&str> = expected_mounts.iter().copied().collect();

    let build = xref_index::build_info();
    json!({
        "snapshot_id": generation,
        "generation": generation,
        "repositories": repositories,
        "selection": expected_selection,
        "source_revision": expected_root_source,
        "runtime_build": {
            "version": build.version,
            "commit": build.commit,
            "dirty": build.dirty,
            "index_format": build.index_format,
        },
    })
}

fn assert_workspace_shape(value: &Value) {
    assert!(
        exact_keys(value, &TOP_LEVEL_KEYS),
        "workspace top-level keys: {value}"
    );
    for repo in value["repositories"].as_array().unwrap() {
        assert!(exact_keys(repo, &REPO_KEYS), "repository keys: {repo}");
        assert!(
            exact_keys(&repo["source_revision"], &CAPTURED_SOURCE_KEYS),
            "{repo}"
        );
        assert!(
            exact_keys(&repo["source_revision"]["capture"], &FULL_CAPTURE_KEYS),
            "{repo}"
        );
        if let Some(override_value) = repo["revision_override"].as_object() {
            assert!(exact_keys(
                &Value::Object(override_value.clone()),
                &REVISION_OVERRIDE_KEYS
            ));
        }
    }
    if !value["selection"].is_null() {
        assert!(exact_keys(&value["selection"], &SELECTION_KEYS));
    }
    if value["source_revision"]["status"] == "unknown" {
        assert!(exact_keys(&value["source_revision"], &CAPTURED_SOURCE_KEYS));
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

async fn start_default_workspace_http(
    index: &Path,
    generation: &str,
) -> (u16, tokio::task::JoinHandle<()>) {
    let pool = SearcherPool::open_generation(index, generation, 2).unwrap();
    let app = xref_server::router_with_workers(pool, None, 2, Vec::new());
    start_router(app).await
}

fn start_workspace_router(service: &Arc<RetainedService>, old: &str, new: &str) -> axum::Router {
    workspace_router(Arc::clone(service), old, new).unwrap()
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

async fn http_raw(
    port: u16,
    method: &str,
    target: &str,
    extra_header: Option<&str>,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut headers = format!(
        "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n"
    );
    if let Some(extra) = extra_header {
        headers.push_str(extra.trim_end_matches(['\r', '\n']));
        headers.push_str("\r\n");
    }
    headers.push_str("\r\n");
    tokio::time::timeout(Duration::from_secs(20), async move {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        stream.write_all(headers.as_bytes()).await.unwrap();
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
) -> (u16, Vec<(String, String)>, Vec<u8>, Value) {
    let (status, headers, raw) = http_raw(port, method, target, None).await;
    let value = if raw.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&raw).unwrap_or(Value::Null)
    };
    (status, headers, raw, value)
}

/// Compare retained and standalone workspace HTTP responses excluding only the
/// per-request dynamic Date header (status/content-type/content-length/exact
/// body bytes must match).
async fn parity_raw(
    port: u16,
    default_port: u16,
    method: &str,
    target: &str,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let (status, headers, body) = http_raw(port, method, target, None).await;
    let (default_status, default_headers, default_body) =
        http_raw(default_port, method, target, None).await;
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
    let value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    (status, value, body)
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

async fn parity_typed_error(
    port: u16,
    default_port: u16,
    target: &str,
    expected_status: u16,
    expected_code: &str,
) -> Value {
    let (status, _headers, _raw, body) = http_json(port, "GET", target).await;
    assert_error_envelope(status, &body, expected_status, expected_code);
    let (default_status, _default_headers, _default_raw, default_body) =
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

async fn gate_workspace_response_first_frame(
    AxumState(gate): AxumState<BodyGate>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let gate_this = request.method() == axum::http::Method::GET
        && request.uri().path() == WORKSPACE_ROUTE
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

async fn raw_get_with_extra_header(
    port: u16,
    target: &str,
    extra_header: &str,
) -> tokio::net::TcpStream {
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let extra_header = extra_header.trim_end_matches(['\r', '\n']);
    let header = format!(
        "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\n{extra_header}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(header.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
    stream
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_workspace_real_git_abc_oracle_parity_routes_pins_and_validation() {
    let fx = WorkspaceFixture::new();
    fx.assert_live_drifted();
    let service = RetainedService::new(
        &fx.index,
        &fx.root,
        service_options(2, 2, 2, Duration::from_secs(2)),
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
    let app = start_workspace_router(&service, &fx.gen_a, &fx.gen_b);
    let pin_a = query_encode(&fx.gen_a);
    let pin_b = query_encode(&fx.gen_b);
    let pin_c = query_encode(&fx.gen_c);

    // Invalid fixed-pair syntax is rejected by the new constructor before state.
    match workspace_router(Arc::clone(&service), "bad/pin", &fx.gen_b).unwrap_err() {
        RetainedServiceError::Registry(PoolRegistryError::InvalidGeneration { reason, .. }) => {
            assert!(reason.contains("old_snapshot_id"), "{reason}");
        }
        other => panic!("unexpected constructor error: {other:?}"),
    }
    // Invalid fixed-pair syntax also fails closed with an empty new generation.
    assert!(workspace_router(Arc::clone(&service), &fx.gen_a, "").is_err());

    // New constructor mounts the previous 29 GET routes, POST context and the
    // 30th route GET workspace; previously unmounted default/admin paths stay
    // 404.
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
        STATS_ROUTE,
        WORKSPACE_ROUTE,
    ] {
        let status = oneshot_status(app.clone(), "GET", path).await;
        assert_ne!(
            status,
            StatusCode::NOT_FOUND,
            "new route set missing {path}"
        );
    }
    assert_ne!(
        oneshot_status(app.clone(), "POST", "/api/v1/context").await,
        StatusCode::NOT_FOUND
    );
    for path in [
        "/api/v1/health",
        "/api/v1/capabilities",
        "/api/v1/snapshots",
        "/api/v1/admin",
        "/api/v1/gc",
    ] {
        assert_eq!(
            oneshot_status(app.clone(), "GET", path).await,
            StatusCode::NOT_FOUND,
            "unmounted route {path} must stay 404"
        );
    }
    for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(WORKSPACE_ROUTE)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "{method}"
        );
        assert!(
            response
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .is_empty(),
            "{method}"
        );
    }

    let (port, server) = start_router(app).await;
    let (default_a_port, default_a) = start_default_workspace_http(&fx.index, &fx.gen_a).await;
    let (default_b_port, default_b) = start_default_workspace_http(&fx.index, &fx.gen_b).await;
    let (default_c_port, default_c) = start_default_workspace_http(&fx.index, &fx.gen_c).await;

    let oracle_a = workspace_oracle(&fx, &fx.gen_a);
    let oracle_b = workspace_oracle(&fx, &fx.gen_b);
    let oracle_c = workspace_oracle(&fx, &fx.gen_c);
    assert_workspace_shape(&oracle_a);
    assert_workspace_shape(&oracle_b);
    assert_workspace_shape(&oracle_c);
    assert_ne!(oracle_a["repositories"], oracle_b["repositories"]);
    assert_ne!(oracle_b["repositories"], oracle_c["repositories"]);
    assert_eq!(oracle_a["selection"], Value::Null);
    assert_eq!(oracle_b["selection"], Value::Null);
    assert_eq!(
        oracle_c["selection"]["selected_mounts"],
        json!([MOUNT_ONE, MOUNT_THREE])
    );
    assert_eq!(oracle_c["selection"]["captured_files"], 2);
    assert_eq!(oracle_a["source_revision"]["kind"], "directory");
    assert_eq!(oracle_a["source_revision"]["status"], "unknown");
    assert_eq!(oracle_b["source_revision"]["kind"], "directory");
    assert_eq!(oracle_b["source_revision"]["status"], "unknown");
    assert_eq!(oracle_b["source_revision"]["capture"]["captured_files"], 4);
    assert_eq!(
        oracle_b["source_revision"]["capture"]["source_fingerprint"],
        source_fingerprint(
            &sqlite_rows(&fx.index, &fx.gen_b)
                .iter()
                .map(|(path, _lang, _size, hash)| (path.clone(), hash.clone()))
                .collect::<Vec<_>>()
        )
    );
    assert_ne!(
        oracle_b["source_revision"]["capture"]["source_fingerprint"],
        oracle_a["source_revision"]["capture"]["source_fingerprint"]
    );
    // Same project name at two mounts with distinct real commits; declared
    // local override never replaces the actual commit.
    let a_repos = oracle_a["repositories"].as_array().unwrap();
    let two_a = a_repos.iter().find(|r| r["mount"] == MOUNT_TWO).unwrap();
    let three_a = a_repos.iter().find(|r| r["mount"] == MOUNT_THREE).unwrap();
    assert_eq!(two_a["name"], PROJECT_SHARED);
    assert_eq!(three_a["name"], PROJECT_SHARED);
    assert_ne!(two_a["revision"], three_a["revision"]);
    let one_a = a_repos.iter().find(|r| r["mount"] == MOUNT_ONE).unwrap();
    assert_eq!(
        one_a["revision_override"],
        json!({
            "source": "local_manifest",
            "form": "extend_project",
            "declared_revision": "local/override-one"
        })
    );
    assert_eq!(one_a["revision"], fx.commit_one_a);
    let b_one = oracle_b["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["mount"] == MOUNT_ONE)
        .unwrap();
    assert_eq!(b_one["revision_status"], "dirty");
    assert_eq!(b_one["revision"], "unknown");
    assert!(b_one["source_revision"]["commit"].is_null());
    assert_eq!(b_one["source_revision"]["observed_head"], fx.commit_one_a);
    assert_eq!(
        b_one["source_revision"]["capture"]["untracked_in_index"][0],
        REL_UNTRACKED_B
    );
    assert_eq!(
        b_one["source_revision"]["capture"]["modified_in_index"][0],
        REL_SAME_C
    );
    // The live dirty/HEAD-drifted worktree is never read: standalone loaded B
    // equals the raw commit B oracle.
    let (status, _direct_b_headers, _direct_b_raw, direct_b) =
        http_json(default_b_port, "GET", WORKSPACE_ROUTE).await;
    assert_eq!(status, 200, "{direct_b}");
    assert_eq!(direct_b, oracle_b);

    // Missing pin captures the current resident default once (A initially),
    // explicit raw A/B pins capture their resident generations, and success
    // bytes/content-type/content-length match same-pin standalone HTTP.
    let (status, missing_a, body_a) = parity_get(port, default_a_port, WORKSPACE_ROUTE).await;
    assert_eq!(status, 200, "{missing_a}");
    assert_workspace_shape(&missing_a);
    assert_eq!(missing_a, oracle_a);
    assert_eq!(missing_a["snapshot_id"], fx.gen_a);
    assert_eq!(missing_a["generation"], fx.gen_a);
    let (status, explicit_a, explicit_a_body) = parity_get(
        port,
        default_a_port,
        &format!("{WORKSPACE_ROUTE}?snapshot_id={pin_a}"),
    )
    .await;
    assert_eq!(status, 200, "{explicit_a}");
    assert_eq!(explicit_a, oracle_a);
    assert_eq!(explicit_a_body, body_a);
    let (status, explicit_b, _body_b) = parity_get(
        port,
        default_b_port,
        &format!("{WORKSPACE_ROUTE}?snapshot_id={pin_b}"),
    )
    .await;
    assert_eq!(status, 200, "{explicit_b}");
    assert_eq!(explicit_b, oracle_b);

    // Unknown query parameters are ignored exactly like V1Workspace/ApiQuery.
    for target in [
        format!("{WORKSPACE_ROUTE}?future=1&foo=bar"),
        format!("{WORKSPACE_ROUTE}?snapshot_id={pin_a}&future=2"),
    ] {
        let (status, payload, _) = parity_get(port, default_a_port, &target).await;
        assert_eq!(status, 200, "{target}: {payload}");
        assert_eq!(payload, oracle_a, "{target}");
    }

    // Query/pin/percent/UTF-8 semantics inherit V1Workspace/ApiQuery exactly.
    for (target, expected_status, expected_code) in [
        (
            format!("{WORKSPACE_ROUTE}?snapshot_id=wrong"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{WORKSPACE_ROUTE}?snapshot_id="),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{WORKSPACE_ROUTE}?snapshot_id=%20"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{WORKSPACE_ROUTE}?snapshot_id=%20{pin_a}%20"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{WORKSPACE_ROUTE}?snapshot_id=%ZZ"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{WORKSPACE_ROUTE}?snapshot_id=%FF"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{WORKSPACE_ROUTE}?snapshot_id=%E4%B8"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{WORKSPACE_ROUTE}?snapshot_id=CURRENT"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{WORKSPACE_ROUTE}?snapshot_id={pin_c}"),
            409,
            "snapshot_mismatch",
        ),
        (
            format!("{WORKSPACE_ROUTE}?snapshot_id={pin_a}&snapshot_id={pin_a}"),
            400,
            "bad_request",
        ),
    ] {
        parity_typed_error(
            port,
            default_a_port,
            &target,
            expected_status,
            expected_code,
        )
        .await;
    }
    // Duplicate query is produced by the shared extractor before any admission.
    let before_reject = service.admission_stats();
    let (dup_status, _h, _dup_raw, dup_body) = http_json(
        port,
        "GET",
        &format!("{WORKSPACE_ROUTE}?snapshot_id={pin_a}&snapshot_id={pin_a}"),
    )
    .await;
    assert_error_envelope(dup_status, &dup_body, 400, "bad_request");
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_reject.executions_started_total
    );

    // HEAD uses axum's default GET fallback: identical success headers and
    // empty body; errors stay bodyless; no worker/lease leaks.
    for (target, default_port) in [
        (WORKSPACE_ROUTE.to_string(), default_a_port),
        (
            format!("{WORKSPACE_ROUTE}?snapshot_id={pin_a}"),
            default_a_port,
        ),
        (
            format!("{WORKSPACE_ROUTE}?snapshot_id={pin_b}"),
            default_b_port,
        ),
    ] {
        let (_, _, get_body) = parity_raw(port, default_port, "GET", &target).await;
        let (status, headers, head_body) = parity_raw(port, default_port, "HEAD", &target).await;
        assert_eq!(status, 200, "{target}");
        assert_eq!(
            header_value(&headers, "content-type"),
            Some("application/json")
        );
        assert_eq!(
            header_value(&headers, "content-length").and_then(|v| v.parse::<usize>().ok()),
            Some(get_body.len()),
            "{target}"
        );
        assert!(head_body.is_empty(), "{target}");
    }
    let before_head_bad = service.admission_stats();
    let (head_bad_status, _hh, head_bad_raw, _head_bad_body) = http_json(
        port,
        "HEAD",
        &format!("{WORKSPACE_ROUTE}?snapshot_id=wrong"),
    )
    .await;
    assert_eq!(head_bad_status, 409);
    assert!(head_bad_raw.is_empty());
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_head_bad.executions_started_total
    );
    wait_admission_idle(&service).await;

    // Default switch changes discovery for missing pin, not explicit A.
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let (status, missing_b, _) = parity_get(port, default_b_port, WORKSPACE_ROUTE).await;
    assert_eq!(status, 200, "{missing_b}");
    assert_eq!(missing_b, oracle_b);
    let (status, still_a, _) = parity_get(
        port,
        default_a_port,
        &format!("{WORKSPACE_ROUTE}?snapshot_id={pin_a}"),
    )
    .await;
    assert_eq!(status, 200, "{still_a}");
    assert_eq!(still_a, oracle_a);
    // Nonresident C still never cold-loads or falls back after default switch.
    let before_c = service.admission_stats();
    let (c_status, _ch, _craw, c_error) = http_json(
        port,
        "GET",
        &format!("{WORKSPACE_ROUTE}?snapshot_id={pin_c}"),
    )
    .await;
    assert_error_envelope(c_status, &c_error, 409, "snapshot_mismatch");
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_c.executions_started_total
    );

    // Capacity/resident transitions: release A, pin C, verify C (explicit
    // mount subset selection) via retained/standalone parity, then restore A.
    assert!(service.release_resident(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (status, explicit_c, _) = parity_get(
        port,
        default_c_port,
        &format!("{WORKSPACE_ROUTE}?snapshot_id={pin_c}"),
    )
    .await;
    assert_eq!(status, 200, "{explicit_c}");
    assert_eq!(explicit_c, oracle_c);
    assert_eq!(explicit_c["snapshot_id"], fx.gen_c);
    assert_eq!(explicit_c["selection"]["captured_files"], 2);
    assert!(service.release_resident(&fx.gen_c).unwrap());
    drop(service.pin_generation(&fx.gen_a).unwrap());
    wait_admission_idle(&service).await;
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    stop_router(server).await;
    stop_router(default_a).await;
    stop_router(default_b).await;
    stop_router(default_c).await;
    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_workspace_deadline_constructors_old_routes_and_head_parity() {
    let fx = WorkspaceFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.root,
        service_options(2, 2, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let normal = start_workspace_router(&service, &fx.gen_a, &fx.gen_b);
    let zero =
        workspace_router_deadline(Arc::clone(&service), &fx.gen_a, &fx.gen_b, Duration::ZERO)
            .unwrap();
    let (normal_port, normal_server) = start_router(normal.clone()).await;
    let (zero_port, zero_server) = start_router(zero.clone()).await;
    let (default_port, default_server) = start_default_workspace_http(&fx.index, &fx.gen_a).await;
    let pin_a = query_encode(&fx.gen_a);
    let target = format!("{WORKSPACE_ROUTE}?snapshot_id={pin_a}");
    let (status, payload, normal_body) = parity_get(normal_port, default_port, &target).await;
    assert_eq!(status, 200, "{payload}");
    let oracle_a = workspace_oracle(&fx, &fx.gen_a);
    assert_eq!(payload, oracle_a);
    let (zero_status, zero_payload, zero_body) = parity_get(zero_port, default_port, &target).await;
    assert_eq!(zero_status, 200, "{zero_payload}");
    assert_eq!(zero_payload, payload);
    assert_eq!(zero_body, normal_body);

    // Neighboring stats remains available on both workspace constructors and
    // returns the fixed-generation A stats payload.
    for (label, port) in [("default", normal_port), ("zero_deadline", zero_port)] {
        let (stats_status, _sh, _sraw, stats_payload) =
            http_json(port, "GET", &format!("{STATS_ROUTE}?snapshot_id={pin_a}")).await;
        assert_eq!(stats_status, 200, "{label}: {stats_payload}");
        assert_eq!(stats_payload["snapshot_id"], fx.gen_a, "{label}");
        assert_eq!(stats_payload["files"], 3, "{label}");
    }
    // Context route remains mounted (POST reaches the shared typed handler).
    for app in [normal.clone(), zero.clone()] {
        assert_ne!(
            oneshot_status(app, "POST", "/api/v1/context").await,
            StatusCode::NOT_FOUND
        );
    }

    // All 55 old public constructors (53 pre-#250 plus the 2 #250 stats
    // constructors) keep workspace absent (404).
    for (label, old_app) in old_constructor_apps_55(&service) {
        assert_eq!(
            oneshot_status(old_app, "GET", WORKSPACE_ROUTE).await,
            StatusCode::NOT_FOUND,
            "old constructor {label} must keep workspace absent"
        );
    }
    // Both new constructors expose workspace.
    for (label, app) in [("default", normal), ("zero_deadline", zero)] {
        assert_ne!(
            oneshot_status(app, "GET", WORKSPACE_ROUTE).await,
            StatusCode::NOT_FOUND,
            "{label}"
        );
    }
    wait_admission_idle(&service).await;
    stop_router(normal_server).await;
    stop_router(zero_server).await;
    stop_router(default_server).await;
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
}

fn old_constructor_apps_55(service: &Arc<RetainedService>) -> Vec<(&'static str, axum::Router)> {
    let mut apps = vec![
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
        ("old_49", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_router(Arc::clone(service), "gen-old", "gen-new").unwrap()),
        ("old_50", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_router_with_deadline(Arc::clone(service), "gen-old", "gen-new", Duration::from_secs(5)).unwrap()),
        ("old_51", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_router_with_deadline_and_budget(Arc::clone(service), "gen-old", "gen-new", Duration::from_secs(5), xref_index::search::AstPlannerBudget::default()).unwrap()),
        ("old_52", xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_router_with_context_deadline(Arc::clone(service), "gen-old", "gen-new", std::time::Instant::now()).unwrap()),
    ];
    apps.push((
        "old_53",
        xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_stats_router(
            Arc::clone(service),
            "gen-old",
            "gen-new",
        )
        .unwrap(),
    ));
    apps.push((
        "old_54",
        xref_server::retained_file_xref_history_refs_blame_search_symbols_files_tree_include_file_symbols_xref_spans_relationships_tree_descendants_file_find_files_prefix_files_basename_files_basename_prefix_symbols_name_prefix_symbols_location_symbols_name_substring_symbols_name_qualified_file_history_directory_history_file_diff_directory_history_pages_search_ast_context_batch_stats_router_with_deadline(
            Arc::clone(service),
            "gen-old",
            "gen-new",
            Duration::from_secs(5),
        )
        .unwrap(),
    ));
    apps
}

fn copy_index_clean(src: &Path, dst: &Path) {
    let mut entries: Vec<_> = fs::read_dir(src)
        .unwrap()
        .map(|entry| entry.unwrap())
        .collect();
    entries.sort_by_key(|entry| entry.file_name());
    fs::create_dir_all(dst).unwrap();
    for entry in entries {
        let name = entry.file_name();
        let name_text = name.to_string_lossy();
        if name_text == ".reader-leases"
            || name_text.ends_with("-wal")
            || name_text.ends_with("-shm")
        {
            continue;
        }
        let path = entry.path();
        let target = dst.join(&name);
        if path.is_dir() {
            copy_index_clean(&path, &target);
        } else {
            fs::copy(&path, &target).unwrap();
        }
    }
}

fn legacy_repositories_from_sqlite(index: &Path, generation: &str, reason: &str) -> Value {
    let db = index
        .join("generations")
        .join(generation)
        .join("index.sqlite");
    let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT repo, COUNT(*) FROM files
             WHERE repo IS NOT NULL AND repo <> ''
             GROUP BY repo ORDER BY repo",
        )
        .unwrap();
    let rows: Vec<(String, i64)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    Value::Array(
        rows.into_iter()
            .map(|(name, files)| {
                json!({
                    "name": name,
                    "mount": null,
                    "files": files,
                    "revision": "unknown",
                    "revision_status": "unknown",
                    "observed_head": null,
                    "dirty": null,
                    "reason": reason,
                    "revision_override": null,
                    "source_revision": {
                        "schema_version": 1,
                        "kind": "unknown",
                        "status": "unknown",
                        "commit": null,
                        "observed_head": null,
                        "dirty": null,
                        "reason": reason,
                    },
                })
            })
            .collect(),
    )
}

fn gitroot_workspace_oracle(index: &Path, generation: &str, expected_source: &Value) -> Value {
    let build = xref_index::build_info();
    let legacy_reason =
        "legacy generation manifest has no per-repository provenance; rebuild to capture it";
    let repositories = legacy_repositories_from_sqlite(index, generation, legacy_reason);
    json!({
        "snapshot_id": generation,
        "generation": generation,
        "repositories": repositories,
        "selection": null,
        "source_revision": expected_source,
        "runtime_build": {
            "version": build.version,
            "commit": build.commit,
            "dirty": build.dirty,
            "index_format": build.index_format,
        },
    })
}

fn full_clean_git_capture(commit: &str, files: &[(String, String)]) -> Value {
    json!({
        "captured_files": files.len(),
        "matched_head_blobs": files.len(),
        "modified_in_index_count": 0,
        "modified_in_index": Vec::<String>::new(),
        "modified_in_index_truncated": false,
        "untracked_in_index_count": 0,
        "untracked_in_index": Vec::<String>::new(),
        "untracked_in_index_truncated": false,
        "worktree_dirty_count": 0,
        "worktree_dirty_sample": Vec::<String>::new(),
        "worktree_dirty_sample_truncated": false,
        "head_before": commit,
        "head_after": commit,
        "head_changed_during_capture": false,
        "worktree_changed_during_capture": false,
        "source_fingerprint": source_fingerprint(files),
    })
}

fn full_dirty_git_capture(
    head: &str,
    files: &[(String, String)],
    modified: &[&str],
    untracked: &[&str],
    dirty_entries: &[String],
) -> Value {
    json!({
        "captured_files": files.len(),
        "matched_head_blobs": files.len() - modified.len() - untracked.len(),
        "modified_in_index_count": modified.len(),
        "modified_in_index": modified,
        "modified_in_index_truncated": false,
        "untracked_in_index_count": untracked.len(),
        "untracked_in_index": untracked,
        "untracked_in_index_truncated": false,
        "worktree_dirty_count": dirty_entries.len(),
        "worktree_dirty_sample": dirty_entries,
        "worktree_dirty_sample_truncated": false,
        "head_before": head,
        "head_after": head,
        "head_changed_during_capture": false,
        "worktree_changed_during_capture": false,
        "source_fingerprint": source_fingerprint(files),
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_workspace_gitroot_live_drift_and_legacy_malformed_controls() {
    // --- Real single Git-root clean/dirty A/B, live HEAD/CURRENT mutation ---
    let tmp = tempfile::tempdir().unwrap();
    let git_root = tmp.path().join("gitroot");
    let git_index = tmp.path().join("gitindex");
    fs::create_dir_all(&git_root).unwrap();
    init_repo(&git_root, "main");
    write(&git_root, "a.c", b"int a_one(void) { return 1; }\n");
    let commit_a = commit_all(&git_root, "gitroot A");
    build_index(&IndexOptions::new(&git_root, &git_index)).unwrap();
    let gen_a = current_generation(&git_index);
    // Generation B: captured dirty root worktree (modified a.c + untracked b.c).
    write(&git_root, "a.c", b"int a_two(void) { return 2; }\n");
    write(&git_root, "b.c", b"int b_untracked(void) { return 3; }\n");
    build_index(&IndexOptions::new(&git_root, &git_index)).unwrap();
    let gen_b = current_generation(&git_index);
    assert_ne!(gen_a, gen_b);
    // Live drift after both builds: commit B's files as new live HEAD and add
    // a fresh untracked dirty file, while CURRENT on disk stays at B.
    let commit_live = commit_all(&git_root, "gitroot live HEAD");
    assert_ne!(commit_live, commit_a);
    write(
        &git_root,
        "live_dirty.c",
        b"int live_dirty(void) { return 4; }\n",
    );
    assert_eq!(current_generation(&git_index), gen_b);

    let rows_a = sqlite_rows(&git_index, &gen_a);
    let rows_b = sqlite_rows(&git_index, &gen_b);
    let files_a: Vec<(String, String)> = rows_a
        .iter()
        .map(|(path, _lang, _size, hash)| (path.clone(), hash.clone()))
        .collect();
    let files_b: Vec<(String, String)> = rows_b
        .iter()
        .map(|(path, _lang, _size, hash)| (path.clone(), hash.clone()))
        .collect();
    assert_eq!(files_a.len(), 1);
    assert_eq!(files_b.len(), 2);
    let blob_a = git_bytes(&git_root, &["show", &format!("{commit_a}:a.c")]);
    assert_eq!(
        blake3::hash(&blob_a).to_hex().as_str(),
        rows_a[0].3.as_str()
    );
    let row_b_a = rows_b.iter().find(|(path, ..)| path == "a.c").unwrap();
    assert_eq!(
        blake3::hash(b"int a_two(void) { return 2; }\n")
            .to_hex()
            .as_str(),
        row_b_a.3.as_str()
    );
    let row_b_b = rows_b.iter().find(|(path, ..)| path == "b.c").unwrap();
    assert_eq!(
        blake3::hash(b"int b_untracked(void) { return 3; }\n")
            .to_hex()
            .as_str(),
        row_b_b.3.as_str()
    );

    let expected_source_a = json!({
        "schema_version": 1,
        "kind": "git",
        "status": "clean",
        "commit": commit_a,
        "observed_head": commit_a,
        "dirty": false,
        "reason": "captured indexed files match HEAD tree blobs; worktree stayed clean before and after capture",
        "capture": full_clean_git_capture(&commit_a, &files_a),
    });
    let dirty_entries_b = vec![" M a.c".to_string(), "?? b.c".to_string()];
    let expected_source_b = json!({
        "schema_version": 1,
        "kind": "git",
        "status": "dirty",
        "commit": null,
        "observed_head": commit_a,
        "dirty": true,
        "reason": "git worktree has 2 dirty status entries; 1 untracked file(s) entered the index; 1 indexed file(s) differ from HEAD blobs",
        "capture": full_dirty_git_capture(
            &commit_a,
            &files_b,
            &["a.c"],
            &["b.c"],
            &dirty_entries_b,
        ),
    });
    let oracle_a = gitroot_workspace_oracle(&git_index, &gen_a, &expected_source_a);
    let oracle_b = gitroot_workspace_oracle(&git_index, &gen_b, &expected_source_b);

    let service = RetainedService::new(
        &git_index,
        &git_root,
        service_options(2, 2, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&gen_a).unwrap());
    drop(service.pin_generation(&gen_b).unwrap());
    let app = start_workspace_router(&service, &gen_a, &gen_b);
    let (port, server) = start_router(app).await;
    let (default_a_port, default_a) = start_default_workspace_http(&git_index, &gen_a).await;
    let (default_b_port, default_b) = start_default_workspace_http(&git_index, &gen_b).await;
    let pin_a = query_encode(&gen_a);
    let pin_b = query_encode(&gen_b);

    let (status, missing_a, _) = parity_get(port, default_a_port, WORKSPACE_ROUTE).await;
    assert_eq!(status, 200, "{missing_a}");
    assert_workspace_shape(&missing_a);
    assert_eq!(missing_a, oracle_a);
    assert_eq!(missing_a["source_revision"], expected_source_a);
    assert_eq!(missing_a["source_revision"]["kind"], "git");
    assert_eq!(missing_a["source_revision"]["status"], "clean");
    assert_eq!(missing_a["source_revision"]["commit"], commit_a);
    assert_eq!(missing_a["source_revision"]["observed_head"], commit_a);
    assert_eq!(missing_a["source_revision"]["dirty"], false);
    let (status, explicit_b, _) = parity_get(
        port,
        default_b_port,
        &format!("{WORKSPACE_ROUTE}?snapshot_id={pin_b}"),
    )
    .await;
    assert_eq!(status, 200, "{explicit_b}");
    assert_eq!(explicit_b, oracle_b);
    assert_eq!(explicit_b["source_revision"], expected_source_b);
    assert_eq!(explicit_b["source_revision"]["status"], "dirty");
    assert!(explicit_b["source_revision"]["commit"].is_null());
    assert_eq!(explicit_b["source_revision"]["observed_head"], commit_a);
    assert_eq!(explicit_b["source_revision"]["dirty"], true);
    assert_eq!(
        explicit_b["source_revision"]["capture"]["untracked_in_index"][0],
        "b.c"
    );
    assert_eq!(
        explicit_b["source_revision"]["capture"]["modified_in_index"][0],
        "a.c"
    );
    let (status, explicit_a, _) = parity_get(
        port,
        default_a_port,
        &format!("{WORKSPACE_ROUTE}?snapshot_id={pin_a}"),
    )
    .await;
    assert_eq!(status, 200, "{explicit_a}");
    assert_eq!(explicit_a, oracle_a);

    // While the retained service serves A/B, mutate CURRENT on disk (retained
    // selection never reads CURRENT/HEAD/cwd) and reaffirm live HEAD/dirty
    // drift does not alter either fixed snapshot.
    let current_original = fs::read(git_index.join("CURRENT")).unwrap();
    let root_before = tree_snapshot_excluding(&git_root, &[".git"]);
    let gens_before: BTreeSet<String> = fs::read_dir(git_index.join("generations"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    fs::write(git_index.join("CURRENT"), b"gen-live-mutated\n").unwrap();
    let (status, still_a, _) = parity_get(port, default_a_port, WORKSPACE_ROUTE).await;
    assert_eq!(status, 200, "{still_a}");
    assert_eq!(still_a, oracle_a);
    let (status, still_b, _) = parity_get(
        port,
        default_b_port,
        &format!("{WORKSPACE_ROUTE}?snapshot_id={pin_b}"),
    )
    .await;
    assert_eq!(status, 200, "{still_b}");
    assert_eq!(still_b, oracle_b);
    fs::write(git_index.join("CURRENT"), &current_original).unwrap();
    let gens_after: BTreeSet<String> = fs::read_dir(git_index.join("generations"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(gens_after, gens_before, "no cold-load/new generation");
    assert_eq!(
        tree_snapshot_excluding(&git_root, &[".git"]),
        root_before,
        "no working tree write"
    );
    wait_admission_idle(&service).await;
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    stop_router(server).await;
    stop_router(default_a).await;
    stop_router(default_b).await;

    // --- Legacy / unsupported / malformed metadata controls (loaded fallback) ---
    let fx = WorkspaceFixture::new();
    let base_manifest_a = manifest_of(&fx.index, &fx.gen_a);
    let base_manifest_c = manifest_of(&fx.index, &fx.gen_c);

    struct Control {
        label: &'static str,
        generation: String,
        mutate: fn(&mut Value),
        check: fn(&Value),
    }
    fn check_legacy_all(value: &Value) {
        parse_unknown_source_reason(&value["source_revision"], "legacy");
        assert!(!value["repositories"].as_array().unwrap().is_empty());
        for repo in value["repositories"].as_array().unwrap() {
            assert_eq!(repo["revision"], "unknown");
            assert_eq!(repo["revision_status"], "unknown");
            assert!(repo["mount"].is_null());
            assert!(repo["revision_override"].is_null());
            parse_unknown_source_reason(&repo["source_revision"], "legacy");
            assert!(repo["reason"].as_str().unwrap().contains("legacy"));
        }
        assert!(value["selection"].is_null());
    }
    let controls = [
        Control {
            label: "legacy_missing_both_blocks",
            generation: fx.gen_a.clone(),
            mutate: |manifest| {
                let object = manifest.as_object_mut().unwrap();
                object.remove("source_revision");
                object.remove("workspace_repositories");
            },
            check: check_legacy_all,
        },
        Control {
            label: "unsupported_source_revision",
            generation: fx.gen_a.clone(),
            mutate: |manifest| {
                manifest["source_revision"] = json!({"schema_version": 99});
            },
            check: |value| {
                parse_unknown_source_reason(&value["source_revision"], "unsupported");
                // Repositories remain valid, proven clean entries.
                for repo in value["repositories"].as_array().unwrap() {
                    assert_eq!(repo["revision_status"], "clean");
                    assert!(exact_keys(&repo["source_revision"], &CAPTURED_SOURCE_KEYS));
                }
            },
        },
        Control {
            label: "unsupported_workspace_block",
            generation: fx.gen_a.clone(),
            mutate: |manifest| {
                manifest["workspace_repositories"] =
                    json!({"schema_version": 99, "kind": "future"});
            },
            check: |value| {
                // Root provenance stays valid; every repository degrades with
                // the unsupported workspace block reason.
                assert_eq!(value["source_revision"]["kind"], "directory");
                assert!(!value["repositories"].as_array().unwrap().is_empty());
                for repo in value["repositories"].as_array().unwrap() {
                    assert_eq!(repo["revision"], "unknown");
                    assert_eq!(repo["revision_status"], "unknown");
                    assert!(repo["mount"].is_null());
                    assert!(repo["reason"].as_str().unwrap().contains("unsupported"));
                    parse_unknown_source_reason(&repo["source_revision"], "unsupported");
                }
                assert!(value["selection"].is_null());
            },
        },
        Control {
            label: "malformed_wrong_files_count",
            generation: fx.gen_a.clone(),
            mutate: |manifest| {
                let first = &mut manifest["workspace_repositories"]["repositories"][0];
                let files = first["files"].as_u64().unwrap();
                first["files"] = json!(files + 7);
            },
            check: |value| {
                assert_eq!(value["source_revision"]["kind"], "directory");
                for repo in value["repositories"].as_array().unwrap() {
                    assert_eq!(repo["revision_status"], "unknown");
                    assert!(repo["mount"].is_null());
                    assert!(repo["reason"].as_str().unwrap().contains("malformed"));
                }
            },
        },
        Control {
            label: "malformed_missing_name",
            generation: fx.gen_a.clone(),
            mutate: |manifest| {
                let first = &mut manifest["workspace_repositories"]["repositories"][0];
                first.as_object_mut().unwrap().remove("name");
            },
            check: |value| {
                for repo in value["repositories"].as_array().unwrap() {
                    assert_eq!(repo["revision_status"], "unknown");
                    assert!(repo["reason"].as_str().unwrap().contains("malformed"));
                }
            },
        },
        Control {
            label: "malformed_revision_override",
            generation: fx.gen_a.clone(),
            mutate: |manifest| {
                let first = &mut manifest["workspace_repositories"]["repositories"][0];
                first["revision_override"] = json!({
                    "source": "live_git",
                    "form": "extend_project",
                    "declared_revision": "x",
                });
            },
            check: |value| {
                for repo in value["repositories"].as_array().unwrap() {
                    assert_eq!(repo["revision_status"], "unknown");
                    assert!(repo["reason"]
                        .as_str()
                        .unwrap()
                        .contains("unsupported workspace_repositories revision_override"));
                }
            },
        },
        Control {
            label: "inconsistent_selection_degraded_null",
            generation: fx.gen_c.clone(),
            mutate: |manifest| {
                manifest["workspace_repositories"]["selection"]["selected_mounts"] =
                    json!([MOUNT_ONE, MOUNT_TWO]);
            },
            check: |value| {
                // Selection is not treated as a selection when inconsistent
                // with normalized repositories/SQLite count; repositories stay
                // fully valid.
                assert!(value["selection"].is_null());
                let repos = value["repositories"].as_array().unwrap();
                assert_eq!(repos.len(), 2);
                for repo in repos {
                    assert_eq!(repo["revision_status"], "clean");
                }
            },
        },
    ];

    for control in controls {
        let control_tmp = tempfile::tempdir().unwrap();
        let control_index = control_tmp.path().join("index");
        copy_index_clean(&fx.index, &control_index);
        let manifest_path = control_index
            .join("generations")
            .join(&control.generation)
            .join("manifest.json");
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        (control.mutate)(&mut manifest);
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        // The loader must accept this control (otherwise it is not a loadable
        // fallback and the assertion below must not be claimed).
        let control_service = RetainedService::new(
            &control_index,
            &fx.root,
            service_options(1, 1, 1, Duration::from_secs(2)),
        )
        .unwrap_or_else(|error| {
            panic!(
                "control {} expected loadable fallback, loader rejected: {error:?}",
                control.label
            )
        });
        drop(
            control_service
                .initialize_default(&control.generation)
                .unwrap_or_else(|error| {
                    panic!("control {} initialize rejected: {error:?}", control.label)
                }),
        );
        let app = workspace_router(
            Arc::clone(&control_service),
            &control.generation,
            &control.generation,
        )
        .unwrap();
        let (port, server) = start_router(app).await;
        let (status, _headers, raw, value) = http_json(port, "GET", WORKSPACE_ROUTE).await;
        assert_eq!(
            status,
            200,
            "control {} must return loadable fallback, body={}",
            control.label,
            String::from_utf8_lossy(&raw)
        );
        assert_eq!(
            value["snapshot_id"], control.generation,
            "{}",
            control.label
        );
        (control.check)(&value);
        wait_admission_idle(&control_service).await;
        assert_eq!(control_service.history_stats().active_sessions, 0);
        stop_router(server).await;
    }

    // Base manifests captured before controls remain untouched in fx.index and
    // different control mutations did not leak into one another.
    assert_eq!(manifest_of(&fx.index, &fx.gen_a), base_manifest_a);
    assert_eq!(manifest_of(&fx.index, &fx.gen_c), base_manifest_c);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_workspace_body_gate_head_direct_drop_and_rst_ownership_release() {
    let fx = WorkspaceFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.root,
        service_options(2, 1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let gate = BodyGate::new();
    let app = start_workspace_router(&service, &fx.gen_a, &fx.gen_b).layer(
        axum::middleware::from_fn_with_state(gate.clone(), gate_workspace_response_first_frame),
    );
    let (port, server) = start_router(app).await;
    let pin_a = query_encode(&fx.gen_a);
    let pin_b = query_encode(&fx.gen_b);
    let pin_c = query_encode(&fx.gen_c);
    let target_a = format!("{WORKSPACE_ROUTE}?snapshot_id={pin_a}");
    let (normal_status, _h, normal_raw, normal_payload) = http_json(port, "GET", &target_a).await;
    assert_eq!(normal_status, 200, "{normal_payload}");
    assert_eq!(normal_payload, workspace_oracle(&fx, &fx.gen_a));

    // Response-body gate holds A ownership after worker exit; default switch
    // A->B allowed; B works; A cannot release; C cannot load; HEAD succeeds
    // bodyless without releasing A while the held body still owns it.
    let mut held_client =
        raw_get_with_extra_header(port, &target_a, "x-test-body-gate: 1\r\n").await;
    tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
        .await
        .expect("gated workspace response must produce first body frame");
    let admission = service.admission_stats();
    assert_eq!(admission.in_flight_now, 0);
    assert_eq!(admission.executing_now, 0);
    assert_eq!(admission.available_permits, 1);
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let (status, _h, _raw, b_payload) = http_json(
        port,
        "GET",
        &format!("{WORKSPACE_ROUTE}?snapshot_id={pin_b}"),
    )
    .await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(b_payload, workspace_oracle(&fx, &fx.gen_b));
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    assert!(matches!(
        service.pin_generation(&fx.gen_c).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));
    let (head_status, head_headers, head_body) = http_raw(port, "HEAD", &target_a, None).await;
    assert_eq!(head_status, 200);
    assert_eq!(
        header_value(&head_headers, "content-type"),
        Some("application/json")
    );
    assert!(head_body.is_empty());
    assert_eq!(
        header_value(&head_headers, "content-length").and_then(|value| value.parse::<usize>().ok()),
        Some(normal_raw.len())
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
    .expect("draining gated workspace response must complete")
    .unwrap();
    let (held_status, held_headers, held_body) = parse_http_response("GET", &held_raw);
    assert_eq!(held_status, 200);
    assert_eq!(
        header_value(&held_headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(held_body, normal_raw);
    wait_until(
        Duration::from_secs(10),
        || matches!(service.release_resident(&fx.gen_a), Ok(true)),
        "A release after gated workspace body drain",
    )
    .await;
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (status, _h, _raw, c_payload) = http_json(
        port,
        "GET",
        &format!("{WORKSPACE_ROUTE}?snapshot_id={pin_c}"),
    )
    .await;
    assert_eq!(status, 200, "{c_payload}");
    assert_eq!(c_payload, workspace_oracle(&fx, &fx.gen_c));
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    stop_router(server).await;

    // Direct Router unpolled response drop holds A until dropped.
    let direct_service = RetainedService::new(
        &fx.index,
        &fx.root,
        service_options(2, 1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(direct_service.initialize_default(&fx.gen_a).unwrap());
    drop(direct_service.pin_generation(&fx.gen_b).unwrap());
    direct_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let direct_app = start_workspace_router(&direct_service, &fx.gen_a, &fx.gen_b);
    let held_direct = direct_app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(&target_a)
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
        "A release after direct unpolled workspace response drop",
    )
    .await;
    drop(direct_service.pin_generation(&fx.gen_c).unwrap());

    // Zero-linger RST at first body frame releases ownership.
    let rst_service = RetainedService::new(
        &fx.index,
        &fx.root,
        service_options(2, 1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(rst_service.initialize_default(&fx.gen_a).unwrap());
    drop(rst_service.pin_generation(&fx.gen_b).unwrap());
    let rst_gate = BodyGate::new();
    let rst_app = start_workspace_router(&rst_service, &fx.gen_a, &fx.gen_b).layer(
        axum::middleware::from_fn_with_state(rst_gate.clone(), gate_workspace_response_first_frame),
    );
    let (rst_port, rst_server) = start_router(rst_app).await;
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_zero_linger().unwrap();
    let mut rst_client = socket
        .connect(format!("127.0.0.1:{rst_port}").parse().unwrap())
        .await
        .unwrap();
    let header = format!(
        "GET {target_a} HTTP/1.1\r\nHost: 127.0.0.1:{rst_port}\r\nAccept: application/json\r\nx-test-body-gate: 1\r\nConnection: close\r\n\r\n"
    );
    rst_client.write_all(header.as_bytes()).await.unwrap();
    rst_client.flush().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), rst_gate.entered.notified())
        .await
        .expect("RST gated workspace response must produce first frame");
    rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after zero-linger RST at workspace body gate",
    )
    .await;
    drop(rst_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _h, _raw, rst_c) = http_json(
        rst_port,
        "GET",
        &format!("{WORKSPACE_ROUTE}?snapshot_id={pin_c}"),
    )
    .await;
    assert_eq!(status, 200, "{rst_c}");
    assert_eq!(rst_c, workspace_oracle(&fx, &fx.gen_c));
    assert_eq!(rst_service.history_stats().active_sessions, 0);
    assert_eq!(rst_service.history_stats().pending_initial, 0);
    stop_router(rst_server).await;
    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_http_workspace_queue_saturation_timeout_queued_rst_and_no_idle() {
    let fx = WorkspaceFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.root,
        service_options(2, 1, 1, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let app = start_workspace_router(&service, &fx.gen_a, &fx.gen_b);
    let (port, server) = start_router(app).await;
    let pin_a = query_encode(&fx.gen_a);
    let pin_b = query_encode(&fx.gen_b);

    // Hold sole worker; missing-pin request captures current default A before
    // admission and queues. A second request is 503 Retry-After:1; queued A
    // remains pinned even after default switches A->B.
    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let holder_started = service.admission_stats().executions_started_total;
    let queued_task = tokio::spawn(async move { http_json(port, "GET", WORKSPACE_ROUTE).await });
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "workspace request queued",
    )
    .await;
    let (sat_status, sat_headers, sat_raw, sat_payload) = http_json(
        port,
        "GET",
        &format!("{WORKSPACE_ROUTE}?snapshot_id={pin_b}"),
    )
    .await;
    assert_error_envelope(sat_status, &sat_payload, 503, "busy");
    assert_eq!(header_value(&sat_headers, "retry-after"), Some("1"));
    assert!(sat_raw.len() < 200);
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
    let (queued_status, _qh, _qraw, queued_payload) = queued_task.await.unwrap();
    assert_eq!(queued_status, 200, "{queued_payload}");
    assert_eq!(queued_payload, workspace_oracle(&fx, &fx.gen_a));
    let (status, _h, _raw, b_payload) = http_json(
        port,
        "GET",
        &format!("{WORKSPACE_ROUTE}?snapshot_id={pin_b}"),
    )
    .await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(b_payload, workspace_oracle(&fx, &fx.gen_b));
    wait_until(
        Duration::from_secs(10),
        || matches!(service.release_resident(&fx.gen_a), Ok(true)),
        "A release after queued workspace completes",
    )
    .await;

    // External checkout holds A's sole connection: explicit A yields 503 busy
    // Retry-After:1 with zero executions; B still works; A recovers after drop.
    drop(service.pin_generation(&fx.gen_a).unwrap());
    let prepared_a = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let checkout = prepared_a.acquire_checkout().unwrap();
    let before_no_idle = service.admission_stats();
    let (no_idle_status, no_idle_headers, _raw, no_idle_error) = http_json(
        port,
        "GET",
        &format!("{WORKSPACE_ROUTE}?snapshot_id={pin_a}"),
    )
    .await;
    assert_error_envelope(no_idle_status, &no_idle_error, 503, "busy");
    assert_eq!(header_value(&no_idle_headers, "retry-after"), Some("1"));
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_no_idle.executions_started_total
    );
    let (status, _h, _raw, still_b) = http_json(
        port,
        "GET",
        &format!("{WORKSPACE_ROUTE}?snapshot_id={pin_b}"),
    )
    .await;
    assert_eq!(status, 200, "{still_b}");
    drop(checkout);
    drop(prepared_a);
    let (status, _h, recovered_raw, recovered_a) = http_json(
        port,
        "GET",
        &format!("{WORKSPACE_ROUTE}?snapshot_id={pin_a}"),
    )
    .await;
    assert_eq!(status, 200, "{recovered_a}");
    assert_eq!(recovered_a, workspace_oracle(&fx, &fx.gen_a));
    assert!(!recovered_raw.is_empty());

    // Queue timeout: hold sole worker with default B; a queued missing-pin
    // request captures B then times out 503 busy Retry-After:1.
    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let timeout_started = service.admission_stats().executions_started_total;
    let timeout_task = tokio::spawn(async move { http_json(port, "GET", WORKSPACE_ROUTE).await });
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "timeout workspace request queued",
    )
    .await;
    let (timeout_status, timeout_headers, _tr, timeout_error) = timeout_task.await.unwrap();
    assert_error_envelope(timeout_status, &timeout_error, 503, "busy");
    assert_eq!(header_value(&timeout_headers, "retry-after"), Some("1"));
    assert_eq!(
        service.admission_stats().executions_started_total,
        timeout_started
    );
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    wait_admission_idle(&service).await;

    // Queued zero-linger RST cleans the waiter without execution.
    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let before_rst = service.admission_stats();
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_zero_linger().unwrap();
    let mut rst_client = socket
        .connect(format!("127.0.0.1:{port}").parse().unwrap())
        .await
        .unwrap();
    let header = format!(
        "GET {WORKSPACE_ROUTE} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    rst_client.write_all(header.as_bytes()).await.unwrap();
    rst_client.flush().await.unwrap();
    wait_until(
        Duration::from_secs(5),
        || {
            let stats = service.admission_stats();
            stats.waiting_now >= 1 || stats.queue_cancelled_total > before_rst.queue_cancelled_total
        },
        "queued workspace RST waiting",
    )
    .await;
    if service.admission_stats().waiting_now >= 1 {
        drop(rst_client);
    }
    wait_until(
        Duration::from_secs(5),
        || {
            let stats = service.admission_stats();
            stats.waiting_now == 0 && stats.queue_cancelled_total > before_rst.queue_cancelled_total
        },
        "queued workspace RST cancellation cleanup",
    )
    .await;
    assert_eq!(
        service.admission_stats().executions_started_total,
        before_rst.executions_started_total
    );
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    wait_admission_idle(&service).await;
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    stop_router(server).await;
    fx.assert_readonly_unchanged();
}
