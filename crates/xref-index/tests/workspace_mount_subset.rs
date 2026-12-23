//! Fixed-snapshot `.repo` manifest project subset capture (#127).
//!
//! Synthetic workspaces only: standard `.repo` manifest include stub with real
//! Git mounts, same project name at distinct mounts, same relative file name,
//! nested `a/tools` and same-prefix sibling `a2` ownership controls, unowned
//! root files, non-Git/unknown mounts and dirty selected mounts.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::Searcher;
use xref_search::parse_query;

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

fn init_git_mount(root: &Path, branch: &str, content: &str) -> String {
    fs::create_dir_all(root).unwrap();
    write(root, "src/same.c", content);
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "subset@example.test"]);
    git(root, &["config", "user.name", "Subset Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    git(
        root,
        &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
    );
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

fn repository_mounts(manifest: &Value) -> Vec<&str> {
    manifest["workspace_repositories"]["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["mount"].as_str().unwrap())
        .collect()
}

fn snapshot_paths(searcher: &Searcher) -> BTreeSet<String> {
    searcher
        .file_metas_in_order_page(0, 1000)
        .into_iter()
        .map(|meta| meta.path)
        .collect()
}

fn hit_paths(searcher: &Searcher, query: &str) -> BTreeSet<String> {
    searcher
        .search(&parse_query(query), 100)
        .unwrap()
        .hits
        .into_iter()
        .map(|hit| hit.path)
        .collect()
}

fn paths(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|item| item.to_string()).collect()
}

struct NestedFixture {
    root: tempfile::TempDir,
    commit_a: String,
    commit_tools: String,
    commit_a2: String,
    commit_b: String,
}

fn nested_fixture() -> NestedFixture {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        ".repo/manifest.xml",
        r#"<manifest><include name="default.xml"/></manifest>"#,
    );
    write(
        root.path(),
        ".repo/manifests/default.xml",
        r#"<manifest>
             <project name="shared/project" path="a" revision="declared/a"/>
             <project name="shared/project" path="a/tools" revision="declared/tools"/>
             <project name="shared/project" path="a2" revision="declared/a2"/>
             <project name="other/project" path="b" revision="declared/b"/>
             <project name="vendor/project" path="vendor/non-git"/>
           </manifest>"#,
    );
    let commit_a_initial = init_git_mount(
        &root.path().join("a"),
        "actual-a",
        "int a_sentinel(void) { return 101; }\nint a_call(void) { return a_sentinel(); }\n",
    );
    let commit_tools = init_git_mount(
        &root.path().join("a/tools"),
        "actual-tools",
        "int tools_sentinel(void) { return 202; }\nint tools_call(void) { return tools_sentinel(); }\n",
    );
    // Record the nested mount as a gitlink so parent mount `a` stays clean.
    let repo_a = root.path().join("a");
    git(&repo_a, &["add", "tools"]);
    git(
        &repo_a,
        &["commit", "-q", "-m", "record nested tools gitlink"],
    );
    let commit_a = git(&repo_a, &["rev-parse", "HEAD"]);
    assert_ne!(commit_a, commit_a_initial);
    assert!(
        git(&repo_a, &["status", "--porcelain"]).is_empty(),
        "parent mount a must be clean for the synthetic nested fixture"
    );
    let commit_a2 = init_git_mount(
        &root.path().join("a2"),
        "actual-a2",
        "int a2_sentinel(void) { return 303; }\nint a2_call(void) { return a2_sentinel(); }\n",
    );
    let commit_b = init_git_mount(
        &root.path().join("b"),
        "actual-b",
        "int b_sentinel(void) { return 404; }\nint b_call(void) { return b_sentinel(); }\n",
    );
    write(
        root.path(),
        "vendor/non-git/src/same.c",
        "int vendor_sentinel(void) { return 505; }\nint vendor_call(void) { return vendor_sentinel(); }\n",
    );
    write(
        root.path(),
        "loose.c",
        "int loose_sentinel(void) { return 606; }\n",
    );
    NestedFixture {
        root,
        commit_a,
        commit_tools,
        commit_a2,
        commit_b,
    }
}

#[test]
fn no_selector_still_captures_all_mounts_and_unowned_files() {
    let fx = nested_fixture();
    let idx = tempfile::tempdir().unwrap();
    let report = build_index(&IndexOptions::new(fx.root.path(), idx.path())).unwrap();
    assert!(!report.noop);
    assert!(report.selection.is_none());
    let json = report.to_json();
    assert!(json["selection"].is_null(), "{json}");
    assert_eq!(report.files, 6, "five mounts plus one unowned root file");
    let (_, manifest) = manifest_for(idx.path());
    assert!(
        manifest["workspace_repositories"]
            .get("selection")
            .is_none(),
        "no-selector builds keep the old workspace_repositories shape"
    );
    assert_eq!(
        repository_by_mount(&manifest, "a")["source_revision"]["commit"],
        fx.commit_a.as_str()
    );
    assert_eq!(
        repository_by_mount(&manifest, "a/tools")["source_revision"]["commit"],
        fx.commit_tools.as_str()
    );
    assert_eq!(
        repository_by_mount(&manifest, "a2")["source_revision"]["commit"],
        fx.commit_a2.as_str()
    );
    assert_eq!(
        repository_by_mount(&manifest, "b")["source_revision"]["commit"],
        fx.commit_b.as_str()
    );
    assert_eq!(
        repository_by_mount(&manifest, "vendor/non-git")["source_revision"]["status"],
        "unknown"
    );
    let searcher = Searcher::open(fx.root.path(), idx.path()).unwrap();
    assert_eq!(
        snapshot_paths(&searcher),
        paths(&[
            "a/src/same.c",
            "a/tools/src/same.c",
            "a2/src/same.c",
            "b/src/same.c",
            "loose.c",
            "vendor/non-git/src/same.c",
        ])
    );
    for (query, path) in [
        ("a_sentinel", "a/src/same.c"),
        ("tools_sentinel", "a/tools/src/same.c"),
        ("a2_sentinel", "a2/src/same.c"),
        ("b_sentinel", "b/src/same.c"),
        ("vendor_sentinel", "vendor/non-git/src/same.c"),
        ("loose_sentinel", "loose.c"),
    ] {
        assert_eq!(hit_paths(&searcher, query), paths(&[path]), "{query}");
    }
}

#[test]
fn longest_segment_mount_ownership_runs_before_selection_filtering() {
    let fx = nested_fixture();

    // Selecting `a` must not swallow nested `a/tools` or same-prefix sibling `a2`.
    let idx_a = tempfile::tempdir().unwrap();
    let mut opts = IndexOptions::new(fx.root.path(), idx_a.path());
    opts.selected_mounts = Some(vec!["a".to_string()]);
    let report = build_index(&opts).unwrap();
    assert!(!report.noop);
    assert_eq!(report.files, 1);
    assert_eq!(report.diagnostics.discovered_files, 1);
    assert_eq!(report.diagnostics.captured_files, 1);
    assert_eq!(report.diagnostics.skipped_files_total, 0);
    assert_eq!(report.diagnostics.skip_by_reason.total(), 0);
    assert!(report.to_json()["diagnostics"]["counts_consistent"]
        .as_bool()
        .unwrap());
    let selection = report.selection.as_ref().unwrap();
    assert_eq!(
        selection,
        &serde_json::json!({
            "schema_version": 1,
            "kind": "openxref-manifest-mount-subset",
            "mode": "explicit_mounts",
            "selected_mounts": ["a"],
            "captured_files": 1,
        })
    );
    assert_eq!(
        report.to_json()["selection"],
        *selection,
        "CLI --json selection metadata"
    );
    let (_, manifest) = manifest_for(idx_a.path());
    assert_eq!(repository_mounts(&manifest), vec!["a"]);
    assert_eq!(manifest["workspace_repositories"]["selection"], *selection);
    let repo_a = repository_by_mount(&manifest, "a");
    assert_eq!(repo_a["name"], "shared/project");
    assert_eq!(repo_a["files"], 1);
    assert_eq!(repo_a["source_revision"]["status"], "clean");
    assert_eq!(repo_a["source_revision"]["commit"], fx.commit_a.as_str());
    let searcher = Searcher::open(fx.root.path(), idx_a.path()).unwrap();
    assert_eq!(snapshot_paths(&searcher), paths(&["a/src/same.c"]));
    assert_eq!(hit_paths(&searcher, "a_sentinel"), paths(&["a/src/same.c"]));
    for absent in [
        "tools_sentinel",
        "a2_sentinel",
        "b_sentinel",
        "vendor_sentinel",
        "loose_sentinel",
    ] {
        assert!(
            hit_paths(&searcher, absent).is_empty(),
            "{absent} must not be visible or attributed to a"
        );
    }
    let meta = searcher.workspace_repositories_metadata().unwrap();
    assert_eq!(meta["selection"], *selection);
    assert_eq!(meta["repositories"].as_array().unwrap().len(), 1);

    // Child-only selection includes only the nested mount.
    let idx_tools = tempfile::tempdir().unwrap();
    let mut opts = IndexOptions::new(fx.root.path(), idx_tools.path());
    opts.selected_mounts = Some(vec!["a/tools".to_string()]);
    let report = build_index(&opts).unwrap();
    assert!(!report.noop);
    assert_eq!(report.files, 1);
    let (_, manifest) = manifest_for(idx_tools.path());
    assert_eq!(repository_mounts(&manifest), vec!["a/tools"]);
    let repo_tools = repository_by_mount(&manifest, "a/tools");
    assert_eq!(repo_tools["name"], "shared/project");
    assert_eq!(repo_tools["files"], 1);
    assert_eq!(
        repo_tools["source_revision"]["commit"],
        fx.commit_tools.as_str()
    );
    assert_eq!(
        manifest["workspace_repositories"]["selection"]["selected_mounts"],
        serde_json::json!(["a/tools"])
    );
    let searcher = Searcher::open(fx.root.path(), idx_tools.path()).unwrap();
    assert_eq!(snapshot_paths(&searcher), paths(&["a/tools/src/same.c"]));
    assert_eq!(
        hit_paths(&searcher, "tools_sentinel"),
        paths(&["a/tools/src/same.c"])
    );
    for absent in ["a_sentinel", "a2_sentinel", "b_sentinel", "loose_sentinel"] {
        assert!(hit_paths(&searcher, absent).is_empty(), "{absent}");
    }

    // Selecting `a` and `a/tools` keeps both distinct same-name mounts and
    // attributes each file to its longest mount owner.
    let idx_both = tempfile::tempdir().unwrap();
    let mut opts = IndexOptions::new(fx.root.path(), idx_both.path());
    opts.selected_mounts = Some(vec!["a/tools".to_string(), "a".to_string()]);
    let report = build_index(&opts).unwrap();
    assert_eq!(report.files, 2);
    let (_, manifest) = manifest_for(idx_both.path());
    assert_eq!(repository_mounts(&manifest), vec!["a", "a/tools"]);
    assert_eq!(
        repository_by_mount(&manifest, "a")["files"],
        1,
        "nested a/tools file must not be double counted under a"
    );
    assert_eq!(repository_by_mount(&manifest, "a/tools")["files"], 1);
    assert_eq!(
        manifest["workspace_repositories"]["selection"]["selected_mounts"],
        serde_json::json!(["a", "a/tools"]),
        "selection is a sorted set"
    );
    assert_eq!(
        manifest["workspace_repositories"]["selection"]["captured_files"],
        2
    );
    let searcher = Searcher::open(fx.root.path(), idx_both.path()).unwrap();
    assert_eq!(
        snapshot_paths(&searcher),
        paths(&["a/src/same.c", "a/tools/src/same.c"])
    );
    assert_eq!(hit_paths(&searcher, "a_sentinel"), paths(&["a/src/same.c"]));
    assert_eq!(
        hit_paths(&searcher, "tools_sentinel"),
        paths(&["a/tools/src/same.c"])
    );

    // Same-prefix sibling a2 is selectable on its own and never matched by `a`.
    let idx_a2 = tempfile::tempdir().unwrap();
    let mut opts = IndexOptions::new(fx.root.path(), idx_a2.path());
    opts.selected_mounts = Some(vec!["a2".to_string()]);
    build_index(&opts).unwrap();
    let (_, manifest) = manifest_for(idx_a2.path());
    assert_eq!(repository_mounts(&manifest), vec!["a2"]);
    let searcher = Searcher::open(fx.root.path(), idx_a2.path()).unwrap();
    assert_eq!(snapshot_paths(&searcher), paths(&["a2/src/same.c"]));
    assert_eq!(
        hit_paths(&searcher, "a2_sentinel"),
        paths(&["a2/src/same.c"])
    );
    assert!(hit_paths(&searcher, "a_sentinel").is_empty());

    // Non-normalized aliases normalize to the same mount; normalization is
    // documented and deterministic.
    let idx_alias = tempfile::tempdir().unwrap();
    let mut opts = IndexOptions::new(fx.root.path(), idx_alias.path());
    opts.selected_mounts = Some(vec!["./a//".to_string()]);
    let report = build_index(&opts).unwrap();
    assert_eq!(report.files, 1);
    let (_, manifest) = manifest_for(idx_alias.path());
    assert_eq!(
        manifest["workspace_repositories"]["selection"]["selected_mounts"],
        serde_json::json!(["a"])
    );
}

struct FlatFixture {
    root: tempfile::TempDir,
    commit_a: String,
    commit_b: String,
    commit_c: String,
}

fn flat_fixture() -> FlatFixture {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="a"/>
             <project name="shared/project" path="b"/>
             <project name="shared/project" path="c"/>
           </manifest>"#,
    );
    let commit_a = init_git_mount(
        &root.path().join("a"),
        "actual-a",
        "int a_sentinel(void) { return 1; }\n",
    );
    let commit_b = init_git_mount(
        &root.path().join("b"),
        "actual-b",
        "int b_sentinel(void) { return 2; }\n",
    );
    let commit_c = init_git_mount(
        &root.path().join("c"),
        "actual-c",
        "int c_sentinel(void) { return 3; }\n",
    );
    write(
        root.path(),
        "loose.c",
        "int loose_sentinel(void) { return 4; }\n",
    );
    FlatFixture {
        root,
        commit_a,
        commit_b,
        commit_c,
    }
}

#[test]
fn selection_set_changes_publish_new_generations_and_same_selection_is_noop() {
    let fx = flat_fixture();
    let idx = tempfile::tempdir().unwrap();

    // A: select two mounts (input order b,a -> normalized sorted a,b).
    let mut opts = IndexOptions::new(fx.root.path(), idx.path());
    opts.selected_mounts = Some(vec!["b".to_string(), "a".to_string()]);
    let report_ab = build_index(&opts).unwrap();
    assert!(!report_ab.noop);
    let gen_ab = report_ab.generation.clone();
    let (_, manifest_ab) = manifest_for(idx.path());
    assert_eq!(repository_mounts(&manifest_ab), vec!["a", "b"]);
    assert_eq!(
        manifest_ab["workspace_repositories"]["selection"]["selected_mounts"],
        serde_json::json!(["a", "b"])
    );
    let reader_ab = Searcher::open(fx.root.path(), idx.path()).unwrap();
    assert_eq!(
        snapshot_paths(&reader_ab),
        paths(&["a/src/same.c", "b/src/same.c"])
    );

    // B: remove b (A -> B) must publish, never no-op retain old member.
    opts.selected_mounts = Some(vec!["a".to_string()]);
    let report_a = build_index(&opts).unwrap();
    assert!(!report_a.noop, "selection change must publish");
    let gen_a = report_a.generation.clone();
    assert_ne!(gen_a, gen_ab);
    let (_, manifest_a) = manifest_for(idx.path());
    assert_eq!(repository_mounts(&manifest_a), vec!["a"]);
    assert_eq!(
        manifest_a["workspace_repositories"]["selection"]["selected_mounts"],
        serde_json::json!(["a"])
    );
    let reader_a = Searcher::open(fx.root.path(), idx.path()).unwrap();
    assert_eq!(snapshot_paths(&reader_a), paths(&["a/src/same.c"]));
    assert!(hit_paths(&reader_a, "b_sentinel").is_empty());
    // Fixed old A generation remains readable with its original files/identity.
    let old_ab = Searcher::open_generation(fx.root.path(), idx.path(), &gen_ab).unwrap();
    assert_eq!(
        snapshot_paths(&old_ab),
        paths(&["a/src/same.c", "b/src/same.c"])
    );
    assert_eq!(
        old_ab.workspace_repositories_metadata().unwrap()["selection"]["selected_mounts"],
        serde_json::json!(["a", "b"])
    );
    assert_eq!(
        repository_by_mount(
            &serde_json::json!({
                "workspace_repositories": old_ab.workspace_repositories_metadata().unwrap()
            }),
            "b"
        )["source_revision"]["commit"],
        fx.commit_b.as_str()
    );
    let old_manifest_ab: Value = serde_json::from_slice(
        &fs::read(
            idx.path()
                .join("generations")
                .join(&gen_ab)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        repository_by_mount(&old_manifest_ab, "a")["source_revision"]["commit"],
        fx.commit_a.as_str()
    );

    // Same selection and unchanged selected source: no-op keeps CURRENT.
    let current_before = fs::read(idx.path().join("CURRENT")).unwrap();
    let report_noop = build_index(&opts).unwrap();
    assert!(report_noop.noop);
    assert_eq!(report_noop.generation, gen_a);
    assert_eq!(
        report_noop.to_json()["selection"]["selected_mounts"],
        serde_json::json!(["a"])
    );
    assert_eq!(
        fs::read(idx.path().join("CURRENT")).unwrap(),
        current_before
    );

    // Unselected mount changes do not enter the selected snapshot and do not
    // force a new generation or misreport capture counts.
    write(
        &fx.root.path().join("b"),
        "src/same.c",
        "int b_sentinel(void) { return 22; }\n",
    );
    git(&fx.root.path().join("b"), &["add", "-A"]);
    git(
        &fx.root.path().join("b"),
        &["commit", "-q", "-m", "unselected b update"],
    );
    let report_noop_after_unselected = build_index(&opts).unwrap();
    assert!(
        report_noop_after_unselected.noop,
        "unselected mount changes must not publish in a selected subset"
    );
    assert_eq!(report_noop_after_unselected.generation, gen_a);
    assert_eq!(
        report_noop_after_unselected.diagnostics.discovered_files, 1,
        "unselected files are not counted as discovered or skipped"
    );
    assert_eq!(
        report_noop_after_unselected.diagnostics.skipped_files_total,
        0
    );

    // C: replace selection set with a+c (add c, keep excluding b).
    opts.selected_mounts = Some(vec!["a".to_string(), "c".to_string()]);
    let report_ac = build_index(&opts).unwrap();
    assert!(!report_ac.noop, "adding c must publish");
    let gen_ac = report_ac.generation.clone();
    assert_ne!(gen_ac, gen_a);
    assert_ne!(gen_ac, gen_ab);
    let (_, manifest_ac) = manifest_for(idx.path());
    assert_eq!(repository_mounts(&manifest_ac), vec!["a", "c"]);
    assert_eq!(
        manifest_ac["workspace_repositories"]["selection"]["selected_mounts"],
        serde_json::json!(["a", "c"])
    );
    assert_eq!(
        repository_by_mount(&manifest_ac, "c")["source_revision"]["commit"],
        fx.commit_c.as_str()
    );
    let searcher_ac = Searcher::open(fx.root.path(), idx.path()).unwrap();
    assert_eq!(
        snapshot_paths(&searcher_ac),
        paths(&["a/src/same.c", "c/src/same.c"])
    );
    assert_eq!(
        hit_paths(&searcher_ac, "c_sentinel"),
        paths(&["c/src/same.c"])
    );
    assert!(hit_paths(&searcher_ac, "b_sentinel").is_empty());

    // Move from a+c to c only (remove a): new generation, c only; prior
    // generations stay immutable.
    opts.selected_mounts = Some(vec!["c".to_string()]);
    let report_c = build_index(&opts).unwrap();
    assert!(!report_c.noop);
    let gen_c = report_c.generation.clone();
    assert_ne!(gen_c, gen_ac);
    let (_, manifest_c) = manifest_for(idx.path());
    assert_eq!(repository_mounts(&manifest_c), vec!["c"]);
    let searcher_c = Searcher::open(fx.root.path(), idx.path()).unwrap();
    assert_eq!(snapshot_paths(&searcher_c), paths(&["c/src/same.c"]));
    assert!(hit_paths(&searcher_c, "a_sentinel").is_empty());
    let old_ac = Searcher::open_generation(fx.root.path(), idx.path(), &gen_ac).unwrap();
    assert_eq!(
        snapshot_paths(&old_ac),
        paths(&["a/src/same.c", "c/src/same.c"])
    );
    assert_eq!(hit_paths(&old_ac, "a_sentinel"), paths(&["a/src/same.c"]));
    assert_eq!(
        repository_by_mount(
            &serde_json::json!({
                "workspace_repositories": old_ac.workspace_repositories_metadata().unwrap()
            }),
            "a"
        )["source_revision"]["commit"],
        fx.commit_a.as_str()
    );

    // Selected source change publishes with fresh commit/selection data.
    write(
        &fx.root.path().join("c"),
        "src/same.c",
        "int c_sentinel(void) { return 33; }\n",
    );
    git(&fx.root.path().join("c"), &["add", "-A"]);
    git(
        &fx.root.path().join("c"),
        &["commit", "-q", "-m", "selected c update"],
    );
    let commit_c_b = git(&fx.root.path().join("c"), &["rev-parse", "HEAD"]);
    let report_c_b = build_index(&opts).unwrap();
    assert!(!report_c_b.noop);
    assert_ne!(report_c_b.generation, gen_c);
    let (_, manifest_c_b) = manifest_for(idx.path());
    assert_eq!(
        repository_by_mount(&manifest_c_b, "c")["source_revision"]["commit"],
        commit_c_b.as_str()
    );
    // Old fixed C keeps the original commit and content.
    let old_c = Searcher::open_generation(fx.root.path(), idx.path(), &gen_c).unwrap();
    assert_eq!(
        repository_by_mount(
            &serde_json::json!({
                "workspace_repositories": old_c.workspace_repositories_metadata().unwrap()
            }),
            "c"
        )["source_revision"]["commit"],
        fx.commit_c.as_str()
    );
}

#[test]
fn selected_dirty_and_unknown_mounts_keep_explicit_identity_and_counts() {
    let fx = nested_fixture();
    // Dirty selected Git mount `a` (tracked worktree modification, not committed).
    write(
        &fx.root.path().join("a"),
        "src/same.c",
        "int a_sentinel(void) { return 999; }\nint a_call(void) { return a_sentinel(); }\n",
    );
    let idx = tempfile::tempdir().unwrap();
    let mut opts = IndexOptions::new(fx.root.path(), idx.path());
    opts.selected_mounts = Some(vec!["a".to_string(), "vendor/non-git".to_string()]);
    let report = build_index(&opts).unwrap();
    assert_eq!(report.files, 2);
    let (_, manifest) = manifest_for(idx.path());
    assert_eq!(repository_mounts(&manifest), vec!["a", "vendor/non-git"]);
    let dirty = repository_by_mount(&manifest, "a");
    assert_eq!(dirty["source_revision"]["status"], "dirty");
    assert_eq!(dirty["source_revision"]["dirty"], true);
    assert_eq!(
        dirty["source_revision"]["observed_head"],
        fx.commit_a.as_str()
    );
    assert!(dirty["source_revision"]["commit"].is_null());
    assert_eq!(dirty["files"], 1);
    let unknown = repository_by_mount(&manifest, "vendor/non-git");
    assert_eq!(unknown["source_revision"]["kind"], "directory");
    assert_eq!(unknown["source_revision"]["status"], "unknown");
    assert!(unknown["source_revision"]["commit"].is_null());
    assert_eq!(unknown["files"], 1);
    assert_eq!(
        manifest["workspace_repositories"]["selection"],
        serde_json::json!({
            "schema_version": 1,
            "kind": "openxref-manifest-mount-subset",
            "mode": "explicit_mounts",
            "selected_mounts": ["a", "vendor/non-git"],
            "captured_files": 2,
        })
    );
    // Unselected a/tools is still excluded even though recorded as gitlink.
    let searcher = Searcher::open(fx.root.path(), idx.path()).unwrap();
    assert_eq!(
        snapshot_paths(&searcher),
        paths(&["a/src/same.c", "vendor/non-git/src/same.c"])
    );
    assert!(hit_paths(&searcher, "tools_sentinel").is_empty());
}

#[test]
fn invalid_empty_unknown_and_ambiguous_mount_selections_fail_closed() {
    let fx = flat_fixture();
    let idx = tempfile::tempdir().unwrap();
    // Seed a valid full generation so unchanged CURRENT/manifest bytes can be checked.
    build_index(&IndexOptions::new(fx.root.path(), idx.path())).unwrap();
    let current_before = fs::read(idx.path().join("CURRENT")).unwrap();
    let generations_before = fs::read_dir(idx.path().join("generations"))
        .unwrap()
        .count();
    let manifest_path = idx
        .path()
        .join("generations")
        .join(String::from_utf8(current_before.clone()).unwrap().trim())
        .join("manifest.json");
    let manifest_before = fs::read(&manifest_path).unwrap();

    let cases: Vec<(Vec<String>, &str)> = vec![
        (vec![], "empty manifest mount selection"),
        (vec!["".to_string()], "empty project path"),
        (vec![".".to_string()], "empty project path"),
        (
            vec!["a/".to_string(), "a".to_string()],
            "duplicate/ambiguous",
        ),
        (
            vec!["./a".to_string(), "a//".to_string()],
            "duplicate/ambiguous",
        ),
        (vec!["unknown".to_string()], "unknown manifest mount"),
        (
            vec!["a".to_string(), "unknown".to_string()],
            "unknown manifest mount",
        ),
        (vec!["shared/project".to_string()], "unknown manifest mount"),
        (vec!["../a".to_string()], "invalid --mount selector"),
        (vec!["/a".to_string()], "invalid --mount selector"),
        (vec!["a/../b".to_string()], "invalid --mount selector"),
        (vec!["a:b".to_string()], "invalid --mount selector"),
        (vec!["a\\..\\b".to_string()], "invalid --mount selector"),
    ];
    for (selectors, expected) in cases {
        let mut opts = IndexOptions::new(fx.root.path(), idx.path());
        opts.selected_mounts = Some(selectors.clone());
        let error = build_index(&opts).unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains(expected),
            "selectors {selectors:?}: expected {expected:?} in {message}"
        );
        assert_eq!(
            fs::read(idx.path().join("CURRENT")).unwrap(),
            current_before,
            "selectors {selectors:?} must leave CURRENT untouched"
        );
        assert_eq!(
            fs::read(&manifest_path).unwrap(),
            manifest_before,
            "selectors {selectors:?} must leave generation manifest untouched"
        );
        assert_eq!(
            fs::read_dir(idx.path().join("generations"))
                .unwrap()
                .count(),
            generations_before,
            "selectors {selectors:?} must fail before creating a staging generation"
        );
    }

    // A plain single-repo checkout without a manifest cannot pretend to be a
    // multi-mount workspace selector target.
    let plain = tempfile::tempdir().unwrap();
    init_git_mount(
        plain.path(),
        "plain",
        "int plain_sentinel(void) { return 1; }\n",
    );
    let plain_idx = tempfile::tempdir().unwrap();
    let mut opts = IndexOptions::new(plain.path(), plain_idx.path());
    opts.selected_mounts = Some(vec!["src".to_string()]);
    let error = build_index(&opts).unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("unknown manifest mount") || message.contains("no manifest"),
        "unexpected plain-repo error: {message}"
    );
    assert!(
        !plain_idx.path().join("CURRENT").exists(),
        "failed selection must not publish CURRENT"
    );
    // No selector on the plain repo still indexes normally.
    let report_full = build_index(&IndexOptions::new(plain.path(), plain_idx.path())).unwrap();
    assert!(!report_full.noop);
    assert_eq!(report_full.files, 1);
    assert!(report_full.selection.is_none());

    let mut opts = IndexOptions::new(fx.root.path(), idx.path());
    opts.selected_mounts = Some(vec![]);
    let error = build_index(&opts).unwrap_err();
    assert!(
        format!("{error:#}").contains("empty manifest mount selection"),
        "{error:#}"
    );
}
