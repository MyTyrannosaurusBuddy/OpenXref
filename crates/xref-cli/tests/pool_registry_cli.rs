//! Real Git/library tests for the bounded retained-generation reader pool
//! registry and in-memory default-generation CAS (#185 / #34).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Barrier};
use std::thread;

use serde_json::{json, Value};
use xref_index::search::Searcher;
use xref_index::{
    build_index, IndexOptions, PoolRegistryError, PoolRegistryStatus, RetainedPoolRegistry,
    RetainedPoolRegistryOptions,
};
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

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(
        root,
        &["config", "user.email", "pool-registry-cli@example.test"],
    );
    git(root, &["config", "user.name", "Pool Registry CLI Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn checkout(root: &Path, revision: &str) {
    git(root, &["checkout", "-q", "--detach", revision]);
}

fn build_generation(root: &Path, index: &Path) -> String {
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop, "fixture expects a published generation");
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn read_manifest(index: &Path, generation: &str) -> Value {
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

fn write_manifest(index: &Path, generation: &str, manifest: &Value) {
    fs::write(
        index
            .join("generations")
            .join(generation)
            .join("manifest.json"),
        serde_json::to_vec_pretty(manifest).unwrap(),
    )
    .unwrap();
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

fn copy_generation(index: &Path, src: &str, dst: &str, update_manifest: bool) -> Value {
    let src_dir = index.join("generations").join(src);
    let dst_dir = index.join("generations").join(dst);
    copy_dir(&src_dir, &dst_dir);
    let mut manifest = read_manifest(index, dst);
    if update_manifest {
        manifest["generation"] = Value::String(dst.to_string());
        write_manifest(index, dst, &manifest);
    }
    manifest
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
            let normalized = rel_path.to_string_lossy().replace('\\', "/");
            let file_type = entry.file_type().unwrap();
            if file_type.is_symlink() {
                let target = fs::read_link(entry.path())
                    .unwrap()
                    .to_string_lossy()
                    .to_string();
                out.insert(normalized, format!("symlink:{target}").into_bytes());
            } else if file_type.is_dir() {
                walk(root, &rel_path, out);
            } else {
                // Existing read-only SQLite readers may create/update their
                // normal WAL/SHM sidecars (see docs/activate-generation.md and
                // the explicit ticket allowance for readonly reader sidecars).
                // Everything else (manifest, segments, content packs and the
                // main index.sqlite bytes) must remain byte-identical.
                if let Some(name) = entry.file_name().to_str() {
                    if name == "index.sqlite-wal" || name == "index.sqlite-shm" {
                        continue;
                    }
                }
                out.insert(normalized, fs::read(entry.path()).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, Path::new(""), &mut out);
    out
}

fn assert_tree_snapshot_eq(
    actual: &BTreeMap<String, Vec<u8>>,
    expected: &BTreeMap<String, Vec<u8>>,
) {
    let keys: BTreeSet<&String> = actual.keys().chain(expected.keys()).collect();
    for key in keys {
        let before = expected.get(key);
        let after = actual.get(key);
        if before != after {
            let describe = |bytes: Option<&Vec<u8>>| {
                bytes.map(|bytes| {
                    let prefix: Vec<u8> = bytes.iter().take(24).copied().collect();
                    (bytes.len(), prefix)
                })
            };
            panic!(
                "generation tree changed at {key}: before={:?} after={:?}",
                describe(before),
                describe(after)
            );
        }
    }
}

fn raw_blob(repo: &Path, revision: &str, path: &str) -> Vec<u8> {
    let output = Command::new("git")
        .current_dir(repo)
        .args(["show", &format!("{revision}:{path}")])
        .output()
        .expect("git show failed to start");
    assert!(
        output.status.success(),
        "git show {revision}:{path} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn manifest_pack_generations(manifest: &Value) -> Vec<String> {
    manifest["content"]["packs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|pack| pack["generation"].as_str().map(str::to_string))
        .collect()
}

struct AbcFixture {
    _repo: tempfile::TempDir,
    _idx: tempfile::TempDir,
    gen_a: String,
    gen_b: String,
    gen_c: String,
    raw_a: Vec<u8>,
    raw_b: Vec<u8>,
    raw_c: Vec<u8>,
    raw_keep: Vec<u8>,
    raw_only_b: Vec<u8>,
    raw_only_c: Vec<u8>,
}

impl AbcFixture {
    fn index(&self) -> &Path {
        self._idx.path()
    }
}

fn build_abc_fixture() -> AbcFixture {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    write(
        repo.path(),
        "src/a.c",
        "int alpha_versions(void) {\n    int a_marker = 2;\n    return 2;\n}\n",
    );
    write(
        repo.path(),
        "src/keep.c",
        "int keep_marker(void) {\n    return 100;\n}\n",
    );
    let commit_a = commit_all(repo.path(), "A");

    write(
        repo.path(),
        "src/a.c",
        "int alpha_versions(void) {\n    int b_marker = 3;\n    return 3;\n}\n",
    );
    write(
        repo.path(),
        "src/only_b.c",
        "int only_b_marker(void) { return 31; }\n",
    );
    let commit_b = commit_all(repo.path(), "B");

    write(
        repo.path(),
        "src/a.c",
        "int alpha_versions(void) {\n    int c_marker = 4;\n    return 4;\n}\n",
    );
    write(
        repo.path(),
        "src/only_c.c",
        "int only_c_marker(void) { return 41; }\n",
    );
    let commit_c = commit_all(repo.path(), "C");

    let idx = tempfile::tempdir().unwrap();
    checkout(repo.path(), &commit_a);
    let gen_a = build_generation(repo.path(), idx.path());
    checkout(repo.path(), &commit_b);
    let gen_b = build_generation(repo.path(), idx.path());
    checkout(repo.path(), &commit_c);
    let gen_c = build_generation(repo.path(), idx.path());
    assert_ne!(gen_a, gen_b);
    assert_ne!(gen_b, gen_c);

    let manifest_b = read_manifest(idx.path(), &gen_b);
    let packs_b = manifest_pack_generations(&manifest_b);
    assert!(
        packs_b.contains(&gen_a) && packs_b.contains(&gen_b),
        "B must reference A pack and own its changed-file pack: {packs_b:?}"
    );
    let manifest_c = read_manifest(idx.path(), &gen_c);
    let packs_c = manifest_pack_generations(&manifest_c);
    assert!(
        packs_c.contains(&gen_b) && packs_c.contains(&gen_c),
        "C must reference B pack and own its changed-file pack: {packs_c:?}"
    );

    // Dirty worktree and future C content must not leak into fixed A/B/C
    // snapshots. C is CURRENT on disk throughout the registry tests.
    write(
        repo.path(),
        "src/a.c",
        "int alpha_versions(void) {\n    int dirty_marker = 99;\n    return 99;\n}\n",
    );
    write(
        repo.path(),
        "src/dirty_only.c",
        "int dirty_only_marker(void) { return 98; }\n",
    );

    let raw_a = raw_blob(repo.path(), &commit_a, "src/a.c");
    let raw_b = raw_blob(repo.path(), &commit_b, "src/a.c");
    let raw_c = raw_blob(repo.path(), &commit_c, "src/a.c");
    let raw_keep = raw_blob(repo.path(), &commit_a, "src/keep.c");
    assert_eq!(raw_keep, raw_blob(repo.path(), &commit_b, "src/keep.c"));
    assert_eq!(raw_keep, raw_blob(repo.path(), &commit_c, "src/keep.c"));
    let raw_only_b = raw_blob(repo.path(), &commit_b, "src/only_b.c");
    let raw_only_c = raw_blob(repo.path(), &commit_c, "src/only_c.c");
    assert_ne!(raw_a, raw_b);
    assert_ne!(raw_b, raw_c);

    AbcFixture {
        _repo: repo,
        _idx: idx,
        gen_a,
        gen_b,
        gen_c,
        raw_a,
        raw_b,
        raw_c,
        raw_keep,
        raw_only_b,
        raw_only_c,
    }
}

fn gc_plan(index: &Path) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_xref"))
        .args(["gc-plan", "-i", index.to_str().unwrap(), "--json"])
        .output()
        .expect("run gc-plan");
    assert!(
        output.status.success(),
        "gc-plan failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "gc-plan stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("gc-plan JSON")
}

fn lease_files(index: &Path, generation: &str) -> Vec<PathBuf> {
    let dir = index.join(".reader-leases").join(generation);
    match fs::read_dir(dir) {
        Ok(entries) => {
            let mut files: Vec<_> = entries.map(|entry| entry.unwrap().path()).collect();
            files.sort();
            files
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("read lease dir for {generation}: {error}"),
    }
}

fn has_hit(reader: &Searcher, query: &str, path: &str) -> bool {
    reader
        .search(&parse_query(query), 20)
        .unwrap()
        .hits
        .iter()
        .any(|hit| hit.path == path)
}

fn assert_status_gauges(
    status: &PoolRegistryStatus,
    default: Option<&str>,
    resident: &[&str],
    loading: &[&str],
    workers: usize,
) {
    assert_eq!(status.default_generation.as_deref(), default);
    let mut resident_ids: Vec<&str> = status
        .resident_pools
        .iter()
        .map(|pool| pool.generation.as_str())
        .collect();
    resident_ids.sort_unstable();
    let mut expected_resident = resident.to_vec();
    expected_resident.sort_unstable();
    assert_eq!(resident_ids, expected_resident);
    let mut loading_ids: Vec<&str> = status
        .loading_generations
        .iter()
        .map(String::as_str)
        .collect();
    loading_ids.sort_unstable();
    let mut expected_loading = loading.to_vec();
    expected_loading.sort_unstable();
    assert_eq!(loading_ids, expected_loading);
    assert_eq!(status.workers_per_generation, workers);
    assert_eq!(status.total_sqlite_connections, resident.len() * workers);
    assert_eq!(
        status.reserved_sqlite_connections,
        (resident.len() + loading.len()) * workers
    );
    assert!(status.total_sqlite_connections <= status.max_total_sqlite_connections);
    assert!(status.reserved_sqlite_connections <= status.max_total_sqlite_connections);
}

#[test]
fn pool_registry_real_git_abc_switch_paused_reader_rollback_leases_and_gc_plan() {
    let fx = build_abc_fixture();
    let idx = fx.index();
    let current_before = fs::read(idx.join("CURRENT")).unwrap();
    assert_eq!(current_before, fx.gen_c.as_bytes());
    let generations_before = tree_snapshot(&idx.join("generations"));

    let registry = Arc::new(RetainedPoolRegistry::with_default_options(idx).unwrap());
    assert_eq!(registry.index_dir(), idx);
    assert_eq!(registry.options(), RetainedPoolRegistryOptions::default());
    assert_eq!(registry.options().max_resident_generations, 2);
    assert_eq!(registry.options().workers_per_generation, 1);
    assert_eq!(registry.options().max_total_sqlite_connections(), 2);

    for bad in [
        "", " ", " A", "A ", "A B", "A\t", "A\n", "CURRENT", ".", "..", "../A", "a/b", "a\\b",
        "C:drive",
    ] {
        let error = match registry.pin_generation(bad) {
            Ok(_) => panic!("unsafe pin {bad:?} must be rejected"),
            Err(error) => error,
        };
        assert!(
            matches!(error, PoolRegistryError::InvalidGeneration { .. }),
            "{bad:?}: {error}"
        );
    }
    let status = registry.status();
    assert_status_gauges(&status, None, &[], &[], 1);
    assert_eq!(status.load_attempts_total, 0);
    assert_eq!(status.load_failures_total, 0);
    assert!(matches!(
        registry.default_pool(),
        Err(PoolRegistryError::NoDefaultGeneration)
    ));
    assert!(!registry.release_resident(&fx.gen_a).unwrap());
    assert_eq!(registry.status().releases_total, 0);

    let pool_a = registry.initialize_default(&fx.gen_a).unwrap();
    assert_eq!(pool_a.snapshot_id(), fx.gen_a);
    assert!(pool_a.has_reader_lease());
    assert_eq!(pool_a.workers(), 1);
    assert_eq!(lease_files(idx, &fx.gen_a).len(), 1);
    assert_eq!(
        registry.default_generation().as_deref(),
        Some(fx.gen_a.as_str())
    );
    let default_a = registry.default_pool().unwrap();
    assert!(Arc::ptr_eq(&pool_a, &default_a));
    drop(default_a);
    let pin_a = registry.pin_generation(&fx.gen_a).unwrap();
    assert!(Arc::ptr_eq(&pool_a, &pin_a));
    let status = registry.status();
    assert_status_gauges(&status, Some(&fx.gen_a), &[fx.gen_a.as_str()], &[], 1);
    assert_eq!(status.load_attempts_total, 1);
    assert_eq!(status.load_successes_total, 1);
    assert_eq!(status.load_failures_total, 0);
    assert_eq!(lease_files(idx, &fx.gen_b).len(), 0);

    // Pause an A reader while still holding A's only connection (workers=1).
    let reader_a = pin_a.acquire().expect("A pool connection");
    assert_eq!(reader_a.snapshot_id(), fx.gen_a);
    assert_eq!(reader_a.read_file("src/a.c").unwrap(), fx.raw_a);
    assert_eq!(reader_a.read_file("src/keep.c").unwrap(), fx.raw_keep);
    assert!(has_hit(&reader_a, "a_marker", "src/a.c"));
    assert!(!has_hit(&reader_a, "b_marker", "src/a.c"));
    assert!(!has_hit(&reader_a, "c_marker", "src/a.c"));
    assert!(!has_hit(&reader_a, "dirty_marker", "src/a.c"));
    assert!(!has_hit(&reader_a, "dirty_only_marker", "src/dirty_only.c"));

    // Concurrent A->B switch from another thread while the A reader is
    // paused/held. The default changes, but the held A reader keeps A.
    let worker_registry = Arc::clone(&registry);
    let thread_a = fx.gen_a.clone();
    let thread_b = fx.gen_b.clone();
    let report_b = thread::spawn(move || worker_registry.switch_default(&thread_a, &thread_b))
        .join()
        .unwrap()
        .expect("A->B switch while A reader is held");
    assert_eq!(report_b.previous_generation, fx.gen_a);
    assert_eq!(report_b.new_generation, fx.gen_b);
    assert!(!report_b.noop);
    assert!(report_b.target_loaded_cold);
    assert!(!report_b.target_reused_resident);
    assert_eq!(report_b.resident_generations, 2);
    assert_eq!(report_b.total_sqlite_connections, 2);
    assert_eq!(report_b.pool.snapshot_id(), fx.gen_b);
    assert!(report_b.pool.has_reader_lease());
    assert_eq!(lease_files(idx, &fx.gen_b).len(), 1);
    let status = registry.status();
    assert_status_gauges(
        &status,
        Some(&fx.gen_b),
        &[fx.gen_a.as_str(), fx.gen_b.as_str()],
        &[],
        1,
    );
    assert_eq!(status.load_attempts_total, 2);
    assert_eq!(status.load_successes_total, 2);
    assert_eq!(status.switch_committed_total, 1);
    assert_eq!(status.expected_mismatch_rejections_total, 0);
    let resident_a_status = status
        .resident_pools
        .iter()
        .find(|pool| pool.generation == fx.gen_a)
        .unwrap();
    assert_eq!(resident_a_status.workers, 1);
    assert_eq!(
        resident_a_status.available_connections, 0,
        "held A reader owns A's only connection"
    );
    assert!(!resident_a_status.is_default);
    assert!(resident_a_status.has_reader_lease);
    let resident_b_status = status
        .resident_pools
        .iter()
        .find(|pool| pool.generation == fx.gen_b)
        .unwrap();
    assert_eq!(resident_b_status.workers, 1);
    assert_eq!(resident_b_status.available_connections, 1);
    assert!(resident_b_status.is_default);
    assert!(resident_b_status.has_reader_lease);

    // The old A reader still reads A; the new default sees B.
    assert_eq!(reader_a.snapshot_id(), fx.gen_a);
    assert_eq!(reader_a.read_file("src/a.c").unwrap(), fx.raw_a);
    assert!(has_hit(&reader_a, "a_marker", "src/a.c"));
    assert!(!has_hit(&reader_a, "b_marker", "src/a.c"));

    let pin_b = registry.pin_generation(&fx.gen_b).unwrap();
    assert!(Arc::ptr_eq(&pin_b, &report_b.pool));
    assert_eq!(lease_files(idx, &fx.gen_b).len(), 1);
    let default_b = registry.default_pool().unwrap();
    assert!(Arc::ptr_eq(&default_b, &report_b.pool));
    let default_reader_b = default_b.acquire().expect("B pool has its own connection");
    assert_eq!(default_reader_b.snapshot_id(), fx.gen_b);
    assert_eq!(default_reader_b.read_file("src/a.c").unwrap(), fx.raw_b);
    assert_eq!(
        default_reader_b.read_file("src/keep.c").unwrap(),
        fx.raw_keep
    );
    assert_eq!(
        default_reader_b.read_file("src/only_b.c").unwrap(),
        fx.raw_only_b
    );
    assert!(has_hit(&default_reader_b, "b_marker", "src/a.c"));
    assert!(!has_hit(&default_reader_b, "a_marker", "src/a.c"));
    assert!(!has_hit(&default_reader_b, "c_marker", "src/a.c"));
    assert!(!has_hit(&default_reader_b, "dirty_marker", "src/a.c"));
    assert!(!has_hit(
        &default_reader_b,
        "dirty_only_marker",
        "src/dirty_only.c"
    ));
    drop(default_reader_b);
    drop(default_b);

    // Explicit A pin reuses the resident pool; its only worker is still held
    // by the paused reader.
    let pin_a2 = registry.pin_generation(&fx.gen_a).unwrap();
    assert!(Arc::ptr_eq(&pin_a2, &pool_a));
    assert!(pin_a2.acquire().is_none());
    drop(pin_a2);
    assert_eq!(registry.status().load_attempts_total, 2);

    // Qualified B->A rollback reuses the already resident A pool (no cold
    // load, no implicit re-pin); the held old A reader is still on A.
    let switch_back = registry.switch_default(&fx.gen_b, &fx.gen_a).unwrap();
    assert_eq!(switch_back.previous_generation, fx.gen_b);
    assert_eq!(switch_back.new_generation, fx.gen_a);
    assert!(!switch_back.noop);
    assert!(!switch_back.target_loaded_cold);
    assert!(switch_back.target_reused_resident);
    assert_eq!(switch_back.resident_generations, 2);
    assert_eq!(switch_back.total_sqlite_connections, 2);
    assert!(Arc::ptr_eq(&switch_back.pool, &pool_a));
    drop(switch_back);
    assert_eq!(reader_a.read_file("src/a.c").unwrap(), fx.raw_a);
    drop(reader_a);
    let default_a_reader = registry
        .default_pool()
        .unwrap()
        .acquire()
        .expect("A connection released after dropping old reader");
    assert_eq!(default_a_reader.snapshot_id(), fx.gen_a);
    assert_eq!(default_a_reader.read_file("src/a.c").unwrap(), fx.raw_a);
    assert!(has_hit(&default_a_reader, "a_marker", "src/a.c"));
    assert!(!has_hit(&default_a_reader, "b_marker", "src/a.c"));
    drop(default_a_reader);
    let status = registry.status();
    assert_eq!(status.load_attempts_total, 2);
    assert_eq!(status.switch_committed_total, 2);
    assert_eq!(lease_files(idx, &fx.gen_a).len(), 1);
    assert_eq!(lease_files(idx, &fx.gen_b).len(), 1);

    // Verified A->B rollback again reuses resident B with its two workers.
    let rollback_to_b = registry.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert_eq!(rollback_to_b.previous_generation, fx.gen_a);
    assert_eq!(rollback_to_b.new_generation, fx.gen_b);
    assert!(!rollback_to_b.target_loaded_cold);
    assert!(rollback_to_b.target_reused_resident);
    assert!(Arc::ptr_eq(&rollback_to_b.pool, &report_b.pool));
    drop(rollback_to_b);
    let noop = registry.switch_default(&fx.gen_b, &fx.gen_b).unwrap();
    assert!(noop.noop);
    assert!(!noop.target_loaded_cold);
    assert!(noop.target_reused_resident);
    assert!(Arc::ptr_eq(&noop.pool, &report_b.pool));
    drop(noop);
    let status = registry.status();
    assert_status_gauges(
        &status,
        Some(&fx.gen_b),
        &[fx.gen_a.as_str(), fx.gen_b.as_str()],
        &[],
        1,
    );
    assert_eq!(status.load_attempts_total, 2);
    assert_eq!(status.switch_committed_total, 3);
    assert_eq!(status.switch_noop_total, 1);

    // Wrong expected is rejected without moving the pointer or loading.
    let before_wrong = registry.status();
    let error = match registry.switch_default(&fx.gen_c, &fx.gen_b) {
        Ok(_) => panic!("wrong expected must be rejected"),
        Err(error) => error,
    };
    assert!(
        matches!(
            &error,
            PoolRegistryError::ExpectedDefaultMismatch { expected, actual }
                if expected == &fx.gen_c && actual.as_deref() == Some(fx.gen_b.as_str())
        ),
        "{error}"
    );
    let after_wrong = registry.status();
    assert_status_gauges(
        &after_wrong,
        Some(&fx.gen_b),
        &[fx.gen_a.as_str(), fx.gen_b.as_str()],
        &[],
        1,
    );
    assert_eq!(
        after_wrong.load_attempts_total,
        before_wrong.load_attempts_total
    );
    assert_eq!(
        after_wrong.expected_mismatch_rejections_total,
        before_wrong.expected_mismatch_rejections_total + 1
    );
    assert_eq!(
        after_wrong.switch_committed_total,
        before_wrong.switch_committed_total
    );

    // C is CURRENT on disk but not resident: capacity must reject both
    // explicit pin and switch instead of implicitly loading/falling back.
    let before_capacity = registry.status();
    for result in [
        registry.pin_generation(&fx.gen_c).err(),
        registry.switch_default(&fx.gen_b, &fx.gen_c).err(),
    ] {
        let error = result.expect("capacity must reject C");
        assert!(
            matches!(
                &error,
                PoolRegistryError::CapacityExceeded {
                    generation,
                    resident_generations: 2,
                    loading_generations: 0,
                    max_resident_generations: 2,
                    workers_per_generation: 1,
                    max_total_sqlite_connections: 2,
                } if generation == &fx.gen_c
            ),
            "{error}"
        );
    }
    let after_capacity = registry.status();
    assert_status_gauges(
        &after_capacity,
        Some(&fx.gen_b),
        &[fx.gen_a.as_str(), fx.gen_b.as_str()],
        &[],
        1,
    );
    assert_eq!(
        after_capacity.load_attempts_total,
        before_capacity.load_attempts_total
    );
    assert_eq!(
        after_capacity.capacity_rejections_total,
        before_capacity.capacity_rejections_total + 2
    );
    assert!(lease_files(idx, &fx.gen_c).is_empty());
    assert!(registry.get_resident(&fx.gen_c).unwrap().is_none());

    let error = registry.release_resident(&fx.gen_b).unwrap_err();
    assert!(
        matches!(error, PoolRegistryError::CannotReleaseDefault { .. }),
        "{error}"
    );
    assert!(!registry.release_resident(&fx.gen_c).unwrap());
    assert_eq!(registry.status().releases_total, 0);

    // #57 gc-plan sees both A (external holder) and B (registry default).
    // CURRENT remains C on disk; registry defaults are in-memory only.
    let plan = gc_plan(idx);
    assert_eq!(plan["current_generation"], fx.gen_c.as_str());
    assert_eq!(plan["active_reader_information"]["available"], true);
    let readers = plan["active_reader_information"]["readers"]
        .as_array()
        .unwrap();
    assert_eq!(
        readers
            .iter()
            .filter(|reader| reader["generation"] == fx.gen_a.as_str())
            .count(),
        1
    );
    assert_eq!(
        readers
            .iter()
            .filter(|reader| reader["generation"] == fx.gen_b.as_str())
            .count(),
        1
    );
    assert!(readers
        .iter()
        .all(|reader| reader["generation"] != fx.gen_c.as_str()));
    let protected = plan["protected_generations"].as_array().unwrap();
    for generation in [&fx.gen_a, &fx.gen_b] {
        let entry = protected
            .iter()
            .find(|entry| entry["generation"] == generation.as_str())
            .unwrap_or_else(|| panic!("{generation} must be protected"));
        assert!(entry["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason == "active_reader_lease"));
    }

    // Releasing the registry's A reference must not drop the external A
    // pool/connection lease from the bounded capacity ledger: while external
    // holders exist release fails closed with PoolStillReferenced and A stays
    // counted as resident.
    let error = registry
        .release_resident(&fx.gen_a)
        .expect_err("external A holders must block release");
    assert!(
        matches!(
            &error,
            PoolRegistryError::PoolStillReferenced {
                generation,
                strong_references,
            } if generation == &fx.gen_a && *strong_references >= 2
        ),
        "{error}"
    );
    let status = registry.status();
    assert_status_gauges(
        &status,
        Some(&fx.gen_b),
        &[fx.gen_a.as_str(), fx.gen_b.as_str()],
        &[],
        1,
    );
    assert_eq!(status.releases_total, 0);
    assert_eq!(status.release_still_referenced_rejections_total, 1);
    assert!(registry.get_resident(&fx.gen_a).unwrap().is_some());
    assert_eq!(lease_files(idx, &fx.gen_a).len(), 1);
    assert_eq!(lease_files(idx, &fx.gen_b).len(), 1);
    let external_a_reader = pin_a.acquire().expect("external A pool still works");
    assert_eq!(external_a_reader.snapshot_id(), fx.gen_a);
    assert_eq!(external_a_reader.read_file("src/a.c").unwrap(), fx.raw_a);
    assert!(has_hit(&external_a_reader, "a_marker", "src/a.c"));
    drop(external_a_reader);
    let plan = gc_plan(idx);
    let readers = plan["active_reader_information"]["readers"]
        .as_array()
        .unwrap();
    assert!(readers
        .iter()
        .any(|reader| reader["generation"] == fx.gen_a.as_str()));
    assert!(readers
        .iter()
        .any(|reader| reader["generation"] == fx.gen_b.as_str()));

    // Drop the registry while external A/B readers still hold their pools.
    // Those readers keep reading their pinned generations and their leases
    // keep protecting them in gc-plan.
    let reader_b = pin_b.acquire().expect("B pool connection");
    assert_eq!(reader_b.snapshot_id(), fx.gen_b);
    assert_eq!(reader_b.read_file("src/a.c").unwrap(), fx.raw_b);
    drop(registry);
    assert_eq!(reader_b.snapshot_id(), fx.gen_b);
    assert_eq!(reader_b.read_file("src/a.c").unwrap(), fx.raw_b);
    assert_eq!(reader_b.read_file("src/keep.c").unwrap(), fx.raw_keep);
    assert!(has_hit(&reader_b, "b_marker", "src/a.c"));
    assert!(!has_hit(&reader_b, "c_marker", "src/a.c"));
    assert!(!has_hit(&reader_b, "dirty_marker", "src/a.c"));
    let after_drop_a_reader = pin_a.acquire().expect("external A pool still works");
    assert_eq!(after_drop_a_reader.read_file("src/a.c").unwrap(), fx.raw_a);
    drop(after_drop_a_reader);
    let plan = gc_plan(idx);
    assert_eq!(plan["active_reader_information"]["available"], true);
    let readers = plan["active_reader_information"]["readers"]
        .as_array()
        .unwrap();
    assert!(readers
        .iter()
        .any(|reader| reader["generation"] == fx.gen_a.as_str()));
    assert!(readers
        .iter()
        .any(|reader| reader["generation"] == fx.gen_b.as_str()));

    // Dropping the last external A holder releases A's lease only.
    drop(pool_a);
    drop(pin_a);
    assert!(lease_files(idx, &fx.gen_a).is_empty());
    assert_eq!(lease_files(idx, &fx.gen_b).len(), 1);
    let plan = gc_plan(idx);
    let readers = plan["active_reader_information"]["readers"]
        .as_array()
        .unwrap();
    assert!(readers
        .iter()
        .all(|reader| reader["generation"] == fx.gen_b.as_str()));
    assert!(readers
        .iter()
        .any(|reader| reader["generation"] == fx.gen_b.as_str()));

    // Dropping the last external B holder releases B's lease too.
    drop(reader_b);
    drop(pin_b);
    drop(report_b);
    assert!(lease_files(idx, &fx.gen_b).is_empty());
    let plan = gc_plan(idx);
    assert_eq!(plan["active_reader_information"]["available"], false);
    assert!(plan["blocked_reasons"]
        .as_array()
        .unwrap()
        .contains(&json!("active_reader_information_unavailable")));

    assert_eq!(fs::read(idx.join("CURRENT")).unwrap(), current_before);
    assert_tree_snapshot_eq(
        &tree_snapshot(&idx.join("generations")),
        &generations_before,
    );
}

#[test]
fn pool_registry_real_git_corrupt_manifest_missing_pack_and_wrong_binding_negatives() {
    let fx = build_abc_fixture();
    let idx = fx.index();
    let current_before = fs::read(idx.join("CURRENT")).unwrap();

    // Corrupt B's manifest JSON.
    let bad_corrupt_manifest = "gen-bad-corrupt-manifest";
    copy_generation(idx, &fx.gen_b, bad_corrupt_manifest, true);
    fs::write(
        idx.join("generations")
            .join(bad_corrupt_manifest)
            .join("manifest.json"),
        b"{ not valid json",
    )
    .unwrap();

    // Corrupt B's SQLite database bytes.
    let bad_corrupt_sqlite = "gen-bad-corrupt-sqlite";
    copy_generation(idx, &fx.gen_b, bad_corrupt_sqlite, true);
    fs::write(
        idx.join("generations")
            .join(bad_corrupt_sqlite)
            .join("index.sqlite"),
        b"not a sqlite database",
    )
    .unwrap();

    // Genuinely missing referenced content pack: point B's own pack entry at
    // the bad generation and delete the copied pack file.
    let bad_missing_pack = "gen-bad-missing-pack";
    let mut missing_manifest = copy_generation(idx, &fx.gen_b, bad_missing_pack, true);
    let missing_pack_file = {
        let packs = missing_manifest["content"]["packs"].as_array_mut().unwrap();
        let entry = packs
            .iter_mut()
            .find(|pack| pack["generation"].as_str() == Some(fx.gen_b.as_str()))
            .expect("B must own its own content pack entry");
        let file = entry["file"].as_str().unwrap().to_string();
        entry["generation"] = Value::String(bad_missing_pack.to_string());
        file
    };
    write_manifest(idx, bad_missing_pack, &missing_manifest);
    fs::remove_file(
        idx.join("generations")
            .join(bad_missing_pack)
            .join(&missing_pack_file),
    )
    .unwrap();

    // Wrong SQLite binding: B-copy manifest generation changed, store meta
    // still says B.
    let bad_wrong_binding = "gen-bad-wrong-binding";
    copy_generation(idx, &fx.gen_b, bad_wrong_binding, true);

    let generations_before = tree_snapshot(&idx.join("generations"));

    let registry = RetainedPoolRegistry::with_default_options(idx).unwrap();
    let pool_a = registry.initialize_default(&fx.gen_a).unwrap();
    let baseline = registry.status();
    assert_status_gauges(&baseline, Some(&fx.gen_a), &[fx.gen_a.as_str()], &[], 1);
    assert_eq!(baseline.load_attempts_total, 1);
    assert_eq!(baseline.load_successes_total, 1);
    assert_eq!(baseline.load_failures_total, 0);
    assert_eq!(lease_files(idx, &fx.gen_a).len(), 1);

    let bad_cases: [(&str, &[&str]); 4] = [
        (bad_corrupt_manifest, &["manifest", "parse"]),
        (
            bad_corrupt_sqlite,
            &["sqlite", "database", "format", "table"],
        ),
        (bad_missing_pack, &["content pack"]),
        (bad_wrong_binding, &["generation", "binding", "store"]),
    ];
    let mut expected_attempts = 1u64;
    let mut expected_failures = 0u64;
    for (bad, fragments) in bad_cases {
        for mode in ["pin", "switch"] {
            let before = registry.status();
            let error = if mode == "pin" {
                match registry.pin_generation(bad) {
                    Ok(_) => panic!("bad generation {bad} unexpectedly pinned"),
                    Err(error) => error,
                }
            } else {
                match registry.switch_default(&fx.gen_a, bad) {
                    Ok(_) => panic!("bad switch target {bad} unexpectedly committed"),
                    Err(error) => error,
                }
            };
            let message = error.to_string();
            let lower = message.to_lowercase();
            assert!(
                matches!(
                    &error,
                    PoolRegistryError::LoadFailed { generation, .. } if generation == bad
                ),
                "{bad}/{mode}: {message}"
            );
            assert!(
                fragments.iter().any(|fragment| lower.contains(fragment)),
                "{bad}/{mode} expected one of {fragments:?}: {message}"
            );
            expected_attempts += 1;
            expected_failures += 1;
            let after = registry.status();
            assert_status_gauges(&after, Some(&fx.gen_a), &[fx.gen_a.as_str()], &[], 1);
            assert_eq!(after.load_attempts_total, expected_attempts);
            assert_eq!(after.load_successes_total, 1);
            assert_eq!(after.load_failures_total, expected_failures);
            assert_eq!(after.load_discarded_total, 0);
            assert_eq!(after.switch_committed_total, 0);
            assert_eq!(after.expected_mismatch_rejections_total, 0);
            assert!(
                after.cold_load_duration_micros_total >= before.cold_load_duration_micros_total
            );
            assert_eq!(after.default_generation.as_deref(), Some(fx.gen_a.as_str()));
            assert!(registry.get_resident(bad).unwrap().is_none());
            assert!(lease_files(idx, bad).is_empty());
            let default_pool = registry.default_pool().unwrap();
            assert_eq!(default_pool.snapshot_id(), fx.gen_a);
            assert!(Arc::ptr_eq(&default_pool, &pool_a));
        }
    }

    // The registry remains fully usable after every failed target: a valid
    // cold switch to B still works and serves the raw Git blob oracle.
    let report_b = registry.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert_eq!(report_b.previous_generation, fx.gen_a);
    assert_eq!(report_b.new_generation, fx.gen_b);
    assert!(report_b.target_loaded_cold);
    assert!(!report_b.target_reused_resident);
    assert_eq!(report_b.pool.snapshot_id(), fx.gen_b);
    let reader_b = report_b.pool.acquire().expect("B pool connection");
    assert_eq!(reader_b.read_file("src/a.c").unwrap(), fx.raw_b);
    assert_eq!(reader_b.read_file("src/keep.c").unwrap(), fx.raw_keep);
    assert_eq!(reader_b.read_file("src/only_b.c").unwrap(), fx.raw_only_b);
    assert!(has_hit(&reader_b, "b_marker", "src/a.c"));
    assert!(!has_hit(&reader_b, "a_marker", "src/a.c"));
    assert!(!has_hit(&reader_b, "c_marker", "src/a.c"));
    assert!(!has_hit(&reader_b, "dirty_marker", "src/a.c"));
    assert!(!has_hit(&reader_b, "dirty_only_marker", "src/dirty_only.c"));
    drop(reader_b);
    let status = registry.status();
    assert_status_gauges(
        &status,
        Some(&fx.gen_b),
        &[fx.gen_a.as_str(), fx.gen_b.as_str()],
        &[],
        1,
    );
    assert_eq!(status.load_attempts_total, 10);
    assert_eq!(status.load_successes_total, 2);
    assert_eq!(status.load_failures_total, 8);
    assert_eq!(status.switch_committed_total, 1);
    assert_eq!(lease_files(idx, &fx.gen_a).len(), 1);
    assert_eq!(lease_files(idx, &fx.gen_b).len(), 1);
    assert!(lease_files(idx, bad_corrupt_manifest).is_empty());
    assert!(lease_files(idx, bad_corrupt_sqlite).is_empty());
    assert!(lease_files(idx, bad_missing_pack).is_empty());
    assert!(lease_files(idx, bad_wrong_binding).is_empty());

    drop(pool_a);
    drop(report_b);
    drop(registry);
    assert!(lease_files(idx, &fx.gen_a).is_empty());
    assert!(lease_files(idx, &fx.gen_b).is_empty());
    assert_eq!(fs::read(idx.join("CURRENT")).unwrap(), current_before);
    assert_tree_snapshot_eq(
        &tree_snapshot(&idx.join("generations")),
        &generations_before,
    );
}

#[test]
fn pool_registry_real_git_concurrent_cas_and_worker_connection_bounds() {
    let fx = build_abc_fixture();
    let idx = fx.index();
    let current_before = fs::read(idx.join("CURRENT")).unwrap();
    let generations_before = tree_snapshot(&idx.join("generations"));

    // Hard-capped-but-configurable 3-slot registry: A default plus explicitly
    // pinned B and C are all resident, so concurrent CAS races have no cold
    // load or capacity interplay.
    let registry = Arc::new(
        RetainedPoolRegistry::new(
            idx,
            RetainedPoolRegistryOptions {
                max_resident_generations: 3,
                workers_per_generation: 1,
            },
        )
        .unwrap(),
    );
    let pool_a = registry.initialize_default(&fx.gen_a).unwrap();
    let pool_b = registry.pin_generation(&fx.gen_b).unwrap();
    let pool_c = registry.pin_generation(&fx.gen_c).unwrap();
    let status = registry.status();
    assert_status_gauges(
        &status,
        Some(&fx.gen_a),
        &[fx.gen_a.as_str(), fx.gen_b.as_str(), fx.gen_c.as_str()],
        &[],
        1,
    );
    assert_eq!(status.max_total_sqlite_connections, 3);
    assert_eq!(status.total_sqlite_connections, 3);
    assert_eq!(status.reserved_sqlite_connections, 3);
    assert_eq!(status.load_attempts_total, 3);
    assert_eq!(status.load_successes_total, 3);
    assert_eq!(lease_files(idx, &fx.gen_a).len(), 1);
    assert_eq!(lease_files(idx, &fx.gen_b).len(), 1);
    assert_eq!(lease_files(idx, &fx.gen_c).len(), 1);

    let reader_c = pool_c.acquire().expect("C pool connection");
    assert_eq!(reader_c.snapshot_id(), fx.gen_c);
    assert_eq!(reader_c.read_file("src/a.c").unwrap(), fx.raw_c);
    assert_eq!(reader_c.read_file("src/only_c.c").unwrap(), fx.raw_only_c);
    assert_eq!(reader_c.read_file("src/keep.c").unwrap(), fx.raw_keep);
    assert!(has_hit(&reader_c, "c_marker", "src/a.c"));
    assert!(!has_hit(&reader_c, "b_marker", "src/a.c"));
    assert!(!has_hit(&reader_c, "dirty_marker", "src/a.c"));
    drop(reader_c);

    let baseline = registry.status();
    let iterations = 32usize;
    let mut last_winner = fx.gen_a.clone();
    for iteration in 0..iterations {
        if registry.default_generation().as_deref() != Some(fx.gen_a.as_str()) {
            let current = registry.default_generation().unwrap();
            let reset = registry.switch_default(&current, &fx.gen_a).unwrap();
            assert_eq!(reset.new_generation, fx.gen_a);
            assert!(!reset.target_loaded_cold);
            assert!(reset.target_reused_resident);
            assert!(Arc::ptr_eq(&reset.pool, &pool_a));
        }
        let barrier = Arc::new(Barrier::new(2));
        let left_registry = Arc::clone(&registry);
        let right_registry = Arc::clone(&registry);
        let left_barrier = Arc::clone(&barrier);
        let right_barrier = Arc::clone(&barrier);
        let a_left = fx.gen_a.clone();
        let b_left = fx.gen_b.clone();
        let a_right = fx.gen_a.clone();
        let c_right = fx.gen_c.clone();
        let left = thread::spawn(move || {
            left_barrier.wait();
            left_registry.switch_default(&a_left, &b_left)
        });
        let right = thread::spawn(move || {
            right_barrier.wait();
            right_registry.switch_default(&a_right, &c_right)
        });
        let left_result = left.join().unwrap();
        let right_result = right.join().unwrap();
        let (winner, loser_error) = match (left_result, right_result) {
            (Ok(report), Err(error)) => {
                assert!(!report.target_loaded_cold);
                assert!(report.target_reused_resident);
                (report.new_generation, error)
            }
            (Err(error), Ok(report)) => {
                assert!(!report.target_loaded_cold);
                assert!(report.target_reused_resident);
                (report.new_generation, error)
            }
            (Ok(_), Ok(_)) => panic!("iteration {iteration}: both concurrent CAS succeeded"),
            (Err(left), Err(right)) => {
                panic!("iteration {iteration}: both concurrent CAS failed: {left}; {right}")
            }
        };
        assert!(
            winner == fx.gen_b || winner == fx.gen_c,
            "unexpected CAS winner {winner}"
        );
        assert!(
            matches!(
                &loser_error,
                PoolRegistryError::ExpectedDefaultMismatch { expected, actual }
                    if expected == &fx.gen_a
                        && actual.as_deref() == Some(winner.as_str())
            ),
            "iteration {iteration}: {loser_error}"
        );
        assert_eq!(
            registry.default_generation().as_deref(),
            Some(winner.as_str())
        );
        let status = registry.status();
        assert_status_gauges(
            &status,
            Some(winner.as_str()),
            &[fx.gen_a.as_str(), fx.gen_b.as_str(), fx.gen_c.as_str()],
            &[],
            1,
        );
        assert_eq!(status.load_attempts_total, 3);
        assert_eq!(status.load_successes_total, 3);
        last_winner = winner;
    }
    let status = registry.status();
    assert_eq!(
        status.default_generation.as_deref(),
        Some(last_winner.as_str())
    );
    assert_eq!(status.load_attempts_total, 3);
    assert_eq!(status.load_successes_total, 3);
    assert_eq!(status.load_failures_total, 0);
    assert_eq!(
        status.expected_mismatch_rejections_total,
        baseline.expected_mismatch_rejections_total + iterations as u64
    );
    assert_eq!(
        status.switch_committed_total,
        baseline.switch_committed_total + iterations as u64 + (iterations as u64 - 1)
    );
    assert_eq!(status.capacity_rejections_total, 0);
    assert_eq!(status.switch_noop_total, 0);
    assert_eq!(status.releases_total, 0);
    assert_eq!(lease_files(idx, &fx.gen_a).len(), 1);
    assert_eq!(lease_files(idx, &fx.gen_b).len(), 1);
    assert_eq!(lease_files(idx, &fx.gen_c).len(), 1);

    drop(pool_a);
    drop(pool_b);
    drop(pool_c);
    drop(registry);
    assert!(lease_files(idx, &fx.gen_a).is_empty());
    assert!(lease_files(idx, &fx.gen_b).is_empty());
    assert!(lease_files(idx, &fx.gen_c).is_empty());

    // Real per-generation worker bound (2 SQLite connections) and total
    // connection bound (2 generations * 2 workers = 4 <= hard total 8).
    let registry = RetainedPoolRegistry::new(
        idx,
        RetainedPoolRegistryOptions {
            max_resident_generations: 2,
            workers_per_generation: 2,
        },
    )
    .unwrap();
    assert_eq!(registry.options().max_total_sqlite_connections(), 4);
    let pool_a = registry.initialize_default(&fx.gen_a).unwrap();
    assert_eq!(pool_a.available_connections(), 2);
    let status = registry.status();
    assert_status_gauges(&status, Some(&fx.gen_a), &[fx.gen_a.as_str()], &[], 2);
    assert_eq!(status.max_total_sqlite_connections, 4);
    assert_eq!(status.total_sqlite_connections, 2);
    assert_eq!(status.reserved_sqlite_connections, 2);
    let conn_a1 = pool_a.acquire().expect("A worker 1");
    let conn_a2 = pool_a.acquire().expect("A worker 2");
    assert_eq!(conn_a1.read_file("src/a.c").unwrap(), fx.raw_a);
    assert_eq!(conn_a2.read_file("src/a.c").unwrap(), fx.raw_a);
    assert!(
        pool_a.acquire().is_none(),
        "A pool must own exactly 2 connections"
    );
    drop(conn_a1);
    drop(conn_a2);
    assert_eq!(pool_a.available_connections(), 2);

    let pool_b = registry.pin_generation(&fx.gen_b).unwrap();
    assert_eq!(pool_b.available_connections(), 2);
    let status = registry.status();
    assert_status_gauges(
        &status,
        Some(&fx.gen_a),
        &[fx.gen_a.as_str(), fx.gen_b.as_str()],
        &[],
        2,
    );
    assert_eq!(status.total_sqlite_connections, 4);
    assert_eq!(status.reserved_sqlite_connections, 4);
    assert_eq!(status.max_total_sqlite_connections, 4);
    assert_eq!(status.load_attempts_total, 2);
    let conn_b1 = pool_b.acquire().expect("B worker 1");
    let conn_b2 = pool_b.acquire().expect("B worker 2");
    assert_eq!(conn_b1.read_file("src/a.c").unwrap(), fx.raw_b);
    assert_eq!(conn_b2.read_file("src/keep.c").unwrap(), fx.raw_keep);
    assert!(
        pool_b.acquire().is_none(),
        "B pool must own exactly 2 connections"
    );
    drop(conn_b1);
    drop(conn_b2);

    let error = match registry.pin_generation(&fx.gen_c) {
        Ok(_) => panic!("C must be capacity-rejected"),
        Err(error) => error,
    };
    assert!(
        matches!(
            &error,
            PoolRegistryError::CapacityExceeded {
                generation,
                resident_generations: 2,
                loading_generations: 0,
                max_resident_generations: 2,
                workers_per_generation: 2,
                max_total_sqlite_connections: 4,
            } if generation == &fx.gen_c
        ),
        "{error}"
    );
    let status = registry.status();
    assert_status_gauges(
        &status,
        Some(&fx.gen_a),
        &[fx.gen_a.as_str(), fx.gen_b.as_str()],
        &[],
        2,
    );
    assert_eq!(status.capacity_rejections_total, 1);
    assert_eq!(status.load_attempts_total, 2);
    assert!(lease_files(idx, &fx.gen_c).is_empty());

    let report = registry.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert_eq!(report.previous_generation, fx.gen_a);
    assert_eq!(report.new_generation, fx.gen_b);
    assert!(!report.target_loaded_cold);
    assert!(report.target_reused_resident);
    assert!(Arc::ptr_eq(&report.pool, &pool_b));
    assert_eq!(report.pool.available_connections(), 2);
    assert_eq!(report.total_sqlite_connections, 4);
    assert_eq!(report.resident_generations, 2);
    drop(report);
    let status = registry.status();
    assert_status_gauges(
        &status,
        Some(&fx.gen_b),
        &[fx.gen_a.as_str(), fx.gen_b.as_str()],
        &[],
        2,
    );
    assert_eq!(status.load_attempts_total, 2);
    assert_eq!(status.switch_committed_total, 1);
    assert_eq!(lease_files(idx, &fx.gen_a).len(), 1);
    assert_eq!(lease_files(idx, &fx.gen_b).len(), 1);

    drop(pool_a);
    drop(pool_b);
    drop(registry);
    assert!(lease_files(idx, &fx.gen_a).is_empty());
    assert!(lease_files(idx, &fx.gen_b).is_empty());
    assert_eq!(fs::read(idx.join("CURRENT")).unwrap(), current_before);
    assert_tree_snapshot_eq(
        &tree_snapshot(&idx.join("generations")),
        &generations_before,
    );
}

#[test]
fn pool_registry_real_git_release_refuses_external_holders_and_bounds_live_connections() {
    let fx = build_abc_fixture();
    let idx = fx.index();
    let current_before = fs::read(idx.join("CURRENT")).unwrap();
    let generations_before = tree_snapshot(&idx.join("generations"));
    let registry = Arc::new(
        RetainedPoolRegistry::new(
            idx,
            RetainedPoolRegistryOptions {
                max_resident_generations: 2,
                workers_per_generation: 4,
            },
        )
        .unwrap(),
    );
    assert_eq!(registry.options().max_total_sqlite_connections(), 8);
    let external_a = registry.initialize_default(&fx.gen_a).unwrap();
    let report_b = registry.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(report_b.target_loaded_cold);
    assert_eq!(external_a.available_connections(), 4);
    assert_eq!(report_b.pool.available_connections(), 4);
    let status = registry.status();
    assert_status_gauges(
        &status,
        Some(&fx.gen_b),
        &[fx.gen_a.as_str(), fx.gen_b.as_str()],
        &[],
        4,
    );
    assert_eq!(status.max_total_sqlite_connections, 8);
    assert_eq!(status.total_sqlite_connections, 8);
    assert_eq!(status.reserved_sqlite_connections, 8);
    assert_eq!(status.load_attempts_total, 2);
    assert_eq!(status.load_successes_total, 2);
    assert_eq!(status.release_still_referenced_rejections_total, 0);
    assert_eq!(lease_files(idx, &fx.gen_a).len(), 1);
    assert_eq!(lease_files(idx, &fx.gen_b).len(), 1);

    // Repeated release/re-pin with an external A Arc never drops A from the
    // capacity ledger and never reloads or creates extra pools/leases.
    for expected_rejections in 1..=4u64 {
        let error = registry
            .release_resident(&fx.gen_a)
            .expect_err("external A Arc must block release");
        assert!(
            matches!(
                &error,
                PoolRegistryError::PoolStillReferenced {
                    generation,
                    strong_references,
                } if generation == &fx.gen_a && *strong_references >= 2
            ),
            "{error}"
        );
        let status = registry.status();
        assert_status_gauges(
            &status,
            Some(&fx.gen_b),
            &[fx.gen_a.as_str(), fx.gen_b.as_str()],
            &[],
            4,
        );
        assert_eq!(
            status.release_still_referenced_rejections_total,
            expected_rejections
        );
        assert_eq!(status.releases_total, 0);
        assert_eq!(status.load_attempts_total, 2);
        let pinned = registry.pin_generation(&fx.gen_a).unwrap();
        assert!(Arc::ptr_eq(&pinned, &external_a));
        assert_eq!(lease_files(idx, &fx.gen_a).len(), 1);
        drop(pinned);
    }

    // The two real 4-worker pools own exactly eight connections; the fifth
    // connection attempt on A is None while four are checked out.
    let a_connections: Vec<_> = (0..4)
        .map(|_| external_a.acquire().expect("A worker connection"))
        .collect();
    assert!(external_a.acquire().is_none());
    for connection in &a_connections {
        assert_eq!(connection.read_file("src/a.c").unwrap(), fx.raw_a);
    }
    drop(a_connections);
    assert_eq!(external_a.available_connections(), 4);

    // C admission is rejected while A (externally held) and B are live.
    let before_capacity = registry.status();
    let pin_error = match registry.pin_generation(&fx.gen_c) {
        Ok(_) => panic!("C must be capacity-rejected"),
        Err(error) => error,
    };
    assert!(
        matches!(
            &pin_error,
            PoolRegistryError::CapacityExceeded {
                generation,
                resident_generations: 2,
                loading_generations: 0,
                max_resident_generations: 2,
                workers_per_generation: 4,
                max_total_sqlite_connections: 8,
            } if generation == &fx.gen_c
        ),
        "{pin_error}"
    );
    let switch_error = match registry.switch_default(&fx.gen_b, &fx.gen_c) {
        Ok(_) => panic!("C switch must be capacity-rejected"),
        Err(error) => error,
    };
    assert!(
        matches!(
            &switch_error,
            PoolRegistryError::CapacityExceeded { generation, .. }
                if generation == &fx.gen_c
        ),
        "{switch_error}"
    );
    let after_capacity = registry.status();
    assert_status_gauges(
        &after_capacity,
        Some(&fx.gen_b),
        &[fx.gen_a.as_str(), fx.gen_b.as_str()],
        &[],
        4,
    );
    assert_eq!(
        after_capacity.capacity_rejections_total,
        before_capacity.capacity_rejections_total + 2
    );
    assert_eq!(after_capacity.load_attempts_total, 2);
    assert!(lease_files(idx, &fx.gen_c).is_empty());

    // Concurrent release refusal and resident pin/reuse while external A is
    // held: all releases fail closed, all pins reuse the same pool, and no
    // capacity/lease/load counters drift.
    let before_concurrent_rejections = registry.status().release_still_referenced_rejections_total;
    for _ in 0..16 {
        let barrier = Arc::new(Barrier::new(2));
        let release_registry = Arc::clone(&registry);
        let pin_registry = Arc::clone(&registry);
        let release_barrier = Arc::clone(&barrier);
        let pin_barrier = Arc::clone(&barrier);
        let release_gen = fx.gen_a.clone();
        let pin_gen = fx.gen_a.clone();
        let release_thread = thread::spawn(move || {
            release_barrier.wait();
            release_registry.release_resident(&release_gen)
        });
        let pin_thread = thread::spawn(move || {
            pin_barrier.wait();
            pin_registry.pin_generation(&pin_gen)
        });
        let release_result = release_thread.join().unwrap();
        let pin_result = pin_thread.join().unwrap();
        let release_error = match release_result {
            Ok(_) => panic!("external A must block concurrent release"),
            Err(error) => error,
        };
        assert!(
            matches!(
                &release_error,
                PoolRegistryError::PoolStillReferenced { generation, .. }
                    if generation == &fx.gen_a
            ),
            "{release_error}"
        );
        let pinned = match pin_result {
            Ok(pool) => pool,
            Err(error) => panic!("resident A pin failed: {error}"),
        };
        assert!(Arc::ptr_eq(&pinned, &external_a));
        drop(pinned);
    }
    let after_concurrent = registry.status();
    assert_status_gauges(
        &after_concurrent,
        Some(&fx.gen_b),
        &[fx.gen_a.as_str(), fx.gen_b.as_str()],
        &[],
        4,
    );
    assert_eq!(
        after_concurrent.release_still_referenced_rejections_total,
        before_concurrent_rejections + 16
    );
    assert_eq!(after_concurrent.releases_total, 0);
    assert_eq!(after_concurrent.load_attempts_total, 2);
    assert_eq!(after_concurrent.load_successes_total, 2);
    assert_eq!(lease_files(idx, &fx.gen_a).len(), 1);
    assert_eq!(lease_files(idx, &fx.gen_b).len(), 1);

    // Even after dropping the returned external A Arc, the registry map still
    // owns A's pool/lease. A PooledSearcher alone (no direct Arc variable) is
    // an external holder and must also block release.
    drop(external_a);
    assert_eq!(lease_files(idx, &fx.gen_a).len(), 1);
    let pooled_reader = {
        let pinned = registry.pin_generation(&fx.gen_a).unwrap();
        assert_eq!(pinned.available_connections(), 4);
        pinned.acquire().expect("A pooled reader")
    };
    assert_eq!(pooled_reader.snapshot_id(), fx.gen_a);
    assert_eq!(pooled_reader.read_file("src/a.c").unwrap(), fx.raw_a);
    let before_pooled_rejections = registry.status().release_still_referenced_rejections_total;
    let pooled_error = registry
        .release_resident(&fx.gen_a)
        .expect_err("PooledSearcher holder must block release");
    assert!(
        matches!(
            &pooled_error,
            PoolRegistryError::PoolStillReferenced {
                generation,
                strong_references: 2,
            } if generation == &fx.gen_a
        ),
        "{pooled_error}"
    );
    let status = registry.status();
    assert_status_gauges(
        &status,
        Some(&fx.gen_b),
        &[fx.gen_a.as_str(), fx.gen_b.as_str()],
        &[],
        4,
    );
    assert_eq!(
        status.release_still_referenced_rejections_total,
        before_pooled_rejections + 1
    );
    assert_eq!(status.releases_total, 0);
    assert!(registry.get_resident(&fx.gen_a).unwrap().is_some());
    assert_eq!(lease_files(idx, &fx.gen_a).len(), 1);

    // Dropping the last external holder leaves only the registry map; release
    // now succeeds, frees A's four connections/lease, and C can be admitted.
    drop(pooled_reader);
    assert!(registry.release_resident(&fx.gen_a).unwrap());
    let status = registry.status();
    assert_status_gauges(&status, Some(&fx.gen_b), &[fx.gen_b.as_str()], &[], 4);
    assert_eq!(status.total_sqlite_connections, 4);
    assert_eq!(status.reserved_sqlite_connections, 4);
    assert_eq!(status.releases_total, 1);
    assert_eq!(status.load_attempts_total, 2);
    assert!(registry.get_resident(&fx.gen_a).unwrap().is_none());
    assert!(lease_files(idx, &fx.gen_a).is_empty());
    assert_eq!(lease_files(idx, &fx.gen_b).len(), 1);

    let pool_c = registry.pin_generation(&fx.gen_c).unwrap();
    assert_eq!(pool_c.available_connections(), 4);
    assert_eq!(pool_c.snapshot_id(), fx.gen_c);
    let status = registry.status();
    assert_status_gauges(
        &status,
        Some(&fx.gen_b),
        &[fx.gen_b.as_str(), fx.gen_c.as_str()],
        &[],
        4,
    );
    assert_eq!(status.total_sqlite_connections, 8);
    assert_eq!(status.reserved_sqlite_connections, 8);
    assert_eq!(status.max_total_sqlite_connections, 8);
    assert_eq!(status.load_attempts_total, 3);
    assert_eq!(status.load_successes_total, 3);
    assert_eq!(lease_files(idx, &fx.gen_c).len(), 1);

    drop(pool_c);
    assert!(registry.release_resident(&fx.gen_c).unwrap());
    let status = registry.status();
    assert_status_gauges(&status, Some(&fx.gen_b), &[fx.gen_b.as_str()], &[], 4);
    assert_eq!(status.total_sqlite_connections, 4);
    assert_eq!(status.releases_total, 2);
    assert!(lease_files(idx, &fx.gen_c).is_empty());

    // Dropping the registry while an external B holder remains keeps B's pool
    // and lease alive; dropping the last external B holder releases them.
    drop(registry);
    assert_eq!(lease_files(idx, &fx.gen_b).len(), 1);
    let held_b = report_b
        .pool
        .acquire()
        .expect("external B connection after registry drop");
    assert_eq!(held_b.snapshot_id(), fx.gen_b);
    assert_eq!(held_b.read_file("src/a.c").unwrap(), fx.raw_b);
    drop(held_b);
    assert_eq!(lease_files(idx, &fx.gen_b).len(), 1);
    drop(report_b);
    assert!(lease_files(idx, &fx.gen_b).is_empty());

    assert_eq!(fs::read(idx.join("CURRENT")).unwrap(), current_before);
    assert_tree_snapshot_eq(
        &tree_snapshot(&idx.join("generations")),
        &generations_before,
    );
}
