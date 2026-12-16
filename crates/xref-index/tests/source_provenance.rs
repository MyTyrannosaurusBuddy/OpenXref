//! Real local Git / non-Git fixtures for capture-time source provenance (#33).

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::Searcher;
use xref_search::parse_query;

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

fn init_repo(root: &Path) -> String {
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "openxref-test@example.com"]);
    git(root, &["config", "user.name", "OpenXref Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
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

#[test]
fn clean_git_capture_switches_head_and_keeps_old_generation_readable() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 1; }\n");
    let commit_a = init_repo(root.path());

    let report_a = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let (gen_a, manifest_a) = manifest_for(idx.path());
    assert_eq!(report_a.generation, gen_a);
    let source_a = &manifest_a["source_revision"];
    assert_eq!(source_a["schema_version"], 1);
    assert_eq!(source_a["kind"], "git");
    assert_eq!(source_a["status"], "clean");
    assert_eq!(source_a["commit"], commit_a.as_str());
    assert_eq!(source_a["observed_head"], commit_a.as_str());
    assert_eq!(source_a["dirty"], false);
    assert_eq!(source_a["capture"]["captured_files"], 1);
    assert_eq!(source_a["capture"]["matched_head_blobs"], 1);
    assert_eq!(source_a["capture"]["untracked_in_index_count"], 0);
    assert_eq!(source_a["capture"]["modified_in_index_count"], 0);
    assert_eq!(
        source_a["capture"]["source_fingerprint"]
            .as_str()
            .unwrap()
            .len(),
        64
    );

    let old = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(old.generation(), gen_a.as_str());
    assert_eq!(
        old.source_revision_metadata().unwrap()["commit"],
        commit_a.as_str()
    );

    // Move HEAD to a new commit with changed content; the loaded snapshot and
    // the immutable old generation must keep their original provenance.
    write(root.path(), "a.c", "int a(void) { return 2; }\n");
    write(root.path(), "b.c", "int b(void) { return 3; }\n");
    git(root.path(), &["add", "."]);
    git(root.path(), &["commit", "-q", "-m", "second"]);
    let commit_b = git(root.path(), &["rev-parse", "HEAD"]);
    assert_ne!(commit_a, commit_b);
    assert_eq!(
        old.source_revision_metadata().unwrap()["commit"],
        commit_a.as_str(),
        "old loaded snapshot must not follow live HEAD"
    );
    let (_, manifest_a_again) = manifest_for(idx.path());
    assert_eq!(
        manifest_a_again["source_revision"]["commit"],
        commit_a.as_str()
    );

    let report_b = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(
        !report_b.noop,
        "changed content must publish a new generation"
    );
    let (gen_b, manifest_b) = manifest_for(idx.path());
    assert_ne!(gen_a, gen_b);
    let source_b = &manifest_b["source_revision"];
    assert_eq!(source_b["status"], "clean");
    assert_eq!(source_b["commit"], commit_b.as_str());
    assert_eq!(source_b["capture"]["captured_files"], 2);
    assert_eq!(source_b["capture"]["matched_head_blobs"], 2);

    // Old generation manifest remains untouched and its generation is still
    // loadable (simulate rollback by pointing CURRENT back to gen_a).
    let old_manifest_on_disk: Value = serde_json::from_slice(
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
        old_manifest_on_disk["source_revision"]["commit"],
        commit_a.as_str()
    );
    fs::write(idx.path().join("CURRENT"), &gen_a).unwrap();
    let rolled_back = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(rolled_back.generation(), gen_a.as_str());
    assert_eq!(
        rolled_back.source_revision_metadata().unwrap()["commit"],
        commit_a.as_str()
    );
    assert_eq!(
        rolled_back
            .search(&parse_query("return"), 10)
            .unwrap()
            .hits
            .len(),
        1
    );
}

#[test]
fn dirty_git_capture_including_untracked_file_is_never_exact_commit() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "tracked.c",
        "int tracked(void) { return 0; }\n",
    );
    let commit = init_repo(root.path());

    write(
        root.path(),
        "tracked.c",
        "int tracked(void) { return 1; }\n",
    );
    write(
        root.path(),
        "untracked.c",
        "int untracked_fn(void) { return 7; }\n",
    );
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let (_, manifest) = manifest_for(idx.path());
    let source = &manifest["source_revision"];
    assert_eq!(source["status"], "dirty");
    assert_eq!(source["kind"], "git");
    assert!(
        source["commit"].is_null(),
        "dirty capture must not claim commit"
    );
    assert_eq!(source["observed_head"], commit.as_str());
    assert_eq!(source["dirty"], true);
    assert_eq!(source["capture"]["modified_in_index_count"], 1);
    assert_eq!(source["capture"]["modified_in_index"][0], "tracked.c");
    assert_eq!(source["capture"]["untracked_in_index_count"], 1);
    assert_eq!(source["capture"]["untracked_in_index"][0], "untracked.c");
    assert!(source["capture"]["worktree_dirty_count"].as_u64().unwrap() >= 2);
    assert!(source["reason"]
        .as_str()
        .unwrap()
        .contains("untracked file(s) entered the index"));

    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    assert!(searcher
        .store()
        .file_by_path("untracked.c")
        .unwrap()
        .is_some());
    assert_eq!(
        searcher
            .search(&parse_query("untracked_fn"), 10)
            .unwrap()
            .hits
            .len(),
        1
    );
    assert_eq!(
        searcher.source_revision_metadata().unwrap()["status"],
        "dirty"
    );
}

#[test]
fn non_git_directory_reports_unknown_without_builder_commit() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let (_, manifest) = manifest_for(idx.path());
    let source = &manifest["source_revision"];
    assert_eq!(source["kind"], "directory");
    assert_eq!(source["status"], "unknown");
    assert!(source["commit"].is_null());
    assert!(source["observed_head"].is_null());
    assert!(source["dirty"].is_null());
    assert!(source["reason"]
        .as_str()
        .unwrap()
        .contains("not a git work tree"));

    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    let stored = searcher.source_revision_metadata().unwrap();
    assert_eq!(stored["status"], "unknown");
    assert!(stored["commit"].is_null());
}

#[test]
fn index_output_directory_inside_repo_does_not_dirty_provenance() {
    let root = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 0; }\n");
    let commit = init_repo(root.path());
    let idx = root.path().join(".xref");
    build_index(&IndexOptions::new(root.path(), &idx)).unwrap();
    let (_, manifest) = manifest_for(&idx);
    let source = &manifest["source_revision"];
    assert_eq!(source["status"], "clean", "{source}");
    assert_eq!(source["commit"], commit.as_str());
    assert_eq!(source["capture"]["worktree_dirty_count"], 0);
}

#[test]
fn legacy_manifest_without_source_revision_stays_readable() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 0; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let (generation, mut manifest) = manifest_for(idx.path());
    manifest.as_object_mut().unwrap().remove("source_revision");
    fs::write(
        idx.path()
            .join("generations")
            .join(&generation)
            .join("manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let searcher = Searcher::open(root.path(), idx.path()).unwrap();
    assert!(searcher.source_revision_metadata().is_none());
    assert_eq!(
        searcher
            .search(&parse_query("return"), 10)
            .unwrap()
            .hits
            .len(),
        1
    );
}
