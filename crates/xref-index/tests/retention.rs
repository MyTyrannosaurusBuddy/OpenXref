//! Read-only retained-generation diagnostic plan tests (#34).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::Value;
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::retention::diagnostic_plan;
use xref_index::segments::segment_refs;

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let ty = entry.file_type().unwrap();
        if ty.is_dir() {
            copy_dir(&entry.path(), &dst.join(entry.file_name()));
        } else {
            fs::copy(entry.path(), dst.join(entry.file_name())).unwrap();
        }
    }
}

fn manifest_for(idx: &Path, generation: &str) -> Value {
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

fn write_manifest(idx: &Path, generation: &str, manifest: &Value) {
    fs::write(
        idx.join("generations")
            .join(generation)
            .join("manifest.json"),
        serde_json::to_vec_pretty(manifest).unwrap(),
    )
    .unwrap();
}

fn tree_snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, rel: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let mut entries: Vec<_> = fs::read_dir(root.join(rel))
            .unwrap()
            .map(|entry| entry.unwrap())
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let rel_path = rel.join(entry.file_name());
            let ty = entry.file_type().unwrap();
            if ty.is_dir() {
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

    // Change only a.c so B references A's unchanged b.c content pack and A's
    // previous trigram segment.
    write(root.path(), "a.c", "int a(void) { return 10; }\n");
    build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
    let gen_b = fs::read_to_string(idx.path().join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    assert_ne!(gen_a, gen_b);
    let manifest_b = manifest_for(idx.path(), &gen_b);
    let seg_refs = segment_refs(&manifest_b, &gen_b).unwrap();
    assert!(
        seg_refs.iter().any(|seg| seg.generation == gen_a),
        "B must reference A's segment: {manifest_b}"
    );
    assert!(
        manifest_b["content"]["packs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|pack| pack["generation"] == gen_a.as_str()),
        "B must reference A's content pack: {manifest_b}"
    );

    // An unrelated orphan generation with a valid current-format manifest.
    let orphan = "gen-orphan-fixture".to_string();
    let orphan_dir = idx.path().join("generations").join(&orphan);
    copy_dir(&idx.path().join("generations").join(&gen_a), &orphan_dir);
    let mut orphan_manifest = manifest_for(idx.path(), &gen_a);
    orphan_manifest["generation"] = Value::String(orphan.clone());
    write_manifest(idx.path(), &orphan, &orphan_manifest);

    (root, idx, gen_a, gen_b, orphan)
}

#[test]
fn diagnostic_plan_protects_shared_dependencies_and_never_modifies_files() {
    let (_root, idx, gen_a, gen_b, orphan) = fixture();
    let before = tree_snapshot(idx.path());

    let plan = diagnostic_plan(idx.path(), &[]).unwrap();
    assert_eq!(plan["schema_version"], 1);
    assert_eq!(plan["kind"], "openxref-retained-gc-diagnostic");
    assert_eq!(plan["diagnostic_only"], true);
    assert_eq!(plan["safe_to_delete"], false);
    assert_eq!(plan["actionable_cleanup_list"], false);
    assert_eq!(plan["current_generation"], gen_b.as_str());
    assert_eq!(plan["retained_roots"], serde_json::json!([]));
    assert_eq!(
        plan["blocked_reasons"],
        serde_json::json!([
            "active_reader_information_unavailable",
            "orphan_cross_generation_dependencies_present",
            "orphan_candidates_present"
        ])
    );
    assert_eq!(plan["active_reader_information"]["available"], false);
    assert!(plan["active_reader_information"]["reason"]
        .as_str()
        .unwrap()
        .contains("cannot prove"));

    let protected = plan["protected_generations"].as_array().unwrap();
    let protected_by_gen: BTreeMap<&str, &Value> = protected
        .iter()
        .map(|entry| (entry["generation"].as_str().unwrap(), entry))
        .collect();
    assert_eq!(protected_by_gen.len(), 2, "{protected:?}");
    assert_eq!(
        protected_by_gen[gen_b.as_str()]["reasons"],
        serde_json::json!(["current"])
    );
    let reasons_a = protected_by_gen[gen_a.as_str()]["reasons"]
        .as_array()
        .unwrap();
    assert!(
        reasons_a.contains(&serde_json::json!(format!("segment_referenced_by:{gen_b}"))),
        "{reasons_a:?}"
    );
    assert!(
        reasons_a.contains(&serde_json::json!(format!(
            "content_pack_referenced_by:{gen_b}"
        ))),
        "{reasons_a:?}"
    );
    assert!(protected_by_gen[gen_a.as_str()]["bytes"].as_u64().unwrap() > 0);

    let orphans = plan["orphan_candidates"].as_array().unwrap();
    assert_eq!(orphans.len(), 1, "{orphans:?}");
    assert_eq!(orphans[0]["generation"], orphan.as_str());
    assert_eq!(orphans[0]["diagnostic_only"], true);
    assert!(orphans[0]["bytes"].as_u64().unwrap() > 0);
    let orphan_refs = orphans[0]["cross_generation_dependencies"]
        .as_array()
        .unwrap();
    assert!(
        orphan_refs.iter().all(|edge| {
            edge["target_generation"] == gen_a.as_str()
                && edge["target_is_protected"] == true
                && edge["kind"].is_string()
                && edge["file"].is_string()
        }) && !orphan_refs.is_empty(),
        "orphan outgoing cross-generation references must be visible: {orphan_refs:?}"
    );
    let orphan_dependencies = plan["orphan_dependencies"].as_array().unwrap();
    assert!(!orphan_dependencies.is_empty());
    assert!(orphan_dependencies.iter().any(|dep| {
        dep["source_generation"] == orphan.as_str()
            && dep["target_generation"] == gen_a.as_str()
            && dep["target_is_protected"] == true
    }));
    assert!(
        !protected_by_gen.contains_key(orphan.as_str()),
        "A must not be misclassified as an orphan"
    );

    let seg_dependencies = plan["dependencies"]["segments"].as_array().unwrap();
    assert!(
        seg_dependencies.iter().any(|dep| {
            dep["generation"] == gen_a.as_str()
                && dep["referenced_by"] == serde_json::json!([gen_b.as_str()])
        }),
        "{seg_dependencies:?}"
    );
    let pack_dependencies = plan["dependencies"]["content_packs"].as_array().unwrap();
    assert!(
        pack_dependencies.iter().any(|dep| {
            dep["generation"] == gen_a.as_str()
                && dep["referenced_by"] == serde_json::json!([gen_b.as_str()])
        }),
        "{pack_dependencies:?}"
    );
    let disk = &plan["disk_estimate"];
    assert_eq!(
        disk["total_generation_bytes"].as_u64().unwrap(),
        disk["protected_bytes"].as_u64().unwrap()
            + disk["orphan_candidate_bytes"].as_u64().unwrap()
    );
    assert!(disk["protected_bytes"].as_u64().unwrap() > 0);
    assert!(disk["orphan_candidate_bytes"].as_u64().unwrap() > 0);

    // Explicit retained root protects the orphan too and clears candidates.
    let retained = diagnostic_plan(idx.path(), std::slice::from_ref(&orphan)).unwrap();
    assert_eq!(
        retained["retained_roots"],
        serde_json::json!([orphan.as_str()])
    );
    let retained_orphan = retained["protected_generations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["generation"] == orphan.as_str())
        .unwrap();
    assert_eq!(
        retained_orphan["reasons"],
        serde_json::json!(["explicit_retained_root"])
    );
    assert!(retained["orphan_candidates"].as_array().unwrap().is_empty());
    assert!(retained["orphan_dependencies"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        retained["blocked_reasons"],
        serde_json::json!(["active_reader_information_unavailable"]),
        "blocked_reasons must be derived from the actual report state"
    );
    assert_eq!(retained["safe_to_delete"], false);

    // Plan-only: every byte under the index directory, including CURRENT, is
    // unchanged.
    assert_eq!(tree_snapshot(idx.path()), before);
}

#[test]
fn diagnostic_plan_fails_closed_on_incomplete_unsupported_or_publishing_index() {
    let (_root, idx, gen_a, gen_b, orphan) = fixture();
    let current = fs::read(idx.path().join("CURRENT")).unwrap();
    let manifest_b_bytes = fs::read(
        idx.path()
            .join("generations")
            .join(&gen_b)
            .join("manifest.json"),
    )
    .unwrap();
    let orphan_manifest_bytes = fs::read(
        idx.path()
            .join("generations")
            .join(&orphan)
            .join("manifest.json"),
    )
    .unwrap();
    let pack_path = idx
        .path()
        .join("generations")
        .join(&gen_a)
        .join("content.bin");
    let pack_bytes = fs::read(&pack_path).unwrap_or_default();
    let manifest_a = manifest_for(idx.path(), &gen_a);
    let segment_refs_a = segment_refs(&manifest_a, &gen_a).unwrap();
    let first_segment = &segment_refs_a[0];
    let segment_path = idx
        .path()
        .join("generations")
        .join(&first_segment.generation)
        .join(&first_segment.name);
    let segment_bytes = fs::read(&segment_path).unwrap_or_default();
    let orphan_dir = idx.path().join("generations").join(&orphan);

    // CURRENT.tmp signals an in-progress publication.
    fs::write(idx.path().join("CURRENT.tmp"), "publishing").unwrap();
    let err = diagnostic_plan(idx.path(), &[]).unwrap_err().to_string();
    assert!(
        err.contains("in progress") || err.contains("CURRENT.tmp"),
        "{err}"
    );
    fs::remove_file(idx.path().join("CURRENT.tmp")).unwrap();

    // Active builder/import lock (BEGIN EXCLUSIVE on .lock.sqlite).
    let lock_conn = rusqlite::Connection::open(idx.path().join(".lock.sqlite")).unwrap();
    lock_conn.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let err = diagnostic_plan(idx.path(), &[]).unwrap_err().to_string();
    assert!(
        err.contains("lock") || err.contains("publication"),
        "active lock must fail closed: {err}"
    );
    lock_conn.execute_batch("ROLLBACK").unwrap();
    drop(lock_conn);

    // Unsupported manifest format.
    let mut unsupported = manifest_for(idx.path(), &orphan);
    unsupported["format"] = serde_json::json!(999);
    write_manifest(idx.path(), &orphan, &unsupported);
    let err = diagnostic_plan(idx.path(), &[]).unwrap_err().to_string();
    assert!(
        err.contains("unsupported index format 999")
            && err.contains("expected 22")
            && err.contains("rebuild"),
        "{err}"
    );
    fs::write(orphan_dir.join("manifest.json"), &orphan_manifest_bytes).unwrap();

    // Corrupt manifest JSON.
    fs::write(orphan_dir.join("manifest.json"), b"{not json").unwrap();
    let err = diagnostic_plan(idx.path(), &[]).unwrap_err().to_string();
    assert!(err.contains("not valid JSON"), "{err}");
    fs::write(orphan_dir.join("manifest.json"), &orphan_manifest_bytes).unwrap();

    // Missing manifest.
    fs::remove_file(orphan_dir.join("manifest.json")).unwrap();
    let err = diagnostic_plan(idx.path(), &[]).unwrap_err().to_string();
    assert!(err.contains("manifest"), "{err}");
    fs::write(orphan_dir.join("manifest.json"), &orphan_manifest_bytes).unwrap();

    // Missing content pack referenced by protected B -> A.
    fs::remove_file(&pack_path).unwrap();
    let err = diagnostic_plan(idx.path(), &[]).unwrap_err().to_string();
    assert!(
        err.contains("content pack") || err.contains("missing"),
        "{err}"
    );
    fs::write(&pack_path, &pack_bytes).unwrap();

    // Missing segment referenced by protected B -> A.
    fs::remove_file(&segment_path).unwrap();
    let err = diagnostic_plan(idx.path(), &[]).unwrap_err().to_string();
    assert!(err.contains("segment") || err.contains("missing"), "{err}");
    fs::write(&segment_path, &segment_bytes).unwrap();

    // Manifest generation mismatch in B.
    let mut mismatch = manifest_for(idx.path(), &gen_b);
    mismatch["generation"] = serde_json::json!("gen-other");
    fs::write(
        idx.path()
            .join("generations")
            .join(&gen_b)
            .join("manifest.json"),
        serde_json::to_vec_pretty(&mismatch).unwrap(),
    )
    .unwrap();
    let err = diagnostic_plan(idx.path(), &[]).unwrap_err().to_string();
    assert!(err.contains("declares generation"), "{err}");
    fs::write(
        idx.path()
            .join("generations")
            .join(&gen_b)
            .join("manifest.json"),
        &manifest_b_bytes,
    )
    .unwrap();

    // Missing referenced dependency generation (manifest changed to point to
    // a generation directory that does not exist, even if pack bytes exist).
    let mut missing_gen = manifest_for(idx.path(), &gen_b);
    let packs = missing_gen["content"]["packs"].as_array_mut().unwrap();
    for pack in packs {
        if pack["generation"] == gen_a.as_str() {
            pack["generation"] = serde_json::json!("gen-absent");
        }
    }
    fs::write(
        idx.path()
            .join("generations")
            .join(&gen_b)
            .join("manifest.json"),
        serde_json::to_vec_pretty(&missing_gen).unwrap(),
    )
    .unwrap();
    let err = diagnostic_plan(idx.path(), &[]).unwrap_err().to_string();
    assert!(
        err.contains("content pack") || err.contains("missing"),
        "{err}"
    );
    fs::write(
        idx.path()
            .join("generations")
            .join(&gen_b)
            .join("manifest.json"),
        &manifest_b_bytes,
    )
    .unwrap();

    // Invalid retained roots also fail closed.
    assert!(diagnostic_plan(idx.path(), &["../escape".to_string()]).is_err());
    assert!(diagnostic_plan(idx.path(), &["gen-missing".to_string()]).is_err());

    // CURRENT never changed during any fail-closed check, and a healthy
    // diagnostic plan works again after restoring the fixture.
    assert_eq!(fs::read(idx.path().join("CURRENT")).unwrap(), current);
    let ok = diagnostic_plan(idx.path(), &[]).unwrap();
    assert_eq!(ok["current_generation"], gen_b.as_str());
    assert_eq!(ok["safe_to_delete"], false);
}
