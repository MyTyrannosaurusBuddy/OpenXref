//! Real temporary multi-repository workspace fixtures for single authorized
//! mount file history (#261). No private AOSP data is used.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};
use xref_index::history::{
    recent_file_history, recent_mount_file_history_for_snapshot, AuthorizedMountRoot,
    FileHistoryEntry, FileHistoryOptions, HistoryError, HistoryIncompleteReason,
    MountFileHistoryError, RENAME_BOUNDARY_NOTE,
};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::Searcher;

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

fn init_repo(root: &Path, name: &str, email: &str) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", email]);
    git(root, &["config", "user.name", name]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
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
    (
        generation.clone(),
        manifest_for_generation(index, &generation),
    )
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

fn open_searcher(root: &Path, index: &Path, generation: &str) -> Searcher {
    Searcher::open_generation(root, index, generation).unwrap()
}

fn open_with_mutated_manifest(
    root: &Path,
    index: &Path,
    generation: &str,
    mutate: impl FnOnce(&mut Value),
) -> Searcher {
    let path = index
        .join("generations")
        .join(generation)
        .join("manifest.json");
    let original = fs::read(&path).unwrap();
    let mut manifest: Value = serde_json::from_slice(&original).unwrap();
    mutate(&mut manifest);
    fs::write(&path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
    let searcher = Searcher::open_generation(root, index, generation).unwrap();
    fs::write(&path, original).unwrap();
    searcher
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

struct BaseFixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    index: PathBuf,
    mount_one: PathBuf,
    mount_two: PathBuf,
    commit_one: String,
    commit_two: String,
}

fn base_fixture() -> BaseFixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("workspace");
    let index = tmp.path().join("index");
    fs::create_dir_all(&root).unwrap();
    write(
        &root,
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="mount-one" revision="declared/main-one"/>
             <project name="shared/project" path="mount-two" revision="declared/main-two"/>
             <project name="vendor/project" path="vendor/non-git"/>
           </manifest>"#,
    );

    let mount_one = root.join("mount-one");
    init_repo(&mount_one, "Mount One", "one@example.test");
    write(
        &mount_one,
        "src/same.c",
        "int shared_fn(void) { return 1; }\n",
    );
    write(
        &mount_one,
        "src/中文 空格+a%b.c",
        "int unicode_one(void) { return 1; }\n",
    );
    let _one_initial = commit_all(&mount_one, "mount-one add same and unicode");
    write(
        &mount_one,
        "src/same.c",
        "int shared_fn(void) { return 11; }\n",
    );
    let _one_edit_one = commit_all(&mount_one, "mount-one edit same to 11");
    write(&mount_one, "README.md", "mount one readme\n");
    let _one_unrelated = commit_all(&mount_one, "mount-one unrelated readme");
    write(
        &mount_one,
        "src/same.c",
        "int shared_fn(void) { return 111; }\n",
    );
    write(
        &mount_one,
        "src/中文 空格+a%b.c",
        "int unicode_one(void) { return 2; }\n",
    );
    let _one_edit_two = commit_all(&mount_one, "mount-one edit same to 111 and unicode");
    write(&mount_one, "skipped.bin", "abc\0def");
    let commit_one = commit_all(&mount_one, "mount-one add skipped binary");

    let mount_two = root.join("mount-two");
    init_repo(&mount_two, "Mount Two", "two@example.test");
    write(
        &mount_two,
        "src/same.c",
        "int shared_fn(void) { return 2; }\n",
    );
    let _two_initial = commit_all(&mount_two, "mount-two initial different");
    write(&mount_two, "docs/guide.txt", "mount two guide\n");
    let _two_docs = commit_all(&mount_two, "mount-two add docs");
    write(
        &mount_two,
        "src/same.c",
        "int shared_fn(void) { return 22; }\n",
    );
    let _two_edit_one = commit_all(&mount_two, "mount-two edit same to 22");
    write(
        &mount_two,
        "src/same.c",
        "int shared_fn(void) { return 222; }\n",
    );
    let commit_two = commit_all(&mount_two, "mount-two edit same to 222");

    write(
        &root,
        "vendor/non-git/src/vendor.c",
        "int vendor_fn(void) { return 3; }\n",
    );
    write(&root, "loose.c", "int loose_fn(void) { return 4; }\n");
    assert_ne!(commit_one, commit_two);

    BaseFixture {
        _tmp: tmp,
        root,
        index,
        mount_one,
        mount_two,
        commit_one,
        commit_two,
    }
}

fn authorized(fx: &BaseFixture) -> Vec<AuthorizedMountRoot> {
    vec![
        AuthorizedMountRoot {
            mount: "mount-one".to_string(),
            repo_root: fx.mount_one.clone(),
        },
        AuthorizedMountRoot {
            mount: "mount-two".to_string(),
            repo_root: fx.mount_two.clone(),
        },
    ]
}

fn assert_mount_history_matches_oracle_and_core(
    response: &xref_index::history::MountFileHistory,
    root: &Path,
    fixed_commit: &str,
    repo_relative_path: &str,
    options: FileHistoryOptions,
) -> Vec<FileHistoryEntry> {
    assert_eq!(response.history.recorded_commit, fixed_commit);
    assert_eq!(response.history.path, repo_relative_path);
    assert_eq!(response.history.recorded_commit, response.recorded_commit);
    assert_eq!(response.repo_relative_path, repo_relative_path);
    assert!(!response.history.renames_followed);
    assert_eq!(response.history.rename_boundary_note, RENAME_BOUNDARY_NOTE);
    let oracle = oracle_entries(root, fixed_commit, repo_relative_path);
    let core = recent_file_history(root, fixed_commit, repo_relative_path, options).unwrap();
    assert_eq!(response.history, core);
    if response.history.limit >= oracle.len()
        && response.history.max_commits_scanned >= 4096
        && response.history.max_output_bytes >= 1024 * 1024
    {
        assert_eq!(response.history.entries, oracle);
    }
    oracle
}

#[test]
fn two_same_name_mounts_keep_distinct_literal_history_matching_git_and_core() {
    let fx = base_fixture();
    let report = build_index(&IndexOptions::new(&fx.root, &fx.index)).unwrap();
    assert!(!report.noop);
    let (generation, manifest) = manifest_for(&fx.index);
    let searcher = open_searcher(&fx.root, &fx.index, &generation);
    assert_eq!(searcher.snapshot_id(), generation);

    let repositories = manifest["workspace_repositories"]["repositories"]
        .as_array()
        .unwrap();
    let one = repositories
        .iter()
        .find(|entry| entry["mount"] == "mount-one")
        .unwrap();
    let two = repositories
        .iter()
        .find(|entry| entry["mount"] == "mount-two")
        .unwrap();
    assert_eq!(one["name"], "shared/project");
    assert_eq!(two["name"], "shared/project");
    assert_eq!(one["source_revision"]["commit"], fx.commit_one.as_str());
    assert_eq!(two["source_revision"]["commit"], fx.commit_two.as_str());
    assert_eq!(one["source_revision"]["status"], "clean");
    assert_eq!(two["source_revision"]["status"], "clean");

    let options = FileHistoryOptions::default();
    let auth = authorized(&fx);

    let one_response = recent_mount_file_history_for_snapshot(
        &searcher,
        &generation,
        "mount-one/src/same.c",
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(one_response.snapshot.snapshot_id, generation);
    assert_eq!(
        one_response.snapshot.source_root,
        PathBuf::from(manifest["root"].as_str().unwrap())
    );
    assert_eq!(
        one_response.snapshot.source_revision,
        searcher.source_revision_metadata().cloned()
    );
    assert_eq!(
        one_response.snapshot.workspace_repositories,
        manifest["workspace_repositories"]
    );
    assert_eq!(one_response.mount, "mount-one");
    assert_eq!(one_response.project_name, "shared/project");
    assert_eq!(one_response.recorded_commit, fx.commit_one);
    assert_eq!(one_response.workspace_path, "mount-one/src/same.c");
    assert_eq!(one_response.repo_relative_path, "src/same.c");
    let one_entries = assert_mount_history_matches_oracle_and_core(
        &one_response,
        &fx.mount_one,
        &fx.commit_one,
        "src/same.c",
        options,
    );
    assert!(!one_entries.is_empty());
    assert_ne!(one_response.recorded_commit, "declared/main-one");

    let two_response = recent_mount_file_history_for_snapshot(
        &searcher,
        &generation,
        "mount-two/src/same.c",
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(two_response.mount, "mount-two");
    assert_eq!(two_response.project_name, "shared/project");
    assert_eq!(two_response.recorded_commit, fx.commit_two);
    assert_eq!(two_response.workspace_path, "mount-two/src/same.c");
    assert_eq!(two_response.repo_relative_path, "src/same.c");
    let two_entries = assert_mount_history_matches_oracle_and_core(
        &two_response,
        &fx.mount_two,
        &fx.commit_two,
        "src/same.c",
        options,
    );
    assert_ne!(one_response.recorded_commit, two_response.recorded_commit);
    assert_ne!(one_entries, two_entries);
    for entry in &one_entries {
        assert!(
            !two_entries.iter().any(|two| two.commit == entry.commit),
            "mount histories must not mix: {entry:?}"
        );
    }
    assert_ne!(
        one_entries
            .iter()
            .map(|entry| entry.subject.as_str())
            .collect::<Vec<_>>(),
        two_entries
            .iter()
            .map(|entry| entry.subject.as_str())
            .collect::<Vec<_>>()
    );

    let unicode_response = recent_mount_file_history_for_snapshot(
        &searcher,
        &generation,
        "mount-one/src/中文 空格+a%b.c",
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(unicode_response.mount, "mount-one");
    assert_eq!(unicode_response.repo_relative_path, "src/中文 空格+a%b.c");
    assert_eq!(
        unicode_response.workspace_path,
        "mount-one/src/中文 空格+a%b.c"
    );
    let unicode_entries = assert_mount_history_matches_oracle_and_core(
        &unicode_response,
        &fx.mount_one,
        &fx.commit_one,
        "src/中文 空格+a%b.c",
        options,
    );
    assert_eq!(unicode_entries.len(), 2);

    // Unrelated non-Git mount, unowned root file, skipped binary and literal
    // percent-encoded miss are explicit typed rejections, never other mounts.
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher,
            &generation,
            "vendor/non-git/src/vendor.c",
            &auth,
            options
        ),
        Err(MountFileHistoryError::MountProvenanceUnavailable {
            ref mount,
            kind,
            status,
            ..
        }) if mount == "vendor/non-git" && kind == "directory" && status == "unknown"
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(&searcher, &generation, "loose.c", &auth, options),
        Err(MountFileHistoryError::MountNotFound { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher,
            &generation,
            "mount-one/skipped.bin",
            &auth,
            options
        ),
        Err(MountFileHistoryError::UncapturedFile { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher,
            &generation,
            "mount-one/src/%E4%B8%AD%E6%96%87",
            &auth,
            options
        ),
        Err(MountFileHistoryError::UncapturedFile { .. })
    ));
}

#[test]
fn a_b_snapshot_revisions_and_later_c_dirty_head_current_do_not_pollute() {
    let fx = base_fixture();
    build_index(&IndexOptions::new(&fx.root, &fx.index)).unwrap();
    let (gen_a, manifest_a) = manifest_for(&fx.index);
    let searcher_a = open_searcher(&fx.root, &fx.index, &gen_a);
    let options = FileHistoryOptions::default();
    let auth = authorized(&fx);
    let commit_one = fx.commit_one.clone();
    let commit_two_a = fx.commit_two.clone();

    // B advances only mount-two.
    write(
        &fx.mount_two,
        "src/same.c",
        "int shared_fn(void) { return 2222; }\n",
    );
    let commit_two_b = commit_all(&fx.mount_two, "mount-two edit same to 2222 for B");
    build_index(&IndexOptions::new(&fx.root, &fx.index)).unwrap();
    let (gen_b, manifest_b) = manifest_for(&fx.index);
    assert_ne!(gen_a, gen_b);
    let searcher_b = open_searcher(&fx.root, &fx.index, &gen_b);
    let two_b = manifest_b["workspace_repositories"]["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["mount"] == "mount-two")
        .unwrap();
    assert_eq!(two_b["source_revision"]["commit"], commit_two_b.as_str());
    let one_b = manifest_b["workspace_repositories"]["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["mount"] == "mount-one")
        .unwrap();
    assert_eq!(one_b["source_revision"]["commit"], commit_one.as_str());
    assert_eq!(
        manifest_a["workspace_repositories"]["repositories"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["mount"] == "mount-two")
            .unwrap()["source_revision"]["commit"],
        commit_two_a.as_str()
    );

    // C advances both mounts, then live HEAD advances again and worktrees are
    // left dirty with untracked files. CURRENT now points at C.
    write(
        &fx.mount_one,
        "src/same.c",
        "int shared_fn(void) { return 1111; }\n",
    );
    let commit_one_c = commit_all(&fx.mount_one, "mount-one edit same to 1111 for C");
    write(
        &fx.mount_two,
        "src/same.c",
        "int shared_fn(void) { return 22222; }\n",
    );
    let commit_two_c = commit_all(&fx.mount_two, "mount-two edit same to 22222 for C");
    build_index(&IndexOptions::new(&fx.root, &fx.index)).unwrap();
    let (gen_c, _) = manifest_for(&fx.index);
    assert_eq!(
        fs::read_to_string(fx.index.join("CURRENT")).unwrap().trim(),
        gen_c
    );

    write(
        &fx.mount_one,
        "src/same.c",
        "int shared_fn(void) { return 111111; }\n",
    );
    let live_head_one = commit_all(&fx.mount_one, "mount-one live HEAD after C");
    write(
        &fx.mount_two,
        "src/same.c",
        "int shared_fn(void) { return 222222; }\n",
    );
    let live_head_two = commit_all(&fx.mount_two, "mount-two live HEAD after C");
    assert_ne!(live_head_one, commit_one_c);
    assert_ne!(live_head_two, commit_two_c);
    write(&fx.mount_one, "src/same.c", "dirty live worktree one\n");
    write(&fx.mount_two, "src/same.c", "dirty live worktree two\n");
    write(&fx.mount_one, "untracked-live.c", "untracked\n");
    write(&fx.mount_two, "untracked-live.c", "untracked\n");

    // Snapshot baseline after all fixture mutation/open; queries must not
    // change real repository, workspace or index bytes.
    let before_git_one = tree_snapshot(&fx.mount_one.join(".git"));
    let before_git_two = tree_snapshot(&fx.mount_two.join(".git"));
    let before_workspace = tree_snapshot(&fx.root);
    let before_index = tree_snapshot(&fx.index);

    let a_one = recent_mount_file_history_for_snapshot(
        &searcher_a,
        &gen_a,
        "mount-one/src/same.c",
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(a_one.recorded_commit, commit_one);
    assert_eq!(a_one.snapshot.snapshot_id, gen_a);
    assert_mount_history_matches_oracle_and_core(
        &a_one,
        &fx.mount_one,
        &commit_one,
        "src/same.c",
        options,
    );
    let a_two = recent_mount_file_history_for_snapshot(
        &searcher_a,
        &gen_a,
        "mount-two/src/same.c",
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(a_two.recorded_commit, commit_two_a);
    assert_mount_history_matches_oracle_and_core(
        &a_two,
        &fx.mount_two,
        &commit_two_a,
        "src/same.c",
        options,
    );

    let b_two = recent_mount_file_history_for_snapshot(
        &searcher_b,
        &gen_b,
        "mount-two/src/same.c",
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(b_two.recorded_commit, commit_two_b);
    assert_eq!(b_two.snapshot.snapshot_id, gen_b);
    assert_mount_history_matches_oracle_and_core(
        &b_two,
        &fx.mount_two,
        &commit_two_b,
        "src/same.c",
        options,
    );
    let b_one = recent_mount_file_history_for_snapshot(
        &searcher_b,
        &gen_b,
        "mount-one/src/same.c",
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(b_one.recorded_commit, commit_one);
    assert_ne!(a_two.recorded_commit, b_two.recorded_commit);

    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher_a,
            &gen_b,
            "mount-one/src/same.c",
            &auth,
            options
        ),
        Err(MountFileHistoryError::SnapshotMismatch { .. })
    ));

    assert_eq!(tree_snapshot(&fx.mount_one.join(".git")), before_git_one);
    assert_eq!(tree_snapshot(&fx.mount_two.join(".git")), before_git_two);
    assert_eq!(tree_snapshot(&fx.root), before_workspace);
    assert_eq!(tree_snapshot(&fx.index), before_index);
    assert!(!fx.mount_one.join(".git").join("index.lock").exists());
    assert!(!fx.mount_two.join(".git").join("index.lock").exists());
    assert_eq!(
        fs::read_to_string(fx.mount_one.join("src/same.c")).unwrap(),
        "dirty live worktree one\n"
    );
    assert_eq!(
        fs::read_to_string(fx.mount_two.join("src/same.c")).unwrap(),
        "dirty live worktree two\n"
    );
}

#[test]
fn prefix_adjacent_mounts_literal_paths_and_invalid_or_uncaptured_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("workspace");
    let index = tmp.path().join("index");
    fs::create_dir_all(&root).unwrap();
    write(
        &root,
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="a" revision="declared/a"/>
             <project name="shared/project" path="a2" revision="declared/a2"/>
           </manifest>"#,
    );
    let a = root.join("a");
    let a2 = root.join("a2");
    init_repo(&a, "Mount A", "a@example.test");
    write(&a, "src/same.c", "int a_fn(void) { return 1; }\n");
    write(&a, "src/中文 空格+a%b.c", "int a_lit(void) { return 1; }\n");
    write(&a, "skipped.bin", "abc\0def");
    let a_first = commit_all(&a, "a initial");
    write(&a, "src/same.c", "int a_fn(void) { return 2; }\n");
    write(&a, "src/中文 空格+a%b.c", "int a_lit(void) { return 2; }\n");
    let a_head = commit_all(&a, "a edit");
    assert_ne!(a_first, a_head);

    init_repo(&a2, "Mount A2", "a2@example.test");
    write(&a2, "src/same.c", "int a2_fn(void) { return 10; }\n");
    let a2_first = commit_all(&a2, "a2 initial");
    write(&a2, "src/same.c", "int a2_fn(void) { return 20; }\n");
    let a2_head = commit_all(&a2, "a2 edit");
    assert_ne!(a2_first, a2_head);
    write(&root, "loose.c", "int loose(void) { return 0; }\n");

    build_index(&IndexOptions::new(&root, &index)).unwrap();
    let (generation, _) = manifest_for(&index);
    let searcher = open_searcher(&root, &index, &generation);
    let options = FileHistoryOptions::default();
    let auth = vec![
        AuthorizedMountRoot {
            mount: "a".to_string(),
            repo_root: a.clone(),
        },
        AuthorizedMountRoot {
            mount: "a2".to_string(),
            repo_root: a2.clone(),
        },
    ];

    let a_response = recent_mount_file_history_for_snapshot(
        &searcher,
        &generation,
        "a/src/same.c",
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(a_response.mount, "a");
    assert_eq!(a_response.recorded_commit, a_head);
    assert_eq!(a_response.repo_relative_path, "src/same.c");
    assert_mount_history_matches_oracle_and_core(&a_response, &a, &a_head, "src/same.c", options);

    let a2_response = recent_mount_file_history_for_snapshot(
        &searcher,
        &generation,
        "a2/src/same.c",
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(a2_response.mount, "a2");
    assert_eq!(a2_response.recorded_commit, a2_head);
    assert_eq!(a2_response.repo_relative_path, "src/same.c");
    assert_mount_history_matches_oracle_and_core(
        &a2_response,
        &a2,
        &a2_head,
        "src/same.c",
        options,
    );
    assert_ne!(a_response.recorded_commit, a2_response.recorded_commit);

    let literal = recent_mount_file_history_for_snapshot(
        &searcher,
        &generation,
        "a/src/中文 空格+a%b.c",
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(literal.repo_relative_path, "src/中文 空格+a%b.c");
    assert_mount_history_matches_oracle_and_core(
        &literal,
        &a,
        &a_head,
        "src/中文 空格+a%b.c",
        options,
    );

    assert!(matches!(
        recent_mount_file_history_for_snapshot(&searcher, &generation, "loose.c", &auth, options),
        Err(MountFileHistoryError::MountNotFound { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher,
            &generation,
            "a/skipped.bin",
            &auth,
            options
        ),
        Err(MountFileHistoryError::UncapturedFile { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher,
            &generation,
            "a/src/not-captured.c",
            &auth,
            options
        ),
        Err(MountFileHistoryError::UncapturedFile { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher,
            &generation,
            "a/src/中文 空格+a%b.c/extra",
            &auth,
            options
        ),
        Err(MountFileHistoryError::UncapturedFile { .. })
    ));
    for bad_path in [
        "",
        "/a/src/same.c",
        "a/../a/src/same.c",
        "a//src/same.c",
        "a\\src\\same.c",
        "a/src/same.c\0",
        "a/src/same.c\n",
    ] {
        assert!(
            matches!(
                recent_mount_file_history_for_snapshot(
                    &searcher,
                    &generation,
                    bad_path,
                    &auth,
                    options
                ),
                Err(MountFileHistoryError::History(
                    HistoryError::InvalidPath { .. }
                ))
            ),
            "path {bad_path:?} must be InvalidPath"
        );
    }
}

#[test]
fn mapping_overlap_provenance_and_wrong_pin_fail_closed() {
    let fx = base_fixture();
    build_index(&IndexOptions::new(&fx.root, &fx.index)).unwrap();
    let (generation, default_manifest) = manifest_for(&fx.index);
    let searcher = open_searcher(&fx.root, &fx.index, &generation);
    let options = FileHistoryOptions::default();

    // Authorized mapping must be explicit, normalized, unique and exact by
    // captured mount identity (not project name), with the captured root.
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher,
            &generation,
            "mount-one/src/same.c",
            &[],
            options
        ),
        Err(MountFileHistoryError::MountNotAuthorized { ref mount }) if mount == "mount-one"
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher,
            &generation,
            "mount-one/src/same.c",
            &[AuthorizedMountRoot {
                mount: "shared/project".to_string(),
                repo_root: fx.mount_one.clone(),
            }],
            options
        ),
        Err(MountFileHistoryError::MountNotAuthorized { ref mount }) if mount == "mount-one"
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher,
            &generation,
            "mount-one/src/same.c",
            &[AuthorizedMountRoot {
                mount: "mount-one".to_string(),
                repo_root: fx.mount_two.clone(),
            }],
            options
        ),
        Err(MountFileHistoryError::MountRootMismatch { ref mount, .. }) if mount == "mount-one"
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher,
            &generation,
            "mount-one/src/same.c",
            &[AuthorizedMountRoot {
                mount: "mount-one".to_string(),
                repo_root: PathBuf::from("mount-one"),
            }],
            options
        ),
        Err(MountFileHistoryError::InvalidMountAuthorization { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher,
            &generation,
            "mount-one/src/same.c",
            &[
                AuthorizedMountRoot {
                    mount: "mount-one".to_string(),
                    repo_root: fx.mount_one.clone(),
                },
                AuthorizedMountRoot {
                    mount: "mount-one".to_string(),
                    repo_root: fx.mount_one.clone(),
                },
            ],
            options
        ),
        Err(MountFileHistoryError::InvalidMountAuthorization { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher,
            &generation,
            "mount-one/src/same.c",
            &[AuthorizedMountRoot {
                mount: "./mount-one".to_string(),
                repo_root: fx.mount_one.clone(),
            }],
            options
        ),
        Err(MountFileHistoryError::InvalidMountAuthorization { .. })
    ));

    // Wrong snapshot pin and bundle metadata regressions fail closed.
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher,
            "wrong-pin",
            "mount-one/src/same.c",
            &authorized(&fx),
            options
        ),
        Err(MountFileHistoryError::SnapshotMismatch {
            requested,
            loaded
        }) if requested == "wrong-pin" && loaded == generation
    ));

    let legacy = open_with_mutated_manifest(&fx.root, &fx.index, &generation, |manifest| {
        manifest
            .as_object_mut()
            .unwrap()
            .remove("workspace_repositories");
    });
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &legacy,
            &generation,
            "mount-one/src/same.c",
            &authorized(&fx),
            options
        ),
        Err(MountFileHistoryError::WorkspaceRepositoriesUnavailable { .. })
    ));

    let partial = open_with_mutated_manifest(&fx.root, &fx.index, &generation, |manifest| {
        manifest["workspace_repositories"]["repositories"][0]["source_revision"]["capture"]
            .as_object_mut()
            .unwrap()
            .remove("source_fingerprint");
    });
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &partial,
            &generation,
            "mount-one/src/same.c",
            &authorized(&fx),
            options
        ),
        Err(MountFileHistoryError::InvalidWorkspaceRepositories { .. })
    ));

    // Absolute-path-shaped manifest project names must fail closed for the
    // selected mount before Git, while a neighboring normal relative project
    // name in the same fixed snapshot remains queryable.
    let absolute_name = fx.mount_one.to_string_lossy().into_owned();
    let absolute_name_snapshot =
        open_with_mutated_manifest(&fx.root, &fx.index, &generation, |manifest| {
            manifest["workspace_repositories"]["repositories"][0]["name"] =
                json!(absolute_name.clone());
        });
    match recent_mount_file_history_for_snapshot(
        &absolute_name_snapshot,
        &generation,
        "mount-one/src/same.c",
        &authorized(&fx),
        options,
    ) {
        Err(MountFileHistoryError::MountProvenanceUnavailable {
            ref mount,
            ref reason,
            ..
        }) => {
            assert_eq!(mount, "mount-one");
            assert!(reason.contains("absolute-path shape"), "{reason}");
            assert!(!reason.contains(&absolute_name), "{reason}");
        }
        other => panic!("expected typed absolute project-name rejection, got {other:?}"),
    }
    let neighbor = recent_mount_file_history_for_snapshot(
        &absolute_name_snapshot,
        &generation,
        "mount-two/src/same.c",
        &authorized(&fx),
        options,
    )
    .expect("neighbor relative project name must remain queryable");
    assert_eq!(neighbor.project_name, "shared/project");
    assert_eq!(neighbor.mount, "mount-two");

    // Declared-only provenance (revision_override names a real commit while
    // actual source_revision is unknown) is rejected, never substituting the
    // declaration for the recorded commit.
    let declared_only = open_with_mutated_manifest(&fx.root, &fx.index, &generation, |manifest| {
        let entry = &mut manifest["workspace_repositories"]["repositories"][0];
        let files = entry["files"].as_u64().unwrap();
        let fingerprint = entry["source_revision"]["capture"]["source_fingerprint"]
            .as_str()
            .unwrap()
            .to_string();
        entry["revision_override"] = json!({
            "source": "local_manifest",
            "form": "extend_project",
            "declared_revision": fx.commit_one,
        });
        entry["source_revision"] = json!({
            "schema_version": 1,
            "kind": "unknown",
            "status": "unknown",
            "commit": null,
            "observed_head": null,
            "dirty": null,
            "reason": "revision was only declared, not verified",
            "capture": {
                "captured_files": files,
                "source_fingerprint": fingerprint,
            },
        });
    });
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &declared_only,
            &generation,
            "mount-one/src/same.c",
            &authorized(&fx),
            options
        ),
        Err(MountFileHistoryError::MountProvenanceUnavailable {
            ref mount,
            ref kind,
            ref status,
            ..
        }) if mount == "mount-one" && kind == "unknown" && status == "unknown"
    ));

    // Wrong recorded commit pin reaches typed Git commit verification, never
    // an empty complete history.
    let fake_commit = "f".repeat(40);
    let wrong_commit = open_with_mutated_manifest(&fx.root, &fx.index, &generation, |manifest| {
        let source = &mut manifest["workspace_repositories"]["repositories"][0]["source_revision"];
        source["commit"] = json!(fake_commit);
        source["observed_head"] = json!(fake_commit);
        source["capture"]["head_before"] = json!(fake_commit);
        source["capture"]["head_after"] = json!(fake_commit);
    });
    match recent_mount_file_history_for_snapshot(
        &wrong_commit,
        &generation,
        "mount-one/src/same.c",
        &authorized(&fx),
        options,
    ) {
        Err(MountFileHistoryError::History(HistoryError::CommitUnavailable { commit, .. })) => {
            assert_eq!(commit, fake_commit)
        }
        other => panic!("expected typed CommitUnavailable, got {other:?}"),
    }

    // A root that canonicalizes to the recorded mount path but is merely a
    // subdirectory of a Git worktree (not top-level) is rejected by the shared
    // core's top-level check, not accepted as a repository root.
    let subdir = fx.mount_one.join("src").join("mount-one");
    fs::create_dir_all(&subdir).unwrap();
    let non_top_level = open_with_mutated_manifest(&fx.root, &fx.index, &generation, |manifest| {
        manifest["root"] = json!(fx.mount_one.join("src").display().to_string());
    });
    match recent_mount_file_history_for_snapshot(
        &non_top_level,
        &generation,
        "mount-one/src/same.c",
        &[AuthorizedMountRoot {
            mount: "mount-one".to_string(),
            repo_root: subdir.clone(),
        }],
        options,
    ) {
        Err(MountFileHistoryError::History(HistoryError::NotGitRepository { .. })) => {}
        other => panic!("expected typed NotGitRepository, got {other:?}"),
    }

    // The clean manifest validates declared main-manifest revisions are not
    // identity and all repositories still carry the real observed commits.
    assert_eq!(
        default_manifest["workspace_repositories"]["repositories"][0]["source_revision"]["commit"],
        fx.commit_one.as_str()
    );
    assert_ne!(
        default_manifest["workspace_repositories"]["repositories"][0]["source_revision"]["commit"],
        "declared/main-one"
    );

    // Real local-manifest override remains metadata only; the actual clean
    // mount HEAD commit is used for history.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("workspace");
    let index = tmp.path().join("index");
    fs::create_dir_all(&root).unwrap();
    write(
        &root,
        ".repo/manifest.xml",
        r#"<manifest><project name="project/one" path="mount-one" revision="declared/main"/></manifest>"#,
    );
    write(
        &root,
        ".repo/local_manifests/local.xml",
        r#"<manifest><extend-project name="project/one" revision="declared/only-local"/></manifest>"#,
    );
    let mount = root.join("mount-one");
    init_repo(&mount, "Local Override", "override@example.test");
    write(&mount, "src/same.c", "int v(void) { return 1; }\n");
    let _old = commit_all(&mount, "old");
    write(&mount, "src/same.c", "int v(void) { return 2; }\n");
    let actual = commit_all(&mount, "actual");
    build_index(&IndexOptions::new(&root, &index)).unwrap();
    let (gen_local, manifest_local) = manifest_for(&index);
    let searcher_local = open_searcher(&root, &index, &gen_local);
    assert_eq!(
        manifest_local["workspace_repositories"]["repositories"][0]["revision_override"]
            ["declared_revision"],
        "declared/only-local"
    );
    let local_auth = vec![AuthorizedMountRoot {
        mount: "mount-one".to_string(),
        repo_root: mount.clone(),
    }];
    let response = recent_mount_file_history_for_snapshot(
        &searcher_local,
        &gen_local,
        "mount-one/src/same.c",
        &local_auth,
        options,
    )
    .unwrap();
    assert_eq!(response.recorded_commit, actual);
    assert_ne!(response.recorded_commit, "declared/only-local");

    // Real dirty snapshot provenance is rejected explicitly and never uses
    // observed_head as a commit pin.
    let dirty_tmp = tempfile::tempdir().unwrap();
    let dirty_root = dirty_tmp.path().join("workspace");
    let dirty_index = dirty_tmp.path().join("index");
    fs::create_dir_all(&dirty_root).unwrap();
    write(
        &dirty_root,
        ".repo/manifest.xml",
        r#"<manifest><project name="dirty/project" path="mount-dirty"/></manifest>"#,
    );
    let dirty_mount = dirty_root.join("mount-dirty");
    init_repo(&dirty_mount, "Dirty", "dirty@example.test");
    write(
        &dirty_mount,
        "src/same.c",
        "int dirty_fn(void) { return 1; }\n",
    );
    let dirty_head = commit_all(&dirty_mount, "dirty initial");
    write(
        &dirty_mount,
        "src/same.c",
        "int dirty_fn(void) { return 2; }\n",
    );
    build_index(&IndexOptions::new(&dirty_root, &dirty_index)).unwrap();
    let (gen_dirty, manifest_dirty) = manifest_for(&dirty_index);
    assert_eq!(
        manifest_dirty["workspace_repositories"]["repositories"][0]["source_revision"]["status"],
        "dirty"
    );
    assert_eq!(
        manifest_dirty["workspace_repositories"]["repositories"][0]["source_revision"]
            ["observed_head"],
        dirty_head.as_str()
    );
    assert!(
        manifest_dirty["workspace_repositories"]["repositories"][0]["source_revision"]["commit"]
            .is_null()
    );
    let dirty_searcher = open_searcher(&dirty_root, &dirty_index, &gen_dirty);
    let dirty_auth = vec![AuthorizedMountRoot {
        mount: "mount-dirty".to_string(),
        repo_root: dirty_mount.clone(),
    }];
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &dirty_searcher,
            &gen_dirty,
            "mount-dirty/src/same.c",
            &dirty_auth,
            options
        ),
        Err(MountFileHistoryError::MountProvenanceUnavailable {
            ref mount,
            ref kind,
            ref status,
            ..
        }) if mount == "mount-dirty" && kind == "git" && status == "dirty"
    ));

    // Real nested/overlapping mounts are outside this ticket's scope and fail
    // closed instead of silently choosing longest prefix.
    let nested_tmp = tempfile::tempdir().unwrap();
    let nested_root = nested_tmp.path().join("workspace");
    let nested_index = nested_tmp.path().join("index");
    fs::create_dir_all(&nested_root).unwrap();
    write(
        &nested_root,
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="outer"/>
             <project name="shared/project" path="outer/tools"/>
           </manifest>"#,
    );
    let outer = nested_root.join("outer");
    let tools = outer.join("tools");
    init_repo(&outer, "Outer", "outer@example.test");
    write(&outer, "src/same.c", "int outer_fn(void) { return 1; }\n");
    let _outer_initial = commit_all(&outer, "outer initial");
    init_repo(&tools, "Tools", "tools@example.test");
    write(&tools, "src/same.c", "int tools_fn(void) { return 2; }\n");
    let _tools_head = commit_all(&tools, "tools initial");
    git(&outer, &["add", "tools"]);
    let _outer_head = commit_all(&outer, "outer record tools gitlink");
    assert!(git(&outer, &["status", "--porcelain"]).is_empty());
    build_index(&IndexOptions::new(&nested_root, &nested_index)).unwrap();
    let (gen_nested, _) = manifest_for(&nested_index);
    let searcher_nested = open_searcher(&nested_root, &nested_index, &gen_nested);
    let nested_auth = vec![
        AuthorizedMountRoot {
            mount: "outer".to_string(),
            repo_root: outer.clone(),
        },
        AuthorizedMountRoot {
            mount: "outer/tools".to_string(),
            repo_root: tools.clone(),
        },
    ];
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher_nested,
            &gen_nested,
            "outer/src/same.c",
            &nested_auth,
            options
        ),
        Err(MountFileHistoryError::InvalidWorkspaceRepositories { ref reason })
            if reason.contains("overlap")
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher_nested,
            &gen_nested,
            "outer/tools/src/same.c",
            &nested_auth,
            options
        ),
        Err(MountFileHistoryError::InvalidWorkspaceRepositories { ref reason })
            if reason.contains("overlap")
    ));
}

#[test]
fn shallow_missing_objects_and_scan_output_partials_reuse_single_root_core() {
    let fx = base_fixture();
    build_index(&IndexOptions::new(&fx.root, &fx.index)).unwrap();
    let (generation, _) = manifest_for(&fx.index);
    let searcher = open_searcher(&fx.root, &fx.index, &generation);
    let auth = authorized(&fx);

    let scan_options = FileHistoryOptions {
        max_commits_scanned: 1,
        ..Default::default()
    };
    let scanned = recent_mount_file_history_for_snapshot(
        &searcher,
        &generation,
        "mount-one/src/same.c",
        &auth,
        scan_options,
    )
    .unwrap();
    assert_eq!(
        scanned.history,
        recent_file_history(&fx.mount_one, &fx.commit_one, "src/same.c", scan_options).unwrap()
    );
    assert!(scanned.history.truncated);
    assert!(!scanned.history.complete);
    assert_eq!(scanned.history.commits_scanned, 1);
    assert!(scanned
        .history
        .incomplete_reasons
        .contains(&HistoryIncompleteReason::CommitScanLimitReached));

    let output_options = FileHistoryOptions {
        max_output_bytes: 1,
        ..Default::default()
    };
    let output_capped = recent_mount_file_history_for_snapshot(
        &searcher,
        &generation,
        "mount-one/src/same.c",
        &auth,
        output_options,
    )
    .unwrap();
    assert_eq!(
        output_capped.history,
        recent_file_history(&fx.mount_one, &fx.commit_one, "src/same.c", output_options).unwrap()
    );
    assert!(output_capped.history.entries.is_empty());
    assert!(output_capped.history.truncated);
    assert!(!output_capped.history.complete);
    assert_eq!(
        output_capped.history.incomplete_reasons,
        vec![HistoryIncompleteReason::OutputByteLimitReached]
    );

    let limit_options = FileHistoryOptions {
        limit: 1,
        ..Default::default()
    };
    let limited = recent_mount_file_history_for_snapshot(
        &searcher,
        &generation,
        "mount-two/src/same.c",
        &auth,
        limit_options,
    )
    .unwrap();
    assert_eq!(
        limited.history,
        recent_file_history(&fx.mount_two, &fx.commit_two, "src/same.c", limit_options).unwrap()
    );
    assert_eq!(limited.history.entries.len(), 1);
    assert!(limited.history.truncated);
    assert!(!limited.history.complete);
    assert!(limited
        .history
        .incomplete_reasons
        .contains(&HistoryIncompleteReason::LimitReached));

    // Shallow boundary: empty/partial result is explicit and never complete.
    fs::write(
        fx.mount_one.join(".git").join("shallow"),
        format!("{}\n", fx.commit_one),
    )
    .unwrap();
    assert_eq!(
        git(&fx.mount_one, &["rev-parse", "--is-shallow-repository"]),
        "true"
    );
    let shallow = recent_mount_file_history_for_snapshot(
        &searcher,
        &generation,
        "mount-one/src/same.c",
        &auth,
        FileHistoryOptions::default(),
    )
    .unwrap();
    assert_eq!(
        shallow.history,
        recent_file_history(
            &fx.mount_one,
            &fx.commit_one,
            "src/same.c",
            FileHistoryOptions::default()
        )
        .unwrap()
    );
    assert!(shallow.history.shallow);
    assert!(!shallow.history.complete);
    assert!(!shallow.history.truncated);
    assert_eq!(
        shallow.history.incomplete_reasons,
        vec![HistoryIncompleteReason::ShallowRepository]
    );

    // Partial/promisor clone markers reuse the shared core protection
    // (UnsupportedRepository) and never produce complete history.
    git(
        &fx.mount_one,
        &["config", "extensions.partialClone", "origin"],
    );
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher,
            &generation,
            "mount-one/src/same.c",
            &auth,
            FileHistoryOptions::default()
        ),
        Err(MountFileHistoryError::History(
            HistoryError::UnsupportedRepository { .. }
        ))
    ));

    // Missing ancestor object fails closed with a typed error, not a partial
    // empty "complete" history.
    let missing_fx = base_fixture();
    build_index(&IndexOptions::new(&missing_fx.root, &missing_fx.index)).unwrap();
    let (missing_gen, _) = manifest_for(&missing_fx.index);
    let missing_searcher = open_searcher(&missing_fx.root, &missing_fx.index, &missing_gen);
    let rev_list = git(&missing_fx.mount_two, &["rev-list", &missing_fx.commit_two]);
    let parent = rev_list
        .lines()
        .nth(1)
        .expect("mount-two should have a parent")
        .trim()
        .to_string();
    let parent_object = missing_fx
        .mount_two
        .join(".git")
        .join("objects")
        .join(&parent[..2])
        .join(&parent[2..]);
    assert!(parent_object.is_file(), "expected loose parent object");
    fs::remove_file(&parent_object).unwrap();
    match recent_mount_file_history_for_snapshot(
        &missing_searcher,
        &missing_gen,
        "mount-two/src/same.c",
        &authorized(&missing_fx),
        FileHistoryOptions::default(),
    ) {
        Err(MountFileHistoryError::History(HistoryError::MissingObject { .. })) => {}
        other => panic!("expected typed MissingObject, got {other:?}"),
    }
}
