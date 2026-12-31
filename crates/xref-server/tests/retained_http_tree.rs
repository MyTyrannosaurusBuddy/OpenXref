//! #206: opt-in retained fixed-generation GET /api/v1/tree HTTP adapter
//! over real Git A/B/C fixtures, independent SQLite rows + Git blob oracle,
//! legacy depth1/2/3 and opt-in paginated parity with default HTTP,
//! cursor codec/boundaries, deterministic ownership/admission barriers and
//! read-only fingerprints.

use std::collections::{BTreeMap, BTreeSet, HashMap};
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
use rusqlite::OpenFlags;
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
    retained_file_xref_history_refs_blame_search_symbols_files_tree_router,
    retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline,
    retained_file_xref_history_refs_blame_search_symbols_router,
    retained_file_xref_history_refs_blame_search_symbols_router_with_deadline,
    retained_file_xref_history_refs_router, retained_file_xref_history_router,
    retained_file_xref_router, FileHistoryPagesOptions, RequestGenerationSelector, RetainedService,
    RetainedServiceError, RetainedServiceOptions,
};

const TREE_ROUTE: &str = "/api/v1/tree";
const FILE_ROUTE: &str = "/api/v1/file";
const SHARED_C: &str = "src/shared.c";
const SHARED_TXT: &str = "src/shared.txt";
const FIXED_MTIME_TXT: &str = "src/fixed_mtime.txt";
const A_ONLY: &str = "src/a_only.txt";
const B_ONLY: &str = "src/b_only.txt";
const C_ONLY: &str = "src/c_only.txt";
const DIR_A: &str = "src/dir a/中文 空格+100%.txt";
const DIR_B: &str = "src/dir b/中文 空格+100%.txt";
const CASE_MIX: &str = "src/CaseMix.txt";
const ROOT_README: &str = "README.md";
const ROOT_OTHER: &str = "zz_root.txt";
const PREFIX_DIR_FILE: &str = "a/x.c";
const PREFIX_SIBLING_FILE: &str = "ab/y.c";
const DEEP_FILE: &str = "a/sub/deep/z.c";
const CN_FILE: &str = "中文/说明.txt";
const DOCS_FILE: &str = "docs/guide.md";
const WIDE_DIR: &str = "src/wide";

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

fn build_generation(repo: &Path, index: &Path) -> (String, Value) {
    let report = build_index(&IndexOptions::new(repo, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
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

#[derive(Debug, Clone)]
struct FileRow {
    path: String,
    lang: String,
    size: i64,
    mtime: i64,
}

fn set_mtime_secs(path: &Path, seconds: u64) {
    let file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(seconds))
        .unwrap();
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(raw: &str) -> Option<Vec<u8>> {
    fn nibble(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }
    if !raw.len().is_multiple_of(2) {
        return None;
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for index in (0..bytes.len()).step_by(2) {
        out.push((nibble(bytes[index])? << 4) | nibble(bytes[index + 1])?);
    }
    Some(out)
}

fn raw_tree_cursor(
    snapshot_id: &str,
    dir: &str,
    after_kind: &str,
    after_path: &str,
    version: u32,
) -> String {
    let body = format!(
        "{{\"v\":{version},\"snapshot_id\":{},\"dir\":{},\"after_kind\":{},\"after_path\":{}}}",
        serde_json::to_string(snapshot_id).unwrap(),
        serde_json::to_string(dir).unwrap(),
        serde_json::to_string(after_kind).unwrap(),
        serde_json::to_string(after_path).unwrap(),
    );
    format!("tree1:{}", hex_encode(body.as_bytes()))
}

fn tree_url(
    snapshot_id: Option<&str>,
    path: Option<&str>,
    depth: Option<usize>,
    limit: Option<usize>,
    cursor: Option<&str>,
    extra: &str,
) -> String {
    let mut params: Vec<String> = Vec::new();
    if let Some(pin) = snapshot_id {
        params.push(format!("snapshot_id={}", query_encode(pin)));
    }
    if let Some(path) = path {
        params.push(format!("path={}", query_encode(path)));
    }
    if let Some(depth) = depth {
        params.push(format!("depth={depth}"));
    }
    if let Some(limit) = limit {
        params.push(format!("limit={limit}"));
    }
    if let Some(cursor) = cursor {
        params.push(format!("cursor={}", query_encode(cursor)));
    }
    let mut url = if params.is_empty() {
        TREE_ROUTE.to_string()
    } else {
        format!("{TREE_ROUTE}?{}", params.join("&"))
    };
    url.push_str(extra);
    url
}

fn assert_tree_shape(body: &Value, legacy: bool) {
    let object = body
        .as_object()
        .unwrap_or_else(|| panic!("not object: {body}"));
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    if legacy {
        assert_eq!(keys, ["entries", "snapshot_id"], "{body}");
    } else {
        assert_eq!(
            keys,
            ["complete", "entries", "next_cursor", "snapshot_id"],
            "{body}"
        );
        assert!(body["complete"].is_boolean(), "{body}");
        if body["complete"] == true {
            assert!(body["next_cursor"].is_null(), "{body}");
        } else {
            assert!(
                body["next_cursor"]
                    .as_str()
                    .is_some_and(|cursor| cursor.starts_with("tree1:")),
                "{body}"
            );
        }
    }
    assert!(body["snapshot_id"].is_string(), "{body}");
    let entries = body["entries"]
        .as_array()
        .unwrap_or_else(|| panic!("entries not array: {body}"));
    if !legacy && body["complete"] == false {
        assert!(
            !entries.is_empty(),
            "incomplete page must not be empty: {body}"
        );
    }
    for entry in entries {
        let entry_object = entry
            .as_object()
            .unwrap_or_else(|| panic!("entry not object: {entry}"));
        let mut entry_keys: Vec<&str> = entry_object.keys().map(String::as_str).collect();
        entry_keys.sort_unstable();
        assert_eq!(
            entry_keys,
            ["dir", "lang", "mtime", "path", "size"],
            "{entry:?}"
        );
        assert!(entry["path"].is_string(), "{entry:?}");
        let is_dir = entry["dir"]
            .as_bool()
            .unwrap_or_else(|| panic!("dir not bool: {entry:?}"));
        if is_dir {
            assert!(entry["lang"].is_null(), "{entry:?}");
            assert!(entry["size"].is_null(), "{entry:?}");
            assert!(entry["mtime"].is_null(), "{entry:?}");
        } else {
            assert!(entry["lang"].is_string(), "{entry:?}");
            assert!(
                entry["size"].is_i64() || entry["size"].is_u64(),
                "{entry:?}"
            );
            assert!(entry["mtime"].is_i64(), "{entry:?}");
        }
    }
}

fn collect_tree_legacy(
    prefix: &str,
    remaining: usize,
    child_dirs: &BTreeMap<String, BTreeSet<String>>,
    child_files: &BTreeMap<String, Vec<String>>,
    existing_dirs: &BTreeSet<String>,
    dir_paths: &mut Vec<String>,
    file_paths: &mut Vec<String>,
) {
    if remaining == 0 {
        return;
    }
    if !prefix.is_empty() && !existing_dirs.contains(prefix) {
        return;
    }
    if let Some(names) = child_dirs.get(prefix) {
        let names: Vec<String> = names.iter().cloned().collect();
        for name in names {
            let child = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            dir_paths.push(child.clone());
            if remaining > 1 {
                collect_tree_legacy(
                    &child,
                    remaining - 1,
                    child_dirs,
                    child_files,
                    existing_dirs,
                    dir_paths,
                    file_paths,
                );
            }
        }
    }
    if let Some(files) = child_files.get(prefix) {
        file_paths.extend(files.iter().cloned());
    }
}

fn parse_ls_tree_z(bytes: &[u8]) -> HashMap<String, i64> {
    let mut sizes = HashMap::new();
    for record in bytes.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let separator = record
            .iter()
            .position(|byte| *byte == b'\t')
            .unwrap_or_else(|| {
                panic!(
                    "bad ls-tree -z record: {:?}",
                    String::from_utf8_lossy(record)
                )
            });
        let meta = &record[..separator];
        let raw_path = &record[separator + 1..];
        let parts: Vec<&[u8]> = meta
            .split(|byte| *byte == b' ')
            .filter(|piece| !piece.is_empty())
            .collect();
        assert_eq!(
            parts.len(),
            4,
            "bad ls-tree -z metadata: {:?}",
            String::from_utf8_lossy(record)
        );
        let path = std::str::from_utf8(raw_path)
            .unwrap_or_else(|error| panic!("ls-tree -z path is not UTF-8: {error}"))
            .to_string();
        let size = std::str::from_utf8(parts[3])
            .unwrap()
            .parse::<i64>()
            .unwrap();
        sizes.insert(path, size);
    }
    sizes
}

#[test]
fn ls_tree_z_parser_preserves_raw_paths_without_c_unescaping() {
    let raw = b"100644 blob abc123 12\tsrc/back\\slash.c\0\
100644 blob def456 3\tsrc/quote\"name.c\0\
100644 blob fedcba 0\tsrc/new\nline.c\0";
    let sizes = parse_ls_tree_z(raw);
    assert_eq!(sizes.len(), 3);
    assert_eq!(sizes.get("src/back\\slash.c"), Some(&12));
    assert_eq!(sizes.get("src/quote\"name.c"), Some(&3));
    assert_eq!(sizes.get("src/new\nline.c"), Some(&0));
}

struct TreeFixture {
    _tmp: TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    gen_c: String,
    commit_a: String,
    commit_b: String,
    commit_c: String,
    current_before: Vec<u8>,
    index_baseline: BTreeMap<String, String>,
    repo_baseline: BTreeMap<String, String>,
}

impl TreeFixture {
    fn write_common_a(repo: &Path) {
        write(repo, ROOT_README, "A readme\n");
        write(repo, ROOT_OTHER, "A root file\n");
        write(repo, DOCS_FILE, "# guide A\n");
        write(repo, CN_FILE, "中文说明 A\n");
        write(repo, PREFIX_DIR_FILE, "int a_x(void) { return 1; }\n");
        write(repo, DEEP_FILE, "int a_z(void) { return 2; }\n");
        write(repo, PREFIX_SIBLING_FILE, "int ab_y(void) { return 3; }\n");
        write(repo, A_ONLY, "only in A\n");
        write(repo, SHARED_C, "int shared_fn(void) { return 1; }\n");
        write(repo, SHARED_TXT, "shared A content\n");
        write(repo, FIXED_MTIME_TXT, "fixed mtime content\n");
        write(repo, CASE_MIX, "case mix\n");
        write(repo, "src/empty.txt", "");
        write(repo, DIR_A, "unicode A one\n");
        write(repo, DIR_B, "unicode A two\n");
        write(repo, "src/dup/target.c", "int dup_a(void) { return 1; }\n");
        write(
            repo,
            "src/other/target.c",
            "int target_a(void) { return 2; }\n",
        );
        for index in 0..5 {
            write(
                repo,
                &format!("src/many/file_{index}.txt"),
                &format!("many {index}\n"),
            );
        }
        for name in ["dir_a", "dir_b", "dir_c"] {
            write(
                repo,
                &format!("{WIDE_DIR}/{name}/child.txt"),
                &format!("{name} child\n"),
            );
        }
        for index in 0..500 {
            write(repo, &format!("{WIDE_DIR}/file_{index:03}.txt"), "wide\n");
        }
        set_mtime_secs(&repo.join(FIXED_MTIME_TXT), 1_111_111_111);
    }

    fn write_common_b(repo: &Path) {
        fs::remove_file(repo.join(A_ONLY)).unwrap();
        for index in [1, 4] {
            fs::remove_file(repo.join(format!("src/many/file_{index}.txt"))).unwrap();
        }
        write(repo, ROOT_README, "B readme changed\n");
        write(repo, ROOT_OTHER, "B root file changed\n");
        write(repo, DOCS_FILE, "# guide B changed\n");
        write(repo, CN_FILE, "中文说明 B changed\n");
        write(repo, PREFIX_DIR_FILE, "int a_x_b(void) { return 10; }\n");
        write(repo, DEEP_FILE, "int a_z_b(void) { return 20; }\n");
        write(
            repo,
            PREFIX_SIBLING_FILE,
            "int ab_y_b(void) { return 30; }\n",
        );
        write(repo, B_ONLY, "only in B\n");
        write(repo, SHARED_C, "int shared_fn(void) { return 1000; }\n");
        write(repo, SHARED_TXT, "shared B content changed\n");
        write(repo, CASE_MIX, "case B mix\n");
        write(repo, "src/empty.txt", "");
        write(repo, DIR_A, "unicode B one changed\n");
        write(repo, DIR_B, "unicode B two\n");
        write(repo, "src/dup/target.c", "int dup_b(void) { return 10; }\n");
        write(
            repo,
            "src/other/target.c",
            "int target_b(void) { return 20; }\n",
        );
        write(repo, "src/many/file_2.txt", "many B 2\n");
        write(repo, "src/many/file_3.txt", "many B 3\n");
        write(repo, "src/many/file_5.txt", "many B 5\n");
        set_mtime_secs(&repo.join(FIXED_MTIME_TXT), 1_222_222_222);
    }

    fn write_common_c(repo: &Path) {
        write(repo, C_ONLY, "only in C\n");
        write(repo, SHARED_TXT, "shared C content\n");
    }

    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        init_repo(&repo);
        Self::write_common_a(&repo);
        let commit_a = commit_all(&repo, "A tree fixture");
        let (gen_a, manifest_a) = build_generation(&repo, &index);
        assert_eq!(manifest_a["source_revision"]["commit"], commit_a.as_str());
        std::thread::sleep(Duration::from_millis(15));

        Self::write_common_b(&repo);
        let commit_b = commit_all(&repo, "B tree fixture");
        let (gen_b, manifest_b) = build_generation(&repo, &index);
        assert_eq!(manifest_b["source_revision"]["commit"], commit_b.as_str());
        assert_ne!(gen_a, gen_b);
        std::thread::sleep(Duration::from_millis(15));

        Self::write_common_c(&repo);
        let commit_c = commit_all(&repo, "C tree fixture");
        let (gen_c, manifest_c) = build_generation(&repo, &index);
        assert_eq!(manifest_c["source_revision"]["commit"], commit_c.as_str());
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_a, gen_c);
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), commit_c);

        // Dirty/untracked worktree changes and a later live mtime must never
        // appear in or change the captured A/B/C snapshots.
        write(&repo, SHARED_TXT, "dirty worktree must not appear\n");
        write(&repo, "src/dirty_only.txt", "dirty untracked\n");
        set_mtime_secs(&repo.join(FIXED_MTIME_TXT), 1_333_333_333);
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
            commit_a,
            commit_b,
            commit_c,
            current_before,
            index_baseline,
            repo_baseline,
        }
    }

    fn commit_for(&self, gen: &str) -> &str {
        if gen == self.gen_a {
            &self.commit_a
        } else if gen == self.gen_b {
            &self.commit_b
        } else {
            assert_eq!(gen, self.gen_c);
            &self.commit_c
        }
    }

    fn raw_blob(&self, gen: &str, path: &str) -> Vec<u8> {
        let commit = self.commit_for(gen);
        let output = Command::new("git")
            .current_dir(&self.repo)
            .args([
                "-c",
                "core.quotepath=false",
                "show",
                &format!("{commit}:{path}"),
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git show {commit}:{path} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    fn blob_sizes(&self, gen: &str) -> HashMap<String, i64> {
        let commit = self.commit_for(gen);
        // Raw NUL-delimited `ls-tree -z`: Git still C-quotes paths containing
        // backslashes/quotes/newlines in non-z text output even with
        // core.quotepath=false, so never parse this with text lines().
        let output = Command::new("git")
            .current_dir(&self.repo)
            .args(["ls-tree", "-r", "-l", "-z", commit])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git ls-tree -z {commit} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        parse_ls_tree_z(&output.stdout)
    }

    fn sqlite_file_rows(&self, gen: &str) -> Vec<FileRow> {
        let db = self
            .index
            .join("generations")
            .join(gen)
            .join("index.sqlite");
        let con =
            rusqlite::Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let mut stmt = con
            .prepare("SELECT path, lang, size, mtime FROM files ORDER BY path")
            .unwrap();
        let rows = stmt
            .query_map([], |row| {
                Ok(FileRow {
                    path: row.get(0)?,
                    lang: row.get(1)?,
                    size: row.get(2)?,
                    mtime: row.get(3)?,
                })
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        rows
    }

    fn oracle_tree(
        &self,
        gen: &str,
        path: Option<&str>,
        depth: Option<usize>,
        limit: Option<usize>,
        cursor: Option<&str>,
    ) -> Value {
        let rows = self.sqlite_file_rows(gen);
        let mut row_map: HashMap<String, &FileRow> = HashMap::new();
        for row in &rows {
            row_map.insert(row.path.clone(), row);
        }
        let mut child_dirs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut child_files: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut existing_dirs: BTreeSet<String> = BTreeSet::new();
        for row in &rows {
            let parts: Vec<&str> = row.path.split('/').collect();
            let mut parent = String::new();
            for (index, segment) in parts.iter().enumerate() {
                if index + 1 == parts.len() {
                    child_files
                        .entry(parent.clone())
                        .or_default()
                        .push(row.path.clone());
                } else {
                    child_dirs
                        .entry(parent.clone())
                        .or_default()
                        .insert((*segment).to_string());
                    if parent.is_empty() {
                        parent = (*segment).to_string();
                    } else {
                        parent.push('/');
                        parent.push_str(segment);
                    }
                    existing_dirs.insert(parent.clone());
                }
            }
        }
        for files in child_files.values_mut() {
            files.sort();
        }
        let prefix = path.unwrap_or("").trim_matches('/').to_string();
        let root_exists = if prefix.is_empty() {
            !rows.is_empty()
        } else {
            existing_dirs.contains(&prefix)
        };
        let legacy = limit.is_none() && cursor.is_none();
        if legacy {
            let effective_depth = depth.unwrap_or(1).clamp(1, 3);
            let mut dir_paths = Vec::new();
            let mut file_paths = Vec::new();
            if root_exists {
                collect_tree_legacy(
                    &prefix,
                    effective_depth,
                    &child_dirs,
                    &child_files,
                    &existing_dirs,
                    &mut dir_paths,
                    &mut file_paths,
                );
            }
            dir_paths.sort();
            file_paths.sort();
            let mut entries = Vec::new();
            for dir in dir_paths {
                entries.push(json!({
                    "path": dir,
                    "dir": true,
                    "lang": Value::Null,
                    "size": Value::Null,
                    "mtime": Value::Null,
                }));
            }
            for file in file_paths {
                let row = row_map.get(&file).unwrap();
                entries.push(json!({
                    "path": row.path,
                    "dir": false,
                    "lang": row.lang,
                    "size": row.size,
                    "mtime": row.mtime,
                }));
            }
            return json!({"snapshot_id": gen, "entries": entries});
        }
        let limit = limit.expect("paginated oracle requires limit");
        let mut dirs: Vec<String> = if root_exists {
            child_dirs
                .get(&prefix)
                .map(|names| {
                    names
                        .iter()
                        .map(|name| {
                            if prefix.is_empty() {
                                name.clone()
                            } else {
                                format!("{prefix}/{name}")
                            }
                        })
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        dirs.sort();
        let mut files: Vec<String> = if root_exists {
            child_files.get(&prefix).cloned().unwrap_or_default()
        } else {
            Vec::new()
        };
        files.sort();
        let mut dir_pos = 0usize;
        let mut file_pos = 0usize;
        if let Some(raw) = cursor {
            let body = hex_decode(raw.strip_prefix("tree1:").expect("tree1 cursor"))
                .expect("valid cursor hex");
            let payload: Value = serde_json::from_slice(&body).expect("valid cursor json");
            let after_kind = payload["after_kind"].as_str().expect("after_kind");
            let after_path = payload["after_path"].as_str().expect("after_path");
            if after_kind == "dir" {
                dir_pos = dirs
                    .iter()
                    .position(|dir| dir.as_str() > after_path)
                    .unwrap_or(dirs.len());
            } else {
                dir_pos = dirs.len();
                file_pos = files
                    .iter()
                    .position(|file| file.as_str() > after_path)
                    .unwrap_or(files.len());
            }
        }
        let mut entries = Vec::new();
        while entries.len() < limit && dir_pos < dirs.len() {
            let dir = &dirs[dir_pos];
            entries.push(json!({
                "path": dir,
                "dir": true,
                "lang": Value::Null,
                "size": Value::Null,
                "mtime": Value::Null,
            }));
            dir_pos += 1;
        }
        while entries.len() < limit && file_pos < files.len() {
            let file = &files[file_pos];
            let row = row_map.get(file).unwrap();
            entries.push(json!({
                "path": row.path,
                "dir": false,
                "lang": row.lang,
                "size": row.size,
                "mtime": row.mtime,
            }));
            file_pos += 1;
        }
        let has_more = dir_pos < dirs.len() || file_pos < files.len();
        let next_cursor = if has_more {
            let last = entries.last().expect("incomplete page must not be empty");
            let kind = if last["dir"] == true { "dir" } else { "file" };
            json!(raw_tree_cursor(
                gen,
                &prefix,
                kind,
                last["path"].as_str().unwrap(),
                1,
            ))
        } else {
            Value::Null
        };
        json!({
            "snapshot_id": gen,
            "entries": entries,
            "complete": !has_more,
            "next_cursor": next_cursor,
        })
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

async fn assert_tree_generation_parity(
    retained_port: u16,
    default_port: u16,
    fx: &TreeFixture,
    gen: &str,
) {
    let rows = fx.sqlite_file_rows(gen);
    let sizes = fx.blob_sizes(gen);
    assert!(!rows.is_empty());
    assert_eq!(rows.len(), sizes.len(), "{gen}: tracked blob count");
    for row in &rows {
        let blob_size = sizes
            .get(&row.path)
            .unwrap_or_else(|| panic!("{gen}: {} is not tracked in Git", row.path));
        assert_eq!(
            row.size, *blob_size,
            "{gen}: Git blob size mismatch for {}",
            row.path
        );
    }
    let fixed = rows.iter().find(|row| row.path == FIXED_MTIME_TXT).unwrap();
    let expected_mtime = if gen == fx.gen_a {
        1_111_111_111_000
    } else {
        1_222_222_222_000
    };
    assert_eq!(fixed.mtime, expected_mtime, "{gen}: captured fixed mtime");
    let live_shared = fs::read(fx.repo.join(SHARED_TXT)).unwrap();
    assert_eq!(
        live_shared, b"dirty worktree must not appear\n",
        "live worktree dirty content fixture"
    );

    // Legacy (no limit/cursor): depth default/clamp 1..3, dirs before files.
    let legacy_paths: [Option<&str>; 14] = [
        None,
        Some("/"),
        Some(""),
        Some("a"),
        Some("a/"),
        Some("/a/"),
        Some("ab"),
        Some("src"),
        Some("src/dir a"),
        Some("src/wide"),
        Some("中文"),
        Some("missing"),
        Some("src/shared.c"),
        Some("src/dup"),
    ];
    for path in legacy_paths {
        for depth in [None, Some(1), Some(2), Some(3)] {
            let url = tree_url(Some(gen), path, depth, None, None, "");
            let (status, payload, _) = parity_get(retained_port, default_port, &url).await;
            assert_eq!(status, 200, "{url}: {payload}");
            assert_tree_shape(&payload, true);
            assert_eq!(
                payload,
                fx.oracle_tree(gen, path, depth, None, None),
                "{url}"
            );
        }
    }
    for depth in [Some(0), Some(99)] {
        let url = tree_url(Some(gen), Some("src"), depth, None, None, "");
        let (status, payload, _) = parity_get(retained_port, default_port, &url).await;
        assert_eq!(status, 200, "{url}: {payload}");
        assert_tree_shape(&payload, true);
        assert_eq!(
            payload,
            fx.oracle_tree(gen, Some("src"), depth, None, None),
            "{url}"
        );
    }

    let (status, root1, _) = parity_get(
        retained_port,
        default_port,
        &tree_url(Some(gen), None, None, None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{root1}");
    let root1_entries = root1["entries"].as_array().unwrap();
    assert_eq!(
        root1_entries
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["a", "ab", "docs", "src", "中文", "README.md", "zz_root.txt"],
        "{gen}: root depth1 dirs-first ordering"
    );
    for dir_entry in &root1_entries[..5] {
        assert_eq!(dir_entry["dir"], true, "{dir_entry}");
    }
    let readme = &root1_entries[5];
    assert_eq!(readme["dir"], false, "{readme}");
    assert!(readme["lang"].is_string(), "{readme}");
    assert_eq!(
        readme["size"].as_i64().unwrap(),
        fx.raw_blob(gen, ROOT_README).len() as i64,
        "{gen}: README metadata size"
    );
    assert!(
        readme["mtime"].as_i64().unwrap() > 0,
        "{gen}: README captured mtime"
    );
    let fixed_entry = root1_entries
        .iter()
        .find(|entry| entry["path"] == "src")
        .unwrap();
    assert_eq!(fixed_entry["dir"], true, "{fixed_entry}");

    let (status, root2, _) = parity_get(
        retained_port,
        default_port,
        &tree_url(Some(gen), None, Some(2), None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{root2}");
    let root2_paths: Vec<&str> = root2["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert!(root2_paths.contains(&"a/sub"), "{gen}: {root2_paths:?}");
    assert!(root2_paths.contains(&"a/x.c"), "{gen}: {root2_paths:?}");
    assert!(root2_paths.contains(&"src/dup"), "{gen}: {root2_paths:?}");
    assert!(
        !root2_paths.contains(&"a/sub/deep"),
        "{gen}: {root2_paths:?}"
    );
    assert!(
        !root2_paths.contains(&DEEP_FILE),
        "{gen}: depth2 must not include depth3 files: {root2_paths:?}"
    );
    let (status, root3, _) = parity_get(
        retained_port,
        default_port,
        &tree_url(Some(gen), None, Some(3), None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{root3}");
    let root3_paths: Vec<&str> = root3["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert!(
        root3_paths.contains(&"a/sub/deep"),
        "{gen}: {root3_paths:?}"
    );
    // Depth 3 visits the level-3 directory node but does not descend into it,
    // so files directly inside that deepest directory are beyond depth 3.
    assert!(
        !root3_paths.contains(&DEEP_FILE),
        "{gen}: depth3 must not include level-4 files: {root3_paths:?}"
    );
    let (status, a3, _) = parity_get(
        retained_port,
        default_port,
        &tree_url(Some(gen), Some("a"), Some(3), None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{gen}: {a3}");
    assert!(
        a3["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["path"] == DEEP_FILE),
        "{gen}: prefix a depth3 must include {DEEP_FILE}: {a3}"
    );
    assert_eq!(
        a3,
        fx.oracle_tree(gen, Some("a"), Some(3), None, None),
        "{gen}: prefix a depth3 oracle"
    );
    let (status, a1, _) = parity_get(
        retained_port,
        default_port,
        &tree_url(Some(gen), Some("a"), Some(1), None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{a1}");
    assert_eq!(
        a1["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["a/sub", "a/x.c"],
        "{gen}: prefix a entries"
    );
    let (status, ab1, _) = parity_get(
        retained_port,
        default_port,
        &tree_url(Some(gen), Some("ab"), Some(1), None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{ab1}");
    assert_eq!(
        ab1["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["ab/y.c"],
        "{gen}: prefix ab entries"
    );
    let (status, file_prefix, _) = parity_get(
        retained_port,
        default_port,
        &tree_url(Some(gen), Some("src/shared.c"), Some(1), None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{file_prefix}");
    assert_eq!(file_prefix["entries"], json!([]), "{gen}: file as prefix");

    // Opt-in pagination: pages match oracle and default same-pin bytes.
    let paged_paths: [Option<&str>; 12] = [
        None,
        Some("/"),
        Some("a"),
        Some("/a/"),
        Some("ab"),
        Some("src"),
        Some("src/dir a"),
        Some("src/many"),
        Some("src/dup"),
        Some("中文"),
        Some("missing"),
        Some("src/shared.c"),
    ];
    for path in paged_paths {
        for limit in [1usize, 2, 3, 500] {
            let mut cursor: Option<String> = None;
            let mut collected: Vec<Value> = Vec::new();
            let mut pages = 0usize;
            loop {
                pages += 1;
                assert!(
                    pages < 1000,
                    "{gen}: too many pages path={path:?} limit={limit}"
                );
                let url = tree_url(Some(gen), path, None, Some(limit), cursor.as_deref(), "");
                let (status, payload, _) = parity_get(retained_port, default_port, &url).await;
                assert_eq!(status, 200, "{url}: {payload}");
                assert_tree_shape(&payload, false);
                let entries = payload["entries"].as_array().unwrap();
                assert!(entries.len() <= limit, "{url}");
                assert_eq!(
                    payload,
                    fx.oracle_tree(gen, path, None, Some(limit), cursor.as_deref()),
                    "{url}"
                );
                collected.extend(entries.iter().cloned());
                if payload["complete"] == true {
                    break;
                }
                assert!(!entries.is_empty(), "{url}: incomplete page empty");
                cursor = Some(payload["next_cursor"].as_str().unwrap().to_string());
            }
            let legacy = fx.oracle_tree(gen, path, None, None, None);
            assert_eq!(
                Value::Array(collected),
                legacy["entries"],
                "{gen}: pages concat path={path:?} limit={limit}"
            );
        }
    }

    // Exact last pages: complete=true and next_cursor=null.
    let (status, many5, _) = parity_get(
        retained_port,
        default_port,
        &tree_url(Some(gen), Some("src/many"), None, Some(5), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{many5}");
    let expected_many_count = if gen == fx.gen_a { 5 } else { 4 };
    assert_eq!(
        many5["entries"].as_array().unwrap().len(),
        expected_many_count
    );
    assert_eq!(many5["complete"], true);
    assert!(many5["next_cursor"].is_null());
    assert_eq!(
        many5,
        fx.oracle_tree(gen, Some("src/many"), None, Some(5), None)
    );
    let (status, dup1, _) = parity_get(
        retained_port,
        default_port,
        &tree_url(Some(gen), Some("src/dup"), None, Some(1), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{dup1}");
    assert_eq!(dup1["entries"].as_array().unwrap().len(), 1);
    assert_eq!(dup1["complete"], true);
    assert!(dup1["next_cursor"].is_null());
    assert_eq!(
        dup1,
        fx.oracle_tree(gen, Some("src/dup"), None, Some(1), None)
    );

    // Wide directory: 3 dirs + 500 files = 503 direct children; K=500 spans a
    // dir/file boundary across two pages and the final page has 3 items.
    let wide_legacy = fx.oracle_tree(gen, Some(WIDE_DIR), Some(1), None, None);
    let wide_entries = wide_legacy["entries"].as_array().unwrap();
    assert_eq!(wide_entries.len(), 503, "{gen}: wide entries");
    assert_eq!(wide_entries[0]["path"], "src/wide/dir_a");
    assert_eq!(wide_entries[0]["dir"], true);
    assert_eq!(wide_entries[1]["path"], "src/wide/dir_b");
    assert_eq!(wide_entries[2]["path"], "src/wide/dir_c");
    assert_eq!(wide_entries[3]["path"], "src/wide/file_000.txt");
    assert_eq!(wide_entries[502]["path"], "src/wide/file_499.txt");
    let (status, wide1, _) = parity_get(
        retained_port,
        default_port,
        &tree_url(Some(gen), Some(WIDE_DIR), None, Some(500), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{gen}: {wide1}");
    assert_tree_shape(&wide1, false);
    assert_eq!(
        wide1,
        fx.oracle_tree(gen, Some(WIDE_DIR), None, Some(500), None)
    );
    assert_eq!(wide1["entries"].as_array().unwrap().len(), 500);
    assert_eq!(wide1["complete"], false);
    let wide_cursor = wide1["next_cursor"].as_str().unwrap().to_string();
    let (status, wide2, _) = parity_get(
        retained_port,
        default_port,
        &tree_url(
            Some(gen),
            Some(WIDE_DIR),
            None,
            Some(500),
            Some(&wide_cursor),
            "",
        ),
    )
    .await;
    assert_eq!(status, 200, "{gen}: {wide2}");
    assert_tree_shape(&wide2, false);
    assert_eq!(
        wide2,
        fx.oracle_tree(gen, Some(WIDE_DIR), None, Some(500), Some(&wide_cursor))
    );
    assert_eq!(wide2["entries"].as_array().unwrap().len(), 3);
    assert_eq!(wide2["complete"], true);
    assert!(wide2["next_cursor"].is_null());
    let mut wide_collected = wide1["entries"].as_array().unwrap().clone();
    wide_collected.extend(wide2["entries"].as_array().unwrap().clone());
    assert_eq!(Value::Array(wide_collected), wide_legacy["entries"]);

    let mut wide_cursor_state: Option<String> = None;
    let mut wide_all: Vec<Value> = Vec::new();
    let mut wide_pages = 0usize;
    loop {
        wide_pages += 1;
        assert!(wide_pages < 300, "{gen}: wide limit=2 pages");
        let url = tree_url(
            Some(gen),
            Some(WIDE_DIR),
            None,
            Some(2),
            wide_cursor_state.as_deref(),
            "",
        );
        let (status, page, _) = parity_get(retained_port, default_port, &url).await;
        assert_eq!(status, 200, "{url}: {page}");
        assert_tree_shape(&page, false);
        assert_eq!(
            page,
            fx.oracle_tree(
                gen,
                Some(WIDE_DIR),
                None,
                Some(2),
                wide_cursor_state.as_deref()
            ),
            "{url}"
        );
        wide_all.extend(page["entries"].as_array().unwrap().clone());
        if page["complete"] == true {
            break;
        }
        wide_cursor_state = Some(page["next_cursor"].as_str().unwrap().to_string());
    }
    assert_eq!(wide_pages, 252, "{gen}: wide limit=2 page count");
    assert_eq!(Value::Array(wide_all), wide_legacy["entries"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_tree_fixed_generations_oracle_pages_routes_and_chain() {
    let fx = TreeFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());

    // All ten previous constructors keep their exact path sets: tree 404.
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
            "search_with_deadline",
            retained_file_xref_history_refs_blame_search_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "search_symbols_default",
            retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&service)),
        ),
        (
            "search_symbols_with_deadline",
            retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
        (
            "search_symbols_files_default",
            retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(&service)),
        ),
        (
            "search_symbols_files_with_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(
                Arc::clone(&service),
                Duration::from_secs(5),
            ),
        ),
    ] {
        assert_eq!(
            oneshot_status(
                app,
                "GET",
                &tree_url(Some(&fx.gen_a), Some("src"), Some(1), Some(2), None, ""),
            )
            .await,
            StatusCode::NOT_FOUND,
            "{label}"
        );
    }

    // New tree constructor keeps the eight existing retained routes and adds
    // GET /api/v1/tree; descendants/health/other paths stay 404.
    for (label, uri, expected) in [
        (
            "file mounted",
            format!(
                "{FILE_ROUTE}?path={}&snapshot_id={}",
                query_encode(SHARED_C),
                query_encode(&fx.gen_a)
            ),
            StatusCode::OK,
        ),
        (
            "refs mounted",
            "/api/v1/refs?symbol_id=abc".to_string(),
            StatusCode::BAD_REQUEST,
        ),
        (
            "blame mounted",
            "/api/v1/file/blame?path=src/shared.c".to_string(),
            StatusCode::BAD_REQUEST,
        ),
        (
            "history mounted",
            "/api/v1/file/history/pages".to_string(),
            StatusCode::BAD_REQUEST,
        ),
        (
            "search mounted",
            "/api/v1/search?q=shared_fn&snapshot_id=not-resident".to_string(),
            StatusCode::CONFLICT,
        ),
        (
            "symbols mounted",
            "/api/v1/symbols?name=shared_fn&snapshot_id=not-resident".to_string(),
            StatusCode::CONFLICT,
        ),
        (
            "files mounted",
            "/api/v1/files?path=shared&snapshot_id=not-resident".to_string(),
            StatusCode::CONFLICT,
        ),
        (
            "tree mounted",
            tree_url(Some("not-resident"), None, None, None, None, ""),
            StatusCode::CONFLICT,
        ),
        (
            "tree legacy mounted",
            tree_url(Some(&fx.gen_b), Some("src"), Some(2), None, None, ""),
            StatusCode::OK,
        ),
        (
            "tree descendants not mounted",
            format!(
                "/api/v1/tree/descendants?snapshot_id={}&directory=src",
                query_encode(&fx.gen_a)
            ),
            StatusCode::NOT_FOUND,
        ),
        (
            "health not mounted",
            "/api/v1/health".to_string(),
            StatusCode::NOT_FOUND,
        ),
    ] {
        assert_eq!(
            oneshot_status(
                retained_file_xref_history_refs_blame_search_symbols_files_tree_router(Arc::clone(
                    &service
                )),
                "GET",
                &uri,
            )
            .await,
            expected,
            "{label}"
        );
    }

    let (port, server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_router(Arc::clone(
            &service,
        )),
    )
    .await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;
    let (default_b_port, default_b) = start_default_http(&fx.index, &fx.gen_b).await;

    let tombstone = b"gen-current-tombstone-must-never-be-read\n";
    fs::write(fx.index.join("CURRENT"), tombstone).unwrap();

    assert_tree_generation_parity(port, default_a_port, &fx, &fx.gen_a).await;
    assert_tree_generation_parity(port, default_b_port, &fx, &fx.gen_b).await;

    // Query validation errors / pin precedence for valid gen_a pins.
    for url in [
        tree_url(Some(&fx.gen_a), Some("a"), None, Some(0), None, ""),
        tree_url(Some(&fx.gen_a), Some("a"), None, Some(501), None, ""),
        tree_url(Some(&fx.gen_a), Some("a"), Some(2), Some(1), None, ""),
        tree_url(Some(&fx.gen_a), Some("a"), Some(99), Some(1), None, ""),
        format!("{TREE_ROUTE}?path=a&cursor=not-a-cursor"),
        format!("{TREE_ROUTE}?path=a&limit=1&cursor=not-a-cursor"),
        format!("{TREE_ROUTE}?path=a&limit=1&cursor=tree1%3Azz"),
        format!("{TREE_ROUTE}?depth=-1"),
        format!("{TREE_ROUTE}?depth=abc"),
        format!("{TREE_ROUTE}?limit=-1"),
        format!("{TREE_ROUTE}?limit=abc"),
        format!("{TREE_ROUTE}?limit=1&limit=2"),
        format!("{TREE_ROUTE}?depth=1&depth=2"),
        format!("{TREE_ROUTE}?path=a&path=b"),
        format!(
            "{TREE_ROUTE}?limit=1&snapshot_id={}&snapshot_id={}",
            fx.gen_a, fx.gen_a
        ),
    ] {
        let (status, error, _) = parity_get(port, default_a_port, &url).await;
        assert_error_envelope(status, &error, 400, "bad_request");
    }

    // Cursor without explicit limit is rejected; legacy depth>1 without limit
    // remains valid; depth=0 clamps to 1 and pairs with pagination.
    let (status, a_first, _) = parity_get(
        port,
        default_a_port,
        &tree_url(Some(&fx.gen_a), Some("a"), None, Some(1), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{a_first}");
    assert_tree_shape(&a_first, false);
    assert_eq!(
        a_first,
        fx.oracle_tree(&fx.gen_a, Some("a"), None, Some(1), None)
    );
    let cursor_a = a_first["next_cursor"].as_str().unwrap().to_string();
    for url in [
        format!("{TREE_ROUTE}?path=a&cursor={}", query_encode(&cursor_a)),
        format!(
            "{TREE_ROUTE}?path=a&snapshot_id={}&cursor={}",
            fx.gen_a,
            query_encode(&cursor_a)
        ),
    ] {
        let (status, error, _) = parity_get(port, default_a_port, &url).await;
        assert_error_envelope(status, &error, 400, "bad_request");
    }
    let (status, depth_zero, _) = parity_get(
        port,
        default_a_port,
        &tree_url(Some(&fx.gen_a), Some("a"), Some(0), Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{depth_zero}");
    assert_eq!(
        depth_zero,
        fx.oracle_tree(&fx.gen_a, Some("a"), Some(0), Some(2), None)
    );

    // Cursor directory binding: normalized /a/, a are the same directory;
    // sibling/root/subdirectory switches are 400 and matched to default HTTP.
    let (status, first_slash, _) = parity_get(
        port,
        default_a_port,
        &tree_url(Some(&fx.gen_a), Some("/a/"), None, Some(1), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{first_slash}");
    assert_eq!(
        first_slash,
        fx.oracle_tree(&fx.gen_a, Some("/a/"), None, Some(1), None)
    );
    let slash_cursor = first_slash["next_cursor"].as_str().unwrap().to_string();
    let (status, same_dir, _) = parity_get(
        port,
        default_a_port,
        &tree_url(
            Some(&fx.gen_a),
            Some("a"),
            None,
            Some(2),
            Some(&slash_cursor),
            "",
        ),
    )
    .await;
    assert_eq!(status, 200, "{same_dir}");
    assert_eq!(
        same_dir,
        fx.oracle_tree(&fx.gen_a, Some("a"), None, Some(2), Some(&slash_cursor))
    );
    for wrong_dir in ["ab", "/", "a/sub"] {
        let url = tree_url(
            Some(&fx.gen_a),
            Some(wrong_dir),
            None,
            Some(1),
            Some(&slash_cursor),
            "",
        );
        let (status, error, _) = parity_get(port, default_a_port, &url).await;
        assert_error_envelope(status, &error, 400, "bad_request");
    }

    // Raw tree1 cursor boundary/version/decode validation and accepted
    // handcrafted boundaries under the same pinned snapshot/directory.
    let long_dir = format!("d{}", "x".repeat(4096));
    let long_path = format!("a/{}", "x".repeat(4097));
    let long_snapshot = "g".repeat(4097);
    let bad_cursors = vec![
        raw_tree_cursor(&fx.gen_a, "a", "weird", "a/x.c", 1),
        raw_tree_cursor(&fx.gen_a, "a", "dir", "", 1),
        raw_tree_cursor(&fx.gen_a, "a", "dir", "ab/y.c", 1),
        raw_tree_cursor(&fx.gen_a, "a", "file", "a", 1),
        raw_tree_cursor(&fx.gen_a, "a", "dir", &long_path, 1),
        raw_tree_cursor(&fx.gen_a, &long_dir, "dir", "a/x.c", 1),
        raw_tree_cursor(&fx.gen_a, "a\u{0000}b", "dir", "a/x.c", 1),
        raw_tree_cursor(&fx.gen_a, "a", "dir", "a/x\u{0000}.c", 1),
        raw_tree_cursor("", "a", "dir", "a/x.c", 1),
        raw_tree_cursor(&long_snapshot, "a", "dir", "a/x.c", 1),
        raw_tree_cursor(&fx.gen_a, "a", "dir", "a/x.c", 2),
        format!("tree1:{}", "0".repeat(5)),
        "tree2:00".to_string(),
        "tree1:".to_string(),
        "tree1:nothex".to_string(),
    ];
    for bad in bad_cursors {
        let url = tree_url(Some(&fx.gen_a), Some("a"), None, Some(1), Some(&bad), "");
        let (status, error, _) = parity_get(port, default_a_port, &url).await;
        assert_error_envelope(status, &error, 400, "bad_request");
    }
    let boundary_file = raw_tree_cursor(&fx.gen_a, "a", "file", "a/sub/deep/z.c", 1);
    let (status, boundary_page, _) = parity_get(
        port,
        default_a_port,
        &tree_url(
            Some(&fx.gen_a),
            Some("a"),
            None,
            Some(2),
            Some(&boundary_file),
            "",
        ),
    )
    .await;
    assert_eq!(status, 200, "{boundary_page}");
    assert_eq!(
        boundary_page,
        fx.oracle_tree(&fx.gen_a, Some("a"), None, Some(2), Some(&boundary_file))
    );
    let boundary_dir = raw_tree_cursor(&fx.gen_a, "a", "dir", "a/zzz", 1);
    let (status, boundary_dir_page, _) = parity_get(
        port,
        default_a_port,
        &tree_url(
            Some(&fx.gen_a),
            Some("a"),
            None,
            Some(1),
            Some(&boundary_dir),
            "",
        ),
    )
    .await;
    assert_eq!(status, 200, "{boundary_dir_page}");
    assert_eq!(
        boundary_dir_page,
        fx.oracle_tree(&fx.gen_a, Some("a"), None, Some(1), Some(&boundary_dir))
    );

    // Unknown extra parameters ignored with identical bytes/oracle results.
    let base_legacy = tree_url(Some(&fx.gen_a), Some("src"), Some(2), None, None, "");
    let (_, base_legacy_payload, base_legacy_body) =
        parity_get(port, default_a_port, &base_legacy).await;
    let base_page = tree_url(
        Some(&fx.gen_a),
        Some("src"),
        None,
        Some(2),
        Some(&cursor_a_for_src(&fx, port, default_a_port).await),
        "",
    );
    let (_, base_page_payload, base_page_body) = parity_get(port, default_a_port, &base_page).await;
    for extra in [
        "&future=1",
        "&future=1&future=2",
        "&root=/etc/passwd",
        "&repo=/elsewhere",
        "&commit=deadbeef",
        "&deadline_ms=0",
        "&max%5Fbytes=1",
        "&directory=../../etc",
    ] {
        let (status, payload, body) =
            parity_get(port, default_a_port, &format!("{base_legacy}{extra}")).await;
        assert_eq!(status, 200, "{extra}: {payload}");
        assert_eq!(body, base_legacy_body, "{extra}");
        assert_eq!(payload, base_legacy_payload, "{extra}");
        let (status, payload, body) =
            parity_get(port, default_a_port, &format!("{base_page}{extra}")).await;
        assert_eq!(status, 200, "{extra}: {payload}");
        assert_eq!(body, base_page_body, "{extra}");
        assert_eq!(payload, base_page_payload, "{extra}");
    }

    // Bad pins: empty/invalid/padded/non-resident/traversal are typed 409,
    // zero admission and zero cold-load; CURRENT is a tombstone; extraction
    // errors stay 400 before handler pin precedence.
    let load_attempts_before = service.registry_status().load_attempts_total;
    for bad_pin in [
        "",
        "   ",
        &format!(" {} ", fx.gen_a),
        &fx.gen_c,
        "../gen",
        "/etc/passwd",
        "CURRENT",
    ] {
        let stats_before = service.admission_stats();
        let url = tree_url(Some(bad_pin), Some("src"), Some(1), Some(2), None, "");
        let (status, headers, error, _) = http_json(port, "GET", &url).await;
        assert_error_envelope(status, &error, 409, "snapshot_mismatch");
        assert_eq!(header_value(&headers, "retry-after"), None);
        let (default_status, _, default_body) = http_raw(default_a_port, "GET", &url).await;
        assert_eq!(default_status, 409, "{bad_pin}: {:?}", default_body);
        let default_json: Value = serde_json::from_slice(&default_body).unwrap();
        assert_eq!(default_json["code"], "snapshot_mismatch");
        assert_eq!(default_json["retryable"], false);
        let precedence_url = tree_url(Some(bad_pin), Some("src"), Some(99), Some(0), None, "");
        let (pstatus, _, perror, _) = http_json(port, "GET", &precedence_url).await;
        assert_error_envelope(pstatus, &perror, 409, "snapshot_mismatch");
        let stats_after = service.admission_stats();
        assert_eq!(
            stats_after.executions_started_total, stats_before.executions_started_total,
            "{bad_pin}"
        );
        assert_eq!(
            stats_after.queue_entries_total, stats_before.queue_entries_total,
            "{bad_pin}"
        );
    }
    assert_eq!(
        service.registry_status().load_attempts_total,
        load_attempts_before
    );
    let (status, _headers, error, _) = http_json(
        port,
        "GET",
        &format!("{TREE_ROUTE}?snapshot_id=wrong&limit=abc&path=src"),
    )
    .await;
    assert_error_envelope(status, &error, 400, "bad_request");
    assert!(matches!(
        service
            .prepare_request(RequestGenerationSelector::Pinned(fx.gen_c.clone()))
            .unwrap_err(),
        RetainedServiceError::PinNotResident { .. }
    ));
    assert!(matches!(
        service.pin_generation(&fx.gen_c).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));

    // Tree lists only indexed snapshot paths: dirty/untracked worktree files
    // never appear; pinned selected path reads the same captured Git blob.
    for gen in [&fx.gen_a, &fx.gen_b] {
        let default_gen_port = if gen == &fx.gen_a {
            default_a_port
        } else {
            default_b_port
        };
        let (status, src_tree, _) = parity_get(
            port,
            default_gen_port,
            &tree_url(Some(gen), Some("src"), Some(1), None, None, ""),
        )
        .await;
        assert_eq!(status, 200, "{gen}: {src_tree}");
        let paths: Vec<&str> = src_tree["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect();
        assert!(!paths.contains(&"src/dirty_only.txt"), "{gen}: {paths:?}");
        match gen.as_str() {
            g if g == fx.gen_a => {
                assert!(paths.contains(&A_ONLY), "{gen}: {paths:?}");
                assert!(!paths.contains(&B_ONLY), "{gen}: {paths:?}");
                assert!(!paths.contains(&C_ONLY), "{gen}: {paths:?}");
            }
            g if g == fx.gen_b => {
                assert!(!paths.contains(&A_ONLY), "{gen}: {paths:?}");
                assert!(paths.contains(&B_ONLY), "{gen}: {paths:?}");
                assert!(!paths.contains(&C_ONLY), "{gen}: {paths:?}");
            }
            _ => unreachable!(),
        }
        let (status, dirty_probe, _) = parity_get(
            port,
            default_gen_port,
            &tree_url(Some(gen), Some("src/dirty_only"), None, Some(5), None, ""),
        )
        .await;
        assert_eq!(status, 200, "{gen}: {dirty_probe}");
        assert_eq!(dirty_probe["entries"], json!([]));
        assert_eq!(dirty_probe["complete"], true);
        assert!(dirty_probe["next_cursor"].is_null());

        let file_url = format!(
            "{FILE_ROUTE}?path={}&snapshot_id={}",
            query_encode(SHARED_TXT),
            query_encode(gen)
        );
        let (status, file_payload, _) = parity_get(port, default_gen_port, &file_url).await;
        assert_eq!(status, 200, "{gen}: {file_payload}");
        let expected_blob = fx.raw_blob(gen, SHARED_TXT);
        let expected_lines: Vec<&str> = std::str::from_utf8(&expected_blob)
            .unwrap()
            .split('\n')
            .collect();
        assert_eq!(
            file_payload["lines"]
                .as_array()
                .unwrap()
                .iter()
                .map(|line| line.as_str().unwrap())
                .collect::<Vec<_>>(),
            expected_lines,
            "{gen}: pinned GET file must match captured Git blob"
        );
    }

    // A/B default switch: A cursor created before switch is rejected without
    // pin on default B, continues A with pin gen_a, and fresh B pages work.
    let (status, a_src_page1, _) = parity_get(
        port,
        default_a_port,
        &tree_url(Some(&fx.gen_a), Some("src"), None, Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{a_src_page1}");
    let a_src_cursor = a_src_page1["next_cursor"].as_str().unwrap().to_string();
    let (status, b_src_page1, _) = parity_get(
        port,
        default_b_port,
        &tree_url(Some(&fx.gen_b), Some("src"), None, Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{b_src_page1}");
    let b_src_cursor = b_src_page1["next_cursor"].as_str().unwrap().to_string();
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();

    // A cursor without pin on default B -> 409 snapshot_mismatch.
    let (status, _headers, error, _) = http_json(
        port,
        "GET",
        &tree_url(None, Some("src"), None, Some(2), Some(&a_src_cursor), ""),
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    let (status, _headers, error, _) = http_json(
        port,
        "GET",
        &tree_url(
            Some(&fx.gen_b),
            Some("src"),
            None,
            Some(2),
            Some(&a_src_cursor),
            "",
        ),
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    let (status, _headers, error, _) = http_json(
        port,
        "GET",
        &tree_url(
            Some(&fx.gen_a),
            Some("src"),
            None,
            Some(2),
            Some(&b_src_cursor),
            "",
        ),
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    // Cross-directory same generation remains 400.
    let (status, _, wrong_dir_error, _) = http_json(
        port,
        "GET",
        &tree_url(
            Some(&fx.gen_a),
            Some("ab"),
            None,
            Some(2),
            Some(&a_src_cursor),
            "",
        ),
    )
    .await;
    assert_error_envelope(status, &wrong_dir_error, 400, "bad_request");

    // Pin A continues exactly A page 2 despite default B; full A pinned paging
    // concatenates to A legacy src entries with no duplicates/missing items.
    let (status, a_page2, _) = parity_get(
        port,
        default_a_port,
        &tree_url(
            Some(&fx.gen_a),
            Some("src"),
            None,
            Some(2),
            Some(&a_src_cursor),
            "",
        ),
    )
    .await;
    assert_eq!(status, 200, "{a_page2}");
    assert_eq!(
        a_page2,
        fx.oracle_tree(&fx.gen_a, Some("src"), None, Some(2), Some(&a_src_cursor))
    );
    let mut a_cursor_state: Option<String> = None;
    let mut a_all: Vec<Value> = Vec::new();
    loop {
        let url = tree_url(
            Some(&fx.gen_a),
            Some("src"),
            None,
            Some(2),
            a_cursor_state.as_deref(),
            "",
        );
        let (status, page, _) = parity_get(port, default_a_port, &url).await;
        assert_eq!(status, 200, "{url}: {page}");
        assert_eq!(
            page,
            fx.oracle_tree(
                &fx.gen_a,
                Some("src"),
                None,
                Some(2),
                a_cursor_state.as_deref()
            ),
            "{url}"
        );
        a_all.extend(page["entries"].as_array().unwrap().clone());
        if page["complete"] == true {
            break;
        }
        a_cursor_state = Some(page["next_cursor"].as_str().unwrap().to_string());
    }
    let a_legacy = fx.oracle_tree(&fx.gen_a, Some("src"), Some(1), None, None);
    assert_eq!(Value::Array(a_all.clone()), a_legacy["entries"]);
    let a_paths: Vec<&str> = a_all
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    let mut unique_a = a_paths.clone();
    unique_a.sort_unstable();
    unique_a.dedup();
    assert_eq!(unique_a.len(), a_paths.len(), "A continuation duplicate");

    // Default B fresh no-pin pages match default_b bytes and oracle.
    let mut b_cursor_state: Option<String> = None;
    let mut b_all: Vec<Value> = Vec::new();
    loop {
        let url = tree_url(
            None,
            Some("src"),
            None,
            Some(2),
            b_cursor_state.as_deref(),
            "",
        );
        let (status, page, _) = parity_get(port, default_b_port, &url).await;
        assert_eq!(status, 200, "{url}: {page}");
        assert_eq!(page["snapshot_id"], fx.gen_b);
        assert_eq!(
            page,
            fx.oracle_tree(
                &fx.gen_b,
                Some("src"),
                None,
                Some(2),
                b_cursor_state.as_deref()
            ),
            "{url}"
        );
        b_all.extend(page["entries"].as_array().unwrap().clone());
        if page["complete"] == true {
            break;
        }
        b_cursor_state = Some(page["next_cursor"].as_str().unwrap().to_string());
    }
    let b_legacy = fx.oracle_tree(&fx.gen_b, Some("src"), Some(1), None, None);
    assert_eq!(Value::Array(b_all), b_legacy["entries"]);
    assert_ne!(a_legacy, b_legacy);

    // Pinned A remains readable while default is B; unknown pin errors.
    let (status, a_src_after_switch, _) = parity_get(
        port,
        default_a_port,
        &tree_url(Some(&fx.gen_a), Some("src"), Some(1), None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{a_src_after_switch}");
    assert_eq!(a_src_after_switch, a_legacy);
    let (status, _headers, error, _) = http_json(
        port,
        "GET",
        &tree_url(Some("gen_c_or_unknown"), None, None, None, None, ""),
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");

    // Release A (now unused and no longer default), load C; A pin now 409
    // non-resident, B pin still readable, C parity over legacy+pagination.
    assert!(service.release_resident(&fx.gen_a).unwrap());
    let stats_before_nonresident = service.admission_stats();
    let (status, _headers, error, _) = http_json(
        port,
        "GET",
        &tree_url(Some(&fx.gen_a), Some("src"), Some(1), None, None, ""),
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    let stats_after_nonresident = service.admission_stats();
    assert_eq!(
        stats_after_nonresident.executions_started_total,
        stats_before_nonresident.executions_started_total
    );
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (default_c_port, default_c) = start_default_http(&fx.index, &fx.gen_c).await;
    assert_tree_generation_parity(port, default_c_port, &fx, &fx.gen_c).await;
    let (status, c_src, _) = parity_get(
        port,
        default_c_port,
        &tree_url(Some(&fx.gen_c), Some("src"), Some(1), None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{c_src}");
    let c_src_paths: Vec<&str> = c_src["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert!(c_src_paths.contains(&C_ONLY), "{c_src_paths:?}");
    assert!(c_src_paths.contains(&B_ONLY), "{c_src_paths:?}");
    assert!(!c_src_paths.contains(&A_ONLY), "{c_src_paths:?}");

    service.switch_default(&fx.gen_b, &fx.gen_c).unwrap();
    let (status, c_nopin, _) = parity_get(
        port,
        default_c_port,
        &tree_url(None, Some("src"), Some(1), None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{c_nopin}");
    assert_eq!(c_nopin["snapshot_id"], fx.gen_c);
    assert_eq!(c_nopin, c_src);
    let (status, _headers, error, _) = http_json(
        port,
        "GET",
        &tree_url(Some(&fx.gen_a), None, None, None, None, ""),
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    let (status, b_nopin, _) = parity_get(
        port,
        default_b_port,
        &tree_url(Some(&fx.gen_b), Some("src"), Some(1), None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{b_nopin}");
    assert_eq!(b_nopin, b_legacy);
    // Cursor from B rejected on C (default or explicit C pin).
    let (status, _headers, error, _) = http_json(
        port,
        "GET",
        &tree_url(
            Some(&fx.gen_c),
            Some("src"),
            None,
            Some(2),
            Some(&b_src_cursor),
            "",
        ),
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");

    // HEAD uses axum default GET fallback for legacy/paginated/error paths;
    // other methods 405; descendants/health 404.
    for url in [
        tree_url(Some(&fx.gen_c), Some("src"), Some(1), None, None, ""),
        tree_url(Some(&fx.gen_c), Some("src"), None, Some(2), None, ""),
        format!("{TREE_ROUTE}?limit=0"),
    ] {
        let default_port = default_c_port;
        let (get_status, get_headers, _) = http_raw(port, "GET", &url).await;
        let (head_status, head_headers, head_body) = http_raw(port, "HEAD", &url).await;
        let (default_get_status, default_headers, _) = http_raw(default_port, "GET", &url).await;
        assert_eq!(head_status, get_status, "{url}");
        assert_eq!(head_status, default_get_status, "{url}");
        assert_eq!(head_body, b"", "{url}");
        assert_ne!(head_status, 405, "{url}");
        assert_eq!(
            header_value(&head_headers, "content-type"),
            Some("application/json")
        );
        assert_eq!(
            header_value(&head_headers, "content-type"),
            header_value(&get_headers, "content-type"),
            "{url}"
        );
        assert_eq!(
            header_value(&head_headers, "content-type"),
            header_value(&default_headers, "content-type"),
            "{url}"
        );
        if let Some(length) = header_value(&get_headers, "content-length") {
            assert_eq!(
                header_value(&head_headers, "content-length"),
                Some(length),
                "{url}"
            );
        }
    }
    for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
        let (status, _headers, _body) = http_raw(
            port,
            method,
            &tree_url(None, Some("src"), Some(1), None, None, ""),
        )
        .await;
        assert_eq!(status, 405, "{method}");
    }
    let (descendants_status, _, _) = http_raw(port, "GET", "/api/v1/tree/descendants").await;
    assert_eq!(descendants_status, 404);
    let (health_status, _, _) = http_raw(port, "GET", "/api/v1/health").await;
    assert_eq!(health_status, 404);

    fs::write(fx.index.join("CURRENT"), &fx.current_before).unwrap();
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(default_a).await;
    stop_router(default_b).await;
    stop_router(default_c).await;
}

async fn cursor_a_for_src(fx: &TreeFixture, port: u16, default_port: u16) -> String {
    let (status, page, _) = parity_get(
        port,
        default_port,
        &tree_url(Some(&fx.gen_a), Some("src"), None, Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{page}");
    page["next_cursor"].as_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_tree_deadline_constructor_compatibility_and_no_default() {
    let fx = TreeFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 4, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());

    let (normal_port, normal_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_router(Arc::clone(
            &service,
        )),
    )
    .await;
    let (zero_port, zero_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_router_with_deadline(
            Arc::clone(&service),
            Duration::ZERO,
        ),
    )
    .await;
    let (default_a_port, default_a) = start_default_http(&fx.index, &fx.gen_a).await;

    let legacy_url = tree_url(Some(&fx.gen_a), Some("src"), Some(2), None, None, "");
    let (status, normal_tree, _) = parity_get(normal_port, default_a_port, &legacy_url).await;
    assert_eq!(status, 200, "{normal_tree}");
    assert_eq!(
        normal_tree,
        fx.oracle_tree(&fx.gen_a, Some("src"), Some(2), None, None)
    );
    let page_url = tree_url(Some(&fx.gen_a), Some("src"), None, Some(2), None, "");
    let (status, normal_page, _) = parity_get(normal_port, default_a_port, &page_url).await;
    assert_eq!(status, 200, "{normal_page}");
    assert_eq!(
        normal_page,
        fx.oracle_tree(&fx.gen_a, Some("src"), None, Some(2), None)
    );
    let search_url = format!(
        "/api/v1/search?q={}&snapshot_id={}",
        query_encode("shared_fn"),
        query_encode(&fx.gen_a)
    );
    let (status, normal_search, _) = parity_get(normal_port, default_a_port, &search_url).await;
    assert_eq!(status, 200, "{normal_search}");

    // Explicit zero search deadline only affects search; tree/files/symbols
    // stay normal; slot/pool/lease recovered afterwards.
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
    assert_eq!(after.search_cancelled_before_start_total, 0);
    assert_eq!(after.executing_now, 0);
    assert_eq!(after.in_flight_now, 0);
    assert_eq!(after.available_permits, 1);
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);

    let (status, zero_tree, _) = parity_get(zero_port, default_a_port, &legacy_url).await;
    assert_eq!(status, 200, "{zero_tree}");
    assert_eq!(zero_tree, normal_tree);
    let (status, zero_page, _) = parity_get(zero_port, default_a_port, &page_url).await;
    assert_eq!(status, 200, "{zero_page}");
    assert_eq!(zero_page, normal_page);
    let files_url_a = format!(
        "/api/v1/files?path=shared&snapshot_id={}",
        query_encode(&fx.gen_a)
    );
    let (status, zero_files, _) = parity_get(zero_port, default_a_port, &files_url_a).await;
    assert_eq!(status, 200, "{zero_files}");
    let symbols_url_a = format!(
        "/api/v1/symbols?name=shared_fn&snapshot_id={}",
        query_encode(&fx.gen_a)
    );
    let (status, zero_symbols, _) = parity_get(zero_port, default_a_port, &symbols_url_a).await;
    assert_eq!(status, 200, "{zero_symbols}");
    let (status, recovered_search, _) = parity_get(normal_port, default_a_port, &search_url).await;
    assert_eq!(status, 200, "{recovered_search}");

    // Previous constructors keep tree 404 and compatible search/files/symbols.
    for (label, app) in [
        (
            "old_search_default",
            retained_file_xref_history_refs_blame_search_router(Arc::clone(&service)),
        ),
        (
            "old_search_deadline",
            retained_file_xref_history_refs_blame_search_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
        ),
        (
            "old_search_symbols_default",
            retained_file_xref_history_refs_blame_search_symbols_router(Arc::clone(&service)),
        ),
        (
            "old_search_symbols_deadline",
            retained_file_xref_history_refs_blame_search_symbols_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
        ),
        (
            "old_files_default",
            retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(&service)),
        ),
        (
            "old_files_deadline",
            retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
        ),
    ] {
        assert_eq!(
            oneshot_status(app, "GET", &legacy_url).await,
            StatusCode::NOT_FOUND,
            "{label}"
        );
    }
    assert_eq!(
        oneshot_status(
            retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
            "GET",
            &search_url,
        )
        .await,
        StatusCode::GATEWAY_TIMEOUT
    );
    assert_eq!(
        oneshot_status(
            retained_file_xref_history_refs_blame_search_symbols_files_router(Arc::clone(&service)),
            "GET",
            &files_url_a,
        )
        .await,
        StatusCode::OK
    );
    assert_eq!(
        oneshot_status(
            retained_file_xref_history_refs_blame_search_symbols_files_router_with_deadline(
                Arc::clone(&service),
                Duration::ZERO,
            ),
            "GET",
            &symbols_url_a,
        )
        .await,
        StatusCode::OK
    );

    // Tree error parity / pin precedence / zero admission for bad pins.
    for url in [
        format!("{TREE_ROUTE}?limit=0"),
        format!("{TREE_ROUTE}?limit=501"),
        format!("{TREE_ROUTE}?depth=2&limit=1"),
        format!("{TREE_ROUTE}?depth=99&limit=1"),
        format!("{TREE_ROUTE}?limit=abc"),
        format!("{TREE_ROUTE}?limit=-1"),
        format!("{TREE_ROUTE}?depth=abc"),
        format!("{TREE_ROUTE}?limit=1&limit=2"),
        format!("{TREE_ROUTE}?path=a&depth=1&depth=2"),
        format!("{TREE_ROUTE}?depth=18446744073709551616"),
        format!("{TREE_ROUTE}?limit=18446744073709551616"),
    ] {
        let (status, error, _) = parity_get(zero_port, default_a_port, &url).await;
        assert_error_envelope(status, &error, 400, "bad_request");
    }
    let before_bad_pin = service.admission_stats();
    let bad_pin_url = tree_url(Some("wrong-pin"), Some("src"), Some(99), Some(0), None, "");
    let (status, headers, error, _) = http_json(zero_port, "GET", &bad_pin_url).await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    assert_eq!(header_value(&headers, "retry-after"), None);
    let after_bad_pin = service.admission_stats();
    assert_eq!(
        after_bad_pin.executions_started_total,
        before_bad_pin.executions_started_total
    );
    assert_eq!(
        after_bad_pin.queue_entries_total,
        before_bad_pin.queue_entries_total
    );
    let (status, recovered_tree, _) = parity_get(normal_port, default_a_port, &legacy_url).await;
    assert_eq!(status, 200, "{recovered_tree}");

    // No initialized default: no-pin 503 busy Retry-After 1, zero admission
    // and zero cold-load/CURRENT read; explicit pin still works.
    let no_default = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(no_default.pin_generation(&fx.gen_a).unwrap());
    let (no_default_port, no_default_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_router(Arc::clone(
            &no_default,
        )),
    )
    .await;
    let load_attempts_before = no_default.registry_status().load_attempts_total;
    for url in [
        tree_url(None, Some("src"), Some(1), None, None, ""),
        tree_url(None, Some("src"), None, Some(2), None, ""),
    ] {
        let (status, headers, error, _) = http_json(no_default_port, "GET", &url).await;
        assert_error_envelope(status, &error, 503, "busy");
        assert_eq!(header_value(&headers, "retry-after"), Some("1"));
        assert!(
            error["error"]
                .as_str()
                .unwrap()
                .contains("no default generation"),
            "{url}: {error}"
        );
    }
    let nd_stats = no_default.admission_stats();
    assert_eq!(nd_stats.executions_started_total, 0);
    assert_eq!(nd_stats.queue_entries_total, 0);
    assert_eq!(
        no_default.registry_status().load_attempts_total,
        load_attempts_before
    );
    let (status, _headers, pinned_a, _) = http_json(
        no_default_port,
        "GET",
        &tree_url(Some(&fx.gen_a), Some("src"), Some(2), None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{pinned_a}");
    assert_tree_shape(&pinned_a, true);
    assert_eq!(pinned_a["snapshot_id"], fx.gen_a);
    assert_eq!(
        pinned_a,
        fx.oracle_tree(&fx.gen_a, Some("src"), Some(2), None, None)
    );
    let (status, _headers, error, _) = http_json(
        no_default_port,
        "GET",
        &tree_url(Some("gen_c_or_unknown"), Some("src"), None, None, None, ""),
    )
    .await;
    assert_error_envelope(status, &error, 409, "snapshot_mismatch");
    assert_eq!(
        no_default.registry_status().load_attempts_total,
        load_attempts_before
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
async fn retained_http_tree_queue_saturation_timeout_queued_rst_and_recovery_over_real_tcp() {
    let fx = TreeFixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 1, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let (port, server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_router(Arc::clone(
            &service,
        )),
    )
    .await;

    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let holder_started = service.admission_stats().executions_started_total;
    let queued_url = tree_url(None, Some("src"), None, Some(2), None, "");
    let queued_task = {
        let queued_url = queued_url.clone();
        tokio::spawn(async move { http_json(port, "GET", &queued_url).await })
    };
    wait_until(
        Duration::from_secs(5),
        || service.status().waiting_queued_requests >= 1,
        "HTTP tree request queued",
    )
    .await;

    let (sat_status, sat_headers, sat_error, _) = http_json(
        port,
        "GET",
        &tree_url(None, Some("src"), None, Some(1), None, ""),
    )
    .await;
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
    let (queued_status, _, queued_payload, _) = queued_task.await.unwrap();
    assert_eq!(queued_status, 200, "{queued_payload}");
    assert_tree_shape(&queued_payload, false);
    assert_eq!(queued_payload["snapshot_id"], fx.gen_a);
    assert_eq!(
        queued_payload,
        fx.oracle_tree(&fx.gen_a, Some("src"), None, Some(2), None)
    );
    assert_eq!(service.status().waiting_queued_requests, 0);
    assert_eq!(
        service.admission_stats().executions_started_total,
        holder_started + 1
    );

    let (status, _, unpinned_b, _) = http_json(
        port,
        "GET",
        &tree_url(None, Some("src"), None, Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{unpinned_b}");
    assert_eq!(unpinned_b["snapshot_id"], fx.gen_b);
    assert_eq!(
        unpinned_b,
        fx.oracle_tree(&fx.gen_b, Some("src"), None, Some(2), None)
    );
    let (status, _, explicit_a, _) = http_json(
        port,
        "GET",
        &tree_url(Some(&fx.gen_a), Some("src"), None, Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{explicit_a}");
    assert_eq!(explicit_a["snapshot_id"], fx.gen_a);
    assert_eq!(
        explicit_a,
        fx.oracle_tree(&fx.gen_a, Some("src"), None, Some(2), None)
    );

    // External checkout holds A's only SQLite connection: pinned A tree is
    // typed 503 busy; B remains readable; A recovers after drop.
    let prepared_a = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let checkout = prepared_a.acquire_checkout().unwrap();
    let admission_before_no_idle = service.admission_stats();
    let (status, headers, error, _) = http_json(
        port,
        "GET",
        &tree_url(Some(&fx.gen_a), Some("src"), Some(1), None, None, ""),
    )
    .await;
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
    assert!(
        service.admission_stats().executions_never_started_total
            > admission_before_no_idle.executions_never_started_total
    );
    let (status, _, still_b, _) = http_json(
        port,
        "GET",
        &tree_url(Some(&fx.gen_b), Some("src"), None, Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{still_b}");
    assert_eq!(still_b["snapshot_id"], fx.gen_b);
    drop(checkout);
    drop(prepared_a);
    let (status, _, recovered_a, _) = http_json(
        port,
        "GET",
        &tree_url(Some(&fx.gen_a), Some("src"), Some(1), None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{recovered_a}");
    assert_eq!(recovered_a["snapshot_id"], fx.gen_a);

    // Real TCP zero-linger queued RST: cleanup with zero extra execution.
    let (holder, release_holder) = start_blocking_holder(Arc::clone(&service)).await;
    let stats_holder_rst = service.admission_stats();
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_zero_linger().unwrap();
    let mut client = socket
        .connect(format!("127.0.0.1:{port}").parse().unwrap())
        .await
        .unwrap();
    let rst_request = format!(
        "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n",
        tree_url(Some(&fx.gen_a), Some("src"), None, Some(2), None, "")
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
    let after_rst_cancel = service.admission_stats();
    assert_eq!(
        after_rst_cancel.executions_started_total, stats_holder_rst.executions_started_total,
        "queued RST must never execute blocking tree work"
    );
    release_holder.send(()).unwrap();
    holder.await.unwrap();
    wait_admission_idle(&service).await;
    let (status, _, after_rst_b, _) = http_json(
        port,
        "GET",
        &tree_url(Some(&fx.gen_b), Some("src"), None, Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{after_rst_b}");
    assert_eq!(after_rst_b["snapshot_id"], fx.gen_b);

    // Short queue timeout: typed 503 busy Retry-After 1, zero extra execution.
    let timeout_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_millis(150)),
    )
    .unwrap();
    drop(timeout_service.initialize_default(&fx.gen_a).unwrap());
    drop(timeout_service.pin_generation(&fx.gen_b).unwrap());
    let (timeout_port, timeout_server) = start_router(
        retained_file_xref_history_refs_blame_search_symbols_files_tree_router(Arc::clone(
            &timeout_service,
        )),
    )
    .await;
    let (timeout_holder, release_timeout_holder) =
        start_blocking_holder(Arc::clone(&timeout_service)).await;
    let timeout_started = timeout_service.admission_stats().executions_started_total;
    let timeout_result = tokio::time::timeout(
        Duration::from_secs(5),
        http_json(
            timeout_port,
            "GET",
            &tree_url(Some(&fx.gen_a), Some("src"), None, Some(2), None, ""),
        ),
    )
    .await
    .expect("queue timeout response must arrive");
    assert_error_envelope(timeout_result.0, &timeout_result.2, 503, "busy");
    assert_eq!(header_value(&timeout_result.1, "retry-after"), Some("1"));
    assert!(
        timeout_result.2["error"]
            .as_str()
            .unwrap()
            .contains("queue exceeded"),
        "{}",
        timeout_result.2
    );
    let timeout_stats = timeout_service.admission_stats();
    assert_eq!(timeout_stats.executions_started_total, timeout_started);
    assert_eq!(timeout_stats.queue_timeouts_total, 1);
    assert_eq!(timeout_stats.waiting_now, 0);
    release_timeout_holder.send(()).unwrap();
    timeout_holder.await.unwrap();
    wait_admission_idle(&timeout_service).await;
    let (status, _, timeout_b, _) = http_json(
        timeout_port,
        "GET",
        &tree_url(Some(&fx.gen_b), Some("src"), None, Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{timeout_b}");
    assert_eq!(timeout_b["snapshot_id"], fx.gen_b);

    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    assert_eq!(timeout_service.history_stats().active_sessions, 0);
    assert_eq!(timeout_service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;
    stop_router(timeout_server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_http_tree_body_gate_head_direct_drop_and_rst_ownership_release() {
    let fx = TreeFixture::new();
    let held_url = tree_url(Some(&fx.gen_a), Some("src"), None, Some(2), None, "");

    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_a).unwrap());
    drop(service.pin_generation(&fx.gen_b).unwrap());
    let gate = BodyGate::new();
    let app = retained_file_xref_history_refs_blame_search_symbols_files_tree_router(Arc::clone(
        &service,
    ))
    .layer(axum::middleware::from_fn_with_state(
        gate.clone(),
        gate_tree_body_first_frame,
    ));
    let (port, server) = start_router(app).await;

    let (normal_status, normal_headers, normal_payload, normal_body) =
        http_json(port, "GET", &held_url).await;
    assert_eq!(normal_status, 200, "{normal_payload}");
    assert_eq!(
        header_value(&normal_headers, "content-type"),
        Some("application/json")
    );
    assert_eq!(
        normal_payload,
        fx.oracle_tree(&fx.gen_a, Some("src"), None, Some(2), None)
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
        .expect("gated tree response must produce its first real body frame");
    let stats = service.admission_stats();
    assert_eq!(stats.in_flight_now, 0);
    assert_eq!(stats.executing_now, 0);
    assert_eq!(stats.available_permits, 1);
    service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();

    let (status, _, b_payload, _) = http_json(
        port,
        "GET",
        &tree_url(None, Some("src"), None, Some(2), None, ""),
    )
    .await;
    assert_eq!(status, 200, "{b_payload}");
    assert_eq!(b_payload["snapshot_id"], fx.gen_b);
    assert_eq!(
        b_payload,
        fx.oracle_tree(&fx.gen_b, Some("src"), None, Some(2), None)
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
    .expect("draining gated tree response must complete")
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
        "A release after gated tree body drain",
    )
    .await;
    drop(service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, c_payload, _) = http_json(
        port,
        "GET",
        &tree_url(Some(&fx.gen_c), Some("src"), Some(1), None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{c_payload}");
    assert_eq!(c_payload["snapshot_id"], fx.gen_c);
    assert_eq!(
        c_payload,
        fx.oracle_tree(&fx.gen_c, Some("src"), Some(1), None, None)
    );
    assert_eq!(service.history_stats().active_sessions, 0);
    fx.assert_readonly_unchanged();
    stop_router(server).await;

    // Direct Router unpolled Response holds A until dropped.
    let direct_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(direct_service.initialize_default(&fx.gen_a).unwrap());
    drop(direct_service.pin_generation(&fx.gen_b).unwrap());
    direct_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    let direct_app = retained_file_xref_history_refs_blame_search_symbols_files_tree_router(
        Arc::clone(&direct_service),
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
    let (status, _, direct_c, _) = http_json(
        direct_port,
        "GET",
        &tree_url(Some(&fx.gen_c), Some("src"), Some(1), None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{direct_c}");
    assert_eq!(direct_c["snapshot_id"], fx.gen_c);
    assert_eq!(
        direct_c,
        fx.oracle_tree(&fx.gen_c, Some("src"), Some(1), None, None)
    );
    assert_eq!(direct_service.history_stats().active_sessions, 0);
    stop_router(direct_server).await;

    // Zero-linger RST at body gate releases A and allows C load/read.
    let rst_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 2, Duration::from_secs(2)),
    )
    .unwrap();
    drop(rst_service.initialize_default(&fx.gen_a).unwrap());
    drop(rst_service.pin_generation(&fx.gen_b).unwrap());
    let rst_gate = BodyGate::new();
    let rst_app = retained_file_xref_history_refs_blame_search_symbols_files_tree_router(
        Arc::clone(&rst_service),
    )
    .layer(axum::middleware::from_fn_with_state(
        rst_gate.clone(),
        gate_tree_body_first_frame,
    ));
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
        .expect("round2 gated tree response must produce first body frame");
    rst_service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(matches!(
        rst_service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(rst_client);
    wait_until(
        Duration::from_secs(10),
        || matches!(rst_service.release_resident(&fx.gen_a), Ok(true)),
        "A release after zero-linger client RST at tree body gate",
    )
    .await;
    drop(rst_service.pin_generation(&fx.gen_c).unwrap());
    let (status, _, rst_c, _) = http_json(
        rst_port,
        "GET",
        &tree_url(Some(&fx.gen_c), Some("src"), Some(1), None, None, ""),
    )
    .await;
    assert_eq!(status, 200, "{rst_c}");
    assert_eq!(rst_c["snapshot_id"], fx.gen_c);
    assert_eq!(rst_service.history_stats().active_sessions, 0);
    assert_eq!(rst_service.history_stats().pending_initial, 0);
    fx.assert_readonly_unchanged();
    stop_router(rst_server).await;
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

async fn gate_tree_body_first_frame(
    AxumState(gate): AxumState<BodyGate>,
    request: AxumRequest,
    next: Next,
) -> Response {
    let gate_this = request.method() == axum::http::Method::GET
        && request.uri().path() == TREE_ROUTE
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
