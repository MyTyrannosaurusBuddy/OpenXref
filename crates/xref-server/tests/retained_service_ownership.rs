//! Service-internal fixed-generation request selection and single-file history
//! session ownership tests (#188 / #34). These use the real retained pool
//! registry, real read-only SQLite pools with required #57 reader leases,
//! existing service-side file/xref JSON functions, real `FileHistorySession`
//! read logic, and a real temporary Git A/B/C repository + dirty worktree.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tempfile::TempDir;
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::retention::diagnostic_plan;
use xref_index::{PoolRegistryError, RetainedPoolRegistryOptions};
use xref_server::{
    FileHistoryPagesOptions, RequestGenerationSelector, RetainedResponse, RetainedService,
    RetainedServiceError, RetainedServiceOptions,
};

const TARGET: &str = "src/history.c";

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
        &["config", "user.email", "retained-service@example.com"],
    );
    git(root, &["config", "user.name", "Retained Service Test"]);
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

fn target_content(prelude: &[&str], value: i32, caller: &str) -> String {
    let mut content = String::new();
    for line in prelude {
        content.push_str(line);
        content.push('\n');
    }
    content.push_str(&format!(
        "int shared_name(void) {{ return {value}; }}\nint {caller}(void) {{ return shared_name(); }}\n"
    ));
    content
}

fn build_generation(repo: &Path, index: &Path) -> String {
    let report = build_index(&IndexOptions::new(repo, index)).unwrap();
    assert!(!report.noop, "test fixture expects a published generation");
    fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string()
}

fn git_blob(repo: &Path, commit: &str, path: &str) -> Vec<u8> {
    let output = Command::new("git")
        .current_dir(repo)
        .args(["show", &format!("{commit}:{path}")])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git show {commit}:{path}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn git_history_ids(repo: &Path, commit: &str, path: &str) -> Vec<String> {
    let output = Command::new("git")
        .current_dir(repo)
        .args(["log", "--format=%H", commit, "--", path])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git log: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// Independent raw Git blob coordinate oracle for the first `shared_name`
/// definition token in `src/history.c`.
fn shared_name_span(raw: &[u8]) -> (u32, u32, u32, u32, u32) {
    let needle = b"shared_name";
    let start_byte = raw
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("shared_name token must exist in raw Git blob");
    let end_byte = start_byte + needle.len();
    let before = String::from_utf8(raw[..start_byte].to_vec()).unwrap();
    let line = before.bytes().filter(|byte| *byte == b'\n').count() as u32;
    let line_start = before.rfind('\n').map(|index| index + 1).unwrap_or(0);
    let start_character = before[line_start..].encode_utf16().count() as u32;
    let end_character = start_character + needle.len() as u32;
    (
        line,
        start_character,
        start_byte as u32,
        end_byte as u32,
        end_character,
    )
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
                // Normal SQLite sidecar files are explicitly excluded from the
                // "no main file writes" assertion.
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
    prelude_commits: Vec<String>,
    current_before: Vec<u8>,
    baseline_fingerprint: BTreeMap<String, String>,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        init_repo(&repo);
        write(&repo, "src/keep.txt", "stable content\n");

        let mut prelude_commits = Vec::new();
        let preludes: [(&[&str], i32, &str); 4] = [
            (&[], 100, "call_p0"),
            (&["// p1 prelude"], 101, "call_p1"),
            (&["// p2 prelude longer", "// p2 second"], 102, "call_p2"),
            (&["// p3 prelude 中文"], 103, "call_p3"),
        ];
        for (index_in_history, (lines, value, caller)) in preludes.iter().enumerate() {
            write(&repo, TARGET, &target_content(lines, *value, caller));
            prelude_commits.push(commit_all(&repo, &format!("prelude {index_in_history}")));
        }

        let target_a = target_content(&["// A prelude", "// A second"], 111, "call_a");
        write(&repo, TARGET, &target_a);
        let commit_a = commit_all(&repo, "generation A");
        let gen_a = build_generation(&repo, &index);
        let manifest_a: Value = serde_json::from_slice(
            &fs::read(index.join("generations").join(&gen_a).join("manifest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest_a["source_revision"]["commit"], commit_a.as_str());

        std::thread::sleep(Duration::from_millis(15));
        let target_b = target_content(&["// B prelude 中文不同"], 222, "call_b");
        write(&repo, TARGET, &target_b);
        let commit_b = commit_all(&repo, "generation B");
        let gen_b = build_generation(&repo, &index);
        assert_ne!(gen_a, gen_b);
        let manifest_b: Value = serde_json::from_slice(
            &fs::read(index.join("generations").join(&gen_b).join("manifest.json")).unwrap(),
        )
        .unwrap();
        let pack_generations: Vec<&str> = manifest_b["content"]["packs"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|pack| pack["generation"].as_str())
            .collect();
        assert!(
            pack_generations.contains(&gen_a.as_str()),
            "generation B must reference a content pack owned by A: {pack_generations:?}"
        );

        std::thread::sleep(Duration::from_millis(15));
        let target_c = target_content(
            &["// C prelude", "// C second", "// C third"],
            333,
            "call_c",
        );
        write(&repo, TARGET, &target_c);
        let commit_c = commit_all(&repo, "generation C");
        let gen_c = build_generation(&repo, &index);
        assert_ne!(gen_b, gen_c);
        assert_ne!(gen_a, gen_c);

        // Dirty worktree and future untracked content after the fixed C build.
        write(
            &repo,
            TARGET,
            "// dirty future marker\nint dirty_shared_name(void) { return 999; }\n",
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
        let baseline_fingerprint = fingerprint_tree(&index);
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
            prelude_commits,
            current_before,
            baseline_fingerprint,
        }
    }

    fn history_ids(&self, commit: &str) -> Vec<String> {
        git_history_ids(&self.repo, commit, TARGET)
    }

    fn assert_history_oracle(&self, commit: &str, expected: &[String]) {
        assert_eq!(self.history_ids(commit), expected);
    }
}

fn default_registry() -> RetainedPoolRegistryOptions {
    RetainedPoolRegistryOptions {
        max_resident_generations: 2,
        workers_per_generation: 1,
    }
}

fn service_options(
    workers: usize,
    max_queued: usize,
    queue_timeout: Duration,
    history: FileHistoryPagesOptions,
) -> RetainedServiceOptions {
    RetainedServiceOptions {
        registry: default_registry(),
        workers,
        max_queued_requests: max_queued,
        queue_timeout,
        history,
    }
}

fn error_from_xref(error: xref_server::PointXrefError) -> RetainedServiceError {
    RetainedServiceError::Query {
        status: 500,
        code: "internal".to_string(),
        message: format!("{error:?}"),
    }
}

async fn assert_file_generation(
    service: &Arc<RetainedService>,
    selector: RequestGenerationSelector,
    fx: &Fixture,
    generation: &str,
    commit: &str,
) -> RetainedResponse<Value> {
    let raw = git_blob(&fx.repo, commit, TARGET);
    let text = String::from_utf8(raw).unwrap();
    let expected_lines: Vec<&str> = text.split('\n').collect();
    let response = service
        .file_window_json(selector, TARGET, None, None)
        .await
        .unwrap();
    assert_eq!(response.snapshot_id(), generation);
    assert_eq!(response.value["snapshot_id"], generation);
    assert_eq!(response.value["path"], TARGET);
    let lines: Vec<&str> = response.value["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line.as_str().unwrap())
        .collect();
    assert_eq!(lines, expected_lines);
    assert_eq!(
        response.value["total_lines"].as_u64(),
        Some(expected_lines.len() as u64)
    );
    assert!(!String::from_utf8_lossy(&response.body.clone().unwrap()).contains("dirty"));
    response
}

async fn assert_xref_generation(
    service: &Arc<RetainedService>,
    selector: RequestGenerationSelector,
    fx: &Fixture,
    generation: &str,
    commit: &str,
) -> RetainedResponse<Value> {
    let raw = git_blob(&fx.repo, commit, TARGET);
    let (line, start_character, start_byte, end_byte, end_character) = shared_name_span(&raw);
    let response = service
        .point_xref_json(selector, TARGET, line, start_character + 1, None)
        .await
        .unwrap();
    assert_eq!(response.snapshot_id(), generation);
    assert_eq!(response.value["snapshot_id"], generation);
    assert_eq!(response.value["status"], "resolved");
    let target = response.value["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|target| target["name"] == "shared_name")
        .expect("shared_name target must resolve from raw Git blob fixture");
    let definition = &target["definition"];
    assert_eq!(definition["path"], TARGET);
    assert_eq!(definition["start_line"].as_u64(), Some(line as u64));
    assert_eq!(
        definition["start_character"].as_u64(),
        Some(start_character as u64)
    );
    assert_eq!(definition["end_line"].as_u64(), Some(line as u64));
    assert_eq!(
        definition["end_character"].as_u64(),
        Some(end_character as u64)
    );
    assert_eq!(definition["start_byte"].as_u64(), Some(start_byte as u64));
    assert_eq!(definition["end_byte"].as_u64(), Some(end_byte as u64));
    response
}

fn history_commit_ids(page: &xref_index::history::FileHistoryPage) -> Vec<String> {
    page.entries
        .iter()
        .map(|entry| entry.commit.clone())
        .collect()
}

async fn collect_history_sequence(
    service: &Arc<RetainedService>,
    selector: RequestGenerationSelector,
    page_size: usize,
    generation: &str,
    commit: &str,
) -> Vec<String> {
    let first = service
        .open_history_session(selector, TARGET, page_size)
        .await
        .unwrap();
    assert_eq!(first.snapshot_id(), generation);
    assert_eq!(first.generation, generation);
    assert_eq!(first.value.page.recorded_commit, commit);
    assert_eq!(first.value.page.path, TARGET);
    let mut ids = history_commit_ids(&first.value.page);
    let mut session_id = first.value.session_id;
    drop(first);
    while let Some(id) = session_id {
        let response = service.continue_history_session(id).await.unwrap();
        assert_eq!(response.snapshot_id(), generation);
        assert_eq!(response.generation, generation);
        assert_eq!(response.value.page.recorded_commit, commit);
        assert_eq!(response.value.page.path, TARGET);
        ids.extend(history_commit_ids(&response.value.page));
        session_id = response.value.session_id;
        drop(response);
    }
    ids
}

fn assert_reader_lease_protected(plan: &Value, generation: &str) {
    let readers = plan["active_reader_information"]["readers"]
        .as_array()
        .expect("lease registry must be available while pools are resident");
    assert!(
        readers
            .iter()
            .any(|reader| reader["generation"] == generation),
        "generation {generation} must have an active_reader_lease reader entry: {readers:?}"
    );
    let protected = plan["protected_generations"].as_array().unwrap();
    let entry = protected
        .iter()
        .find(|entry| entry["generation"] == generation)
        .unwrap_or_else(|| panic!("generation {generation} must be protected: {protected:?}"));
    let reasons = entry["reasons"].as_array().unwrap();
    assert!(
        reasons.iter().any(|reason| reason == "active_reader_lease"),
        "generation {generation} must list active_reader_lease reason: {reasons:?}"
    );
}

#[tokio::test]
async fn fixed_generation_cas_barrier_content_oracle_and_concurrent_ab_requests() {
    let fx = Fixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(
            2,
            4,
            Duration::from_secs(5),
            FileHistoryPagesOptions {
                page_size_default: 2,
                page_size_max: 4,
                ..Default::default()
            },
        ),
    )
    .unwrap();

    // Empty default is a typed failure, never an implicit CURRENT read.
    assert!(matches!(
        service.prepare_request(RequestGenerationSelector::Default),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::NoDefaultGeneration
        ))
    ));

    let initial_a = service.initialize_default(&fx.gen_a).unwrap();
    assert_eq!(initial_a.snapshot_id(), fx.gen_a);
    assert_eq!(initial_a.generation(), fx.gen_a);
    assert!(initial_a.has_reader_lease());
    assert_eq!(initial_a.available_connections(), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    let original_a_pool = initial_a.clone();
    let request_a = service
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    assert!(request_a.same_backing_pool(&initial_a));

    // Explicit operator pin B loads bounded second resident generation.
    let pinned_b = service.pin_generation(&fx.gen_b).unwrap();
    assert_eq!(pinned_b.generation(), fx.gen_b);
    assert!(pinned_b.has_reader_lease());
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    assert_eq!(service.registry_status().resident_pools.len(), 2);
    assert_eq!(service.registry_status().load_attempts_total, 2);
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_a.as_str())
    );

    // Third resident generation C is capacity-rejected until a slot is freed.
    let capacity_error = service.pin_generation(&fx.gen_c).unwrap_err();
    assert!(matches!(
        capacity_error,
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    assert_eq!(service.registry_status().capacity_rejections_total, 1);
    assert_eq!(service.registry_status().load_attempts_total, 2);
    let unknown_pin = service
        .prepare_request(RequestGenerationSelector::Pinned(
            "gen-never-resident".to_string(),
        ))
        .unwrap_err();
    assert!(matches!(
        unknown_pin,
        RetainedServiceError::PinNotResident { .. }
    ));
    assert_eq!(service.registry_status().load_attempts_total, 2);
    assert_eq!(lease_count(&fx.index, "gen-never-resident"), 0);

    // Wrong expected default CAS fails closed and leaves the old default.
    let mismatch = service
        .switch_default(&fx.gen_b, &fx.gen_a)
        .err()
        .expect("wrong expected default must fail");
    assert!(matches!(
        mismatch,
        RetainedServiceError::Registry(PoolRegistryError::ExpectedDefaultMismatch { .. })
    ));
    assert_eq!(
        service.registry_status().expected_mismatch_rejections_total,
        1
    );
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_a.as_str())
    );

    // Barrier: an A default request is paused after selection + checkout
    // while a real CAS switches the default to resident B.
    let barrier_prepared = service
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    assert_eq!(barrier_prepared.generation(), fx.gen_a);
    let barrier_raw = git_blob(&fx.repo, &fx.commit_a, TARGET);
    let (a_line, a_char, _, _, _) = shared_name_span(&barrier_raw);
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let service_for_barrier = Arc::clone(&service);
    let barrier_task = tokio::spawn(async move {
        service_for_barrier
            .execute_prepared(barrier_prepared, move |searcher| {
                let _ = entered_tx.send(());
                release_rx.recv().expect("barrier release signal");
                xref_server::point_xref_json(searcher, TARGET, a_line, a_char + 1, None)
                    .map_err(error_from_xref)
            })
            .await
            .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(10), entered_rx)
        .await
        .unwrap()
        .unwrap();

    let switch_to_b = service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(!switch_to_b.noop);
    assert!(!switch_to_b.target_loaded_cold);
    assert!(switch_to_b.target_reused_resident);
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_b.as_str())
    );
    assert_eq!(service.registry_status().load_attempts_total, 2);
    let default_b = service
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    assert_eq!(default_b.generation(), fx.gen_b);
    assert!(default_b.same_backing_pool(&pinned_b));
    let explicit_b = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_b.clone()))
        .unwrap();
    assert!(default_b.same_backing_pool(&explicit_b));

    // Rollback B -> A reuses the resident A pool without reloading/lease churn.
    let rollback_a = service.switch_default(&fx.gen_b, &fx.gen_a).unwrap();
    assert!(!rollback_a.noop);
    assert!(!rollback_a.target_loaded_cold);
    assert!(rollback_a.target_reused_resident);
    let default_a_again = service
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    assert!(default_a_again.same_backing_pool(&original_a_pool));
    assert_eq!(service.registry_status().load_attempts_total, 2);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);

    // Return default to B for the paused A request and later C admission.
    let switch_back_b = service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(switch_back_b.target_reused_resident);
    assert!(!switch_back_b.target_loaded_cold);

    // While the old A request is paused across the real CAS, new default B
    // requests and explicit pinned B serve B's real raw-Git content/coords.
    let b_file = assert_file_generation(
        &service,
        RequestGenerationSelector::Default,
        &fx,
        &fx.gen_b,
        &fx.commit_b,
    )
    .await;
    drop(b_file);
    let b_xref = assert_xref_generation(
        &service,
        RequestGenerationSelector::Pinned(fx.gen_b.clone()),
        &fx,
        &fx.gen_b,
        &fx.commit_b,
    )
    .await;
    drop(b_xref);

    // Release the paused A request: it must complete against captured A with
    // full raw-Git coordinates and keep ownership through the returned response.
    drop(initial_a);
    drop(original_a_pool);
    drop(request_a);
    drop(default_b);
    drop(explicit_b);
    drop(default_a_again);
    drop(pinned_b);
    drop(switch_to_b);
    drop(rollback_a);
    drop(switch_back_b);
    release_tx.send(()).unwrap();
    let a_response = tokio::time::timeout(Duration::from_secs(10), barrier_task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(a_response.snapshot_id(), fx.gen_a);
    assert_eq!(a_response.value["snapshot_id"], fx.gen_a);
    let a_target = a_response.value["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|target| target["name"] == "shared_name")
        .unwrap();
    let a_definition = &a_target["definition"];
    assert_eq!(a_definition["path"], TARGET);
    assert_eq!(a_definition["start_line"].as_u64(), Some(a_line as u64));
    assert_eq!(
        a_definition["start_character"].as_u64(),
        Some(a_char as u64)
    );
    assert_eq!(
        a_definition["start_byte"].as_u64(),
        Some(shared_name_span(&barrier_raw).2 as u64)
    );

    // The response itself still owns A: release(A) is refused until dropped.
    let release_refused = service.release_resident(&fx.gen_a).unwrap_err();
    assert!(matches!(
        release_refused,
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    let plan_while_held = diagnostic_plan(&fx.index, &[]).unwrap();
    assert_reader_lease_protected(&plan_while_held, &fx.gen_a);
    assert_reader_lease_protected(&plan_while_held, &fx.gen_b);
    drop(a_response);
    assert!(service.release_resident(&fx.gen_a).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    assert!(matches!(
        service.prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone())),
        Err(RetainedServiceError::PinNotResident { .. })
    ));

    // Explicitly loading C now has capacity and serves C's real content/coords.
    let loaded_c = service.pin_generation(&fx.gen_c).unwrap();
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    assert_eq!(service.registry_status().load_attempts_total, 3);
    let c_file = assert_file_generation(
        &service,
        RequestGenerationSelector::Pinned(fx.gen_c.clone()),
        &fx,
        &fx.gen_c,
        &fx.commit_c,
    )
    .await;
    drop(c_file);
    let c_xref = assert_xref_generation(
        &service,
        RequestGenerationSelector::Default,
        &fx,
        &fx.gen_b,
        &fx.commit_b,
    )
    .await;
    drop(c_xref);
    drop(loaded_c);
    assert!(service.release_resident(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    let reloaded_a = service.pin_generation(&fx.gen_a).unwrap();
    drop(reloaded_a);

    // Concurrent explicit A + default B requests both hold their own fixed
    // Arc/checkout and produce their own generation's content/coords.
    let service_a = Arc::clone(&service);
    let input_a = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let service_b = Arc::clone(&service);
    let input_b = service
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    assert_eq!(input_a.generation(), fx.gen_a);
    assert_eq!(input_b.generation(), fx.gen_b);
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let barrier_a = Arc::clone(&barrier);
    let barrier_b = Arc::clone(&barrier);
    let raw_a = git_blob(&fx.repo, &fx.commit_a, TARGET);
    let raw_b = git_blob(&fx.repo, &fx.commit_b, TARGET);
    let (a_line, a_char, _, _, _) = shared_name_span(&raw_a);
    let (b_line, b_char, _, _, _) = shared_name_span(&raw_b);
    let task_a = tokio::spawn(async move {
        service_a
            .execute_prepared(input_a, move |searcher| {
                barrier_a.wait();
                xref_server::point_xref_json(searcher, TARGET, a_line, a_char + 1, None)
                    .map_err(error_from_xref)
            })
            .await
            .unwrap()
    });
    let task_b = tokio::spawn(async move {
        service_b
            .execute_prepared(input_b, move |searcher| {
                barrier_b.wait();
                xref_server::point_xref_json(searcher, TARGET, b_line, b_char + 1, None)
                    .map_err(error_from_xref)
            })
            .await
            .unwrap()
    });
    let releaser = tokio::task::spawn_blocking(move || barrier.wait());
    let (resp_a, resp_b) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(task_a, task_b)
    })
    .await
    .unwrap();
    releaser.await.unwrap();
    let response_a = resp_a.unwrap();
    let response_b = resp_b.unwrap();
    assert_eq!(response_a.snapshot_id(), fx.gen_a);
    assert_eq!(response_b.snapshot_id(), fx.gen_b);
    assert_eq!(response_a.value["snapshot_id"], fx.gen_a);
    assert_eq!(response_b.value["snapshot_id"], fx.gen_b);
    assert_eq!(response_a.value["targets"][0]["name"], "shared_name");
    assert_eq!(response_b.value["targets"][0]["name"], "shared_name");
    assert_eq!(
        response_a.value["targets"][0]["definition"]["start_line"].as_u64(),
        Some(a_line as u64)
    );
    assert_eq!(
        response_b.value["targets"][0]["definition"]["start_line"].as_u64(),
        Some(b_line as u64)
    );
    drop(response_a);
    drop(response_b);
    assert_eq!(service.admission_stats().in_flight_now, 0);
    assert_eq!(service.admission_stats().waiting_now, 0);
    assert_eq!(
        fs::read(fx.index.join("CURRENT")).unwrap(),
        fx.current_before
    );
}

#[tokio::test]
async fn bounded_queue_checkout_panic_holder_release_gc_plan_and_no_writes() {
    let fx = Fixture::new();
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(
            1,
            1,
            Duration::from_millis(200),
            FileHistoryPagesOptions::default(),
        ),
    )
    .unwrap();
    let default_a = service.initialize_default(&fx.gen_a).unwrap();
    let pinned_b = service.pin_generation(&fx.gen_b).unwrap();
    let switched = service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(switched.target_reused_resident);
    drop(default_a);
    drop(pinned_b);
    drop(switched);
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_b.as_str())
    );

    // Held single worker checkout blocks release and another request without
    // preemption or bypassing the per-generation connection cap.
    let prepared_a = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let checkout = prepared_a.acquire_checkout().unwrap();
    assert_eq!(prepared_a.available_connections(), 0);
    assert_eq!(checkout.available_connections(), 0);
    assert_eq!(checkout.generation(), fx.gen_a);
    assert_eq!(checkout.searcher().snapshot_id(), fx.gen_a);
    assert!(matches!(
        service.release_resident(&fx.gen_a),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::PoolStillReferenced { .. }
        ))
    ));
    let plan_checkout = diagnostic_plan(&fx.index, &[]).unwrap();
    assert_reader_lease_protected(&plan_checkout, &fx.gen_a);
    assert_reader_lease_protected(&plan_checkout, &fx.gen_b);
    let no_idle = service
        .file_window_json(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        no_idle,
        RetainedServiceError::NoIdleConnection { .. }
    ));
    assert_eq!(service.admission_stats().in_flight_now, 0);
    assert_eq!(service.admission_stats().available_permits, 1);
    drop(checkout);
    assert_eq!(prepared_a.available_connections(), 1);
    let after_checkout = assert_file_generation(
        &service,
        RequestGenerationSelector::Pinned(fx.gen_a.clone()),
        &fx,
        &fx.gen_a,
        &fx.commit_a,
    )
    .await;
    drop(after_checkout);

    // Bounded queue: one admitted worker held, one waiter queued, a third
    // request is rejected immediately as QueueSaturated; the waiter times out
    // as typed QueueTimeout instead of an unbounded wait.
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let service_hold = Arc::clone(&service);
    let hold_prepared = service
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    let hold_task = tokio::spawn(async move {
        service_hold
            .execute_prepared(hold_prepared, move |_searcher| {
                let _ = entered_tx.send(());
                release_rx.recv().expect("hold release signal");
                Ok(json!({"held": true}))
            })
            .await
            .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(10), entered_rx)
        .await
        .unwrap()
        .unwrap();

    let service_wait = Arc::clone(&service);
    let wait_prepared = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let wait_task = tokio::spawn(async move {
        service_wait
            .execute_prepared(wait_prepared, |searcher| {
                Ok(json!({"snapshot_id": searcher.snapshot_id()}))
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
            "waiter did not enter bounded queue: {:?}",
            status
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let saturated_prepared = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let saturated = service
        .execute_prepared(saturated_prepared, |_| Ok(json!({"should": "not run"})))
        .await
        .unwrap_err();
    assert!(matches!(
        saturated,
        RetainedServiceError::QueueSaturated {
            waiting: 1,
            max_queued: 1
        }
    ));
    assert_eq!(service.status().queue_saturated_rejections_total, 1);
    let timed_out = tokio::time::timeout(Duration::from_secs(5), wait_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(matches!(
        timed_out,
        RetainedServiceError::QueueTimeout { timeout_ms: 200 }
    ));
    assert_eq!(service.status().waiting_queued_requests, 0);
    assert_eq!(service.status().queue_saturated_rejections_total, 1);
    release_tx.send(()).unwrap();
    let held_response = hold_task.await.unwrap();
    assert_eq!(held_response.value["held"], true);
    drop(held_response);
    let stats = service.admission_stats();
    assert_eq!(stats.in_flight_now, 0);
    assert_eq!(stats.waiting_now, 0);
    assert_eq!(stats.executing_now, 0);
    assert_eq!(stats.available_permits, 1);
    assert!(stats.queue_timeouts_total >= 1);
    assert_eq!(service.status().queue_saturated_rejections_total, 1);

    // Panic during a request closure must still return the SQLite checkout,
    // release the admission permit and drop request ownership.
    let panic_result = service
        .execute_request(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            |_searcher| -> Result<Value, RetainedServiceError> {
                panic!("intentional retained service request panic");
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(
        panic_result,
        RetainedServiceError::ExecutionPanicked
    ));
    let stats = service.admission_stats();
    assert_eq!(stats.in_flight_now, 0);
    assert_eq!(stats.waiting_now, 0);
    assert_eq!(stats.executing_now, 0);
    assert_eq!(stats.available_permits, 1);
    assert_eq!(prepared_a.available_connections(), 1);
    assert!(matches!(
        service.release_resident(&fx.gen_a),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::PoolStillReferenced { .. }
        ))
    ));
    drop(prepared_a);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);

    // A real active history session holds the pool Arc but not a checkout.
    let open = service
        .open_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        )
        .await
        .unwrap();
    assert_eq!(open.snapshot_id(), fx.gen_a);
    assert_eq!(open.value.page.recorded_commit, fx.commit_a);
    assert_eq!(open.value.page.path, TARGET);
    let session_id = open.value.session_id.expect("A history has more pages");
    drop(open);
    assert_eq!(service.history_stats().active_sessions, 1);
    let session_checkout_probe = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    assert_eq!(session_checkout_probe.available_connections(), 1);
    let transient_checkout = session_checkout_probe.acquire_checkout().unwrap();
    assert_eq!(transient_checkout.available_connections(), 0);
    drop(transient_checkout);
    drop(session_checkout_probe);
    assert!(matches!(
        service.release_resident(&fx.gen_a),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::PoolStillReferenced { .. }
        ))
    ));
    let plan_session = diagnostic_plan(&fx.index, &[]).unwrap();
    assert_reader_lease_protected(&plan_session, &fx.gen_a);
    let held_response = service
        .file_window_json(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            None,
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        service.release_resident(&fx.gen_a),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::PoolStillReferenced { .. }
        ))
    ));
    drop(held_response);
    assert!(matches!(
        service.release_resident(&fx.gen_a),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::PoolStillReferenced { .. }
        ))
    ));

    // Explicit cancel is idempotent, removes the session ownership and makes
    // the real pool/lease releasable; C can then be explicitly loaded.
    assert!(service.cancel_history_session(session_id).unwrap());
    assert!(!service.cancel_history_session(session_id).unwrap());
    assert_eq!(service.history_stats().active_sessions, 0);
    assert!(matches!(
        service.continue_history_session(session_id).await,
        Err(RetainedServiceError::HistorySessionUnavailable { .. })
    ));
    assert!(service.release_resident(&fx.gen_a).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_b.as_str())
    );
    let c_loaded = service.pin_generation(&fx.gen_c).unwrap();
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    let c_file = assert_file_generation(
        &service,
        RequestGenerationSelector::Pinned(fx.gen_c.clone()),
        &fx,
        &fx.gen_c,
        &fx.commit_c,
    )
    .await;
    drop(c_file);
    let c_xref = assert_xref_generation(
        &service,
        RequestGenerationSelector::Pinned(fx.gen_c.clone()),
        &fx,
        &fx.gen_c,
        &fx.commit_c,
    )
    .await;
    drop(c_xref);
    drop(c_loaded);

    // C session owns the fixed C generation/recorded commit/path and can be
    // cancelled; releasing C does not affect default B.
    let c_open = service
        .open_history_session(
            RequestGenerationSelector::Pinned(fx.gen_c.clone()),
            TARGET,
            1,
        )
        .await
        .unwrap();
    assert_eq!(c_open.snapshot_id(), fx.gen_c);
    assert_eq!(c_open.value.page.recorded_commit, fx.commit_c);
    assert_eq!(c_open.value.page.path, TARGET);
    let c_session = c_open.value.session_id.unwrap();
    drop(c_open);
    assert!(service.cancel_history_session(c_session).unwrap());
    assert!(service.release_resident(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);

    // No CURRENT/manifest/pack/DB main file writes; only normal leases may
    // have changed during service activity.
    assert_eq!(
        fs::read(fx.index.join("CURRENT")).unwrap(),
        fx.current_before
    );
    assert_eq!(fingerprint_tree(&fx.index), fx.baseline_fingerprint);
}

#[tokio::test]
async fn history_session_capacity_ttl_explicit_cancel_barrier_and_raw_git_sequences() {
    let fx = Fixture::new();
    let clock = Arc::new(AtomicU64::new(0));
    let clock_for_options = Arc::clone(&clock);
    let now_ms: Arc<dyn Fn() -> u64 + Send + Sync> =
        Arc::new(move || clock_for_options.load(Ordering::SeqCst));
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(
            1,
            1,
            Duration::from_secs(5),
            FileHistoryPagesOptions {
                max_active_sessions: 1,
                idle_timeout_ms: 100,
                max_lifetime_ms: 160,
                page_size_default: 2,
                page_size_max: 4,
                now_ms: Some(now_ms),
                ..Default::default()
            },
        ),
    )
    .unwrap();
    let default_a = service.initialize_default(&fx.gen_a).unwrap();
    let pinned_b = service.pin_generation(&fx.gen_b).unwrap();
    drop(default_a);
    drop(pinned_b);

    let expected_a_history = fx.history_ids(&fx.commit_a);
    let expected_b_history = fx.history_ids(&fx.commit_b);
    fx.assert_history_oracle(&fx.commit_a, &expected_a_history);
    fx.assert_history_oracle(&fx.commit_b, &expected_b_history);
    assert_eq!(expected_a_history.len(), 5);
    assert_eq!(expected_b_history.len(), 6);
    let mut prelude_newest_first = fx.prelude_commits.clone();
    prelude_newest_first.reverse();
    assert_eq!(&expected_a_history[1..], &prelude_newest_first[..]);
    assert_eq!(
        &expected_b_history[0..2],
        &[fx.commit_b.clone(), fx.commit_a.clone()][..]
    );
    assert_eq!(&expected_b_history[2..], &prelude_newest_first[..]);
    assert_ne!(expected_a_history, expected_b_history);

    // Capacity counts pending initial reservations: hold the single worker,
    // start a queued default-A session open (it reserves a pending capacity
    // slot before waiting), verify a second open is bounded-rejected, switch
    // default A -> B while the owner is queued, then release and verify the
    // opened session/pages still belong to captured A.
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let service_hold = Arc::clone(&service);
    let hold_prepared = service
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    let hold_task = tokio::spawn(async move {
        service_hold
            .execute_prepared(hold_prepared, move |_searcher| {
                let _ = entered_tx.send(());
                release_rx.recv().expect("worker hold release");
                Ok(json!({"hold": true}))
            })
            .await
            .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(10), entered_rx)
        .await
        .unwrap()
        .unwrap();

    let service_open = Arc::clone(&service);
    let open_task = tokio::spawn(async move {
        service_open
            .open_history_session(RequestGenerationSelector::Default, TARGET, 2)
            .await
            .unwrap()
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let status = service.status();
        if status.history.pending_initial == 1 && status.waiting_queued_requests == 1 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "queued history open did not reserve pending capacity: {:?}",
            status
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let second_open = service
        .open_history_session(
            RequestGenerationSelector::Pinned(fx.gen_b.clone()),
            TARGET,
            2,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        second_open,
        RetainedServiceError::HistoryCapacityReached {
            max_active_sessions: 1
        }
    ));
    assert_eq!(service.history_stats().pending_initial, 1);
    assert_eq!(service.history_stats().active_sessions, 0);

    let switch = service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(switch.target_reused_resident);
    assert!(!switch.target_loaded_cold);
    drop(switch);
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_b.as_str())
    );
    release_tx.send(()).unwrap();
    let held = hold_task.await.unwrap();
    assert_eq!(held.value["hold"], true);
    drop(held);

    let first = open_task.await.unwrap();
    assert_eq!(first.snapshot_id(), fx.gen_a);
    assert_eq!(first.generation, fx.gen_a);
    assert_eq!(first.value.page.recorded_commit, fx.commit_a);
    assert_eq!(first.value.page.path, TARGET);
    let mut a_session = first.value.session_id.expect("A first page has next");
    assert_eq!(first.value.page.entries.len(), 2);
    assert_eq!(
        history_commit_ids(&first.value.page),
        expected_a_history[0..2].to_vec()
    );
    assert_eq!(first.available_connections(), 1);
    drop(first);
    assert_eq!(service.history_stats().active_sessions, 1);
    assert_eq!(service.history_stats().pending_initial, 0);

    let mut a_ids = expected_a_history[0..2].to_vec();
    let mut page_index = 1usize;
    loop {
        let next = service.continue_history_session(a_session).await.unwrap();
        assert_eq!(next.snapshot_id(), fx.gen_a);
        assert_eq!(next.generation, fx.gen_a);
        assert_eq!(next.value.page.recorded_commit, fx.commit_a);
        assert_eq!(next.value.page.path, TARGET);
        assert_eq!(next.value.page.page_size, 2);
        let ids = history_commit_ids(&next.value.page);
        a_ids.extend(ids.clone());
        page_index += 1;
        match next.value.session_id {
            Some(next_id) => {
                a_session = next_id;
                drop(next);
            }
            None => {
                drop(next);
                break;
            }
        }
    }
    assert_eq!(page_index, 3);
    assert_eq!(a_ids, expected_a_history);
    assert_eq!(service.history_stats().active_sessions, 0);

    // Default is B now: a new default session and an explicit B session both
    // serve B's own raw Git commit sequence; explicit A still serves A.
    let b_default_ids = collect_history_sequence(
        &service,
        RequestGenerationSelector::Default,
        2,
        &fx.gen_b,
        &fx.commit_b,
    )
    .await;
    assert_eq!(b_default_ids, expected_b_history);
    let b_pinned_ids = collect_history_sequence(
        &service,
        RequestGenerationSelector::Pinned(fx.gen_b.clone()),
        3,
        &fx.gen_b,
        &fx.commit_b,
    )
    .await;
    assert_eq!(b_pinned_ids, expected_b_history);
    let a_pinned_file = assert_file_generation(
        &service,
        RequestGenerationSelector::Pinned(fx.gen_a.clone()),
        &fx,
        &fx.gen_a,
        &fx.commit_a,
    )
    .await;
    drop(a_pinned_file);
    let b_default_file = assert_file_generation(
        &service,
        RequestGenerationSelector::Default,
        &fx,
        &fx.gen_b,
        &fx.commit_b,
    )
    .await;
    drop(b_default_file);

    // Active capacity bound and explicit cancel availability.
    let active = service
        .open_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        )
        .await
        .unwrap();
    let active_id = active.value.session_id.unwrap();
    drop(active);
    assert_eq!(service.history_stats().active_sessions, 1);
    let over_capacity = service
        .open_history_session(RequestGenerationSelector::Default, TARGET, 1)
        .await
        .unwrap_err();
    assert!(matches!(
        over_capacity,
        RetainedServiceError::HistoryCapacityReached {
            max_active_sessions: 1
        }
    ));
    assert!(service.cancel_history_session(active_id).unwrap());
    assert!(!service.cancel_history_session(active_id).unwrap());
    assert_eq!(service.history_stats().active_sessions, 0);
    assert!(matches!(
        service.continue_history_session(active_id).await,
        Err(RetainedServiceError::HistorySessionUnavailable { .. })
    ));

    // Reused real idle-TTL behavior via the existing FileHistoryPagesOptions
    // clock: a session expires when idle >= idle_timeout_ms and is removed.
    clock.store(500, Ordering::SeqCst);
    let idle_open = service
        .open_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        )
        .await
        .unwrap();
    let idle_id = idle_open.value.session_id.unwrap();
    let base_idle = idle_open.value.page.entries[0].commit.clone();
    assert_eq!(base_idle, fx.commit_a);
    drop(idle_open);
    assert_eq!(service.history_stats().active_sessions, 1);
    clock.store(620, Ordering::SeqCst); // idle 120ms >= 100ms, lifetime 120 < 160
    assert!(matches!(
        service.continue_history_session(idle_id).await,
        Err(RetainedServiceError::HistorySessionUnavailable { .. })
    ));
    assert_eq!(service.history_stats().active_sessions, 0);
    let max_resident_after_idle = service.history_stats();
    assert_eq!(max_resident_after_idle.idle_timeout_ms, 100);
    assert_eq!(max_resident_after_idle.max_lifetime_ms, 160);

    // Reused absolute max-lifetime behavior: refresh idle time on successful
    // pages, yet created_ms + max_lifetime_ms still expires the session.
    clock.store(1000, Ordering::SeqCst);
    let life_open = service
        .open_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        )
        .await
        .unwrap();
    let mut life_id = life_open.value.session_id.unwrap();
    assert_eq!(life_open.value.page.path, TARGET);
    drop(life_open);
    for tick in [1040u64, 1080, 1120] {
        clock.store(tick, Ordering::SeqCst);
        let page = service.continue_history_session(life_id).await.unwrap();
        assert_eq!(page.snapshot_id(), fx.gen_a);
        assert_eq!(page.value.page.recorded_commit, fx.commit_a);
        assert_eq!(page.value.page.path, TARGET);
        life_id = page.value.session_id.expect("session still has pages");
        drop(page);
    }
    assert_eq!(service.history_stats().active_sessions, 1);
    // Lifetime 180ms >= 160ms; idle since last refresh is only 60ms < 100ms.
    clock.store(1180, Ordering::SeqCst);
    assert!(matches!(
        service.continue_history_session(life_id).await,
        Err(RetainedServiceError::HistorySessionUnavailable { .. })
    ));
    assert_eq!(service.history_stats().active_sessions, 0);
    // Expired-session cleanup dropped the session's pool Arc: A is non-default
    // (default B) and now has no holder, so release returns its connections/lease.
    assert!(service.release_resident(&fx.gen_a).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);

    // No CURRENT/manifest/pack/DB main file writes from all request/session
    // operations; only normal reader lease files changed (excluded).
    assert_eq!(
        fs::read(fx.index.join("CURRENT")).unwrap(),
        fx.current_before
    );
    assert_eq!(fingerprint_tree(&fx.index), fx.baseline_fingerprint);
}
