//! Real two-mount `.repo` fixtures for versioned per-repository provenance (#33).

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::Searcher;

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("git {args:?} failed to start: {e}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_mount(root: &Path, branch: &str, content: &str, remote: &str) -> String {
    write(root, "src/same.c", content);
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "openxref-test@example.com"]);
    git(root, &["config", "user.name", "OpenXref Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    git(
        root,
        &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
    );
    git(root, &["remote", "add", "origin", remote]);
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "initial"]);
    git(root, &["rev-parse", "HEAD"])
}

fn manifest_for(idx: &Path) -> (String, Value) {
    let generation = fs::read_to_string(idx.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let value: Value = serde_json::from_slice(
        &fs::read(
            idx.join("generations")
                .join(&generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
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

#[test]
fn two_git_mounts_with_same_project_name_and_same_relative_file_are_distinct() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="mount-one" revision="declared/one"/>
             <project name="shared/project" path="mount-two" revision="declared/two"/>
           </manifest>"#,
    );
    let remote_one = "https://example.invalid/private-one.git";
    let remote_two = "https://example.invalid/private-two.git";
    let mount_one = root.path().join("mount-one");
    let mount_two = root.path().join("mount-two");
    let commit_one = init_mount(
        &mount_one,
        "actual-one",
        "int same_fn(void) { return 1; }\n",
        remote_one,
    );
    let commit_two = init_mount(
        &mount_two,
        "actual-two",
        "int same_fn(void) { return 2; }\n",
        remote_two,
    );
    assert_ne!(commit_one, commit_two);

    let report = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let (gen_a, manifest_a) = manifest_for(idx.path());
    assert_eq!(report.generation, gen_a);
    let block = &manifest_a["workspace_repositories"];
    assert_eq!(block["schema_version"], 1);
    assert_eq!(block["kind"], "openxref-workspace-repositories");
    assert_eq!(block["mode"], "repo_manifest_mounts");
    let repositories = block["repositories"].as_array().unwrap();
    assert_eq!(repositories.len(), 2);
    assert_eq!(repositories[0]["mount"], "mount-one");
    assert_eq!(repositories[1]["mount"], "mount-two");
    assert_eq!(repositories[0]["name"], "shared/project");
    assert_eq!(repositories[1]["name"], "shared/project");
    assert_eq!(repositories[0]["files"], 1);
    assert_eq!(repositories[1]["files"], 1);

    let one = repository_by_mount(&manifest_a, "mount-one");
    assert_eq!(one["source_revision"]["schema_version"], 1);
    assert_eq!(one["source_revision"]["kind"], "git");
    assert_eq!(one["source_revision"]["status"], "clean");
    assert_eq!(one["source_revision"]["commit"], commit_one.as_str());
    assert_eq!(one["source_revision"]["observed_head"], commit_one.as_str());
    assert_eq!(one["source_revision"]["dirty"], false);
    assert_eq!(one["source_revision"]["capture"]["captured_files"], 1);
    assert_eq!(one["source_revision"]["capture"]["matched_head_blobs"], 1);
    let two = repository_by_mount(&manifest_a, "mount-two");
    assert_eq!(two["source_revision"]["kind"], "git");
    assert_eq!(two["source_revision"]["status"], "clean");
    assert_eq!(two["source_revision"]["commit"], commit_two.as_str());
    assert_eq!(two["source_revision"]["observed_head"], commit_two.as_str());
    assert_eq!(two["source_revision"]["dirty"], false);
    assert_eq!(two["source_revision"]["capture"]["captured_files"], 1);
    assert_eq!(two["source_revision"]["capture"]["matched_head_blobs"], 1);

    // No host absolute paths, remote URLs, or declared branch names leak into
    // the versioned metadata block.
    let block_text = serde_json::to_string(block).unwrap();
    for forbidden in [
        root.path().to_str().unwrap(),
        mount_one.to_str().unwrap(),
        mount_two.to_str().unwrap(),
        remote_one,
        remote_two,
        "declared/one",
        "declared/two",
        "refs/heads/declared",
    ] {
        assert!(
            !block_text.contains(forbidden),
            "workspace_repositories leaked {forbidden:?}: {block_text}"
        );
    }

    let old_reader = Searcher::open(root.path(), idx.path()).unwrap();
    let old_meta = old_reader.workspace_repositories_metadata().unwrap();
    assert_eq!(old_meta["repositories"][0]["mount"], "mount-one");
    assert_eq!(
        old_meta["repositories"][1]["source_revision"]["commit"],
        commit_two.as_str()
    );

    // Same bytes in mount-two, new HEAD (empty commit): the explicit rebuild
    // must publish a new generation carrying B for mount-two and A for mount-one.
    git(
        &mount_two,
        &["commit", "-q", "--allow-empty", "-m", "empty"],
    );
    let commit_two_b = git(&mount_two, &["rev-parse", "HEAD"]);
    assert_ne!(commit_two, commit_two_b);
    assert_eq!(
        old_reader.workspace_repositories_metadata().unwrap()["repositories"][1]["source_revision"]
            ["commit"],
        commit_two.as_str(),
        "loaded old snapshot must not follow live mount HEAD"
    );

    let report_b = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(
        !report_b.noop,
        "same bytes with a changed mount HEAD must publish"
    );
    let (gen_b, manifest_b) = manifest_for(idx.path());
    assert_ne!(gen_a, gen_b);
    let one_b = repository_by_mount(&manifest_b, "mount-one");
    let two_b = repository_by_mount(&manifest_b, "mount-two");
    assert_eq!(one_b["source_revision"]["commit"], commit_one.as_str());
    assert_eq!(two_b["source_revision"]["status"], "clean");
    assert_eq!(two_b["source_revision"]["commit"], commit_two_b.as_str());
    assert_eq!(
        two_b["source_revision"]["observed_head"],
        commit_two_b.as_str()
    );
    assert_eq!(report_b.facts.hits, 2, "content facts stay reusable");
    assert_eq!(report_b.facts.misses, 0);

    // Old generation manifest stays immutable with the original commits.
    let old_on_disk: Value = serde_json::from_slice(
        &fs::read(
            idx.path()
                .join("generations")
                .join(&gen_a)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        old_on_disk["workspace_repositories"]["repositories"][0]["source_revision"]["commit"],
        commit_one.as_str()
    );
    assert_eq!(
        old_on_disk["workspace_repositories"]["repositories"][1]["source_revision"]["commit"],
        commit_two.as_str()
    );

    // Rollback to the old generation remains readable and returns original metadata.
    fs::write(idx.path().join("CURRENT"), &gen_a).unwrap();
    let rolled_back = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(rolled_back.generation(), gen_a.as_str());
    assert_eq!(
        rolled_back.workspace_repositories_metadata().unwrap()["repositories"][1]
            ["source_revision"]["commit"],
        commit_two.as_str()
    );
    fs::write(idx.path().join("CURRENT"), &gen_b).unwrap();

    // Same mounts/commits again: no-op, CURRENT unchanged.
    let current_before = fs::read_to_string(idx.path().join("CURRENT")).unwrap();
    let report_c = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(report_c.noop);
    assert_eq!(report_c.generation, gen_b);
    assert_eq!(
        fs::read_to_string(idx.path().join("CURRENT")).unwrap(),
        current_before
    );
}

#[test]
fn unverifiable_and_non_git_mounts_are_explicit_unknown_without_absolute_paths() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="plain-mount"/>
             <project name="shared/project" path="missing-mount"/>
           </manifest>"#,
    );
    write(
        root.path(),
        "plain-mount/a.c",
        "int plain_fn(void) { return 0; }\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let (_, manifest) = manifest_for(idx.path());
    let repositories = manifest["workspace_repositories"]["repositories"]
        .as_array()
        .unwrap();
    assert_eq!(repositories.len(), 2);
    let plain = repository_by_mount(&manifest, "plain-mount");
    assert_eq!(plain["files"], 1);
    assert_eq!(plain["source_revision"]["status"], "unknown");
    assert_eq!(plain["source_revision"]["kind"], "directory");
    assert!(plain["source_revision"]["commit"].is_null());
    assert!(plain["source_revision"]["observed_head"].is_null());
    let missing = repository_by_mount(&manifest, "missing-mount");
    assert_eq!(missing["files"], 0);
    assert_eq!(missing["source_revision"]["kind"], "unknown");
    assert_eq!(missing["source_revision"]["status"], "unknown");
    assert!(missing["source_revision"]["commit"].is_null());
    assert!(missing["source_revision"]["observed_head"].is_null());
    assert!(missing["source_revision"]["reason"]
        .as_str()
        .unwrap()
        .contains("missing-mount"));

    let block_text = serde_json::to_string(&manifest["workspace_repositories"]).unwrap();
    assert!(
        !block_text.contains(root.path().to_str().unwrap()),
        "mount provenance leaked host path: {block_text}"
    );
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    let meta = searcher.workspace_repositories_metadata().unwrap();
    assert_eq!(
        meta["repositories"][0]["mount"], "missing-mount",
        "repositories are sorted by mount path"
    );
    assert_eq!(
        repository_by_mount(&manifest, "missing-mount")["mount"],
        "missing-mount"
    );
}
