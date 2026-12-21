//! Real temporary Git fixture tests for pinned read-only line blame (#77).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use xref_index::history::{
    pinned_file_blame, pinned_file_blame_for_snapshot, BlameError, BlameIncompleteReason,
    FileBlame, FileBlameLine, FileBlameOptions, HistoryError, BLAME_SEMANTICS_NOTE,
};
use xref_index::pipeline::{build_index, IndexOptions};

const BLAME_PATH: &str = "src/中文 空格 file.c";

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

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "blame-test@example.com"]);
    git(root, &["config", "user.name", "Blame Test"]);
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct OracleBlame {
    lines: Vec<FileBlameLine>,
    block_ends: Vec<usize>,
}

/// Independent oracle: invoke git blame directly (not through the library)
/// with quotePath disabled so the fixture's non-ASCII filename is literal.
fn oracle_blame(repo: &Path, commit: &str, path: &str, start: usize, end: usize) -> OracleBlame {
    let range = format!("{start},{end}");
    let output = Command::new("git")
        .current_dir(repo)
        .args([
            "-c",
            "core.quotePath=false",
            "blame",
            "--line-porcelain",
            "-L",
            &range,
            commit,
            "--",
            path,
        ])
        .output()
        .unwrap_or_else(|error| panic!("oracle git blame failed to start: {error}"));
    assert!(
        output.status.success(),
        "oracle git blame {commit} {start}..={end} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let raw = output.stdout;
    let mut lines = Vec::new();
    let mut block_ends = Vec::new();
    let mut offset = 0usize;
    let mut pending: Option<(String, usize, usize, Option<String>)> = None;
    for raw_line in raw.split_inclusive(|byte| *byte == b'\n') {
        offset += raw_line.len();
        let without_newline = raw_line.strip_suffix(b"\n").unwrap_or(raw_line);
        let text = std::str::from_utf8(without_newline).unwrap();
        if text.starts_with('\t') {
            let (commit_id, original_line, line_number, filename) =
                pending.take().expect("content line must follow header");
            let source_path = filename.expect("filename metadata before content");
            assert_eq!(source_path, path);
            lines.push(FileBlameLine {
                line_number,
                commit: commit_id,
                source_path,
                original_line,
            });
            block_ends.push(offset);
        } else if let Some(record) = pending.as_mut() {
            if let Some(filename) = text.strip_prefix("filename ") {
                record.3 = Some(filename.to_string());
            }
        } else if let Some(first) = text.split(' ').next() {
            if first.len() == 40 && first.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                let fields = text.split_whitespace().collect::<Vec<_>>();
                assert!(fields.len() == 3 || fields.len() == 4, "{text:?}");
                pending = Some((
                    fields[0].to_ascii_lowercase(),
                    fields[1].parse().unwrap(),
                    fields[2].parse().unwrap(),
                    None,
                ));
            }
        }
    }
    assert!(pending.is_none());
    OracleBlame { lines, block_ends }
}

fn verify_against_oracle(result: &FileBlame, oracle: &OracleBlame) {
    assert_eq!(result.lines, oracle.lines);
    assert!(result.complete);
    assert!(!result.truncated);
    assert!(!result.shallow);
    assert!(result.incomplete_reasons.is_empty());
    assert!(!result.moves_copies_followed);
    assert_eq!(result.attribution_note, BLAME_SEMANTICS_NOTE);
    assert!(result.attribution_note.contains("-M/-C"));
    assert!(result.output_bytes > 0);
}

fn fixture_content_a() -> &'static str {
    "line1 alpha\nline2 bravo\nline3 charlie\nline4 delta\nline5 echo\n"
}

fn fixture_content_b() -> &'static str {
    "line1 alpha\nline2 bravo B\nline3 charlie\nline4 delta B\nline5 echo\nline6 foxtrot B\n"
}

fn fixture_content_c() -> &'static str {
    "line1 alpha C\nline2 bravo B\nline3 charlie C\nline4 delta B\nline5 echo C\nline6 foxtrot B\nline7 golf C\n"
}

struct FixtureRepo {
    _tmp: tempfile::TempDir,
    repo: std::path::PathBuf,
    manifest_a: Value,
    manifest_b: Value,
    commit_a: String,
    commit_b: String,
}

fn build_fixture() -> FixtureRepo {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, BLAME_PATH, fixture_content_a());
    let commit_a = commit_all(&repo, "A: add unicode/space path");
    let manifest_a = build_manifest(&repo, &index);
    write(&repo, BLAME_PATH, fixture_content_b());
    let commit_b = commit_all(&repo, "B: modify some lines and append");
    let manifest_b = build_manifest(&repo, &index);
    FixtureRepo {
        _tmp: tmp,
        repo,
        manifest_a,
        manifest_b,
        commit_a,
        commit_b,
    }
}

#[test]
fn pinned_blame_matches_independent_oracle_for_a_and_b_ignores_c_dirty_and_git_untouched() {
    let fixture = build_fixture();
    assert_ne!(fixture.commit_a, fixture.commit_b);

    let queries = [(1usize, 1usize), (1, 5), (2, 4)];
    let mut before_results: Vec<FileBlame> = Vec::new();
    for (start, end) in queries {
        let oracle = oracle_blame(&fixture.repo, &fixture.commit_a, BLAME_PATH, start, end);
        let result = pinned_file_blame_for_snapshot(
            &fixture.repo,
            &fixture.manifest_a,
            BLAME_PATH,
            start,
            end,
            FileBlameOptions::default(),
        )
        .unwrap();
        assert_eq!(result.recorded_commit, fixture.commit_a);
        assert_eq!(result.path, BLAME_PATH);
        assert_eq!(result.start_line, start);
        assert_eq!(result.end_line, end);
        verify_against_oracle(&result, &oracle);
        assert!(result
            .lines
            .iter()
            .all(|line| line.commit == fixture.commit_a));
        before_results.push(result);
    }
    let b_queries = [(1usize, 6usize), (2, 2), (3, 3), (2, 4)];
    let mut b_before: Vec<FileBlame> = Vec::new();
    for (start, end) in b_queries {
        let oracle = oracle_blame(&fixture.repo, &fixture.commit_b, BLAME_PATH, start, end);
        let result = pinned_file_blame_for_snapshot(
            &fixture.repo,
            &fixture.manifest_b,
            BLAME_PATH,
            start,
            end,
            FileBlameOptions::default(),
        )
        .unwrap();
        assert_eq!(result.recorded_commit, fixture.commit_b);
        assert_eq!(result.path, BLAME_PATH);
        verify_against_oracle(&result, &oracle);
        b_before.push(result);
    }
    assert_eq!(b_before[1].lines.len(), 1);
    assert_eq!(b_before[1].lines[0].commit, fixture.commit_b);
    assert_eq!(b_before[1].lines[0].original_line, 2);
    assert_eq!(b_before[2].lines[0].commit, fixture.commit_a);
    assert_eq!(b_before[2].lines[0].original_line, 3);
    assert_eq!(
        b_before[3]
            .lines
            .iter()
            .map(|line| line.commit.as_str())
            .collect::<Vec<_>>(),
        vec![
            fixture.commit_b.as_str(),
            fixture.commit_a.as_str(),
            fixture.commit_b.as_str()
        ]
    );
    // Low-level entry point agrees with the snapshot wrapper.
    let direct = pinned_file_blame(
        &fixture.repo,
        &fixture.commit_b,
        BLAME_PATH,
        1,
        6,
        FileBlameOptions::default(),
    )
    .unwrap();
    assert_eq!(direct, b_before[0]);

    // Advance live HEAD to unpinned C and dirty the worktree/untracked files.
    write(&fixture.repo, BLAME_PATH, fixture_content_c());
    let commit_c = commit_all(&fixture.repo, "C: unpinned newer commit");
    assert_eq!(git(&fixture.repo, &["rev-parse", "HEAD"]), commit_c);
    assert_ne!(fixture.commit_b, commit_c);
    write(
        &fixture.repo,
        BLAME_PATH,
        "DIRTY WORKTREE MUST NOT APPEAR\n",
    );
    write(&fixture.repo, "untracked-dirty.txt", "untracked\n");
    assert_eq!(
        fs::read_to_string(fixture.repo.join(BLAME_PATH)).unwrap(),
        "DIRTY WORKTREE MUST NOT APPEAR\n"
    );
    let before_git = tree_snapshot(&fixture.repo.join(".git"));
    let before_repo = tree_snapshot(&fixture.repo);

    // A/B results must be bit-for-bit unchanged by C/dirty and still match the
    // independent git blame run at their pinned commits.
    for ((start, end), previous) in queries.into_iter().zip(before_results) {
        let oracle = oracle_blame(&fixture.repo, &fixture.commit_a, BLAME_PATH, start, end);
        let after = pinned_file_blame_for_snapshot(
            &fixture.repo,
            &fixture.manifest_a,
            BLAME_PATH,
            start,
            end,
            FileBlameOptions::default(),
        )
        .unwrap();
        verify_against_oracle(&after, &oracle);
        assert_eq!(after, previous);
        assert!(after.lines.iter().all(|line| line.commit != commit_c));
    }
    for ((start, end), previous) in b_queries.into_iter().zip(b_before) {
        let oracle = oracle_blame(&fixture.repo, &fixture.commit_b, BLAME_PATH, start, end);
        let after = pinned_file_blame_for_snapshot(
            &fixture.repo,
            &fixture.manifest_b,
            BLAME_PATH,
            start,
            end,
            FileBlameOptions::default(),
        )
        .unwrap();
        verify_against_oracle(&after, &oracle);
        assert_eq!(after, previous);
        assert!(after.lines.iter().all(|line| line.commit != commit_c));
        assert!(after
            .lines
            .iter()
            .all(|line| line.source_path == BLAME_PATH));
    }
    assert_eq!(tree_snapshot(&fixture.repo.join(".git")), before_git);
    assert_eq!(tree_snapshot(&fixture.repo), before_repo);
    assert!(!fixture.repo.join(".git").join("index.lock").exists());
}

#[test]
fn bad_ranges_eof_options_errors_and_budgets_are_typed_and_not_complete() {
    let fixture = build_fixture();
    let repo = &fixture.repo;
    let commit = &fixture.commit_b;

    for (start, end) in [(0usize, 1usize), (1, 0), (3, 2)] {
        let error = pinned_file_blame(
            repo,
            commit,
            BLAME_PATH,
            start,
            end,
            FileBlameOptions::default(),
        )
        .unwrap_err();
        assert!(
            matches!(error, BlameError::InvalidLineRange { .. }),
            "expected InvalidLineRange for {start}..={end}, got {error:?}"
        );
    }
    for (start, end, expected_total) in [(99usize, 100usize, 6usize), (5, 9, 6)] {
        let error = pinned_file_blame(
            repo,
            commit,
            BLAME_PATH,
            start,
            end,
            FileBlameOptions::default(),
        )
        .unwrap_err();
        match error {
            BlameError::LineOutOfRange {
                total_lines,
                start_line,
                end_line,
                ..
            } => {
                assert_eq!(start_line, start);
                assert_eq!(end_line, end);
                assert_eq!(total_lines, Some(expected_total));
            }
            other => panic!("expected LineOutOfRange for {start}..={end}, got {other:?}"),
        }
    }
    let too_large_options = FileBlameOptions {
        max_lines: 2,
        ..Default::default()
    };
    let error = pinned_file_blame(repo, commit, BLAME_PATH, 1, 3, too_large_options).unwrap_err();
    assert!(matches!(
        error,
        BlameError::LineRangeTooLarge {
            requested_lines: 3,
            max_lines: 2,
            ..
        }
    ));
    let ok = pinned_file_blame(repo, commit, BLAME_PATH, 1, 2, too_large_options).unwrap();
    assert!(ok.complete);
    assert_eq!(ok.lines.len(), 2);

    for (options, expected) in [
        (
            FileBlameOptions {
                max_lines: 0,
                ..Default::default()
            },
            "max_lines",
        ),
        (
            FileBlameOptions {
                max_output_bytes: 0,
                ..Default::default()
            },
            "output",
        ),
        (
            FileBlameOptions {
                timeout_ms: 0,
                ..Default::default()
            },
            "timeout",
        ),
    ] {
        let error = pinned_file_blame(repo, commit, BLAME_PATH, 1, 1, options).unwrap_err();
        assert!(error.to_string().contains(expected), "{error:?}");
    }

    assert!(matches!(
        pinned_file_blame(
            repo,
            "deadbeef",
            BLAME_PATH,
            1,
            1,
            FileBlameOptions::default()
        ),
        Err(BlameError::History(HistoryError::InvalidCommitId { .. }))
    ));
    assert!(matches!(
        pinned_file_blame(
            repo,
            &"f".repeat(40),
            BLAME_PATH,
            1,
            1,
            FileBlameOptions::default()
        ),
        Err(BlameError::History(HistoryError::CommitUnavailable { .. }))
    ));
    assert!(matches!(
        pinned_file_blame(repo, commit, "/abs.c", 1, 1, FileBlameOptions::default()),
        Err(BlameError::History(HistoryError::InvalidPath { .. }))
    ));
    assert!(matches!(
        pinned_file_blame(
            repo,
            commit,
            "../escape.c",
            1,
            1,
            FileBlameOptions::default()
        ),
        Err(BlameError::History(HistoryError::InvalidPath { .. }))
    ));
    assert!(matches!(
        pinned_file_blame(repo, commit, "missing.c", 1, 1, FileBlameOptions::default()),
        Err(BlameError::History(HistoryError::PathUnavailable { .. }))
    ));
    let mut dirty_manifest = fixture.manifest_b.clone();
    dirty_manifest["source_revision"]["status"] = Value::String("dirty".to_string());
    assert!(matches!(
        pinned_file_blame_for_snapshot(
            repo,
            &dirty_manifest,
            BLAME_PATH,
            1,
            1,
            FileBlameOptions::default()
        ),
        Err(BlameError::History(
            HistoryError::SnapshotRevisionUnavailable { .. }
        ))
    ));
    assert!(matches!(
        pinned_file_blame_for_snapshot(
            repo,
            &serde_json::json!({}),
            BLAME_PATH,
            1,
            1,
            FileBlameOptions::default()
        ),
        Err(BlameError::History(
            HistoryError::SnapshotRevisionUnavailable { .. }
        ))
    ));

    // Output byte cap: a cap that fits the first record (with room for the
    // library's quoted non-ASCII porcelain filename) but not the whole range
    // yields an explicit incomplete result with only parsed complete lines.
    let oracle = oracle_blame(repo, commit, BLAME_PATH, 1, 6);
    let first_cap = oracle.block_ends[0] + 128;
    let output_budget = FileBlameOptions {
        max_output_bytes: first_cap,
        ..Default::default()
    };
    let capped = pinned_file_blame(repo, commit, BLAME_PATH, 1, 6, output_budget).unwrap();
    assert!(!capped.complete);
    assert!(capped.truncated);
    assert_eq!(capped.output_bytes, first_cap);
    assert!(!capped.lines.is_empty());
    assert!(capped.lines.len() < oracle.lines.len());
    assert_eq!(capped.lines, oracle.lines[..capped.lines.len()].to_vec());
    assert_eq!(
        capped.incomplete_reasons,
        vec![BlameIncompleteReason::OutputByteLimitReached]
    );
    let tiny = pinned_file_blame(
        repo,
        commit,
        BLAME_PATH,
        1,
        6,
        FileBlameOptions {
            max_output_bytes: 1,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!tiny.complete);
    assert!(tiny.truncated);
    assert!(tiny.lines.is_empty());
    assert_eq!(
        tiny.incomplete_reasons,
        vec![BlameIncompleteReason::OutputByteLimitReached]
    );
}

fn raw_git_blame_stdout(repo: &Path, args: &[&str]) -> Vec<u8> {
    let mut command = Command::new("git");
    command
        .current_dir(repo)
        .args(["--no-optional-locks", "--literal-pathspecs"])
        .args(args);
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

#[test]
fn output_byte_cap_boundaries_only_return_records_ended_by_lf() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    write(&repo, "a.c", "one\ntwo\n");
    let commit = commit_all(&repo, "initial");
    let raw = raw_git_blame_stdout(
        &repo,
        &[
            "blame",
            "--line-porcelain",
            "-L",
            "1,2",
            &commit,
            "--",
            "a.c",
        ],
    );
    let tab_offset = raw
        .iter()
        .position(|byte| *byte == b'\t')
        .expect("first content tab");
    let first_record_end = raw[tab_offset..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map(|offset| tab_offset + offset + 1)
        .expect("first content newline");
    assert!(
        first_record_end < raw.len(),
        "fixture must have a second record"
    );
    let oracle = oracle_blame(&repo, &commit, "a.c", 1, 2);
    let cases = [
        (tab_offset, 0usize, "before tab"),
        (tab_offset + 1, 0, "tab only"),
        (first_record_end - 1, 0, "missing final LF"),
        (first_record_end, 1, "exact record LF"),
    ];
    for (cap, expected_lines, label) in cases {
        let result = pinned_file_blame(
            &repo,
            &commit,
            "a.c",
            1,
            2,
            FileBlameOptions {
                max_output_bytes: cap,
                ..Default::default()
            },
        )
        .unwrap_or_else(|error| panic!("{label} cap={cap}: unexpected error {error:?}"));
        assert!(!result.complete, "{label} cap={cap} must not be complete");
        assert!(result.truncated, "{label} cap={cap} must be truncated");
        assert_eq!(
            result.incomplete_reasons,
            vec![BlameIncompleteReason::OutputByteLimitReached],
            "{label}"
        );
        assert_eq!(result.output_bytes, cap, "{label}");
        assert_eq!(
            result.lines.len(),
            expected_lines,
            "{label} cap={cap} returned incomplete porcelain: {:?}",
            result.lines
        );
        if expected_lines == 1 {
            assert_eq!(result.lines, vec![oracle.lines[0].clone()]);
        }
    }
}

#[test]
fn effective_blame_config_is_rejected_and_worktree_ignore_file_states_do_not_drift() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    write(&repo, "a.c", "one\ntwo\n");
    let commit_a = commit_all(&repo, "A");
    write(&repo, "a.c", "one\ntwo B\n");
    let commit_b = commit_all(&repo, "B");
    assert_ne!(commit_a, commit_b);

    // Control: normal pinned blame attributes line 2 to B.
    let normal =
        pinned_file_blame(&repo, &commit_b, "a.c", 1, 2, FileBlameOptions::default()).unwrap();
    assert!(normal.complete);
    assert_eq!(normal.lines[1].commit, commit_b);

    // Configure a worktree-resolved ignore file and check all three states:
    // empty file, file containing B (would change attribution), missing file
    // (would make raw git blame fail). Detection must reject before running
    // blame so same-pin results never drift and missing file is not GitCommand.
    let ignore_rel = "worktree-ignore-revs.txt";
    git(&repo, &["config", "blame.ignoreRevsFile", ignore_rel]);
    fs::write(repo.join(ignore_rel), "").unwrap();
    let empty_error =
        pinned_file_blame(&repo, &commit_b, "a.c", 1, 2, FileBlameOptions::default()).unwrap_err();
    fs::write(repo.join(ignore_rel), format!("{commit_b}\n")).unwrap();
    let filled_error =
        pinned_file_blame(&repo, &commit_b, "a.c", 1, 2, FileBlameOptions::default()).unwrap_err();
    fs::remove_file(repo.join(ignore_rel)).unwrap();
    let missing_error =
        pinned_file_blame(&repo, &commit_b, "a.c", 1, 2, FileBlameOptions::default()).unwrap_err();
    for error in [&empty_error, &filled_error, &missing_error] {
        match error {
            BlameError::UnsupportedConfiguration { key, .. } => {
                assert!(
                    key.to_ascii_lowercase().contains("blame.ignorerevsfile"),
                    "unexpected config key: {key:?}"
                );
            }
            other => panic!("expected typed UnsupportedConfiguration, got {other:?}"),
        }
    }
    git(&repo, &["config", "--unset", "blame.ignoreRevsFile"]);

    // Other attribution/output-changing blame.* config keys are rejected too.
    for (key, value) in [
        ("blame.showRoot", "true"),
        ("blame.blankBoundary", "true"),
        ("blame.markUnblamableLines", "true"),
        ("blame.markIgnoredLines", "true"),
        ("blame.date", "short"),
        ("blame.coloring", "always"),
        ("blame.showEmail", "true"),
    ] {
        git(&repo, &["config", key, value]);
        let error = pinned_file_blame(&repo, &commit_b, "a.c", 1, 2, FileBlameOptions::default())
            .unwrap_err();
        match error {
            BlameError::UnsupportedConfiguration { key: reported, .. } => {
                assert!(
                    reported.to_ascii_lowercase().contains("blame."),
                    "unexpected reported key for {key}: {reported:?}"
                );
            }
            other => panic!("expected unsupported config for {key}, got {other:?}"),
        }
        git(&repo, &["config", "--unset", key]);
    }

    // Removing the config restores normal pinned attribution.
    let restored =
        pinned_file_blame(&repo, &commit_b, "a.c", 1, 2, FileBlameOptions::default()).unwrap();
    assert!(restored.complete);
    assert_eq!(restored.lines[1].commit, commit_b);
}

#[test]
fn shallow_is_explicit_incomplete_and_partial_or_non_git_are_rejected_without_writes() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let index = tmp.path().join("index");
    init_repo(&repo);
    write(&repo, "keep.c", "one\ntwo\nthree\n");
    let c1 = commit_all(&repo, "add keep.c");
    write(&repo, "keep.c", "one\ntwo changed\nthree\n");
    let c2 = commit_all(&repo, "edit keep.c");
    write(&repo, "other.c", "other\n");
    let c3 = commit_all(&repo, "edit other.c");
    assert_ne!(c1, c2);
    assert_ne!(c2, c3);
    let manifest = build_manifest(&repo, &index);

    let normal = pinned_file_blame_for_snapshot(
        &repo,
        &manifest,
        "keep.c",
        1,
        3,
        FileBlameOptions::default(),
    )
    .unwrap();
    assert!(normal.complete);
    assert!(!normal.shallow);
    assert_eq!(normal.lines.len(), 3);

    // Shallow boundary hides earlier ancestry: explicit incomplete, never complete.
    fs::write(repo.join(".git").join("shallow"), format!("{c3}\n")).unwrap();
    assert_eq!(
        git(&repo, &["rev-parse", "--is-shallow-repository"]),
        "true"
    );
    let shallow =
        pinned_file_blame(&repo, &c3, "keep.c", 1, 3, FileBlameOptions::default()).unwrap();
    assert!(shallow.shallow);
    assert!(!shallow.complete);
    assert!(!shallow.truncated);
    assert_eq!(
        shallow.incomplete_reasons,
        vec![BlameIncompleteReason::ShallowRepository]
    );
    assert_eq!(shallow.lines.len(), 3);
    assert!(shallow.lines.iter().all(|line| line.commit == c3));

    // Partial/promisor repository signals are rejected explicitly; explicit
    // false promisor remains allowed (Git boolean semantics).
    let partial_repo = tmp.path().join("partial-signal");
    init_repo(&partial_repo);
    write(&partial_repo, "a.c", "a\nb\n");
    let partial_commit = commit_all(&partial_repo, "initial");
    git(
        &partial_repo,
        &["config", "remote.origin.promisor", "false"],
    );
    let allowed = pinned_file_blame(
        &partial_repo,
        &partial_commit,
        "a.c",
        1,
        2,
        FileBlameOptions::default(),
    )
    .unwrap();
    assert!(allowed.complete);
    git(&partial_repo, &["config", "remote.origin.promisor", "true"]);
    let before = tree_snapshot(&partial_repo);
    let error = pinned_file_blame(
        &partial_repo,
        &partial_commit,
        "a.c",
        1,
        2,
        FileBlameOptions::default(),
    )
    .unwrap_err();
    assert!(
        matches!(error, BlameError::History(HistoryError::UnsupportedRepository { ref reason }) if reason.contains("promisor")),
        "expected promisor rejection, got {error:?}"
    );
    assert_eq!(tree_snapshot(&partial_repo), before);
    git(
        &partial_repo,
        &["config", "--unset", "remote.origin.promisor"],
    );
    git(
        &partial_repo,
        &["config", "extensions.partialClone", "origin"],
    );
    let error = pinned_file_blame(
        &partial_repo,
        &partial_commit,
        "a.c",
        1,
        2,
        FileBlameOptions::default(),
    )
    .unwrap_err();
    assert!(
        matches!(error, BlameError::History(HistoryError::UnsupportedRepository { ref reason }) if reason.contains("partialClone")),
        "expected partialClone rejection, got {error:?}"
    );

    // Missing tree object at the recorded commit fails closed as typed MissingObject.
    let missing_repo = tmp.path().join("missing-object");
    init_repo(&missing_repo);
    write(&missing_repo, "a.c", "a\nb\n");
    let missing_commit = commit_all(&missing_repo, "initial");
    let tree_oid = git(
        &missing_repo,
        &["rev-parse", &format!("{missing_commit}^{{tree}}")],
    );
    let object_path = missing_repo
        .join(".git")
        .join("objects")
        .join(&tree_oid[..2])
        .join(&tree_oid[2..]);
    fs::remove_file(object_path).unwrap();
    let error = pinned_file_blame(
        &missing_repo,
        &missing_commit,
        "a.c",
        1,
        1,
        FileBlameOptions::default(),
    )
    .unwrap_err();
    assert!(
        matches!(
            error,
            BlameError::History(HistoryError::MissingObject { .. })
        ),
        "expected MissingObject, got {error:?}"
    );

    // Non-Git directory is an explicit error.
    let not_git = tmp.path().join("not-git");
    fs::create_dir_all(&not_git).unwrap();
    let error = pinned_file_blame(
        &not_git,
        &partial_commit,
        "a.c",
        1,
        1,
        FileBlameOptions::default(),
    )
    .unwrap_err();
    assert!(
        matches!(
            error,
            BlameError::History(HistoryError::NotGitRepository { .. })
        ),
        "expected NotGitRepository, got {error:?}"
    );
}
