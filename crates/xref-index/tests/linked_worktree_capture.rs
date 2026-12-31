//! Real `git worktree add` linked-worktree fixtures for #271: Git primary
//! checkout plus two linked worktrees sharing one common object store, fixed
//! capture provenance, A/B/C snapshots, standalone linked root, plain adjacent
//! directory, broken/missing gitdir copies and existing history opt-in.
//!
//! All fixtures are public temporary repositories. Commit ids are deterministic
//! (fixed author/committer identity, dates and LF file contents) and match the
//! fixed SHAs documented in docs/linked-worktree-capture.md.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use xref_index::history::{
    recent_file_history, recent_mount_file_history_for_snapshot, AuthorizedMountRoot,
    FileHistoryEntry, FileHistoryOptions, MountFileHistoryError, RENAME_BOUNDARY_NOTE,
};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::Searcher;

const MOUNT_A: &str = "mount one 空格";
const MOUNT_B: &str = "mount 二 中文";
const VENDOR: &str = "vendor/non-git";
const SAME_PATH: &str = "src/same.c";
const UNICODE_PATH: &str = "src/中文 空格+a%b.c";
const KEEP_PATH: &str = "src/keep.c";
const GONE_PATH: &str = "src/gone.c";
const B_ONLY_PATH: &str = "src/b_only.c";
const UNTRACKED_PATH: &str = "src/untracked 空格.c";

const PRIMARY_INITIAL_SHA: &str = "b0ff8438d9fa098ed35ddbeedd593e8028bd470a";
const COMMIT_A_SHA: &str = "946044385502288fdc9688e3ab4842e25652c3d5";
const COMMIT_B_SHA: &str = "7436df54be2709b07d2418bd9e1ce45c92e28188";
const COMMIT_AB_SHA: &str = "a84d7a7757a7847b5e6ad8904ede49ca5cba6029";
const BLOB_A_SAME_SHA: &str = "41e6629587b653445885abddd31395179c55bf5b";
const BLOB_B_SAME_SHA: &str = "8246b3927a8594d50e1081644ac33bd2444d4f76";
const BLOB_AB_SAME_SHA: &str = "7b7e965dbd4a521e52d64459283637491ba3bd0e";
const BLOB_A_UNICODE_SHA: &str = "6dab9889983665a91555b7144ae06bbbce62d709";
const BLOB_B_UNICODE_SHA: &str = "adf76938b910aa8516531ebedc774f9643d093aa";

const A_SAME: &str =
    "int sentinel_alpha_a(void) { return 1; }\nint call_alpha(void) { return sentinel_alpha_a(); }\n";
const B_SAME: &str =
    "int sentinel_beta_a(void) { return 2; }\nint call_beta(void) { return sentinel_beta_a(); }\n";
const AB_SAME: &str =
    "int sentinel_alpha_b(void) { return 3; }\nint call_alpha_b(void) { return sentinel_alpha_b(); }\n";
const DIRTY_SAME: &str = "int sentinel_alpha_dirty(void) { return 4; }\n";
const GONE_CONTENT: &str = "int gone_alpha(void) { return 111; }\n";
const UNTRACKED_CONTENT: &str = "int sentinel_untracked(void) { return 5; }\n";
const VENDOR_CONTENT: &str = "int sentinel_vendor(void) { return 6; }\n";

fn write_bytes(root: &Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn write(root: &Path, rel: &str, content: &str) {
    write_bytes(root, rel, content.as_bytes());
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

fn git(root: &Path, args: &[&str]) -> String {
    String::from_utf8_lossy(&git_output(root, args))
        .trim()
        .to_string()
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

struct LinkedFixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    primary: PathBuf,
    workspace: PathBuf,
    mount_a: PathBuf,
    mount_b: PathBuf,
    vendor: PathBuf,
    primary_initial: String,
    commit_a: String,
    commit_b: String,
}

impl LinkedFixture {
    fn advance_mount_a_to_b(&self) -> String {
        write(&self.mount_a, SAME_PATH, AB_SAME);
        fs::remove_file(self.mount_a.join(GONE_PATH)).unwrap();
        write(
            &self.mount_a,
            KEEP_PATH,
            "int keep_alpha_b(void) { return 13; }\n",
        );
        let commit = commit_all(&self.mount_a, "mount-a B", 1700000300);
        assert_eq!(commit, COMMIT_AB_SHA);
        assert_eq!(
            git(&self.mount_a, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "branch-a"
        );
        assert!(git(
            &self.mount_a,
            &["status", "--porcelain=v1", "--untracked-files=all"]
        )
        .is_empty());
        commit
    }

    fn make_mount_a_dirty(&self) {
        write(&self.mount_a, SAME_PATH, DIRTY_SAME);
        fs::remove_file(self.mount_a.join(KEEP_PATH)).unwrap();
        write(&self.mount_a, UNTRACKED_PATH, UNTRACKED_CONTENT);
    }
}

fn fixture() -> LinkedFixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let primary = root.join("primary");
    let workspace = root.join("workspace");
    fs::create_dir_all(&primary).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    write(
        &workspace,
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="mount one 空格" revision="branch-b"/>
             <project name="shared/project" path="mount 二 中文" revision="branch-a"/>
             <project name="vendor/project" path="vendor/non-git"/>
           </manifest>"#,
    );
    write(
        &primary,
        SAME_PATH,
        "int shared_initial(void) { return 0; }\n",
    );
    write(
        &primary,
        KEEP_PATH,
        "int keep_initial(void) { return 0; }\n",
    );
    write(
        &primary,
        UNICODE_PATH,
        "int unicode_initial(void) { return 0; }\n",
    );
    git(
        &primary,
        &["init", "-q", "-b", "main", "--object-format=sha1"],
    );
    git(&primary, &["config", "user.name", "OpenXref Test"]);
    git(
        &primary,
        &["config", "user.email", "openxref-test@example.test"],
    );
    git(&primary, &["config", "core.autocrlf", "false"]);
    git(&primary, &["config", "commit.gpgsign", "false"]);
    let primary_initial = commit_all(&primary, "primary initial", 1700000000);
    assert_eq!(primary_initial, PRIMARY_INITIAL_SHA);

    let mount_a = workspace.join(MOUNT_A);
    let mount_b = workspace.join(MOUNT_B);
    git(
        &primary,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "branch-a",
            mount_a.to_str().unwrap(),
        ],
    );
    git(
        &primary,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "branch-b",
            mount_b.to_str().unwrap(),
        ],
    );

    write(&mount_a, SAME_PATH, A_SAME);
    write(
        &mount_a,
        UNICODE_PATH,
        "int unicode_alpha_a(void) { return 11; }\n",
    );
    write(&mount_a, GONE_PATH, GONE_CONTENT);
    write(&mount_a, KEEP_PATH, "int keep_alpha(void) { return 12; }\n");
    let commit_a = commit_all(&mount_a, "mount-a A", 1700000100);
    assert_eq!(commit_a, COMMIT_A_SHA);

    write(&mount_b, SAME_PATH, B_SAME);
    write(
        &mount_b,
        UNICODE_PATH,
        "int unicode_beta_a(void) { return 22; }\n",
    );
    write(
        &mount_b,
        B_ONLY_PATH,
        "int beta_only(void) { return 222; }\n",
    );
    let commit_b = commit_all(&mount_b, "mount-b A", 1700000200);
    assert_eq!(commit_b, COMMIT_B_SHA);

    let vendor = workspace.join(VENDOR);
    write(&vendor, SAME_PATH, VENDOR_CONTENT);

    LinkedFixture {
        _tmp: tmp,
        root,
        primary,
        workspace,
        mount_a,
        mount_b,
        vendor,
        primary_initial,
        commit_a,
        commit_b,
    }
}

fn current(index: &Path) -> String {
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn manifest_for_generation(index: &Path, generation: &str) -> Value {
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

fn manifest_for(index: &Path) -> (String, Value) {
    let generation = current(index);
    (
        generation.clone(),
        manifest_for_generation(index, &generation),
    )
}

fn repository_by_mount<'a>(manifest: &'a Value, mount: &str) -> &'a Value {
    manifest["workspace_repositories"]["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["mount"] == mount)
        .unwrap_or_else(|| panic!("missing mount {mount:?}"))
}

fn tree_snapshot(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let file_type = entry.file_type().unwrap();
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if file_type.is_symlink() {
                let target = fs::read_link(&path).unwrap();
                out.insert(rel, format!("symlink:{}", target.to_string_lossy()));
            } else if file_type.is_dir() {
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

fn assert_no_host_or_declared_branch_leak(value: &Value, fx: &LinkedFixture) {
    let text = serde_json::to_string(value).unwrap();
    for forbidden in [
        fx.root.to_str().unwrap(),
        fx.primary.to_str().unwrap(),
        ".git/worktrees",
        "branch-a",
        "branch-b",
        "refs/heads/branch",
    ] {
        assert!(
            !text.contains(forbidden),
            "provenance must not leak {forbidden:?}: {text}"
        );
    }
}

fn assert_clean_mount(
    manifest: &Value,
    mount: &str,
    expected_commit: &str,
    expected_files: u64,
) -> String {
    let repo = repository_by_mount(manifest, mount);
    assert_eq!(repo["name"], "shared/project");
    assert_eq!(repo["files"], expected_files);
    assert!(repo["revision_override"].is_null());
    let source = &repo["source_revision"];
    assert_eq!(source["schema_version"], 1);
    assert_eq!(source["kind"], "git");
    assert_eq!(source["status"], "clean");
    assert_eq!(source["commit"], expected_commit);
    assert_eq!(source["observed_head"], expected_commit);
    assert_eq!(source["dirty"], false);
    let capture = &source["capture"];
    assert_eq!(capture["captured_files"], expected_files);
    assert_eq!(capture["matched_head_blobs"], expected_files);
    assert_eq!(capture["modified_in_index_count"], 0);
    assert_eq!(capture["untracked_in_index_count"], 0);
    assert_eq!(capture["worktree_dirty_count"], 0);
    assert_eq!(capture["head_before"], expected_commit);
    assert_eq!(capture["head_after"], expected_commit);
    assert_eq!(capture["head_changed_during_capture"], false);
    assert_eq!(capture["worktree_changed_during_capture"], false);
    let fingerprint = capture["source_fingerprint"].as_str().unwrap();
    assert_eq!(fingerprint.len(), 64);
    assert!(fingerprint
        .bytes()
        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')));
    fingerprint.to_string()
}

fn oracle_entries(repo: &Path, fixed_commit: &str, path: &str) -> Vec<FileHistoryEntry> {
    let rev_list = git(repo, &["rev-list", fixed_commit]);
    let mut entries = Vec::new();
    for commit in rev_list
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let changed = git_output(
            repo,
            &[
                "diff-tree",
                "--no-commit-id",
                "--name-only",
                "-r",
                "-m",
                "--root",
                "-z",
                commit,
                "--",
                path,
            ],
        );
        if changed.is_empty() {
            continue;
        }
        let raw = git_output(
            repo,
            &[
                "show",
                "-s",
                "--format=%H%x00%P%x00%an%x00%ae%x00%at%x00%ct%x00%s",
                commit,
            ],
        );
        let text = String::from_utf8_lossy(&raw)
            .trim_end_matches(['\r', '\n'])
            .to_string();
        let fields: Vec<&str> = text.split('\0').collect();
        assert_eq!(fields.len(), 7, "unexpected oracle fields: {fields:?}");
        entries.push(FileHistoryEntry {
            commit: fields[0].to_string(),
            parents: fields[1].split_whitespace().map(str::to_string).collect(),
            author_name: fields[2].to_string(),
            author_email: fields[3].to_string(),
            author_time: fields[4].parse().unwrap(),
            committer_time: fields[5].parse().unwrap(),
            subject: fields[6].to_string(),
        });
    }
    entries
}

#[test]
fn linked_worktree_layout_capture_ab_pins_and_git_oracle() {
    let fx = fixture();
    let version = git(&fx.root, &["--version"]);
    assert!(
        version.starts_with("git version "),
        "unexpected git version: {version}"
    );

    // Real git worktree layout: .git gitfile, distinct admin gitdirs, shared
    // common-dir/object store, distinct worktree HEAD/branch/clean status.
    let primary_common = fx.primary.join(".git").canonicalize().unwrap();
    let mut admin_dirs = Vec::new();
    for (mount, expected_branch, expected_commit) in [
        (&fx.mount_a, "branch-a", &fx.commit_a),
        (&fx.mount_b, "branch-b", &fx.commit_b),
    ] {
        let dot_git = mount.join(".git");
        let metadata = fs::symlink_metadata(&dot_git).unwrap();
        assert!(
            metadata.is_file(),
            "linked worktree .git must be a gitfile: {dot_git:?}"
        );
        let gitfile = fs::read_to_string(&dot_git).unwrap();
        let target = gitfile
            .trim()
            .strip_prefix("gitdir:")
            .unwrap_or_else(|| panic!("unexpected worktree gitfile: {gitfile:?}"))
            .trim();
        let target_canon = Path::new(target).canonicalize().unwrap();
        assert!(target_canon.starts_with(&primary_common));
        assert!(target_canon
            .to_string_lossy()
            .replace('\\', "/")
            .contains(".git/worktrees/"));
        admin_dirs.push(target_canon);
        assert_eq!(
            Path::new(&git(mount, &["rev-parse", "--show-toplevel"]))
                .canonicalize()
                .unwrap(),
            mount.canonicalize().unwrap()
        );
        let git_dir = git(mount, &["rev-parse", "--git-dir"]);
        let git_dir_path = Path::new(&git_dir);
        let git_dir_abs = if git_dir_path.is_absolute() {
            git_dir_path.to_path_buf()
        } else {
            mount.join(git_dir_path)
        };
        assert_eq!(
            git_dir_abs.canonicalize().unwrap(),
            admin_dirs.last().unwrap().clone()
        );
        assert_eq!(
            Path::new(&git(mount, &["rev-parse", "--absolute-git-dir"]))
                .canonicalize()
                .unwrap(),
            admin_dirs.last().unwrap().clone()
        );
        assert_eq!(
            Path::new(&git(mount, &["rev-parse", "--git-common-dir"]))
                .canonicalize()
                .unwrap(),
            primary_common
        );
        assert_eq!(
            Path::new(&git(
                mount,
                &[
                    "rev-parse",
                    "--path-format=absolute",
                    "--git-path",
                    "objects"
                ]
            ))
            .canonicalize()
            .unwrap(),
            primary_common.join("objects")
        );
        assert_eq!(git(mount, &["rev-parse", "HEAD"]), expected_commit.as_str());
        assert_eq!(
            git(mount, &["rev-parse", "--abbrev-ref", "HEAD"]),
            expected_branch
        );
        assert!(git(
            mount,
            &["status", "--porcelain=v1", "--untracked-files=all"]
        )
        .is_empty());
    }
    assert_ne!(admin_dirs[0], admin_dirs[1]);
    assert_eq!(
        git(&fx.primary, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "main"
    );
    assert_eq!(git(&fx.primary, &["rev-parse", "HEAD"]), fx.primary_initial);
    assert_ne!(fx.primary_initial, fx.commit_a);
    assert_ne!(fx.primary_initial, fx.commit_b);
    assert_ne!(fx.commit_a, fx.commit_b);
    // Shared object store: each worktree can read the sibling commit object.
    assert_eq!(
        git(&fx.mount_a, &["cat-file", "-t", &fx.commit_b]),
        "commit"
    );
    assert_eq!(
        git(&fx.mount_b, &["cat-file", "-t", &fx.commit_a]),
        "commit"
    );

    // Real Git commit/blob oracle against the fixed fixture SHAs.
    assert_eq!(
        git(&fx.primary, &["rev-parse", "HEAD"]),
        PRIMARY_INITIAL_SHA
    );
    for (repo, commit, same_blob, unicode_blob) in [
        (
            &fx.mount_a,
            &fx.commit_a,
            BLOB_A_SAME_SHA,
            BLOB_A_UNICODE_SHA,
        ),
        (
            &fx.mount_b,
            &fx.commit_b,
            BLOB_B_SAME_SHA,
            BLOB_B_UNICODE_SHA,
        ),
    ] {
        assert_eq!(
            git(repo, &["rev-parse", &format!("{commit}:{SAME_PATH}")]),
            same_blob
        );
        assert_eq!(
            git(repo, &["rev-parse", &format!("{commit}:{UNICODE_PATH}")]),
            unicode_blob
        );
        assert_eq!(
            git_output(repo, &["show", &format!("{commit}:{SAME_PATH}")]),
            fs::read(repo.join(SAME_PATH)).unwrap()
        );
        assert_eq!(
            git_output(repo, &["show", &format!("{commit}:{UNICODE_PATH}")]),
            fs::read(repo.join(UNICODE_PATH)).unwrap()
        );
    }

    let index = fx.root.join("index");
    let before_workspace = tree_snapshot(&fx.workspace);
    let before_primary = tree_snapshot(&fx.primary);

    // Snapshot A: both relative mounts captured simultaneously from the full
    // manifest; same relative path carries distinct blobs/OIDs.
    let report_a = build_index(&IndexOptions::new(&fx.workspace, &index)).unwrap();
    assert!(!report_a.noop);
    let (gen_a, manifest_a) = manifest_for(&index);
    assert_eq!(report_a.generation, gen_a);
    assert_eq!(manifest_a["source_revision"]["kind"], "directory");
    assert_eq!(manifest_a["source_revision"]["status"], "unknown");
    assert_eq!(
        manifest_a["workspace_repositories"]["repositories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|repo| repo["mount"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec![MOUNT_A, MOUNT_B, VENDOR]
    );
    let fingerprint_a_a = assert_clean_mount(&manifest_a, MOUNT_A, &fx.commit_a, 4);
    let fingerprint_b_a = assert_clean_mount(&manifest_a, MOUNT_B, &fx.commit_b, 4);
    assert_ne!(fingerprint_a_a, fingerprint_b_a);
    let vendor = repository_by_mount(&manifest_a, VENDOR);
    assert_eq!(vendor["name"], "vendor/project");
    assert_eq!(vendor["files"], 1);
    assert_eq!(vendor["source_revision"]["kind"], "directory");
    assert_eq!(vendor["source_revision"]["status"], "unknown");
    assert!(vendor["source_revision"]["commit"].is_null());
    assert!(vendor["source_revision"]["observed_head"].is_null());
    assert!(vendor["source_revision"]["dirty"].is_null());
    assert_no_host_or_declared_branch_leak(&manifest_a["workspace_repositories"], &fx);
    assert_eq!(
        tree_snapshot(&fx.workspace),
        before_workspace,
        "capturing snapshot A must not modify worktrees, gitfiles, refs or objects"
    );
    assert_eq!(
        tree_snapshot(&fx.primary),
        before_primary,
        "capturing snapshot A must not modify primary checkout or .git metadata"
    );
    assert!(!fx
        .primary
        .join(".git/worktrees/mount-one-空格/index.lock")
        .exists());
    assert!(!fx
        .primary
        .join(".git/worktrees/mount-二-中文/index.lock")
        .exists());

    let searcher_a = Searcher::open(&fx.workspace, &index).unwrap();
    let metadata_a = searcher_a
        .workspace_repositories_metadata()
        .unwrap()
        .clone();
    assert_eq!(
        searcher_a
            .read_file(&format!("{MOUNT_A}/{SAME_PATH}"))
            .unwrap(),
        fs::read(fx.mount_a.join(SAME_PATH)).unwrap()
    );
    assert_eq!(
        searcher_a
            .read_file(&format!("{MOUNT_B}/{SAME_PATH}"))
            .unwrap(),
        fs::read(fx.mount_b.join(SAME_PATH)).unwrap()
    );
    assert_ne!(
        searcher_a
            .read_file(&format!("{MOUNT_A}/{SAME_PATH}"))
            .unwrap(),
        searcher_a
            .read_file(&format!("{MOUNT_B}/{SAME_PATH}"))
            .unwrap()
    );
    let manifest_a_bytes =
        fs::read(index.join("generations").join(&gen_a).join("manifest.json")).unwrap();

    // Snapshot B: move only branch-a (modify + delete tracked files); mount B
    // and old A snapshot/model stay fixed.
    let before_workspace_b = tree_snapshot(&fx.workspace);
    let before_primary_b = tree_snapshot(&fx.primary);
    let commit_ab = fx.advance_mount_a_to_b();
    assert_ne!(commit_ab, fx.commit_a);
    assert_eq!(
        git(
            &fx.mount_a,
            &["rev-parse", &format!("{commit_ab}:{SAME_PATH}")]
        ),
        BLOB_AB_SAME_SHA
    );
    let before_workspace_b_capture = tree_snapshot(&fx.workspace);
    let before_primary_b_capture = tree_snapshot(&fx.primary);
    assert_ne!(before_workspace_b, before_workspace_b_capture);
    assert_ne!(before_primary_b, before_primary_b_capture);
    let report_b = build_index(&IndexOptions::new(&fx.workspace, &index)).unwrap();
    assert!(
        !report_b.noop,
        "moved linked branch must publish snapshot B"
    );
    let (gen_b, manifest_b) = manifest_for(&index);
    assert_ne!(gen_a, gen_b);
    assert_eq!(report_b.generation, gen_b);
    let fingerprint_a_b = assert_clean_mount(&manifest_b, MOUNT_A, &commit_ab, 3);
    let fingerprint_b_b = assert_clean_mount(&manifest_b, MOUNT_B, &fx.commit_b, 4);
    assert_ne!(fingerprint_a_b, fingerprint_b_b);
    assert_ne!(fingerprint_a_a, fingerprint_a_b);
    assert_eq!(fingerprint_b_a, fingerprint_b_b);
    assert_no_host_or_declared_branch_leak(&manifest_b["workspace_repositories"], &fx);
    assert_eq!(
        tree_snapshot(&fx.workspace),
        before_workspace_b_capture,
        "capturing snapshot B must not modify worktrees, gitfiles, refs or objects"
    );
    assert_eq!(tree_snapshot(&fx.primary), before_primary_b_capture);
    assert_eq!(
        fs::read(index.join("generations").join(&gen_a).join("manifest.json")).unwrap(),
        manifest_a_bytes,
        "snapshot A manifest must stay byte-identical after B"
    );
    assert_eq!(searcher_a.generation(), gen_a);
    assert_eq!(
        searcher_a.workspace_repositories_metadata().unwrap(),
        &metadata_a
    );
    assert_eq!(
        searcher_a
            .read_file(&format!("{MOUNT_A}/{SAME_PATH}"))
            .unwrap(),
        A_SAME.as_bytes()
    );
    assert_eq!(
        searcher_a
            .read_file(&format!("{MOUNT_A}/{GONE_PATH}"))
            .unwrap(),
        GONE_CONTENT.as_bytes()
    );

    let searcher_b = Searcher::open(&fx.workspace, &index).unwrap();
    assert_eq!(searcher_b.generation(), gen_b);
    assert_eq!(
        searcher_b
            .read_file(&format!("{MOUNT_A}/{SAME_PATH}"))
            .unwrap(),
        AB_SAME.as_bytes()
    );
    assert!(searcher_b
        .read_file(&format!("{MOUNT_A}/{GONE_PATH}"))
        .is_err());
    assert_eq!(
        searcher_b
            .read_file(&format!("{MOUNT_A}/{UNICODE_PATH}"))
            .unwrap(),
        fs::read(fx.mount_a.join(UNICODE_PATH)).unwrap()
    );
    assert_eq!(
        searcher_b
            .read_file(&format!("{MOUNT_B}/{SAME_PATH}"))
            .unwrap(),
        B_SAME.as_bytes()
    );
    let manifest_b_bytes =
        fs::read(index.join("generations").join(&gen_b).join("manifest.json")).unwrap();

    // Snapshot C: dirty captured bytes with tracked modification/deletion and
    // untracked file; clean sibling stays at its actual commit; vendor unknown.
    fx.make_mount_a_dirty();
    let before_workspace_c = tree_snapshot(&fx.workspace);
    let before_primary_c = tree_snapshot(&fx.primary);
    let report_c = build_index(&IndexOptions::new(&fx.workspace, &index)).unwrap();
    assert!(!report_c.noop);
    let (gen_c, manifest_c) = manifest_for(&index);
    assert_ne!(gen_c, gen_b);
    assert_eq!(report_c.generation, gen_c);
    let dirty_a = repository_by_mount(&manifest_c, MOUNT_A);
    assert_eq!(dirty_a["files"], 3);
    let dirty = &dirty_a["source_revision"];
    assert_eq!(dirty["schema_version"], 1);
    assert_eq!(dirty["kind"], "git");
    assert_eq!(dirty["status"], "dirty");
    assert!(dirty["commit"].is_null());
    assert_eq!(dirty["observed_head"], commit_ab.as_str());
    assert_eq!(dirty["dirty"], true);
    let dirty_capture = &dirty["capture"];
    assert_eq!(dirty_capture["captured_files"], 3);
    assert_eq!(dirty_capture["matched_head_blobs"], 1);
    assert_eq!(dirty_capture["modified_in_index_count"], 1);
    assert_eq!(dirty_capture["modified_in_index"][0], SAME_PATH);
    assert_eq!(dirty_capture["untracked_in_index_count"], 1);
    assert_eq!(dirty_capture["untracked_in_index"][0], UNTRACKED_PATH);
    assert!(dirty_capture["worktree_dirty_count"].as_u64().unwrap() >= 3);
    let dirty_sample = serde_json::to_string(&dirty_capture["worktree_dirty_sample"]).unwrap();
    for expected in [
        format!(" M {SAME_PATH}"),
        format!(" D {KEEP_PATH}"),
        format!("?? {UNTRACKED_PATH}"),
    ] {
        assert!(
            dirty_sample.contains(&expected),
            "dirty sample missing {expected:?}: {dirty_sample}"
        );
    }
    assert_eq!(dirty_capture["head_before"], commit_ab.as_str());
    assert_eq!(dirty_capture["head_after"], commit_ab.as_str());
    assert_eq!(dirty_capture["head_changed_during_capture"], false);
    assert_eq!(dirty_capture["worktree_changed_during_capture"], false);
    let fingerprint_b_c = assert_clean_mount(&manifest_c, MOUNT_B, &fx.commit_b, 4);
    assert_eq!(fingerprint_b_b, fingerprint_b_c);
    let vendor_c = repository_by_mount(&manifest_c, VENDOR);
    assert_eq!(vendor_c["source_revision"]["kind"], "directory");
    assert_eq!(vendor_c["source_revision"]["status"], "unknown");
    assert_no_host_or_declared_branch_leak(&manifest_c["workspace_repositories"], &fx);
    assert_eq!(tree_snapshot(&fx.workspace), before_workspace_c);
    assert_eq!(tree_snapshot(&fx.primary), before_primary_c);

    // Old pinned snapshots and manifests remain immutable after C.
    assert_eq!(
        fs::read(index.join("generations").join(&gen_a).join("manifest.json")).unwrap(),
        manifest_a_bytes
    );
    assert_eq!(
        fs::read(index.join("generations").join(&gen_b).join("manifest.json")).unwrap(),
        manifest_b_bytes
    );
    assert_eq!(
        searcher_a.workspace_repositories_metadata().unwrap(),
        &metadata_a
    );
    assert_eq!(
        searcher_a
            .read_file(&format!("{MOUNT_A}/{SAME_PATH}"))
            .unwrap(),
        A_SAME.as_bytes()
    );
    let searcher_c = Searcher::open(&fx.workspace, &index).unwrap();
    assert_eq!(searcher_c.generation(), gen_c);
    assert_eq!(
        searcher_c
            .read_file(&format!("{MOUNT_A}/{SAME_PATH}"))
            .unwrap(),
        DIRTY_SAME.as_bytes()
    );
    assert!(searcher_c
        .read_file(&format!("{MOUNT_A}/{KEEP_PATH}"))
        .is_err());
    assert_eq!(
        searcher_c
            .read_file(&format!("{MOUNT_A}/{UNTRACKED_PATH}"))
            .unwrap(),
        UNTRACKED_CONTENT.as_bytes()
    );
    // Current live branch still has its real HEAD OID; dirty capture never
    // replaced observed_head with a sibling/declared branch or commit.
    assert_eq!(git(&fx.mount_a, &["rev-parse", "HEAD"]), commit_ab);
    assert_eq!(git(&fx.mount_a, &["rev-parse", "branch-b"]), fx.commit_b);
    assert_eq!(git(&fx.mount_b, &["rev-parse", "HEAD"]), fx.commit_b);
}

#[test]
fn standalone_linked_root_and_plain_adjacent_directory_capture_directly() {
    let fx = fixture();
    let index = fx.root.join("index-standalone");

    // Direct capture of a linked worktree root (no .repo manifest): top-level
    // provenance uses the linked worktree's actual HEAD, not primary/sibling.
    let report = build_index(&IndexOptions::new(&fx.mount_a, &index)).unwrap();
    assert!(!report.noop);
    let (gen_a, manifest_a) = manifest_for(&index);
    assert_eq!(report.generation, gen_a);
    assert!(manifest_a.get("workspace_repositories").is_none());
    let source = &manifest_a["source_revision"];
    assert_eq!(source["kind"], "git");
    assert_eq!(source["status"], "clean");
    assert_eq!(source["commit"], fx.commit_a.as_str());
    assert_eq!(source["observed_head"], fx.commit_a.as_str());
    assert_eq!(source["dirty"], false);
    assert_eq!(source["capture"]["captured_files"], 4);
    assert_eq!(source["capture"]["matched_head_blobs"], 4);
    assert_eq!(source["capture"]["worktree_dirty_count"], 0);
    let provenance_text = serde_json::to_string(&manifest_a["source_revision"]).unwrap();
    for forbidden in [
        fx.root.to_str().unwrap(),
        fx.primary.to_str().unwrap(),
        ".git/worktrees",
        "branch-a",
        "branch-b",
    ] {
        assert!(
            !provenance_text.contains(forbidden),
            "standalone provenance leaked {forbidden:?}: {provenance_text}"
        );
    }
    let reader_a = Searcher::open(&fx.mount_a, &index).unwrap();
    assert_eq!(
        reader_a.source_revision_metadata().unwrap()["commit"],
        fx.commit_a.as_str()
    );
    assert_eq!(
        reader_a.read_file(SAME_PATH).unwrap(),
        fs::read(fx.mount_a.join(SAME_PATH)).unwrap()
    );
    assert_eq!(
        reader_a.read_file(UNICODE_PATH).unwrap(),
        fs::read(fx.mount_a.join(UNICODE_PATH)).unwrap()
    );
    assert_eq!(
        reader_a.read_file(GONE_PATH).unwrap(),
        "int gone_alpha(void) { return 111; }\n".as_bytes()
    );

    // Dirty direct capture of the same standalone linked root stays dirty and
    // never claims an exact commit.
    write(
        &fx.mount_a,
        SAME_PATH,
        "int standalone_dirty(void) { return 7; }\n",
    );
    let report_dirty = build_index(&IndexOptions::new(&fx.mount_a, &index)).unwrap();
    assert!(!report_dirty.noop);
    let (_, manifest_dirty) = manifest_for(&index);
    let dirty = &manifest_dirty["source_revision"];
    assert_eq!(dirty["status"], "dirty");
    assert!(dirty["commit"].is_null());
    assert_eq!(dirty["observed_head"], fx.commit_a.as_str());
    assert_eq!(dirty["dirty"], true);
    assert_eq!(dirty["capture"]["modified_in_index_count"], 1);
    assert_eq!(dirty["capture"]["modified_in_index"][0], SAME_PATH);
    assert_eq!(
        reader_a.source_revision_metadata().unwrap()["status"],
        "clean"
    );

    // Ordinary no-Git directory adjacent to the linked worktrees (mapped as a
    // workspace mount there, captured directly here): honest directory unknown.
    let plain_index = fx.root.join("index-plain");
    build_index(&IndexOptions::new(&fx.vendor, &plain_index)).unwrap();
    let (_, manifest_plain) = manifest_for(&plain_index);
    let plain = &manifest_plain["source_revision"];
    assert_eq!(plain["kind"], "directory");
    assert_eq!(plain["status"], "unknown");
    assert!(plain["commit"].is_null());
    assert!(plain["observed_head"].is_null());
    assert!(plain["dirty"].is_null());
    assert!(plain["reason"]
        .as_str()
        .unwrap()
        .contains("not a git work tree"));
    let plain_reader = Searcher::open(&fx.vendor, &plain_index).unwrap();
    assert_eq!(
        plain_reader.read_file(SAME_PATH).unwrap(),
        VENDOR_CONTENT.as_bytes()
    );
}

#[test]
fn invalid_or_missing_worktree_gitdir_copies_are_unknown_not_primary() {
    let fx = fixture();
    let before_workspace = tree_snapshot(&fx.workspace);
    let before_primary_git = tree_snapshot(&fx.primary.join(".git"));

    // Public temporary copy of both worktree trees with deliberately broken /
    // missing gitdir and a plain no-Git copy; original source is never edited.
    let copy_ws = fx.root.join("copy workspace 空格");
    fs::create_dir_all(&copy_ws).unwrap();
    write(
        &copy_ws,
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="broken-missing"/>
             <project name="shared/project" path="broken-garbage"/>
             <project name="vendor/project" path="plain-no-git"/>
           </manifest>"#,
    );
    for (dest, content) in [
        (
            "broken-missing",
            fs::read(fx.mount_a.join(SAME_PATH)).unwrap(),
        ),
        (
            "broken-garbage",
            fs::read(fx.mount_b.join(SAME_PATH)).unwrap(),
        ),
        ("plain-no-git", fs::read(fx.vendor.join(SAME_PATH)).unwrap()),
    ] {
        write_bytes(&copy_ws, &format!("{dest}/{SAME_PATH}"), &content);
    }
    let missing_gitdir = copy_ws.join("missing-worktree-gitdir");
    assert!(!missing_gitdir.exists());
    write(
        &copy_ws,
        "broken-missing/.git",
        &format!("gitdir: {}\n", missing_gitdir.to_string_lossy()),
    );
    write(&copy_ws, "broken-garbage/.git", "this is not a gitdir\n");
    let before_copy = tree_snapshot(&copy_ws);

    let copy_index = fx.root.join("index-copy");
    building_copy_must_succeed(&copy_ws, &copy_index);
    let (_, manifest_copy) = manifest_for(&copy_index);
    assert_eq!(
        manifest_copy["workspace_repositories"]["repositories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|repo| repo["mount"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["broken-garbage", "broken-missing", "plain-no-git"]
    );
    for mount in ["broken-missing", "broken-garbage"] {
        let repo = repository_by_mount(&manifest_copy, mount);
        assert_eq!(repo["name"], "shared/project");
        assert_eq!(repo["files"], 1);
        assert_eq!(repo["source_revision"]["kind"], "unknown");
        assert_eq!(repo["source_revision"]["status"], "unknown");
        assert!(repo["source_revision"]["commit"].is_null());
        assert!(repo["source_revision"]["observed_head"].is_null());
        assert!(repo["source_revision"]["dirty"].is_null());
        assert!(repo["source_revision"]["reason"]
            .as_str()
            .unwrap()
            .contains("could not be verified as a Git work tree root"));
        assert_eq!(repo["source_revision"]["capture"]["captured_files"], 1);
        assert!(repo["source_revision"]["capture"]
            .get("matched_head_blobs")
            .is_none());
    }
    let plain = repository_by_mount(&manifest_copy, "plain-no-git");
    assert_eq!(plain["name"], "vendor/project");
    assert_eq!(plain["source_revision"]["kind"], "directory");
    assert_eq!(plain["source_revision"]["status"], "unknown");
    assert!(plain["source_revision"]["commit"].is_null());
    assert!(plain["source_revision"]["observed_head"].is_null());
    let copy_text = serde_json::to_string(&manifest_copy["workspace_repositories"]).unwrap();
    for forbidden in [
        fx.root.to_str().unwrap(),
        fx.primary.to_str().unwrap(),
        missing_gitdir.to_str().unwrap(),
        ".git/worktrees",
        fx.primary_initial.as_str(),
        fx.commit_a.as_str(),
        fx.commit_b.as_str(),
        "branch-a",
        "branch-b",
    ] {
        assert!(
            !copy_text.contains(forbidden),
            "broken-gitdir provenance leaked/inherited {forbidden:?}: {copy_text}"
        );
    }
    assert_eq!(
        tree_snapshot(&copy_ws),
        before_copy,
        "capture must not modify copied source or its gitfiles"
    );

    // Direct capture of a broken standalone copy also continues honestly as
    // unknown and never reports the external primary HEAD.
    let broken_root_index = fx.root.join("index-broken-root");
    building_copy_must_succeed(&copy_ws.join("broken-missing"), &broken_root_index);
    let (_, manifest_broken_root) = manifest_for(&broken_root_index);
    let broken_source = &manifest_broken_root["source_revision"];
    assert_eq!(broken_source["kind"], "git");
    assert_eq!(broken_source["status"], "unknown");
    assert!(broken_source["commit"].is_null());
    assert!(broken_source["observed_head"].is_null());
    assert!(broken_source["dirty"].is_null());
    assert_ne!(broken_source["observed_head"], fx.primary_initial.as_str());

    // Broken/no-Git directories placed inside the primary worktree must not
    // inherit the enclosing primary repository or modify its metadata.
    let inside_broken = fx.primary.join("inside-broken");
    write(
        &inside_broken,
        SAME_PATH,
        "int inside_broken(void) { return 8; }\n",
    );
    let inside_missing = fx.primary.join("inside-missing-gitdir");
    write(
        &inside_broken,
        ".git",
        &format!("gitdir: {}\n", inside_missing.to_string_lossy()),
    );
    let inside_plain = fx.primary.join("inside-plain");
    write(
        &inside_plain,
        SAME_PATH,
        "int inside_plain(void) { return 9; }\n",
    );
    // Sanity oracle: Git itself would resolve the plain subdirectory to the
    // enclosing primary, proving the production source probe must not do so.
    assert_eq!(
        Path::new(&git(&inside_plain, &["rev-parse", "--show-toplevel"]))
            .canonicalize()
            .unwrap(),
        fx.primary.canonicalize().unwrap()
    );
    let inside_broken_index = fx.root.join("index-inside-broken");
    building_copy_must_succeed(&inside_broken, &inside_broken_index);
    let (_, inside_broken_manifest) = manifest_for(&inside_broken_index);
    let inside_broken_source = &inside_broken_manifest["source_revision"];
    assert_eq!(inside_broken_source["kind"], "git");
    assert_eq!(inside_broken_source["status"], "unknown");
    assert!(inside_broken_source["commit"].is_null());
    assert!(inside_broken_source["observed_head"].is_null());
    assert!(inside_broken_source["dirty"].is_null());
    let inside_plain_index = fx.root.join("index-inside-plain");
    building_copy_must_succeed(&inside_plain, &inside_plain_index);
    let (_, inside_plain_manifest) = manifest_for(&inside_plain_index);
    let inside_plain_source = &inside_plain_manifest["source_revision"];
    assert_eq!(inside_plain_source["kind"], "directory");
    assert_eq!(inside_plain_source["status"], "unknown");
    assert!(inside_plain_source["commit"].is_null());
    assert!(inside_plain_source["observed_head"].is_null());
    assert!(inside_plain_source["dirty"].is_null());

    assert_eq!(tree_snapshot(&fx.workspace), before_workspace);
    assert_eq!(
        tree_snapshot(&fx.primary.join(".git")),
        before_primary_git,
        "negative-copy captures must not modify primary Git metadata/objects"
    );
}

fn building_copy_must_succeed(root: &Path, index: &Path) {
    // Capture may continue for broken layout, but must classify it as unknown.
    build_index(&IndexOptions::new(root, index)).unwrap();
}

#[test]
fn linked_worktree_history_old_pin_binds_root_and_rejects_same_oid_alternate() {
    let fx = fixture();
    let index = fx.root.join("index-history");
    let options = FileHistoryOptions::default();

    // Snapshot A is published first, then branch-a advances and snapshot B is
    // published; A is now an old fixed pin while live HEADs differ.
    build_index(&IndexOptions::new(&fx.workspace, &index)).unwrap();
    let (gen_a, manifest_a) = manifest_for(&index);
    let searcher_a = Searcher::open(&fx.workspace, &index).unwrap();
    let commit_ab = fx.advance_mount_a_to_b();
    build_index(&IndexOptions::new(&fx.workspace, &index)).unwrap();
    let (gen_b, manifest_b) = manifest_for(&index);
    assert_ne!(gen_a, gen_b);
    assert_eq!(
        repository_by_mount(&manifest_b, MOUNT_A)["source_revision"]["commit"],
        commit_ab.as_str()
    );
    assert_eq!(
        repository_by_mount(&manifest_a, MOUNT_A)["source_revision"]["commit"],
        fx.commit_a.as_str()
    );

    // A same-OID alternate checkout at another path (clone detached at A's
    // commit) has identical objects/blob content but a different canonical root.
    let alternate = fx.root.join("alternate same oid 空格");
    let primary_arg = fx.primary.to_string_lossy().into_owned();
    let alternate_arg = alternate.to_string_lossy().into_owned();
    git(&fx.root, &["clone", "-q", &primary_arg, &alternate_arg]);
    git(&alternate, &["checkout", "-q", "--detach", &fx.commit_a]);
    assert_eq!(git(&alternate, &["rev-parse", "HEAD"]), fx.commit_a);
    assert_eq!(
        git(&alternate, &["rev-parse", &format!("HEAD:{SAME_PATH}")]),
        BLOB_A_SAME_SHA
    );
    assert_eq!(
        git_output(&alternate, &["show", &format!("HEAD:{SAME_PATH}")]),
        A_SAME.as_bytes()
    );

    let auth = vec![
        AuthorizedMountRoot {
            mount: MOUNT_A.to_string(),
            repo_root: fx.mount_a.clone(),
        },
        AuthorizedMountRoot {
            mount: MOUNT_B.to_string(),
            repo_root: fx.mount_b.clone(),
        },
    ];
    let before_workspace = tree_snapshot(&fx.workspace);
    let before_primary = tree_snapshot(&fx.primary);
    let before_index = tree_snapshot(&index);

    // Real old pin A succeeds for both linked mounts, binding the authorized
    // linked root with the actual recorded commit and native Git oracle.
    let oracle_a = oracle_entries(&fx.mount_a, &fx.commit_a, SAME_PATH);
    let oracle_b = oracle_entries(&fx.mount_b, &fx.commit_b, SAME_PATH);
    let history_a = recent_mount_file_history_for_snapshot(
        &searcher_a,
        &gen_a,
        &format!("{MOUNT_A}/{SAME_PATH}"),
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(history_a.snapshot.snapshot_id, gen_a);
    assert_eq!(history_a.mount, MOUNT_A);
    assert_eq!(history_a.project_name, "shared/project");
    assert_eq!(history_a.recorded_commit, fx.commit_a);
    assert_eq!(history_a.workspace_path, format!("{MOUNT_A}/{SAME_PATH}"));
    assert_eq!(history_a.repo_relative_path, SAME_PATH);
    assert_eq!(history_a.history.recorded_commit, fx.commit_a);
    assert_eq!(history_a.history.entries, oracle_a);
    assert_eq!(history_a.history.rename_boundary_note, RENAME_BOUNDARY_NOTE);
    assert!(!history_a.history.renames_followed);
    assert!(history_a
        .history
        .entries
        .iter()
        .all(|entry| entry.commit != commit_ab && entry.commit != fx.commit_b));

    let history_b = recent_mount_file_history_for_snapshot(
        &searcher_a,
        &gen_a,
        &format!("{MOUNT_B}/{SAME_PATH}"),
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(history_b.mount, MOUNT_B);
    assert_eq!(history_b.recorded_commit, fx.commit_b);
    assert_eq!(history_b.history.entries, oracle_b);
    assert_ne!(history_a.recorded_commit, history_b.recorded_commit);
    assert_ne!(history_a.history.entries, history_b.history.entries);

    // Unicode/space path inside the linked mount works literally.
    let unicode_file = fs::read_to_string(fx.mount_a.join(UNICODE_PATH)).unwrap();
    let unicode_history = recent_mount_file_history_for_snapshot(
        &searcher_a,
        &gen_a,
        &format!("{MOUNT_A}/{UNICODE_PATH}"),
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(unicode_history.recorded_commit, fx.commit_a);
    assert_eq!(unicode_history.repo_relative_path, UNICODE_PATH);
    assert!(!unicode_file.is_empty());

    // Standalone history on the linked worktree root itself also works.
    let standalone_manifest = &manifest_a;
    let standalone_history = recent_file_history(
        &fx.mount_a,
        repository_by_mount(standalone_manifest, MOUNT_A)["source_revision"]["commit"]
            .as_str()
            .unwrap(),
        SAME_PATH,
        options,
    )
    .unwrap();
    assert_eq!(standalone_history.recorded_commit, fx.commit_a);
    assert_eq!(standalone_history.entries, oracle_a);

    // Same-OID wrong root (alternate), sibling root, wrong pin and mixed
    // mount/root mappings all fail closed before any Git query.
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher_a,
            &gen_a,
            &format!("{MOUNT_A}/{SAME_PATH}"),
            &[AuthorizedMountRoot {
                mount: MOUNT_A.to_string(),
                repo_root: alternate.clone(),
            }],
            options
        ),
        Err(MountFileHistoryError::MountRootMismatch { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher_a,
            &gen_a,
            &format!("{MOUNT_A}/{SAME_PATH}"),
            &[AuthorizedMountRoot {
                mount: MOUNT_A.to_string(),
                repo_root: fx.mount_b.clone(),
            }],
            options
        ),
        Err(MountFileHistoryError::MountRootMismatch { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher_a,
            &gen_b,
            &format!("{MOUNT_A}/{SAME_PATH}"),
            &auth,
            options
        ),
        Err(MountFileHistoryError::SnapshotMismatch { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher_a,
            &gen_a,
            &format!("{MOUNT_A}/{SAME_PATH}"),
            &[AuthorizedMountRoot {
                mount: MOUNT_B.to_string(),
                repo_root: fx.mount_b.clone(),
            }],
            options
        ),
        Err(MountFileHistoryError::MountNotAuthorized { .. })
    ));

    // Queries are read-only: source worktrees, gitfiles, primary .git/objects
    // and the fixed index generations/CURRENT are byte-identical.
    assert_eq!(tree_snapshot(&fx.workspace), before_workspace);
    assert_eq!(tree_snapshot(&fx.primary), before_primary);
    assert_eq!(tree_snapshot(&index), before_index);
    assert!(!fx
        .primary
        .join(".git/worktrees/mount-one-空格/index.lock")
        .exists());
    assert!(!fx
        .primary
        .join(".git/worktrees/mount-二-中文/index.lock")
        .exists());
}
