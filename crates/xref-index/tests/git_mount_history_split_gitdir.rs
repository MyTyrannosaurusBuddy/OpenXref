//! Real `git init --separate-git-dir` control for #268: Git metadata lives
//! outside the mount directory, while fixed capture, mount authorization and
//! the bounded read-only history core must keep their #261 guarantees.
//!
//! This is the portable three-platform control. The Linux-only official
//! `repo init/sync` split `.repo/projects` + `.repo/project-objects` fixture is
//! covered separately by `tools/verify_repo_split_layout.py` and
//! `docs/repo-split-layout.md`; this test does not pretend to be that layout.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use xref_index::history::{
    recent_file_history, recent_mount_file_history_for_snapshot, AuthorizedMountRoot,
    FileHistoryEntry, FileHistoryOptions, HistoryError, MountFileHistoryError,
    RENAME_BOUNDARY_NOTE,
};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::Searcher;

const SAME_PATH: &str = "src/same.c";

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

fn init_separate_repo(mount: &Path, git_dir: &Path, name: &str, email: &str) {
    fs::create_dir_all(mount).unwrap();
    if let Some(parent) = git_dir.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    git(
        mount,
        &[
            "init",
            "-q",
            "--separate-git-dir",
            git_dir.to_str().unwrap(),
        ],
    );
    git(mount, &["config", "user.email", email]);
    git(mount, &["config", "user.name", name]);
    git(mount, &["config", "core.autocrlf", "false"]);
    git(mount, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn manifest_for(index: &Path) -> (String, Value) {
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
    (generation, manifest)
}

fn open_searcher(root: &Path, index: &Path, generation: &str) -> Searcher {
    Searcher::open_generation(root, index, generation).unwrap()
}

fn repository<'a>(manifest: &'a Value, mount: &str) -> &'a Value {
    manifest["workspace_repositories"]["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["mount"] == mount)
        .unwrap_or_else(|| panic!("mount {mount:?} missing"))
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

fn assert_matches_oracle_and_core(
    response: &xref_index::history::MountFileHistory,
    expected_commit: &str,
    expected_path: &str,
    oracle: &[FileHistoryEntry],
    core: &xref_index::history::FileHistory,
) {
    assert_eq!(response.recorded_commit, expected_commit);
    assert_eq!(response.history.recorded_commit, expected_commit);
    assert_eq!(response.repo_relative_path, expected_path);
    assert_eq!(response.history.path, expected_path);
    assert_eq!(response.history, *core);
    assert_eq!(response.history.entries, oracle);
    assert!(!response.history.renames_followed);
    assert_eq!(response.history.rename_boundary_note, RENAME_BOUNDARY_NOTE);
    assert!(response.history.complete);
    assert!(!response.history.truncated);
    assert!(!response.history.shallow);
    assert!(response.history.incomplete_reasons.is_empty());
}

struct EnvGuard {
    key: &'static str,
    original: Option<OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let original = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, original }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.original {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

fn builtin_commands(trace: &str) -> Vec<String> {
    trace
        .lines()
        .filter_map(|line| line.split("trace: built-in: git ").nth(1))
        .filter_map(|rest| {
            let mut tokens = rest.split_whitespace();
            loop {
                match tokens.next()? {
                    "--no-optional-locks" | "--literal-pathspecs" => continue,
                    "-C" => {
                        tokens.next()?;
                    }
                    token => return Some(token.to_string()),
                }
            }
        })
        .collect()
}

fn command_count(trace_path: &Path, command: &str) -> usize {
    let trace = fs::read_to_string(trace_path).unwrap_or_default();
    builtin_commands(&trace)
        .iter()
        .filter(|token| token.as_str() == command)
        .count()
}

fn assert_no_forbidden_trace(trace: &str) {
    let commands = builtin_commands(trace);
    for forbidden in [
        "status",
        "checkout",
        "switch",
        "fetch",
        "pull",
        "push",
        "reset",
        "restore",
        "commit",
        "add",
        "gc",
        "prune",
        "repack",
        "pack-objects",
        "worktree",
        "stash",
        "clean",
    ] {
        let count = commands
            .iter()
            .filter(|command| command.as_str() == forbidden)
            .count();
        assert_eq!(
            count, 0,
            "history query must not run `git {forbidden}`:\n{trace}"
        );
    }
    assert!(!trace.to_ascii_lowercase().contains("git-remote-"));
    assert!(!trace.contains("rev-parse HEAD"));
    assert!(!trace.contains("rev-parse --verify HEAD"));
}

#[test]
fn separate_git_dir_keeps_fixed_capture_authorization_and_read_only_history() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("workspace");
    let index = tmp.path().join("index");
    let state_root = tmp.path().join("separate-git-state");
    fs::create_dir_all(&workspace).unwrap();
    write(
        &workspace,
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="mount-one" revision="declared/main-one"/>
             <project name="shared/project" path="mount-two" revision="declared/main-two"/>
             <project name="vendor/project" path="vendor/non-git"/>
           </manifest>"#,
    );

    let mount_one = workspace.join("mount-one");
    let mount_two = workspace.join("mount-two");
    let git_dir_one = state_root.join("mount-one.git");
    let git_dir_two = state_root.join("mount-two.git");
    init_separate_repo(&mount_one, &git_dir_one, "Mount One", "one@example.test");
    init_separate_repo(&mount_two, &git_dir_two, "Mount Two", "two@example.test");

    // The real Git metadata is outside the mount (and outside the workspace);
    // each mount only has a regular `.git` gitfile pointing at it.
    for (mount, git_dir) in [(&mount_one, &git_dir_one), (&mount_two, &git_dir_two)] {
        let dot_git = mount.join(".git");
        let metadata = fs::symlink_metadata(&dot_git).unwrap();
        assert!(
            metadata.is_file(),
            "expected .git gitfile, got {metadata:?}"
        );
        let text = fs::read_to_string(&dot_git).unwrap();
        let target = text
            .trim()
            .strip_prefix("gitdir:")
            .unwrap_or_else(|| panic!("unexpected .git gitfile: {text:?}"))
            .trim();
        assert_eq!(
            Path::new(target).canonicalize().unwrap(),
            git_dir.canonicalize().unwrap()
        );
        assert!(!git_dir.starts_with(&workspace));
        assert!(!git_dir.starts_with(mount));
        assert_eq!(
            Path::new(&git(mount, &["rev-parse", "--show-toplevel"]))
                .canonicalize()
                .unwrap(),
            mount.canonicalize().unwrap()
        );
        assert_eq!(
            Path::new(&git(mount, &["rev-parse", "--absolute-git-dir"]))
                .canonicalize()
                .unwrap(),
            git_dir.canonicalize().unwrap()
        );
        assert_eq!(
            Path::new(&git(mount, &["rev-parse", "--git-common-dir"]))
                .canonicalize()
                .unwrap(),
            git_dir.canonicalize().unwrap()
        );
        assert_eq!(
            git(mount, &["rev-parse", "--is-shallow-repository"]),
            "false"
        );
        assert!(git_dir.join("objects").is_dir());
        assert!(!mount.join(".git").join("objects").exists());
    }

    write(&mount_one, SAME_PATH, "int shared_fn(void) { return 1; }\n");
    write(
        &mount_one,
        "src/中文 空格+a%b.c",
        "int unicode_one(void) { return 1; }\n",
    );
    let _one_initial = commit_all(&mount_one, "one initial");
    write(
        &mount_one,
        SAME_PATH,
        "int shared_fn(void) { return 11; }\n",
    );
    let _one_edit = commit_all(&mount_one, "one edit to 11");
    write(&mount_one, "README.md", "mount one split readme\n");
    let _one_unrelated = commit_all(&mount_one, "one unrelated readme");
    write(
        &mount_one,
        SAME_PATH,
        "int shared_fn(void) { return 111; }\n",
    );
    write(
        &mount_one,
        "src/中文 空格+a%b.c",
        "int unicode_one(void) { return 2; }\n",
    );
    write(&mount_one, "skipped.bin", "abc\0def");
    let commit_one_a = commit_all(&mount_one, "one A final");

    write(&mount_two, SAME_PATH, "int shared_fn(void) { return 2; }\n");
    write(&mount_two, "b.txt", "mount two b\n");
    let _two_initial = commit_all(&mount_two, "two initial");
    write(&mount_two, "docs/guide.txt", "mount two guide\n");
    let _two_docs = commit_all(&mount_two, "two docs");
    write(
        &mount_two,
        SAME_PATH,
        "int shared_fn(void) { return 22; }\n",
    );
    let _two_edit = commit_all(&mount_two, "two edit to 22");
    write(
        &mount_two,
        SAME_PATH,
        "int shared_fn(void) { return 222; }\n",
    );
    let commit_two_a = commit_all(&mount_two, "two A final");

    write(
        &workspace,
        "vendor/non-git/src/vendor.c",
        "int vendor(void) { return 0; }\n",
    );
    write(&workspace, "loose.c", "int loose(void) { return 0; }\n");

    build_index(&IndexOptions::new(&workspace, &index)).unwrap();
    let (gen_a, manifest_a) = manifest_for(&index);
    let searcher_a = open_searcher(&workspace, &index, &gen_a);

    // Capture A keeps the actual commit OIDs instead of manifest declarations.
    for (mount, expected_commit, declared) in [
        ("mount-one", &commit_one_a, "declared/main-one"),
        ("mount-two", &commit_two_a, "declared/main-two"),
    ] {
        let repo = repository(&manifest_a, mount);
        assert_eq!(repo["name"], "shared/project");
        assert_eq!(repo["source_revision"]["kind"], "git");
        assert_eq!(repo["source_revision"]["status"], "clean");
        assert_eq!(repo["source_revision"]["commit"], expected_commit.as_str());
        assert_eq!(
            repo["source_revision"]["observed_head"],
            expected_commit.as_str()
        );
        assert_eq!(repo["source_revision"]["dirty"], false);
        assert_ne!(
            repo["source_revision"]["commit"],
            repo["revision_override"]["declared_revision"]
        );
        assert_ne!(repo["source_revision"]["commit"], declared);
        let capture = &repo["source_revision"]["capture"];
        assert_eq!(capture["head_before"], expected_commit.as_str());
        assert_eq!(capture["head_after"], expected_commit.as_str());
        assert_eq!(capture["captured_files"], repo["files"]);
        assert_eq!(capture["matched_head_blobs"], repo["files"]);
        assert_eq!(capture["worktree_dirty_count"], 0);
    }

    // B advances only mount-two; mount-one stays at A.
    write(
        &mount_two,
        SAME_PATH,
        "int shared_fn(void) { return 2222; }\n",
    );
    let commit_two_b = commit_all(&mount_two, "two B final");
    build_index(&IndexOptions::new(&workspace, &index)).unwrap();
    let (gen_b, manifest_b) = manifest_for(&index);
    assert_ne!(gen_a, gen_b);
    let searcher_b = open_searcher(&workspace, &index, &gen_b);
    assert_eq!(
        repository(&manifest_b, "mount-one")["source_revision"]["commit"],
        commit_one_a.as_str()
    );
    assert_eq!(
        repository(&manifest_b, "mount-two")["source_revision"]["commit"],
        commit_two_b.as_str()
    );

    // Live worktrees advance to C and become dirty/untracked after A/B were
    // fixed; a C capture is dirty and a non-Git vendor mount is unknown.
    write(
        &mount_one,
        SAME_PATH,
        "int shared_fn(void) { return 1111; }\n",
    );
    let commit_one_live = commit_all(&mount_one, "one live C");
    write(
        &mount_two,
        SAME_PATH,
        "int shared_fn(void) { return 22222; }\n",
    );
    let commit_two_live = commit_all(&mount_two, "two live C");
    write(&mount_one, SAME_PATH, "dirty live one\n");
    write(&mount_two, SAME_PATH, "dirty live two\n");
    write(&mount_one, "untracked-live.c", "untracked\n");
    write(&mount_two, "untracked-live.c", "untracked\n");
    build_index(&IndexOptions::new(&workspace, &index)).unwrap();
    let (gen_c, manifest_c) = manifest_for(&index);
    let searcher_c = open_searcher(&workspace, &index, &gen_c);
    assert_eq!(
        repository(&manifest_c, "mount-one")["source_revision"]["status"],
        "dirty"
    );
    assert!(repository(&manifest_c, "mount-one")["source_revision"]["commit"].is_null());
    assert_eq!(
        repository(&manifest_c, "mount-two")["source_revision"]["status"],
        "dirty"
    );
    assert_eq!(
        repository(&manifest_c, "vendor/non-git")["source_revision"]["kind"],
        "directory"
    );
    assert_eq!(
        repository(&manifest_c, "vendor/non-git")["source_revision"]["status"],
        "unknown"
    );

    let auth = vec![
        AuthorizedMountRoot {
            mount: "mount-one".to_string(),
            repo_root: mount_one.clone(),
        },
        AuthorizedMountRoot {
            mount: "mount-two".to_string(),
            repo_root: mount_two.clone(),
        },
    ];
    let options = FileHistoryOptions::default();

    // A same-OID alternate checkout at another path must never substitute for
    // the authorized captured mount root.
    let alternate = tmp.path().join("alternate-mount-one");
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            mount_one.to_str().unwrap(),
            alternate.to_str().unwrap(),
        ],
    );
    git(&alternate, &["checkout", "-q", "--detach", &commit_one_a]);
    assert_eq!(git(&alternate, &["rev-parse", "HEAD"]), commit_one_a);
    assert_eq!(
        git(
            &alternate,
            &["rev-parse", &format!("{commit_one_a}:{SAME_PATH}")]
        ),
        git(
            &mount_one,
            &["rev-parse", &format!("{commit_one_a}:{SAME_PATH}")]
        )
    );

    // Precompute the independent Git oracle and #70 core results before
    // turning on GIT_TRACE, so the trace below contains only history queries.
    let oracle_one_a = oracle_entries(&mount_one, &commit_one_a, SAME_PATH);
    let oracle_two_a = oracle_entries(&mount_two, &commit_two_a, SAME_PATH);
    let oracle_two_b = oracle_entries(&mount_two, &commit_two_b, SAME_PATH);
    let oracle_unicode_a = oracle_entries(&mount_one, &commit_one_a, "src/中文 空格+a%b.c");
    let core_one_a = recent_file_history(&mount_one, &commit_one_a, SAME_PATH, options).unwrap();
    let core_two_a = recent_file_history(&mount_two, &commit_two_a, SAME_PATH, options).unwrap();
    let core_two_b = recent_file_history(&mount_two, &commit_two_b, SAME_PATH, options).unwrap();
    let core_unicode_a =
        recent_file_history(&mount_one, &commit_one_a, "src/中文 空格+a%b.c", options).unwrap();
    assert!(oracle_two_b.len() > oracle_two_a.len());
    assert!(oracle_two_b
        .iter()
        .any(|entry| entry.commit == commit_two_b));
    assert!(!oracle_two_a
        .iter()
        .any(|entry| entry.commit == commit_two_b));
    assert_eq!(
        git(
            &mount_two,
            &["show", &format!("{commit_two_a}:{SAME_PATH}")]
        ) + "\n",
        "int shared_fn(void) { return 222; }\n"
    );

    let before_workspace = tree_snapshot(&workspace);
    let before_state = tree_snapshot(&state_root);
    let before_index = tree_snapshot(&index);

    let trace_path = tmp.path().join("git-trace.log");
    let _trace_guard = EnvGuard::set("GIT_TRACE", &trace_path);

    // Every rejection below must fail before any Git child is spawned,
    // including wrong/old pins, wrong roots, external Git metadata as root,
    // same-OID alternate checkout, missing authorization, dirty/unknown
    // provenance and uncaptured files.
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher_a,
            "wrong-pin",
            "mount-one/src/same.c",
            &auth,
            options
        ),
        Err(MountFileHistoryError::SnapshotMismatch { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher_a,
            &gen_c,
            "mount-one/src/same.c",
            &auth,
            options
        ),
        Err(MountFileHistoryError::SnapshotMismatch { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher_b,
            &gen_a,
            "mount-one/src/same.c",
            &auth,
            options
        ),
        Err(MountFileHistoryError::SnapshotMismatch { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher_a,
            &gen_a,
            "mount-one/../escape.c",
            &auth,
            options
        ),
        Err(MountFileHistoryError::History(
            HistoryError::InvalidPath { .. }
        ))
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(&searcher_a, &gen_a, "loose.c", &auth, options),
        Err(MountFileHistoryError::MountNotFound { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher_a,
            &gen_a,
            "mount-one/skipped.bin",
            &auth,
            options
        ),
        Err(MountFileHistoryError::UncapturedFile { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher_a,
            &gen_a,
            "mount-one/src/same.c",
            &[AuthorizedMountRoot {
                mount: "mount-two".to_string(),
                repo_root: mount_two.clone(),
            }],
            options
        ),
        Err(MountFileHistoryError::MountNotAuthorized { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher_a,
            &gen_a,
            "mount-one/src/same.c",
            &[AuthorizedMountRoot {
                mount: "mount-one".to_string(),
                repo_root: mount_two.clone(),
            }],
            options
        ),
        Err(MountFileHistoryError::MountRootMismatch { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher_a,
            &gen_a,
            "mount-one/src/same.c",
            &[AuthorizedMountRoot {
                mount: "mount-one".to_string(),
                repo_root: git_dir_one.clone(),
            }],
            options
        ),
        Err(MountFileHistoryError::MountRootMismatch { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher_a,
            &gen_a,
            "mount-one/src/same.c",
            &[AuthorizedMountRoot {
                mount: "mount-one".to_string(),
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
            "mount-one/src/same.c",
            &[AuthorizedMountRoot {
                mount: "mount-one".to_string(),
                repo_root: PathBuf::from("relative-root"),
            }],
            options
        ),
        Err(MountFileHistoryError::InvalidMountAuthorization { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher_c,
            &gen_c,
            "mount-one/src/same.c",
            &auth,
            options
        ),
        Err(MountFileHistoryError::MountProvenanceUnavailable {
            ref mount,
            kind,
            status,
            ..
        }) if mount == "mount-one" && kind == "git" && status == "dirty"
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher_c,
            &gen_c,
            "vendor/non-git/src/vendor.c",
            &[
                AuthorizedMountRoot {
                    mount: "mount-one".to_string(),
                    repo_root: mount_one.clone(),
                },
                AuthorizedMountRoot {
                    mount: "vendor/non-git".to_string(),
                    repo_root: workspace.join("vendor/non-git"),
                },
            ],
            options
        ),
        Err(MountFileHistoryError::MountProvenanceUnavailable {
            ref mount,
            kind,
            status,
            ..
        }) if mount == "vendor/non-git" && kind == "directory" && status == "unknown"
    ));
    let trace_after_rejections = fs::read_to_string(&trace_path).unwrap_or_default();
    assert!(
        trace_after_rejections.trim().is_empty(),
        "rejected requests must perform zero Git queries, got trace:\n{trace_after_rejections}"
    );
    assert_eq!(tree_snapshot(&workspace), before_workspace);
    assert_eq!(tree_snapshot(&state_root), before_state);
    assert_eq!(tree_snapshot(&index), before_index);

    // Positive controls: fixed A and B snapshots keep their own recorded
    // commits and histories even though live worktrees are now at dirty C.
    let a_one = recent_mount_file_history_for_snapshot(
        &searcher_a,
        &gen_a,
        "mount-one/src/same.c",
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(a_one.mount, "mount-one");
    assert_eq!(a_one.recorded_commit, commit_one_a);
    assert_eq!(a_one.workspace_path, "mount-one/src/same.c");
    assert_matches_oracle_and_core(&a_one, &commit_one_a, SAME_PATH, &oracle_one_a, &core_one_a);

    let a_two = recent_mount_file_history_for_snapshot(
        &searcher_a,
        &gen_a,
        "mount-two/src/same.c",
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(a_two.mount, "mount-two");
    assert_eq!(a_two.recorded_commit, commit_two_a);
    assert_matches_oracle_and_core(&a_two, &commit_two_a, SAME_PATH, &oracle_two_a, &core_two_a);
    assert_ne!(a_one.recorded_commit, a_two.recorded_commit);
    assert_ne!(a_one.history.entries, a_two.history.entries);
    assert!(a_two
        .history
        .entries
        .iter()
        .all(|entry| entry.commit != commit_two_b && entry.commit != commit_two_live));
    assert!(a_one
        .history
        .entries
        .iter()
        .all(|entry| entry.commit != commit_one_live));

    let b_two = recent_mount_file_history_for_snapshot(
        &searcher_b,
        &gen_b,
        "mount-two/src/same.c",
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(b_two.mount, "mount-two");
    assert_eq!(b_two.recorded_commit, commit_two_b);
    assert_matches_oracle_and_core(&b_two, &commit_two_b, SAME_PATH, &oracle_two_b, &core_two_b);
    assert!(b_two
        .history
        .entries
        .iter()
        .any(|entry| entry.commit == commit_two_b));
    assert!(b_two
        .history
        .entries
        .iter()
        .all(|entry| entry.commit != commit_two_live));

    let b_one = recent_mount_file_history_for_snapshot(
        &searcher_b,
        &gen_b,
        "mount-one/src/same.c",
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(b_one.recorded_commit, commit_one_a);
    assert_matches_oracle_and_core(&b_one, &commit_one_a, SAME_PATH, &oracle_one_a, &core_one_a);

    let unicode_a = recent_mount_file_history_for_snapshot(
        &searcher_a,
        &gen_a,
        "mount-one/src/中文 空格+a%b.c",
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(unicode_a.mount, "mount-one");
    assert_eq!(unicode_a.recorded_commit, commit_one_a);
    assert_matches_oracle_and_core(
        &unicode_a,
        &commit_one_a,
        "src/中文 空格+a%b.c",
        &oracle_unicode_a,
        &core_unicode_a,
    );

    // B published after A did not move A's pin/commit/blob; live dirty C did
    // not leak into either fixed generation.
    assert_eq!(
        git(
            &mount_two,
            &["show", &format!("{commit_two_a}:{SAME_PATH}")]
        ) + "\n",
        "int shared_fn(void) { return 222; }\n"
    );
    assert_eq!(
        git(
            &mount_two,
            &["show", &format!("{commit_two_b}:{SAME_PATH}")]
        ) + "\n",
        "int shared_fn(void) { return 2222; }\n"
    );
    assert_eq!(
        git(
            &mount_one,
            &["show", &format!("{commit_one_a}:{SAME_PATH}")]
        ) + "\n",
        "int shared_fn(void) { return 111; }\n"
    );

    let trace = fs::read_to_string(&trace_path).unwrap();
    assert!(
        trace.contains("trace: built-in: git "),
        "positive control must be traced: {trace}"
    );
    assert_eq!(command_count(&trace_path, "rev-list"), 5, "{trace}");
    assert_no_forbidden_trace(&trace);

    // Queries and core/oracle checks must not modify mounted workspaces,
    // external split Git metadata/object stores, the index or CURRENT.
    assert_eq!(tree_snapshot(&workspace), before_workspace);
    assert_eq!(tree_snapshot(&state_root), before_state);
    assert_eq!(tree_snapshot(&index), before_index);
    assert!(!git_dir_one.join("index.lock").exists());
    assert!(!git_dir_two.join("index.lock").exists());
}
