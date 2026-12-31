//! CLI tests for read-only `xref gc-plan` (#34).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use xref_index::pipeline::{build_index, IndexOptions};

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &dst.join(entry.file_name()));
        } else {
            fs::copy(entry.path(), dst.join(entry.file_name())).unwrap();
        }
    }
}

fn snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, rel: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let mut entries: Vec<_> = fs::read_dir(root.join(rel))
            .unwrap()
            .map(|entry| entry.unwrap())
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let rel_path = rel.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                walk(root, &rel_path, out);
            } else {
                out.insert(
                    rel_path.to_string_lossy().replace('\\', "/"),
                    fs::read(entry.path()).unwrap(),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, Path::new(""), &mut out);
    out
}

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_xref"))
        .args(args)
        .output()
        .unwrap()
}

fn fixture() -> (tempfile::TempDir, tempfile::TempDir, String, String, String) {
    let root = tempfile::tempdir().unwrap();
    let idx = tempfile::tempdir().unwrap();
    write(root.path(), "a.c", "int a(void) { return 1; }\n");
    write(root.path(), "b.c", "int b(void) { return 2; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen_a = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    write(root.path(), "a.c", "int a(void) { return 3; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen_b = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let orphan = "gen-orphan-cli".to_string();
    copy_dir(
        &idx.path().join("generations").join(&gen_a),
        &idx.path().join("generations").join(&orphan),
    );
    let manifest_path = idx
        .path()
        .join("generations")
        .join(&orphan)
        .join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["generation"] = Value::String(orphan.clone());
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    (root, idx, gen_a, gen_b, orphan)
}

#[test]
fn gc_plan_cli_reports_diagnostic_json_and_never_modifies_index() {
    let (_root, idx, gen_a, gen_b, orphan) = fixture();
    let before = snapshot(idx.path());
    let idx_s = idx.path().to_str().unwrap();

    let out = run(&["gc-plan", "-i", idx_s, "--json"]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.is_empty(),
        "success stderr must stay clean: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let plan: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(plan["diagnostic_only"], true);
    assert_eq!(plan["safe_to_delete"], false);
    assert_eq!(plan["actionable_cleanup_list"], false);
    assert_eq!(plan["current_generation"], gen_b.as_str());
    let protected: Vec<&str> = plan["protected_generations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["generation"].as_str().unwrap())
        .collect();
    assert!(protected.contains(&gen_a.as_str()));
    assert!(protected.contains(&gen_b.as_str()));
    assert!(!protected.contains(&orphan.as_str()));
    let orphans: Vec<&str> = plan["orphan_candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["generation"].as_str().unwrap())
        .collect();
    assert_eq!(orphans, vec![orphan.as_str()]);
    assert!(plan["dependencies"]["segments"]
        .as_array()
        .unwrap()
        .iter()
        .any(|dep| dep["generation"] == gen_a.as_str()));
    assert!(plan["dependencies"]["content_packs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|dep| dep["generation"] == gen_a.as_str()));

    // Explicit retained root protects the orphan too.
    let out = run(&["gc-plan", "-i", idx_s, "--retain", &orphan, "--json"]);
    assert!(out.status.success());
    let plan_retained: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        plan_retained["retained_roots"],
        serde_json::json!([orphan.as_str()])
    );
    assert!(plan_retained["orphan_candidates"]
        .as_array()
        .unwrap()
        .is_empty());

    // Human text output keeps diagnostic-only wording.
    let out = run(&["gc-plan", "-i", idx_s]);
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("diagnostic_only: true"), "{text}");
    assert!(text.contains("safe_to_delete: false"), "{text}");
    assert!(text.contains("not a cleanup list"), "{text}");
    assert!(
        text.contains(&format!("current_generation: {gen_b}")),
        "{text}"
    );

    // No files at all were modified or deleted.
    assert_eq!(snapshot(idx.path()), before);
}

#[test]
fn gc_plan_cli_fails_closed_without_plan_output() {
    let (_root, idx, gen_a, _gen_b, _orphan) = fixture();
    let before = snapshot(idx.path());
    let idx_s = idx.path().to_str().unwrap();

    // Publishing marker -> non-zero and empty stdout.
    fs::write(idx.path().join("CURRENT.tmp"), "publishing").unwrap();
    let out = run(&["gc-plan", "-i", idx_s, "--json"]);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty(), "fail closed must not emit a plan");
    assert!(String::from_utf8_lossy(&out.stderr).contains("CURRENT.tmp"));
    fs::remove_file(idx.path().join("CURRENT.tmp")).unwrap();

    // Missing referenced dependency file -> non-zero and empty stdout.
    let pack = idx
        .path()
        .join("generations")
        .join(&gen_a)
        .join("content.bin");
    let saved = fs::read(&pack).unwrap();
    fs::remove_file(&pack).unwrap();
    let out = run(&["gc-plan", "-i", idx_s, "--json"]);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("content pack")
            || String::from_utf8_lossy(&out.stderr).contains("missing")
    );
    fs::write(&pack, &saved).unwrap();

    assert_eq!(snapshot(idx.path()), before);
}

#[test]
fn gc_plan_cli_fails_closed_on_hot_lock_journal_without_touching_files() {
    let (_root, idx, _gen_a, _gen_b, _orphan) = fixture();
    let journal = idx.path().join(".lock.sqlite-journal");
    fs::write(&journal, b"pending-hot-journal").unwrap();
    let before = snapshot(idx.path());
    let idx_s = idx.path().to_str().unwrap();
    let out = run(&["gc-plan", "-i", idx_s, "--json"]);
    assert!(!out.status.success());
    assert!(
        out.stdout.is_empty(),
        "hot journal fail-closed must not emit a plan: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("journal") || stderr.contains("recovery"),
        "stderr: {stderr}"
    );
    assert_eq!(snapshot(idx.path()), before);
}
