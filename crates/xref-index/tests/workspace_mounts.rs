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
fn local_manifest_revision_override_is_recorded_separately_from_actual_head() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="project/one" path="mount-one" revision="declared/main-one"/>
             <project name="project/two" path="mount-two" revision="declared/main-two"/>
           </manifest>"#,
    );
    write(
        root.path(),
        ".repo/local_manifests/local.xml",
        r#"<manifest>
             <extend-project name="project/one" revision="local/override-one"/>
           </manifest>"#,
    );
    let mount_one = root.path().join("mount-one");
    let mount_two = root.path().join("mount-two");
    let commit_one = init_mount(
        &mount_one,
        "actual-one",
        "int one_fn(void) { return 1; }\n",
        "https://example.invalid/one.git",
    );
    let commit_two = init_mount(
        &mount_two,
        "actual-two",
        "int two_fn(void) { return 2; }\n",
        "https://example.invalid/two.git",
    );
    assert_ne!(commit_one, commit_two);

    let report_a = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let (gen_a, manifest_a) = manifest_for(idx.path());
    assert_eq!(report_a.generation, gen_a);
    let one = repository_by_mount(&manifest_a, "mount-one");
    let two = repository_by_mount(&manifest_a, "mount-two");
    assert_eq!(one["name"], "project/one");
    assert_eq!(two["name"], "project/two");
    assert_eq!(
        one["revision_override"],
        serde_json::json!({
            "source": "local_manifest",
            "form": "extend_project",
            "declared_revision": "local/override-one"
        })
    );
    assert!(two["revision_override"].is_null());
    // Actual identity remains the real mount HEAD, never the declaration.
    assert_eq!(one["source_revision"]["status"], "clean");
    assert_eq!(one["source_revision"]["commit"], commit_one.as_str());
    assert_eq!(one["source_revision"]["observed_head"], commit_one.as_str());
    assert_eq!(two["source_revision"]["commit"], commit_two.as_str());
    assert_ne!(
        one["revision_override"]["declared_revision"],
        commit_one.as_str()
    );
    let block_text = serde_json::to_string(&manifest_a["workspace_repositories"]).unwrap();
    assert!(
        !block_text.contains("declared/main-one") && !block_text.contains("declared/main-two"),
        "main manifest declarations must not leak as identity: {block_text}"
    );
    let old_reader = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(
        old_reader.workspace_repositories_metadata().unwrap()["repositories"][0]
            ["revision_override"]["declared_revision"],
        "local/override-one"
    );

    // Same bytes/HEADs but changed local override declaration publishes B;
    // actual commit fields stay actual HEAD, old A stays immutable.
    write(
        root.path(),
        ".repo/local_manifests/local.xml",
        r#"<manifest>
             <extend-project name="project/one" revision="local/override-one-v2"/>
           </manifest>"#,
    );
    let report_b = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(!report_b.noop, "override declaration change must publish");
    let (gen_b, manifest_b) = manifest_for(idx.path());
    assert_ne!(gen_a, gen_b);
    let one_b = repository_by_mount(&manifest_b, "mount-one");
    assert_eq!(
        one_b["revision_override"]["declared_revision"],
        "local/override-one-v2"
    );
    assert_eq!(one_b["source_revision"]["commit"], commit_one.as_str());
    assert_eq!(
        repository_by_mount(&manifest_b, "mount-two")["revision_override"],
        Value::Null
    );
    assert_eq!(report_b.facts.hits, 2);
    assert_eq!(report_b.facts.misses, 0);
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
        repository_by_mount(&old_on_disk, "mount-one")["revision_override"]["declared_revision"],
        "local/override-one"
    );
    assert_eq!(
        old_reader.workspace_repositories_metadata().unwrap()["repositories"][0]
            ["revision_override"]["declared_revision"],
        "local/override-one"
    );
    // Rollback to A keeps old declaration; B unchanged on disk.
    fs::write(idx.path().join("CURRENT"), &gen_a).unwrap();
    let rolled_back = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(
        rolled_back.workspace_repositories_metadata().unwrap()["repositories"][0]
            ["revision_override"]["declared_revision"],
        "local/override-one"
    );
    fs::write(idx.path().join("CURRENT"), &gen_b).unwrap();
    let current_before = fs::read(idx.path().join("CURRENT")).unwrap();
    let manifest_b_before = fs::read(
        idx.path()
            .join("generations")
            .join(&gen_b)
            .join("manifest.json"),
    )
    .unwrap();
    let noop = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(noop.noop);
    assert_eq!(noop.generation, gen_b);

    // Unsupported local override fails closed before publishing; CURRENT and
    // the existing generation manifest stay byte-identical.
    write(
        root.path(),
        ".repo/local_manifests/local.xml",
        r#"<manifest><remove-project name="project/one"/></manifest>"#,
    );
    let error = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap_err();
    assert!(
        error.to_string().contains("only <extend-project"),
        "unexpected error: {error:#}"
    );
    assert_eq!(
        fs::read(idx.path().join("CURRENT")).unwrap(),
        current_before
    );
    assert_eq!(
        fs::read(
            idx.path()
                .join("generations")
                .join(&gen_b)
                .join("manifest.json")
        )
        .unwrap(),
        manifest_b_before
    );

    // A sibling element after an already-closed empty root must also fail and
    // leave CURRENT/generation bytes untouched.
    write(
        root.path(),
        ".repo/local_manifests/local.xml",
        r#"<manifest/><extend-project name="project/one" revision="after-root"/>"#,
    );
    let error = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("outside a closed <manifest> root"),
        "unexpected closed-root error: {error:#}"
    );
    assert_eq!(
        fs::read(idx.path().join("CURRENT")).unwrap(),
        current_before
    );
    assert_eq!(
        fs::read(
            idx.path()
                .join("generations")
                .join(&gen_b)
                .join("manifest.json")
        )
        .unwrap(),
        manifest_b_before
    );
    assert_eq!(
        old_reader.workspace_repositories_metadata().unwrap()["repositories"][0]
            ["revision_override"]["declared_revision"],
        "local/override-one"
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

#[test]
fn standard_stub_manifest_root_two_real_git_mounts_same_name_same_file_and_unknowns() {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(
        root.path(),
        ".repo/manifest.xml",
        r#"<manifest><include name="default.xml"/></manifest>"#,
    );
    write(
        root.path(),
        ".repo/manifests/default.xml",
        r#"<manifest>
             <include name="sub/nested.xml"/>
             <project name="shared/project" path="mount-one" revision="declared/one"/>
             <project name="shared/project" path="mount-two" revision="declared/two"/>
             <project name="plain/project" path="plain-mount"/>
             <project name="missing/project" path="missing-mount"/>
           </manifest>"#,
    );
    write(
        root.path(),
        ".repo/manifests/sub/nested.xml",
        r#"<manifest><include name="root-extra.xml"/></manifest>"#,
    );
    write(
        root.path(),
        ".repo/manifests/root-extra.xml",
        r#"<manifest><project name="extra/project" path="extra-mount"/></manifest>"#,
    );
    write(
        root.path(),
        "extra-mount/extra.c",
        "int extra_fn(void) { return 9; }\n",
    );
    write(
        root.path(),
        "plain-mount/a.c",
        "int plain_fn(void) { return 0; }\n",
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

    let report_a = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let (gen_a, manifest_a) = manifest_for(idx.path());
    assert_eq!(report_a.generation, gen_a);
    let repositories = manifest_a["workspace_repositories"]["repositories"]
        .as_array()
        .unwrap();
    let mounts: Vec<&str> = repositories
        .iter()
        .map(|entry| entry["mount"].as_str().unwrap())
        .collect();
    assert_eq!(
        mounts,
        vec![
            "extra-mount",
            "missing-mount",
            "mount-one",
            "mount-two",
            "plain-mount"
        ]
    );
    assert_eq!(repositories.len(), 5);
    let one = repository_by_mount(&manifest_a, "mount-one");
    assert_eq!(one["name"], "shared/project");
    assert_eq!(one["files"], 1);
    assert_eq!(one["source_revision"]["status"], "clean");
    assert_eq!(one["source_revision"]["commit"], commit_one.as_str());
    assert_eq!(one["source_revision"]["observed_head"], commit_one.as_str());
    let two = repository_by_mount(&manifest_a, "mount-two");
    assert_eq!(two["name"], "shared/project");
    assert_eq!(two["files"], 1);
    assert_eq!(two["source_revision"]["status"], "clean");
    assert_eq!(two["source_revision"]["commit"], commit_two.as_str());
    assert_eq!(two["source_revision"]["observed_head"], commit_two.as_str());
    assert_ne!(
        one["source_revision"]["capture"]["source_fingerprint"],
        two["source_revision"]["capture"]["source_fingerprint"]
    );
    let extra = repository_by_mount(&manifest_a, "extra-mount");
    assert_eq!(extra["name"], "extra/project");
    assert_eq!(extra["files"], 1);
    assert_eq!(extra["source_revision"]["kind"], "directory");
    assert_eq!(extra["source_revision"]["status"], "unknown");
    assert!(extra["source_revision"]["commit"].is_null());
    let plain = repository_by_mount(&manifest_a, "plain-mount");
    assert_eq!(plain["name"], "plain/project");
    assert_eq!(plain["files"], 1);
    assert_eq!(plain["source_revision"]["kind"], "directory");
    assert_eq!(plain["source_revision"]["status"], "unknown");
    assert!(plain["source_revision"]["commit"].is_null());
    let missing = repository_by_mount(&manifest_a, "missing-mount");
    assert_eq!(missing["files"], 0);
    assert_eq!(missing["source_revision"]["kind"], "unknown");
    assert_eq!(missing["source_revision"]["status"], "unknown");
    assert!(missing["source_revision"]["commit"].is_null());
    assert!(missing["source_revision"]["observed_head"].is_null());

    let block_text = serde_json::to_string(&manifest_a["workspace_repositories"]).unwrap();
    for forbidden in [
        root.path().to_str().unwrap(),
        remote_one,
        remote_two,
        "declared/one",
        "declared/two",
    ] {
        assert!(
            !block_text.contains(forbidden),
            "workspace_repositories leaked {forbidden:?}: {block_text}"
        );
    }

    let old_reader = Searcher::open(root.path(), idx.path()).unwrap();
    assert_eq!(
        old_reader.workspace_repositories_metadata().unwrap()["repositories"][2]["source_revision"]
            ["commit"],
        commit_one.as_str()
    );

    // Update mount-one content/HEAD: B publishes new commit for mount-one while
    // mount-two stays at its commit; old A generation/reader do not drift.
    write(
        &mount_one,
        "src/same.c",
        "int same_fn(void) { return 10; }\n",
    );
    git(&mount_one, &["add", "src/same.c"]);
    git(&mount_one, &["commit", "-q", "-m", "mount-one update"]);
    let commit_one_b = git(&mount_one, &["rev-parse", "HEAD"]);
    assert_ne!(commit_one, commit_one_b);
    let report_b = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(!report_b.noop);
    let (gen_b, manifest_b) = manifest_for(idx.path());
    assert_ne!(gen_a, gen_b);
    let one_b = repository_by_mount(&manifest_b, "mount-one");
    assert_eq!(one_b["source_revision"]["status"], "clean");
    assert_eq!(one_b["source_revision"]["commit"], commit_one_b.as_str());
    assert_eq!(
        repository_by_mount(&manifest_b, "mount-two")["source_revision"]["commit"],
        commit_two.as_str()
    );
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
        repository_by_mount(&old_on_disk, "mount-one")["source_revision"]["commit"],
        commit_one.as_str()
    );
    assert_eq!(
        repository_by_mount(&old_on_disk, "mount-two")["source_revision"]["commit"],
        commit_two.as_str()
    );
    assert_eq!(
        old_reader.workspace_repositories_metadata().unwrap()["repositories"][2]["source_revision"]
            ["commit"],
        commit_one.as_str()
    );
    let noop = build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    assert!(noop.noop);
    assert_eq!(noop.generation, gen_b);
}
