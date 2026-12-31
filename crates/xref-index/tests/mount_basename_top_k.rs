//! Fixed-snapshot mount-owned exact basename Top-K (#278).
//!
//! Real `.repo` multi-mount Git fixtures: duplicate project names across
//! mounts, parent/child/near sibling mounts, non-normalized NFC/NFD names,
//! spaces/`+`/`%`, special basenames, fixed A/B generations, `git ls-tree` raw
//! oracle, longest mount ownership, subset catalog and zero live-source reads.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::{
    BasenameMountQueryError, BasenameMountTopKPage, BasenameMountTopKWork, Searcher,
    DEFAULT_BASENAME_LIMIT, MAX_BASENAME_BYTES, MAX_BASENAME_LIMIT,
};

const MOUNT_PARENT: &str = "a";
const MOUNT_NESTED: &str = "a/tools";
const MOUNT_SIBLING: &str = "a2";
const MOUNT_NFC: &str = "z café+100% 空格";
const MOUNT_NFD: &str = "z cafe\u{0301}+50% 空格";
const ALL_MOUNTS: [&str; 5] = [
    MOUNT_PARENT,
    MOUNT_NESTED,
    MOUNT_SIBLING,
    MOUNT_NFD,
    MOUNT_NFC,
];

const PARENT_INITIAL_SHA: &str = "9d5970fd79219ff6514125beec72cabbaccdeec9";
const PARENT_A_SHA: &str = "704cd066fd10b569b16e93b3a75667843437289a";
const NESTED_A_SHA: &str = "edcb23064cb4bdce003813ee2744cc181f6a28fe";
const SIBLING_A_SHA: &str = "1afc5894f9c229dbf259ba3504eb7c054869484a";
const NFC_A_SHA: &str = "e4e3b01e047a02dec1a8c8c3d37ae34276134133";
const NFD_A_SHA: &str = "0c3605a0c56a84febf57ff2d3d8a16882b41b36a";
const NFC_B_SHA: &str = "2195519ccab24c70a403ab2294f439db464fc64e";

const CONTENT: &str = "int fixture(void) { return 1; }\n";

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

fn git_config_args() -> [&'static str; 10] {
    [
        "-c",
        "user.name=Mount Basename Test",
        "-c",
        "user.email=mount-basename@example.test",
        "-c",
        "core.autocrlf=false",
        "-c",
        "core.precomposeunicode=false",
        "-c",
        "commit.gpgsign=false",
    ]
}

fn git_add_all(root: &Path) {
    let mut args = git_config_args().to_vec();
    args.extend(["-c", "core.ignorecase=false", "add", "-A"]);
    git(root, &args);
}

fn commit_all(root: &Path, message: &str, timestamp: u64) -> String {
    git_add_all(root);
    let mut args = git_config_args().to_vec();
    args.extend(["commit", "-q", "-m", message]);
    let date = format!("{timestamp} +0000");
    git_with_env(
        root,
        &args,
        &[("GIT_AUTHOR_DATE", &date), ("GIT_COMMITTER_DATE", &date)],
    );
    git(root, &["rev-parse", "HEAD"])
}

fn init_git_mount(
    root: &Path,
    mount: &str,
    branch: &str,
    timestamp: u64,
    files: &[(String, String)],
) -> String {
    let mount_dir = root.join(mount);
    fs::create_dir_all(&mount_dir).unwrap();
    for (rel, content) in files {
        write(&mount_dir, rel, content);
    }
    git(&mount_dir, &["init", "-q"]);
    // Persist the fixture byte-exactness settings for every Git invocation
    // (including source provenance capture's status/ls-tree probes). On macOS
    // Git's default core.precomposeunicode would otherwise compare NFC/NFD
    // fixture paths differently and make a clean commit look dirty.
    git(&mount_dir, &["config", "core.autocrlf", "false"]);
    git(&mount_dir, &["config", "core.precomposeunicode", "false"]);
    git(&mount_dir, &["config", "core.ignorecase", "false"]);
    git(&mount_dir, &["config", "core.quotepath", "false"]);
    git(&mount_dir, &["config", "commit.gpgsign", "false"]);
    git(
        &mount_dir,
        &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
    );
    commit_all(&mount_dir, "initial", timestamp)
}

fn shared_files(dir_prefix: &str, count: usize) -> Vec<(String, String)> {
    (0..count)
        .map(|index| {
            (
                format!("{dir_prefix}/{index:03}/shared.c"),
                CONTENT.to_string(),
            )
        })
        .collect()
}

fn target_nfc_files() -> Vec<(String, String)> {
    let mut files = Vec::new();
    files.extend(shared_files("shared", 25));
    for index in 0..101 {
        files.push((format!("many/{index:03}/k.c"), CONTENT.to_string()));
    }
    for index in 0..100 {
        files.push((
            format!("exact100/{index:03}/exact100.c"),
            CONTENT.to_string(),
        ));
    }
    for index in 0..101 {
        files.push((format!("over100/{index:03}/over100.c"), CONTENT.to_string()));
    }
    for index in 0..20 {
        files.push((format!("exact20/{index:02}/exact20.c"), CONTENT.to_string()));
    }
    for index in 0..21 {
        files.push((format!("over20/{index:02}/over20.c"), CONTENT.to_string()));
    }
    files.push(("one/only.c".to_string(), CONTENT.to_string()));
    for index in 0..2 {
        files.push((format!("two/{index:02}/two.c"), CONTENT.to_string()));
    }
    for path in [
        "case_upper/Case.c",
        "case_lower/case.c",
        "nfc/café.c",
        "nfd/cafe\u{0301}.c",
        "special/a+b%20 空格.c",
        "special/100%_literal.c",
        "src/same_rel.c",
        "src/target_only.c",
    ] {
        files.push((path.to_string(), CONTENT.to_string()));
    }
    files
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

    fn searcher_a(&self) -> Searcher {
        Searcher::open_generation(&self.root, &self.idx, &self.generation_a).unwrap()
    }

    fn searcher_b(&self) -> Searcher {
        let generation_b = self.generation_b.as_deref().expect("build B first");
        Searcher::open_generation(&self.root, &self.idx, generation_b).unwrap()
    }

    fn advance_target_to_b(&mut self) -> String {
        let target = self.mount_dir(MOUNT_NFC);
        fs::remove_file(target.join("one/only.c")).unwrap();
        write(&target, "shared/025/shared.c", CONTENT);
        write(&target, "b_only/b_only.c", CONTENT);
        let commit_b = commit_all(&target, "target B", 1700000400);
        self.commits_b.insert(MOUNT_NFC, commit_b.clone());
        let report = build_index(&IndexOptions::new(&self.root, &self.idx)).unwrap();
        assert!(!report.noop, "target change must publish generation B");
        assert_ne!(report.generation, self.generation_a);
        self.generation_b = Some(report.generation.clone());
        commit_b
    }

    fn make_dirty(&self) {
        let target = self.mount_dir(MOUNT_NFC);
        write(&target, "dirty/untracked.c", CONTENT);
        write(&target, "src/same_rel.c", "int dirty(void) { return 9; }\n");
    }
}

fn fixture() -> Fixture {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("workspace");
    let idx = base.path().join("index");
    fs::create_dir_all(&root).unwrap();
    write(&root, ".repo/manifest.xml", &manifest_xml());

    let parent_dir = root.join(MOUNT_PARENT);
    let mut parent_files = shared_files("shared", 30);
    for path in [
        "src/same_rel.c",
        "parent_special/a+b%20 空格.c",
        "parent_special/other_only.c",
    ] {
        parent_files.push((path.to_string(), CONTENT.to_string()));
    }
    let parent_initial = init_git_mount(&root, MOUNT_PARENT, "actual-a", 1700000100, &parent_files);
    assert_eq!(parent_initial, PARENT_INITIAL_SHA);
    let nested_a = init_git_mount(
        &root,
        MOUNT_NESTED,
        "actual-tools",
        1700000101,
        &[
            ("src/same_rel.c".to_string(), CONTENT.to_string()),
            ("src/shared.c".to_string(), CONTENT.to_string()),
            ("src/nested_only.c".to_string(), CONTENT.to_string()),
        ],
    );
    assert_eq!(nested_a, NESTED_A_SHA);
    // Record the nested mount as a gitlink so the parent stays clean.
    git(&parent_dir, &["add", "tools"]);
    let parent_a = commit_all(&parent_dir, "record nested gitlink", 1700000102);
    assert_eq!(parent_a, PARENT_A_SHA);

    let sibling_a = init_git_mount(
        &root,
        MOUNT_SIBLING,
        "actual-a2",
        1700000103,
        &[
            ("src/same_rel.c".to_string(), CONTENT.to_string()),
            ("src/shared.c".to_string(), CONTENT.to_string()),
        ],
    );
    assert_eq!(sibling_a, SIBLING_A_SHA);
    let nfc_a = init_git_mount(
        &root,
        MOUNT_NFC,
        "actual-nfc",
        1700000104,
        &target_nfc_files(),
    );
    assert_eq!(nfc_a, NFC_A_SHA);
    let nfd_a = init_git_mount(
        &root,
        MOUNT_NFD,
        "actual-nfd",
        1700000105,
        &[
            ("src/same_rel.c".to_string(), CONTENT.to_string()),
            ("src/mount_nfd.c".to_string(), CONTENT.to_string()),
        ],
    );
    assert_eq!(nfd_a, NFD_A_SHA);

    let report = build_index(&IndexOptions::new(&root, &idx)).unwrap();
    assert!(!report.noop);
    let mut commits_a = BTreeMap::new();
    commits_a.insert(MOUNT_PARENT, parent_a);
    commits_a.insert(MOUNT_NESTED, nested_a);
    commits_a.insert(MOUNT_SIBLING, sibling_a);
    commits_a.insert(MOUNT_NFC, nfc_a.clone());
    commits_a.insert(MOUNT_NFD, nfd_a);
    let mut commits_b = commits_a.clone();
    commits_b.insert(MOUNT_NFC, nfc_a);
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

/// Raw `git ls-tree` blob material at one captured commit: workspace path
/// (mount + "/" + repo-relative path) and blob byte size.
fn raw_git_files(mount_dir: &Path, mount: &str, commit: &str) -> Vec<(String, u64)> {
    let output = git_output(
        mount_dir,
        &["ls-tree", "-r", "-z", "--long", "--full-tree", commit],
    );
    let mut files = Vec::new();
    for record in output.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let tab = record
            .iter()
            .position(|byte| *byte == b'\t')
            .expect("ls-tree record has tab");
        let header = String::from_utf8(record[..tab].to_vec()).unwrap();
        let fields: Vec<&str> = header.split_whitespace().collect();
        assert!(fields.len() >= 4, "unexpected ls-tree header: {header:?}");
        let kind = fields[1];
        if kind != "blob" {
            // Skip gitlink entries (nested mount) from the parent repository.
            continue;
        }
        let size: u64 = fields[3].parse().unwrap();
        let repo_rel = String::from_utf8(record[tab + 1..].to_vec()).unwrap();
        files.push((format!("{mount}/{repo_rel}"), size));
    }
    files
}

fn longest_owner<'a>(path: &str, mounts: &[&'a str]) -> Option<&'a str> {
    let mut best: Option<&'a str> = None;
    for mount in mounts {
        if (path == *mount
            || path
                .strip_prefix(mount)
                .is_some_and(|rest| rest.starts_with('/')))
            && best
                .map(|current| mount.len() > current.len())
                .unwrap_or(true)
        {
            best = Some(mount);
        }
    }
    best
}

fn oracle_expected(
    files: &[(String, u64)],
    mounts: &[&str],
    mount: &str,
    basename: &str,
    limit: usize,
) -> (Vec<(String, u64)>, bool, usize) {
    let mut matches: Vec<(String, u64)> = files
        .iter()
        .filter(|(path, _)| {
            longest_owner(path, mounts) == Some(mount)
                && path.rsplit('/').next().unwrap_or(path.as_str()) == basename
        })
        .cloned()
        .collect();
    matches.sort_by(|a, b| a.0.cmp(&b.0));
    let total = matches.len();
    let truncated = total > limit;
    matches.truncate(limit);
    (matches, truncated, total)
}

fn assert_mount_work(
    work: BasenameMountTopKWork,
    limit: usize,
    total_matches: usize,
    entries: usize,
    label: &str,
) {
    assert_eq!(
        work.algorithm, "sorted_basename_mount_bucket_lookup",
        "{label}"
    );
    assert!(
        work.selector_validation_probes > 0,
        "{label}: public selector validation must report real probe count"
    );
    assert_eq!(work.mount_scope_lookups, 1, "{label}");
    assert_eq!(work.bucket_lookups, 1, "{label}");
    assert_eq!(work.ownership_checks, 0, "{label}");
    assert_eq!(work.path_comparisons, 0, "{label}");
    assert_eq!(work.entries_returned, entries, "{label}");
    let expected_accessed = if total_matches > limit {
        limit + 1
    } else {
        total_matches
    };
    assert_eq!(
        work.candidate_entries_accessed, expected_accessed,
        "{label}"
    );
    assert!(work.candidate_entries_accessed <= limit + 1, "{label}");
}

#[allow(clippy::too_many_arguments)]
fn assert_mount_page(
    searcher: &Searcher,
    page: &BasenameMountTopKPage,
    expected_snapshot_id: &str,
    mount: &str,
    basename: &str,
    requested_limit: usize,
    oracle_files: &[(String, u64)],
    oracle_mounts: &[&str],
    label: &str,
) -> usize {
    assert_eq!(page.snapshot_id, expected_snapshot_id, "{label}");
    assert_eq!(page.mount, mount, "{label}");
    assert_eq!(page.basename, basename, "{label}");
    assert_eq!(page.limit, requested_limit, "{label}");
    let (expected, truncated, total) = oracle_expected(
        oracle_files,
        oracle_mounts,
        mount,
        basename,
        requested_limit,
    );
    assert_eq!(page.truncated, truncated, "{label} total={total}");
    assert_eq!(
        page.entries
            .iter()
            .map(|e| e.path.clone())
            .collect::<Vec<_>>(),
        expected
            .iter()
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>(),
        "{label}"
    );
    for (entry, (path, size)) in page.entries.iter().zip(expected.iter()) {
        assert_eq!(entry.path, *path, "{label}");
        assert_eq!(entry.lang, "c", "{label}");
        assert_eq!(entry.size, *size, "{label}");
        let meta = searcher
            .store()
            .file_by_path(path)
            .unwrap()
            .unwrap_or_else(|| panic!("{label}: missing store meta for {path:?}"));
        assert_eq!(entry.file_id, meta.id, "{label}");
        assert_eq!(entry.mtime, meta.mtime, "{label}");
    }
    assert_mount_work(page.work, requested_limit, total, page.entries.len(), label);
    total
}

fn oracle_files_for_generation(
    fx: &Fixture,
    commits: &BTreeMap<&'static str, String>,
    mounts: &[&'static str],
) -> Vec<(String, u64)> {
    let mut files = Vec::new();
    for mount in mounts {
        let mount_dir = fx.mount_dir(mount);
        let commit = commits
            .get(mount)
            .unwrap_or_else(|| panic!("no commit for {mount}"));
        files.extend(raw_git_files(&mount_dir, mount, commit));
    }
    files
}

fn mount_query(
    searcher: &Searcher,
    pin: &str,
    mount: &str,
    basename: &str,
    limit: Option<usize>,
) -> Result<BasenameMountTopKPage, BasenameMountQueryError> {
    searcher.file_basename_top_k_in_mount(pin, mount, basename, limit)
}

fn expect_mount_error(
    result: Result<BasenameMountTopKPage, BasenameMountQueryError>,
    predicate: impl FnOnce(&BasenameMountQueryError) -> bool,
    label: &str,
) {
    match result {
        Err(error) => assert!(predicate(&error), "{label}: unexpected error {error:?}"),
        Ok(page) => panic!("{label}: expected typed error, got page {:?}", page),
    }
}

#[test]
fn real_git_mount_basename_topk_ab_oracle_boundaries_and_negative_controls() {
    let mut fx = fixture();
    let (generation_a, manifest_a) = manifest_for(&fx.idx);
    assert_eq!(generation_a, fx.generation_a);
    assert_eq!(repository_mounts(&manifest_a), ALL_MOUNTS.to_vec());
    for mount in ALL_MOUNTS {
        assert_eq!(
            repository_by_mount(&manifest_a, mount)["name"],
            "shared/project"
        );
    }
    for (mount, expected_sha) in [
        (MOUNT_PARENT, PARENT_A_SHA),
        (MOUNT_NESTED, NESTED_A_SHA),
        (MOUNT_SIBLING, SIBLING_A_SHA),
        (MOUNT_NFD, NFD_A_SHA),
        (MOUNT_NFC, NFC_A_SHA),
    ] {
        assert_eq!(
            repository_by_mount(&manifest_a, mount)["source_revision"]["commit"],
            expected_sha,
            "fixed commit SHA for {mount}"
        );
        assert_eq!(fx.commits_a[mount], expected_sha);
    }
    let stats = fx.searcher_a().directory_index_stats();
    assert!(stats.mount_basename_keys > 0);
    assert_eq!(
        stats.mount_basename_file_links,
        fx.searcher_a().file_count(),
        "all non-empty-path fixture files are mount-owned"
    );
    assert!(stats.mount_basename_estimated_heap_bytes > 0);
    assert!(stats.estimated_heap_bytes >= stats.mount_basename_estimated_heap_bytes);

    let old_a = fx.searcher_a();
    let pin_a = fx.generation_a.clone();
    let files_a = oracle_files_for_generation(&fx, &fx.commits_a, &ALL_MOUNTS);

    // Global unscoped Top-K all falls into the other mount `a` (path order),
    // while the scoped target returns its own complete true Top-K.
    let global = old_a.file_basename_top_k("shared.c", Some(20)).unwrap();
    assert_eq!(global.work.algorithm, "sorted_basename_bucket_lookup");
    assert_eq!(global.work.bucket_lookups, 1);
    assert_eq!(global.work.path_comparisons, 0);
    assert_eq!(global.entries.len(), 20);
    assert!(global.truncated);
    assert!(global
        .entries
        .iter()
        .all(|entry| entry.path.starts_with("a/shared/")));
    let target_shared = mount_query(&old_a, &pin_a, MOUNT_NFC, "shared.c", Some(20)).unwrap();
    assert_eq!(target_shared.entries.len(), 20);
    assert!(target_shared.truncated);
    assert!(target_shared
        .entries
        .iter()
        .all(|entry| entry.path.starts_with("z café+100% 空格/shared/")));
    assert_mount_page(
        &old_a,
        &target_shared,
        &pin_a,
        MOUNT_NFC,
        "shared.c",
        20,
        &files_a,
        &ALL_MOUNTS,
        "A target shared.c K=20",
    );
    // Unscoped default and query results/work remain unchanged after scoped calls.
    let default_unscoped = old_a.file_basename_top_k("shared.c", None).unwrap();
    assert_eq!(default_unscoped.limit, DEFAULT_BASENAME_LIMIT);
    assert_eq!(default_unscoped.work.candidate_entries_accessed, 21);
    assert!(default_unscoped
        .entries
        .iter()
        .all(|entry| entry.path.starts_with("a/shared/")));
    let after_scoped_global = old_a.file_basename_top_k("shared.c", Some(20)).unwrap();
    assert_eq!(after_scoped_global, global);

    // K=1 / K=20 / K=100 with exact K, K+1, >K+1 and no-hit basenames.
    for (basename, limit, expected_total) in [
        ("shared.c", 1usize, 25usize),
        ("shared.c", 20, 25),
        ("only.c", 1, 1),
        ("two.c", 1, 2),
        ("exact20.c", 20, 20),
        ("over20.c", 20, 21),
        ("k.c", 1, 101),
        ("k.c", 20, 101),
        ("k.c", 100, 101),
        ("exact100.c", 100, 100),
        ("over100.c", 100, 101),
        ("missing.c", 20, 0),
    ] {
        let page = mount_query(&old_a, &pin_a, MOUNT_NFC, basename, Some(limit)).unwrap();
        let total = assert_mount_page(
            &old_a,
            &page,
            &pin_a,
            MOUNT_NFC,
            basename,
            limit,
            &files_a,
            &ALL_MOUNTS,
            &format!("A target basename={basename:?} K={limit}"),
        );
        assert_eq!(total, expected_total, "basename={basename:?}");
        assert_eq!(
            page.truncated,
            expected_total > limit,
            "basename={basename:?} K={limit} total={expected_total}"
        );
    }
    // Basename present only in another mount must not be post-filtered or leak;
    // scoped lookup reads zero candidate rows.
    let no_target_hit = mount_query(&old_a, &pin_a, MOUNT_NFC, "other_only.c", Some(20)).unwrap();
    assert!(no_target_hit.entries.is_empty());
    assert!(!no_target_hit.truncated);
    assert_eq!(no_target_hit.work.candidate_entries_accessed, 0);
    assert_mount_work(no_target_hit.work, 20, 0, 0, "other-mount only basename");

    // Literal basename semantics: case, NFC/NFD, spaces, +/% are exact.
    for (basename, limit, expected_paths) in [
        ("Case.c", 20, vec!["z café+100% 空格/case_upper/Case.c"]),
        ("case.c", 20, vec!["z café+100% 空格/case_lower/case.c"]),
        ("café.c", 20, vec!["z café+100% 空格/nfc/café.c"]),
        (
            "cafe\u{0301}.c",
            20,
            vec!["z café+100% 空格/nfd/cafe\u{0301}.c"],
        ),
        (
            "a+b%20 空格.c",
            20,
            vec!["z café+100% 空格/special/a+b%20 空格.c"],
        ),
        (
            "100%_literal.c",
            20,
            vec!["z café+100% 空格/special/100%_literal.c"],
        ),
        ("same_rel.c", 20, vec!["z café+100% 空格/src/same_rel.c"]),
    ] {
        let page = mount_query(&old_a, &pin_a, MOUNT_NFC, basename, Some(limit)).unwrap();
        assert_mount_page(
            &old_a,
            &page,
            &pin_a,
            MOUNT_NFC,
            basename,
            limit,
            &files_a,
            &ALL_MOUNTS,
            &format!("literal {basename:?}"),
        );
        assert_eq!(
            page.entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            expected_paths,
            "literal basename {basename:?}"
        );
    }

    // Nesting and same-prefix sibling ownership are exact; same project name
    // is never used for attribution.
    for (mount, basename, expected_paths) in [
        (MOUNT_PARENT, "same_rel.c", vec!["a/src/same_rel.c"]),
        (MOUNT_NESTED, "same_rel.c", vec!["a/tools/src/same_rel.c"]),
        (MOUNT_SIBLING, "same_rel.c", vec!["a2/src/same_rel.c"]),
        (
            MOUNT_NFC,
            "same_rel.c",
            vec!["z café+100% 空格/src/same_rel.c"],
        ),
        (
            MOUNT_NFD,
            "same_rel.c",
            vec!["z cafe\u{0301}+50% 空格/src/same_rel.c"],
        ),
    ] {
        let page = mount_query(&old_a, &pin_a, mount, basename, Some(20)).unwrap();
        assert_mount_page(
            &old_a,
            &page,
            &pin_a,
            mount,
            basename,
            20,
            &files_a,
            &ALL_MOUNTS,
            &format!("ownership {mount} {basename}"),
        );
        assert_eq!(
            page.entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            expected_paths,
            "{mount} {basename}"
        );
    }
    let parent_shared = mount_query(&old_a, &pin_a, MOUNT_PARENT, "shared.c", Some(100)).unwrap();
    assert!(!parent_shared.truncated);
    assert_eq!(
        parent_shared.entries.len(),
        30,
        "nested mount shared.c must not be attributed to parent"
    );
    assert!(parent_shared
        .entries
        .iter()
        .all(|entry| entry.path.starts_with("a/shared/")));
    let nested_shared = mount_query(&old_a, &pin_a, MOUNT_NESTED, "shared.c", Some(100)).unwrap();
    assert_eq!(nested_shared.entries.len(), 1);
    assert_eq!(nested_shared.entries[0].path, "a/tools/src/shared.c");

    // Mount names are exact literal identities too: NFC vs NFD spelling and
    // no trim/case/normalization rewriting.
    let nfd_page = mount_query(&old_a, &pin_a, MOUNT_NFD, "same_rel.c", Some(20)).unwrap();
    assert_mount_page(
        &old_a,
        &nfd_page,
        &pin_a,
        MOUNT_NFD,
        "same_rel.c",
        20,
        &files_a,
        &ALL_MOUNTS,
        "NFD mount exact selector",
    );
    let nfc_alias_of_nfd = "z café+50% 空格";
    let mut wrong_pin = pin_a.clone();
    wrong_pin.push(' ');
    for (selector, expected_kind) in [
        ("", "empty"),
        ("./a", "invalid"),
        ("a/", "invalid"),
        ("a//tools", "invalid"),
        ("a/../a2", "invalid"),
        ("/a", "invalid"),
        ("a\\tools", "invalid"),
        ("a:b", "invalid"),
        ("a\0b", "invalid"),
        (" a", "unknown"),
        ("A", "unknown"),
        ("shared/project", "unknown"),
        ("a/extra", "unknown"),
        (nfc_alias_of_nfd, "unknown"),
    ] {
        let result = mount_query(&old_a, &pin_a, selector, "same_rel.c", Some(20));
        expect_mount_error(
            result,
            |error| match (expected_kind, error) {
                ("empty", error) => {
                    matches!(error, BasenameMountQueryError::EmptyMountSelector)
                        && error.selector_validation_probes() == 0
                }
                ("invalid", error) => {
                    matches!(
                        error,
                        BasenameMountQueryError::InvalidMountSelector { mount, .. }
                            if mount == selector
                    ) && error.selector_validation_probes() == 0
                }
                (
                    "unknown",
                    error @ BasenameMountQueryError::UnknownMount {
                        mount,
                        selector_validation_probes,
                    },
                ) => {
                    mount == selector
                        && *selector_validation_probes > 0
                        && error.selector_validation_probes() == *selector_validation_probes
                }
                _ => false,
            },
            &format!("selector {selector:?}"),
        );
    }
    for (pin, label) in [
        (String::new(), "empty pin"),
        (wrong_pin.clone(), "padded pin"),
        ("CURRENT".to_string(), "CURRENT literal pin"),
        ("wrong-generation".to_string(), "wrong pin"),
    ] {
        expect_mount_error(
            mount_query(&old_a, &pin, MOUNT_NFC, "same_rel.c", Some(20)),
            |error| {
                matches!(
                    error,
                    BasenameMountQueryError::SnapshotMismatch { requested, loaded }
                        if requested == &pin && loaded == &pin_a
                ) && error.selector_validation_probes() == 0
            },
            label,
        );
    }
    expect_mount_error(
        mount_query(&old_a, &wrong_pin, MOUNT_NFC, "same_rel.c", Some(0)),
        |error| matches!(error, BasenameMountQueryError::SnapshotMismatch { .. }),
        "wrong pin precedes limit validation",
    );

    // Limit/default/hard-cap and basename validation reuse #86 rules typed.
    let default_page = mount_query(&old_a, &pin_a, MOUNT_NFC, "exact20.c", None).unwrap();
    assert_eq!(default_page.limit, DEFAULT_BASENAME_LIMIT);
    assert_eq!(default_page.entries.len(), 20);
    assert!(!default_page.truncated, "exact20.c with default K=20");
    for bad_limit in [0usize, MAX_BASENAME_LIMIT + 1] {
        expect_mount_error(
            mount_query(&old_a, &pin_a, MOUNT_NFC, "exact20.c", Some(bad_limit)),
            |error| {
                matches!(
                    error,
                    BasenameMountQueryError::InvalidLimit {
                        limit,
                        max,
                        selector_validation_probes,
                    } if *limit == bad_limit
                        && *max == MAX_BASENAME_LIMIT
                        && *selector_validation_probes > 0
                )
            },
            &format!("bad limit {bad_limit}"),
        );
    }
    for bad_basename in ["", "dir/file.c", "dir\\file.c", "file\0.c"] {
        expect_mount_error(
            mount_query(&old_a, &pin_a, MOUNT_NFC, bad_basename, Some(20)),
            |error| matches!(error, BasenameMountQueryError::InvalidBasename { .. }),
            &format!("bad basename {bad_basename:?}"),
        );
    }
    let overlong = "x".repeat(MAX_BASENAME_BYTES + 1);
    expect_mount_error(
        mount_query(&old_a, &pin_a, MOUNT_NFC, &overlong, Some(20)),
        |error| matches!(error, BasenameMountQueryError::InvalidBasename { .. }),
        "overlong basename",
    );
    let max_len = "x".repeat(MAX_BASENAME_BYTES);
    let max_len_page = mount_query(&old_a, &pin_a, MOUNT_NFC, &max_len, Some(20)).unwrap();
    assert!(max_len_page.entries.is_empty());
    assert_eq!(max_len_page.work.candidate_entries_accessed, 0);

    // Fixed A/B generations: B changes NFC target HEAD/content (removes
    // only.c, adds shared/b_only), while other mounts stay at A commits.
    let commit_b = fx.advance_target_to_b();
    assert_eq!(commit_b, NFC_B_SHA);
    assert_ne!(commit_b, NFC_A_SHA);
    let gen_b = fx.generation_b.clone().unwrap();
    let manifest_b = manifest_for_generation(&fx.idx, &gen_b);
    assert_eq!(
        repository_by_mount(&manifest_b, MOUNT_NFC)["source_revision"]["commit"],
        NFC_B_SHA
    );
    assert_eq!(
        repository_by_mount(&manifest_b, MOUNT_PARENT)["source_revision"]["commit"],
        PARENT_A_SHA
    );
    assert_eq!(
        repository_by_mount(&manifest_b, MOUNT_NFD)["source_revision"]["commit"],
        NFD_A_SHA
    );
    let files_b = oracle_files_for_generation(&fx, &fx.commits_b, &ALL_MOUNTS);
    let pinned_a = fx.searcher_a();
    let pinned_b = fx.searcher_b();
    let only_a = mount_query(&pinned_a, &pin_a, MOUNT_NFC, "only.c", Some(20)).unwrap();
    assert_eq!(only_a.entries.len(), 1);
    assert_eq!(only_a.entries[0].path, "z café+100% 空格/one/only.c");
    let only_b = mount_query(&pinned_b, &gen_b, MOUNT_NFC, "only.c", Some(20)).unwrap();
    assert!(only_b.entries.is_empty());
    let shared_a = mount_query(&pinned_a, &pin_a, MOUNT_NFC, "shared.c", Some(100)).unwrap();
    let shared_b = mount_query(&pinned_b, &gen_b, MOUNT_NFC, "shared.c", Some(100)).unwrap();
    assert_mount_page(
        &pinned_a,
        &shared_a,
        &pin_a,
        MOUNT_NFC,
        "shared.c",
        100,
        &files_a,
        &ALL_MOUNTS,
        "A pinned shared.c",
    );
    assert_mount_page(
        &pinned_b,
        &shared_b,
        &gen_b,
        MOUNT_NFC,
        "shared.c",
        100,
        &files_b,
        &ALL_MOUNTS,
        "B pinned shared.c",
    );
    assert_eq!(shared_a.entries.len(), 25);
    assert_eq!(shared_b.entries.len(), 26);
    assert!(!shared_a.truncated);
    assert!(!shared_b.truncated);

    // Dirty worktree and CURRENT rollback do not drift fixed A/B snapshots.
    fx.make_dirty();
    assert_eq!(
        mount_query(&pinned_a, &pin_a, MOUNT_NFC, "shared.c", Some(100))
            .unwrap()
            .entries,
        shared_a.entries
    );
    assert_eq!(
        mount_query(&pinned_b, &gen_b, MOUNT_NFC, "shared.c", Some(100))
            .unwrap()
            .entries,
        shared_b.entries
    );
    assert!(
        mount_query(&pinned_a, &pin_a, MOUNT_NFC, "dirty.c", Some(20))
            .unwrap()
            .entries
            .is_empty()
    );
    assert!(
        mount_query(&pinned_b, &gen_b, MOUNT_NFC, "dirty.c", Some(20))
            .unwrap()
            .entries
            .is_empty()
    );
    let current_b = Searcher::open(&fx.root, &fx.idx).unwrap();
    assert_eq!(current_b.snapshot_id(), gen_b);
    fs::write(fx.idx.join("CURRENT"), &pin_a).unwrap();
    let reloaded_a = Searcher::open(&fx.root, &fx.idx).unwrap();
    assert_eq!(reloaded_a.snapshot_id(), pin_a);
    assert_eq!(
        mount_query(&reloaded_a, &pin_a, MOUNT_NFC, "shared.c", Some(100))
            .unwrap()
            .entries,
        shared_a.entries
    );
    expect_mount_error(
        mount_query(&reloaded_a, &gen_b, MOUNT_NFC, "shared.c", Some(100)),
        |error| {
            matches!(
                error,
                BasenameMountQueryError::SnapshotMismatch { requested, loaded }
                    if requested == &gen_b && loaded == &pin_a
            )
        },
        "rollback CURRENT A rejects B pin",
    );
    // The old B handle remains pinned to B despite CURRENT rollback.
    assert_eq!(
        mount_query(&pinned_b, &gen_b, MOUNT_NFC, "only.c", Some(20))
            .unwrap()
            .entries
            .len(),
        0
    );
}

fn open_with_mutated_manifest<F>(root: &Path, idx: &Path, mutate: F) -> Searcher
where
    F: FnOnce(&mut Value),
{
    let (generation, original) = manifest_for(idx);
    let path = idx
        .join("generations")
        .join(&generation)
        .join("manifest.json");
    let mut mutated = original.clone();
    mutate(&mut mutated);
    fs::write(&path, serde_json::to_vec_pretty(&mutated).unwrap()).unwrap();
    let searcher = Searcher::open(root, idx).unwrap();
    fs::write(&path, serde_json::to_vec_pretty(&original).unwrap()).unwrap();
    searcher
}

#[test]
fn mount_basename_topk_validation_subset_catalog_no_catalog_and_no_live_reads() {
    let fx = fixture();
    let (pin_a, _) = manifest_for(&fx.idx);
    let searcher = fx.searcher_a();
    let files_a = oracle_files_for_generation(&fx, &fx.commits_a, &ALL_MOUNTS);

    // Explicit capture selection: only selected mounts are captured/selectable.
    let subset_idx = fx.base.path().join("index-subset");
    let mut opts = IndexOptions::new(&fx.root, &subset_idx);
    opts.selected_mounts = Some(vec![MOUNT_NFC.to_string(), MOUNT_NESTED.to_string()]);
    let subset_report = build_index(&opts).unwrap();
    let (subset_pin, subset_manifest) = manifest_for(&subset_idx);
    let selected_files = repository_by_mount(&subset_manifest, MOUNT_NFC)["files"]
        .as_u64()
        .unwrap()
        + repository_by_mount(&subset_manifest, MOUNT_NESTED)["files"]
            .as_u64()
            .unwrap();
    assert_eq!(subset_report.files as u64, selected_files);
    assert_eq!(
        repository_mounts(&subset_manifest),
        vec![MOUNT_NESTED, MOUNT_NFC]
    );
    assert_eq!(
        subset_manifest["workspace_repositories"]["selection"]["selected_mounts"],
        serde_json::json!([MOUNT_NESTED, MOUNT_NFC])
    );
    let subset_searcher = Searcher::open(&fx.root, &subset_idx).unwrap();
    let selected_mounts = [MOUNT_NESTED, MOUNT_NFC];
    let subset_oracle = oracle_files_for_generation(&fx, &fx.commits_a, &selected_mounts);
    let subset_page = mount_query(
        &subset_searcher,
        &subset_pin,
        MOUNT_NFC,
        "shared.c",
        Some(20),
    )
    .unwrap();
    assert_mount_page(
        &subset_searcher,
        &subset_page,
        &subset_pin,
        MOUNT_NFC,
        "shared.c",
        20,
        &subset_oracle,
        &selected_mounts,
        "subset selected NFC",
    );
    let nested_page = mount_query(
        &subset_searcher,
        &subset_pin,
        MOUNT_NESTED,
        "shared.c",
        Some(20),
    )
    .unwrap();
    assert_mount_page(
        &subset_searcher,
        &nested_page,
        &subset_pin,
        MOUNT_NESTED,
        "shared.c",
        20,
        &subset_oracle,
        &selected_mounts,
        "subset selected nested",
    );
    for unselected in [
        MOUNT_PARENT,
        MOUNT_SIBLING,
        MOUNT_NFD,
        "shared/project",
        "b",
    ] {
        expect_mount_error(
            mount_query(
                &subset_searcher,
                &subset_pin,
                unselected,
                "shared.c",
                Some(20),
            ),
            |error| {
                matches!(
                    error,
                    BasenameMountQueryError::MountNotInCapturedSelection {
                        mount,
                        selector_validation_probes,
                    } if mount == unselected
                        && (1..=2).contains(selector_validation_probes)
                )
            },
            &format!("subset rejects {unselected:?}"),
        );
    }

    // Missing catalog (no `.repo` manifest): new opt-in method fails typed,
    // while original unscoped basename Top-K remains available/unchanged.
    let plain_root = fx.base.path().join("plain-root");
    let plain_idx = fx.base.path().join("plain-index");
    write(&plain_root, "src/main.c", CONTENT);
    build_index(&IndexOptions::new(&plain_root, &plain_idx)).unwrap();
    let (plain_pin, _) = manifest_for(&plain_idx);
    let plain = Searcher::open(&plain_root, &plain_idx).unwrap();
    let plain_unscoped = plain.file_basename_top_k("main.c", None).unwrap();
    assert_eq!(plain_unscoped.limit, DEFAULT_BASENAME_LIMIT);
    assert_eq!(plain_unscoped.entries.len(), 1);
    assert_eq!(plain_unscoped.entries[0].path, "src/main.c");
    assert_eq!(
        plain_unscoped.work.algorithm,
        "sorted_basename_bucket_lookup"
    );
    assert_eq!(plain_unscoped.work.candidate_entries_accessed, 1);
    expect_mount_error(
        mount_query(&plain, &plain_pin, "src", "main.c", Some(20)),
        |error| {
            matches!(
                error,
                BasenameMountQueryError::WorkspaceMountCatalogUnavailable { reason }
                    if reason.contains("legacy")
            ) && error.selector_validation_probes() == 0
        },
        "plain single-repo has no mount catalog",
    );
    let plain_limited = plain.file_basename_top_k("main.c", Some(1)).unwrap();
    assert_eq!(plain_limited.limit, 1);
    assert_eq!(plain_limited.entries, plain_unscoped.entries);
    assert!(!plain_limited.truncated);

    // Unavailable/unsupported catalog variants are typed and fail closed.
    let legacy = open_with_mutated_manifest(&fx.root, &fx.idx, |manifest| {
        manifest
            .as_object_mut()
            .unwrap()
            .remove("workspace_repositories");
    });
    expect_mount_error(
        mount_query(&legacy, &pin_a, MOUNT_NFC, "shared.c", Some(20)),
        |error| {
            matches!(
                error,
                BasenameMountQueryError::WorkspaceMountCatalogUnavailable { .. }
            ) && error.selector_validation_probes() == 0
        },
        "legacy manifest catalog unavailable",
    );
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
            "unsupported field",
            Box::new(|manifest| {
                manifest["workspace_repositories"]["unexpected"] = Value::from(true);
            }),
        ),
        (
            "duplicate mount",
            Box::new(|manifest| {
                manifest["workspace_repositories"]["repositories"][1]["mount"] = Value::from("a");
            }),
        ),
        (
            "count mismatch",
            Box::new(|manifest| {
                manifest["workspace_repositories"]["repositories"][0]["files"] = Value::from(1);
            }),
        ),
        (
            "invalid mount path",
            Box::new(|manifest| {
                manifest["workspace_repositories"]["repositories"][0]["mount"] = Value::from("a/");
            }),
        ),
        (
            "malformed source_revision",
            Box::new(|manifest| {
                manifest["workspace_repositories"]["repositories"][0]["source_revision"]
                    ["status"] = Value::from("nonsense");
            }),
        ),
    ];
    for (label, mutate) in mutated_cases {
        let mutated = open_with_mutated_manifest(&fx.root, &fx.idx, mutate);
        expect_mount_error(
            mount_query(&mutated, &pin_a, MOUNT_NFC, "shared.c", Some(20)),
            |error| {
                matches!(
                    error,
                    BasenameMountQueryError::UnsupportedWorkspaceMountCatalog { .. }
                ) && error.selector_validation_probes() == 0
            },
            label,
        );
    }
    // Selection mismatch in a subset manifest fails closed too.
    let (subset_pin_for_mutation, subset_original) = manifest_for(&subset_idx);
    let subset_manifest_path = subset_idx
        .join("generations")
        .join(&subset_pin_for_mutation)
        .join("manifest.json");
    let mut mutated_selection = subset_original.clone();
    mutated_selection["workspace_repositories"]["selection"]["selected_mounts"] =
        serde_json::json!([MOUNT_UNICODE_FAKE]);
    fs::write(
        &subset_manifest_path,
        serde_json::to_vec_pretty(&mutated_selection).unwrap(),
    )
    .unwrap();
    let bad_selection = Searcher::open(&fx.root, &subset_idx).unwrap();
    expect_mount_error(
        mount_query(
            &bad_selection,
            &subset_pin_for_mutation,
            MOUNT_NFC,
            "shared.c",
            Some(20),
        ),
        |error| {
            matches!(
                error,
                BasenameMountQueryError::UnsupportedWorkspaceMountCatalog { .. }
            ) && error.selector_validation_probes() == 0
        },
        "malformed selection",
    );

    // No live source/Git/worktree reads: move the entire workspace away; the
    // loaded snapshot still answers valid queries and rejects bad requests with
    // identical typed errors (zero access to source root).
    let baseline_target = mount_query(&searcher, &pin_a, MOUNT_NFC, "k.c", Some(20)).unwrap();
    let baseline_nested =
        mount_query(&searcher, &pin_a, MOUNT_NESTED, "same_rel.c", Some(20)).unwrap();
    let moved_root = fx.base.path().join("workspace-moved");
    fs::rename(&fx.root, &moved_root).unwrap();
    assert!(!fx.root.exists());
    let reopened = Searcher::open(&fx.root, &fx.idx).unwrap();
    let offline_target = mount_query(&reopened, &pin_a, MOUNT_NFC, "k.c", Some(20)).unwrap();
    assert_eq!(offline_target, baseline_target);
    let offline_nested =
        mount_query(&reopened, &pin_a, MOUNT_NESTED, "same_rel.c", Some(20)).unwrap();
    assert_eq!(offline_nested, baseline_nested);
    assert_mount_page(
        &reopened,
        &offline_target,
        &pin_a,
        MOUNT_NFC,
        "k.c",
        20,
        &files_a,
        &ALL_MOUNTS,
        "offline target oracle",
    );
    expect_mount_error(
        mount_query(&reopened, "wrong-pin", MOUNT_NFC, "k.c", Some(20)),
        |error| {
            matches!(error, BasenameMountQueryError::SnapshotMismatch { .. })
                && error.selector_validation_probes() == 0
        },
        "offline wrong pin",
    );
    expect_mount_error(
        mount_query(&reopened, &pin_a, "missing", "k.c", Some(20)),
        |error| {
            matches!(error, BasenameMountQueryError::UnknownMount { .. })
                && (1..=3).contains(&error.selector_validation_probes())
        },
        "offline unknown mount",
    );
    expect_mount_error(
        mount_query(&reopened, &pin_a, MOUNT_NFC, "", Some(20)),
        |error| {
            matches!(error, BasenameMountQueryError::InvalidBasename { .. })
                && (1..=3).contains(&error.selector_validation_probes())
        },
        "offline invalid basename",
    );
    assert!(
        mount_query(&reopened, &pin_a, MOUNT_NFC, "other_only.c", Some(20))
            .unwrap()
            .entries
            .is_empty()
    );
}

#[test]
fn mount_cardinality_10_to_1000_reports_real_bounded_selector_probes() {
    fn probe_upper_bound(mount_count: usize) -> usize {
        if mount_count == 0 {
            0
        } else {
            mount_count.ilog2() as usize + 1
        }
    }

    fn zero_file_entry(mount: &str) -> Value {
        serde_json::json!({
            "name": "shared/project",
            "mount": mount,
            "files": 0,
            "revision_override": null,
            "source_revision": {
                "schema_version": 1,
                "kind": "unknown",
                "status": "unknown",
                "commit": null,
                "observed_head": null,
                "dirty": null,
                "reason": "synthetic zero-file catalog mount",
                "capture": {
                    "captured_files": 0,
                    "source_fingerprint": "0".repeat(64),
                },
            },
        })
    }

    fn catalog_manifest(
        original: &Value,
        mounts: &[String],
        real_entries: &BTreeMap<String, Value>,
        selection: Option<(&[String], u64)>,
    ) -> Value {
        let mut manifest = original.clone();
        let mut repositories = Vec::with_capacity(mounts.len());
        for mount in mounts {
            repositories.push(
                real_entries
                    .get(mount)
                    .cloned()
                    .unwrap_or_else(|| zero_file_entry(mount)),
            );
        }
        let block = &mut manifest["workspace_repositories"];
        block["repositories"] = Value::Array(repositories);
        if let Some((selected_mounts, captured_files)) = selection {
            block["selection"] = serde_json::json!({
                "schema_version": 1,
                "kind": "openxref-manifest-mount-subset",
                "mode": "explicit_mounts",
                "selected_mounts": selected_mounts,
                "captured_files": captured_files,
            });
        } else if let Some(object) = block.as_object_mut() {
            object.remove("selection");
        }
        manifest
    }

    fn open_with_catalog(
        root: &Path,
        idx: &Path,
        original_manifest: &Value,
        mutated_manifest: Value,
    ) -> Searcher {
        let (generation, _) = manifest_for(idx);
        let manifest_path = idx
            .join("generations")
            .join(&generation)
            .join("manifest.json");
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&mutated_manifest).unwrap(),
        )
        .unwrap();
        let searcher = Searcher::open(root, idx).unwrap();
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(original_manifest).unwrap(),
        )
        .unwrap();
        searcher
    }

    // Small non-Git `.repo` workspace: 3 real mounts with identical fixed
    // file distribution (25 k.c each) plus a fake zero-file template used to
    // synthesize 10 / 1000 / 500-subset mount catalogs without 1000 Git dirs.
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("workspace");
    let idx = base.path().join("index");
    let mounts_xml = r#"<manifest>
      <project name="shared/project" path="a"/>
      <project name="shared/project" path="a/child"/>
      <project name="shared/project" path="zzz-tail"/>
    </manifest>"#;
    write(&root, ".repo/manifest.xml", mounts_xml);
    for index in 0..25 {
        write(&root, &format!("a/p/{index:03}/k.c"), CONTENT);
        write(&root, &format!("a/child/q/{index:03}/k.c"), CONTENT);
        write(&root, &format!("zzz-tail/t/{index:03}/k.c"), CONTENT);
    }
    let report = build_index(&IndexOptions::new(&root, &idx)).unwrap();
    assert_eq!(report.files, 75);
    let (pin, original_manifest) = manifest_for(&idx);
    let real_entries: BTreeMap<String, Value> = original_manifest["workspace_repositories"]
        ["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| (entry["mount"].as_str().unwrap().to_string(), entry.clone()))
        .collect();
    assert_eq!(real_entries.len(), 3);

    let full_mount_names = |total: usize| -> Vec<String> {
        let mut names = vec!["a".to_string(), "a/child".to_string()];
        for index in 0..(total - 3) {
            names.push(format!("m{index:03}"));
        }
        names.push("zzz-tail".to_string());
        names.sort();
        assert_eq!(names.len(), total);
        names
    };
    let manifest_10 = catalog_manifest(
        &original_manifest,
        &full_mount_names(10),
        &real_entries,
        None,
    );
    let manifest_1000 = catalog_manifest(
        &original_manifest,
        &full_mount_names(1000),
        &real_entries,
        None,
    );
    let searcher_10 = open_with_catalog(&root, &idx, &original_manifest, manifest_10.clone());
    let searcher_1000 = open_with_catalog(&root, &idx, &original_manifest, manifest_1000);
    assert_eq!(searcher_10.snapshot_id(), pin);
    assert_eq!(searcher_1000.snapshot_id(), pin);

    let run_valid = |searcher: &Searcher, mount: &str, basename: &str| {
        searcher
            .file_basename_top_k_in_mount(&pin, mount, basename, Some(20))
            .unwrap_or_else(|error| panic!("{mount}/{basename}: {error:?}"))
    };
    let valid_rejections = |searcher: &Searcher, mount: &str| {
        searcher
            .file_basename_top_k_in_mount(&pin, mount, "k.c", Some(20))
            .unwrap_err()
    };

    // Parent + nested ownership and fixed file distribution at both sizes.
    for (searcher, cardinality) in [(&searcher_10, 10usize), (&searcher_1000, 1000)] {
        let parent = run_valid(searcher, "a", "k.c");
        assert_eq!(parent.entries.len(), 20);
        assert!(parent.truncated);
        assert_eq!(parent.work.candidate_entries_accessed, 21);
        assert!(parent
            .entries
            .iter()
            .all(|entry| entry.path.starts_with("a/p/")));
        assert!(
            (1..=probe_upper_bound(cardinality)).contains(&parent.work.selector_validation_probes)
        );
        let nested = run_valid(searcher, "a/child", "k.c");
        assert_eq!(nested.entries.len(), 20);
        assert!(nested
            .entries
            .iter()
            .all(|entry| entry.path.starts_with("a/child/q/")));
        assert!(
            (1..=probe_upper_bound(cardinality)).contains(&nested.work.selector_validation_probes)
        );
        let tail = run_valid(searcher, "zzz-tail", "k.c");
        assert_eq!(tail.entries.len(), 20);
        assert!(tail.truncated);
        assert_eq!(tail.work.candidate_entries_accessed, 21);
        assert!(tail
            .entries
            .iter()
            .all(|entry| entry.path.starts_with("zzz-tail/t/")));
        assert!(
            (1..=probe_upper_bound(cardinality)).contains(&tail.work.selector_validation_probes)
        );
        // No-hit query has identical real selector probes and zero candidates.
        let no_hit = run_valid(searcher, "zzz-tail", "missing.c");
        assert!(no_hit.entries.is_empty());
        assert!(!no_hit.truncated);
        assert_eq!(no_hit.work.candidate_entries_accessed, 0);
        assert_eq!(
            no_hit.work.selector_validation_probes,
            tail.work.selector_validation_probes
        );
        // Valid catalog mount with zero owned files.
        let empty_mount = run_valid(searcher, "m000", "k.c");
        assert!(empty_mount.entries.is_empty());
        assert_eq!(empty_mount.work.candidate_entries_accessed, 0);
        assert!((1..=probe_upper_bound(cardinality))
            .contains(&empty_mount.work.selector_validation_probes));
    }
    let tail_10 = run_valid(&searcher_10, "zzz-tail", "k.c");
    let tail_1000 = run_valid(&searcher_1000, "zzz-tail", "k.c");
    let unknown_10 = valid_rejections(&searcher_10, "zzzz-unknown");
    let unknown_1000 = valid_rejections(&searcher_1000, "zzzz-unknown");
    let unknown_probes_10 = unknown_10.selector_validation_probes();
    let unknown_probes_1000 = unknown_1000.selector_validation_probes();
    assert!(matches!(
        unknown_10,
        BasenameMountQueryError::UnknownMount {
            ref mount,
            selector_validation_probes,
        } if mount == "zzzz-unknown"
            && selector_validation_probes == unknown_probes_10
    ));
    assert!(matches!(
        unknown_1000,
        BasenameMountQueryError::UnknownMount {
            ref mount,
            selector_validation_probes,
        } if mount == "zzzz-unknown"
            && selector_validation_probes == unknown_probes_1000
    ));
    assert!(
        (1..=probe_upper_bound(10)).contains(&unknown_probes_10),
        "10-mount unknown probes={unknown_probes_10}"
    );
    assert!(
        (1..=probe_upper_bound(1000)).contains(&unknown_probes_1000),
        "1000-mount unknown probes={unknown_probes_1000}"
    );
    // Real O(log M), not linear M: 100x mount cardinality grows far less than
    // 4x probe count for both valid tail and unknown tail selectors.
    assert!(
        tail_1000.work.selector_validation_probes <= tail_10.work.selector_validation_probes * 4,
        "tail probes must be sublinear: 10={} 1000={}",
        tail_10.work.selector_validation_probes,
        tail_1000.work.selector_validation_probes
    );
    assert!(
        unknown_probes_1000 <= unknown_probes_10 * 4,
        "unknown probes must be sublinear: 10={} 1000={}",
        unknown_probes_10,
        unknown_probes_1000
    );
    assert!(tail_1000.work.selector_validation_probes < 1000);
    assert!(unknown_probes_1000 < 1000);

    // Explicit-capture subset of 500 catalogs (all 3 real mounts plus 497
    // zero-file mounts); selected tail is inside, m997/zzzz-unknown are out.
    let mut subset_selected = vec!["a".to_string(), "a/child".to_string()];
    for index in 0..497 {
        subset_selected.push(format!("m{index:03}"));
    }
    subset_selected.push("zzz-tail".to_string());
    subset_selected.sort();
    assert_eq!(subset_selected.len(), 500);
    let subset_manifest = catalog_manifest(
        &original_manifest,
        &subset_selected,
        &real_entries,
        Some((&subset_selected, 75)),
    );
    let subset = open_with_catalog(&root, &idx, &original_manifest, subset_manifest);
    let subset_tail = run_valid(&subset, "zzz-tail", "k.c");
    assert_eq!(subset_tail.entries.len(), 20);
    assert!(subset_tail
        .entries
        .iter()
        .all(|entry| entry.path.starts_with("zzz-tail/t/")));
    let subset_bound = 2 * probe_upper_bound(500);
    assert!(
        (1..=subset_bound).contains(&subset_tail.work.selector_validation_probes),
        "subset tail probes={} bound={}",
        subset_tail.work.selector_validation_probes,
        subset_bound
    );
    let subset_parent = run_valid(&subset, "a", "k.c");
    assert_eq!(subset_parent.entries.len(), 20);
    assert!((1..=subset_bound).contains(&subset_parent.work.selector_validation_probes));
    let subset_selected_empty = run_valid(&subset, "m000", "k.c");
    assert!(subset_selected_empty.entries.is_empty());
    assert!((1..=subset_bound).contains(&subset_selected_empty.work.selector_validation_probes));
    let subset_no_hit = run_valid(&subset, "zzz-tail", "missing.c");
    assert!(subset_no_hit.entries.is_empty());
    assert_eq!(
        subset_no_hit.work.selector_validation_probes,
        subset_tail.work.selector_validation_probes
    );

    let mut outside_subset_probes = 0usize;
    for outside in ["m997", "zzzz-unknown"] {
        let error = valid_rejections(&subset, outside);
        let probes = error.selector_validation_probes();
        outside_subset_probes = outside_subset_probes.max(probes);
        assert!(
            (1..=probe_upper_bound(500)).contains(&probes),
            "subset {outside} probes={probes}"
        );
        match error {
            BasenameMountQueryError::MountNotInCapturedSelection {
                mount,
                selector_validation_probes,
            } => {
                assert_eq!(mount, outside);
                assert_eq!(selector_validation_probes, probes);
            }
            other => panic!("expected MountNotInCapturedSelection, got {other:?}"),
        }
    }

    // Post-selector validation errors carry the real selector probe count.
    let invalid_limit = subset
        .file_basename_top_k_in_mount(&pin, "zzz-tail", "k.c", Some(0))
        .unwrap_err();
    assert_eq!(
        invalid_limit.selector_validation_probes(),
        subset_tail.work.selector_validation_probes
    );
    assert!(matches!(
        invalid_limit,
        BasenameMountQueryError::InvalidLimit {
            limit: 0,
            max: MAX_BASENAME_LIMIT,
            selector_validation_probes,
        } if selector_validation_probes == subset_tail.work.selector_validation_probes
    ));
    let invalid_basename = subset
        .file_basename_top_k_in_mount(&pin, "zzz-tail", "", Some(20))
        .unwrap_err();
    assert!(matches!(
        invalid_basename,
        BasenameMountQueryError::InvalidBasename {
            selector_validation_probes,
            ..
        } if selector_validation_probes == subset_tail.work.selector_validation_probes
    ));
    // Pre-probe rejection paths are explicitly 0 selector identity probes.
    assert_eq!(
        subset
            .file_basename_top_k_in_mount("wrong-pin", "zzz-tail", "k.c", Some(20))
            .unwrap_err()
            .selector_validation_probes(),
        0
    );
    assert_eq!(
        subset
            .file_basename_top_k_in_mount(&pin, "", "k.c", Some(20))
            .unwrap_err()
            .selector_validation_probes(),
        0
    );
    assert_eq!(
        subset
            .file_basename_top_k_in_mount(&pin, "./a", "k.c", Some(20))
            .unwrap_err()
            .selector_validation_probes(),
        0
    );

    eprintln!(
        "selector probe diagnostic: M10 tail={} unknown={} (bound={}) | M1000 tail={} unknown={} (bound={}) | subset500 tail={} parent={} outside_subset={} (selected+catalog bound={})",
        tail_10.work.selector_validation_probes,
        unknown_probes_10,
        probe_upper_bound(10),
        tail_1000.work.selector_validation_probes,
        unknown_probes_1000,
        probe_upper_bound(1000),
        subset_tail.work.selector_validation_probes,
        subset_parent.work.selector_validation_probes,
        outside_subset_probes,
        subset_bound,
    );
}

const MOUNT_UNICODE_FAKE: &str = "z unused mount";
