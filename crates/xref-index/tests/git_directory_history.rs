//! Real temporary Git fixture tests for fixed-snapshot first-parent
//! directory history (#92).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use xref_index::history::{
    directory_first_parent_history, directory_first_parent_history_for_snapshot,
    DirectoryHistoryError, DirectoryHistoryOptions, FileHistoryEntry, HistoryError,
    HistoryIncompleteReason, DIRECTORY_RENAME_BOUNDARY_NOTE, MAX_COMMITS_SCANNED, MAX_OUTPUT_BYTES,
};
use xref_index::pipeline::{build_index, IndexOptions};

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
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

fn git_optional(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(
        root,
        &["config", "user.email", "directory-history@example.com"],
    );
    git(root, &["config", "user.name", "Directory History Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn build_manifest(root: &Path, index: &Path) -> Value {
    build_index(&IndexOptions::new(root, index)).unwrap();
    let generation = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    serde_json::from_slice(
        &fs::read(
            index
                .join("generations")
                .join(generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap()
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

/// Independent oracle: tree OID at the literal path when it exists as a tree
/// at that commit, otherwise None (missing or non-tree). Uses plain git
/// commands, never the library's ls-tree parser.
fn oracle_tree_oid(repo: &Path, commit: &str, path: &str) -> Option<String> {
    let spec = format!("{commit}:{path}");
    let oid = git_optional(repo, &["rev-parse", "--verify", &spec])?;
    let kind = git_optional(repo, &["cat-file", "-t", &oid])?;
    (kind == "tree").then_some(oid)
}

/// Independent oracle using `git rev-list --first-parent` plus each commit's
/// target tree OID compared with its first parent (or absence at the real
/// root). No shallow fixtures call this because the boundary is intentionally
/// partial.
fn oracle_first_parent_hits(repo: &Path, anchor: &str, path: &str) -> Vec<String> {
    let sequence = git(repo, &["rev-list", "--first-parent", anchor]);
    let commits: Vec<&str> = sequence
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let mut hits = Vec::new();
    for (index, commit) in commits.iter().enumerate() {
        let current = oracle_tree_oid(repo, commit, path);
        let first_parent = if index + 1 < commits.len() {
            oracle_tree_oid(repo, commits[index + 1], path)
        } else {
            None
        };
        if current != first_parent {
            hits.push((*commit).to_string());
        }
    }
    hits
}

fn oracle_entry(repo: &Path, commit: &str) -> FileHistoryEntry {
    let parents_line = git(repo, &["rev-list", "--parents", "-n", "1", commit]);
    let mut parent_parts = parents_line.split_whitespace();
    assert_eq!(parent_parts.next(), Some(commit));
    let parents = parent_parts.map(str::to_string).collect();
    let output = Command::new("git")
        .current_dir(repo)
        .args([
            "show",
            "-s",
            "--format=%an%x00%ae%x00%at%x00%ct%x00%s",
            commit,
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git show metadata failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    let text = text.trim_end_matches(['\r', '\n']);
    let fields: Vec<&str> = text.split('\0').collect();
    assert_eq!(fields.len(), 5, "unexpected metadata format: {fields:?}");
    FileHistoryEntry {
        commit: commit.to_string(),
        parents,
        author_name: fields[0].to_string(),
        author_email: fields[1].to_string(),
        author_time: fields[2].parse().unwrap(),
        committer_time: fields[3].parse().unwrap(),
        subject: fields[4].to_string(),
    }
}

const TARGET: &str = "src/中文 空格%_[1]";
const TARGET_PREFIX_SIBLING: &str = "src/中文 空格%_[1]_extra";

#[test]
fn first_parent_directory_history_matches_git_tree_oid_oracle_including_merges() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);

    // Linear first-parent history with recursive subdir, same-name prefix
    // interference, deletion and re-creation.
    write(&repo, &format!("{TARGET}/deep/alpha.txt"), "a1\n");
    write(&repo, &format!("{TARGET}/beta.txt"), "b1\n");
    write(&repo, &format!("{TARGET_PREFIX_SIBLING}/noise.txt"), "n1\n");
    write(&repo, "other.txt", "0\n");
    let c1 = commit_all(&repo, "root add target directory");

    write(&repo, &format!("{TARGET}/deep/alpha.txt"), "a2\n");
    let c2 = commit_all(&repo, "modify nested target file");

    write(&repo, &format!("{TARGET_PREFIX_SIBLING}/noise.txt"), "n2\n");
    let c3 = commit_all(&repo, "edit same-prefix sibling only");

    git(&repo, &["rm", "-r", "-q", "--", TARGET]);
    let c4 = commit_all(&repo, "delete target directory");

    write(&repo, &format!("{TARGET}/new.txt"), "new\n");
    let c5 = commit_all(&repo, "recreate target directory");

    write(&repo, "other.txt", "1\n");
    let c6 = commit_all(&repo, "edit outside target");

    // Merge that changes the target relative to its first parent.
    let main_branch = git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    git(&repo, &["checkout", "-q", "-b", "feature_target"]);
    write(&repo, &format!("{TARGET}/feature.txt"), "feature\n");
    let feature_change = commit_all(&repo, "side branch adds target file");
    git(&repo, &["checkout", "-q", &main_branch]);
    write(&repo, "other.txt", "2\n");
    let main_before_merge = commit_all(&repo, "main edits other before target merge");
    git(
        &repo,
        &[
            "merge",
            "--no-ff",
            "-q",
            "feature_target",
            "-m",
            "merge target change",
        ],
    );
    let merge_target_change = git(&repo, &["rev-parse", "HEAD"]);

    // Merge whose result tree at the target equals its first parent's tree.
    git(&repo, &["checkout", "-q", "-b", "feature_noop"]);
    write(&repo, "feature_only.txt", "feature other\n");
    let feature_other = commit_all(&repo, "side branch edits unrelated file");
    git(&repo, &["checkout", "-q", &main_branch]);
    write(&repo, "other.txt", "3\n");
    let main_before_noop_merge = commit_all(&repo, "main edits other before noop merge");
    git(
        &repo,
        &[
            "merge",
            "--no-ff",
            "-q",
            "feature_noop",
            "-m",
            "merge without target change",
        ],
    );
    let head = git(&repo, &["rev-parse", "HEAD"]);

    let oracle_hits = oracle_first_parent_hits(&repo, &head, TARGET);
    assert_eq!(
        oracle_hits,
        vec![
            merge_target_change.clone(),
            c5.clone(),
            c4.clone(),
            c2.clone(),
            c1.clone()
        ],
        "sanity check independent oracle fixture"
    );
    let expected_entries: Vec<FileHistoryEntry> = oracle_hits
        .iter()
        .map(|commit| oracle_entry(&repo, commit))
        .collect();
    let expected_output_bytes: usize = expected_entries
        .iter()
        .map(|entry| serde_json::to_vec(entry).unwrap().len())
        .sum();

    let index = tmp.path().join("index");
    let manifest = build_manifest(&repo, &index);
    let before_git = tree_snapshot(&repo.join(".git"));
    let before_repo = tree_snapshot(&repo);

    let via_low_level =
        directory_first_parent_history(&repo, &head, TARGET, DirectoryHistoryOptions::default())
            .unwrap();
    let via_snapshot = directory_first_parent_history_for_snapshot(
        &repo,
        &manifest,
        TARGET,
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    assert_eq!(via_low_level, via_snapshot);
    let history = via_snapshot;
    assert_eq!(history.recorded_commit, head);
    assert_eq!(history.path, TARGET);
    assert_eq!(history.max_commits_scanned, 256);
    assert_eq!(history.max_output_bytes, 256 * 1024);
    assert_eq!(history.entries, expected_entries);
    assert_eq!(
        history
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        oracle_hits.iter().map(String::as_str).collect::<Vec<_>>()
    );
    let merge_entry = history
        .entries
        .iter()
        .find(|entry| entry.commit == merge_target_change)
        .unwrap();
    assert_eq!(merge_entry.parents.len(), 2);
    assert!(merge_entry.parents.contains(&feature_change));
    assert!(merge_entry.parents.contains(&main_before_merge));
    assert!(!history
        .entries
        .iter()
        .any(|entry| entry.commit == feature_other || entry.commit == main_before_noop_merge));
    // 10 first-parent commits inspected: merge_noop, main_before_noop_merge,
    // merge_target_change, main_before_merge, c6, c5, c4, c3, c2, c1.
    assert_eq!(history.commits_scanned, 10);
    assert_eq!(history.output_bytes, expected_output_bytes);
    assert!(!history.has_next);
    assert!(history.range_exhausted);
    assert!(history.complete);
    assert!(!history.truncated);
    assert!(!history.shallow);
    assert!(!history.renames_followed);
    assert_eq!(history.rename_boundary_note, DIRECTORY_RENAME_BOUNDARY_NOTE);
    assert!(history
        .rename_boundary_note
        .contains("directory renames are not followed"));
    assert!(history.incomplete_reasons.is_empty());
    // c3, main_before_merge, c6, main_before_noop_merge and merge_noop did
    // not change the target tree; feature commits are not first-parent
    // entries.
    for commit in [&c3, &c6, &feature_change, &feature_other] {
        assert!(!history.entries.iter().any(|entry| &entry.commit == commit));
    }
    assert_eq!(tree_snapshot(&repo.join(".git")), before_git);
    assert_eq!(tree_snapshot(&repo), before_repo);
    assert!(!repo.join(".git").join("index.lock").exists());
}

#[test]
fn directory_rename_is_not_followed_and_prefix_or_type_changes_are_literal() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    write(&repo, "old/sub/x.txt", "old v1\n");
    write(&repo, "old_extra/noise.txt", "noise v1\n");
    write(&repo, "other.txt", "other\n");
    let base = commit_all(&repo, "add old and old_extra");
    write(&repo, "old/sub/x.txt", "old v2\n");
    let old_edit = commit_all(&repo, "edit old dir");
    write(&repo, "old_extra/noise.txt", "noise v2\n");
    let extra_edit = commit_all(&repo, "edit old_extra dir");
    git(&repo, &["mv", "old", "new"]);
    let rename = commit_all(&repo, "rename old to new");
    write(&repo, "new/sub/x.txt", "new v3\n");
    let new_edit = commit_all(&repo, "edit renamed dir");
    write(&repo, "other.txt", "other 2\n");
    let head = commit_all(&repo, "edit unrelated file");

    // New path: rename is a tree addition at rename commit; earlier changes
    // under old/ are not followed and never appear.
    let renamed =
        directory_first_parent_history(&repo, &head, "new", DirectoryHistoryOptions::default())
            .unwrap();
    assert!(renamed.complete);
    assert_eq!(
        renamed
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![new_edit.as_str(), rename.as_str()]
    );
    assert_eq!(
        renamed
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        oracle_first_parent_hits(&repo, &head, "new")
    );
    assert!(!renamed
        .entries
        .iter()
        .any(|entry| entry.commit == old_edit || entry.commit == base));

    // Sibling prefix "old_extra" is not matched by "old", and its own
    // history is independent of old/new changes.
    let old_at_latest =
        directory_first_parent_history(&repo, &head, "old", DirectoryHistoryOptions::default());
    assert!(matches!(
        old_at_latest,
        Err(DirectoryHistoryError::DirectoryUnavailable { ref path, reason, .. })
            if path == "old" && reason.contains("does not exist")
    ));
    let extra = directory_first_parent_history(
        &repo,
        &head,
        "old_extra",
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    assert!(extra.complete);
    assert_eq!(
        extra
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![extra_edit.as_str(), base.as_str()]
    );
    assert_eq!(
        extra
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        oracle_first_parent_hits(&repo, &head, "old_extra")
    );
    // Querying old/ on the fixed older snapshot (before the rename) still
    // works and matches that snapshot's oracle.
    let old_before_rename = directory_first_parent_history(
        &repo,
        &extra_edit,
        "old",
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    assert!(old_before_rename.complete);
    assert_eq!(
        old_before_rename
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![old_edit.as_str(), base.as_str()]
    );
    assert_eq!(
        old_before_rename
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        oracle_first_parent_hits(&repo, &extra_edit, "old")
    );

    // Tree -> blob -> tree transitions compare tree OIDs: a file at the same
    // literal path is "no directory tree"; file edits while it remains a
    // blob do not record, and replacing it with a tree records once.
    let types_repo = tmp.path().join("types");
    init_repo(&types_repo);
    write(&types_repo, "docs/file.txt", "tree v1\n");
    let t1 = commit_all(&types_repo, "add docs tree");
    git(&types_repo, &["rm", "-r", "-q", "--", "docs"]);
    write(&types_repo, "docs", "file replacing directory\n");
    let t2 = commit_all(&types_repo, "replace docs tree with blob");
    write(&types_repo, "docs", "blob edit\n");
    let t3 = commit_all(&types_repo, "edit blob at docs");
    git(&types_repo, &["rm", "-q", "--", "docs"]);
    write(&types_repo, "docs/nested/new.txt", "tree v2\n");
    let t4 = commit_all(&types_repo, "replace blob with docs tree");
    write(&types_repo, "docs/nested/new.txt", "tree v3\n");
    let t5 = commit_all(&types_repo, "edit docs nested file");
    let types_head = git(&types_repo, &["rev-parse", "HEAD"]);
    let types =
        directory_first_parent_history(&types_repo, &types_head, "docs", Default::default())
            .unwrap();
    assert!(types.complete);
    assert_eq!(
        types
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![t5.as_str(), t4.as_str(), t2.as_str(), t1.as_str()]
    );
    assert!(!types.entries.iter().any(|entry| entry.commit == t3));
    assert_eq!(
        types
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        oracle_first_parent_hits(&types_repo, &types_head, "docs")
    );

    // A file at the anchored path is a typed directory error, not empty.
    let at_blob = directory_first_parent_history(&types_repo, &t3, "docs", Default::default());
    assert!(matches!(
        at_blob,
        Err(DirectoryHistoryError::DirectoryUnavailable { ref path, reason, .. })
            if path == "docs" && reason.contains("not a tree")
    ));
}

#[test]
fn fixed_snapshots_a_and_b_and_later_c_dirty_worktree_do_not_leak() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, "src/area/a.txt", "a0\n");
    let a0 = commit_all(&repo, "A0 root");
    write(&repo, "src/area/b.txt", "b1\n");
    let a1 = commit_all(&repo, "A1 edit target");
    let manifest_a = build_manifest(&repo, &index);
    let generation_a = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let oracle_a_commits = oracle_first_parent_hits(&repo, &a1, "src/area");
    assert_eq!(oracle_a_commits, vec![a1.clone(), a0.clone()]);
    let oracle_a: Vec<FileHistoryEntry> = oracle_a_commits
        .iter()
        .map(|commit| oracle_entry(&repo, commit))
        .collect();

    write(&repo, "src/area/c.txt", "c2\n");
    let b1 = commit_all(&repo, "B1 edit target");
    write(&repo, "other.txt", "other\n");
    let _b2 = commit_all(&repo, "B2 unrelated");
    let manifest_b = build_manifest(&repo, &index);
    let generation_b = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(generation_a, generation_b);
    let oracle_b_commits = oracle_first_parent_hits(&repo, &_b2, "src/area");
    assert_eq!(oracle_b_commits, vec![b1.clone(), a1.clone(), a0.clone()]);
    let oracle_b: Vec<FileHistoryEntry> = oracle_b_commits
        .iter()
        .map(|commit| oracle_entry(&repo, commit))
        .collect();

    // Advance live HEAD to C, dirty the worktree, add untracked files, and
    // publish a newer generation/CURRENT. Fixed A/B queries must ignore all
    // of it.
    write(&repo, "src/area/d.txt", "c3 after pins\n");
    let c = commit_all(&repo, "C after pinned snapshots");
    write(&repo, "src/area/a.txt", "dirty live bytes\n");
    write(&repo, "src/area/untracked.txt", "untracked\n");
    build_manifest(&repo, &index);
    assert_ne!(
        fs::read_to_string(index.join("CURRENT"))
            .unwrap()
            .trim()
            .to_string(),
        generation_b
    );
    let before_git = tree_snapshot(&repo.join(".git"));
    let before_repo = tree_snapshot(&repo);

    let history_a = directory_first_parent_history_for_snapshot(
        &repo,
        &manifest_a,
        "src/area",
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    assert_eq!(history_a.recorded_commit, a1);
    assert_eq!(history_a.entries, oracle_a);
    assert!(history_a.complete);
    assert!(!history_a
        .entries
        .iter()
        .any(|entry| entry.commit == c || entry.commit == b1));
    assert_eq!(history_a.commits_scanned, 2);

    let history_b = directory_first_parent_history_for_snapshot(
        &repo,
        &manifest_b,
        "src/area",
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    assert_eq!(history_b.recorded_commit, _b2);
    assert_eq!(history_b.entries, oracle_b);
    assert!(history_b.complete);
    assert!(!history_b.entries.iter().any(|entry| entry.commit == c));
    assert_eq!(history_b.commits_scanned, 4);

    assert_eq!(tree_snapshot(&repo.join(".git")), before_git);
    assert_eq!(tree_snapshot(&repo), before_repo);
    assert_eq!(
        fs::read_to_string(repo.join("src/area/a.txt")).unwrap(),
        "dirty live bytes\n"
    );
    assert!(repo.join("src/area/untracked.txt").is_file());
    assert!(!repo.join(".git").join("index.lock").exists());
}

#[test]
fn shallow_boundary_is_explicit_partial_and_never_a_root_creation() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    write(&repo, "src/area/file.txt", "v0\n");
    let _s1 = commit_all(&repo, "s1 real root");
    write(&repo, "src/area/file.txt", "v1\n");
    let boundary = commit_all(&repo, "s2 boundary modifies area");
    write(&repo, "other.txt", "other\n");
    let _s3 = commit_all(&repo, "s3 unrelated");
    write(&repo, "src/area/file.txt", "v2\n");
    let s4 = commit_all(&repo, "s4 modifies area");
    write(&repo, "src/area/file.txt", "v3\n");
    let head = commit_all(&repo, "s5 modifies area");
    fs::write(repo.join(".git").join("shallow"), format!("{boundary}\n")).unwrap();
    assert_eq!(
        git(&repo, &["rev-parse", "--is-shallow-repository"]),
        "true"
    );

    let history = directory_first_parent_history(
        &repo,
        &head,
        "src/area",
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    // Local first-parent sequence is s5, s4, s3, s2(boundary). The boundary
    // must NOT be recorded as creation by comparing against "no directory".
    assert_eq!(
        history
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![head.as_str(), s4.as_str()]
    );
    assert!(history.shallow);
    assert!(!history.complete);
    assert!(!history.truncated);
    assert!(history.range_exhausted);
    assert!(!history.has_next);
    assert_eq!(history.commits_scanned, 4);
    assert_eq!(
        history.incomplete_reasons,
        vec![HistoryIncompleteReason::ShallowRepository]
    );

    // Anchor exactly at the shallow boundary with an existing tree: still no
    // fabricated root entry and still partial.
    let at_boundary = directory_first_parent_history(
        &repo,
        &boundary,
        "src/area",
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    assert!(at_boundary.entries.is_empty());
    assert!(at_boundary.shallow);
    assert!(!at_boundary.complete);
    assert!(!at_boundary.truncated);
    assert!(at_boundary.range_exhausted);
    assert!(!at_boundary.has_next);
    assert_eq!(at_boundary.commits_scanned, 1);
    assert_eq!(
        at_boundary.incomplete_reasons,
        vec![HistoryIncompleteReason::ShallowRepository]
    );

    // Scan and output caps coexist with shallow_repository in stable order,
    // and neither can ever become complete.
    let scan_capped = directory_first_parent_history(
        &repo,
        &head,
        "src/area",
        DirectoryHistoryOptions {
            max_commits_scanned: 2,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(scan_capped.commits_scanned, 2);
    assert!(!scan_capped.entries.is_empty());
    assert!(scan_capped.shallow);
    assert!(!scan_capped.complete);
    assert!(scan_capped.truncated);
    assert!(!scan_capped.range_exhausted);
    assert!(!scan_capped.has_next);
    assert_eq!(
        scan_capped.incomplete_reasons,
        vec![
            HistoryIncompleteReason::CommitScanLimitReached,
            HistoryIncompleteReason::ShallowRepository
        ]
    );

    let output_capped = directory_first_parent_history(
        &repo,
        &head,
        "src/area",
        DirectoryHistoryOptions {
            max_output_bytes: 1,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(output_capped.entries.is_empty());
    assert_eq!(output_capped.output_bytes, 0);
    assert_eq!(output_capped.commits_scanned, 1);
    assert!(output_capped.shallow);
    assert!(!output_capped.complete);
    assert!(output_capped.truncated);
    assert!(output_capped.has_next);
    assert!(!output_capped.range_exhausted);
    assert_eq!(
        output_capped.incomplete_reasons,
        vec![
            HistoryIncompleteReason::OutputByteLimitReached,
            HistoryIncompleteReason::ShallowRepository
        ]
    );
}

#[test]
fn commit_and_output_budgets_are_bounded_partial_and_missing_objects_are_typed() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    write(&repo, "area/a.txt", "v0\n");
    write(&repo, "other.txt", "o0\n");
    let c1 = commit_all(&repo, "c1 root add area");
    write(&repo, "other.txt", "o1\n");
    let _c2 = commit_all(&repo, "c2 unrelated non-hit");
    write(&repo, "area/b.txt", "v1\n");
    let c3 = commit_all(&repo, "c3 hit");
    write(&repo, "area/c.txt", "v2\n");
    let c4 = commit_all(&repo, "c4 hit");
    write(&repo, "area/d.txt", "v3\n");
    let c5 = commit_all(&repo, "c5 hit head");

    let full =
        directory_first_parent_history(&repo, &c5, "area", DirectoryHistoryOptions::default())
            .unwrap();
    assert!(full.complete);
    assert!(!full.truncated);
    assert!(full.range_exhausted);
    assert!(!full.has_next);
    assert_eq!(full.commits_scanned, 5);
    assert_eq!(
        full.entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![c5.as_str(), c4.as_str(), c3.as_str(), c1.as_str()]
    );
    let sizes: Vec<usize> = full
        .entries
        .iter()
        .map(|entry| serde_json::to_vec(entry).unwrap().len())
        .collect();
    assert_eq!(full.output_bytes, sizes.iter().sum::<usize>());
    assert!(full.incomplete_reasons.is_empty());

    // Scan cap below the number of first-parent commits: non-hits consume
    // budget and the lookahead makes the result explicitly partial.
    for (cap, expected_entries, expected_scanned) in [
        (1usize, vec![c5.clone()], 1usize),
        (2, vec![c5.clone(), c4.clone()], 2),
        (4, vec![c5.clone(), c4.clone(), c3.clone()], 4),
    ] {
        let capped = directory_first_parent_history(
            &repo,
            &c5,
            "area",
            DirectoryHistoryOptions {
                max_commits_scanned: cap,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            capped
                .entries
                .iter()
                .map(|entry| entry.commit.clone())
                .collect::<Vec<_>>(),
            expected_entries,
            "max_commits_scanned={cap}"
        );
        assert_eq!(capped.commits_scanned, expected_scanned);
        assert!(capped.truncated);
        assert!(!capped.complete);
        assert!(!capped.range_exhausted);
        assert!(!capped.has_next);
        assert_eq!(
            capped.incomplete_reasons,
            vec![HistoryIncompleteReason::CommitScanLimitReached]
        );
    }
    let exact_scan = directory_first_parent_history(
        &repo,
        &c5,
        "area",
        DirectoryHistoryOptions {
            max_commits_scanned: 5,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(exact_scan.complete);
    assert!(!exact_scan.truncated);
    assert!(exact_scan.range_exhausted);
    assert!(!exact_scan.has_next);
    assert_eq!(exact_scan.entries, full.entries);
    assert_eq!(exact_scan.commits_scanned, 5);

    // Output cap allows exactly two entries; the third hit is excluded and
    // counted as scanned, leaving later bounded commits uninspected.
    let two_entry_cap = sizes[0] + sizes[1];
    let output_capped = directory_first_parent_history(
        &repo,
        &c5,
        "area",
        DirectoryHistoryOptions {
            max_output_bytes: two_entry_cap,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(output_capped.entries.len(), 2);
    assert_eq!(output_capped.output_bytes, two_entry_cap);
    assert_eq!(output_capped.commits_scanned, 3);
    assert!(output_capped.truncated);
    assert!(!output_capped.complete);
    assert!(!output_capped.range_exhausted);
    assert!(output_capped.has_next);
    assert_eq!(
        output_capped.incomplete_reasons,
        vec![HistoryIncompleteReason::OutputByteLimitReached]
    );

    // A 1-byte output cap returns an empty partial, never empty complete.
    let tiny = directory_first_parent_history(
        &repo,
        &c5,
        "area",
        DirectoryHistoryOptions {
            max_output_bytes: 1,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(tiny.entries.is_empty());
    assert_eq!(tiny.output_bytes, 0);
    assert_eq!(tiny.commits_scanned, 1);
    assert!(tiny.truncated);
    assert!(!tiny.complete);
    assert!(tiny.has_next);
    assert!(!tiny.range_exhausted);
    assert_eq!(
        tiny.incomplete_reasons,
        vec![HistoryIncompleteReason::OutputByteLimitReached]
    );

    // Output cap firing on the last commit of the bounded window can
    // coincide with the scan cap; both reasons appear in stable order and
    // neither complete nor range_exhausted is claimed.
    let both_caps = directory_first_parent_history(
        &repo,
        &c5,
        "area",
        DirectoryHistoryOptions {
            max_commits_scanned: 1,
            max_output_bytes: 1,
        },
    )
    .unwrap();
    assert!(both_caps.entries.is_empty());
    assert_eq!(both_caps.commits_scanned, 1);
    assert!(both_caps.truncated);
    assert!(!both_caps.complete);
    assert!(!both_caps.range_exhausted);
    assert!(!both_caps.has_next);
    assert_eq!(
        both_caps.incomplete_reasons,
        vec![
            HistoryIncompleteReason::CommitScanLimitReached,
            HistoryIncompleteReason::OutputByteLimitReached
        ]
    );

    // Output cap on a single-root-commit repository: no older commit remains,
    // fixed range is exhausted, but the dropped hit still makes it partial.
    let single_repo = tmp.path().join("single");
    init_repo(&single_repo);
    write(&single_repo, "area/a.txt", "single\n");
    let only = commit_all(&single_repo, "single root");
    let single_capped = directory_first_parent_history(
        &single_repo,
        &only,
        "area",
        DirectoryHistoryOptions {
            max_output_bytes: 1,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(single_capped.entries.is_empty());
    assert_eq!(single_capped.commits_scanned, 1);
    assert!(single_capped.truncated);
    assert!(!single_capped.complete);
    assert!(single_capped.range_exhausted);
    assert!(!single_capped.has_next);
    assert_eq!(
        single_capped.incomplete_reasons,
        vec![HistoryIncompleteReason::OutputByteLimitReached]
    );

    // Missing parent commit object fails typed during bounded rev-list.
    let missing_commit_repo = tmp.path().join("missing-commit");
    init_repo(&missing_commit_repo);
    write(&missing_commit_repo, "area/a.txt", "v1\n");
    let missing_parent = commit_all(&missing_commit_repo, "parent");
    write(&missing_commit_repo, "area/a.txt", "v2\n");
    let missing_child = commit_all(&missing_commit_repo, "child");
    let parent_object = missing_commit_repo
        .join(".git")
        .join("objects")
        .join(&missing_parent[..2])
        .join(&missing_parent[2..]);
    assert!(parent_object.is_file());
    fs::remove_file(&parent_object).unwrap();
    let missing = directory_first_parent_history(
        &missing_commit_repo,
        &missing_child,
        "area",
        Default::default(),
    );
    assert!(
        matches!(
            missing,
            Err(DirectoryHistoryError::History(
                HistoryError::MissingObject { .. }
            ))
        ),
        "missing ancestor must be typed MissingObject, got {missing:?}"
    );

    // Missing root tree object fails typed during ls-tree, not empty success.
    let missing_tree_repo = tmp.path().join("missing-tree");
    init_repo(&missing_tree_repo);
    write(&missing_tree_repo, "area/a.txt", "v1\n");
    let tree_commit = commit_all(&missing_tree_repo, "tree commit");
    let root_tree = git(
        &missing_tree_repo,
        &["rev-parse", &format!("{tree_commit}^{{tree}}")],
    );
    let tree_object = missing_tree_repo
        .join(".git")
        .join("objects")
        .join(&root_tree[..2])
        .join(&root_tree[2..]);
    assert!(tree_object.is_file());
    fs::remove_file(&tree_object).unwrap();
    let missing_tree = directory_first_parent_history(
        &missing_tree_repo,
        &tree_commit,
        "area",
        Default::default(),
    );
    assert!(
        matches!(
            missing_tree,
            Err(DirectoryHistoryError::History(
                HistoryError::MissingObject { .. }
            ))
        ),
        "missing tree must be typed MissingObject, got {missing_tree:?}"
    );
}

#[test]
fn mixed_shallow_repository_records_real_first_parent_root_but_not_true_boundary() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    write(&repo, "area/a.txt", "v0\n");
    write(&repo, "other.txt", "0\n");
    let root = commit_all(&repo, "root adds area");
    write(&repo, "area/b.txt", "v1\n");
    let second = commit_all(&repo, "second edits area");
    let main_branch = git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    git(&repo, &["checkout", "-q", "-b", "side"]);
    write(&repo, "area/side.txt", "side\n");
    let side = commit_all(&repo, "side branch edits area");
    git(&repo, &["checkout", "-q", &main_branch]);
    write(&repo, "area/c.txt", "v2\n");
    let head = commit_all(&repo, "head edits area");

    // Only the side branch has a depth-1 shallow boundary; the main
    // first-parent chain is complete through the real root commit.
    fs::write(repo.join(".git").join("shallow"), format!("{side}\n")).unwrap();
    assert_eq!(
        git(&repo, &["rev-parse", "--is-shallow-repository"]),
        "true"
    );
    let history =
        directory_first_parent_history(&repo, &head, "area", DirectoryHistoryOptions::default())
            .unwrap();
    assert_eq!(
        history
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![head.as_str(), second.as_str(), root.as_str()],
        "a globally shallow repo must still record a real root on a complete first-parent chain"
    );
    assert_eq!(
        history
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        oracle_first_parent_hits(&repo, &head, "area")
    );
    assert!(history.shallow);
    assert!(!history.complete);
    assert!(!history.truncated);
    assert!(history.range_exhausted);
    assert!(!history.has_next);
    assert_eq!(history.commits_scanned, 3);
    assert_eq!(
        history.incomplete_reasons,
        vec![HistoryIncompleteReason::ShallowRepository]
    );

    // A true shallow boundary on the main first-parent chain (second has a
    // parent header, but its parent is hidden by the shallow marker) is still
    // skipped and never reported as a root creation.
    fs::write(repo.join(".git").join("shallow"), format!("{second}\n")).unwrap();
    assert_eq!(
        git(&repo, &["rev-parse", "--is-shallow-repository"]),
        "true"
    );
    let true_boundary =
        directory_first_parent_history(&repo, &head, "area", DirectoryHistoryOptions::default())
            .unwrap();
    assert_eq!(
        true_boundary
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![head.as_str()]
    );
    assert!(true_boundary.shallow);
    assert!(!true_boundary.complete);
    assert!(!true_boundary.truncated);
    assert!(true_boundary.range_exhausted);
    assert!(!true_boundary.has_next);
    assert_eq!(true_boundary.commits_scanned, 2);
    assert_eq!(
        true_boundary.incomplete_reasons,
        vec![HistoryIncompleteReason::ShallowRepository]
    );
}

#[test]
fn missing_direct_target_tree_object_is_typed_but_absent_history_path_is_normal() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("missing-target-tree");
    init_repo(&repo);
    write(&repo, "area/a.txt", "v0\n");
    write(&repo, "other.txt", "0\n");
    let _first = commit_all(&repo, "root area");
    write(&repo, "area/b.txt", "v1\n");
    let head = commit_all(&repo, "second area");
    let target_tree = git(&repo, &["rev-parse", &format!("{head}:area")]);
    let target_tree_object = repo
        .join(".git")
        .join("objects")
        .join(&target_tree[..2])
        .join(&target_tree[2..]);
    assert!(
        target_tree_object.is_file(),
        "expected loose target tree object"
    );
    // Keep commit, root tree and upper-level tree objects; only the target
    // directory's own tree object listed by ls-tree is removed.
    fs::remove_file(&target_tree_object).unwrap();
    let missing =
        directory_first_parent_history(&repo, &head, "area", DirectoryHistoryOptions::default());
    assert!(
        matches!(
            missing,
            Err(DirectoryHistoryError::History(HistoryError::MissingObject { ref object, .. }))
                if object == &target_tree
        ),
        "missing directly compared target tree must be typed MissingObject, got {missing:?}"
    );

    // Control: the path legitimately having no directory at the real root is
    // normal and must not be misreported as a missing object.
    let control = tmp.path().join("absent-at-root");
    init_repo(&control);
    write(&control, "other.txt", "root without later dir\n");
    let older = commit_all(&control, "root without later");
    write(&control, "later/file.txt", "new\n");
    let newer = commit_all(&control, "add later directory");
    let history = directory_first_parent_history(
        &control,
        &newer,
        "later",
        DirectoryHistoryOptions::default(),
    )
    .unwrap();
    assert!(history.complete);
    assert!(!history.truncated);
    assert!(history.range_exhausted);
    assert!(!history.has_next);
    assert_eq!(history.commits_scanned, 2);
    assert_eq!(
        history
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        vec![newer.as_str()]
    );
    assert!(!history.entries.iter().any(|entry| entry.commit == older));
    assert_eq!(
        history
            .entries
            .iter()
            .map(|entry| entry.commit.as_str())
            .collect::<Vec<_>>(),
        oracle_first_parent_hits(&control, &newer, "later")
    );
    assert!(history.incomplete_reasons.is_empty());
}

#[test]
fn invalid_inputs_wrong_pin_types_and_partial_markers_are_typed() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, "src/ok/a.txt", "ok\n");
    write(&repo, "src/file.c", "int file;\n");
    let valid = commit_all(&repo, "add directory and file");
    let clean_manifest = build_manifest(&repo, &index);

    // Options are strictly validated before Git work.
    let invalid_options = [
        (
            DirectoryHistoryOptions {
                max_commits_scanned: 0,
                ..Default::default()
            },
            "scan zero",
        ),
        (
            DirectoryHistoryOptions {
                max_commits_scanned: MAX_COMMITS_SCANNED + 1,
                ..Default::default()
            },
            "scan over max",
        ),
        (
            DirectoryHistoryOptions {
                max_output_bytes: 0,
                ..Default::default()
            },
            "output zero",
        ),
        (
            DirectoryHistoryOptions {
                max_output_bytes: MAX_OUTPUT_BYTES + 1,
                ..Default::default()
            },
            "output over max",
        ),
    ];
    for (options, label) in invalid_options {
        let error = directory_first_parent_history(&repo, &valid, "src/ok", options).unwrap_err();
        match label {
            "scan zero" | "scan over max" => {
                assert!(matches!(
                    error,
                    DirectoryHistoryError::History(HistoryError::InvalidCommitScanCap { .. })
                ));
            }
            _ => assert!(matches!(
                error,
                DirectoryHistoryError::History(HistoryError::InvalidOutputByteCap { .. })
            )),
        }
    }

    // Invalid/short/non-existent commits.
    for bad_commit in ["", "not-a-commit", "abc123"] {
        assert!(matches!(
            directory_first_parent_history(&repo, bad_commit, "src/ok", Default::default()),
            Err(DirectoryHistoryError::History(
                HistoryError::InvalidCommitId { .. }
            ))
        ));
    }
    let fake_commit = "f".repeat(40);
    assert!(matches!(
        directory_first_parent_history(&repo, &fake_commit, "src/ok", Default::default()),
        Err(DirectoryHistoryError::History(
            HistoryError::CommitUnavailable { .. }
        ))
    ));

    // Invalid directory path syntax (including root-like forms).
    for bad_path in [
        "",
        "/",
        ".",
        "..",
        "../escape",
        "src/../ok",
        "src//ok",
        "src\\ok",
        "src/ok/",
        "src/\0ok",
        "src/\nok",
    ] {
        assert!(
            matches!(
                directory_first_parent_history(&repo, &valid, bad_path, Default::default()),
                Err(DirectoryHistoryError::History(
                    HistoryError::InvalidPath { .. }
                ))
            ),
            "path {bad_path:?} should be InvalidPath"
        );
    }

    // A blob at the anchored path and a missing directory are distinct typed
    // DirectoryUnavailable errors, never empty complete history.
    assert!(matches!(
        directory_first_parent_history(&repo, &valid, "src/file.c", Default::default()),
        Err(DirectoryHistoryError::DirectoryUnavailable { ref path, reason, .. })
            if path == "src/file.c" && reason.contains("not a tree")
    ));
    assert!(matches!(
        directory_first_parent_history(&repo, &valid, "src/missing", Default::default()),
        Err(DirectoryHistoryError::DirectoryUnavailable { ref path, reason, .. })
            if path == "src/missing" && reason.contains("does not exist")
    ));

    // Dirty, legacy and wrong-pin manifests are explicit typed errors.
    write(&repo, "src/ok/a.txt", "dirty\n");
    let dirty_manifest = build_manifest(&repo, &index);
    assert_eq!(dirty_manifest["source_revision"]["status"], "dirty");
    assert!(matches!(
        directory_first_parent_history_for_snapshot(
            &repo,
            &dirty_manifest,
            "src/ok",
            Default::default()
        ),
        Err(DirectoryHistoryError::History(
            HistoryError::SnapshotRevisionUnavailable { .. }
        ))
    ));
    let mut legacy = clean_manifest.clone();
    legacy.as_object_mut().unwrap().remove("source_revision");
    assert!(matches!(
        directory_first_parent_history_for_snapshot(&repo, &legacy, "src/ok", Default::default()),
        Err(DirectoryHistoryError::History(
            HistoryError::SnapshotRevisionUnavailable { .. }
        ))
    ));
    let mut wrong_pin = clean_manifest.clone();
    wrong_pin["source_revision"]["commit"] = Value::String(fake_commit.clone());
    assert!(matches!(
        directory_first_parent_history_for_snapshot(
            &repo,
            &wrong_pin,
            "src/ok",
            Default::default()
        ),
        Err(DirectoryHistoryError::History(
            HistoryError::CommitUnavailable { .. }
        ))
    ));

    // Non-Git directory and partial-clone marker reuse typed protections.
    let plain = tmp.path().join("plain");
    fs::create_dir_all(&plain).unwrap();
    assert!(matches!(
        directory_first_parent_history(&plain, &valid, "src/ok", Default::default()),
        Err(DirectoryHistoryError::History(
            HistoryError::NotGitRepository { .. }
        ))
    ));
    let partial_repo = tmp.path().join("partial");
    init_repo(&partial_repo);
    write(&partial_repo, "src/ok/a.txt", "partial\n");
    let partial_commit = commit_all(&partial_repo, "partial marker");
    git(
        &partial_repo,
        &["config", "extensions.partialClone", "origin"],
    );
    assert!(matches!(
        directory_first_parent_history(
            &partial_repo,
            &partial_commit,
            "src/ok",
            Default::default()
        ),
        Err(DirectoryHistoryError::History(
            HistoryError::UnsupportedRepository { .. }
        ))
    ));
}
