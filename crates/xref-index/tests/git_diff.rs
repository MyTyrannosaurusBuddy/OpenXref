//! Real temporary Git fixture tests for pinned read-only single-file diff (#80).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};
use xref_index::history::{
    pinned_file_diff, pinned_file_diff_for_snapshots, DiffError, DiffIncompleteReason, FileDiff,
    FileDiffHunk, FileDiffLine, FileDiffLineKind, FileDiffOptions, HistoryError,
    DIFF_CONTEXT_LINES, DIFF_SEMANTICS_NOTE, MAX_DIFF_MAX_LINES, MAX_DIFF_MAX_OUTPUT_BYTES,
    MAX_DIFF_TIMEOUT_MS,
};
use xref_index::pipeline::{build_index, IndexOptions};

const DIFF_PATH: &str = "src/中文 空格 file.c";
const MAX_DIFF_BLOB_INPUT_BYTES: usize = 4 * 1024 * 1024;

fn write(root: &Path, rel: &str, content: &str) {
    write_bytes(root, rel, content.as_bytes());
}

fn write_bytes(root: &Path, rel: &str, content: &[u8]) {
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

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "diff-test@example.com"]);
    git(root, &["config", "user.name", "Diff Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.safecrlf", "false"]);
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

fn minimal_manifest(repo: &Path, commit: &str) -> Value {
    json!({
        "root": repo.canonicalize().unwrap().to_string_lossy().to_string(),
        "source_revision": {
            "kind": "git",
            "status": "clean",
            "commit": commit,
            "reason": "clean fixture snapshot",
        }
    })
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct OracleDiff {
    hunks: Vec<FileDiffHunk>,
    raw: Vec<u8>,
    raw_bytes: usize,
    line_count: usize,
}

fn parse_range(text: &str) -> (usize, usize) {
    if let Some((start, count)) = text.split_once(',') {
        (start.parse().unwrap(), count.parse().unwrap())
    } else {
        (text.parse().unwrap(), 1)
    }
}

struct OracleHunkBuilder {
    old_start: usize,
    old_lines: usize,
    new_start: usize,
    new_lines: usize,
    old_cursor: usize,
    new_cursor: usize,
    old_seen: usize,
    new_seen: usize,
    header: String,
    lines: Vec<FileDiffLine>,
}

impl OracleHunkBuilder {
    fn finalize(self) -> FileDiffHunk {
        assert_eq!(
            self.old_seen, self.old_lines,
            "oracle old count mismatch for {}",
            self.header
        );
        assert_eq!(
            self.new_seen, self.new_lines,
            "oracle new count mismatch for {}",
            self.header
        );
        FileDiffHunk {
            old_start: self.old_start,
            old_lines: self.old_lines,
            new_start: self.new_start,
            new_lines: self.new_lines,
            header: self.header,
            lines: self.lines,
        }
    }
}

/// Independent oracle parser: only understands the fixed unified diff emitted
/// by the direct `git diff` invocation below; never calls the library parser.
fn parse_oracle_diff(stdout: &[u8]) -> Vec<FileDiffHunk> {
    let text = std::str::from_utf8(stdout).unwrap();
    assert!(
        text.is_empty() || text.ends_with('\n'),
        "oracle output must be LF terminated"
    );
    let mut hunks: Vec<FileDiffHunk> = Vec::new();
    let mut current: Option<OracleHunkBuilder> = None;
    let mut lines = text.split('\n').collect::<Vec<_>>();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    for line in lines {
        if line.starts_with("@@") {
            if let Some(builder) = current.take() {
                hunks.push(builder.finalize());
            }
            let tokens = line.split_whitespace().collect::<Vec<_>>();
            assert!(
                tokens.len() >= 3 && tokens[0] == "@@",
                "bad oracle header {line:?}"
            );
            let old_token = tokens[1].strip_prefix('-').unwrap();
            let new_token = tokens[2].strip_prefix('+').unwrap();
            let (old_start, old_lines) = parse_range(old_token);
            let (new_start, new_lines) = parse_range(new_token);
            current = Some(OracleHunkBuilder {
                old_start,
                old_lines,
                new_start,
                new_lines,
                old_cursor: if old_lines == 0 { 0 } else { old_start },
                new_cursor: if new_lines == 0 { 0 } else { new_start },
                old_seen: 0,
                new_seen: 0,
                header: line.to_string(),
                lines: Vec::new(),
            });
            continue;
        }
        let Some(builder) = current.as_mut() else {
            continue;
        };
        match line.as_bytes().first().copied() {
            Some(b' ') => {
                builder.lines.push(FileDiffLine {
                    kind: FileDiffLineKind::Context,
                    old_line: Some(builder.old_cursor),
                    new_line: Some(builder.new_cursor),
                    text: line[1..].to_string(),
                });
                builder.old_cursor += 1;
                builder.new_cursor += 1;
                builder.old_seen += 1;
                builder.new_seen += 1;
            }
            Some(b'-') => {
                builder.lines.push(FileDiffLine {
                    kind: FileDiffLineKind::Deletion,
                    old_line: Some(builder.old_cursor),
                    new_line: None,
                    text: line[1..].to_string(),
                });
                builder.old_cursor += 1;
                builder.old_seen += 1;
            }
            Some(b'+') => {
                builder.lines.push(FileDiffLine {
                    kind: FileDiffLineKind::Addition,
                    old_line: None,
                    new_line: Some(builder.new_cursor),
                    text: line[1..].to_string(),
                });
                builder.new_cursor += 1;
                builder.new_seen += 1;
            }
            Some(b'\\') => {
                assert_eq!(line, "\\ No newline at end of file");
                builder.lines.push(FileDiffLine {
                    kind: FileDiffLineKind::NoNewline,
                    old_line: None,
                    new_line: None,
                    text: "No newline at end of file".to_string(),
                });
            }
            other => panic!("unexpected oracle hunk line {other:?}: {line:?}"),
        }
    }
    if let Some(builder) = current.take() {
        hunks.push(builder.finalize());
    }
    hunks
}

/// Independent oracle: invoke git diff directly with only the fixed contract
/// flags, complete object ids and a literal path.
fn oracle_git_diff(repo: &Path, old_commit: &str, new_commit: &str, path: &str) -> OracleDiff {
    let output = Command::new("git")
        .current_dir(repo)
        .env("GIT_ATTR_SOURCE", new_commit)
        .env("GIT_ATTR_NOSYSTEM", "1")
        .args([
            "--no-optional-locks",
            "--literal-pathspecs",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-U3",
            "--diff-algorithm=myers",
            old_commit,
            new_commit,
            "--",
            path,
        ])
        .output()
        .unwrap_or_else(|error| panic!("oracle git diff failed to start: {error}"));
    assert!(
        output.status.success(),
        "oracle git diff {old_commit}..{new_commit} {path:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let hunks = parse_oracle_diff(&output.stdout);
    let line_count = hunks.iter().map(|hunk| hunk.lines.len()).sum();
    let raw_bytes = output.stdout.len();
    OracleDiff {
        hunks,
        raw: output.stdout,
        raw_bytes,
        line_count,
    }
}

fn total_lines(hunks: &[FileDiffHunk]) -> usize {
    hunks.iter().map(|hunk| hunk.lines.len()).sum()
}

fn verify_complete_diff(result: &FileDiff, oracle: &OracleDiff) {
    assert_eq!(result.hunks, oracle.hunks);
    assert_eq!(result.output_bytes, oracle.raw_bytes);
    assert_eq!(result.line_count, oracle.line_count);
    assert_eq!(result.context_lines, DIFF_CONTEXT_LINES);
    assert_eq!(result.context_lines, 3);
    assert!(result.complete);
    assert!(!result.truncated);
    assert!(!result.shallow);
    assert!(result.incomplete_reasons.is_empty());
    assert_eq!(result.diff_note, DIFF_SEMANTICS_NOTE);
    assert!(!result.same_blob);
    assert!(!result.hunks.is_empty());
}

fn fixture_content_a() -> String {
    (1..=40)
        .map(|line| format!("line{line:02} alpha\n"))
        .collect()
}

fn fixture_content_b() -> String {
    let mut lines = Vec::new();
    for line in 1..=40 {
        match line {
            4 => lines.push("line04 bravo B".to_string()),
            5 => lines.push("line05 bravo B".to_string()),
            14 => {}
            18 => lines.push("line18 bravo B".to_string()),
            33 => {
                lines.push("line33 bravo B".to_string());
                lines.push("inserted after 33 A".to_string());
                lines.push("inserted after 33 B".to_string());
            }
            _ => lines.push(format!("line{line:02} alpha")),
        }
    }
    format!("{}\n", lines.join("\n"))
}

fn fixture_content_c() -> String {
    (1..=45)
        .map(|line| format!("C DIRTY UNPINNED line{line:02}\n"))
        .collect()
}

struct DiffFixture {
    _tmp: tempfile::TempDir,
    repo: std::path::PathBuf,
    manifest_a: Value,
    manifest_b: Value,
    commit_a: String,
    commit_b: String,
}

fn build_fixture() -> DiffFixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, DIFF_PATH, &fixture_content_a());
    let commit_a = commit_all(&repo, "A: add unicode/space path");
    let manifest_a = build_manifest(&repo, &index);
    write(&repo, DIFF_PATH, &fixture_content_b());
    let commit_b = commit_all(&repo, "B: modify multiple separated hunks");
    let manifest_b = build_manifest(&repo, &index);
    DiffFixture {
        _tmp: tmp,
        repo,
        manifest_a,
        manifest_b,
        commit_a,
        commit_b,
    }
}

#[test]
fn pinned_diff_matches_independent_oracle_a_to_b_ignores_c_dirty_and_git_untouched() {
    let fixture = build_fixture();
    let repo = &fixture.repo;
    assert_ne!(fixture.commit_a, fixture.commit_b);
    let oracle = oracle_git_diff(repo, &fixture.commit_a, &fixture.commit_b, DIFF_PATH);
    assert!(
        oracle.hunks.len() >= 3,
        "fixture should produce at least three separated hunks, got {:?}",
        oracle.hunks
    );
    let old_blob = git(
        repo,
        &["rev-parse", &format!("{}:{DIFF_PATH}", fixture.commit_a)],
    );
    let new_blob = git(
        repo,
        &["rev-parse", &format!("{}:{DIFF_PATH}", fixture.commit_b)],
    );
    assert_ne!(old_blob, new_blob);

    let result = pinned_file_diff_for_snapshots(
        repo,
        &fixture.manifest_a,
        &fixture.manifest_b,
        DIFF_PATH,
        FileDiffOptions::default(),
    )
    .unwrap();
    assert_eq!(result.old_commit, fixture.commit_a);
    assert_eq!(result.new_commit, fixture.commit_b);
    assert_eq!(result.path, DIFF_PATH);
    assert_eq!(result.old_blob, old_blob);
    assert_eq!(result.new_blob, new_blob);
    assert_eq!(result.max_output_bytes, 256 * 1024);
    assert_eq!(result.max_lines, 2_000);
    assert_eq!(result.timeout_ms, 5_000);
    verify_complete_diff(&result, &oracle);

    // Low-level entry point agrees with the snapshot wrapper.
    let direct = pinned_file_diff(
        repo,
        &fixture.commit_a,
        &fixture.commit_b,
        DIFF_PATH,
        FileDiffOptions::default(),
    )
    .unwrap();
    assert_eq!(direct, result);

    // Same commit and same blob across different commits are explicit no-text-diff.
    let same_commit = pinned_file_diff_for_snapshots(
        repo,
        &fixture.manifest_b,
        &fixture.manifest_b,
        DIFF_PATH,
        FileDiffOptions::default(),
    )
    .unwrap();
    assert!(same_commit.same_blob);
    assert_eq!(same_commit.old_commit, fixture.commit_b);
    assert_eq!(same_commit.new_commit, fixture.commit_b);
    assert_eq!(same_commit.old_blob, same_commit.new_blob);
    assert!(same_commit.hunks.is_empty());
    assert_eq!(same_commit.output_bytes, 0);
    assert_eq!(same_commit.line_count, 0);
    assert!(same_commit.complete);
    assert!(!same_commit.truncated);
    assert!(!same_commit.shallow);
    assert!(same_commit.incomplete_reasons.is_empty());
    assert_eq!(same_commit.diff_note, DIFF_SEMANTICS_NOTE);

    write(repo, "other-file.txt", "other\n");
    let commit_same_blob = commit_all(
        repo,
        "same blob for pinned path; change unrelated file only",
    );
    let manifest_same_blob = minimal_manifest(repo, &commit_same_blob);
    let same_blob_across_commits = pinned_file_diff_for_snapshots(
        repo,
        &fixture.manifest_b,
        &manifest_same_blob,
        DIFF_PATH,
        FileDiffOptions::default(),
    )
    .unwrap();
    assert!(same_blob_across_commits.same_blob);
    assert_eq!(same_blob_across_commits.old_commit, fixture.commit_b);
    assert_eq!(same_blob_across_commits.new_commit, commit_same_blob);
    assert!(same_blob_across_commits.hunks.is_empty());
    assert!(same_blob_across_commits.complete);
    assert!(!same_blob_across_commits.truncated);
    assert!(same_blob_across_commits.incomplete_reasons.is_empty());

    // Advance live HEAD to unpinned C (which also adds a binary -diff attribute
    // for the pinned path) and dirty the worktree/untracked files, including a
    // dirty .gitattributes. None of this may change the pinned A/B diff.
    write(repo, ".gitattributes", "*.c -diff\n");
    write(repo, DIFF_PATH, &fixture_content_c());
    let commit_c = commit_all(repo, "C: unpinned newer commit with binary attribute");
    assert_eq!(git(repo, &["rev-parse", "HEAD"]), commit_c);
    assert_ne!(fixture.commit_b, commit_c);
    write(repo, DIFF_PATH, "DIRTY WORKTREE MUST NOT APPEAR\n");
    write(repo, ".gitattributes", "* -diff\n");
    write(repo, "untracked-dirty.txt", "untracked\n");
    assert_eq!(
        fs::read_to_string(repo.join(DIFF_PATH)).unwrap(),
        "DIRTY WORKTREE MUST NOT APPEAR\n"
    );
    let before_git = tree_snapshot(&repo.join(".git"));
    let before_repo = tree_snapshot(repo);

    // A/B result must be bit-for-bit unchanged by C/dirty and still match the
    // independent oracle at the pinned commits.
    let oracle_after = oracle_git_diff(repo, &fixture.commit_a, &fixture.commit_b, DIFF_PATH);
    let after = pinned_file_diff_for_snapshots(
        repo,
        &fixture.manifest_a,
        &fixture.manifest_b,
        DIFF_PATH,
        FileDiffOptions::default(),
    )
    .unwrap();
    verify_complete_diff(&after, &oracle_after);
    assert_eq!(after, result);
    assert_eq!(after.old_commit, fixture.commit_a);
    assert_eq!(after.new_commit, fixture.commit_b);
    assert!(after
        .hunks
        .iter()
        .all(|hunk| hunk.lines.iter().all(|line| !line.text.contains("C DIRTY"))));
    assert_eq!(tree_snapshot(&repo.join(".git")), before_git);
    assert_eq!(tree_snapshot(repo), before_repo);
    assert!(!repo.join(".git").join("index.lock").exists());
}

#[test]
fn empty_files_no_literal_newline_literal_paths_and_unsupported_changes_are_explicit() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);

    write_bytes(&repo, "empty.txt", b"");
    write_bytes(&repo, "no_lf.txt", b"one\ntwo");
    write(&repo, "glob[1].txt", "bracket\n");
    write(&repo, "glob1.txt", "plain\n");
    write(&repo, "same.txt", "same\n");
    write(&repo, "mode.txt", "mode\n");
    write_bytes(&repo, "bin_nul_old.dat", b"raw\0old\n");
    write_bytes(&repo, "bin_nul_new.dat", b"valid old\n");
    write_bytes(&repo, "bin_utf8.dat", b"valid old\n");
    write(&repo, "deleted_only.txt", "gone\n");
    write(&repo, "old_name.txt", "rename me\n");
    write_bytes(&repo, ".gitattributes", b"*.attrdiff -diff\n");
    write(&repo, "b.attrdiff", "hello\n");
    let c0 = commit_all(&repo, "base");

    write(&repo, "empty.txt", "one\ntwo\n");
    write_bytes(&repo, "no_lf.txt", b"one\ntwo changed");
    write(&repo, "glob[1].txt", "bracket changed\n");
    write(&repo, "glob1.txt", "plain changed\n");
    write_bytes(&repo, "bin_nul_old.dat", b"raw\0new\n");
    write_bytes(&repo, "bin_nul_new.dat", b"valid \0 new\n");
    write_bytes(&repo, "bin_utf8.dat", b"valid \xFF new\n");
    write(&repo, "b.attrdiff", "hello world\n");
    write(&repo, "added_only.txt", "added\n");
    fs::remove_file(repo.join("deleted_only.txt")).unwrap();
    git(&repo, &["mv", "old_name.txt", "new_name.txt"]);
    let c1 = commit_all(&repo, "changes");

    write_bytes(&repo, "empty.txt", b"");
    write_bytes(&repo, "no_lf.txt", b"one\ntwo changed\n");
    let c2 = commit_all(&repo, "empty again and add LF");
    git(&repo, &["update-index", "--chmod=+x", "mode.txt"]);
    // Commit the staged mode change directly: on Unix-like systems with
    // core.filemode enabled, `git add -A` would notice the on-disk file is not
    // executable and reset the staged mode back to 100644.
    git(&repo, &["commit", "-q", "-m", "mode change"]);
    let c3 = git(&repo, &["rev-parse", "HEAD"]);
    assert_ne!(c0, c1);
    assert_ne!(c1, c2);
    assert_ne!(c2, c3);

    let manifests = |commit: &str| minimal_manifest(&repo, commit);
    let m0 = manifests(&c0);
    let m1 = manifests(&c1);
    let m2 = manifests(&c2);
    let m3 = manifests(&c3);
    let check = |old_m: &Value,
                 new_m: &Value,
                 path: &str,
                 expected_old: &str,
                 expected_new: &str| {
        let oracle = oracle_git_diff(&repo, expected_old, expected_new, path);
        let result =
            pinned_file_diff_for_snapshots(&repo, old_m, new_m, path, FileDiffOptions::default())
                .unwrap();
        verify_complete_diff(&result, &oracle);
        result
    };

    // Empty -> non-empty and non-empty -> empty same path are supported text modifications.
    let add_empty = check(&m0, &m1, "empty.txt", &c0, &c1);
    assert_eq!(add_empty.hunks.len(), 1);
    assert_eq!(
        (
            add_empty.hunks[0].old_start,
            add_empty.hunks[0].old_lines,
            add_empty.hunks[0].new_start,
            add_empty.hunks[0].new_lines
        ),
        (0, 0, 1, 2)
    );
    assert!(add_empty.hunks[0].lines.iter().all(|line| {
        line.kind == FileDiffLineKind::Addition
            && line.old_line.is_none()
            && line.new_line.is_some()
    }));
    let del_empty = check(&m1, &m2, "empty.txt", &c1, &c2);
    assert_eq!(del_empty.hunks.len(), 1);
    assert_eq!(
        (
            del_empty.hunks[0].old_start,
            del_empty.hunks[0].old_lines,
            del_empty.hunks[0].new_start,
            del_empty.hunks[0].new_lines
        ),
        (1, 2, 0, 0)
    );
    assert!(del_empty.hunks[0].lines.iter().all(|line| {
        line.kind == FileDiffLineKind::Deletion
            && line.old_line.is_some()
            && line.new_line.is_none()
    }));

    // No trailing LF on either side (and old-without-LF/new-with-LF) includes the marker.
    let no_lf_1 = check(&m0, &m1, "no_lf.txt", &c0, &c1);
    assert_eq!(
        no_lf_1
            .hunks
            .iter()
            .flat_map(|hunk| hunk.lines.iter())
            .filter(|line| line.kind == FileDiffLineKind::NoNewline)
            .count(),
        2
    );
    assert!(no_lf_1
        .hunks
        .iter()
        .flat_map(|hunk| hunk.lines.iter())
        .filter(|line| line.kind == FileDiffLineKind::NoNewline)
        .all(|line| line.text == "No newline at end of file"
            && line.old_line.is_none()
            && line.new_line.is_none()));
    let no_lf_2 = check(&m1, &m2, "no_lf.txt", &c1, &c2);
    assert_eq!(
        no_lf_2
            .hunks
            .iter()
            .flat_map(|hunk| hunk.lines.iter())
            .filter(|line| line.kind == FileDiffLineKind::NoNewline)
            .count(),
        1
    );

    // Literal repo-relative path: brackets must not amplify to glob1.txt.
    let glob = check(&m0, &m1, "glob[1].txt", &c0, &c1);
    assert!(glob
        .hunks
        .iter()
        .flat_map(|hunk| hunk.lines.iter())
        .all(|line| !line.text.contains("plain")));
    assert!(glob
        .hunks
        .iter()
        .flat_map(|hunk| hunk.lines.iter())
        .any(|line| line.text == "bracket changed"));

    // Same blob at two clean snapshots is explicit no-text-diff.
    let same =
        pinned_file_diff_for_snapshots(&repo, &m0, &m1, "same.txt", FileDiffOptions::default())
            .unwrap();
    assert!(same.same_blob);
    assert!(same.hunks.is_empty());
    assert_eq!(same.output_bytes, 0);
    assert_eq!(same.line_count, 0);
    assert!(same.complete);
    assert!(!same.truncated);
    assert!(same.incomplete_reasons.is_empty());
    assert_eq!(same.old_blob, same.new_blob);
    assert_eq!(
        oracle_git_diff(&repo, &c0, &c1, "same.txt").hunks,
        Vec::<FileDiffHunk>::new()
    );

    // Additions/deletions/rename/missing-both are typed UnsupportedChange (no content fabrication).
    let cases = [
        ("added_only.txt", "added in the new snapshot"),
        ("deleted_only.txt", "deleted in the new snapshot"),
        ("old_name.txt", "deleted in the new snapshot"),
        ("new_name.txt", "added in the new snapshot"),
        ("never_existed.txt", "missing in both snapshots"),
    ];
    for (path, expected_reason) in cases {
        let error =
            pinned_file_diff_for_snapshots(&repo, &m0, &m1, path, FileDiffOptions::default())
                .unwrap_err();
        match error {
            DiffError::UnsupportedChange {
                path: reported,
                reason,
            } => {
                assert_eq!(reported, path);
                assert!(
                    reason.contains(expected_reason),
                    "path {path}: expected {expected_reason:?} in {reason:?}"
                );
            }
            other => panic!("expected UnsupportedChange for {path}, got {other:?}"),
        }
    }

    // NUL and invalid UTF-8 blobs are typed NonTextBlob on the offending side.
    for (path, old_expected, new_expected) in [
        ("bin_nul_old.dat", true, false),
        ("bin_nul_new.dat", false, true),
    ] {
        let error =
            pinned_file_diff_for_snapshots(&repo, &m0, &m1, path, FileDiffOptions::default())
                .unwrap_err();
        match error {
            DiffError::NonTextBlob { side, reason, .. } => {
                if old_expected {
                    assert_eq!(side, "old");
                }
                if new_expected {
                    assert_eq!(side, "new");
                }
                assert!(reason.contains("NUL"), "unexpected reason {reason:?}");
            }
            other => panic!("expected NonTextBlob for {path}, got {other:?}"),
        }
    }
    let error =
        pinned_file_diff_for_snapshots(&repo, &m0, &m1, "bin_utf8.dat", FileDiffOptions::default())
            .unwrap_err();
    assert!(
        matches!(
            error,
            DiffError::NonTextBlob {
                side: "new",
                reason: "blob is not valid UTF-8",
                ..
            }
        ),
        "expected invalid-UTF-8 NonTextBlob, got {error:?}"
    );

    // Valid UTF-8 but marked binary by .gitattributes is rejected from git's binary output.
    let error =
        pinned_file_diff_for_snapshots(&repo, &m0, &m1, "b.attrdiff", FileDiffOptions::default())
            .unwrap_err();
    match error {
        DiffError::UnsupportedChange { path, reason } => {
            assert_eq!(path, "b.attrdiff");
            assert!(
                reason.contains("binary"),
                "expected binary reason, got {reason:?}"
            );
        }
        other => panic!("expected UnsupportedChange for binary attribute, got {other:?}"),
    }

    // Permission/mode-only change is rejected even though content is identical.
    let error =
        pinned_file_diff_for_snapshots(&repo, &m0, &m3, "mode.txt", FileDiffOptions::default())
            .unwrap_err();
    match error {
        DiffError::UnsupportedChange { path, reason } => {
            assert_eq!(path, "mode.txt");
            assert!(
                reason.contains("100644 -> 100755") && reason.contains("mode"),
                "expected mode-change reason, got {reason:?}"
            );
        }
        other => panic!("expected UnsupportedChange for mode change, got {other:?}"),
    }

    // A symlink is a regular blob in git's object model but mode 120000, so it
    // must be rejected as non-regular and never followed.
    write(&repo, "link-target.tmp", "one\n");
    let target1 = git(&repo, &["hash-object", "-w", "link-target.tmp"]);
    fs::remove_file(repo.join("link-target.tmp")).unwrap();
    git(
        &repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{target1},link.txt"),
        ],
    );
    git(&repo, &["commit", "-q", "-m", "symlink one"]);
    let link1 = git(&repo, &["rev-parse", "HEAD"]);
    write(&repo, "link-target.tmp", "two\n");
    let target2 = git(&repo, &["hash-object", "-w", "link-target.tmp"]);
    fs::remove_file(repo.join("link-target.tmp")).unwrap();
    git(
        &repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{target2},link.txt"),
        ],
    );
    git(&repo, &["commit", "-q", "-m", "symlink two"]);
    let link2 = git(&repo, &["rev-parse", "HEAD"]);
    let error = pinned_file_diff(
        &repo,
        &link1,
        &link2,
        "link.txt",
        FileDiffOptions::default(),
    )
    .unwrap_err();
    match error {
        DiffError::UnsupportedChange { path, reason } => {
            assert_eq!(path, "link.txt");
            assert!(
                reason.contains("not a regular file blob") && reason.contains("120000"),
                "expected non-regular/symlink reason, got {reason:?}"
            );
        }
        other => panic!("expected UnsupportedChange for symlink, got {other:?}"),
    }
}

#[test]
fn identity_provenance_invalid_inputs_missing_objects_and_partial_signals_are_typed() {
    let fixture = build_fixture();
    let repo = &fixture.repo;
    let tmp_guard = &fixture._tmp;
    let other = tmp_guard.path().join("other-repo");
    init_repo(&other);
    write(&other, "a.c", "other repo\n");
    let other_commit = commit_all(&other, "other repo commit");
    let other_manifest = minimal_manifest(&other, &other_commit);
    let other_root = other.canonicalize().unwrap().to_string_lossy().to_string();
    let expected_path = DIFF_PATH;

    // Identity mismatch: either manifest root must canonicalize to repo_root.
    let mut wrong_new = fixture.manifest_b.clone();
    wrong_new["root"] = json!(other_root);
    let error = pinned_file_diff_for_snapshots(
        repo,
        &fixture.manifest_a,
        &wrong_new,
        expected_path,
        FileDiffOptions::default(),
    )
    .unwrap_err();
    match error {
        DiffError::RepositoryIdentityMismatch { reason } => {
            assert!(reason.contains("new"), "{reason:?}");
            assert!(
                reason.contains("does not match authorized repository root"),
                "{reason:?}"
            );
        }
        other => panic!("expected new-root identity mismatch, got {other:?}"),
    }
    let mut wrong_old = fixture.manifest_a.clone();
    wrong_old["root"] = json!(other_root);
    let error = pinned_file_diff_for_snapshots(
        repo,
        &wrong_old,
        &fixture.manifest_b,
        expected_path,
        FileDiffOptions::default(),
    )
    .unwrap_err();
    match error {
        DiffError::RepositoryIdentityMismatch { reason } => {
            assert!(reason.contains("old"), "{reason:?}");
        }
        other => panic!("expected old-root identity mismatch, got {other:?}"),
    }
    // Cross-repository manifests are rejected as identity mismatch before any diff.
    let error = pinned_file_diff_for_snapshots(
        repo,
        &fixture.manifest_a,
        &other_manifest,
        expected_path,
        FileDiffOptions::default(),
    )
    .unwrap_err();
    assert!(
        matches!(error, DiffError::RepositoryIdentityMismatch { .. }),
        "expected cross-repo identity mismatch, got {error:?}"
    );
    for (label, mutate) in [
        ("missing", None),
        ("empty", Some("")),
        ("missing-dir", Some("definitely-not-here")),
    ] {
        let mut manifest = fixture.manifest_b.clone();
        if let Some(value) = mutate {
            manifest["root"] = json!(value);
        } else {
            manifest.as_object_mut().unwrap().remove("root");
        }
        let error = pinned_file_diff_for_snapshots(
            repo,
            &fixture.manifest_a,
            &manifest,
            expected_path,
            FileDiffOptions::default(),
        )
        .unwrap_err();
        assert!(
            matches!(error, DiffError::RepositoryIdentityMismatch { .. }),
            "expected root {label} identity mismatch, got {error:?}"
        );
    }

    // Multi-repository workspace manifests are rejected even when their root
    // happens to be the authorized repository root.
    let mut workspace = fixture.manifest_b.clone();
    workspace["workspace_repositories"] = json!({
        "repositories": [{
            "root": fixture.repo.canonicalize().unwrap().to_string_lossy().to_string(),
            "source_revision": fixture.manifest_b["source_revision"].clone(),
        }]
    });
    for (old, new) in [
        (&fixture.manifest_a, &workspace),
        (&workspace, &fixture.manifest_b),
    ] {
        let error = pinned_file_diff_for_snapshots(
            repo,
            old,
            new,
            expected_path,
            FileDiffOptions::default(),
        )
        .unwrap_err();
        match error {
            DiffError::RepositoryIdentityMismatch { reason } => {
                assert!(
                    reason.contains("multi-repository workspace manifest"),
                    "{reason:?}"
                );
            }
            other => panic!("expected workspace manifest rejection, got {other:?}"),
        }
    }

    // Dirty/legacy/non-Git/missing commit snapshot provenance is typed on either side.
    let mut dirty = fixture.manifest_b.clone();
    dirty["source_revision"]["status"] = json!("dirty");
    let mut legacy = fixture.manifest_b.clone();
    legacy.as_object_mut().unwrap().remove("source_revision");
    let mut non_git = fixture.manifest_b.clone();
    non_git["source_revision"]["kind"] = json!("mercurial");
    let mut no_commit = fixture.manifest_b.clone();
    no_commit["source_revision"]
        .as_object_mut()
        .unwrap()
        .remove("commit");
    let mut head_revision = fixture.manifest_b.clone();
    head_revision["source_revision"]["commit"] = json!("HEAD");
    let mut short_revision = fixture.manifest_b.clone();
    short_revision["source_revision"]["commit"] = json!("deadbeef");
    for (label, bad, expect_invalid_commit) in [
        ("dirty", &dirty, false),
        ("legacy", &legacy, false),
        ("non-git", &non_git, false),
        ("no-commit", &no_commit, false),
        ("HEAD-revision", &head_revision, true),
        ("short-revision", &short_revision, true),
    ] {
        for (old_manifest, new_manifest, side) in [
            (&fixture.manifest_a, bad, "new"),
            (bad, &fixture.manifest_b, "old"),
        ] {
            let error = pinned_file_diff_for_snapshots(
                repo,
                old_manifest,
                new_manifest,
                expected_path,
                FileDiffOptions::default(),
            )
            .unwrap_err();
            if expect_invalid_commit {
                assert!(
                    matches!(
                        error,
                        DiffError::History(HistoryError::InvalidCommitId { .. })
                    ),
                    "{label} {side}: expected InvalidCommitId, got {error:?}"
                );
            } else {
                assert!(
                    matches!(
                        error,
                        DiffError::History(HistoryError::SnapshotRevisionUnavailable { .. })
                    ),
                    "{label} {side}: expected SnapshotRevisionUnavailable, got {error:?}"
                );
            }
        }
    }

    // Invalid options are rejected before git is spawned.
    for options in [
        FileDiffOptions {
            max_output_bytes: 0,
            ..Default::default()
        },
        FileDiffOptions {
            max_output_bytes: MAX_DIFF_MAX_OUTPUT_BYTES + 1,
            ..Default::default()
        },
    ] {
        assert!(matches!(
            pinned_file_diff_for_snapshots(
                repo,
                &fixture.manifest_a,
                &fixture.manifest_b,
                expected_path,
                options
            ),
            Err(DiffError::InvalidMaxOutputBytes { .. })
        ));
    }
    for (max_lines, timeout_ms, expected) in [
        (0, 5_000, "lines"),
        (MAX_DIFF_MAX_LINES + 1, 5_000, "lines"),
        (2_000, 0, "timeout"),
        (2_000, MAX_DIFF_TIMEOUT_MS + 1, "timeout"),
    ] {
        let error = pinned_file_diff_for_snapshots(
            repo,
            &fixture.manifest_a,
            &fixture.manifest_b,
            expected_path,
            FileDiffOptions {
                max_output_bytes: 256 * 1024,
                max_lines,
                timeout_ms,
            },
        )
        .unwrap_err();
        assert!(
            error.to_string().contains(expected),
            "unexpected option error for max_lines={max_lines} timeout_ms={timeout_ms}: {error:?}"
        );
    }

    // Invalid commit ids, missing commit objects, non-commit objects and paths.
    let default_options = || FileDiffOptions::default();
    for bad_commit in [
        "HEAD",
        "HEAD~1",
        "deadbeef",
        "refs/heads/main",
        "not-a-commit",
    ] {
        let error = pinned_file_diff(
            repo,
            bad_commit,
            &fixture.commit_b,
            expected_path,
            default_options(),
        )
        .unwrap_err();
        assert!(
            matches!(
                error,
                DiffError::History(HistoryError::InvalidCommitId { .. })
            ),
            "expected InvalidCommitId for {bad_commit:?}, got {error:?}"
        );
    }
    let missing_commit = "f".repeat(40);
    for (old_commit, new_commit) in [
        (missing_commit.as_str(), fixture.commit_b.as_str()),
        (fixture.commit_a.as_str(), missing_commit.as_str()),
    ] {
        let error = pinned_file_diff(
            repo,
            old_commit,
            new_commit,
            expected_path,
            default_options(),
        )
        .unwrap_err();
        assert!(
            matches!(
                error,
                DiffError::History(HistoryError::CommitUnavailable { .. })
            ),
            "expected CommitUnavailable, got {error:?}"
        );
    }
    let tree_oid = git(
        repo,
        &["rev-parse", &format!("{}^{{tree}}", fixture.commit_b)],
    );
    let error = pinned_file_diff(
        repo,
        &tree_oid,
        &fixture.commit_b,
        expected_path,
        default_options(),
    )
    .unwrap_err();
    assert!(
        matches!(
            error,
            DiffError::History(HistoryError::CommitUnavailable { .. })
        ),
        "expected CommitUnavailable for tree object, got {error:?}"
    );
    for bad_path in ["", "/abs.c", "../escape.c", "a//b.c", "a\\b.c", "a\nb.c"] {
        let error = pinned_file_diff(
            repo,
            &fixture.commit_a,
            &fixture.commit_b,
            bad_path,
            default_options(),
        )
        .unwrap_err();
        assert!(
            matches!(error, DiffError::History(HistoryError::InvalidPath { .. })),
            "expected InvalidPath for {bad_path:?}, got {error:?}"
        );
    }
    let not_git = tmp_guard.path().join("not-git");
    fs::create_dir_all(&not_git).unwrap();
    let error = pinned_file_diff(
        &not_git,
        &fixture.commit_a,
        &fixture.commit_b,
        expected_path,
        default_options(),
    )
    .unwrap_err();
    assert!(
        matches!(
            error,
            DiffError::History(HistoryError::NotGitRepository { .. })
        ),
        "expected NotGitRepository, got {error:?}"
    );

    // Missing tree object -> typed MissingObject, repository unchanged.
    let missing_tree_repo = tmp_guard.path().join("missing-tree");
    init_repo(&missing_tree_repo);
    write(&missing_tree_repo, "a.c", "a\nb\n");
    let missing_tree_commit = commit_all(&missing_tree_repo, "initial");
    let missing_tree_oid = git(
        &missing_tree_repo,
        &["rev-parse", &format!("{missing_tree_commit}^{{tree}}")],
    );
    let object_path = missing_tree_repo
        .join(".git")
        .join("objects")
        .join(&missing_tree_oid[..2])
        .join(&missing_tree_oid[2..]);
    fs::remove_file(object_path).unwrap();
    let before_tree_repo = tree_snapshot(&missing_tree_repo);
    let error = pinned_file_diff(
        &missing_tree_repo,
        &missing_tree_commit,
        &missing_tree_commit,
        "a.c",
        default_options(),
    )
    .unwrap_err();
    assert!(
        matches!(
            error,
            DiffError::History(HistoryError::MissingObject { .. })
        ),
        "expected MissingObject for missing tree, got {error:?}"
    );
    assert_eq!(tree_snapshot(&missing_tree_repo), before_tree_repo);

    // Missing blob object -> typed MissingObject with the blob object id.
    let missing_blob_repo = tmp_guard.path().join("missing-blob");
    init_repo(&missing_blob_repo);
    write(&missing_blob_repo, "a.c", "one\n");
    let blob_old_commit = commit_all(&missing_blob_repo, "old");
    write(&missing_blob_repo, "a.c", "two\n");
    let blob_new_commit = commit_all(&missing_blob_repo, "new");
    let old_blob_oid = git(
        &missing_blob_repo,
        &["rev-parse", &format!("{blob_old_commit}:a.c")],
    );
    let blob_path = missing_blob_repo
        .join(".git")
        .join("objects")
        .join(&old_blob_oid[..2])
        .join(&old_blob_oid[2..]);
    fs::remove_file(blob_path).unwrap();
    let before_blob_repo = tree_snapshot(&missing_blob_repo);
    let error = pinned_file_diff(
        &missing_blob_repo,
        &blob_old_commit,
        &blob_new_commit,
        "a.c",
        default_options(),
    )
    .unwrap_err();
    match error {
        DiffError::History(HistoryError::MissingObject { object, .. }) => {
            assert_eq!(object, old_blob_oid);
        }
        other => panic!("expected MissingObject for missing blob, got {other:?}"),
    }
    assert_eq!(tree_snapshot(&missing_blob_repo), before_blob_repo);

    // Missing commit object -> typed CommitUnavailable.
    let missing_commit_repo = tmp_guard.path().join("missing-commit");
    init_repo(&missing_commit_repo);
    write(&missing_commit_repo, "a.c", "one\n");
    let gone_commit = commit_all(&missing_commit_repo, "gone");
    let commit_object_path = missing_commit_repo
        .join(".git")
        .join("objects")
        .join(&gone_commit[..2])
        .join(&gone_commit[2..]);
    fs::remove_file(commit_object_path).unwrap();
    let error = pinned_file_diff(
        &missing_commit_repo,
        &gone_commit,
        &gone_commit,
        "a.c",
        default_options(),
    )
    .unwrap_err();
    assert!(
        matches!(
            error,
            DiffError::History(HistoryError::CommitUnavailable { .. })
        ),
        "expected CommitUnavailable for missing commit object, got {error:?}"
    );

    // Partial/promisor config signals are rejected explicitly; explicit false is allowed.
    let signal_repo = tmp_guard.path().join("partial-signals");
    init_repo(&signal_repo);
    write(&signal_repo, "a.c", "one\n");
    let signal_a = commit_all(&signal_repo, "A");
    write(&signal_repo, "a.c", "two\n");
    let signal_b = commit_all(&signal_repo, "B");
    git(&signal_repo, &["config", "remote.origin.promisor", "false"]);
    let allowed =
        pinned_file_diff(&signal_repo, &signal_a, &signal_b, "a.c", default_options()).unwrap();
    assert!(allowed.complete);
    git(&signal_repo, &["config", "remote.origin.promisor", "true"]);
    let before = tree_snapshot(&signal_repo);
    let error =
        pinned_file_diff(&signal_repo, &signal_a, &signal_b, "a.c", default_options()).unwrap_err();
    assert!(
        matches!(error, DiffError::History(HistoryError::UnsupportedRepository { ref reason }) if reason.contains("promisor")),
        "expected promisor rejection, got {error:?}"
    );
    assert_eq!(tree_snapshot(&signal_repo), before);
    git(
        &signal_repo,
        &["config", "--unset", "remote.origin.promisor"],
    );
    git(
        &signal_repo,
        &["config", "extensions.partialClone", "origin"],
    );
    let before = tree_snapshot(&signal_repo);
    let error =
        pinned_file_diff(&signal_repo, &signal_a, &signal_b, "a.c", default_options()).unwrap_err();
    assert!(
        matches!(error, DiffError::History(HistoryError::UnsupportedRepository { ref reason }) if reason.contains("partialClone")),
        "expected partialClone rejection, got {error:?}"
    );
    assert_eq!(tree_snapshot(&signal_repo), before);
}

#[test]
fn no_newline_markers_are_required_for_hunk_completeness_at_byte_caps() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    write_bytes(&repo, "no_lf.txt", b"one\nold");
    let commit_a = commit_all(&repo, "A: no trailing newline");
    write_bytes(&repo, "no_lf.txt", b"one\nnew");
    let commit_b = commit_all(&repo, "B: no trailing newline on both sides");
    let manifest_a = minimal_manifest(&repo, &commit_a);
    let manifest_b = minimal_manifest(&repo, &commit_b);
    let oracle = oracle_git_diff(&repo, &commit_a, &commit_b, "no_lf.txt");
    let marker = b"\\ No newline at end of file\n";
    assert!(
        oracle.raw.ends_with(marker),
        "fixture must end with the new-side marker: {:?}",
        String::from_utf8_lossy(&oracle.raw)
    );
    assert_eq!(
        oracle
            .raw
            .windows(marker.len())
            .filter(|window| *window == marker)
            .count(),
        2,
        "both sides lack trailing LF, so two markers are required"
    );

    // Full output at the exact marker termination is complete and retains both markers.
    let full = pinned_file_diff_for_snapshots(
        &repo,
        &manifest_a,
        &manifest_b,
        "no_lf.txt",
        FileDiffOptions {
            max_output_bytes: oracle.raw_bytes,
            ..Default::default()
        },
    )
    .unwrap();
    verify_complete_diff(&full, &oracle);
    assert_eq!(full.hunks.len(), 1);
    assert_eq!(
        full.hunks[0]
            .lines
            .iter()
            .filter(|line| line.kind == FileDiffLineKind::NoNewline)
            .count(),
        2
    );

    let last_content_end = oracle.raw_bytes - marker.len();
    assert!(last_content_end > 0);
    let final_marker_start = oracle.raw_bytes - marker.len();
    assert_eq!(last_content_end, final_marker_start);
    for (label, cap) in [
        ("after last content line", last_content_end),
        ("inside final marker", final_marker_start + 10),
        ("before final marker LF", oracle.raw_bytes - 1),
    ] {
        let result = pinned_file_diff_for_snapshots(
            &repo,
            &manifest_a,
            &manifest_b,
            "no_lf.txt",
            FileDiffOptions {
                max_output_bytes: cap,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!result.complete, "{label}: must not claim complete");
        assert!(result.truncated, "{label}: must be truncated");
        assert_eq!(result.output_bytes, cap, "{label}");
        assert!(
            result.hunks.is_empty(),
            "{label}: hunk lacks the new-side EOF marker and is not provably complete: {:?}",
            result.hunks
        );
        assert_eq!(result.line_count, 0, "{label}");
        assert_eq!(
            result.incomplete_reasons,
            vec![DiffIncompleteReason::OutputByteLimitReached],
            "{label}"
        );
    }
    // A cap beyond the full output is also complete with identical hunks.
    let beyond = pinned_file_diff_for_snapshots(
        &repo,
        &manifest_a,
        &manifest_b,
        "no_lf.txt",
        FileDiffOptions {
            max_output_bytes: oracle.raw_bytes + 32,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(beyond.complete);
    assert!(!beyond.truncated);
    assert!(beyond.incomplete_reasons.is_empty());
    assert_eq!(beyond.hunks, full.hunks);
    assert_eq!(beyond.line_count, full.line_count);
    assert_eq!(beyond.output_bytes, full.output_bytes);
    assert_eq!(beyond.max_output_bytes, oracle.raw_bytes + 32);
}

#[test]
fn output_line_and_blob_input_caps_are_explicit_and_never_complete() {
    let fixture = build_fixture();
    let repo = &fixture.repo;
    let oracle = oracle_git_diff(repo, &fixture.commit_a, &fixture.commit_b, DIFF_PATH);
    assert!(oracle.hunks.len() >= 3);
    let first_hunk_lines = oracle.hunks[0].lines.len();
    let oracle_total_lines = total_lines(&oracle.hunks);
    assert!(first_hunk_lines >= 2);
    assert!(oracle_total_lines > first_hunk_lines + 1);

    // max_lines is inclusive: exactly total_lines is complete.
    let exact = pinned_file_diff_for_snapshots(
        repo,
        &fixture.manifest_a,
        &fixture.manifest_b,
        DIFF_PATH,
        FileDiffOptions {
            max_lines: oracle_total_lines,
            ..Default::default()
        },
    )
    .unwrap();
    verify_complete_diff(&exact, &oracle);

    // A cap that admits the first complete hunk but not the next hunk returns
    // only complete hunks and explicit incomplete state.
    let line_capped = pinned_file_diff_for_snapshots(
        repo,
        &fixture.manifest_a,
        &fixture.manifest_b,
        DIFF_PATH,
        FileDiffOptions {
            max_lines: first_hunk_lines + 1,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!line_capped.complete);
    assert!(line_capped.truncated);
    assert!(!line_capped.shallow);
    assert_eq!(
        line_capped.incomplete_reasons,
        vec![DiffIncompleteReason::LineLimitReached]
    );
    assert_eq!(line_capped.max_lines, first_hunk_lines + 1);
    assert_eq!(line_capped.hunks, oracle.hunks[..1].to_vec());
    assert_eq!(line_capped.line_count, first_hunk_lines);
    assert_eq!(line_capped.output_bytes, oracle.raw_bytes);
    assert_eq!(
        line_capped.incomplete_reasons[0].as_str(),
        "line_limit_reached"
    );

    // If the first hunk alone exceeds max_lines, no partial hunk is fabricated.
    let tiny_lines = pinned_file_diff_for_snapshots(
        repo,
        &fixture.manifest_a,
        &fixture.manifest_b,
        DIFF_PATH,
        FileDiffOptions {
            max_lines: 1,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!tiny_lines.complete);
    assert!(tiny_lines.truncated);
    assert!(tiny_lines.hunks.is_empty());
    assert_eq!(tiny_lines.line_count, 0);
    assert_eq!(
        tiny_lines.incomplete_reasons,
        vec![DiffIncompleteReason::LineLimitReached]
    );

    // Output byte cap below the full diff: exit 0 is irrelevant because the
    // child was terminated on the byte cap; only complete hunks are retained.
    // Subtract a small tail so the first complete hunk(s) fit while the final
    // hunk is cut, proving a complete prefix is kept without fabricating a tail.
    let byte_cap = oracle.raw_bytes.saturating_sub(16);
    assert!(byte_cap > 0 && byte_cap < oracle.raw_bytes);
    let byte_capped = pinned_file_diff_for_snapshots(
        repo,
        &fixture.manifest_a,
        &fixture.manifest_b,
        DIFF_PATH,
        FileDiffOptions {
            max_output_bytes: byte_cap,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!byte_capped.complete);
    assert!(byte_capped.truncated);
    assert_eq!(byte_capped.output_bytes, byte_cap);
    assert_eq!(
        byte_capped.incomplete_reasons,
        vec![DiffIncompleteReason::OutputByteLimitReached]
    );
    assert!(
        !byte_capped.hunks.is_empty() && byte_capped.hunks.len() < oracle.hunks.len(),
        "truncated byte cap must keep complete hunks but not the whole diff"
    );
    assert_eq!(
        byte_capped.hunks,
        oracle.hunks[..byte_capped.hunks.len()].to_vec()
    );
    assert_eq!(byte_capped.line_count, total_lines(&byte_capped.hunks));
    assert_eq!(
        byte_capped.incomplete_reasons[0].as_str(),
        "output_byte_limit_reached"
    );

    // A 1-byte cap can contain no complete line; it must be empty + incomplete.
    let tiny_bytes = pinned_file_diff_for_snapshots(
        repo,
        &fixture.manifest_a,
        &fixture.manifest_b,
        DIFF_PATH,
        FileDiffOptions {
            max_output_bytes: 1,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!tiny_bytes.complete);
    assert!(tiny_bytes.truncated);
    assert_eq!(tiny_bytes.output_bytes, 1);
    assert!(tiny_bytes.hunks.is_empty());
    assert_eq!(tiny_bytes.line_count, 0);
    assert_eq!(
        tiny_bytes.incomplete_reasons,
        vec![DiffIncompleteReason::OutputByteLimitReached]
    );

    // Both line and output caps can be reported together.
    let both_capped = pinned_file_diff_for_snapshots(
        repo,
        &fixture.manifest_a,
        &fixture.manifest_b,
        DIFF_PATH,
        FileDiffOptions {
            max_output_bytes: byte_cap,
            max_lines: 1,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!both_capped.complete);
    assert!(both_capped.truncated);
    assert!(both_capped.hunks.is_empty());
    assert_eq!(
        both_capped.incomplete_reasons,
        vec![
            DiffIncompleteReason::OutputByteLimitReached,
            DiffIncompleteReason::LineLimitReached
        ]
    );

    // Per-side blob input limit fails closed with a typed error instead of
    // reading an unbounded blob.
    let tmp = tempfile::tempdir().unwrap();
    let big_repo = tmp.path().join("big-repo");
    init_repo(&big_repo);
    write(&big_repo, "big.dat", "small\n");
    let big_old = commit_all(&big_repo, "small");
    write_bytes(
        &big_repo,
        "big.dat",
        &vec![b'a'; MAX_DIFF_BLOB_INPUT_BYTES + 1],
    );
    let big_new = commit_all(&big_repo, "oversized");
    let error = pinned_file_diff(
        &big_repo,
        &big_old,
        &big_new,
        "big.dat",
        FileDiffOptions::default(),
    )
    .unwrap_err();
    match error {
        DiffError::InputBlobTooLarge {
            side, max_bytes, ..
        } => {
            assert_eq!(side, "new");
            assert_eq!(max_bytes, MAX_DIFF_BLOB_INPUT_BYTES);
        }
        other => panic!("expected InputBlobTooLarge, got {other:?}"),
    }
}
