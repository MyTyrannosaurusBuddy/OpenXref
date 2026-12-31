//! Service-internal fixed-generation request selection and single-file history
//! session ownership tests (#188 / #34). These use the real retained pool
//! registry, real read-only SQLite pools with required #57 reader leases,
//! existing service-side file/xref JSON functions, real `FileHistorySession`
//! read logic, and a real temporary Git A/B/C repository + dirty worktree.

use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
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

struct GateClockState {
    gate_at: Option<usize>,
    entered: Option<tokio::sync::oneshot::Sender<()>>,
    release: Option<std::sync::mpsc::Receiver<()>>,
}

/// Test clock that can block one chosen `now()` call on a blocking worker,
/// mirroring the production injectable clock used for deterministic history
/// timing/cancellation barriers.
const DEFAULT_GATE_TIMEOUT: Duration = Duration::from_secs(10);

struct GateClock {
    calls: AtomicUsize,
    state: Mutex<GateClockState>,
    timeout: Duration,
    errors: Mutex<Vec<String>>,
}

impl GateClock {
    fn new() -> Arc<Self> {
        Self::with_timeout(DEFAULT_GATE_TIMEOUT)
    }

    fn with_timeout(timeout: Duration) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            state: Mutex::new(GateClockState {
                gate_at: None,
                entered: None,
                release: None,
            }),
            timeout,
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
            let timeout = self.timeout;
            let in_multi_thread_runtime =
                tokio::runtime::Handle::try_current().is_ok_and(|handle| {
                    handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
                });
            let wait = || release.recv_timeout(timeout);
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

const HISTORY_CLEANUP_TIMEOUT: Duration = Duration::from_secs(10);

/// Bounded cleanup fence for cancelled history work. Admission idle alone can
/// be observed before Tokio destroys a cancelled blocking task's result (whose
/// delivery guard still owns the session), so completion requires both the
/// bounded admission gauges and the history guard/session/pending counters.
async fn wait_history_cleanup(
    service: &Arc<RetainedService>,
    timeout: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        let admission = service.admission_stats();
        let history = service.history_stats();
        if admission.in_flight_now == 0
            && admission.executing_now == 0
            && admission.waiting_now == 0
            && admission.available_permits == service.max_concurrent_requests()
            && history.active_sessions == 0
            && history.pending_initial == 0
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "history cleanup did not complete within {timeout:?}: admission={admission:?} history={history:?}"
            ));
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Bounded pool cleanup fence: a retained PreparedRequest/session/guard keeps
/// the generation referenced until dropped; retry release_resident only inside
/// a finite deadline instead of treating admission idle as sufficient.
async fn release_resident_when_unreferenced(
    service: &Arc<RetainedService>,
    generation: &str,
    timeout: Duration,
) -> Result<bool, String> {
    let deadline = Instant::now() + timeout;
    loop {
        match service.release_resident(generation) {
            Ok(released) => return Ok(released),
            Err(RetainedServiceError::Registry(PoolRegistryError::PoolStillReferenced {
                ..
            })) => {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "generation {generation} remained referenced after {timeout:?}"
                    ));
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Err(error) => {
                return Err(format!(
                    "release_resident({generation}) failed unexpectedly: {error:?}"
                ));
            }
        }
    }
}

#[test]
fn retained_service_gate_clock_is_bounded_and_cleans_up_on_failures() {
    // Normal path: entered notification fires while waiting, explicit release
    // completes the synchronous wait without error.
    let clock = GateClock::with_timeout(Duration::from_secs(2));
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    clock.arm_after(1, entered_tx, release_rx);
    let worker_clock = Arc::clone(&clock);
    let worker = std::thread::spawn(move || worker_clock.now());
    entered_rx
        .blocking_recv()
        .expect("gate must notify before waiting");
    release_tx.send(()).unwrap();
    assert_eq!(worker.join().unwrap(), 0);
    assert!(clock.take_errors().is_empty());

    // Intentional missing release: bounded wait must time out, emit diagnostic
    // and clear the gate so later calls and gates do not stay stuck.
    let timeout_clock = GateClock::with_timeout(Duration::from_millis(120));
    let (entered_tx, mut entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    timeout_clock.arm_after(1, entered_tx, release_rx);
    let started = Instant::now();
    assert_eq!(timeout_clock.now(), 0);
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(100) && elapsed < Duration::from_secs(2),
        "bounded gate wait elapsed {elapsed:?}"
    );
    assert!(entered_rx.try_recv().is_ok());
    let errors = timeout_clock.take_errors();
    assert!(
        errors.iter().any(|error| error.contains("timed out")),
        "{errors:?}"
    );
    drop(release_tx);
    let started = Instant::now();
    assert_eq!(timeout_clock.now(), 0);
    assert!(
        started.elapsed() < Duration::from_millis(50),
        "clock must be immediately usable after timeout cleanup"
    );

    // Intentional premature release-channel drop: exits immediately with
    // diagnostic instead of blocking until timeout.
    let (entered_tx, mut entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    timeout_clock.arm_after(1, entered_tx, release_rx);
    drop(release_tx);
    let started = Instant::now();
    assert_eq!(timeout_clock.now(), 0);
    assert!(
        started.elapsed() < Duration::from_millis(50),
        "disconnected release must fail fast"
    );
    assert!(entered_rx.try_recv().is_ok());
    let errors = timeout_clock.take_errors();
    assert!(
        errors
            .iter()
            .any(|error| error.contains("release channel disconnected")),
        "{errors:?}"
    );

    // Entered receiver already dropped: no wait/no block and gate state is
    // cleared for a subsequent successful arm/release.
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    drop(entered_rx);
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    timeout_clock.arm_after(1, entered_tx, release_rx);
    let started = Instant::now();
    assert_eq!(timeout_clock.now(), 0);
    assert!(
        started.elapsed() < Duration::from_millis(50),
        "dropped entered receiver must fail fast"
    );
    drop(release_tx);
    let errors = timeout_clock.take_errors();
    assert!(
        errors
            .iter()
            .any(|error| error.contains("entered receiver was dropped")),
        "{errors:?}"
    );

    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    timeout_clock.arm_after(1, entered_tx, release_rx);
    let worker_clock = Arc::clone(&timeout_clock);
    let worker = std::thread::spawn(move || worker_clock.now());
    entered_rx
        .blocking_recv()
        .expect("cleanup must allow a later gate to arm and notify");
    release_tx.send(()).unwrap();
    assert_eq!(worker.join().unwrap(), 0);
    assert!(timeout_clock.take_errors().is_empty());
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
async fn foreign_service_prepared_request_and_history_session_handles_fail_closed() {
    let fx_a = Fixture::new();
    let fx_b = Fixture::new();
    let history_options = FileHistoryPagesOptions {
        page_size_default: 1,
        page_size_max: 4,
        ..Default::default()
    };
    let service_a = RetainedService::new(
        &fx_a.index,
        &fx_a.repo,
        service_options(1, 1, Duration::from_secs(5), history_options.clone()),
    )
    .unwrap();
    let service_b = RetainedService::new(
        &fx_b.index,
        &fx_b.repo,
        service_options(1, 1, Duration::from_secs(5), history_options.clone()),
    )
    .unwrap();
    // A second service with the exact same roots still has its own owner,
    // registry, admission ledger and session table.
    let service_a_other_instance = RetainedService::new(
        &fx_a.index,
        &fx_a.repo,
        service_options(1, 1, Duration::from_secs(5), history_options),
    )
    .unwrap();
    let init_a = service_a.initialize_default(&fx_a.gen_a).unwrap();
    let init_b = service_b.initialize_default(&fx_b.gen_b).unwrap();
    let init_same_root = service_a_other_instance
        .initialize_default(&fx_a.gen_b)
        .unwrap();
    drop(init_a);
    drop(init_b);
    drop(init_same_root);

    // Cross-service PreparedRequest is rejected before admission, queueing or
    // closure execution; the same applies even when both services share roots.
    let stats_a = service_a.admission_stats();
    let closure_calls = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&closure_calls);
    let foreign_b = service_b
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    let error = service_a
        .execute_prepared(foreign_b, move |_searcher| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"foreign": true}))
        })
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        RetainedServiceError::ForeignPreparedRequest
    ));
    assert_eq!(closure_calls.load(Ordering::SeqCst), 0);
    assert_eq!(service_a.admission_stats(), stats_a);
    let foreign_same_root = service_a_other_instance
        .prepare_request(RequestGenerationSelector::Default)
        .unwrap();
    let error = service_a
        .execute_prepared(
            foreign_same_root,
            |_searcher| -> Result<Value, RetainedServiceError> {
                panic!("foreign same-root closure must never run");
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        RetainedServiceError::ForeignPreparedRequest
    ));
    assert_eq!(service_a.admission_stats(), stats_a);
    assert_eq!(
        service_a.registry_status().default_generation.as_deref(),
        Some(fx_a.gen_a.as_str())
    );
    assert_eq!(
        service_b.registry_status().default_generation.as_deref(),
        Some(fx_b.gen_b.as_str())
    );
    // Both services still serve their own raw Git content.
    let own_a = assert_file_generation(
        &service_a,
        RequestGenerationSelector::Default,
        &fx_a,
        &fx_a.gen_a,
        &fx_a.commit_a,
    )
    .await;
    drop(own_a);
    let own_b = assert_file_generation(
        &service_b,
        RequestGenerationSelector::Default,
        &fx_b,
        &fx_b.gen_b,
        &fx_b.commit_b,
    )
    .await;
    drop(own_b);

    // Real first history sessions on A and B both get local serial 1, but the
    // private service owner makes the handles distinct and non-transferable.
    let expected_a = fx_a.history_ids(&fx_a.commit_a);
    let expected_b = fx_b.history_ids(&fx_b.commit_b);
    let opened_a = service_a
        .open_history_session(RequestGenerationSelector::Default, TARGET, 1)
        .await
        .unwrap();
    assert_eq!(opened_a.snapshot_id(), fx_a.gen_a);
    assert_eq!(opened_a.value.page.recorded_commit, fx_a.commit_a);
    assert_eq!(
        history_commit_ids(&opened_a.value.page),
        vec![expected_a[0].clone()]
    );
    let id_a = opened_a.value.session_id.expect("A has further pages");
    drop(opened_a);
    let opened_b = service_b
        .open_history_session(RequestGenerationSelector::Default, TARGET, 1)
        .await
        .unwrap();
    assert_eq!(opened_b.snapshot_id(), fx_b.gen_b);
    assert_eq!(opened_b.value.page.recorded_commit, fx_b.commit_b);
    assert_eq!(
        history_commit_ids(&opened_b.value.page),
        vec![expected_b[0].clone()]
    );
    let id_b = opened_b.value.session_id.expect("B has further pages");
    drop(opened_b);
    assert_eq!(id_a.get(), 1);
    assert_eq!(id_b.get(), 1);
    assert_ne!(id_a, id_b);
    assert_eq!(service_a.history_stats().active_sessions, 1);
    assert_eq!(service_b.history_stats().active_sessions, 1);

    let foreign_continue = service_a.continue_history_session(id_b).await.unwrap_err();
    assert!(matches!(
        foreign_continue,
        RetainedServiceError::ForeignHistorySession { session_id } if session_id == id_b
    ));
    let foreign_cancel = service_a.cancel_history_session(id_b).unwrap_err();
    assert!(matches!(
        foreign_cancel,
        RetainedServiceError::ForeignHistorySession { session_id } if session_id == id_b
    ));
    // A's own same-serial session was never touched by B's handle.
    assert_eq!(service_a.history_stats().active_sessions, 1);
    assert_eq!(service_b.history_stats().active_sessions, 1);
    let next_a = service_a.continue_history_session(id_a).await.unwrap();
    assert_eq!(next_a.snapshot_id(), fx_a.gen_a);
    assert_eq!(next_a.value.page.recorded_commit, fx_a.commit_a);
    assert_eq!(
        history_commit_ids(&next_a.value.page),
        vec![expected_a[1].clone()]
    );
    drop(next_a);
    let next_b = service_b.continue_history_session(id_b).await.unwrap();
    assert_eq!(next_b.snapshot_id(), fx_b.gen_b);
    assert_eq!(next_b.value.page.recorded_commit, fx_b.commit_b);
    assert_eq!(
        history_commit_ids(&next_b.value.page),
        vec![expected_b[1].clone()]
    );
    drop(next_b);
    assert!(service_a.cancel_history_session(id_a).unwrap());
    assert!(service_b.cancel_history_session(id_b).unwrap());
    assert_eq!(service_a.history_stats().active_sessions, 0);
    assert_eq!(service_b.history_stats().active_sessions, 0);
}

#[tokio::test]
async fn cancelled_history_open_and_continuation_fail_closed_without_leaks() {
    let fx = Fixture::new();
    let clock = GateClock::new();
    let clock_for_options = Arc::clone(&clock);
    let now_ms: Arc<dyn Fn() -> u64 + Send + Sync> = Arc::new(move || clock_for_options.now());
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(
            1,
            1,
            Duration::from_secs(5),
            FileHistoryPagesOptions {
                max_active_sessions: 1,
                page_size_default: 1,
                page_size_max: 4,
                now_ms: Some(now_ms),
                ..Default::default()
            },
        ),
    )
    .unwrap();
    let init_a = service.initialize_default(&fx.gen_a).unwrap();
    drop(init_a);
    let pinned_b = service.pin_generation(&fx.gen_b).unwrap();
    drop(pinned_b);
    let switched = service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(switched.target_reused_resident);
    drop(switched);
    assert_eq!(
        service.registry_status().default_generation.as_deref(),
        Some(fx.gen_b.as_str())
    );
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    let expected_a = fx.history_ids(&fx.commit_a);

    // Cancel an in-flight initial open after the real first Git page completed
    // but before the blocking worker returns: the clock gate holds the worker
    // there. Aborting the async caller must drop the unpublished parts and
    // caller-side reservation without inserting an active session.
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    // reserve_initial calls now() once, then the worker calls now() after the
    // real page completes and before returning unpublished parts.
    clock.arm_after(2, entered_tx, release_rx);
    let service_open = Arc::clone(&service);
    let gen_a = fx.gen_a.clone();
    let open_task = tokio::spawn(async move {
        service_open
            .open_history_session(RequestGenerationSelector::Pinned(gen_a), TARGET, 1)
            .await
    });
    tokio::time::timeout(Duration::from_secs(10), entered_rx)
        .await
        .expect("worker did not reach post-page clock gate")
        .unwrap();
    open_task.abort();
    let join_error = open_task.await.unwrap_err();
    assert!(join_error.is_cancelled());
    assert_eq!(service.history_stats().pending_initial, 0);
    assert_eq!(service.history_stats().active_sessions, 0);
    release_tx.send(()).unwrap();
    wait_admission_idle(&service).await;
    wait_history_cleanup(&service, HISTORY_CLEANUP_TIMEOUT)
        .await
        .unwrap();
    let after_cancel_open = service.history_stats();
    assert_eq!(after_cancel_open.active_sessions, 0);
    assert_eq!(after_cancel_open.pending_initial, 0);
    // A had no leaked session ownership: release returns the lease and C can
    // be loaded into the freed capacity slot. Even though admission and history
    // gauges are idle, the cancelled blocking worker can still transiently hold
    // its captured pool Arc after dropping the admission lease; wait boundedly
    // for that holder to drain instead of assuming gauges imply pool release.
    assert!(
        release_resident_when_unreferenced(&service, &fx.gen_a, HISTORY_CLEANUP_TIMEOUT)
            .await
            .unwrap()
    );
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    let c_loaded = service.pin_generation(&fx.gen_c).unwrap();
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    drop(c_loaded);
    assert!(service.release_resident(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);

    // Successful initial page still publishes an active session normally.
    let pinned_a = service.pin_generation(&fx.gen_a).unwrap();
    drop(pinned_a);
    let opened = service
        .open_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        )
        .await
        .unwrap();
    assert_eq!(opened.snapshot_id(), fx.gen_a);
    assert_eq!(opened.value.page.recorded_commit, fx.commit_a);
    assert_eq!(
        history_commit_ids(&opened.value.page),
        vec![expected_a[0].clone()]
    );
    let session_id = opened.value.session_id.expect("A has further pages");
    drop(opened);
    assert_eq!(service.history_stats().active_sessions, 1);
    assert_eq!(service.history_stats().pending_initial, 0);

    // Negative control: an active retained session/guard must not be
    // misjudged as cleaned up, and the bounded wait must exit promptly.
    let retained_started = Instant::now();
    let retained_wait = wait_history_cleanup(&service, Duration::from_millis(120)).await;
    assert!(retained_wait.is_err(), "{retained_wait:?}");
    assert!(
        retained_started.elapsed() < Duration::from_secs(2),
        "bounded cleanup wait overran: {:?}",
        retained_started.elapsed()
    );
    assert_eq!(service.history_stats().active_sessions, 1);

    // Cancel an in-flight continuation after the worker consumed the real next
    // Git page. The delivery guard must invalidate the session rather than
    // silently omit that page or leave capacity/lease held.
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    // lookup_session now(), worker expiry-check now(), worker post-page now().
    clock.arm_after(3, entered_tx, release_rx);
    let service_continue = Arc::clone(&service);
    let continue_task =
        tokio::spawn(async move { service_continue.continue_history_session(session_id).await });
    tokio::time::timeout(Duration::from_secs(10), entered_rx)
        .await
        .expect("worker did not reach post-page continuation gate")
        .unwrap();
    continue_task.abort();
    let join_error = continue_task.await.unwrap_err();
    assert!(join_error.is_cancelled());
    // Negative control: the worker is still parked at the real post-page Git
    // gate holding the session delivery. Not releasing the gate must fail the
    // bounded cleanup wait promptly instead of misjudging completion/hanging.
    let blocked_started = Instant::now();
    let blocked_wait = wait_history_cleanup(&service, Duration::from_millis(120)).await;
    assert!(blocked_wait.is_err(), "{blocked_wait:?}");
    assert!(
        blocked_started.elapsed() < Duration::from_secs(2),
        "blocked cleanup wait overran: {:?}",
        blocked_started.elapsed()
    );
    assert_eq!(service.history_stats().active_sessions, 1);
    release_tx.send(()).unwrap();
    wait_admission_idle(&service).await;
    // Admission idle alone is not a cleanup fence: the cancelled worker's
    // ContinueHistoryWorkerResult (with its delivery guard) is destroyed by
    // the Tokio task after the blocking closure has already released its
    // admission permit. Wait boundedly for guard/session/pending cleanup too.
    wait_history_cleanup(&service, HISTORY_CLEANUP_TIMEOUT)
        .await
        .unwrap();
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    assert!(matches!(
        service.continue_history_session(session_id).await,
        Err(RetainedServiceError::HistorySessionUnavailable { .. })
    ));
    assert!(!service.cancel_history_session(session_id).unwrap());
    // Guard removal only fails/removes the session entry; any independent
    // external owner keeps its pool Arc and required #57 lease until dropped.
    let external_holder = service
        .prepare_request(RequestGenerationSelector::Pinned(fx.gen_a.clone()))
        .unwrap();
    assert!(matches!(
        service.release_resident(&fx.gen_a),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::PoolStillReferenced { .. }
        ))
    ));
    let held_plan = diagnostic_plan(&fx.index, &[]).unwrap();
    assert_reader_lease_protected(&held_plan, &fx.gen_a);
    // Negative pool fence control: retaining an external holder must make the
    // bounded release fail within the deadline without removing the resident.
    let retained_release_started = Instant::now();
    let retained_release =
        release_resident_when_unreferenced(&service, &fx.gen_a, Duration::from_millis(120)).await;
    assert!(retained_release.is_err(), "{retained_release:?}");
    assert!(
        retained_release_started.elapsed() < Duration::from_secs(2),
        "retained release wait overran: {:?}",
        retained_release_started.elapsed()
    );
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    drop(external_holder);
    assert!(
        release_resident_when_unreferenced(&service, &fx.gen_a, HISTORY_CLEANUP_TIMEOUT)
            .await
            .unwrap()
    );
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);

    // The freed capacity slot is usable: C can be pinned/leased and released.
    let c_loaded = service.pin_generation(&fx.gen_c).unwrap();
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 1);
    drop(c_loaded);
    assert!(service.release_resident(&fx.gen_c).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_c), 0);

    // A fresh explicit open still completes the original full Git sequence;
    // no page was lost in the now-invalidated cancelled session.
    let pinned_a = service.pin_generation(&fx.gen_a).unwrap();
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 1);
    drop(pinned_a);
    let fresh_ids = collect_history_sequence(
        &service,
        RequestGenerationSelector::Pinned(fx.gen_a.clone()),
        1,
        &fx.gen_a,
        &fx.commit_a,
    )
    .await;
    assert_eq!(fresh_ids, expected_a);
    assert_eq!(service.history_stats().active_sessions, 0);
    assert_eq!(service.history_stats().pending_initial, 0);
    assert!(service.release_resident(&fx.gen_a).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);
    let clock_errors = clock.take_errors();
    assert!(clock_errors.is_empty(), "{clock_errors:?}");
}

#[tokio::test]
async fn concurrent_continuation_while_delivery_pending_is_busy_and_fails_closed() {
    let fx = Fixture::new();
    let clock = GateClock::new();
    let clock_for_options = Arc::clone(&clock);
    let now_ms: Arc<dyn Fn() -> u64 + Send + Sync> = Arc::new(move || clock_for_options.now());
    let service = RetainedService::new(
        &fx.index,
        &fx.repo,
        service_options(
            1,
            1,
            Duration::from_secs(5),
            FileHistoryPagesOptions {
                max_active_sessions: 1,
                page_size_default: 1,
                page_size_max: 4,
                now_ms: Some(now_ms),
                ..Default::default()
            },
        ),
    )
    .unwrap();
    let init_a = service.initialize_default(&fx.gen_a).unwrap();
    drop(init_a);
    let pinned_b = service.pin_generation(&fx.gen_b).unwrap();
    drop(pinned_b);
    let switched = service.switch_default(&fx.gen_a, &fx.gen_b).unwrap();
    assert!(switched.target_reused_resident);
    drop(switched);
    let expected_a = fx.history_ids(&fx.commit_a);
    assert_eq!(expected_a.len(), 5);
    let pinned_a = service.pin_generation(&fx.gen_a).unwrap();
    drop(pinned_a);
    let opened = service
        .open_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        )
        .await
        .unwrap();
    assert_eq!(
        history_commit_ids(&opened.value.page),
        vec![expected_a[0].clone()]
    );
    let session_id = opened.value.session_id.expect("A has more pages");
    drop(opened);
    assert_eq!(service.history_stats().active_sessions, 1);

    // Park the first continuation worker after it consumed the real second
    // Git page, release the gate so the blocking execution finishes and its
    // permit returns, but never poll the caller future yet. The consumed page
    // delivery guard owns the session's pending token while the future sits
    // unpolled holding the JoinHandle output.
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    // lookup_session now(), worker expiry-check now(), worker post-page now().
    clock.arm_after(3, entered_tx, release_rx);
    let service_first = Arc::clone(&service);
    let mut first_continue =
        Box::pin(async move { service_first.continue_history_session(session_id).await });
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    assert!(matches!(
        first_continue.as_mut().poll(&mut cx),
        Poll::Pending
    ));
    tokio::time::timeout(Duration::from_secs(10), entered_rx)
        .await
        .expect("first continuation worker did not reach post-page gate")
        .unwrap();
    // The blocking worker is paused here while holding the session state
    // mutex (at the post-page clock call). Async callers must reject via the
    // lock-free pending token without blocking a Tokio runtime thread or
    // touching admission/state ledger.
    let stats_while_worker_paused = service.admission_stats();
    let started = Instant::now();
    let busy_while_paused = service
        .continue_history_session(session_id)
        .await
        .unwrap_err();
    assert!(matches!(
        busy_while_paused,
        RetainedServiceError::HistorySessionBusy { session_id: busy_id }
            if busy_id == session_id
    ));
    assert!(
        started.elapsed() < Duration::from_millis(100),
        "lock-free Busy rejection blocked runtime thread: {:?}",
        started.elapsed()
    );
    assert_eq!(service.admission_stats(), stats_while_worker_paused);
    let cancel_started = Instant::now();
    assert!(matches!(
        service.cancel_history_session(session_id),
        Err(RetainedServiceError::HistorySessionBusy { session_id: busy_id })
            if busy_id == session_id
    ));
    assert!(
        cancel_started.elapsed() < Duration::from_millis(100),
        "cancel Busy rejection blocked runtime thread: {:?}",
        cancel_started.elapsed()
    );
    assert_eq!(service.admission_stats(), stats_while_worker_paused);
    release_tx.send(()).unwrap();
    wait_admission_idle(&service).await;
    // Deterministic barrier: admission is idle while the unpolled caller
    // future still holds the JoinHandle output / real post-page Git delivery
    // guard. The bounded cleanup fence must not misjudge completion.
    let guard_wait_started = Instant::now();
    let guard_wait = wait_history_cleanup(&service, Duration::from_millis(120)).await;
    assert!(guard_wait.is_err(), "{guard_wait:?}");
    assert!(
        guard_wait_started.elapsed() < Duration::from_secs(2),
        "guard cleanup wait overran: {:?}",
        guard_wait_started.elapsed()
    );
    assert_eq!(service.history_stats().active_sessions, 1);

    // While page #2 is consumed but not yet handed to its caller, a second
    // continuation must be typed Busy (no admission, no page consumption),
    // cancel must also respect the pending owner, expiry cleanup must not
    // remove the pending session, and unrelated B requests still work.
    let stats_before_busy = service.admission_stats();
    let busy = service
        .continue_history_session(session_id)
        .await
        .unwrap_err();
    assert!(matches!(
        busy,
        RetainedServiceError::HistorySessionBusy { session_id: busy_id } if busy_id == session_id
    ));
    assert_eq!(service.admission_stats(), stats_before_busy);
    assert!(matches!(
        service.cancel_history_session(session_id),
        Err(RetainedServiceError::HistorySessionBusy { session_id: busy_id })
            if busy_id == session_id
    ));
    assert_eq!(service.history_stats().active_sessions, 1);
    assert_eq!(service.history_stats().pending_initial, 0);
    let b_while_a_pending = assert_file_generation(
        &service,
        RequestGenerationSelector::Default,
        &fx,
        &fx.gen_b,
        &fx.commit_b,
    )
    .await;
    drop(b_while_a_pending);
    assert!(matches!(
        service.release_resident(&fx.gen_a),
        Err(RetainedServiceError::Registry(
            PoolRegistryError::PoolStillReferenced { .. }
        ))
    ));

    // Resume/poll the first caller future: it commits its own pending token
    // and returns the real second commit; the session is now reusable and
    // the next continuation yields commit #3 in exact raw Git order.
    let first_response = loop {
        match first_continue.as_mut().poll(&mut cx) {
            Poll::Ready(response) => break response.unwrap(),
            Poll::Pending => tokio::time::sleep(Duration::from_millis(5)).await,
        }
    };
    assert_eq!(first_response.snapshot_id(), fx.gen_a);
    assert_eq!(first_response.generation, fx.gen_a);
    assert_eq!(first_response.value.page.recorded_commit, fx.commit_a);
    assert_eq!(
        history_commit_ids(&first_response.value.page),
        vec![expected_a[1].clone()]
    );
    assert_eq!(first_response.value.session_id, Some(session_id));
    drop(first_response);
    assert_eq!(service.history_stats().active_sessions, 1);
    let third_page = service.continue_history_session(session_id).await.unwrap();
    assert_eq!(third_page.snapshot_id(), fx.gen_a);
    assert_eq!(
        history_commit_ids(&third_page.value.page),
        vec![expected_a[2].clone()]
    );
    assert_eq!(third_page.value.session_id, Some(session_id));
    drop(third_page);

    // Second deterministic control: park a continuation whose worker consumed
    // page #4, then drop its caller future without polling it again. The guard
    // must fail closed and remove the session; a later continuation is typed
    // unavailable and no later page can jump the unconsumed delivery.
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    clock.arm_after(3, entered_tx, release_rx);
    let service_drop = Arc::clone(&service);
    let mut parked_drop =
        Box::pin(async move { service_drop.continue_history_session(session_id).await });
    assert!(matches!(parked_drop.as_mut().poll(&mut cx), Poll::Pending));
    tokio::time::timeout(Duration::from_secs(10), entered_rx)
        .await
        .expect("drop-control worker did not reach post-page gate")
        .unwrap();
    release_tx.send(()).unwrap();
    wait_admission_idle(&service).await;
    assert_eq!(service.history_stats().active_sessions, 1);
    let retained_guard_started = Instant::now();
    let retained_guard = wait_history_cleanup(&service, Duration::from_millis(120)).await;
    assert!(retained_guard.is_err(), "{retained_guard:?}");
    assert!(
        retained_guard_started.elapsed() < Duration::from_secs(2),
        "retained guard cleanup wait overran: {:?}",
        retained_guard_started.elapsed()
    );
    assert!(matches!(
        service.continue_history_session(session_id).await,
        Err(RetainedServiceError::HistorySessionBusy { .. })
    ));
    drop(parked_drop);
    wait_history_cleanup(&service, HISTORY_CLEANUP_TIMEOUT)
        .await
        .unwrap();
    assert_eq!(service.history_stats().pending_initial, 0);
    assert!(matches!(
        service.continue_history_session(session_id).await,
        Err(RetainedServiceError::HistorySessionUnavailable { .. })
    ));
    assert!(!service.cancel_history_session(session_id).unwrap());
    // The dropped delivery guard removes the session before it finishes
    // releasing the token/dropping its session Arc; gauges alone do not prove
    // the captured pool Arc is gone, so use the bounded pool-release fence.
    assert!(
        release_resident_when_unreferenced(&service, &fx.gen_a, HISTORY_CLEANUP_TIMEOUT)
            .await
            .unwrap()
    );
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    assert_eq!(lease_count(&fx.index, &fx.gen_b), 1);

    // Concurrent double cancel: the first cancel pauses while holding the
    // session state lock (injectable clock at last_used_ms refresh). A second
    // cancel must fail fast with typed Busy (no runtime block and no second
    // Ok(true)); after the first finishes removing, a later cancel is false.
    let pinned_a = service.pin_generation(&fx.gen_a).unwrap();
    drop(pinned_a);
    let opened_cancel = service
        .open_history_session(
            RequestGenerationSelector::Pinned(fx.gen_a.clone()),
            TARGET,
            1,
        )
        .await
        .unwrap();
    let cancel_session = opened_cancel.value.session_id.expect("A has more pages");
    drop(opened_cancel);
    assert_eq!(service.history_stats().active_sessions, 1);
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    // cancel: lookup_session now(), then state-held last_used_ms now().
    clock.arm_after(2, entered_tx, release_rx);
    let service_cancel = Arc::clone(&service);
    let first_cancel =
        tokio::task::spawn_blocking(move || service_cancel.cancel_history_session(cancel_session));
    tokio::time::timeout(Duration::from_secs(10), entered_rx)
        .await
        .expect("first cancel did not reach held-lock clock gate")
        .unwrap();
    let second_cancel_started = Instant::now();
    let second_cancel = service.cancel_history_session(cancel_session);
    assert!(matches!(
        second_cancel,
        Err(RetainedServiceError::HistorySessionBusy { session_id: busy_id })
            if busy_id == cancel_session
    ));
    assert!(
        second_cancel_started.elapsed() < Duration::from_millis(100),
        "second cancel blocked runtime thread: {:?}",
        second_cancel_started.elapsed()
    );
    assert_eq!(service.history_stats().active_sessions, 1);
    release_tx.send(()).unwrap();
    let first_cancel_result = tokio::time::timeout(Duration::from_secs(10), first_cancel)
        .await
        .expect("first cancel timed out")
        .unwrap()
        .unwrap();
    assert!(first_cancel_result);
    assert_eq!(service.history_stats().active_sessions, 0);
    assert!(!service.cancel_history_session(cancel_session).unwrap());
    assert!(service.release_resident(&fx.gen_a).unwrap());
    assert_eq!(lease_count(&fx.index, &fx.gen_a), 0);
    let clock_errors = clock.take_errors();
    assert!(clock_errors.is_empty(), "{clock_errors:?}");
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
