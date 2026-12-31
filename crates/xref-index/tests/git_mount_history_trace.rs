//! Single-process GIT_TRACE proof that rejected multi-repository mount
//! history requests perform zero Git queries (#261), and that a valid query
//! reuses the bounded read-only single-root core.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use xref_index::history::{
    recent_mount_file_history_for_snapshot, AuthorizedMountRoot, FileHistoryOptions,
    MountFileHistoryError,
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

fn command_count(trace_path: &Path, command: &str) -> usize {
    let marker = format!(" {command} ");
    fs::read_to_string(trace_path)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains("trace: built-in: git ") && line.contains(&marker))
        .count()
}

#[test]
fn rejected_mount_requests_spawn_zero_git_and_valid_queries_use_read_only_core() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("workspace");
    let index = tmp.path().join("index");
    fs::create_dir_all(&root).unwrap();
    write(
        &root,
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="mount-one" revision="declared/one"/>
             <project name="shared/project" path="mount-two" revision="declared/two"/>
             <project name="vendor/project" path="vendor/non-git"/>
           </manifest>"#,
    );
    let mount_one = root.join("mount-one");
    let mount_two = root.join("mount-two");
    init_repo(&mount_one, "Mount One", "one@example.test");
    write(&mount_one, "src/same.c", "int one(void) { return 1; }\n");
    write(&mount_one, "src/bin.dat", "abc\0def");
    let _one_old = commit_all(&mount_one, "one old");
    write(&mount_one, "src/same.c", "int one(void) { return 2; }\n");
    let one_head = commit_all(&mount_one, "one head");
    init_repo(&mount_two, "Mount Two", "two@example.test");
    write(&mount_two, "src/same.c", "int two(void) { return 10; }\n");
    let _two_old = commit_all(&mount_two, "two old");
    write(&mount_two, "src/same.c", "int two(void) { return 20; }\n");
    let two_head = commit_all(&mount_two, "two head");
    write(
        &root,
        "vendor/non-git/src/vendor.c",
        "int vendor(void) { return 0; }\n",
    );
    write(&root, "loose.c", "int loose(void) { return 0; }\n");

    build_index(&IndexOptions::new(&root, &index)).unwrap();
    let (generation, _) = manifest_for(&index);
    let searcher = Searcher::open_generation(&root, &index, &generation).unwrap();
    let legacy = open_with_mutated_manifest(&root, &index, &generation, |manifest| {
        manifest
            .as_object_mut()
            .unwrap()
            .remove("workspace_repositories");
    });
    let overlap = open_with_mutated_manifest(&root, &index, &generation, |manifest| {
        let mut nested = manifest["workspace_repositories"]["repositories"][0].clone();
        nested["mount"] = serde_json::json!("mount-one/nested");
        manifest["workspace_repositories"]["repositories"]
            .as_array_mut()
            .unwrap()
            .push(nested);
    });
    let absolute_project = open_with_mutated_manifest(&root, &index, &generation, |manifest| {
        manifest["workspace_repositories"]["repositories"][0]["name"] =
            serde_json::json!(mount_one.to_string_lossy().into_owned());
    });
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

    let trace_path = tmp.path().join("git-trace.log");
    let _trace_guard = EnvGuard::set("GIT_TRACE", &trace_path);

    // Every rejected request below must fail before any Git child is spawned.
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher,
            "wrong-pin",
            "mount-one/src/same.c",
            &auth,
            options
        ),
        Err(MountFileHistoryError::SnapshotMismatch { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher,
            &generation,
            "mount-one/../escape.c",
            &auth,
            options
        ),
        Err(MountFileHistoryError::History(
            xref_index::history::HistoryError::InvalidPath { .. }
        ))
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(&searcher, &generation, "loose.c", &auth, options),
        Err(MountFileHistoryError::MountNotFound { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher,
            &generation,
            "mount-one/src/bin.dat",
            &auth,
            options
        ),
        Err(MountFileHistoryError::UncapturedFile { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher,
            &generation,
            "vendor/non-git/src/vendor.c",
            &auth,
            options
        ),
        Err(MountFileHistoryError::MountProvenanceUnavailable { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher,
            &generation,
            "mount-one/src/same.c",
            &[],
            options
        ),
        Err(MountFileHistoryError::MountNotAuthorized { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &searcher,
            &generation,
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
            &searcher,
            &generation,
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
            &legacy,
            &generation,
            "mount-one/src/same.c",
            &auth,
            options
        ),
        Err(MountFileHistoryError::WorkspaceRepositoriesUnavailable { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &overlap,
            &generation,
            "mount-one/src/same.c",
            &auth,
            options
        ),
        Err(MountFileHistoryError::InvalidWorkspaceRepositories { .. })
    ));
    assert!(matches!(
        recent_mount_file_history_for_snapshot(
            &absolute_project,
            &generation,
            "mount-one/src/same.c",
            &auth,
            options
        ),
        Err(MountFileHistoryError::MountProvenanceUnavailable { .. })
    ));
    let trace_after_rejections = fs::read_to_string(&trace_path).unwrap_or_default();
    assert!(
        trace_after_rejections.trim().is_empty(),
        "rejected requests must perform zero Git queries, got trace:\n{trace_after_rejections}"
    );

    // Positive control: legal same-name distinct mounts are accepted and the
    // shared #70 core runs read-only Git plumbing.
    let one = recent_mount_file_history_for_snapshot(
        &searcher,
        &generation,
        "mount-one/src/same.c",
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(one.mount, "mount-one");
    assert_eq!(one.recorded_commit, one_head);
    let two = recent_mount_file_history_for_snapshot(
        &searcher,
        &generation,
        "mount-two/src/same.c",
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(two.mount, "mount-two");
    assert_eq!(two.recorded_commit, two_head);
    assert_ne!(one.recorded_commit, two.recorded_commit);

    let trace = fs::read_to_string(&trace_path).unwrap();
    assert!(
        trace.contains("trace: built-in: git "),
        "positive control must be traced: {trace}"
    );
    assert_eq!(command_count(&trace_path, "rev-list"), 2);
    assert_eq!(command_count(&trace_path, "status"), 0, "{trace}");
    assert_eq!(command_count(&trace_path, "checkout"), 0, "{trace}");
    assert_eq!(command_count(&trace_path, "fetch"), 0, "{trace}");
    assert!(!trace.to_ascii_lowercase().contains("git-remote-"));
    assert!(!trace.contains("rev-parse HEAD"));
    assert!(!trace.contains("rev-parse --verify HEAD"));
}
