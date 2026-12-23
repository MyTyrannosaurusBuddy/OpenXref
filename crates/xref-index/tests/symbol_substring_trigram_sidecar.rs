//! Offline trigram sidecar identity/roundtrip/error tests (#114).
//!
//! Two real index directories are forced to use the same generation name in
//! different roots; an A sidecar must never pair with B's symbol table, even
//! though the generation string is equal. Round-trip queries must match the
//! in-memory index exactly, corrupt inputs must be typed rejected without
//! modifying or locking read-only inputs, and output must stay outside the
//! read-only index tree.

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::store::Store;
use xref_index::symbol_trigram_offline::{
    OfflineTrigramError, OfflineTrigramIndex, OfflineTrigramOutcome, OFFLINE_SIDECAR_FORMAT_VERSION,
};

fn run_git(root: &Path, args: &[&str]) {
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
}

fn init_git_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    run_git(root, &["init", "-q"]);
    run_git(root, &["config", "user.email", "sidecar@example.test"]);
    run_git(root, &["config", "user.name", "Sidecar Test"]);
    run_git(root, &["config", "core.autocrlf", "false"]);
    run_git(root, &["config", "commit.gpgsign", "false"]);
}

fn tree_entries(root: &Path) -> Vec<(String, u64)> {
    let mut entries = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                entries.push((relative, fs::metadata(&path).unwrap().len()));
            }
        }
    }
    entries.sort();
    entries
}

fn force_generation_name(index: &Path, old_gen: &str, new_gen: &str) {
    if old_gen == new_gen {
        return;
    }
    let generations = index.join("generations");
    fs::rename(generations.join(old_gen), generations.join(new_gen)).unwrap();
    let manifest_path = generations.join(new_gen).join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["generation"] = Value::String(new_gen.to_string());
    if let Some(segments) = manifest["segments"].as_array_mut() {
        for segment in segments {
            if segment.get("generation").is_some() {
                segment["generation"] = Value::String(new_gen.to_string());
            }
        }
    }
    if let Some(packs) = manifest["content"]["packs"].as_array_mut() {
        for pack in packs {
            if pack.get("generation").is_some() {
                pack["generation"] = Value::String(new_gen.to_string());
            }
        }
    }
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let db = generations.join(new_gen).join("index.sqlite");
    {
        let rw = Store::open_rw(&db).unwrap();
        rw.set_meta("generation", new_gen).unwrap();
        rw.conn()
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .unwrap();
    }
    fs::write(index.join("CURRENT"), new_gen).unwrap();
}

#[test]
fn sidecar_roundtrip_cross_root_same_generation_mismatch_and_errors_preserve_inputs() {
    let temp = tempfile::tempdir().unwrap();
    let source_a = temp.path().join("a/src");
    let source_b = temp.path().join("b/src");
    let index_a_dir = temp.path().join("a/index");
    let index_b_dir = temp.path().join("b/index");
    init_git_repo(&source_a);
    init_git_repo(&source_b);
    fs::write(
        source_a.join("a.c"),
        "int alpha_one(void) { return 1; }\nint alpha_two(void) { return 2; }\n",
    )
    .unwrap();
    fs::write(
        source_b.join("b.c"),
        "int beta_one(void) { return 3; }\nint beta_two(void) { return 4; }\n",
    )
    .unwrap();
    run_git(&source_a, &["add", "-A"]);
    run_git(&source_a, &["commit", "-q", "-m", "A"]);
    run_git(&source_b, &["add", "-A"]);
    run_git(&source_b, &["commit", "-q", "-m", "B"]);
    build_index(&IndexOptions::new(&source_a, &index_a_dir)).unwrap();
    let gen_a = fs::read_to_string(index_a_dir.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    build_index(&IndexOptions::new(&source_b, &index_b_dir)).unwrap();
    let gen_b = fs::read_to_string(index_b_dir.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    force_generation_name(&index_b_dir, &gen_b, &gen_a);
    assert_eq!(
        fs::read_to_string(index_b_dir.join("CURRENT"))
            .unwrap()
            .trim(),
        gen_a
    );

    let tree_a_before = tree_entries(&index_a_dir);
    let tree_b_before = tree_entries(&index_b_dir);
    let memory_a = OfflineTrigramIndex::open_generation(&index_a_dir, &gen_a).unwrap();
    let memory_b = OfflineTrigramIndex::open_generation(&index_b_dir, &gen_a).unwrap();
    assert_eq!(memory_a.snapshot_id(), gen_a);
    assert_eq!(memory_b.snapshot_id(), gen_a);
    assert_eq!(memory_a.snapshot_id(), memory_b.snapshot_id());
    assert_ne!(
        memory_a.binding().database_path,
        memory_b.binding().database_path
    );
    assert_ne!(
        memory_a.binding().symbol_table_fingerprint,
        memory_b.binding().symbol_table_fingerprint
    );

    let snapshot_a_current = fs::read(index_a_dir.join("CURRENT")).unwrap();
    let snapshot_a_db = fs::read(
        index_a_dir
            .join("generations")
            .join(&gen_a)
            .join("index.sqlite"),
    )
    .unwrap();
    let snapshot_b_current = fs::read(index_b_dir.join("CURRENT")).unwrap();
    let snapshot_b_db = fs::read(
        index_b_dir
            .join("generations")
            .join(&gen_a)
            .join("index.sqlite"),
    )
    .unwrap();
    let sidecar_a_path = temp.path().join("outside-a/sidecar.bin");
    let sidecar_a_report = memory_a.write_sidecar_file(&sidecar_a_path).unwrap();
    assert_eq!(
        sidecar_a_report.bytes_written,
        fs::metadata(&sidecar_a_path).unwrap().len()
    );
    let sidecar_a_bytes = fs::read(&sidecar_a_path).unwrap();
    assert!(sidecar_a_bytes.starts_with(b"OXTRSIDE"));
    assert_eq!(
        u32::from_le_bytes(sidecar_a_bytes[8..12].try_into().unwrap()),
        OFFLINE_SIDECAR_FORMAT_VERSION
    );

    let sidecar_b_path = temp.path().join("outside-b/sidecar.bin");
    let sidecar_b_report = memory_b.write_sidecar_file(&sidecar_b_path).unwrap();
    assert_ne!(sidecar_a_report.blake3, sidecar_b_report.blake3);
    let sidecar_b_bytes = fs::read(&sidecar_b_path).unwrap();

    // Ordinary same-generation-name A and B roots coexist; each bound memory
    // instance sees only its own symbols.
    let memory_a_alpha = memory_a.query(&gen_a, "alpha").unwrap();
    assert_eq!(memory_a_alpha.outcome, OfflineTrigramOutcome::Complete);
    assert_eq!(memory_a_alpha.entries.len(), 2);
    let memory_a_beta = memory_a.query(&gen_a, "beta").unwrap();
    assert_eq!(memory_a_beta.outcome, OfflineTrigramOutcome::Complete);
    assert!(memory_a_beta.entries.is_empty());
    let memory_b_beta = memory_b.query(&gen_a, "beta").unwrap();
    assert_eq!(memory_b_beta.outcome, OfflineTrigramOutcome::Complete);
    assert_eq!(memory_b_beta.entries.len(), 2);
    let memory_b_alpha = memory_b.query(&gen_a, "alpha").unwrap();
    assert_eq!(memory_b_alpha.outcome, OfflineTrigramOutcome::Complete);
    assert!(memory_b_alpha.entries.is_empty());

    // Positive round-trip on the same generation/root/symbol table.
    let opened_a =
        OfflineTrigramIndex::open_sidecar_generation(&index_a_dir, &gen_a, &sidecar_a_path)
            .unwrap();
    assert_eq!(opened_a.binding(), memory_a.binding());
    assert_eq!(opened_a.stats(), memory_a.stats());
    let load_measurements = opened_a.sidecar_load_measurements().unwrap();
    assert_eq!(
        load_measurements.sidecar_file_bytes,
        sidecar_a_report.bytes_written
    );
    assert_eq!(
        load_measurements.sidecar_checksum_blake3,
        sidecar_a_report.blake3
    );
    for query in ["alpha", "beta", "a", "_t", "\u{4e2d}"] {
        let memory = memory_a.query(&gen_a, query).unwrap();
        let reopened = opened_a.query(&gen_a, query).unwrap();
        assert_eq!(memory, reopened, "roundtrip query {query:?}");
        if query == "alpha" {
            assert_eq!(memory.entries.len(), 2);
            assert_eq!(
                memory.work.postings_entries_accessed,
                reopened.work.postings_entries_accessed
            );
            assert_eq!(
                memory.work.total_postings_reads,
                reopened.work.total_postings_reads
            );
        } else if query == "a" || query == "_t" {
            assert_eq!(memory.work.total_postings_reads, 0);
        }
    }
    assert!(matches!(
        opened_a.query("wrong-pin", "alpha"),
        Err(OfflineTrigramError::SnapshotMismatch { .. })
    ));
    let opened_b =
        OfflineTrigramIndex::open_sidecar_generation(&index_b_dir, &gen_a, &sidecar_b_path)
            .unwrap();
    assert_eq!(opened_b.binding(), memory_b.binding());
    assert_eq!(opened_b.query(&gen_a, "beta").unwrap(), memory_b_beta);
    let opened_b_alpha = opened_b.query(&gen_a, "alpha").unwrap();
    assert!(opened_b_alpha.entries.is_empty());

    // Same generation name in another root is NOT identity: A sidecar + B
    // symbol table (and B sidecar + A symbol table) must be typed rejected.
    match OfflineTrigramIndex::open_sidecar_generation(&index_b_dir, &gen_a, &sidecar_a_path) {
        Err(OfflineTrigramError::SidecarDatabasePathMismatch { sidecar, loaded }) => {
            assert_eq!(sidecar, memory_a.binding().database_path);
            assert_eq!(loaded, memory_b.binding().database_path);
        }
        other => panic!("A sidecar + B same-name generation must be rejected: {other:?}"),
    }
    match OfflineTrigramIndex::open_sidecar_generation(&index_a_dir, &gen_a, &sidecar_b_path) {
        Err(OfflineTrigramError::SidecarDatabasePathMismatch { sidecar, loaded }) => {
            assert_eq!(sidecar, memory_b.binding().database_path);
            assert_eq!(loaded, memory_a.binding().database_path);
        }
        other => panic!("B sidecar + A same-name generation must be rejected: {other:?}"),
    }

    // Missing/corrupted sidecar is typed rejected, never empty hit or fallback.
    let missing_path = temp.path().join("outside-a/missing.sidecar");
    assert!(matches!(
        OfflineTrigramIndex::open_sidecar_generation(&index_a_dir, &gen_a, &missing_path),
        Err(OfflineTrigramError::SidecarIo { .. })
    ));
    let truncated_path = temp.path().join("outside-a/truncated.sidecar");
    fs::write(
        &truncated_path,
        &sidecar_a_bytes[..sidecar_a_bytes.len() - 7],
    )
    .unwrap();
    assert!(matches!(
        OfflineTrigramIndex::open_sidecar_generation(&index_a_dir, &gen_a, &truncated_path),
        Err(OfflineTrigramError::SidecarTruncated { .. })
    ));
    let mut bad_version = sidecar_a_bytes.clone();
    bad_version[8..12].copy_from_slice(&9u32.to_le_bytes());
    let bad_version_path = temp.path().join("outside-a/bad-version.sidecar");
    fs::write(&bad_version_path, &bad_version).unwrap();
    assert!(matches!(
        OfflineTrigramIndex::open_sidecar_generation(&index_a_dir, &gen_a, &bad_version_path),
        Err(OfflineTrigramError::SidecarUnsupportedVersion {
            version: 9,
            expected: 1
        })
    ));
    let bad_checksum_path = temp.path().join("outside-a/bad-checksum.sidecar");
    let mut bad_checksum = sidecar_a_bytes.clone();
    let last = bad_checksum.len() - 1;
    bad_checksum[last] ^= 0x01;
    fs::write(&bad_checksum_path, &bad_checksum).unwrap();
    assert!(matches!(
        OfflineTrigramIndex::open_sidecar_generation(&index_a_dir, &gen_a, &bad_checksum_path),
        Err(OfflineTrigramError::SidecarChecksumMismatch { .. })
    ));

    // Output boundary: no overwrite, no index-tree writes, reserved names rejected.
    assert!(matches!(
        memory_a.write_sidecar_file(&index_a_dir.join("CURRENT")),
        Err(OfflineTrigramError::OutputPathReservedName { .. })
    ));
    assert!(matches!(
        memory_a.write_sidecar_file(&index_a_dir.join("candidate.sidecar")),
        Err(OfflineTrigramError::OutputPathInsideIndex { .. })
    ));
    assert!(!index_a_dir.join("candidate.sidecar").exists());
    assert!(matches!(
        memory_a.write_sidecar_file(&sidecar_a_path),
        Err(OfflineTrigramError::OutputPathAlreadyExists { .. })
    ));
    assert_eq!(fs::read(&sidecar_a_path).unwrap(), sidecar_a_bytes);

    // After every error, original memory/sidecar inputs remain unchanged and
    // still queryable/readable; snapshot files are untouched.
    let memory_before = memory_a.query(&gen_a, "alpha").unwrap();
    let sidecar_again =
        OfflineTrigramIndex::open_sidecar_generation(&index_a_dir, &gen_a, &sidecar_a_path)
            .unwrap();
    assert_eq!(sidecar_again.query(&gen_a, "alpha").unwrap(), memory_before);
    assert_eq!(memory_a.query(&gen_a, "alpha").unwrap(), memory_before);
    assert_eq!(fs::read(&sidecar_a_path).unwrap(), sidecar_a_bytes);
    assert_eq!(fs::read(&sidecar_b_path).unwrap(), sidecar_b_bytes);
    assert_eq!(
        fs::read(&truncated_path).unwrap().len(),
        sidecar_a_bytes.len() - 7
    );
    assert_eq!(
        fs::read(index_a_dir.join("CURRENT")).unwrap(),
        snapshot_a_current
    );
    assert_eq!(
        fs::read(
            index_a_dir
                .join("generations")
                .join(&gen_a)
                .join("index.sqlite")
        )
        .unwrap(),
        snapshot_a_db
    );
    assert_eq!(
        fs::read(index_b_dir.join("CURRENT")).unwrap(),
        snapshot_b_current
    );
    assert_eq!(
        fs::read(
            index_b_dir
                .join("generations")
                .join(&gen_a)
                .join("index.sqlite")
        )
        .unwrap(),
        snapshot_b_db
    );
    assert_eq!(tree_entries(&index_a_dir), tree_a_before);
    assert_eq!(tree_entries(&index_b_dir), tree_b_before);
}

#[cfg(unix)]
#[test]
fn unix_literal_backslash_index_root_does_not_alias_nested_root_with_same_generation() {
    let temp = tempfile::tempdir().unwrap();
    let roots = temp.path().join("roots");
    // A has a literal backslash in one Unix path component; replacing that
    // byte with '/' would alias the ordinary nested B root.
    let a_root = roots.join("a\\b");
    let b_root = roots.join("a").join("b");
    let a_source = a_root.join("src");
    let b_source = b_root.join("src");
    fs::create_dir_all(&a_source).unwrap();
    fs::create_dir_all(&b_source).unwrap();
    fs::write(
        a_source.join("a.c"),
        "int backslash_root_symbol(void) { return 1; }\n",
    )
    .unwrap();
    fs::write(
        b_source.join("b.c"),
        "int nested_root_symbol(void) { return 2; }\n",
    )
    .unwrap();
    let a_index = a_root.join("index");
    let b_index = b_root.join("index");
    build_index(&IndexOptions::new(&a_source, &a_index)).unwrap();
    let gen_a = fs::read_to_string(a_index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    build_index(&IndexOptions::new(&b_source, &b_index)).unwrap();
    let gen_b = fs::read_to_string(b_index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    force_generation_name(&b_index, &gen_b, &gen_a);

    let a_db = fs::canonicalize(
        a_index
            .join("generations")
            .join(&gen_a)
            .join("index.sqlite"),
    )
    .unwrap();
    let b_db = fs::canonicalize(
        b_index
            .join("generations")
            .join(&gen_a)
            .join("index.sqlite"),
    )
    .unwrap();
    assert!(a_db.to_string_lossy().contains('\\'));
    assert!(!b_db.to_string_lossy().contains('\\'));
    assert_ne!(a_db, b_db);
    let tree_a_before = tree_entries(&a_index);
    let tree_b_before = tree_entries(&b_index);

    let memory_a = OfflineTrigramIndex::open_generation(&a_index, &gen_a).unwrap();
    let memory_b = OfflineTrigramIndex::open_generation(&b_index, &gen_a).unwrap();
    assert_eq!(memory_a.binding().database_path, a_db.display().to_string());
    assert_eq!(memory_b.binding().database_path, b_db.display().to_string());

    let a_own = memory_a.query(&gen_a, "backslash_root_symbol").unwrap();
    assert_eq!(a_own.outcome, OfflineTrigramOutcome::Complete);
    assert_eq!(a_own.entries.len(), 1);
    assert_eq!(a_own.entries[0].name, "backslash_root_symbol");
    let a_other = memory_a.query(&gen_a, "nested_root_symbol").unwrap();
    assert_eq!(a_other.outcome, OfflineTrigramOutcome::Complete);
    assert!(a_other.entries.is_empty());
    let b_own = memory_b.query(&gen_a, "nested_root_symbol").unwrap();
    assert_eq!(b_own.outcome, OfflineTrigramOutcome::Complete);
    assert_eq!(b_own.entries.len(), 1);
    assert_eq!(b_own.entries[0].name, "nested_root_symbol");
    let b_other = memory_b.query(&gen_a, "backslash_root_symbol").unwrap();
    assert_eq!(b_other.outcome, OfflineTrigramOutcome::Complete);
    assert!(b_other.entries.is_empty());

    let sidecar_path = temp.path().join("outside/sidecar.bin");
    let report = memory_a.write_sidecar_file(&sidecar_path).unwrap();
    assert_eq!(
        report.bytes_written,
        fs::metadata(&sidecar_path).unwrap().len()
    );
    let opened =
        OfflineTrigramIndex::open_sidecar_generation(&a_index, &gen_a, &sidecar_path).unwrap();
    assert_eq!(opened.binding().database_path, a_db.display().to_string());
    assert_eq!(opened.stats(), memory_a.stats());
    assert_eq!(
        opened.query(&gen_a, "backslash_root_symbol").unwrap(),
        a_own
    );
    let opened_other = opened.query(&gen_a, "nested_root_symbol").unwrap();
    assert_eq!(opened_other.outcome, OfflineTrigramOutcome::Complete);
    assert!(opened_other.entries.is_empty());

    // A's sidecar bound to A's literal-backslash path must still be rejected
    // by the ordinary nested B root even though the generation name matches.
    match OfflineTrigramIndex::open_sidecar_generation(&b_index, &gen_a, &sidecar_path) {
        Err(OfflineTrigramError::SidecarDatabasePathMismatch { sidecar, loaded }) => {
            assert_eq!(sidecar, a_db.display().to_string());
            assert_eq!(loaded, b_db.display().to_string());
        }
        other => panic!("A literal-backslash sidecar + B nested root must be rejected: {other:?}"),
    }
    assert_eq!(tree_entries(&a_index), tree_a_before);
    assert_eq!(tree_entries(&b_index), tree_b_before);
}
