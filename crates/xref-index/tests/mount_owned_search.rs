//! Fixed-snapshot mount-owned full-text search (#272).
//!
//! Real `.repo` multi-mount Git fixtures: duplicate project names across
//! mounts, parent/child nested mounts, same-prefix siblings, a non-Git adjacent
//! mount, Unicode/space/`+`/`%` mount names, fixed commit SHAs, A/B pinned
//! generations, and an independent raw-Git/whole-file matcher oracle.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use regex::RegexBuilder;
use serde_json::Value;
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{
    MountOwnedSearchError, SearchDeadlineExceeded, SearchHit, SearchOutcome, SearchReadBudget,
    SearchReadBudgetError, Searcher,
};
use xref_search::parse_query;

const MOUNT_PARENT: &str = "a";
const MOUNT_NESTED: &str = "a/tools";
const MOUNT_SIBLING: &str = "a2";
const MOUNT_OTHER: &str = "b";
const MOUNT_NO_GIT: &str = "vendor dir+50% 空格";
const MOUNT_UNICODE: &str = "z target+100% 中文 空格";
const ALL_MOUNTS: [&str; 6] = [
    MOUNT_PARENT,
    MOUNT_NESTED,
    MOUNT_SIBLING,
    MOUNT_OTHER,
    MOUNT_NO_GIT,
    MOUNT_UNICODE,
];

// Fixed deterministic fixture SHAs (see fixture setup below: fixed identities,
// timestamps, branch names, LF contents and `core.autocrlf=false`).
const PARENT_INITIAL_SHA: &str = "1808a379f83aa54ce411843797f63b64ee16eaff";
const PARENT_A_SHA: &str = "44cf543983cafb5a5b39803cec0ed9cfed1960cc";
const NESTED_A_SHA: &str = "1e06ce55661e28ed97c0f83699ceac2809bbefbf";
const SIBLING_A_SHA: &str = "12310103b7392a53153b1a3ef0194dc6d857516e";
const OTHER_A_SHA: &str = "110a76d9d3642f4515f68f8045d7b6e1460423b8";
const TARGET_A_SHA: &str = "d98448f53af6c84899bd9db85df9605653c48eda";
const TARGET_B_SHA: &str = "f785739fb11ba282b7c3c7f454c4ece65af3504d";

const A_SAME: &str = "int mount_a(void) { return 11; } /* shared_needle */\nint mount_a_two(void) { return 12; } /* shared_needle */\nint mount_a_three(void) { return 13; } /* shared_needle */\nint mount_a_four(void) { return 14; } /* shared_needle */\n";
const A_TOOLS2: &str = "int mount_a_tools2(void) { return 15; } /* shared_needle */\n";
const NESTED_SAME: &str = "int mount_nested(void) { return 21; } /* shared_needle */\n";
const SIBLING_SAME: &str = "int mount_a2(void) { return 31; } /* shared_needle */\n";
const OTHER_SAME: &str = "int mount_b(void) { return 41; } /* shared_needle */\n";
const NOGIT_SAME: &str = "int mount_nogit(void) { return 51; } /* shared_needle */\n";
const NOGIT_LEAK: &str = "int mount_nogit_leak(void) { return 52; } /* shared_needle */\n";
const LOOSE_SAME: &str = "int loose(void) { return 61; } /* shared_needle */\n";
const TARGET_A_SAME: &str = "/* TARGET_A_MARKER shared_needle_alpha 1 */\nint target_a_one(void) { return 101; } /* shared_needle_beta 2 */\nint target_a_two(void) { return 102; } /* shared_needle_alpha 3 shared_needle_beta 4 */\nint target_a_three(void) { return 103; } /* shared_needle_gamma 5 */\nint target_a_four(void) { return 104; } /* shared_needle_omega 6 */\n";
const TARGET_A_SECOND: &str =
    "int target_second(void) { return 201; } /* shared_needle_second 7 */\n";
const TARGET_B_SAME: &str = "/* TARGET_B_MARKER shared_needle_delta 7 */\nint target_b_one(void) { return 301; } /* shared_needle_epsilon 8 */\n";
const TARGET_B_ONLY: &str = "int target_b_only(void) { return 302; } /* shared_needle_zeta 9 */\n";

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn git_output(root: &Path, args: &[&str]) -> Vec<u8> {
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

fn git(root: &Path, args: &[&str]) -> String {
    String::from_utf8_lossy(&git_output(root, args))
        .trim()
        .to_string()
}

fn git_with_env(root: &Path, args: &[&str], env: &[(&str, &str)]) -> String {
    let mut command = Command::new("git");
    command.current_dir(root).args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} failed to start: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn commit_all(root: &Path, message: &str, timestamp: u64) -> String {
    git(root, &["add", "-A"]);
    let date = format!("{timestamp} +0000");
    git_with_env(
        root,
        &["commit", "-q", "-m", message],
        &[("GIT_AUTHOR_DATE", &date), ("GIT_COMMITTER_DATE", &date)],
    );
    git(root, &["rev-parse", "HEAD"])
}

fn init_git_mount(
    root: &Path,
    mount: &str,
    branch: &str,
    timestamp: u64,
    files: &[(&str, &str)],
    message: &str,
) -> String {
    let mount_dir = root.join(mount);
    fs::create_dir_all(&mount_dir).unwrap();
    for (rel, content) in files {
        write(&mount_dir, rel, content);
    }
    git(&mount_dir, &["init", "-q"]);
    git(
        &mount_dir,
        &["config", "user.email", "mount-search@example.test"],
    );
    git(&mount_dir, &["config", "user.name", "Mount Search Test"]);
    git(&mount_dir, &["config", "core.autocrlf", "false"]);
    git(&mount_dir, &["config", "commit.gpgsign", "false"]);
    git(
        &mount_dir,
        &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
    );
    git(&mount_dir, &["add", "."]);
    commit_all(&mount_dir, message, timestamp)
}

fn manifest_xml() -> String {
    let mut xml = String::from("<manifest>\n");
    for mount in ALL_MOUNTS {
        xml.push_str(&format!(
            "  <project name=\"shared/project\" path=\"{mount}\" revision=\"declared/{mount}\"/>\n"
        ));
    }
    xml.push_str("</manifest>\n");
    xml
}

struct Fixture {
    base: tempfile::TempDir,
    root: PathBuf,
    idx: PathBuf,
    generation_a: String,
    generation_b: Option<String>,
    commits_a: BTreeMap<&'static str, String>,
    commits_b: BTreeMap<&'static str, String>,
}

impl Fixture {
    fn mount_dir(&self, mount: &str) -> PathBuf {
        self.root.join(mount)
    }

    fn searcher(&self) -> Searcher {
        Searcher::open(&self.root, &self.idx).unwrap()
    }

    fn searcher_a(&self) -> Searcher {
        Searcher::open_generation(&self.root, &self.idx, &self.generation_a).unwrap()
    }

    fn searcher_b(&self) -> Searcher {
        let generation_b = self
            .generation_b
            .as_deref()
            .expect("B generation must be built first");
        Searcher::open_generation(&self.root, &self.idx, generation_b).unwrap()
    }

    fn advance_target_to_b(&mut self) -> String {
        let target = self.mount_dir(MOUNT_UNICODE);
        write(&target, "src/same.c", TARGET_B_SAME);
        write(&target, "src/b_only.c", TARGET_B_ONLY);
        let commit_b = commit_all(&target, "target B", 1700000300);
        self.commits_b.insert(MOUNT_UNICODE, commit_b.clone());
        let mut opts = IndexOptions::new(&self.root, &self.idx);
        opts.selected_mounts = None;
        let report = build_index(&opts).unwrap();
        assert!(!report.noop, "changed mount content/HEAD must publish B");
        assert_ne!(report.generation, self.generation_a);
        self.generation_b = Some(report.generation.clone());
        commit_b
    }
}

fn fixture() -> Fixture {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("workspace");
    let idx = base.path().join("index");
    fs::create_dir_all(&root).unwrap();
    write(&root, ".repo/manifest.xml", &manifest_xml());

    // Parent mount `a` is initialized first, then nested `a/tools`; the nested
    // repository is recorded as a gitlink so the parent stays clean.
    let parent_dir = root.join(MOUNT_PARENT);
    let parent_initial = init_git_mount(
        &root,
        MOUNT_PARENT,
        "actual-a",
        1700000100,
        &[
            ("src/same.c", A_SAME),
            ("tools2/sibling_prefix.c", A_TOOLS2),
        ],
        "parent initial",
    );
    assert_eq!(parent_initial, PARENT_INITIAL_SHA);
    let nested_a = init_git_mount(
        &root,
        MOUNT_NESTED,
        "actual-tools",
        1700000101,
        &[("src/same.c", NESTED_SAME)],
        "nested initial",
    );
    assert_eq!(nested_a, NESTED_A_SHA);
    git(&parent_dir, &["add", "tools"]);
    let parent_a = commit_all(&parent_dir, "record nested tools gitlink", 1700000102);
    assert_eq!(parent_a, PARENT_A_SHA);
    assert!(
        git(&parent_dir, &["status", "--porcelain"]).is_empty(),
        "parent mount must be clean after recording nested gitlink"
    );

    let sibling_a = init_git_mount(
        &root,
        MOUNT_SIBLING,
        "actual-a2",
        1700000103,
        &[("src/same.c", SIBLING_SAME)],
        "sibling initial",
    );
    assert_eq!(sibling_a, SIBLING_A_SHA);
    let other_a = init_git_mount(
        &root,
        MOUNT_OTHER,
        "actual-b",
        1700000104,
        &[("src/same.c", OTHER_SAME)],
        "other initial",
    );
    assert_eq!(other_a, OTHER_A_SHA);
    let target_a = init_git_mount(
        &root,
        MOUNT_UNICODE,
        "actual-target",
        1700000105,
        &[
            ("src/same.c", TARGET_A_SAME),
            ("src/second.c", TARGET_A_SECOND),
        ],
        "target initial",
    );
    assert_eq!(target_a, TARGET_A_SHA);

    // Non-Git adjacent mount plus an unowned same-prefix sibling (`...空格2`)
    // that must not be attributed to the non-Git mount.
    write(&root, &format!("{MOUNT_NO_GIT}/src/same.c"), NOGIT_SAME);
    write(&root, &format!("{MOUNT_NO_GIT}2/leak.c"), NOGIT_LEAK);
    write(&root, "loose.c", LOOSE_SAME);

    let idx_path = idx.clone();
    let report = build_index(&IndexOptions::new(&root, &idx_path)).unwrap();
    assert!(!report.noop);
    assert_eq!(report.files, 10, "six mounts plus two unowned files");

    let mut commits_a = BTreeMap::new();
    commits_a.insert(MOUNT_PARENT, parent_a);
    commits_a.insert(MOUNT_NESTED, nested_a);
    commits_a.insert(MOUNT_SIBLING, sibling_a);
    commits_a.insert(MOUNT_OTHER, other_a);
    commits_a.insert(MOUNT_UNICODE, target_a.clone());

    let mut commits_b = BTreeMap::new();
    commits_b.insert(MOUNT_UNICODE, target_a);

    Fixture {
        base,
        root,
        idx,
        generation_a: report.generation,
        generation_b: None,
        commits_a,
        commits_b,
    }
}

fn manifest_for_generation(idx: &Path, generation: &str) -> Value {
    serde_json::from_slice(
        &fs::read(
            idx.join("generations")
                .join(generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap()
}

fn manifest_for(idx: &Path) -> (String, Value) {
    let generation = fs::read_to_string(idx.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let value = manifest_for_generation(idx, &generation);
    (generation, value)
}

fn repository_by_mount<'a>(manifest: &'a Value, mount: &str) -> &'a Value {
    manifest["workspace_repositories"]["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["mount"] == mount)
        .unwrap_or_else(|| panic!("missing mount {mount}"))
}

fn repository_mounts(manifest: &Value) -> Vec<&str> {
    manifest["workspace_repositories"]["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["mount"].as_str().unwrap())
        .collect()
}

fn git_blob(mount: &Path, commit: &str, rel: &str) -> String {
    let spec = format!("{commit}:{rel}");
    let bytes = git_output(mount, &["show", &spec]);
    String::from_utf8(bytes).expect("captured fixture blobs are UTF-8")
}

fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (index, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(index + 1);
        }
    }
    starts
}

fn oracle_snippet(line: &str, start: usize, end: usize) -> (String, Option<(u32, u32)>) {
    let text = line.trim_end();
    let start = start.min(text.len());
    let end = end.min(text.len());
    assert!(
        text.len() <= 200,
        "oracle fixture lines are short; got {} bytes",
        text.len()
    );
    let start_utf16 = text[..start].encode_utf16().count() as u32;
    let end_utf16 = text[..end].encode_utf16().count() as u32;
    (
        text.to_string(),
        (start_utf16 < end_utf16).then_some((start_utf16, end_utf16)),
    )
}

fn oracle_hits(files: &[(String, String)], regex: &str, case_insensitive: bool) -> Vec<SearchHit> {
    let re = RegexBuilder::new(regex)
        .case_insensitive(case_insensitive)
        .multi_line(true)
        .build()
        .unwrap();
    let mut ordered: Vec<(String, String)> = files.to_vec();
    ordered.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hits = Vec::new();
    let mut seen: HashSet<(String, u32, u32)> = HashSet::new();
    for (path, content) in ordered {
        let starts = line_starts(&content);
        for m in re.find_iter(&content) {
            let start = m.start();
            let line_idx = match starts.binary_search(&start) {
                Ok(index) => index,
                Err(index) => index.saturating_sub(1),
            };
            let line_no = line_idx as u32 + 1;
            let line_start = starts[line_idx];
            let line_end = starts.get(line_idx + 1).copied().unwrap_or(content.len());
            let line_text = content[line_start..line_end].trim_end_matches(['\n', '\r']);
            let col = (start - line_start) as u32 + 1;
            if !seen.insert((path.clone(), line_no, col)) {
                continue;
            }
            let match_end_in_line = m
                .end()
                .min(line_end)
                .saturating_sub(line_start)
                .min(line_text.len());
            let (text, highlight) =
                oracle_snippet(line_text, start - line_start, match_end_in_line);
            hits.push(SearchHit {
                path: path.clone(),
                line: line_no,
                col,
                start_byte: start as u32,
                end_byte: m.end() as u32,
                text,
                kind: "match".to_string(),
                highlight_start: highlight.map(|(start, _)| start),
                highlight_end: highlight.map(|(_, end)| end),
            });
        }
    }
    hits.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then(a.line.cmp(&b.line))
            .then(a.col.cmp(&b.col))
    });
    hits
}

fn assert_outcome_matches_oracle(outcome: &SearchOutcome, oracle: &[SearchHit], limit: usize) {
    let expected: Vec<SearchHit> = oracle.iter().take(limit).cloned().collect();
    assert_eq!(outcome.hits, expected, "exact hit order/fields");
    assert_eq!(
        outcome.truncated,
        oracle.len() > limit,
        "truncated must reflect only in-scope matches beyond the limit"
    );
    let matched_paths: HashSet<&str> = outcome.hits.iter().map(|h| h.path.as_str()).collect();
    assert_eq!(
        outcome.files_matched,
        matched_paths.len(),
        "files_matched must count verified files contributing to returned hits"
    );
}

fn owner_from_fixture_catalog(path: &str) -> Option<&'static str> {
    // Independent, deliberately simple segment-boundary oracle used only to
    // describe fixture ownership; not shared with production code.
    let mut mounts: Vec<&'static str> = ALL_MOUNTS.to_vec();
    mounts.sort_by_key(|mount| std::cmp::Reverse(mount.len()));
    mounts.into_iter().find(|mount| {
        path == *mount
            || path
                .strip_prefix(mount)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

fn assert_all_hits_owned_by(outcome: &SearchOutcome, mount: &str) {
    for hit in &outcome.hits {
        assert_eq!(
            owner_from_fixture_catalog(&hit.path),
            Some(mount),
            "hit leaked outside mount {mount:?}: {hit:?}"
        );
    }
}

#[test]
fn catalog_capture_selection_and_exact_selector_matrix() {
    let fx = fixture();
    let (generation, manifest) = manifest_for(&fx.idx);
    assert_eq!(generation, fx.generation_a);
    assert_eq!(repository_mounts(&manifest), ALL_MOUNTS.to_vec());
    assert!(manifest["workspace_repositories"]
        .get("selection")
        .is_none());
    for mount in ALL_MOUNTS {
        assert_eq!(
            repository_by_mount(&manifest, mount)["name"],
            "shared/project",
            "every mount keeps the same ambiguous project name"
        );
    }
    let expected_counts: BTreeMap<&str, u64> = [
        (MOUNT_PARENT, 2),
        (MOUNT_NESTED, 1),
        (MOUNT_SIBLING, 1),
        (MOUNT_OTHER, 1),
        (MOUNT_NO_GIT, 1),
        (MOUNT_UNICODE, 2),
    ]
    .into_iter()
    .collect();
    for (mount, count) in &expected_counts {
        assert_eq!(
            repository_by_mount(&manifest, mount)["files"],
            *count,
            "captured file ownership count for {mount:?}"
        );
    }
    for (mount, expected_sha) in [
        (MOUNT_PARENT, PARENT_A_SHA),
        (MOUNT_NESTED, NESTED_A_SHA),
        (MOUNT_SIBLING, SIBLING_A_SHA),
        (MOUNT_OTHER, OTHER_A_SHA),
        (MOUNT_UNICODE, TARGET_A_SHA),
    ] {
        assert_eq!(
            repository_by_mount(&manifest, mount)["source_revision"]["commit"],
            expected_sha,
            "fixed commit SHA for {mount:?}"
        );
        assert_eq!(fx.commits_a[mount], expected_sha);
    }
    assert_eq!(
        repository_by_mount(&manifest, MOUNT_NO_GIT)["source_revision"]["kind"],
        "directory"
    );

    let searcher = fx.searcher();
    assert_eq!(
        searcher.workspace_mount_file_counts().clone(),
        expected_counts
            .iter()
            .map(|(mount, count)| (mount.to_string(), *count))
            .collect()
    );

    let query = parse_query("case:yes shared_needle");
    // Empty and non-normalized selectors are typed invalid errors; no trim,
    // no normalization and no fallback to project names or the whole tree.
    assert_eq!(
        searcher.search_in_mount("", &query, 10).unwrap_err(),
        MountOwnedSearchError::EmptyMountSelector
    );
    for invalid in [
        "./a",
        "a/",
        "a//tools",
        "a/./tools",
        "a/../b",
        "/a",
        "a\\tools",
        "a:b",
        "a\0b",
        "a\u{0007}b",
    ] {
        match searcher.search_in_mount(invalid, &query, 10).unwrap_err() {
            MountOwnedSearchError::InvalidMountSelector { mount, reason } => {
                assert_eq!(mount, invalid);
                assert!(!reason.is_empty());
            }
            other => panic!("expected InvalidMountSelector for {invalid:?}, got {other:?}"),
        }
    }
    for unknown in [
        "shared/project",
        "a/extra",
        "a ",
        "A",
        "missing mount",
        "a/tools 中文",
    ] {
        match searcher.search_in_mount(unknown, &query, 10).unwrap_err() {
            MountOwnedSearchError::UnknownMount { mount } => assert_eq!(mount, unknown),
            other => panic!("expected UnknownMount for {unknown:?}, got {other:?}"),
        }
    }

    // Every mount is addressed by its exact literal identity; same project
    // name and same relative `src/same.c` never cross-contaminate.
    for (mount, expected_paths, expected_count) in [
        (
            MOUNT_PARENT,
            vec!["a/src/same.c", "a/tools2/sibling_prefix.c"],
            2,
        ),
        (MOUNT_NESTED, vec!["a/tools/src/same.c"], 1),
        (MOUNT_SIBLING, vec!["a2/src/same.c"], 1),
        (MOUNT_OTHER, vec!["b/src/same.c"], 1),
        (MOUNT_NO_GIT, vec!["vendor dir+50% 空格/src/same.c"], 1),
        (
            MOUNT_UNICODE,
            vec![
                "z target+100% 中文 空格/src/same.c",
                "z target+100% 中文 空格/src/second.c",
            ],
            2,
        ),
    ] {
        let outcome = searcher
            .search_in_mount(mount, &query, 100)
            .unwrap_or_else(|error| panic!("select mount {mount:?}: {error:?}"));
        assert_all_hits_owned_by(&outcome, mount);
        let mut paths: Vec<String> = outcome.hits.iter().map(|hit| hit.path.clone()).collect();
        paths.sort();
        paths.dedup();
        assert_eq!(
            paths,
            expected_paths
                .into_iter()
                .map(str::to_string)
                .collect::<Vec<_>>(),
            "mount {mount:?} paths"
        );
        assert_eq!(outcome.candidate_files, expected_count, "{mount:?}");
        assert_eq!(outcome.scanned_files, expected_count, "{mount:?}");
        assert_eq!(outcome.files_matched, expected_count, "{mount:?}");
        assert!(!outcome.full_scan, "literal trigram constraint {mount:?}");
        assert!(!outcome.truncated, "{mount:?}");
    }

    // Explicit capture selection: only selected mounts exist in the fixed
    // subset generation; unselected-but-otherwise-valid mounts fail closed.
    let subset_idx = fx.base.path().join("index-subset");
    let mut opts = IndexOptions::new(&fx.root, &subset_idx);
    opts.selected_mounts = Some(vec![MOUNT_UNICODE.to_string(), MOUNT_NESTED.to_string()]);
    let report = build_index(&opts).unwrap();
    assert_eq!(report.files, 3);
    let selection = report.selection.as_ref().unwrap();
    assert_eq!(
        selection["selected_mounts"],
        serde_json::json!([MOUNT_NESTED, MOUNT_UNICODE])
    );
    assert_eq!(selection["captured_files"], 3);
    let (_, subset_manifest) = manifest_for(&subset_idx);
    assert_eq!(
        repository_mounts(&subset_manifest),
        vec![MOUNT_NESTED, MOUNT_UNICODE]
    );
    assert_eq!(
        subset_manifest["workspace_repositories"]["selection"],
        *selection
    );
    let subset_searcher = Searcher::open(&fx.root, &subset_idx).unwrap();
    let nested = subset_searcher
        .search_in_mount(MOUNT_NESTED, &query, 10)
        .unwrap();
    assert_all_hits_owned_by(&nested, MOUNT_NESTED);
    assert_eq!(nested.hits.len(), 1);
    assert_eq!(nested.hits[0].path, "a/tools/src/same.c");
    let target = subset_searcher
        .search_in_mount(MOUNT_UNICODE, &query, 10)
        .unwrap();
    assert_all_hits_owned_by(&target, MOUNT_UNICODE);
    assert_eq!(target.candidate_files, 2);
    assert_eq!(target.scanned_files, 2);
    assert_eq!(target.files_matched, 2);
    assert_eq!(target.hits.len(), 7);
    for unselected in [
        MOUNT_PARENT,
        MOUNT_SIBLING,
        MOUNT_OTHER,
        MOUNT_NO_GIT,
        "shared/project",
    ] {
        match subset_searcher
            .search_in_mount(unselected, &query, 10)
            .unwrap_err()
        {
            MountOwnedSearchError::MountNotInCapturedSelection { mount } => {
                assert_eq!(mount, unselected)
            }
            other => {
                panic!("expected MountNotInCapturedSelection for {unselected:?}, got {other:?}")
            }
        }
    }
    assert_eq!(
        subset_searcher.search_in_mount("", &query, 10).unwrap_err(),
        MountOwnedSearchError::EmptyMountSelector
    );
}

#[test]
fn mount_scope_limits_before_global_topk_and_preserves_query_semantics() {
    let fx = fixture();
    let searcher = fx.searcher();
    let query = parse_query("case:yes shared_needle");

    // Negative control: global top-3 hits are all in another mount (path
    // order), and truncation comes from the global candidate stream.
    let global = searcher.search(&query, 3).unwrap();
    assert_eq!(global.hits.len(), 3);
    assert!(global.truncated);
    assert_eq!(global.candidate_files, 10);
    assert_eq!(global.scanned_files, 1);
    assert_eq!(global.files_matched, 1);
    assert!(global.hits.iter().all(|hit| hit.path == "a/src/same.c"));

    // Scoped target still returns its own true first K hits and truncation
    // based only on in-scope matches, proving filtering happens before the
    // global limit/cap/truncation.
    let all_target = oracle_hits(
        &[
            (
                "z target+100% 中文 空格/src/same.c".to_string(),
                TARGET_A_SAME.to_string(),
            ),
            (
                "z target+100% 中文 空格/src/second.c".to_string(),
                TARGET_A_SECOND.to_string(),
            ),
        ],
        "shared_needle",
        false,
    );
    assert_eq!(all_target.len(), 7);
    let scoped_k = searcher.search_in_mount(MOUNT_UNICODE, &query, 3).unwrap();
    assert_all_hits_owned_by(&scoped_k, MOUNT_UNICODE);
    assert_outcome_matches_oracle(&scoped_k, &all_target, 3);
    assert_eq!(scoped_k.hits.len(), 3);
    assert_eq!(scoped_k.candidate_files, 2);
    assert_eq!(scoped_k.scanned_files, 1);
    assert_eq!(scoped_k.files_matched, 1);
    assert!(scoped_k.truncated);
    assert!(!scoped_k.full_scan);

    // Scoped limit above total hits: all target hits, no truncation; counts
    // refer only to the selected mount.
    let scoped_all = searcher
        .search_in_mount(MOUNT_UNICODE, &query, 100)
        .unwrap();
    assert_outcome_matches_oracle(&scoped_all, &all_target, 100);
    assert!(!scoped_all.truncated);
    assert_eq!(scoped_all.candidate_files, 2);
    assert_eq!(scoped_all.scanned_files, 2);
    assert_eq!(scoped_all.files_matched, 2);

    // No hit under a trigram constraint: zero candidates/scans and no leak.
    let no_hit = searcher
        .search_in_mount(
            MOUNT_UNICODE,
            &parse_query("case:yes no_such_needle_xyz"),
            10,
        )
        .unwrap();
    assert!(no_hit.hits.is_empty());
    assert_eq!(no_hit.candidate_files, 0);
    assert_eq!(no_hit.scanned_files, 0);
    assert_eq!(no_hit.files_matched, 0);
    assert!(!no_hit.full_scan);
    assert!(!no_hit.truncated);

    // Short unconstrained term: full scan is scoped to the mount-owned files
    // (candidate_files/scanned_files equal only the mount's files).
    let short_scan = searcher
        .search_in_mount(MOUNT_UNICODE, &parse_query("case:yes qz"), 10)
        .unwrap();
    assert!(short_scan.hits.is_empty());
    assert!(short_scan.full_scan);
    assert_eq!(short_scan.candidate_files, 2);
    assert_eq!(short_scan.scanned_files, 2);
    assert_eq!(short_scan.files_matched, 0);
    assert!(!short_scan.truncated);

    // Regex, case sensitivity and existing path/lang filters retain their
    // semantics inside the selected mount.
    let regex_oracle = oracle_hits(
        &[
            (
                "z target+100% 中文 空格/src/same.c".to_string(),
                TARGET_A_SAME.to_string(),
            ),
            (
                "z target+100% 中文 空格/src/second.c".to_string(),
                TARGET_A_SECOND.to_string(),
            ),
        ],
        "shared_needle_[a-z]+",
        false,
    );
    assert_eq!(regex_oracle.len(), 7);
    let regex = searcher
        .search_in_mount(
            MOUNT_UNICODE,
            &parse_query("case:yes /shared_needle_[a-z]+/"),
            100,
        )
        .unwrap();
    assert_outcome_matches_oracle(&regex, &regex_oracle, 100);
    assert_eq!(regex.candidate_files, 2);
    assert_eq!(regex.scanned_files, 2);
    assert_eq!(regex.files_matched, 2);

    let case_insensitive = searcher
        .search_in_mount(MOUNT_UNICODE, &parse_query("SHARED_NEEDLE"), 100)
        .unwrap();
    assert_outcome_matches_oracle(&case_insensitive, &all_target, 100);
    let case_sensitive_miss = searcher
        .search_in_mount(MOUNT_UNICODE, &parse_query("case:yes SHARED_NEEDLE"), 10)
        .unwrap();
    assert!(case_sensitive_miss.hits.is_empty());
    // The ASCII-folded trigram index yields both in-scope candidate files;
    // exact case-sensitive verification then rejects them honestly.
    assert_eq!(case_sensitive_miss.candidate_files, 2);
    assert_eq!(case_sensitive_miss.scanned_files, 2);
    assert_eq!(case_sensitive_miss.files_matched, 0);
    assert!(!case_sensitive_miss.truncated);

    let second_oracle = oracle_hits(
        &[(
            "z target+100% 中文 空格/src/second.c".to_string(),
            TARGET_A_SECOND.to_string(),
        )],
        "shared_needle",
        false,
    );
    let path_filtered = searcher
        .search_in_mount(
            MOUNT_UNICODE,
            &parse_query("case:yes shared_needle path:second"),
            100,
        )
        .unwrap();
    assert_outcome_matches_oracle(&path_filtered, &second_oracle, 100);
    assert_eq!(path_filtered.candidate_files, 2);
    assert_eq!(path_filtered.scanned_files, 1);
    assert_eq!(path_filtered.files_matched, 1);

    let lang_filtered = searcher
        .search_in_mount(
            MOUNT_UNICODE,
            &parse_query("case:yes shared_needle lang:c path:second"),
            100,
        )
        .unwrap();
    assert_outcome_matches_oracle(&lang_filtered, &second_oracle, 100);
    assert_eq!(lang_filtered.scanned_files, 1);
    let lang_miss = searcher
        .search_in_mount(
            MOUNT_UNICODE,
            &parse_query("case:yes shared_needle lang:rust"),
            100,
        )
        .unwrap();
    assert!(lang_miss.hits.is_empty());
    assert_eq!(lang_miss.candidate_files, 2);
    assert_eq!(lang_miss.scanned_files, 0);

    // Checkpoint helper and invalid-query typed errors keep existing query
    // error semantics inside the mount scope.
    let checkpointed = searcher
        .search_in_mount_with_checkpoint(MOUNT_UNICODE, &query, 100, &mut || false)
        .unwrap();
    assert_eq!(checkpointed, case_insensitive);
    match searcher
        .search_in_mount(MOUNT_UNICODE, &parse_query("case:yes /[unclosed/"), 10)
        .unwrap_err()
    {
        MountOwnedSearchError::Query(error) => {
            assert!(error.0.contains("unsupported regex"), "{error:?}")
        }
        other => panic!("expected typed query error, got {other:?}"),
    }

    // No selector behavior is unchanged, including repeated calls after
    // scoped queries (no hidden state/filter mutation).
    let after_scoped = searcher.search(&query, 3).unwrap();
    assert_eq!(after_scoped, global);
    let global_all = searcher.search(&query, 100).unwrap();
    assert_eq!(global_all.candidate_files, 10);
    assert_eq!(global_all.scanned_files, 10);
    assert_eq!(global_all.files_matched, 10);
    assert!(!global_all.truncated);
    assert_eq!(global_all.hits.len(), 18);
}

#[test]
fn fixed_ab_pins_and_raw_git_blob_oracle_per_generation() {
    let mut fx = fixture();
    let target_commit_a = fx.commits_a[MOUNT_UNICODE].clone();
    let old_a = fx.searcher_a();
    let query = parse_query("case:yes shared_needle");

    let commit_b = fx.advance_target_to_b();
    assert_eq!(
        fx.commits_a[MOUNT_UNICODE], TARGET_A_SHA,
        "old generation keeps A commit"
    );
    assert_eq!(commit_b, TARGET_B_SHA);
    assert_ne!(target_commit_a, commit_b);

    let gen_a = fx.generation_a.clone();
    let manifest_a = manifest_for_generation(&fx.idx, &gen_a);
    let gen_b = fx.generation_b.clone().unwrap();
    assert_ne!(gen_b, gen_a);
    let manifest_b = manifest_for_generation(&fx.idx, &gen_b);
    let (current, _) = manifest_for(&fx.idx);
    assert_eq!(current, gen_b);
    assert_eq!(
        repository_by_mount(&manifest_a, MOUNT_UNICODE)["source_revision"]["commit"],
        TARGET_A_SHA
    );
    assert_eq!(
        repository_by_mount(&manifest_b, MOUNT_UNICODE)["source_revision"]["commit"],
        TARGET_B_SHA
    );
    assert_eq!(repository_by_mount(&manifest_a, MOUNT_UNICODE)["files"], 2);
    assert_eq!(repository_by_mount(&manifest_b, MOUNT_UNICODE)["files"], 3);
    assert_eq!(
        repository_by_mount(&manifest_b, MOUNT_PARENT)["source_revision"]["commit"],
        PARENT_A_SHA
    );

    let target_dir = fx.mount_dir(MOUNT_UNICODE);
    let prefix = format!("{MOUNT_UNICODE}/");
    let oracle_a = oracle_hits(
        &[
            (
                format!("{prefix}src/same.c"),
                git_blob(&target_dir, TARGET_A_SHA, "src/same.c"),
            ),
            (
                format!("{prefix}src/second.c"),
                git_blob(&target_dir, TARGET_A_SHA, "src/second.c"),
            ),
        ],
        "shared_needle",
        false,
    );
    let oracle_b = oracle_hits(
        &[
            (
                format!("{prefix}src/same.c"),
                git_blob(&target_dir, TARGET_B_SHA, "src/same.c"),
            ),
            (
                format!("{prefix}src/second.c"),
                git_blob(&target_dir, TARGET_B_SHA, "src/second.c"),
            ),
            (
                format!("{prefix}src/b_only.c"),
                git_blob(&target_dir, TARGET_B_SHA, "src/b_only.c"),
            ),
        ],
        "shared_needle",
        false,
    );
    assert_eq!(oracle_a.len(), 7);
    assert_eq!(oracle_b.len(), 4);

    // Loading explicit fixed generations from the same index returns each
    // pin's own captured mount content (never the live worktree).
    let pinned_a = fx.searcher_a();
    let pinned_b = fx.searcher_b();
    for searcher in [&old_a, &pinned_a] {
        let outcome = searcher
            .search_in_mount(MOUNT_UNICODE, &query, 100)
            .unwrap();
        assert_all_hits_owned_by(&outcome, MOUNT_UNICODE);
        assert_outcome_matches_oracle(&outcome, &oracle_a, 100);
        assert_eq!(outcome.candidate_files, 2);
        assert_eq!(outcome.scanned_files, 2);
        assert_eq!(outcome.files_matched, 2);
        let truncated = searcher.search_in_mount(MOUNT_UNICODE, &query, 2).unwrap();
        assert_outcome_matches_oracle(&truncated, &oracle_a, 2);
        assert!(truncated.truncated);
    }
    let outcome_b = pinned_b
        .search_in_mount(MOUNT_UNICODE, &query, 100)
        .unwrap();
    assert_all_hits_owned_by(&outcome_b, MOUNT_UNICODE);
    assert_outcome_matches_oracle(&outcome_b, &oracle_b, 100);
    assert_eq!(outcome_b.candidate_files, 3);
    assert_eq!(outcome_b.scanned_files, 3);
    assert_eq!(outcome_b.files_matched, 3);

    // Other mounts are unchanged by the target change and stay exact.
    let parent = pinned_b.search_in_mount(MOUNT_PARENT, &query, 100).unwrap();
    assert_all_hits_owned_by(&parent, MOUNT_PARENT);
    assert_eq!(parent.candidate_files, 2);
    assert_eq!(parent.scanned_files, 2);
    assert_eq!(parent.files_matched, 2);
}

#[test]
fn search_in_mount_reads_only_loaded_snapshot_metadata_and_content() {
    let fx = fixture();
    let searcher = fx.searcher();
    let query = parse_query("case:yes shared_needle");
    let baseline = searcher
        .search_in_mount(MOUNT_UNICODE, &query, 100)
        .unwrap();
    let baseline_global = searcher.search(&query, 100).unwrap();

    // Move the entire live workspace (including all Git roots) away: the
    // fixed snapshot search must still work from the loaded index only, with
    // no source/Git/network access.
    let moved_root = fx.base.path().join("workspace-moved-away");
    fs::rename(&fx.root, &moved_root).unwrap();
    assert!(!fx.root.exists());
    let reopened = Searcher::open(&fx.root, &fx.idx).unwrap();
    let after = reopened
        .search_in_mount(MOUNT_UNICODE, &query, 100)
        .unwrap();
    assert_eq!(after, baseline);
    let after_global = reopened.search(&query, 100).unwrap();
    assert_eq!(after_global, baseline_global);
    let nested = reopened.search_in_mount(MOUNT_NESTED, &query, 10).unwrap();
    assert_all_hits_owned_by(&nested, MOUNT_NESTED);
    assert_eq!(nested.hits.len(), 1);
}

#[derive(Default)]
struct SpyBudget {
    before_lengths: Vec<u64>,
    after_bytes: Vec<u64>,
    reject_before: Option<usize>,
    reject_after: Option<usize>,
}

impl SearchReadBudget for SpyBudget {
    fn before_content_read(&mut self, content_length: u64) -> Result<(), SearchReadBudgetError> {
        let index = self.before_lengths.len();
        self.before_lengths.push(content_length);
        if self.reject_before == Some(index) {
            Err(SearchReadBudgetError::WorkLimit {
                used: self.after_bytes.iter().sum(),
            })
        } else {
            Ok(())
        }
    }

    fn after_content_read(&mut self, actual_bytes: u64) -> Result<(), SearchReadBudgetError> {
        self.after_bytes.push(actual_bytes);
        if self.reject_after == Some(self.after_bytes.len() - 1) {
            Err(SearchReadBudgetError::DeadlineExceeded)
        } else {
            Ok(())
        }
    }
}

#[test]
fn evaluator_resolved_scope_returns_canonical_mount_without_extra_work() {
    let fx = fixture();
    let searcher = fx.searcher();
    let query = parse_query("case:yes shared_needle");
    for mount in [MOUNT_UNICODE, MOUNT_NESTED, MOUNT_PARENT] {
        let mut scoped_budget = SpyBudget::default();
        let (outcome, resolved_mount) = searcher
            .search_in_mount_with_checkpoint_and_budget_and_scope(
                mount,
                &query,
                100,
                &mut || false,
                Some(&mut scoped_budget),
            )
            .unwrap();
        assert_eq!(resolved_mount, mount);
        let mut baseline_budget = SpyBudget::default();
        let baseline = searcher
            .search_in_mount_with_checkpoint_and_budget(
                mount,
                &query,
                100,
                &mut || false,
                Some(&mut baseline_budget),
            )
            .unwrap();
        assert_eq!(outcome, baseline, "{mount}");
        assert_eq!(
            scoped_budget.before_lengths, baseline_budget.before_lengths,
            "{mount}: content-read admission count/work must match"
        );
        assert_eq!(
            scoped_budget.after_bytes, baseline_budget.after_bytes,
            "{mount}: charged bytes/work must match"
        );
    }

    // Budget rejection and deadline errors keep the exact same error/work
    // behavior; returning the resolved scope string adds no read or scan.
    let mut reject_scoped = SpyBudget {
        reject_before: Some(0),
        ..Default::default()
    };
    let mut reject_baseline = SpyBudget {
        reject_before: Some(0),
        ..Default::default()
    };
    let scoped_error = searcher
        .search_in_mount_with_checkpoint_and_budget_and_scope(
            MOUNT_UNICODE,
            &query,
            100,
            &mut || false,
            Some(&mut reject_scoped),
        )
        .unwrap_err();
    let baseline_error = searcher
        .search_in_mount_with_checkpoint_and_budget(
            MOUNT_UNICODE,
            &query,
            100,
            &mut || false,
            Some(&mut reject_baseline),
        )
        .unwrap_err();
    assert_eq!(scoped_error, baseline_error);
    assert_eq!(reject_scoped.before_lengths, reject_baseline.before_lengths);
    assert_eq!(reject_scoped.after_bytes, reject_baseline.after_bytes);
    assert!(reject_scoped.after_bytes.is_empty());

    let mut untouched_scoped = SpyBudget::default();
    let mut untouched_baseline = SpyBudget::default();
    let scoped_deadline = searcher
        .search_in_mount_with_checkpoint_and_budget_and_scope(
            MOUNT_UNICODE,
            &query,
            100,
            &mut || true,
            Some(&mut untouched_scoped),
        )
        .unwrap_err();
    let baseline_deadline = searcher
        .search_in_mount_with_checkpoint_and_budget(
            MOUNT_UNICODE,
            &query,
            100,
            &mut || true,
            Some(&mut untouched_baseline),
        )
        .unwrap_err();
    assert_eq!(scoped_deadline, baseline_deadline);
    assert_eq!(
        untouched_scoped.before_lengths,
        untouched_baseline.before_lengths
    );
    assert_eq!(untouched_scoped.after_bytes, untouched_baseline.after_bytes);
    assert!(untouched_scoped.before_lengths.is_empty());
    assert!(untouched_scoped.after_bytes.is_empty());

    for bad in ["", "missing", "a/", "A"] {
        let err = searcher
            .search_in_mount_with_checkpoint_and_budget_and_scope(
                bad,
                &query,
                100,
                &mut || false,
                None,
            )
            .unwrap_err();
        assert_eq!(
            err,
            searcher
                .search_in_mount_with_checkpoint_and_budget(bad, &query, 100, &mut || false, None,)
                .unwrap_err()
        );
    }
}

#[test]
fn deadline_and_budget_only_expose_owned_candidates_and_reads() {
    let fx = fixture();
    let searcher = fx.searcher();
    let query = parse_query("case:yes shared_needle");
    let target_same = "z target+100% 中文 空格/src/same.c";
    let target_second = "z target+100% 中文 空格/src/second.c";
    let owned_lengths = vec![TARGET_A_SAME.len() as u64, TARGET_A_SECOND.len() as u64];
    assert_ne!(
        TARGET_A_SAME.len(),
        A_SAME.len(),
        "fixture budget lengths distinguish target from other mounts"
    );

    // Successful budgeted scoped search charges exactly the two owned files,
    // in deterministic path order; no other mount content is admitted.
    let mut spy = SpyBudget::default();
    let outcome = searcher
        .search_in_mount_with_checkpoint_and_budget(
            MOUNT_UNICODE,
            &query,
            100,
            &mut || false,
            Some(&mut spy),
        )
        .unwrap();
    assert_eq!(outcome.candidate_files, 2);
    assert_eq!(outcome.scanned_files, 2);
    assert_eq!(outcome.files_matched, 2);
    assert_eq!(spy.before_lengths, owned_lengths);
    assert_eq!(spy.after_bytes, owned_lengths);
    let expected_target_bytes = owned_lengths.iter().sum::<u64>();
    assert_eq!(spy.after_bytes.iter().sum::<u64>(), expected_target_bytes);
    assert!(outcome
        .hits
        .iter()
        .all(|hit| hit.path == target_same || hit.path == target_second));

    // Budget rejection before the first content read: only the first owned
    // candidate is offered; zero non-owned bytes are read/charged.
    let mut reject_first = SpyBudget {
        reject_before: Some(0),
        ..Default::default()
    };
    let err = searcher
        .search_in_mount_with_checkpoint_and_budget(
            MOUNT_UNICODE,
            &query,
            100,
            &mut || false,
            Some(&mut reject_first),
        )
        .unwrap_err();
    assert_eq!(
        err,
        MountOwnedSearchError::ReadBudget(SearchReadBudgetError::WorkLimit { used: 0 })
    );
    assert_eq!(reject_first.before_lengths, vec![owned_lengths[0]]);
    assert!(reject_first.after_bytes.is_empty());

    // Rejection after the first actual read stops immediately; no second or
    // foreign read happens.
    let mut reject_after = SpyBudget {
        reject_after: Some(0),
        ..Default::default()
    };
    let err = searcher
        .search_in_mount_with_checkpoint_and_budget(
            MOUNT_UNICODE,
            &query,
            100,
            &mut || false,
            Some(&mut reject_after),
        )
        .unwrap_err();
    assert_eq!(
        err,
        MountOwnedSearchError::ReadBudget(SearchReadBudgetError::DeadlineExceeded)
    );
    assert_eq!(reject_after.before_lengths, vec![owned_lengths[0]]);
    assert_eq!(reject_after.after_bytes, vec![owned_lengths[0]]);

    // Real expired deadline fails at the first checkpoint with scoped
    // candidate counts and zero content reads/budget calls.
    let mut untouched = SpyBudget::default();
    let err = searcher
        .search_in_mount_with_checkpoint_and_budget(
            MOUNT_UNICODE,
            &query,
            100,
            &mut || true,
            Some(&mut untouched),
        )
        .unwrap_err();
    assert_eq!(
        err,
        MountOwnedSearchError::DeadlineExceeded(SearchDeadlineExceeded {
            scanned_files: 0,
            candidate_files: 2,
        })
    );
    assert!(untouched.before_lengths.is_empty());
    assert!(untouched.after_bytes.is_empty());
    let expired = Instant::now() - Duration::from_millis(1);
    let err = searcher
        .search_in_mount_with_deadline(MOUNT_UNICODE, &query, 100, Some(expired))
        .unwrap_err();
    assert_eq!(
        err,
        MountOwnedSearchError::DeadlineExceeded(SearchDeadlineExceeded {
            scanned_files: 0,
            candidate_files: 2,
        })
    );

    // Cooperative checkpoint mid-scan stops with honest scoped counts and
    // has charged only owned content bytes.
    let mut checks = 0usize;
    let mut mid_spy = SpyBudget::default();
    let err = searcher
        .search_in_mount_with_checkpoint_and_budget(
            MOUNT_UNICODE,
            &query,
            100,
            &mut || {
                checks += 1;
                checks == 4
            },
            Some(&mut mid_spy),
        )
        .unwrap_err();
    let stopped = match err {
        MountOwnedSearchError::DeadlineExceeded(stopped) => stopped,
        other => panic!("expected typed deadline, got {other:?}"),
    };
    assert_eq!(stopped.candidate_files, 2);
    assert!(stopped.scanned_files >= 1 && stopped.scanned_files <= 2);
    assert!(
        mid_spy
            .before_lengths
            .iter()
            .all(|length| owned_lengths.contains(length)),
        "mid-scan deadline must only expose owned candidate lengths"
    );
    assert!(mid_spy.before_lengths.len() <= 2);

    // Phase metrics report scoped counters for constrained and full-scan
    // paths and expose no outside work.
    let (outcome, metrics) = searcher
        .search_in_mount_with_phase_metrics(MOUNT_UNICODE, &query, 100)
        .unwrap();
    assert_eq!(outcome.candidate_files, 2);
    assert_eq!(metrics.candidate_files, 2);
    assert_eq!(metrics.scanned_files, 2);
    assert_eq!(metrics.content_read_files, 2);
    assert_eq!(
        metrics.content_read_bytes,
        TARGET_A_SAME.len() + TARGET_A_SECOND.len()
    );
    assert_eq!(metrics.files_matched, 2);
    assert_eq!(metrics.hits_returned, 7);
    assert!(!metrics.full_scan);
    assert_eq!(metrics.candidate_order_rank_lookups, 2);
    assert_eq!(metrics.candidate_order_sorted_files, 2);

    let (full_outcome, full_metrics) = searcher
        .search_in_mount_with_phase_metrics(MOUNT_UNICODE, &parse_query("case:yes qz"), 10)
        .unwrap();
    assert!(full_outcome.hits.is_empty());
    assert!(full_outcome.full_scan);
    assert_eq!(full_outcome.candidate_files, 2);
    assert_eq!(full_metrics.candidate_files, 2);
    assert_eq!(full_metrics.scanned_files, 2);
    assert_eq!(full_metrics.content_read_files, 2);
    assert_eq!(
        full_metrics.content_read_bytes,
        TARGET_A_SAME.len() + TARGET_A_SECOND.len()
    );
    assert!(full_metrics.full_scan);
    assert!(full_metrics.candidate_order_full_scan_direct);
    assert_eq!(full_metrics.candidate_order_rank_lookups, 0);
    assert_eq!(full_metrics.candidate_order_sorted_files, 0);
}

fn open_with_mutated_manifest<F>(fx: &Fixture, mutate: F) -> Searcher
where
    F: FnOnce(&mut Value),
{
    let (generation, original) = manifest_for(&fx.idx);
    let path = fx
        .idx
        .join("generations")
        .join(&generation)
        .join("manifest.json");
    let mut mutated = original.clone();
    mutate(&mut mutated);
    fs::write(&path, serde_json::to_vec_pretty(&mutated).unwrap()).unwrap();
    let searcher = Searcher::open(&fx.root, &fx.idx).unwrap();
    fs::write(&path, serde_json::to_vec_pretty(&original).unwrap()).unwrap();
    searcher
}

#[test]
fn missing_legacy_or_unsupported_catalog_fails_closed_with_typed_errors() {
    let fx = fixture();
    let query = parse_query("case:yes shared_needle");

    // Plain single-repository workspace: no .repo manifest and no workspace
    // mount catalog -> typed unavailable error, never whole-tree fallback.
    let plain_root = fx.base.path().join("plain-root");
    let plain_idx = fx.base.path().join("plain-index");
    write(&plain_root, "src/main.c", "int plain(void) { return 1; }\n");
    build_index(&IndexOptions::new(&plain_root, &plain_idx)).unwrap();
    let plain = Searcher::open(&plain_root, &plain_idx).unwrap();
    assert_eq!(
        plain.search_in_mount("src", &query, 10).unwrap_err(),
        MountOwnedSearchError::WorkspaceMountCatalogUnavailable {
            reason: "generation manifest has no workspace_repositories provenance (legacy/single-repo/unknown workspace mount catalog)".to_string(),
        }
    );

    // Legacy manifest missing workspace_repositories: typed unavailable, even
    // though raw full-text search still works unchanged.
    let legacy = open_with_mutated_manifest(&fx, |manifest| {
        manifest
            .as_object_mut()
            .unwrap()
            .remove("workspace_repositories");
    });
    match legacy
        .search_in_mount(MOUNT_PARENT, &query, 10)
        .unwrap_err()
    {
        MountOwnedSearchError::WorkspaceMountCatalogUnavailable { reason } => {
            assert!(reason.contains("legacy"), "{reason}")
        }
        other => panic!("expected WorkspaceMountCatalogUnavailable, got {other:?}"),
    }
    assert_eq!(legacy.search(&query, 3).unwrap().hits.len(), 3);

    let expect_unsupported = |searcher: &Searcher, label: &str| match searcher
        .search_in_mount(MOUNT_PARENT, &query, 10)
        .unwrap_err()
    {
        MountOwnedSearchError::UnsupportedWorkspaceMountCatalog { reason } => {
            assert!(!reason.is_empty(), "{label}: empty reason")
        }
        other => panic!("{label}: expected UnsupportedWorkspaceMountCatalog, got {other:?}"),
    };

    type ManifestMutator = Box<dyn FnOnce(&mut Value)>;
    let mutated_cases: Vec<(&str, ManifestMutator)> = vec![
        (
            "schema_version",
            Box::new(|manifest| {
                manifest["workspace_repositories"]["schema_version"] = Value::from(2);
            }),
        ),
        (
            "kind",
            Box::new(|manifest| {
                manifest["workspace_repositories"]["kind"] = Value::from("wrong");
            }),
        ),
        (
            "mode",
            Box::new(|manifest| {
                manifest["workspace_repositories"]["mode"] = Value::from("wrong");
            }),
        ),
        (
            "unsupported block field",
            Box::new(|manifest| {
                manifest["workspace_repositories"]["unexpected"] = Value::from(true);
            }),
        ),
        (
            "unsupported entry field",
            Box::new(|manifest| {
                manifest["workspace_repositories"]["repositories"][0]["extra"] = Value::from(1);
            }),
        ),
        (
            "non-normalized catalog mount",
            Box::new(|manifest| {
                manifest["workspace_repositories"]["repositories"][0]["mount"] = Value::from("a/");
            }),
        ),
        (
            "duplicate catalog mount",
            Box::new(|manifest| {
                manifest["workspace_repositories"]["repositories"][1]["mount"] = Value::from("a");
            }),
        ),
        (
            "mismatched mount file count",
            Box::new(|manifest| {
                manifest["workspace_repositories"]["repositories"][0]["files"] = Value::from(999);
            }),
        ),
        (
            "parent count includes nested files",
            Box::new(|manifest| {
                manifest["workspace_repositories"]["repositories"][0]["files"] = Value::from(3);
            }),
        ),
        (
            "malformed source_revision",
            Box::new(|manifest| {
                manifest["workspace_repositories"]["repositories"][0]["source_revision"]
                    ["status"] = Value::from("nonsense");
            }),
        ),
        (
            "malformed selection",
            Box::new(|manifest| {
                manifest["workspace_repositories"]["selection"] = serde_json::json!({
                    "schema_version": 1,
                    "kind": "openxref-manifest-mount-subset",
                    "mode": "explicit_mounts",
                    "selected_mounts": ["a"],
                    "captured_files": 2,
                });
            }),
        ),
    ];
    for (label, mutate) in mutated_cases {
        let searcher = open_with_mutated_manifest(&fx, mutate);
        expect_unsupported(&searcher, label);
    }

    // Malformed selection in an explicit-capture snapshot also fails closed
    // instead of falling back to the remaining repositories.
    let subset_idx = fx.base.path().join("index-bad-selection");
    let mut opts = IndexOptions::new(&fx.root, &subset_idx);
    opts.selected_mounts = Some(vec![MOUNT_NESTED.to_string()]);
    build_index(&opts).unwrap();
    let (generation, original) = manifest_for(&subset_idx);
    let path = subset_idx
        .join("generations")
        .join(&generation)
        .join("manifest.json");
    let mut mutated = original.clone();
    mutated["workspace_repositories"]["selection"]["selected_mounts"] =
        serde_json::json!([MOUNT_UNICODE]);
    fs::write(&path, serde_json::to_vec_pretty(&mutated).unwrap()).unwrap();
    let subset = Searcher::open(&fx.root, &subset_idx).unwrap();
    expect_unsupported(&subset, "subset selection mismatch");
}
