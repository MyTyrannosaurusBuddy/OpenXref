//! Service-internal fixed-generation directory-history pagination session
//! ownership foundation tests (#242 / #34). Real Git A/B/C first-parent
//! history with merges, delete/recreate, literal paths, budgets, TTL/capacity,
//! admission/checkout cancellation and ownership release; no HTTP route or
//! token protocol is added by this foundation.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use xref_index::history::{
    open_directory_history_session_for_snapshot, DirectoryHistoryError, DirectoryHistoryPage,
    DirectoryHistorySessionOptions, HistoryError, HistoryIncompleteReason,
};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::{PoolRegistryError, RetainedPoolRegistryOptions};
use xref_server::{
    DirectoryHistoryPagesOptions, FileHistoryPagesOptions, RequestGenerationSelector,
    RetainedDirectoryHistoryPage, RetainedDirectoryHistorySessionId, RetainedResponse,
    RetainedService, RetainedServiceError, RetainedServiceOptions,
};

const TARGET: &str = "src/中文 空格+%2B目录";
const SIBLING: &str = "src/中文 空格+%2B目录_extra";
const TOP: &str = "topdir";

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

fn git_optional(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "retained-dir@example.com"]);
    git(root, &["config", "user.name", "Retained Directory Test"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    git(root, &["config", "core.precomposeunicode", "false"]);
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

fn build_generation(root: &Path, index: &Path) -> (String, serde_json::Value) {
    let report = build_index(&IndexOptions::new(root, index)).unwrap();
    assert!(!report.noop, "test fixture expects a published generation");
    let generation = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(
            index
                .join("generations")
                .join(&generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    (generation, manifest)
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
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with("-wal") || name.ends_with("-shm") {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            out.insert(
                rel,
                blake3::hash(&fs::read(&path).unwrap()).to_hex().to_string(),
            );
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn oracle_tree_oid(repo: &Path, commit: &str, path: &str) -> Option<String> {
    let spec = format!("{commit}:{path}");
    let oid = git_optional(repo, &["rev-parse", "--verify", &spec])?;
    let kind = git_optional(repo, &["cat-file", "-t", &oid])?;
    (kind == "tree").then_some(oid)
}

fn oracle_first_parent_hits(repo: &Path, anchor: &str, path: &str) -> Vec<String> {
    let sequence = git(repo, &["rev-list", "--first-parent", anchor]);
    let commits: Vec<&str> = sequence
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let mut hits = Vec::new();
    for (index, commit) in commits.iter().enumerate() {
        let current = oracle_tree_oid(repo, commit, path);
        let first_parent = if index + 1 < commits.len() {
            oracle_tree_oid(repo, commits[index + 1], path)
        } else {
            None
        };
        if current != first_parent {
            hits.push((*commit).to_string());
        }
    }
    hits
}

fn library_pages(
    repo: &Path,
    manifest: &serde_json::Value,
    path: &str,
    page_size: usize,
    options: DirectoryHistorySessionOptions,
) -> Vec<DirectoryHistoryPage> {
    let mut session =
        open_directory_history_session_for_snapshot(repo, manifest, path, options).unwrap();
    let mut pages = Vec::new();
    loop {
        let page = session.next_page(page_size).unwrap();
        let has_next = page.has_next;
        pages.push(page);
        if !has_next {
            break;
        }
    }
    pages
}

struct DirectoryFixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    index: PathBuf,
    gen_a: String,
    gen_b: String,
    gen_c: String,
    commit_a: String,
    manifest_a: serde_json::Value,
    manifest_b: serde_json::Value,
    manifest_c: serde_json::Value,
    current_before: Vec<u8>,
    index_baseline: BTreeMap<String, String>,
    repo_baseline: BTreeMap<String, String>,
}

impl DirectoryFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let index = tmp.path().join("index");
        init_repo(&repo);
        write(&repo, &format!("{TARGET}/deep/one.txt"), "v0\n");
        write(&repo, &format!("{SIBLING}/noise.txt"), "n0\n");
        write(&repo, &format!("{TOP}/r.txt"), "r0\n");
        write(&repo, "other.txt", "o0\n");
        let _c0 = commit_all(&repo, "root add literal dirs and topdir");
        for prelude in 1..=3 {
            write(
                &repo,
                &format!("{TARGET}/deep/one.txt"),
                &format!("prelude {prelude}\n"),
            );
            let _ = commit_all(&repo, &format!("prelude edit {prelude}"));
        }
        write(&repo, &format!("{TARGET}/deep/one.txt"), "v1\n");
        write(&repo, "other.txt", "o1\n");
        let commit_a = commit_all(&repo, "A edit target and unrelated");
        let (gen_a, manifest_a) = build_generation(&repo, &index);
        assert_eq!(manifest_a["source_revision"]["commit"], commit_a.as_str());

        std::thread::sleep(Duration::from_millis(15));
        write(&repo, &format!("{SIBLING}/noise.txt"), "n1\n");
        let _c2 = commit_all(&repo, "edit sibling prefix only");
        let main_branch = git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
        git(&repo, &["checkout", "-q", "-b", "feature_target"]);
        write(&repo, &format!("{TARGET}/feature.txt"), "feature\n");
        let _feature = commit_all(&repo, "side branch adds target file");
        git(&repo, &["checkout", "-q", &main_branch]);
        write(&repo, "other.txt", "o2\n");
        let _m0 = commit_all(&repo, "main edits other before merge");
        git(
            &repo,
            &[
                "merge",
                "--no-ff",
                "-q",
                "feature_target",
                "-m",
                "merge target change",
            ],
        );
        write(&repo, &format!("{TOP}/r.txt"), "r1\n");
        let commit_b = commit_all(&repo, "B merge target plus root dir edit");
        let (gen_b, manifest_b) = build_generation(&repo, &index);
        assert_eq!(manifest_b["source_revision"]["commit"], commit_b.as_str());
        assert_ne!(gen_a, gen_b);

        std::thread::sleep(Duration::from_millis(15));
        git(&repo, &["rm", "-r", "-q", "--", TARGET]);
        let _deleted = commit_all(&repo, "delete target directory");
        write(&repo, &format!("{TARGET}/new.txt"), "new\n");
        let _recreated = commit_all(&repo, "recreate target directory");
        write(&repo, "other.txt", "o3\n");
        write(&repo, &format!("{TOP}/r.txt"), "r2\n");
        let commit_c = commit_all(&repo, "C recreate target and edit unrelated/root");
        let (gen_c, manifest_c) = build_generation(&repo, &index);
        assert_eq!(manifest_c["source_revision"]["commit"], commit_c.as_str());
        assert_ne!(gen_b, gen_c);

        // Live HEAD D after pinned C generation, then dirty/untracked content:
        // fixed generation sessions must never observe live HEAD/worktree.
        write(&repo, &format!("{TARGET}/live_d.txt"), "live D content\n");
        let live_head = commit_all(&repo, "D live HEAD after pinned C");
        assert_ne!(live_head, commit_c);
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), live_head);
        write(&repo, &format!("{TARGET}/dirty.txt"), "dirty\n");
        write(&repo, "untracked.txt", "untracked\n");
        assert_ne!(git(&repo, &["status", "--porcelain"]), "");

        let current_before = fs::read(index.join("CURRENT")).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&current_before).trim(),
            gen_c.as_str()
        );
        let index_baseline = fingerprint_tree(&index);
        let repo_baseline = fingerprint_tree(&repo);
        Self {
            _tmp: tmp,
            repo,
            index,
            gen_a,
            gen_b,
            gen_c,
            commit_a,
            manifest_a,
            manifest_b,
            manifest_c,
            current_before,
            index_baseline,
            repo_baseline,
        }
    }

    fn assert_readonly_unchanged(&self) {
        assert_eq!(
            fs::read(self.index.join("CURRENT")).unwrap(),
            self.current_before
        );
        assert_eq!(fingerprint_tree(&self.index), self.index_baseline);
        assert_eq!(fingerprint_tree(&self.repo), self.repo_baseline);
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

fn directory_error(error: RetainedServiceError) -> DirectoryHistoryError {
    match error {
        RetainedServiceError::DirectoryHistory(boxed) => *boxed,
        other => panic!("expected DirectoryHistory error, got {other:?}"),
    }
}

fn entry_commits(page: &DirectoryHistoryPage) -> Vec<String> {
    page.entries
        .iter()
        .map(|entry| entry.commit.clone())
        .collect()
}

async fn collect_directory_pages(
    service: &Arc<RetainedService>,
    selector: RequestGenerationSelector,
    path: &str,
    page_size: usize,
) -> Vec<DirectoryHistoryPage> {
    let first = service
        .open_directory_history_session(selector, path, page_size)
        .await
        .unwrap();
    let mut pages = vec![first.value.page.clone()];
    let mut session_id = first.value.session_id;
    let generation = first.generation.clone();
    drop(first);
    while let Some(id) = session_id {
        let response = service
            .continue_directory_history_session(id)
            .await
            .unwrap();
        assert_eq!(response.generation, generation);
        pages.push(response.value.page.clone());
        session_id = response.value.session_id;
        drop(response);
    }
    pages
}

async fn wait_admission_idle(service: &Arc<RetainedService>) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let admission = service.admission_stats();
        if admission.in_flight_now == 0
            && admission.executing_now == 0
            && admission.waiting_now == 0
            && admission.available_permits == service.max_concurrent_requests()
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "admission not idle: {admission:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn wait_directory_cleanup(service: &Arc<RetainedService>) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let admission = service.admission_stats();
        let directory = service.directory_history_stats();
        if admission.in_flight_now == 0
            && admission.executing_now == 0
            && admission.waiting_now == 0
            && admission.available_permits == service.max_concurrent_requests()
            && directory.active_sessions == 0
            && directory.pending_initial == 0
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "directory cleanup did not complete: admission={admission:?} directory={directory:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn release_when_unreferenced(service: &Arc<RetainedService>, generation: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match service.release_resident(generation) {
            Ok(released) => return released,
            Err(RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced {
                ..
            })) => {
                assert!(Instant::now() < deadline);
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Err(error) => panic!("release_resident({generation}) failed: {error:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_directory_history_real_git_oracle_merge_literals_root_sequences_and_ownership() {
    let fx = DirectoryFixture::new();
    let service = RetainedService::new_with_directory_history_options(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, 8, Duration::from_secs(2)),
        DirectoryHistoryPagesOptions::default(),
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_b).unwrap());
    drop(service.pin_generation(&fx.gen_a).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);

    // Open A explicitly pinned with page_size=1; default B is captured only if
    // Default is requested (this open never resolves default/CURRENT).
    let first: RetainedResponse<RetainedDirectoryHistoryPage> = service
        .open_directory_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        )
        .await
        .unwrap();
    assert_eq!(first.generation, fx.gen_a);
    assert_eq!(first.snapshot_id, fx.gen_a);
    assert_eq!(first.value.page.path, TARGET);
    assert_eq!(
        first.value.page.recorded_commit,
        fx.manifest_a["source_revision"]["commit"].as_str().unwrap()
    );
    assert_eq!(first.value.page.page_size, 1);
    assert_eq!(first.value.page.entries.len(), 1);
    assert_eq!(first.value.page.max_commits_scanned, 256);
    assert_eq!(first.value.page.max_output_bytes, 262_144);
    let session_id = first.value.session_id.expect("non-terminal first page");
    assert_eq!(session_id.get(), 1);
    assert_eq!(service.directory_history_stats().active_sessions, 1);
    assert_eq!(service.directory_history_stats().pending_initial, 0);
    // Active session is a non-default generation pool reference: release must
    // fail closed PoolStillReferenced (not just registry residency).
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    assert!(matches!(
        service.release_resident(&fx.gen_b).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::CannotReleaseDefault { .. })
    ));
    // Cap 2 is full (default B + pinned A): C pin must fail.
    assert!(matches!(
        service.pin_generation(&fx.gen_c).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::CapacityExceeded { .. })
    ));
    let mut pages = vec![first.value.page.clone()];
    drop(first);

    // B remains independently readable while A session is active.
    let b_read = service
        .file_window_json(
            RequestGenerationSelector::Pinned(fx.gen_b.clone()),
            "other.txt",
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(b_read.generation, fx.gen_b);
    assert_eq!(b_read.value["snapshot_id"], fx.gen_b);
    drop(b_read);

    // Deterministic default switch B->A, release non-default B, pin C, switch
    // default A->C: A becomes non-default while its session is still active.
    drop(service.switch_default(&fx.gen_b, &fx.gen_a).unwrap());
    assert!(lease_count(&fx.index, &fx.gen_b) >= 1);
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_a.as_str())
    );
    assert!(service.release_resident(&fx.gen_b).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 0);
    drop(service.pin_generation(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    drop(service.switch_default(&fx.gen_a, &fx.gen_c).unwrap());
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_c.as_str())
    );
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));

    // Continue A exclusively from captured session; default C and dirty/HEAD do
    // not affect A's captured commit/generation/path/page_size.
    let mut current = Some(session_id);
    while let Some(id) = current {
        let response = service
            .continue_directory_history_session(id)
            .await
            .unwrap();
        assert_eq!(response.generation, fx.gen_a);
        assert_eq!(response.snapshot_id, fx.gen_a);
        assert_eq!(response.value.page.path, TARGET);
        assert_eq!(
            response.value.page.recorded_commit,
            fx.manifest_a["source_revision"]["commit"].as_str().unwrap()
        );
        assert_eq!(response.value.page.page_size, 1);
        assert!(response.value.page.entries.len() <= 1);
        pages.push(response.value.page.clone());
        current = response.value.session_id;
        drop(response);
    }
    // Exact #95 library page sequence/fields/budgets and independent Git oracle.
    let library_a = library_pages(
        &fx.repo,
        &fx.manifest_a,
        TARGET,
        1,
        DirectoryHistorySessionOptions::default(),
    );
    assert_eq!(pages, library_a);
    let all_commits: Vec<String> = pages.iter().flat_map(entry_commits).collect();
    assert_eq!(
        all_commits,
        oracle_first_parent_hits(
            &fx.repo,
            fx.manifest_a["source_revision"]["commit"].as_str().unwrap(),
            TARGET
        )
    );
    assert!(
        all_commits.len() >= 2,
        "merge/delete/recreate must yield pages"
    );
    let last = pages.last().unwrap();
    assert!(last.range_exhausted);
    assert!(!last.has_next);
    assert!(last.complete);
    assert!(!last.truncated);
    assert_eq!(
        last.recorded_commit,
        fx.manifest_a["source_revision"]["commit"]
    );
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert!(service
        .continue_directory_history_session(session_id)
        .await
        .is_err());
    // Terminal session released its A pool ownership: A non-default is now
    // releasable and a later request can read it again only by explicit pin.
    assert!(release_when_unreferenced(&service, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);

    // Root-level directory TOP with page_size 2: complete oracle parity.
    let top_pages = collect_directory_pages(
        &service,
        RequestGenerationSelector::Pinned(fx.gen_c.clone()),
        TOP,
        2,
    )
    .await;
    let library_top = library_pages(
        &fx.repo,
        &fx.manifest_c,
        TOP,
        2,
        DirectoryHistorySessionOptions::default(),
    );
    assert_eq!(top_pages, library_top);
    let top_commits: Vec<String> = top_pages.iter().flat_map(entry_commits).collect();
    assert_eq!(
        top_commits,
        oracle_first_parent_hits(
            &fx.repo,
            fx.manifest_c["source_revision"]["commit"].as_str().unwrap(),
            TOP
        )
    );
    assert_eq!(top_pages[0].path, TOP);
    wait_directory_cleanup(&service).await;
    // Release default C by pinning B and transferring default, then drop.
    drop(service.pin_generation(&fx.gen_b).unwrap());
    drop(service.switch_default(&fx.gen_c, &fx.gen_b).unwrap());
    assert!(release_when_unreferenced(&service, &fx.gen_c).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    drop(service);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 0);
    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_directory_history_budgets_caps_shallow_page_errors_and_readonly() {
    let fx = DirectoryFixture::new();

    // Effective DirectoryHistoryPagesOptions rules: custom page size/scan cap
    // are strict bounded options and reflected by stats; invalid page sizes
    // fail before any admission/reservation/session mutation.
    let scan_service = RetainedService::new_with_directory_history_options(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, 4, Duration::from_secs(2)),
        DirectoryHistoryPagesOptions {
            max_active_sessions: 2,
            idle_timeout_ms: 1_000,
            max_lifetime_ms: 5_000,
            page_size_default: 1,
            page_size_max: 2,
            max_commits_scanned: 2,
            max_output_bytes: 262_144,
            now_ms: None,
        },
    )
    .unwrap();
    drop(scan_service.initialize_default(&fx.gen_a).unwrap());
    let stats = scan_service.directory_history_stats();
    assert_eq!(stats.max_active_sessions, 2);
    assert_eq!(stats.page_size_default, 1);
    assert_eq!(stats.page_size_max, 2);
    assert_eq!(stats.max_commits_scanned, 2);
    assert_eq!(stats.max_output_bytes, 262_144);
    for bad_size in [0usize, 3] {
        let before = scan_service.admission_stats();
        let err = scan_service
            .open_directory_history_session(
                RequestGenerationSelector::Pinned(fx.gen_a.clone()),
                TARGET,
                bad_size,
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            RetainedServiceError::InvalidDirectoryHistoryPageSize { page_size, max: 2 }
                if page_size == bad_size
        ));
        assert_eq!(scan_service.admission_stats(), before);
        assert_eq!(scan_service.directory_history_stats().active_sessions, 0);
        assert_eq!(scan_service.directory_history_stats().pending_initial, 0);
        assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    }

    // Scan-cap partial sequence matches #95 exact pages and independent Git
    // oracle prefix; terminal flags reason commit_scan_limit_reached.
    let scan_options = DirectoryHistorySessionOptions {
        max_commits_scanned: 2,
        max_output_bytes: 262_144,
    };
    let scan_library = library_pages(&fx.repo, &fx.manifest_a, TARGET, 1, scan_options);
    let scan_pages = collect_directory_pages(
        &scan_service,
        RequestGenerationSelector::Pinned(fx.gen_a.clone()),
        TARGET,
        1,
    )
    .await;
    assert_eq!(scan_pages, scan_library);
    let scan_last = scan_pages.last().unwrap();
    assert!(scan_last.truncated);
    assert!(!scan_last.complete);
    assert!(!scan_last.range_exhausted);
    assert!(scan_last
        .incomplete_reasons
        .contains(&HistoryIncompleteReason::CommitScanLimitReached));
    let scan_commits: Vec<String> = scan_pages.iter().flat_map(entry_commits).collect();
    let full_oracle = oracle_first_parent_hits(
        &fx.repo,
        fx.manifest_a["source_revision"]["commit"].as_str().unwrap(),
        TARGET,
    );
    assert!(scan_commits.len() < full_oracle.len());
    assert_eq!(scan_commits, full_oracle[..scan_commits.len()]);
    assert_eq!(scan_service.directory_history_stats().active_sessions, 0);
    drop(scan_service);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);

    // Output cap partial (max_output_bytes=1): exact #95 parity, empty entry
    // list on the blocked page, explicit output_byte_limit_reached reason.
    let out_service = RetainedService::new_with_directory_history_options(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, 4, Duration::from_secs(2)),
        DirectoryHistoryPagesOptions {
            max_active_sessions: 2,
            max_commits_scanned: 256,
            max_output_bytes: 1,
            ..Default::default()
        },
    )
    .unwrap();
    drop(out_service.initialize_default(&fx.gen_a).unwrap());
    let out_options = DirectoryHistorySessionOptions {
        max_commits_scanned: 256,
        max_output_bytes: 1,
    };
    let out_library = library_pages(&fx.repo, &fx.manifest_a, TARGET, 1, out_options);
    let out_pages = collect_directory_pages(
        &out_service,
        RequestGenerationSelector::Pinned(fx.gen_a.clone()),
        TARGET,
        1,
    )
    .await;
    assert_eq!(out_pages, out_library);
    let out_last = out_pages.last().unwrap();
    assert!(out_last.entries.is_empty());
    assert!(out_last.truncated);
    assert!(!out_last.complete);
    assert!(out_last
        .incomplete_reasons
        .contains(&HistoryIncompleteReason::OutputByteLimitReached));
    assert!(!out_last.has_next);
    assert_eq!(out_service.directory_history_stats().active_sessions, 0);
    drop(out_service);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);

    // Path validation, file/missing-directory errors, non-Git root error:
    // typed directory errors, no session/publication or admission leak.
    let path_service = RetainedService::new_with_directory_history_options(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, 4, Duration::from_secs(2)),
        DirectoryHistoryPagesOptions::default(),
    )
    .unwrap();
    drop(path_service.initialize_default(&fx.gen_a).unwrap());
    let before_path = path_service.admission_stats();
    for bad_path in [
        "",
        "/abs",
        "src//x",
        "src/./x",
        "src/../x",
        "src/a\\b",
        "src/a\u{0007}",
        &format!("{}/x", "a".repeat(4097)),
    ] {
        let err = path_service
            .open_directory_history_session(
                RequestGenerationSelector::Pinned(fx.gen_a.clone()),
                bad_path,
                1,
            )
            .await
            .unwrap_err();
        let directory_err = directory_error(err);
        assert!(
            matches!(
                directory_err,
                DirectoryHistoryError::History(HistoryError::InvalidPath { .. })
            ),
            "{bad_path:?}: {directory_err:?}"
        );
    }
    let file_path = format!("{TARGET}/deep/one.txt");
    for missing_dir in [" ".to_string(), file_path, "src/never-existed".to_string()] {
        let err = path_service
            .open_directory_history_session(
                RequestGenerationSelector::Pinned(fx.gen_a.clone()),
                &missing_dir,
                1,
            )
            .await
            .unwrap_err();
        assert!(matches!(
            directory_error(err),
            DirectoryHistoryError::DirectoryUnavailable { .. }
        ));
    }
    assert_eq!(path_service.admission_stats().in_flight_now, 0);
    assert_eq!(path_service.admission_stats().waiting_now, 0);
    assert_eq!(path_service.admission_stats().executing_now, 0);
    assert_eq!(path_service.directory_history_stats().active_sessions, 0);
    assert_eq!(path_service.directory_history_stats().pending_initial, 0);
    assert!(
        path_service.admission_stats().executions_started_total
            > before_path.executions_started_total,
        "real library validation/errors ran through the bounded worker"
    );
    assert!(path_service.admission_stats().executions_errored_total >= 11);

    let other_root = tempfile::tempdir().unwrap();
    let non_git_service = RetainedService::new_with_directory_history_options(
        &fx.index,
        other_root.path(),
        service_options(2, 1, 1, 4, Duration::from_secs(2)),
        DirectoryHistoryPagesOptions::default(),
    )
    .unwrap();
    drop(non_git_service.initialize_default(&fx.gen_a).unwrap());
    let err = non_git_service
        .open_directory_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        directory_error(err),
        DirectoryHistoryError::History(HistoryError::NotGitRepository { .. })
    ));
    assert_eq!(non_git_service.directory_history_stats().active_sessions, 0);
    assert_eq!(non_git_service.directory_history_stats().pending_initial, 0);
    drop(non_git_service);
    drop(path_service);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);

    // Dirty and plain-directory snapshot provenance errors preserve typed
    // snapshot_revision_unavailable mapping and release reservations.
    let tmp = tempfile::tempdir().unwrap();
    let dirty_repo = tmp.path().join("dirty-repo");
    let dirty_index = tmp.path().join("dirty-index");
    init_repo(&dirty_repo);
    write(&dirty_repo, "src/area/file.txt", "v0\n");
    let _dirty_commit = commit_all(&dirty_repo, "clean base");
    write(&dirty_repo, "src/area/file.txt", "dirty worktree\n");
    let (dirty_gen, dirty_manifest) = build_generation(&dirty_repo, &dirty_index);
    assert_eq!(dirty_manifest["source_revision"]["status"], "dirty");
    let dirty_service = RetainedService::new_with_directory_history_options(
        &dirty_index,
        &dirty_repo,
        service_options(1, 1, 1, 2, Duration::from_secs(2)),
        DirectoryHistoryPagesOptions::default(),
    )
    .unwrap();
    drop(dirty_service.initialize_default(&dirty_gen).unwrap());
    let err = dirty_service
        .open_directory_history_session(
            RequestGenerationSelector::Pinned(dirty_gen.clone()),
            "src/area",
            1,
        )
        .await
        .unwrap_err();
    match directory_error(err) {
        DirectoryHistoryError::History(HistoryError::SnapshotRevisionUnavailable {
            status,
            ..
        }) => assert_eq!(status, "dirty"),
        other => panic!("unexpected dirty error: {other:?}"),
    }
    assert_eq!(dirty_service.directory_history_stats().active_sessions, 0);
    assert_eq!(dirty_service.directory_history_stats().pending_initial, 0);
    drop(dirty_service);

    let plain_repo = tmp.path().join("plain-repo");
    let plain_index = tmp.path().join("plain-index");
    write(&plain_repo, "src/area/file.txt", "plain\n");
    let (plain_gen, plain_manifest) = build_generation(&plain_repo, &plain_index);
    assert_eq!(plain_manifest["source_revision"]["kind"], "directory");
    let plain_service = RetainedService::new_with_directory_history_options(
        &plain_index,
        &plain_repo,
        service_options(1, 1, 1, 2, Duration::from_secs(2)),
        DirectoryHistoryPagesOptions::default(),
    )
    .unwrap();
    drop(plain_service.initialize_default(&plain_gen).unwrap());
    let err = plain_service
        .open_directory_history_session(
            RequestGenerationSelector::Pinned(plain_gen.clone()),
            "src/area",
            1,
        )
        .await
        .unwrap_err();
    match directory_error(err) {
        DirectoryHistoryError::History(HistoryError::SnapshotRevisionUnavailable {
            kind, ..
        }) => assert_eq!(kind, "directory"),
        other => panic!("unexpected plain error: {other:?}"),
    }
    assert_eq!(plain_service.directory_history_stats().active_sessions, 0);
    drop(plain_service);

    // Real shallow repository: explicit partial shallow_repository, never fake
    // complete; combined scan cap keeps both reasons in fixed order.
    let shallow_repo = tmp.path().join("shallow-repo");
    let shallow_index = tmp.path().join("shallow-index");
    init_repo(&shallow_repo);
    write(&shallow_repo, "src/area/file.txt", "v0\n");
    let _s1 = commit_all(&shallow_repo, "s1 root");
    write(&shallow_repo, "src/area/file.txt", "v1\n");
    let boundary = commit_all(&shallow_repo, "s2 boundary");
    write(&shallow_repo, "other.txt", "other\n");
    let _s3 = commit_all(&shallow_repo, "s3 unrelated");
    write(&shallow_repo, "src/area/file.txt", "v2\n");
    let _s4 = commit_all(&shallow_repo, "s4 edit area");
    fs::write(
        shallow_repo.join(".git").join("shallow"),
        format!("{boundary}\n"),
    )
    .unwrap();
    assert_eq!(
        git(&shallow_repo, &["rev-parse", "--is-shallow-repository"]),
        "true"
    );
    let (shallow_gen, shallow_manifest) = build_generation(&shallow_repo, &shallow_index);
    let shallow_service = RetainedService::new_with_directory_history_options(
        &shallow_index,
        &shallow_repo,
        service_options(1, 1, 1, 2, Duration::from_secs(2)),
        DirectoryHistoryPagesOptions::default(),
    )
    .unwrap();
    drop(shallow_service.initialize_default(&shallow_gen).unwrap());
    let shallow_library = library_pages(
        &shallow_repo,
        &shallow_manifest,
        "src/area",
        1,
        DirectoryHistorySessionOptions::default(),
    );
    let shallow_pages = collect_directory_pages(
        &shallow_service,
        RequestGenerationSelector::Pinned(shallow_gen.clone()),
        "src/area",
        1,
    )
    .await;
    assert_eq!(shallow_pages, shallow_library);
    let shallow_last = shallow_pages.last().unwrap();
    assert!(shallow_last.shallow);
    assert!(!shallow_last.complete);
    assert!(!shallow_last.truncated);
    assert_eq!(
        shallow_last.incomplete_reasons,
        vec![HistoryIncompleteReason::ShallowRepository]
    );
    drop(shallow_service);
    let shallow_scan_service = RetainedService::new_with_directory_history_options(
        &shallow_index,
        &shallow_repo,
        service_options(1, 1, 1, 2, Duration::from_secs(2)),
        DirectoryHistoryPagesOptions {
            max_commits_scanned: 1,
            ..Default::default()
        },
    )
    .unwrap();
    drop(
        shallow_scan_service
            .initialize_default(&shallow_gen)
            .unwrap(),
    );
    let combined_options = DirectoryHistorySessionOptions {
        max_commits_scanned: 1,
        max_output_bytes: 262_144,
    };
    let combined_library = library_pages(
        &shallow_repo,
        &shallow_manifest,
        "src/area",
        1,
        combined_options,
    );
    let combined_pages = collect_directory_pages(
        &shallow_scan_service,
        RequestGenerationSelector::Pinned(shallow_gen.clone()),
        "src/area",
        1,
    )
    .await;
    assert_eq!(combined_pages, combined_library);
    assert_eq!(
        combined_pages.last().unwrap().incomplete_reasons,
        vec![
            HistoryIncompleteReason::CommitScanLimitReached,
            HistoryIncompleteReason::ShallowRepository,
        ]
    );
    drop(shallow_scan_service);

    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_directory_history_capacity_ttl_foreign_quota_and_service_drop() {
    let fx = DirectoryFixture::new();
    let clock = Arc::new(AtomicU64::new(0));
    let clock_for_options = Arc::clone(&clock);
    let now_ms: Arc<dyn Fn() -> u64 + Send + Sync> =
        Arc::new(move || clock_for_options.load(Ordering::SeqCst));
    let directory_options = DirectoryHistoryPagesOptions {
        max_active_sessions: 1,
        idle_timeout_ms: 100,
        max_lifetime_ms: 160,
        page_size_default: 2,
        page_size_max: 4,
        max_commits_scanned: 256,
        max_output_bytes: 262_144,
        now_ms: Some(now_ms),
    };
    let service = RetainedService::new_with_directory_history_options(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, 4, Duration::from_secs(2)),
        directory_options,
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_b).unwrap());
    drop(service.pin_generation(&fx.gen_a).unwrap());
    let stats = service.directory_history_stats();
    assert_eq!(stats.max_active_sessions, 1);
    assert_eq!(stats.idle_timeout_ms, 100);
    assert_eq!(stats.max_lifetime_ms, 160);
    assert_eq!(stats.page_size_default, 2);
    assert_eq!(stats.page_size_max, 4);
    assert_eq!(service.history_stats().max_active_sessions, 32);
    let loads_before = service.registry_status().load_attempts_total;
    assert!(matches!(
        service
            .open_directory_history_session(
                RequestGenerationSelector::Pinned("missing-generation".to_string()),
                TARGET,
                1,
            )
            .await
            .unwrap_err(),
        RetainedServiceError::PinNotResident { generation } if generation == "missing-generation"
    ));
    assert_eq!(service.registry_status().load_attempts_total, loads_before);
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert_eq!(service.directory_history_stats().pending_initial, 0);

    let opened = service
        .open_directory_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            2,
        )
        .await
        .unwrap();
    let id_a: RetainedDirectoryHistorySessionId = opened
        .value
        .session_id
        .expect("non-terminal directory page");
    assert_eq!(opened.value.page.entries.len(), 2);
    assert_eq!(opened.generation, fx.gen_a);
    drop(opened);
    assert_eq!(service.directory_history_stats().active_sessions, 1);
    assert_eq!(service.directory_history_stats().pending_initial, 0);
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);

    // Separate file/directory quotas: full directory quota does not block a
    // real single-file history session on the same service, while the file
    // quota remains independently bounded (and existing semantics unchanged).
    let file_open = service
        .open_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            "other.txt",
            1,
        )
        .await
        .unwrap();
    let file_id: xref_server::RetainedHistorySessionId =
        file_open.value.session_id.expect("non-terminal file page");
    let file_first_commits: Vec<String> = file_open
        .value
        .page
        .entries
        .iter()
        .map(|entry| entry.commit.clone())
        .collect();
    drop(file_open);
    assert_eq!(service.history_stats().active_sessions, 1);
    assert_eq!(service.directory_history_stats().active_sessions, 1);
    assert!(matches!(
        service
            .open_directory_history_session(
                RequestGenerationSelector::Pinned(fx.gen_b.clone()),
                TARGET,
                1
            )
            .await
            .unwrap_err(),
        RetainedServiceError::DirectoryHistoryCapacityReached {
            max_active_sessions: 1
        }
    ));
    let file_second = service.continue_history_session(file_id).await.unwrap();
    assert!(file_second.value.session_id.is_none());
    let mut file_all = file_first_commits;
    file_all.extend(
        file_second
            .value
            .page
            .entries
            .iter()
            .map(|entry| entry.commit.clone()),
    );
    let mut expected_file = git(
        &fx.repo,
        &[
            "log",
            "--format=%H",
            fx.commit_a.as_str(),
            "--",
            "other.txt",
        ],
    )
    .lines()
    .map(str::to_string)
    .collect::<Vec<_>>();
    assert_eq!(file_all, expected_file);
    expected_file.clear();
    drop(file_second);
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.directory_history_stats().active_sessions, 1);

    // Foreign service handle: same local serial 1 on another service still
    // fails typed ForeignDirectoryHistorySession for continue/cancel and never
    // touches either service's live session.
    let service_b = RetainedService::new_with_directory_history_options(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, 4, Duration::from_secs(2)),
        DirectoryHistoryPagesOptions::default(),
    )
    .unwrap();
    drop(service_b.initialize_default(&fx.gen_a).unwrap());
    let opened_b = service_b
        .open_directory_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        )
        .await
        .unwrap();
    let id_b = opened_b.value.session_id.unwrap();
    drop(opened_b);
    assert_eq!(id_a.get(), 1);
    assert_eq!(file_id.get(), 1);
    assert_eq!(id_b.get(), 1);
    assert_ne!(id_a, id_b);
    assert!(matches!(
        service.continue_directory_history_session(id_b).await.unwrap_err(),
        RetainedServiceError::ForeignDirectoryHistorySession { session_id } if session_id == id_b
    ));
    assert!(matches!(
        service.cancel_directory_history_session(id_b).unwrap_err(),
        RetainedServiceError::ForeignDirectoryHistorySession { session_id } if session_id == id_b
    ));
    assert_eq!(service.directory_history_stats().active_sessions, 1);
    assert_eq!(service_b.directory_history_stats().active_sessions, 1);
    assert!(service_b.cancel_directory_history_session(id_b).unwrap());
    assert_eq!(service_b.directory_history_stats().active_sessions, 0);
    drop(service_b);
    assert_eq!(service.directory_history_stats().active_sessions, 1);

    // Explicit cancel is idempotent, makes continue Unavailable and releases
    // session-owned non-default A pool/lease so capacity can accept C.
    assert!(service.cancel_directory_history_session(id_a).unwrap());
    assert!(!service.cancel_directory_history_session(id_a).unwrap());
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert!(matches!(
        service.continue_directory_history_session(id_a).await,
        Err(RetainedServiceError::DirectoryHistorySessionUnavailable { session_id })
            if session_id == id_a
    ));
    assert!(release_when_unreferenced(&service, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    let c_loaded = service.pin_generation(&fx.gen_c).unwrap();
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    drop(c_loaded);
    assert!(service.release_resident(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);

    // Queued open reserves the single directory capacity slot before admission;
    // a second open fails typed capacity-reached, and dropping the queued
    // future releases the pending reservation without publishing a session.
    let pinned_a = service.pin_generation(&fx.gen_a).unwrap();
    drop(pinned_a);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    let prepared_hold = service
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let service_hold = Arc::clone(&service);
    let hold_task = tokio::spawn(async move {
        service_hold
            .execute_prepared(prepared_hold, move |_searcher| {
                let _ = entered_tx.send(());
                release_rx.recv().expect("worker hold release");
                Ok(serde_json::json!({"held": true}))
            })
            .await
            .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(10), entered_rx)
        .await
        .unwrap()
        .unwrap();
    let service_queued = Arc::clone(&service);
    let gen_a_queued = fx.gen_a.clone();
    let queued = tokio::spawn(async move {
        service_queued
            .open_directory_history_session(
                RequestGenerationSelector::Pinned(gen_a_queued),
                TARGET,
                1,
            )
            .await
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if service.directory_history_stats().pending_initial == 1
            && service.status().waiting_queued_requests == 1
        {
            break;
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert!(matches!(
        service
            .open_directory_history_session(
                RequestGenerationSelector::Pinned(fx.gen_a.clone()),
                TARGET,
                1
            )
            .await
            .unwrap_err(),
        RetainedServiceError::DirectoryHistoryCapacityReached {
            max_active_sessions: 1
        }
    ));
    assert_eq!(service.directory_history_stats().pending_initial, 1);
    queued.abort();
    assert!(queued.await.unwrap_err().is_cancelled());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if service.directory_history_stats().pending_initial == 0
            && service.status().waiting_queued_requests == 0
        {
            break;
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    release_tx.send(()).unwrap();
    let held = hold_task.await.unwrap();
    drop(held);
    wait_directory_cleanup(&service).await;
    assert_eq!(service.directory_history_stats().pending_initial, 0);
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert!(release_when_unreferenced(&service, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);

    // Idle TTL expiry via injected clock: idle >=100ms expires/removes session
    // and releases its captured A pool/lease.
    let pinned_a = service.pin_generation(&fx.gen_a).unwrap();
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    drop(pinned_a);
    clock.store(500, Ordering::SeqCst);
    let idle_open = service
        .open_directory_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        )
        .await
        .unwrap();
    let idle_id = idle_open.value.session_id.unwrap();
    drop(idle_open);
    assert_eq!(service.directory_history_stats().active_sessions, 1);
    clock.store(620, Ordering::SeqCst);
    assert!(matches!(
        service.continue_directory_history_session(idle_id).await,
        Err(RetainedServiceError::DirectoryHistorySessionUnavailable { .. })
    ));
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert!(release_when_unreferenced(&service, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);

    // Max lifetime expiry despite idle refresh on successful continuation.
    let pinned_a = service.pin_generation(&fx.gen_a).unwrap();
    drop(pinned_a);
    clock.store(1000, Ordering::SeqCst);
    let life_open = service
        .open_directory_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        )
        .await
        .unwrap();
    let mut life_id = life_open.value.session_id.unwrap();
    assert_eq!(life_open.value.page.entries.len(), 1);
    drop(life_open);
    for tick in [1040u64, 1080, 1120] {
        clock.store(tick, Ordering::SeqCst);
        let page = service
            .continue_directory_history_session(life_id)
            .await
            .unwrap();
        assert_eq!(page.generation, fx.gen_a);
        assert_eq!(page.value.page.page_size, 1);
        life_id = page.value.session_id.expect("session still has pages");
        drop(page);
    }
    assert_eq!(service.directory_history_stats().active_sessions, 1);
    clock.store(1160, Ordering::SeqCst);
    assert!(matches!(
        service.continue_directory_history_session(life_id).await,
        Err(RetainedServiceError::DirectoryHistorySessionUnavailable { .. })
    ));
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert_eq!(service.directory_history_stats().pending_initial, 0);
    assert!(release_when_unreferenced(&service, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);

    // Service drop releases active session ownership and all pools/leases; a
    // pinned non-default session still keeps A referenced until service drop.
    let pinned_a = service.pin_generation(&fx.gen_a).unwrap();
    drop(pinned_a);
    let drop_open = service
        .open_directory_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        )
        .await
        .unwrap();
    assert!(drop_open.value.session_id.is_some());
    drop(drop_open);
    assert_eq!(service.directory_history_stats().active_sessions, 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    drop(service);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 0);
    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_directory_history_queue_timeout_no_idle_and_queued_cancellation() {
    let fx = DirectoryFixture::new();
    let service = RetainedService::new_with_directory_history_options(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 1, 1, Duration::from_millis(200)),
        DirectoryHistoryPagesOptions {
            max_active_sessions: 4,
            page_size_default: 1,
            page_size_max: 2,
            ..Default::default()
        },
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_b).unwrap());
    drop(service.pin_generation(&fx.gen_a).unwrap());

    // New checkout has no idle connection: typed NoIdleConnection, no session
    // or reservation leak; releasing checkout restores successful open.
    let prepared_a = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    let checkout = prepared_a.acquire_checkout().unwrap();
    assert_eq!(prepared_a.available_connections(), 0);
    let before_no_idle = service.admission_stats();
    let no_idle = service
        .open_directory_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        no_idle,
        RetainedServiceError::NoIdleConnection { generation } if generation == fx.gen_a
    ));
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert_eq!(service.directory_history_stats().pending_initial, 0);
    assert_eq!(service.admission_stats().in_flight_now, 0);
    assert_eq!(service.admission_stats().executing_now, 0);
    assert_eq!(service.admission_stats().available_permits, 1);
    assert_eq!(
        service.admission_stats().executions_never_started_total,
        before_no_idle.executions_never_started_total + 1
    );
    drop(checkout);
    assert_eq!(prepared_a.available_connections(), 1);
    drop(prepared_a);

    let recovered = service
        .open_directory_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        )
        .await
        .unwrap();
    let recovered_id = recovered.value.session_id.expect("non-terminal");
    drop(recovered);
    assert!(service
        .cancel_directory_history_session(recovered_id)
        .unwrap());
    assert_eq!(service.directory_history_stats().active_sessions, 0);

    // Hold the single worker; one queued open reserves pending capacity, next
    // open is immediately QueueSaturated; the queued open times out typed.
    let prepared_hold = service
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let service_hold = Arc::clone(&service);
    let hold_task = tokio::spawn(async move {
        service_hold
            .execute_prepared(prepared_hold, move |_searcher| {
                let _ = entered_tx.send(());
                release_rx.recv().expect("worker hold release");
                Ok(serde_json::json!({"held": true}))
            })
            .await
            .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(10), entered_rx)
        .await
        .unwrap()
        .unwrap();

    let service_open = Arc::clone(&service);
    let gen_a_for_open = fx.gen_a.clone();
    let open_task = tokio::spawn(async move {
        service_open
            .open_directory_history_session(
                RequestGenerationSelector::Pinned(gen_a_for_open),
                TARGET,
                1,
            )
            .await
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let status = service.status();
        if service.directory_history_stats().pending_initial == 1
            && status.waiting_queued_requests == 1
        {
            break;
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let saturated = service
        .open_directory_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        )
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
    let timed_out = tokio::time::timeout(Duration::from_secs(5), open_task)
        .await
        .expect("queued open must time out boundedly")
        .unwrap()
        .unwrap_err();
    assert!(matches!(
        timed_out,
        RetainedServiceError::QueueTimeout { timeout_ms: 200 }
    ));
    assert_eq!(service.status().waiting_queued_requests, 0);
    assert_eq!(service.directory_history_stats().pending_initial, 0);
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    release_tx.send(()).unwrap();
    let held = hold_task.await.unwrap();
    assert_eq!(held.value["held"], true);
    drop(held);
    wait_directory_cleanup(&service).await;

    // Queued open caller cancellation before worker start drops the pending
    // reservation and never executes/queues a worker or publishes a session.
    let prepared_hold = service
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let service_hold = Arc::clone(&service);
    let hold_task = tokio::spawn(async move {
        service_hold
            .execute_prepared(prepared_hold, move |_searcher| {
                let _ = entered_tx.send(());
                release_rx.recv().expect("worker hold release");
                Ok(serde_json::json!({"held": true}))
            })
            .await
            .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(10), entered_rx)
        .await
        .unwrap()
        .unwrap();
    let execs_before_cancel = service.admission_stats().executions_started_total;
    let service_open = Arc::clone(&service);
    let gen_a_for_cancel = fx.gen_a.clone();
    let queued_open = tokio::spawn(async move {
        service_open
            .open_directory_history_session(
                RequestGenerationSelector::Pinned(gen_a_for_cancel),
                TARGET,
                1,
            )
            .await
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if service.directory_history_stats().pending_initial == 1
            && service.status().waiting_queued_requests == 1
        {
            break;
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    queued_open.abort();
    assert!(queued_open.await.unwrap_err().is_cancelled());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if service.directory_history_stats().pending_initial == 0
            && service.status().waiting_queued_requests == 0
        {
            break;
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    release_tx.send(()).unwrap();
    let held = hold_task.await.unwrap();
    assert_eq!(held.value["held"], true);
    drop(held);
    wait_directory_cleanup(&service).await;
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert_eq!(
        service.admission_stats().executions_started_total,
        execs_before_cancel,
        "cancelled queued open must not start a worker"
    );

    // Queued continuation caller cancellation before worker start releases
    // only the delivery reservation: the session/pages remain safe to retry
    // exactly once without skipping page #2.
    let first = service
        .open_directory_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        )
        .await
        .unwrap();
    let session_id = first.value.session_id.expect("non-terminal A page 1");
    let first_page = first.value.page.clone();
    drop(first);
    // No SQLite checkout is held across pages: a probe can checkout/return the
    // generation connection while the session remains active.
    let checkout_probe = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    assert_eq!(checkout_probe.available_connections(), 1);
    let transient = checkout_probe.acquire_checkout().unwrap();
    assert_eq!(transient.available_connections(), 0);
    drop(transient);
    drop(checkout_probe);
    assert_eq!(service.directory_history_stats().active_sessions, 1);
    let expected_pages = library_pages(
        &fx.repo,
        &fx.manifest_a,
        TARGET,
        1,
        DirectoryHistorySessionOptions::default(),
    );
    assert_eq!(first_page, expected_pages[0]);
    let prepared_hold = service
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let service_hold = Arc::clone(&service);
    let hold_task = tokio::spawn(async move {
        service_hold
            .execute_prepared(prepared_hold, move |_searcher| {
                let _ = entered_tx.send(());
                release_rx.recv().expect("worker hold release");
                Ok(serde_json::json!({"held": true}))
            })
            .await
            .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(10), entered_rx)
        .await
        .unwrap()
        .unwrap();
    let service_continue = Arc::clone(&service);
    let queued_continue = tokio::spawn(async move {
        service_continue
            .continue_directory_history_session(session_id)
            .await
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if service.status().waiting_queued_requests == 1 {
            break;
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // While the continuation caller is queued (worker not started), concurrent
    // continuation is typed Busy without consuming any page.
    assert!(matches!(
        service.continue_directory_history_session(session_id).await,
        Err(RetainedServiceError::DirectoryHistorySessionBusy { .. })
    ));
    queued_continue.abort();
    assert!(queued_continue.await.unwrap_err().is_cancelled());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if service.status().waiting_queued_requests == 0 {
            break;
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    release_tx.send(()).unwrap();
    let held = hold_task.await.unwrap();
    drop(held);
    wait_admission_idle(&service).await;
    assert_eq!(service.directory_history_stats().active_sessions, 1);

    // Safe retry: page #2 is delivered normally, followed by remaining pages.
    let second = service
        .continue_directory_history_session(session_id)
        .await
        .unwrap();
    assert_eq!(second.value.page, expected_pages[1]);
    let mut pages = vec![first_page, second.value.page.clone()];
    let mut current = second.value.session_id;
    drop(second);
    while let Some(id) = current {
        let response = service
            .continue_directory_history_session(id)
            .await
            .unwrap();
        pages.push(response.value.page.clone());
        current = response.value.session_id;
        drop(response);
    }
    assert_eq!(pages, expected_pages);
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert!(release_when_unreferenced(&service, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    drop(service);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 0);
    fx.assert_readonly_unchanged();
}

struct GateClockState {
    gate_at: Option<usize>,
    entered: Option<tokio::sync::oneshot::Sender<()>>,
    release: Option<std::sync::mpsc::Receiver<()>>,
}

const GATE_TIMEOUT: Duration = Duration::from_secs(10);

struct GateClock {
    calls: AtomicUsize,
    state: Mutex<GateClockState>,
    timeout: Duration,
    errors: Mutex<Vec<String>>,
}

impl GateClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            state: Mutex::new(GateClockState {
                gate_at: None,
                entered: None,
                release: None,
            }),
            timeout: GATE_TIMEOUT,
            errors: Mutex::new(Vec::new()),
        })
    }

    fn arm_after(
        &self,
        offset: usize,
        entered: tokio::sync::oneshot::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    ) {
        assert!(offset >= 1);
        let target = self.calls.load(Ordering::SeqCst) + offset;
        let mut state = self.state.lock().unwrap();
        assert!(state.gate_at.is_none(), "one clock gate at a time");
        state.gate_at = Some(target);
        state.entered = Some(entered);
        state.release = Some(release);
    }

    fn record_error(&self, message: impl Into<String>) {
        self.errors.lock().unwrap().push(message.into());
    }

    fn take_errors(&self) -> Vec<String> {
        std::mem::take(&mut *self.errors.lock().unwrap())
    }

    fn now(&self) -> u64 {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let gate = {
            let mut state = self.state.lock().unwrap();
            if state.gate_at == Some(call) {
                state.gate_at = None;
                Some((state.entered.take(), state.release.take()))
            } else {
                None
            }
        };
        if let Some((entered, release)) = gate {
            let (Some(entered), Some(release)) = (entered, release) else {
                self.record_error("test clock gate state incomplete");
                return 0;
            };
            if entered.send(()).is_err() {
                self.record_error("test clock gate entered receiver was dropped");
                return 0;
            }
            let in_multi_thread_runtime =
                tokio::runtime::Handle::try_current().is_ok_and(|handle| {
                    handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
                });
            let wait = || release.recv_timeout(self.timeout);
            let result = if in_multi_thread_runtime {
                tokio::task::block_in_place(wait)
            } else {
                wait()
            };
            match result {
                Ok(()) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => self.record_error(format!(
                    "test clock gate timed out after {:?}",
                    self.timeout
                )),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    self.record_error("test clock gate release channel disconnected")
                }
            }
        }
        0
    }

    fn clock(self: &Arc<Self>) -> Arc<dyn Fn() -> u64 + Send + Sync> {
        let clock = Arc::clone(self);
        Arc::new(move || clock.now())
    }
}

struct FaultClock {
    now_ms: AtomicU64,
    calls: AtomicUsize,
    panic_at: AtomicUsize,
}

impl FaultClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            now_ms: AtomicU64::new(0),
            calls: AtomicUsize::new(0),
            panic_at: AtomicUsize::new(0),
        })
    }

    fn set_ms(&self, now_ms: u64) {
        self.now_ms.store(now_ms, Ordering::SeqCst);
    }

    /// Arm a one-shot panic on the Nth clock call counted from now. The
    /// target is cleared before panicking so recovery/cleanup calls succeed.
    fn arm_panic_after(&self, offset: usize) {
        assert!(offset >= 1);
        let target = self.calls.load(Ordering::SeqCst) + offset;
        self.panic_at.store(target, Ordering::SeqCst);
    }

    fn now(&self) -> u64 {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.panic_at.load(Ordering::SeqCst) == call {
            self.panic_at.store(0, Ordering::SeqCst);
            panic!("injected directory history clock panic at call {call}");
        }
        self.now_ms.load(Ordering::SeqCst)
    }

    fn clock(self: &Arc<Self>) -> Arc<dyn Fn() -> u64 + Send + Sync> {
        let clock = Arc::clone(self);
        Arc::new(move || clock.now())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_directory_history_running_cancellation_busy_and_fail_closed_gates() {
    let fx = DirectoryFixture::new();
    let clock = GateClock::new();
    let service = RetainedService::new_with_directory_history_options(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, 4, Duration::from_secs(2)),
        DirectoryHistoryPagesOptions {
            max_active_sessions: 2,
            idle_timeout_ms: 100,
            max_lifetime_ms: 160,
            page_size_default: 1,
            page_size_max: 2,
            max_commits_scanned: 256,
            max_output_bytes: 262_144,
            now_ms: Some(clock.clock()),
        },
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_b).unwrap());
    drop(service.pin_generation(&fx.gen_a).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);

    // Cancel an in-flight open after the real first Git page completed but
    // before the blocking worker returns (worker-return-before-publish): no
    // session is published, reservation is dropped, worker still owns its
    // captured pool/permit until released, then all cleanup/release works.
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    // reserve_initial now() once, then post-page worker now() once.
    clock.arm_after(2, entered_tx, release_rx);
    let service_open = Arc::clone(&service);
    let gen_a_for_open = fx.gen_a.clone();
    let open_task = tokio::spawn(async move {
        service_open
            .open_directory_history_session(
                RequestGenerationSelector::Pinned(gen_a_for_open),
                TARGET,
                1,
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(10), entered_rx)
        .await
        .expect("worker did not reach post-page open gate")
        .unwrap();
    open_task.abort();
    let join_error = open_task.await.unwrap_err();
    assert!(join_error.is_cancelled());
    assert_eq!(service.directory_history_stats().pending_initial, 0);
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    // Negative pool control: the blocked worker still holds its captured pool
    // Arc, so release must fail closed until the gate is released.
    let release_started = Instant::now();
    let retained_release = async {
        let deadline = Instant::now() + Duration::from_millis(120);
        loop {
            match service.release_resident(&fx.gen_a) {
                Ok(_) => return Ok(()),
                Err(RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced {
                    ..
                })) => {
                    if Instant::now() >= deadline {
                        return Err("still referenced");
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Err(error) => panic!("unexpected release error: {error:?}"),
            }
        }
    }
    .await;
    assert!(retained_release.is_err());
    assert!(release_started.elapsed() < Duration::from_secs(2));
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    release_tx.send(()).unwrap();
    wait_directory_cleanup(&service).await;
    assert!(release_when_unreferenced(&service, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    let c_loaded = service.pin_generation(&fx.gen_c).unwrap();
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    drop(c_loaded);
    assert!(service.release_resident(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);

    // Publish an active A session normally (pin A again).
    let pinned_a = service.pin_generation(&fx.gen_a).unwrap();
    drop(pinned_a);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    let opened = service
        .open_directory_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        )
        .await
        .unwrap();
    let session_id = opened.value.session_id.expect("non-terminal A session");
    drop(opened);
    assert_eq!(service.directory_history_stats().active_sessions, 1);

    // Cancel an in-flight continuation after page #2 is consumed but before
    // delivery: the worker is parked at the post-page clock gate holding the
    // session state lock and the exclusive delivery token. Concurrent
    // continuation/cancel must fail fast typed Busy without blocking on the
    // state mutex/admission or consuming a page; B remains independently usable.
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    // lookup_session now(), worker start now(), worker post-page now().
    clock.arm_after(3, entered_tx, release_rx);
    let service_continue = Arc::clone(&service);
    let continue_task = tokio::spawn(async move {
        service_continue
            .continue_directory_history_session(session_id)
            .await
    });
    tokio::time::timeout(Duration::from_secs(10), entered_rx)
        .await
        .expect("worker did not reach post-page continuation gate")
        .unwrap();
    let stats_while_paused = service.admission_stats();
    let started = Instant::now();
    let busy = service
        .continue_directory_history_session(session_id)
        .await
        .unwrap_err();
    assert!(matches!(
        busy,
        RetainedServiceError::DirectoryHistorySessionBusy { .. }
    ));
    assert!(matches!(
        service
            .cancel_directory_history_session(session_id)
            .unwrap_err(),
        RetainedServiceError::DirectoryHistorySessionBusy { .. }
    ));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "Busy must fail fast without blocking async runtime on state lock"
    );
    assert_eq!(service.admission_stats(), stats_while_paused);
    assert_eq!(service.directory_history_stats().active_sessions, 1);
    let b_read = service
        .file_window_json(RequestGenerationSelector::Default, "other.txt", None, None)
        .await
        .unwrap();
    assert_eq!(b_read.generation, fx.gen_b);
    assert_eq!(b_read.value["snapshot_id"], fx.gen_b);
    drop(b_read);
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    continue_task.abort();
    assert!(continue_task.await.unwrap_err().is_cancelled());
    release_tx.send(()).unwrap();
    wait_directory_cleanup(&service).await;
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert_eq!(service.directory_history_stats().pending_initial, 0);
    assert!(matches!(
        service.continue_directory_history_session(session_id).await,
        Err(RetainedServiceError::DirectoryHistorySessionUnavailable { session_id: s })
            if s == session_id
    ));
    assert!(!service
        .cancel_directory_history_session(session_id)
        .unwrap());
    assert!(release_when_unreferenced(&service, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);

    // Concurrent explicit cancel while first cancel holds the delivery token at
    // its clock read: second cancel/continue fail fast typed Busy; releasing the gate
    // lets the first cancel finish and reclaim A/pool/lease.
    let pinned_a = service.pin_generation(&fx.gen_a).unwrap();
    drop(pinned_a);
    let opened_cancel = service
        .open_directory_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        )
        .await
        .unwrap();
    let cancel_session = opened_cancel.value.session_id.unwrap();
    drop(opened_cancel);
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    // cancel lookup_session now(), then the token-held cancel clock read now().
    clock.arm_after(2, entered_tx, release_rx);
    let service_cancel = Arc::clone(&service);
    let first_cancel = tokio::task::spawn_blocking(move || {
        service_cancel.cancel_directory_history_session(cancel_session)
    });
    tokio::time::timeout(Duration::from_secs(10), entered_rx)
        .await
        .expect("first cancel did not reach token-held clock gate")
        .unwrap();
    let second_started = Instant::now();
    assert!(matches!(
        service
            .cancel_directory_history_session(cancel_session)
            .unwrap_err(),
        RetainedServiceError::DirectoryHistorySessionBusy { .. }
    ));
    assert!(matches!(
        service
            .continue_directory_history_session(cancel_session)
            .await,
        Err(RetainedServiceError::DirectoryHistorySessionBusy { .. })
    ));
    assert!(
        second_started.elapsed() < Duration::from_secs(2),
        "second cancel/continue must not block on held state lock"
    );
    assert_eq!(service.directory_history_stats().active_sessions, 1);
    release_tx.send(()).unwrap();
    let first_result = tokio::time::timeout(Duration::from_secs(10), first_cancel)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(first_result);
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert!(!service
        .cancel_directory_history_session(cancel_session)
        .unwrap());
    assert!(release_when_unreferenced(&service, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    let clock_errors = clock.take_errors();
    assert!(clock_errors.is_empty(), "{clock_errors:?}");
    drop(service);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 0);
    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_directory_history_clock_panic_fail_closed_cleanup_and_cancel_retry() {
    let fx = DirectoryFixture::new();
    let clock = FaultClock::new();
    let service = RetainedService::new_with_directory_history_options(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, 4, Duration::from_secs(2)),
        DirectoryHistoryPagesOptions {
            max_active_sessions: 1,
            idle_timeout_ms: 100,
            max_lifetime_ms: 160,
            page_size_default: 1,
            page_size_max: 2,
            max_commits_scanned: 256,
            max_output_bytes: 262_144,
            now_ms: Some(clock.clock()),
        },
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_b).unwrap());
    drop(service.pin_generation(&fx.gen_a).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);

    // Pre-page one-shot clock panic: lookup consumes call #1, the worker's
    // pre-lock clock read panics on call #2 before next_page. The caught
    // worker panic returns ExecutionPanicked, but the delivery guard must fail
    // the session closed immediately (no capacity/pool/lease leak, no wait for
    // TTL expiry and no permanently poisoned owner).
    let opened = service
        .open_directory_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        )
        .await
        .unwrap();
    let pre_page_session = opened.value.session_id.expect("non-terminal A session");
    drop(opened);
    assert_eq!(service.directory_history_stats().active_sessions, 1);
    assert_eq!(service.directory_history_stats().pending_initial, 0);
    clock.arm_panic_after(2);
    assert!(matches!(
        service
            .continue_directory_history_session(pre_page_session)
            .await
            .unwrap_err(),
        RetainedServiceError::ExecutionPanicked
    ));
    wait_admission_idle(&service).await;
    let stats = service.directory_history_stats();
    assert_eq!(stats.active_sessions, 0);
    assert_eq!(stats.pending_initial, 0);
    assert!(matches!(
        service.continue_directory_history_session(pre_page_session).await,
        Err(RetainedServiceError::DirectoryHistorySessionUnavailable { session_id })
            if session_id == pre_page_session
    ));
    assert!(!service
        .cancel_directory_history_session(pre_page_session)
        .unwrap());
    // Advancing the injected clock far beyond TTL/lifetime must not reveal a
    // hidden poisoned session either.
    clock.set_ms(10_000);
    let stats = service.directory_history_stats();
    assert_eq!(stats.active_sessions, 0);
    assert_eq!(stats.pending_initial, 0);
    assert!(release_when_unreferenced(&service, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    // Quota 1 is free again (B session works) and releasing A frees a resident
    // slot so C cold-load succeeds under max_resident_generations=2.
    let opened_b = service
        .open_directory_history_session(RequestGenerationSelector::Default, TARGET, 1)
        .await
        .unwrap();
    let b_session = opened_b.value.session_id.expect("non-terminal B session");
    drop(opened_b);
    assert!(b_session.get() > 0);
    assert_eq!(service.directory_history_stats().active_sessions, 1);
    let c_loaded = service.pin_generation(&fx.gen_c).unwrap();
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    drop(c_loaded);
    assert!(service.release_resident(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);
    assert!(service.cancel_directory_history_session(b_session).unwrap());
    assert_eq!(service.directory_history_stats().active_sessions, 0);

    // Post-page one-shot clock panic: lookup #1, worker pre-lock #2, then the
    // clock read after a consumed page panics on #3. The already-consumed page
    // guard must still fail closed and release capacity/pool/lease.
    let pinned_a = service.pin_generation(&fx.gen_a).unwrap();
    drop(pinned_a);
    let opened = service
        .open_directory_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        )
        .await
        .unwrap();
    let post_page_session = opened.value.session_id.expect("non-terminal A session");
    drop(opened);
    clock.arm_panic_after(3);
    assert!(matches!(
        service
            .continue_directory_history_session(post_page_session)
            .await
            .unwrap_err(),
        RetainedServiceError::ExecutionPanicked
    ));
    wait_admission_idle(&service).await;
    let stats = service.directory_history_stats();
    assert_eq!(stats.active_sessions, 0);
    assert_eq!(stats.pending_initial, 0);
    assert!(matches!(
        service.continue_directory_history_session(post_page_session).await,
        Err(RetainedServiceError::DirectoryHistorySessionUnavailable { session_id })
            if session_id == post_page_session
    ));
    assert!(!service
        .cancel_directory_history_session(post_page_session)
        .unwrap());
    assert!(release_when_unreferenced(&service, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);

    // Cancel error path: a one-shot clock panic happens after the delivery
    // reservation but before any state mutation; the token guard releases only
    // the reservation (state is not poisoned), so the untouched session is
    // retryable and the second cancel succeeds.
    let pinned_a = service.pin_generation(&fx.gen_a).unwrap();
    drop(pinned_a);
    let opened = service
        .open_directory_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        )
        .await
        .unwrap();
    let cancel_session = opened.value.session_id.expect("non-terminal A session");
    drop(opened);
    clock.arm_panic_after(2);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        service.cancel_directory_history_session(cancel_session)
    }));
    assert!(caught.is_err(), "cancel clock panic must unwind");
    assert_eq!(service.directory_history_stats().active_sessions, 1);
    assert!(service
        .cancel_directory_history_session(cancel_session)
        .unwrap());
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert!(release_when_unreferenced(&service, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);

    drop(service);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 0);
    fx.assert_readonly_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_directory_history_parallel_ab_sessions_and_interleaved_pages() {
    let fx = DirectoryFixture::new();
    let service = RetainedService::new_with_directory_history_options(
        &fx.index,
        &fx.repo,
        service_options(2, 1, 2, 4, Duration::from_secs(10)),
        DirectoryHistoryPagesOptions {
            max_active_sessions: 2,
            page_size_default: 1,
            page_size_max: 2,
            ..Default::default()
        },
    )
    .unwrap();
    drop(service.initialize_default(&fx.gen_b).unwrap());
    drop(service.pin_generation(&fx.gen_a).unwrap());
    let (first_a, first_b) = tokio::join!(
        service.open_directory_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        ),
        service.open_directory_history_session(RequestGenerationSelector::Default, TARGET, 1),
    );
    let first_a = first_a.unwrap();
    let first_b = first_b.unwrap();
    assert_eq!(first_a.generation, fx.gen_a);
    assert_eq!(first_b.generation, fx.gen_b);
    assert_eq!(
        first_b.value.page.recorded_commit,
        fx.manifest_b["source_revision"]["commit"].as_str().unwrap()
    );
    assert_eq!(service.directory_history_stats().active_sessions, 2);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    let mut a_id = first_a.value.session_id;
    let mut b_id = first_b.value.session_id;
    let mut a_pages = vec![first_a.value.page.clone()];
    let mut b_pages = vec![first_b.value.page.clone()];
    drop(first_a);
    drop(first_b);
    // Interleave continuations across the two fixed generations.
    loop {
        if let Some(id) = a_id {
            let response = service
                .continue_directory_history_session(id)
                .await
                .unwrap();
            assert_eq!(response.generation, fx.gen_a);
            a_pages.push(response.value.page.clone());
            a_id = response.value.session_id;
            drop(response);
        }
        if let Some(id) = b_id {
            let response = service
                .continue_directory_history_session(id)
                .await
                .unwrap();
            assert_eq!(response.generation, fx.gen_b);
            b_pages.push(response.value.page.clone());
            b_id = response.value.session_id;
            drop(response);
        }
        if a_id.is_none() && b_id.is_none() {
            break;
        }
    }
    assert_eq!(
        a_pages,
        library_pages(
            &fx.repo,
            &fx.manifest_a,
            TARGET,
            1,
            DirectoryHistorySessionOptions::default()
        )
    );
    assert_eq!(
        b_pages,
        library_pages(
            &fx.repo,
            &fx.manifest_b,
            TARGET,
            1,
            DirectoryHistorySessionOptions::default()
        )
    );
    let a_commits: Vec<String> = a_pages.iter().flat_map(entry_commits).collect();
    let b_commits: Vec<String> = b_pages.iter().flat_map(entry_commits).collect();
    assert_eq!(
        a_commits,
        oracle_first_parent_hits(
            &fx.repo,
            fx.manifest_a["source_revision"]["commit"].as_str().unwrap(),
            TARGET
        )
    );
    assert_eq!(
        b_commits,
        oracle_first_parent_hits(
            &fx.repo,
            fx.manifest_b["source_revision"]["commit"].as_str().unwrap(),
            TARGET
        )
    );
    assert_ne!(a_commits, b_commits);
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    // Terminal one-page response has no active session but still owns the
    // selected pool Arc until the response itself is dropped.
    let terminal = service
        .open_directory_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            SIBLING,
            2,
        )
        .await
        .unwrap();
    assert!(terminal.value.session_id.is_none());
    assert_eq!(service.directory_history_stats().active_sessions, 0);
    assert!(matches!(
        service.release_resident(&fx.gen_a).unwrap_err(),
        RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced { .. })
    ));
    drop(terminal);
    assert!(release_when_unreferenced(&service, &fx.gen_a).await);
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    assert!(
        service.release_resident(&fx.gen_b).is_err(),
        "B remains default"
    );
    drop(service);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 0);
    fx.assert_readonly_unchanged();
}
