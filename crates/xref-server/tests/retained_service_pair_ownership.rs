//! Service-internal ordered dual-generation request/response ownership tests
//! (#238 / #34). These use real Git A/B/C snapshots, real retained registry
//! pools with required #57 reader leases, real admission/checkout RAII and
//! bounded deterministic barriers. No HTTP route is added or exercised.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tempfile::TempDir;
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::retention::diagnostic_plan;
use xref_index::{PoolRegistryError, RetainedPoolRegistryOptions};
use xref_server::{
    FileHistoryPagesOptions, PreparedPairRequest, RequestGenerationSelector, RetainedService,
    RetainedServiceError, RetainedServiceOptions,
};

const TARGET: &str = "src/pair.c";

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
    git(root, &["config", "user.email", "retained-pair@example.com"]);
    git(root, &["config", "user.name", "Retained Pair Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn build_generation(repo: &Path, index: &Path) -> String {
    let report = build_index(&IndexOptions::new(repo, index)).unwrap();
    assert!(!report.noop, "test fixture expects a published generation");
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn lease_count(index: &Path, generation: &str) -> usize {
    let dir = index.join(".reader-leases").join(generation);
    match fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "lease"))
            .count(),
        Err(_) => 0,
    }
}

fn fingerprint_tree(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                if entry.file_name() == ".reader-leases" {
                    continue;
                }
                walk(root, &path, out);
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.ends_with("-wal") || name.ends_with("-shm") {
                // Normal SQLite sidecar files are excluded from the read-only
                // main-file fingerprint assertion.
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let bytes = fs::read(&path).unwrap();
            out.insert(rel, blake3::hash(&bytes).to_hex().to_string());
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn tree_files(root: &Path) -> BTreeSet<String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeSet<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                if entry.file_name() == ".reader-leases" {
                    continue;
                }
                walk(root, &path, out);
                continue;
            }
            out.insert(
                path.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        }
    }
    let mut out = BTreeSet::new();
    walk(root, root, &mut out);
    out
}

struct Fixture {
    _tmp: TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    gen_c: String,
    commit_a: String,
    commit_b: String,
    commit_c: String,
    current_before: Vec<u8>,
    baseline_index_fingerprint: BTreeMap<String, String>,
    baseline_index_files: BTreeSet<String>,
    baseline_repo_fingerprint: BTreeMap<String, String>,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        init_repo(&repo);
        write(&repo, "src/keep.txt", "stable content\n");
        write(&repo, TARGET, "int pair_value(void) { return 1; }\n");
        let commit_a = commit_all(&repo, "generation A");
        let gen_a = build_generation(&repo, &index);
        std::thread::sleep(Duration::from_millis(15));
        write(
            &repo,
            TARGET,
            "// B revision\nint pair_value(void) { return 2; }\n",
        );
        let commit_b = commit_all(&repo, "generation B");
        let gen_b = build_generation(&repo, &index);
        assert_ne!(gen_a, gen_b);
        std::thread::sleep(Duration::from_millis(15));
        write(
            &repo,
            TARGET,
            "// C revision\nint pair_value(void) { return 3; }\n",
        );
        let commit_c = commit_all(&repo, "generation C");
        let gen_c = build_generation(&repo, &index);
        assert_ne!(gen_a, gen_c);
        assert_ne!(gen_b, gen_c);

        // Later dirty worktree and untracked content after the fixed C build.
        write(
            &repo,
            TARGET,
            "// dirty future marker\nint pair_value(void) { return 999; }\n",
        );
        write(
            &repo,
            "src/untracked_future.c",
            "int untracked_future(void) { return 777; }\n",
        );
        assert_ne!(git(&repo, &["status", "--porcelain"]), "");

        let current_before = fs::read(index.join("CURRENT")).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&current_before).trim(),
            gen_c.as_str()
        );
        let baseline_index_fingerprint = fingerprint_tree(&index);
        let baseline_index_files = tree_files(&index);
        let baseline_repo_fingerprint = fingerprint_tree(&repo);
        Self {
            _tmp: tmp,
            repo,
            index,
            gen_a,
            gen_b,
            gen_c,
            commit_a,
            commit_b,
            commit_c,
            current_before,
            baseline_index_fingerprint,
            baseline_index_files,
            baseline_repo_fingerprint,
        }
    }

    fn manifest_commit(&self, generation: &str) -> String {
        let manifest: Value = serde_json::from_slice(
            &fs::read(
                self.index
                    .join("generations")
                    .join(generation)
                    .join("manifest.json"),
            )
            .unwrap(),
        )
        .unwrap();
        manifest["source_revision"]["commit"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn assert_readonly_unchanged(&self) {
        assert_eq!(
            fs::read(self.index.join("CURRENT")).unwrap(),
            self.current_before
        );
        assert_eq!(
            fingerprint_tree(&self.index),
            self.baseline_index_fingerprint,
            "index main files (excluding .reader-leases and SQLite -wal/-shm) must stay unchanged"
        );
        let current_files = tree_files(&self.index);
        let unexpected: Vec<_> = current_files
            .difference(&self.baseline_index_files)
            .filter(|path| {
                !path.starts_with(".reader-leases/")
                    && !path.ends_with("-wal")
                    && !path.ends_with("-shm")
            })
            .cloned()
            .collect();
        assert!(
            unexpected.is_empty(),
            "no unexpected index files may be created: {unexpected:?}"
        );
        assert_eq!(
            fingerprint_tree(&self.repo),
            self.baseline_repo_fingerprint,
            "source Git/worktree files must stay read-only"
        );
    }
}

fn service_options(
    max_resident: usize,
    workers_per_generation: usize,
    workers: usize,
    max_queued: usize,
    queue_timeout: Duration,
) -> RetainedServiceOptions {
    RetainedServiceOptions {
        registry: RetainedPoolRegistryOptions {
            max_resident_generations: max_resident,
            workers_per_generation,
        },
        workers,
        max_queued_requests: max_queued,
        queue_timeout,
        history: FileHistoryPagesOptions::default(),
    }
}

async fn wait_admission_idle(service: &Arc<RetainedService>) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let stats = service.admission_stats();
        if stats.in_flight_now == 0
            && stats.executing_now == 0
            && stats.waiting_now == 0
            && stats.available_permits == service.max_concurrent_requests()
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "admission did not return to idle: {stats:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn release_nondefault_when_unreferenced(
    service: &Arc<RetainedService>,
    generation: &str,
) -> Result<bool, String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match service.release_resident(generation) {
            Ok(released) => return Ok(released),
            Err(RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced {
                ..
            })) => {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "generation {generation} remained referenced after bounded cleanup wait"
                    ));
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Err(error) => return Err(format!("release_resident({generation}) failed: {error:?}")),
        }
    }
}

fn assert_reader_lease_protected(plan: &Value, generation: &str) {
    let readers = plan["active_reader_information"]["readers"]
        .as_array()
        .expect("lease registry must be available while pools are resident");
    assert!(
        readers
            .iter()
            .any(|reader| reader["generation"] == generation),
        "generation {generation} must have an active reader entry: {readers:?}"
    );
    let protected = plan["protected_generations"].as_array().unwrap();
    let entry = protected
        .iter()
        .find(|entry| entry["generation"] == generation)
        .unwrap_or_else(|| panic!("generation {generation} must be protected: {protected:?}"));
    let reasons = entry["reasons"].as_array().unwrap();
    assert!(
        reasons.iter().any(|reason| reason == "active_reader_lease"),
        "generation {generation} must list active_reader_lease: {reasons:?}"
    );
}

fn assert_pair_identity(
    pair: &PreparedPairRequest,
    fx: &Fixture,
    old_gen: &str,
    new_gen: &str,
    old_commit: &str,
    new_commit: &str,
) {
    assert_eq!(pair.old_generation(), old_gen);
    assert_eq!(pair.new_generation(), new_gen);
    assert_eq!(pair.old_snapshot_id(), old_gen);
    assert_eq!(pair.new_snapshot_id(), new_gen);
    assert_eq!(
        pair.old_manifest()["source_revision"]["commit"].as_str(),
        Some(old_commit)
    );
    assert_eq!(
        pair.new_manifest()["source_revision"]["commit"].as_str(),
        Some(new_commit)
    );
    assert_eq!(
        pair.old_manifest()["source_revision"]["status"].as_str(),
        Some("clean")
    );
    assert_eq!(
        pair.new_manifest()["source_revision"]["status"].as_str(),
        Some("clean")
    );
    let expected_root = fs::canonicalize(&fx.repo).unwrap();
    assert_eq!(
        pair.old_manifest()["root"]
            .as_str()
            .map(|root| fs::canonicalize(root).unwrap()),
        Some(expected_root.clone())
    );
    assert_eq!(
        pair.new_manifest()["root"]
            .as_str()
            .map(|root| fs::canonicalize(root).unwrap()),
        Some(expected_root)
    );
    assert!(pair.old_has_reader_lease());
    assert!(pair.new_has_reader_lease());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pair_capture_manifest_oracle_default_switch_response_release_and_capacity() {
    let fx = Fixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, 4, Duration::from_secs(5)),
    )
    .unwrap();
    let initial_a = service.initialize_default(&fx.gen_a).unwrap();
    let pinned_b = service.pin_generation(&fx.gen_b).unwrap();
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    assert_eq!(service.registry_status().load_attempts_total, 2);
    drop(initial_a);
    drop(pinned_b);

    // The fixture manifests themselves mirror raw Git commits, and CURRENT is C
    // while the pair pins A/B explicitly.
    assert_eq!(fx.manifest_commit(&fx.gen_a), fx.commit_a);
    assert_eq!(fx.manifest_commit(&fx.gen_b), fx.commit_b);
    assert_eq!(fx.manifest_commit(&fx.gen_c), fx.commit_c);

    let pair = service.prepare_pair_request(&fx.gen_a, &fx.gen_b).unwrap();
    assert_pair_identity(&pair, &fx, &fx.gen_a, &fx.gen_b, &fx.commit_a, &fx.commit_b);
    assert!(!pair.same_backing_pool());
    assert_eq!(pair.old_available_connections(), 1);
    assert_eq!(pair.new_available_connections(), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    assert_eq!(service.registry_status().load_attempts_total, 2);
    assert_eq!(service.admission_stats().in_flight_now, 0);

    // Switching the in-memory default after capture cannot alter either endpoint.
    let switched = service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(switched.target_reused_resident);
    assert!(!switched.target_loaded_cold);
    drop(switched);
    assert_pair_identity(&pair, &fx, &fx.gen_a, &fx.gen_b, &fx.commit_a, &fx.commit_b);
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_b.as_str())
    );

    let response = service
        .execute_prepared_pair(pair, |searcher, pair| {
            assert_eq!(searcher.snapshot_id(), pair.new_snapshot_id());
            assert_eq!(searcher.snapshot_id(), pair.new_generation());
            assert_eq!(pair.old_available_connections(), 1);
            assert_eq!(pair.new_available_connections(), 0);
            assert!(!pair.same_backing_pool());
            let searcher_commit = searcher
                .source_revision_metadata()
                .and_then(|source| source["commit"].as_str())
                .expect("new searcher must carry its captured manifest commit")
                .to_string();
            Ok(json!({
                "searcher_snapshot": searcher.snapshot_id(),
                "searcher_commit": searcher_commit,
                "old_generation": pair.old_generation(),
                "new_generation": pair.new_generation(),
                "old_snapshot_id": pair.old_snapshot_id(),
                "new_snapshot_id": pair.new_snapshot_id(),
                "old_manifest_commit": pair.old_manifest()["source_revision"]["commit"],
                "new_manifest_commit": pair.new_manifest()["source_revision"]["commit"],
            }))
        })
        .await
        .unwrap();
    assert_eq!(response.old_generation(), fx.gen_a);
    assert_eq!(response.new_generation(), fx.gen_b);
    assert_eq!(response.old_snapshot_id(), fx.gen_a);
    assert_eq!(response.new_snapshot_id(), fx.gen_b);
    assert_eq!(response.value["searcher_snapshot"], fx.gen_b);
    assert_eq!(response.value["searcher_commit"], fx.commit_b);
    assert_eq!(response.value["old_generation"], fx.gen_a);
    assert_eq!(response.value["new_generation"], fx.gen_b);
    assert_eq!(response.value["old_manifest_commit"], fx.commit_a);
    assert_eq!(response.value["new_manifest_commit"], fx.commit_b);
    assert_eq!(
        response.old_manifest()["source_revision"]["commit"].as_str(),
        Some(fx.commit_a.as_str())
    );
    assert_eq!(
        response.new_manifest()["source_revision"]["commit"].as_str(),
        Some(fx.commit_b.as_str())
    );
    assert!(!response.same_backing_pool());
    assert_eq!(response.old_available_connections(), 1);
    assert_eq!(response.new_available_connections(), 1);
    let body: Value = serde_json::from_slice(response.body.as_ref().unwrap()).unwrap();
    assert_eq!(body, response.value);

    // While the response is held: A is non-default and referenced, B is the
    // explicit default, and capacity prevents C from loading.
    assert!(matches!(
        service.release_resident(&fx.gen_a),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::PoolStillReferenced { .. }
        ))
    ));
    assert!(matches!(
        service.release_resident(&fx.gen_b),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::CannotReleaseDefault { .. }
        ))
    ));
    assert!(matches!(
        service.pin_generation(&fx.gen_c),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::CapacityExceeded { .. }
        ))
    ));
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    assert_eq!(service.registry_status().load_attempts_total, 2);

    drop(response);
    assert!(service.release_resident(&fx.gen_a).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    let loaded_c = service.pin_generation(&fx.gen_c).unwrap();
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    assert_eq!(service.registry_status().load_attempts_total, 3);
    drop(loaded_c);
    assert!(service.release_resident(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);

    // A fixed A/B pair prepared, then queued behind a parked single-generation
    // B request while the in-memory default CAS moves B -> A, must still execute
    // its captured old=A/new=B identities, manifests and dirty-worktree-ignoring
    // Git commits; CURRENT stays C throughout.
    let pinned_a = service.pin_generation(&fx.gen_a).unwrap();
    drop(pinned_a);
    let default_b = service
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    assert_eq!(default_b.generation(), fx.gen_b);
    let (single_entered_tx, single_entered_rx) = tokio::sync::oneshot::channel();
    let (single_release_tx, single_release_rx) = std::sync::mpsc::channel::<()>();
    let service_single = Arc::clone(&service);
    let single_task = tokio::spawn(async move {
        service_single
            .execute_prepared(default_b, move |searcher| {
                let _ = single_entered_tx.send(());
                match single_release_rx.recv_timeout(Duration::from_secs(10)) {
                    Ok(()) => Ok(json!({"single_snapshot": searcher.snapshot_id()})),
                    Err(error) => Err(RetainedServiceError::WorkerFailed {
                        message: format!("single gate failed: {error}"),
                    }),
                }
            })
            .await
    });
    tokio::time::timeout(Duration::from_secs(10), single_entered_rx)
        .await
        .expect("single B worker did not enter barrier")
        .unwrap();

    let queued_pair = service.prepare_pair_request(&fx.gen_a, &fx.gen_b).unwrap();
    let expected_a = fx.gen_a.clone();
    let expected_b = fx.gen_b.clone();
    let expected_commit_a = fx.commit_a.clone();
    let expected_commit_b = fx.commit_b.clone();
    let service_queued = Arc::clone(&service);
    let queued_task = tokio::spawn(async move {
        service_queued
            .execute_prepared_pair(queued_pair, move |searcher, pair| {
                assert_eq!(searcher.snapshot_id(), expected_b);
                assert_eq!(pair.old_snapshot_id(), expected_a);
                assert_eq!(pair.new_snapshot_id(), expected_b);
                Ok(json!({
                    "searcher_snapshot": searcher.snapshot_id(),
                    "searcher_commit": searcher
                        .source_revision_metadata()
                        .and_then(|source| source["commit"].as_str()),
                    "old": pair.old_snapshot_id(),
                    "new": pair.new_snapshot_id(),
                    "old_commit": pair.old_manifest()["source_revision"]["commit"],
                    "new_commit": pair.new_manifest()["source_revision"]["commit"],
                }))
            })
            .await
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if service.status().waiting_queued_requests == 1 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "pair waiter did not enter bounded queue: {:?}",
            service.status()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let switched_back_a = service.switch_default(&fx.gen_b, &fx.gen_a).unwrap();
    assert!(switched_back_a.target_reused_resident);
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_a.as_str())
    );
    single_release_tx.send(()).unwrap();
    let single_response = tokio::time::timeout(Duration::from_secs(10), single_task)
        .await
        .expect("single B task did not finish")
        .unwrap()
        .unwrap();
    let queued_response = tokio::time::timeout(Duration::from_secs(10), queued_task)
        .await
        .expect("queued pair task did not finish")
        .unwrap()
        .unwrap();
    assert_eq!(single_response.value["single_snapshot"], fx.gen_b);
    assert_eq!(queued_response.old_generation, fx.gen_a);
    assert_eq!(queued_response.new_generation, fx.gen_b);
    assert_eq!(queued_response.value["searcher_snapshot"], fx.gen_b);
    assert_eq!(queued_response.value["searcher_commit"], expected_commit_b);
    assert_eq!(queued_response.value["old"], fx.gen_a);
    assert_eq!(queued_response.value["new"], fx.gen_b);
    assert_eq!(queued_response.value["old_commit"], expected_commit_a);
    assert_eq!(queued_response.value["new_commit"], expected_commit_b);
    // A is now the explicit default; B is non-default and still referenced by
    // the completed single response + queued pair response.
    assert!(matches!(
        service.release_resident(&fx.gen_a),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::CannotReleaseDefault { .. }
        ))
    ));
    assert!(matches!(
        service.release_resident(&fx.gen_b),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::PoolStillReferenced { .. }
        ))
    ));
    drop(queued_response);
    assert!(matches!(
        service.release_resident(&fx.gen_b),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::PoolStillReferenced { .. }
        ))
    ));
    drop(single_response);
    assert!(release_nondefault_when_unreferenced(&service, &fx.gen_b)
        .await
        .unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);

    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pair_b_b_same_pool_single_worker_cap1_without_double_checkout() {
    let fx = Fixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(1, 1, 1, 2, Duration::from_secs(5)),
    )
    .unwrap();
    let initial_b = service.initialize_default(&fx.gen_b).unwrap();
    drop(initial_b);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    assert_eq!(service.registry_status().load_attempts_total, 1);

    let pair = service.prepare_pair_request(&fx.gen_b, &fx.gen_b).unwrap();
    assert_pair_identity(&pair, &fx, &fx.gen_b, &fx.gen_b, &fx.commit_b, &fx.commit_b);
    assert_eq!(pair.old_manifest(), pair.new_manifest());
    assert!(pair.same_backing_pool());
    assert_eq!(pair.old_available_connections(), 1);
    assert_eq!(pair.new_available_connections(), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);

    // Single registry generation, single connection, single service worker:
    // B/B captures one backing pool/lease and the worker checks out B exactly
    // once (old ownership holds no second SQLite checkout).
    let expected_b = fx.gen_b.clone();
    let response = tokio::time::timeout(
        Duration::from_secs(10),
        service.execute_prepared_pair(pair, move |searcher, pair| {
            assert_eq!(searcher.snapshot_id(), expected_b);
            assert!(pair.same_backing_pool());
            assert_eq!(pair.old_available_connections(), 0);
            assert_eq!(pair.new_available_connections(), 0);
            assert_eq!(pair.old_generation(), pair.new_generation());
            let searcher_commit = searcher
                .source_revision_metadata()
                .and_then(|source| source["commit"].as_str())
                .expect("B searcher must carry commit provenance")
                .to_string();
            Ok(json!({
                "searcher_snapshot": searcher.snapshot_id(),
                "searcher_commit": searcher_commit,
                "same_backing_pool": pair.same_backing_pool(),
                "old_snapshot_id": pair.old_snapshot_id(),
                "new_snapshot_id": pair.new_snapshot_id(),
            }))
        }),
    )
    .await
    .expect("B/B cap1 execution must not double-checkout deadlock")
    .unwrap();
    assert_eq!(response.old_generation, fx.gen_b);
    assert_eq!(response.new_generation, fx.gen_b);
    assert!(response.same_backing_pool());
    assert_eq!(response.value["searcher_snapshot"], fx.gen_b);
    assert_eq!(response.value["searcher_commit"], fx.commit_b);
    assert_eq!(response.value["same_backing_pool"], true);
    assert_eq!(response.value["old_snapshot_id"], fx.gen_b);
    assert_eq!(response.value["new_snapshot_id"], fx.gen_b);
    assert_eq!(response.old_available_connections(), 1);
    assert_eq!(response.new_available_connections(), 1);
    let body: Value = serde_json::from_slice(response.body.as_ref().unwrap()).unwrap();
    assert_eq!(body, response.value);

    assert!(matches!(
        service.release_resident(&fx.gen_b),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::CannotReleaseDefault { .. }
        ))
    ));
    assert!(matches!(
        service.pin_generation(&fx.gen_c),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::CapacityExceeded { .. }
        ))
    ));
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    assert_eq!(service.registry_status().load_attempts_total, 1);
    assert!(matches!(
        service.switch_default(&fx.gen_b, &fx.gen_c),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::CapacityExceeded { .. }
        ))
    ));
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_b.as_str())
    );
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    assert_eq!(service.registry_status().load_attempts_total, 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);

    drop(response);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pair_nonresident_half_leak_invalid_pins_direction_and_foreign_fail_closed() {
    let fx = Fixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, 4, Duration::from_secs(5)),
    )
    .unwrap();
    let initial_b = service.initialize_default(&fx.gen_b).unwrap();
    let pinned_a = service.pin_generation(&fx.gen_a).unwrap();
    drop(initial_b);
    drop(pinned_a);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    assert_eq!(service.registry_status().load_attempts_total, 2);
    let admission_before = service.admission_stats();

    // First endpoint nonresident: fail before capturing anything else, zero
    // cold loads and zero admission work.
    let err = service
        .prepare_pair_request(&fx.gen_c, &fx.gen_a)
        .unwrap_err();
    assert!(matches!(
        err,
        RetainedServiceError::PinNotResident { ref generation } if generation == &fx.gen_c
    ));
    assert_eq!(service.registry_status().load_attempts_total, 2);
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    assert_eq!(service.admission_stats(), admission_before);

    // Second endpoint nonresident: the already-captured old owner must drop,
    // so the non-default A pool remains releasable (no half-side leak).
    let status_before = service.registry_status();
    let err = service
        .prepare_pair_request(&fx.gen_a, &fx.gen_c)
        .unwrap_err();
    assert!(matches!(
        err,
        RetainedServiceError::PinNotResident { ref generation } if generation == &fx.gen_c
    ));
    assert_eq!(service.registry_status(), status_before);
    assert_eq!(service.admission_stats(), admission_before);
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    assert!(service.release_resident(&fx.gen_a).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    let repinned_a = service.pin_generation(&fx.gen_a).unwrap();
    drop(repinned_a);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    assert_eq!(service.registry_status().load_attempts_total, 3);
    let status_before_invalid = service.registry_status();
    let admission_before_invalid = service.admission_stats();

    // Empty/padded/whitespace/control/reserved/traversal raw pins are typed
    // InvalidGeneration without trimming, cold load or admission work.
    let invalid_pins = [
        "",
        " ",
        "CURRENT",
        ".",
        "..",
        "../escape",
        "gen/with/slash",
        "gen\\with\\slash",
        "gen:colon",
        "gen\u{0}nul",
        "line\nbreak",
        "\tindented",
    ];
    for pin in invalid_pins {
        let err = service.prepare_pair_request(pin, &fx.gen_b).unwrap_err();
        assert!(
            matches!(
                err,
                RetainedServiceError::Registry(PoolRegistryError::InvalidGeneration { .. })
            ),
            "old pin {pin:?}: {err:?}"
        );
        let err = service.prepare_pair_request(&fx.gen_b, pin).unwrap_err();
        assert!(
            matches!(
                err,
                RetainedServiceError::Registry(PoolRegistryError::InvalidGeneration { .. })
            ),
            "new pin {pin:?}: {err:?}"
        );
    }
    for padded in [
        format!(" {}", fx.gen_b),
        format!("{} ", fx.gen_b),
        format!("\t{}", fx.gen_b),
        format!("{}\n", fx.gen_b),
    ] {
        let err = service
            .prepare_pair_request(&padded, &fx.gen_a)
            .unwrap_err();
        assert!(
            matches!(
                err,
                RetainedServiceError::Registry(PoolRegistryError::InvalidGeneration { .. })
            ),
            "padded old pin {padded:?}: {err:?}"
        );
        let err = service
            .prepare_pair_request(&fx.gen_a, &padded)
            .unwrap_err();
        assert!(
            matches!(
                err,
                RetainedServiceError::Registry(PoolRegistryError::InvalidGeneration { .. })
            ),
            "padded new pin {padded:?}: {err:?}"
        );
    }
    assert_eq!(service.registry_status(), status_before_invalid);
    assert_eq!(service.admission_stats(), admission_before_invalid);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);

    // Direction is preserved literally: old=B default, new=A pinned; the new
    // searcher is A and both manifests come from their captured pools, never
    // from CURRENT (which remains C).
    let reversed = service.prepare_pair_request(&fx.gen_b, &fx.gen_a).unwrap();
    assert_pair_identity(
        &reversed,
        &fx,
        &fx.gen_b,
        &fx.gen_a,
        &fx.commit_b,
        &fx.commit_a,
    );
    assert!(!reversed.same_backing_pool());
    let expected_a = fx.gen_a.clone();
    let expected_b = fx.gen_b.clone();
    let reversed_response = service
        .execute_prepared_pair(reversed, move |searcher, pair| {
            assert_eq!(searcher.snapshot_id(), expected_a);
            assert_eq!(searcher.snapshot_id(), pair.new_snapshot_id());
            assert_eq!(pair.old_snapshot_id(), expected_b);
            Ok(json!({
                "searcher_snapshot": searcher.snapshot_id(),
                "old": pair.old_snapshot_id(),
                "new": pair.new_snapshot_id(),
                "old_commit": pair.old_manifest()["source_revision"]["commit"],
                "new_commit": pair.new_manifest()["source_revision"]["commit"],
            }))
        })
        .await
        .unwrap();
    assert_eq!(reversed_response.old_generation, fx.gen_b);
    assert_eq!(reversed_response.new_generation, fx.gen_a);
    assert_eq!(reversed_response.value["searcher_snapshot"], fx.gen_a);
    assert_eq!(reversed_response.value["old"], fx.gen_b);
    assert_eq!(reversed_response.value["new"], fx.gen_a);
    assert_eq!(reversed_response.value["old_commit"], fx.commit_b);
    assert_eq!(reversed_response.value["new_commit"], fx.commit_a);
    drop(reversed_response);
    assert!(service.release_resident(&fx.gen_a).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);

    // Foreign RetainedService handle is rejected before admission: zero queue
    // entries, zero closure calls, no target ledger or resident change, and the
    // source service's own owner refs are dropped with the rejected handle.
    let foreign_service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, 4, Duration::from_secs(5)),
    )
    .unwrap();
    let foreign_default_a = foreign_service.initialize_default(&fx.gen_a).unwrap();
    let foreign_pinned_b = foreign_service.pin_generation(&fx.gen_b).unwrap();
    drop(foreign_default_a);
    drop(foreign_pinned_b);
    let foreign_baseline = foreign_service.registry_status();
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 2);
    let foreign_pair = foreign_service
        .prepare_pair_request(&fx.gen_b, &fx.gen_a)
        .unwrap();
    let target_registry_before = service.registry_status();
    let target_admission_before = service.admission_stats();
    let closure_calls = Arc::new(AtomicUsize::new(0));
    let closure_calls_worker = Arc::clone(&closure_calls);
    let foreign_result = service
        .execute_prepared_pair(foreign_pair, move |_searcher, _pair| {
            closure_calls_worker.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"must": "not run"}))
        })
        .await
        .unwrap_err();
    assert!(matches!(
        foreign_result,
        RetainedServiceError::ForeignPreparedRequest
    ));
    assert_eq!(closure_calls.load(Ordering::SeqCst), 0);
    assert_eq!(service.admission_stats(), target_admission_before);
    assert_eq!(service.registry_status(), target_registry_before);
    // Source service's external pair refs are gone; B is non-default there.
    let foreign_after = foreign_service.registry_status();
    assert_eq!(
        foreign_after
            .resident_pools
            .iter()
            .find(|pool| pool.generation == fx.gen_b)
            .unwrap()
            .strong_references,
        foreign_baseline
            .resident_pools
            .iter()
            .find(|pool| pool.generation == fx.gen_b)
            .unwrap()
            .strong_references
    );
    assert!(foreign_service.release_resident(&fx.gen_b).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    drop(foreign_service);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);

    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pair_running_cancellation_worker_holds_both_until_exit_and_errors_release() {
    let fx = Fixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, 4, Duration::from_secs(5)),
    )
    .unwrap();
    let initial_a = service.initialize_default(&fx.gen_a).unwrap();
    let pinned_b = service.pin_generation(&fx.gen_b).unwrap();
    drop(initial_a);
    drop(pinned_b);
    let switched = service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    drop(switched);
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_b.as_str())
    );

    let pair = service.prepare_pair_request(&fx.gen_a, &fx.gen_b).unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let service_for_task = Arc::clone(&service);
    let task = tokio::spawn(async move {
        service_for_task
            .execute_prepared_pair(pair, move |_searcher, pair| {
                let _ = entered_tx.send(());
                match release_rx.recv_timeout(Duration::from_secs(10)) {
                    Ok(()) => Ok(json!({
                        "old": pair.old_snapshot_id(),
                        "new": pair.new_snapshot_id(),
                    })),
                    Err(error) => Err(RetainedServiceError::WorkerFailed {
                        message: format!("test gate failed: {error}"),
                    }),
                }
            })
            .await
    });
    tokio::time::timeout(Duration::from_secs(10), entered_rx)
        .await
        .expect("pair worker did not enter barrier")
        .unwrap();

    // Abort the async caller while the real blocking worker is still parked.
    // The worker itself must keep both endpoint owners alive even though the
    // caller future (and its PreparedPairRequest copy) has been dropped.
    task.abort();
    let join_error = task.await.unwrap_err();
    assert!(join_error.is_cancelled());
    let blocked_stats = service.admission_stats();
    assert_eq!(blocked_stats.in_flight_now, 1);
    assert_eq!(blocked_stats.executing_now, 1);
    assert_eq!(blocked_stats.waiting_now, 0);
    assert_eq!(blocked_stats.available_permits, 0);
    assert!(matches!(
        service.release_resident(&fx.gen_a),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::PoolStillReferenced { .. }
        ))
    ));
    assert!(matches!(
        service.release_resident(&fx.gen_b),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::CannotReleaseDefault { .. }
        ))
    ));
    let held_plan = diagnostic_plan(&fx.index, &[]).unwrap();
    assert_reader_lease_protected(&held_plan, &fx.gen_a);
    assert_reader_lease_protected(&held_plan, &fx.gen_b);

    release_tx.send(()).unwrap();
    wait_admission_idle(&service).await;
    assert!(release_nondefault_when_unreferenced(&service, &fx.gen_a)
        .await
        .unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    let capacity_probe = service.pin_generation(&fx.gen_c).unwrap();
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    drop(capacity_probe);
    assert!(service.release_resident(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);

    // Closure error cleanup releases both endpoint owners and admission.
    let pinned_a = service.pin_generation(&fx.gen_a).unwrap();
    drop(pinned_a);
    let pair = service.prepare_pair_request(&fx.gen_a, &fx.gen_b).unwrap();
    let err = service
        .execute_prepared_pair(
            pair,
            |_searcher, _pair| -> Result<Value, RetainedServiceError> {
                Err(RetainedServiceError::Query {
                    status: 409,
                    code: "conflict".to_string(),
                    message: "synthetic pair closure error".to_string(),
                })
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        RetainedServiceError::Query { status: 409, .. }
    ));
    wait_admission_idle(&service).await;
    assert!(release_nondefault_when_unreferenced(&service, &fx.gen_a)
        .await
        .unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);

    // Panic cleanup preserves typed error, returns checkout and releases owners.
    let pinned_a = service.pin_generation(&fx.gen_a).unwrap();
    drop(pinned_a);
    let pair = service.prepare_pair_request(&fx.gen_a, &fx.gen_b).unwrap();
    let panics_before = service.admission_stats().executions_panicked_total;
    let err = service
        .execute_prepared_pair(
            pair,
            |_searcher, _pair| -> Result<Value, RetainedServiceError> {
                panic!("intentional retained pair worker panic");
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, RetainedServiceError::ExecutionPanicked));
    wait_admission_idle(&service).await;
    assert!(
        service.admission_stats().executions_panicked_total > panics_before,
        "panic must be accounted by the shared execution metrics"
    );
    assert!(release_nondefault_when_unreferenced(&service, &fx.gen_a)
        .await
        .unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);

    // Serialization failure after the worker succeeds still drops the dual
    // ownership and releases admission; a non-string map key is a real
    // serde_json serialization error without test-only serializer plumbing.
    let pinned_a = service.pin_generation(&fx.gen_a).unwrap();
    drop(pinned_a);
    let pair = service.prepare_pair_request(&fx.gen_a, &fx.gen_b).unwrap();
    let expected_a = fx.gen_a.clone();
    let err = service
        .execute_prepared_pair(pair, move |_searcher, pair| {
            assert_eq!(pair.old_snapshot_id(), expected_a);
            let mut map = BTreeMap::new();
            map.insert((1u8, 2u8), 3u8);
            Ok(map)
        })
        .await
        .unwrap_err();
    assert!(matches!(err, RetainedServiceError::Serialization { .. }));
    wait_admission_idle(&service).await;
    assert!(release_nondefault_when_unreferenced(&service, &fx.gen_a)
        .await
        .unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);

    // Queued cancellation: a pair request waiting for admission is aborted
    // before any worker/checkout starts. Its captured owners must drop with the
    // cancelled future, so non-default A becomes releasable while an unrelated
    // single-generation B request is still parked in the only worker.
    let pinned_a = service.pin_generation(&fx.gen_a).unwrap();
    drop(pinned_a);
    let default_b = service
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    assert_eq!(default_b.generation(), fx.gen_b);
    let (single_entered_tx, single_entered_rx) = tokio::sync::oneshot::channel();
    let (single_release_tx, single_release_rx) = std::sync::mpsc::channel::<()>();
    let service_single = Arc::clone(&service);
    let single_task = tokio::spawn(async move {
        service_single
            .execute_prepared(default_b, move |searcher| {
                let _ = single_entered_tx.send(());
                match single_release_rx.recv_timeout(Duration::from_secs(10)) {
                    Ok(()) => Ok(json!({"single": searcher.snapshot_id()})),
                    Err(error) => Err(RetainedServiceError::WorkerFailed {
                        message: format!("single gate failed: {error}"),
                    }),
                }
            })
            .await
    });
    tokio::time::timeout(Duration::from_secs(10), single_entered_rx)
        .await
        .expect("single B worker did not enter barrier")
        .unwrap();

    let queued_pair = service.prepare_pair_request(&fx.gen_a, &fx.gen_b).unwrap();
    let queued_calls = Arc::new(AtomicUsize::new(0));
    let queued_calls_worker = Arc::clone(&queued_calls);
    let service_queued = Arc::clone(&service);
    let queued_task = tokio::spawn(async move {
        service_queued
            .execute_prepared_pair(queued_pair, move |_searcher, _pair| {
                queued_calls_worker.fetch_add(1, Ordering::SeqCst);
                Ok(json!({"must": "not run"}))
            })
            .await
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if service.status().waiting_queued_requests == 1 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "pair waiter did not enter bounded queue: {:?}",
            service.status()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let cancelled_before = service.admission_stats().queue_cancelled_total;
    queued_task.abort();
    let join_error = queued_task.await.unwrap_err();
    assert!(join_error.is_cancelled());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if service.status().waiting_queued_requests == 0 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "cancelled pair waiter still waiting: {:?}",
            service.status()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(queued_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        service.admission_stats().queue_cancelled_total,
        cancelled_before + 1
    );
    // The cancelled pair's old A ownership is gone while B's single request is
    // still parked in the blocking worker.
    assert_eq!(service.admission_stats().executing_now, 1);
    assert!(service.release_resident(&fx.gen_a).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    single_release_tx.send(()).unwrap();
    let single_response = tokio::time::timeout(Duration::from_secs(10), single_task)
        .await
        .expect("single B task did not finish")
        .unwrap()
        .unwrap();
    assert_eq!(single_response.value["single"], fx.gen_b);
    drop(single_response);
    wait_admission_idle(&service).await;

    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pair_old_occupied_no_idle_new_and_queue_timeout_cancel_saturation() {
    let fx = Fixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, 1, Duration::from_millis(500)),
    )
    .unwrap();
    let initial_b = service.initialize_default(&fx.gen_b).unwrap();
    let pinned_a = service.pin_generation(&fx.gen_a).unwrap();
    drop(initial_b);
    drop(pinned_a);
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_b.as_str())
    );

    // Old pool checkout is held by another path: preparing and executing a
    // dual request must still succeed using only the new checkout, because the
    // old captured pool/manifest ownership needs no second SQLite checkout.
    let old_holder = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let old_checkout = old_holder.acquire_checkout().unwrap();
    drop(old_holder);
    assert_eq!(old_checkout.searcher().snapshot_id(), fx.gen_a);
    let pair = service.prepare_pair_request(&fx.gen_a, &fx.gen_b).unwrap();
    assert_eq!(pair.old_available_connections(), 0);
    assert_eq!(pair.new_available_connections(), 1);
    let expected_b = fx.gen_b.clone();
    let response = tokio::time::timeout(
        Duration::from_secs(10),
        service.execute_prepared_pair(pair, move |searcher, pair| {
            assert_eq!(searcher.snapshot_id(), expected_b);
            assert_eq!(pair.old_available_connections(), 0);
            assert_eq!(pair.new_available_connections(), 0);
            Ok(json!({
                "searcher": searcher.snapshot_id(),
                "old": pair.old_snapshot_id(),
                "new": pair.new_snapshot_id(),
            }))
        }),
    )
    .await
    .expect("old occupied checkout must not block new-only pair execution")
    .unwrap();
    assert_eq!(response.value["searcher"], fx.gen_b);
    assert_eq!(response.value["old"], fx.gen_a);
    assert_eq!(response.value["new"], fx.gen_b);
    drop(response);
    assert_eq!(old_checkout.available_connections(), 0);
    drop(old_checkout);
    assert!(service.release_resident(&fx.gen_a).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);

    // New pool checkout held: prepare still succeeds (captured identity is
    // checkout-free), execution fails typed NoIdleConnection for new without
    // starting the closure or leaking admission/owners.
    let pinned_a = service.pin_generation(&fx.gen_a).unwrap();
    drop(pinned_a);
    let new_holder = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_b.clone()))
        .unwrap();
    let new_checkout = new_holder.acquire_checkout().unwrap();
    drop(new_holder);
    let pair = service.prepare_pair_request(&fx.gen_a, &fx.gen_b).unwrap();
    assert_eq!(pair.old_available_connections(), 1);
    assert_eq!(pair.new_available_connections(), 0);
    let no_idle_calls = Arc::new(AtomicUsize::new(0));
    let no_idle_calls_worker = Arc::clone(&no_idle_calls);
    let never_started_before = service.admission_stats().executions_never_started_total;
    let err = service
        .execute_prepared_pair(pair, move |_searcher, _pair| {
            no_idle_calls_worker.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"must": "not run"}))
        })
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        RetainedServiceError::NoIdleConnection { ref generation } if generation == &fx.gen_b
    ));
    assert_eq!(no_idle_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        service.admission_stats().executions_never_started_total,
        never_started_before + 1
    );
    let stats = service.admission_stats();
    assert_eq!(stats.in_flight_now, 0);
    assert_eq!(stats.executing_now, 0);
    assert_eq!(stats.waiting_now, 0);
    assert_eq!(stats.available_permits, 1);
    drop(new_checkout);
    assert!(release_nondefault_when_unreferenced(&service, &fx.gen_a)
        .await
        .unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);

    // Bounded queue: one admitted pair worker held, one queued pair waiter,
    // next pair rejected as QueueSaturated; aborting the queued waiter counts
    // queue cancellation and drops its captured owners; a later waiter times
    // out as typed QueueTimeout. All queued closures must never execute.
    let pinned_a = service.pin_generation(&fx.gen_a).unwrap();
    drop(pinned_a);
    let hold_pair = service.prepare_pair_request(&fx.gen_a, &fx.gen_b).unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let service_hold = Arc::clone(&service);
    let hold_task = tokio::spawn(async move {
        service_hold
            .execute_prepared_pair(hold_pair, move |searcher, pair| {
                let _ = entered_tx.send(());
                match release_rx.recv_timeout(Duration::from_secs(15)) {
                    Ok(()) => Ok(json!({
                        "searcher": searcher.snapshot_id(),
                        "old": pair.old_snapshot_id(),
                        "new": pair.new_snapshot_id(),
                    })),
                    Err(error) => Err(RetainedServiceError::WorkerFailed {
                        message: format!("hold gate failed: {error}"),
                    }),
                }
            })
            .await
    });
    tokio::time::timeout(Duration::from_secs(10), entered_rx)
        .await
        .expect("hold pair worker did not enter barrier")
        .unwrap();

    let queued_calls = Arc::new(AtomicUsize::new(0));
    let queued_calls_worker = Arc::clone(&queued_calls);
    let queued_pair = service.prepare_pair_request(&fx.gen_a, &fx.gen_b).unwrap();
    let service_wait = Arc::clone(&service);
    let wait_task = tokio::spawn(async move {
        service_wait
            .execute_prepared_pair(queued_pair, move |_searcher, _pair| {
                queued_calls_worker.fetch_add(1, Ordering::SeqCst);
                Ok(json!({"must": "not run"}))
            })
            .await
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let status = service.status();
        if status.waiting_queued_requests == 1 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "queued pair waiter did not enter bounded queue: {status:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let saturated_calls = Arc::new(AtomicUsize::new(0));
    let saturated_calls_worker = Arc::clone(&saturated_calls);
    let saturated_pair = service.prepare_pair_request(&fx.gen_a, &fx.gen_b).unwrap();
    let saturated = service
        .execute_prepared_pair(saturated_pair, move |_searcher, _pair| {
            saturated_calls_worker.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"must": "not run"}))
        })
        .await
        .unwrap_err();
    assert!(matches!(
        saturated,
        RetainedServiceError::QueueSaturated {
            waiting: 1,
            max_queued: 1
        }
    ));
    assert_eq!(saturated_calls.load(Ordering::SeqCst), 0);
    assert_eq!(service.status().queue_saturated_rejections_total, 1);

    let cancelled_before = service.admission_stats().queue_cancelled_total;
    wait_task.abort();
    let join_error = wait_task.await.unwrap_err();
    assert!(join_error.is_cancelled());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let status = service.status();
        if status.waiting_queued_requests == 0 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "cancelled queued twin still counted as waiting: {status:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(queued_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        service.admission_stats().queue_cancelled_total,
        cancelled_before + 1
    );

    let timeout_calls = Arc::new(AtomicUsize::new(0));
    let timeout_calls_worker = Arc::clone(&timeout_calls);
    let timeout_pair = service.prepare_pair_request(&fx.gen_a, &fx.gen_b).unwrap();
    let timeout_before = service.admission_stats().queue_timeouts_total;
    let timed_out = tokio::time::timeout(
        Duration::from_secs(5),
        service.execute_prepared_pair(timeout_pair, move |_searcher, _pair| {
            timeout_calls_worker.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"must": "not run"}))
        }),
    )
    .await
    .expect("queue timeout must be bounded")
    .unwrap_err();
    assert!(matches!(
        timed_out,
        RetainedServiceError::QueueTimeout { timeout_ms: 500 }
    ));
    assert_eq!(timeout_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        service.admission_stats().queue_timeouts_total,
        timeout_before + 1
    );
    assert_eq!(service.status().waiting_queued_requests, 0);

    release_tx.send(()).unwrap();
    let held_response = tokio::time::timeout(Duration::from_secs(10), hold_task)
        .await
        .expect("hold pair task did not finish")
        .unwrap()
        .unwrap();
    assert_eq!(held_response.value["searcher"], fx.gen_b);
    assert_eq!(held_response.value["old"], fx.gen_a);
    assert_eq!(held_response.value["new"], fx.gen_b);
    drop(held_response);
    wait_admission_idle(&service).await;
    assert!(release_nondefault_when_unreferenced(&service, &fx.gen_a)
        .await
        .unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    let final_stats = service.admission_stats();
    assert_eq!(final_stats.in_flight_now, 0);
    assert_eq!(final_stats.executing_now, 0);
    assert_eq!(final_stats.waiting_now, 0);
    assert_eq!(final_stats.available_permits, 1);

    fx.assert_readonly_unchanged();
}
