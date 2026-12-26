//! Controlled retained-generation activation via CURRENT compare-and-swap (#34).
//!
//! This is a local administrator operation: an explicit existing retained
//! generation is selected only when CURRENT exactly matches the caller's
//! expected generation while the existing cross-process builder lock is held.
//! It does not build, import, delete, garbage-collect, or hot-reload a running
//! server. Atomic replacement of CURRENT gives atomic visibility only; it does
//! not claim power-loss durability (no directory fsync) unless the platform's
//! rename happens to provide it.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::Value;

use crate::pipeline::{BuildLock, INDEX_FORMAT};
use crate::search::{validate_generation_id, Searcher};
use crate::segments::{doc_states, is_safe_component, segment_refs};

static STAGING_COUNTER: AtomicU64 = AtomicU64::new(1);

const ACTIVATION_NOTE: &str = "CURRENT is replaced atomically for visibility only; already-running readers and servers are not hot-reloaded; only newly started readers using CURRENT observe the new generation; no power-loss durability guarantee is claimed.";

#[derive(Debug, Clone)]
pub struct ActivationOptions {
    pub index_dir: PathBuf,
    pub expected_current: String,
    pub generation: String,
    /// Explicit mutation gate: without `true` the operation fails without
    /// reading or modifying CURRENT.
    pub apply: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActivationReport {
    pub schema_version: u64,
    pub kind: &'static str,
    pub previous_generation: String,
    pub new_generation: String,
    pub noop: bool,
    pub pointer_updated: bool,
    pub atomic_visibility_only: bool,
    pub durable_across_power_loss: bool,
    pub running_readers_hot_reloaded: bool,
    pub newly_started_readers_only: bool,
    pub note: &'static str,
}

impl ActivationReport {
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).expect("activation report serializes")
    }
}

fn validate_activation_component(label: &str, value: &str) -> Result<()> {
    if value.is_empty() {
        bail!("{label} is required and must be non-empty");
    }
    if value.trim() != value || value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("{label} {value:?} must not contain whitespace or control characters (no trimming is performed)");
    }
    if value == "CURRENT" {
        bail!("{label} must not be reserved name CURRENT (no implicit pointer selection)");
    }
    if !is_safe_component(value) {
        bail!(
            "invalid {label} {value:?}: expected one safe relative path component (no separators, '.', '..', absolute paths, drive letters or NUL)"
        );
    }
    validate_generation_id(value).with_context(|| format!("invalid {label} {value:?}"))?;
    Ok(())
}

fn require_real_dir(path: &Path, description: &str) -> Result<()> {
    let meta = fs::symlink_metadata(path).with_context(|| {
        format!(
            "{description} is missing or unreadable ({})",
            path.display()
        )
    })?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        bail!(
            "{description} must be a real directory, not a symlink or other non-directory ({})",
            path.display()
        );
    }
    Ok(())
}

fn require_regular_file(path: &Path, description: &str) -> Result<()> {
    let meta = fs::symlink_metadata(path).with_context(|| {
        format!(
            "{description} is missing or unreadable ({})",
            path.display()
        )
    })?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        bail!(
            "{description} must be a regular file, not a symlink or other non-file ({})",
            path.display()
        );
    }
    Ok(())
}

fn read_current_exact(index_dir: &Path) -> Result<String> {
    let current_path = index_dir.join("CURRENT");
    require_regular_file(&current_path, "CURRENT pointer")?;
    let bytes = fs::read(&current_path)
        .with_context(|| format!("read CURRENT pointer {}", current_path.display()))?;
    let current = String::from_utf8(bytes).with_context(|| {
        format!(
            "CURRENT pointer is not valid UTF-8: {}",
            current_path.display()
        )
    })?;
    if current.is_empty() {
        bail!("CURRENT pointer is empty; refusing to activate");
    }
    validate_activation_component("CURRENT pointer", &current)
        .context("CURRENT pointer is corrupt; refusing to activate")?;
    Ok(current)
}

fn require_existing_index(index_dir: &Path) -> Result<()> {
    let meta = fs::metadata(index_dir).with_context(|| {
        format!(
            "index directory is missing or unreadable: {}",
            index_dir.display()
        )
    })?;
    if !meta.is_dir() {
        bail!(
            "index path is not a directory: {}; refusing to create or activate an unknown index",
            index_dir.display()
        );
    }
    require_real_dir(
        &index_dir.join("generations"),
        "index generations directory",
    )?;
    // CURRENT must already exist as a regular file; activation never creates
    // an index directory or an implicit pointer.
    read_current_exact(index_dir)?;
    let lock_path = index_dir.join(".lock.sqlite");
    if fs::symlink_metadata(&lock_path).is_ok() {
        require_regular_file(&lock_path, "builder lock file")?;
    }
    Ok(())
}

fn check_existing_sidecar_readable(path: &Path, description: &str) -> Result<()> {
    let mut file = File::open(path).with_context(|| {
        format!(
            "{description} is not readable by the current effective user ({})",
            path.display()
        )
    })?;
    let mut probe = [0u8; 1];
    file.read(&mut probe)
        .with_context(|| format!("{description} read probe failed ({})", path.display()))?;
    Ok(())
}

/// Production readers open SQLite with plain READ_ONLY (which reads a
/// non-empty WAL), while the immutable preflight loader uses
/// `mode=ro&immutable=1` (which ignores WAL). To keep preflight and normal
/// readers on the same checkpointed view without writing/checkpointing WAL or
/// SHM, accept only an absent or zero-length WAL; any non-empty WAL, symlink,
/// non-regular entry or unreadable metadata fails closed in-lock. Returns
/// whether a WAL exists (for the missing-sidecar directory check below).
fn reject_uncheckpointed_generation_wal(generation_dir: &Path, generation: &str) -> Result<bool> {
    let wal_path = generation_dir.join("index.sqlite-wal");
    match fs::symlink_metadata(&wal_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                bail!(
                    "generation '{generation}' has an unsafe index.sqlite-wal (must be a regular file or absent; symlinks/non-files rejected): {}",
                    wal_path.display()
                );
            }
            let len = meta.len();
            if len > 0 {
                bail!(
                    "generation '{generation}' has a non-empty uncheckpointed index.sqlite-wal ({len} bytes); refusing to activate because the immutable preflight view may differ from normal read-only readers; close/checkpoint writers first"
                );
            }
            check_existing_sidecar_readable(
                &wal_path,
                &format!("generation '{generation}' index.sqlite-wal"),
            )?;
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| {
            format!(
                "stat generation '{generation}' index.sqlite-wal {}",
                wal_path.display()
            )
        }),
    }
}

fn check_generation_shm_readable(generation_dir: &Path, generation: &str) -> Result<bool> {
    let shm_path = generation_dir.join("index.sqlite-shm");
    match fs::symlink_metadata(&shm_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                bail!(
                    "generation '{generation}' has an unsafe index.sqlite-shm (must be a regular file or absent; symlinks/non-files rejected): {}",
                    shm_path.display()
                );
            }
            check_existing_sidecar_readable(
                &shm_path,
                &format!("generation '{generation}' index.sqlite-shm"),
            )?;
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| {
            format!(
                "stat generation '{generation}' index.sqlite-shm {}",
                shm_path.display()
            )
        }),
    }
}

#[cfg(unix)]
fn directory_allows_sidecar_creation(dir: &Path) -> Result<bool> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c_path = CString::new(dir.as_os_str().as_bytes())
        .map_err(|_| anyhow::anyhow!("directory path contains NUL: {}", dir.display()))?;
    // Real kernel access check under the current process credentials (not a
    // mode-bit or root-role guess); no probe file is created.
    Ok(unsafe { libc::access(c_path.as_ptr(), libc::W_OK | libc::X_OK) == 0 })
}

#[cfg(windows)]
fn directory_allows_sidecar_creation(dir: &Path) -> Result<bool> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_ADD_FILE: u32 = 0x0002;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    // Open a directory handle requesting file-add access without creating any
    // probe file; this performs the same effective-user ACL check as a writer.
    match OpenOptions::new()
        .access_mode(FILE_ADD_FILE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)
    {
        Ok(_handle) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => Ok(false),
        Err(error) => Err(error)
            .with_context(|| format!("check directory sidecar access for {}", dir.display())),
    }
}

#[cfg(not(any(unix, windows)))]
fn directory_allows_sidecar_creation(dir: &Path) -> Result<bool> {
    Ok(fs::metadata(dir)
        .map(|meta| !meta.permissions().readonly())
        .unwrap_or(false))
}

/// Validate existing WAL/SHM sidecars for normal-reader compatibility and, when
/// a sidecar is missing, require that the target generation directory is
/// writable/searchable by the current effective local user because a plain
/// SQLite READ_ONLY reader may need to create the missing sidecars. This
/// deliberately does not probe by creating WAL/SHM files and does not claim
/// anything about a different service UID's permissions.
fn ensure_generation_sqlite_sidecars_usable(generation_dir: &Path, generation: &str) -> Result<()> {
    let wal_present = reject_uncheckpointed_generation_wal(generation_dir, generation)?;
    let shm_present = check_generation_shm_readable(generation_dir, generation)?;
    if !wal_present || !shm_present {
        let allowed = directory_allows_sidecar_creation(generation_dir).with_context(|| {
            format!(
                "check sidecar creation access for generation '{generation}' directory {}",
                generation_dir.display()
            )
        })?;
        if !allowed {
            bail!(
                "generation '{generation}' directory is not writable/searchable by the current effective user ({}); normal SQLite readers may need to create missing WAL/SHM sidecars; refusing to activate (different service UID permissions are outside local preflight)",
                generation_dir.display()
            );
        }
    }
    Ok(())
}

fn preflight_target_generation(index_dir: &Path, generation: &str) -> Result<()> {
    validate_activation_component("target generation", generation)?;
    let generations_dir = index_dir.join("generations");
    require_real_dir(&generations_dir, "index generations directory")?;
    let target_dir = generations_dir.join(generation);
    require_real_dir(&target_dir, &format!("generation '{generation}' directory"))?;
    let manifest_path = target_dir.join("manifest.json");
    require_regular_file(
        &manifest_path,
        &format!("generation '{generation}' manifest.json"),
    )?;
    require_regular_file(
        &target_dir.join("index.sqlite"),
        &format!("generation '{generation}' index.sqlite"),
    )?;
    ensure_generation_sqlite_sidecars_usable(&target_dir, generation)?;

    let manifest: Value = serde_json::from_slice(
        &fs::read(&manifest_path)
            .with_context(|| format!("read generation '{generation}' manifest.json"))?,
    )
    .with_context(|| format!("parse generation '{generation}' manifest.json"))?;
    let manifest_generation = manifest.get("generation").and_then(Value::as_str);
    if manifest_generation != Some(generation) {
        bail!(
            "generation '{generation}' manifest mismatch: manifest declares {:?}",
            manifest_generation
        );
    }
    let format = manifest
        .get("format")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            anyhow::anyhow!("generation '{generation}' manifest has no numeric format")
        })?;
    if format != INDEX_FORMAT as u64 {
        bail!(
            "generation '{generation}' has unsupported index format {format} (expected {INDEX_FORMAT})"
        );
    }

    // Validate referenced segment/doc_state metadata and reject symlinked or
    // non-regular dependency paths before the immutable loader follows them.
    let segments = segment_refs(&manifest, generation)
        .with_context(|| format!("generation '{generation}' segment references"))?;
    doc_states(&manifest).with_context(|| format!("generation '{generation}' doc_states"))?;
    for segment in segments {
        if !is_safe_component(&segment.name) || !is_safe_component(&segment.generation) {
            bail!(
                "generation '{generation}' has an unsafe segment reference '{}':{}",
                segment.generation,
                segment.name
            );
        }
        let seg_dir = generations_dir.join(&segment.generation);
        require_real_dir(
            &seg_dir,
            &format!(
                "generation '{generation}' segment generation '{}' directory",
                segment.generation
            ),
        )?;
        require_regular_file(
            &seg_dir.join(&segment.name),
            &format!(
                "generation '{generation}' segment '{}':{}",
                segment.generation, segment.name
            ),
        )?;
    }

    let content = manifest
        .get("content")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "generation '{generation}' manifest has missing/unsupported content block"
            )
        })?;
    if let Some(default) = content.get("default") {
        let default = default.as_str().ok_or_else(|| {
            anyhow::anyhow!("generation '{generation}' content.default is not a string")
        })?;
        if !is_safe_component(default) {
            bail!("generation '{generation}' has unsafe content.default {default:?}");
        }
    }
    let packs = content
        .get("packs")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            anyhow::anyhow!("generation '{generation}' content.packs is not an array")
        })?;
    for pack in packs {
        let object = pack.as_object().ok_or_else(|| {
            anyhow::anyhow!("generation '{generation}' has a non-object content pack entry")
        })?;
        let id = object
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| anyhow::anyhow!("generation '{generation}' content pack has no id"))?;
        let file = object.get("file").and_then(Value::as_str).ok_or_else(|| {
            anyhow::anyhow!("generation '{generation}' content pack '{id}' has no file")
        })?;
        if !is_safe_component(file) {
            bail!("generation '{generation}' has unsafe content pack file {file:?}");
        }
        let pack_generation = match object.get("generation") {
            None | Some(Value::Null) => generation,
            Some(Value::String(value)) => value.as_str(),
            Some(_) => {
                bail!("generation '{generation}' content pack '{id}' has a non-string generation")
            }
        };
        if !is_safe_component(pack_generation) {
            bail!(
                "generation '{generation}' has unsafe content pack generation {pack_generation:?}"
            );
        }
        let pack_dir = generations_dir.join(pack_generation);
        require_real_dir(
            &pack_dir,
            &format!(
                "generation '{generation}' content pack generation '{pack_generation}' directory"
            ),
        )?;
        require_regular_file(
            &pack_dir.join(file),
            &format!("generation '{generation}' content pack '{id}' ({pack_generation}/{file})"),
        )?;
    }

    // Existing immutable loader validates real manifest format, SQLite format
    // and generation binding, segment payloads, content pack ranges and file
    // metadata using mode=ro&immutable=1 (never creates WAL/SHM or writes the
    // index). This is structural/readability preflight, not a full byte hash
    // re-scan of every content pack byte or a source workspace read.
    let searcher =
        Searcher::open_generation_immutable(index_dir, generation).with_context(|| {
            format!("preflight retained generation '{generation}' with immutable loader")
        })?;
    drop(searcher);
    Ok(())
}

struct StagingGuard {
    path: PathBuf,
    active: bool,
}

impl StagingGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn create_staging_temp(index_dir: &Path) -> Result<(PathBuf, File, StagingGuard)> {
    for _ in 0..1000u32 {
        let sequence = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = index_dir.join(format!(
            ".CURRENT.activate-{}-{sequence}.tmp",
            std::process::id()
        ));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path.clone(), file, StagingGuard::new(path))),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "create exclusive activation staging file in {}",
                        index_dir.display()
                    )
                })
            }
        }
    }
    bail!(
        "could not allocate a unique activation staging file in {}",
        index_dir.display()
    )
}

#[cfg(test)]
mod test_hooks {
    use std::sync::atomic::{AtomicBool, Ordering};

    static FAIL_RENAME: AtomicBool = AtomicBool::new(false);

    pub(super) fn arm_rename_failure() {
        FAIL_RENAME.store(true, Ordering::SeqCst);
    }

    pub(super) fn take_rename_failure() -> bool {
        FAIL_RENAME.swap(false, Ordering::SeqCst)
    }
}

#[cfg(test)]
fn maybe_fail_rename() -> Result<()> {
    if test_hooks::take_rename_failure() {
        bail!("injected CURRENT rename failure (test-only)");
    }
    Ok(())
}

#[cfg(not(test))]
fn maybe_fail_rename() -> Result<()> {
    Ok(())
}

/// Atomically activate an existing retained generation when CURRENT exactly
/// matches `expected_current`, using the existing cross-process writer lock.
pub fn activate_generation(opts: &ActivationOptions) -> Result<ActivationReport> {
    if !opts.apply {
        bail!("--apply is required for activation; CURRENT was not modified");
    }
    validate_activation_component("expected-current", &opts.expected_current)?;
    validate_activation_component("target generation", &opts.generation)?;

    // Reject unknown/non-index paths before BuildLock can create a directory.
    require_existing_index(&opts.index_dir)?;
    let _lock = BuildLock::acquire(&opts.index_dir)?;

    // First check inside the lock: CURRENT must exist, be valid, and exactly
    // match the caller's expected generation (no trimming/normalization).
    let current = read_current_exact(&opts.index_dir)?;
    if current != opts.expected_current {
        bail!(
            "expected-current mismatch: CURRENT is '{current}', expected '{}'; refusing to activate",
            opts.expected_current
        );
    }

    // Preflight the target while the writer lock is held. This is read-only
    // and performs no WAL/SHM, manifest, pack, SQLite or generation writes.
    preflight_target_generation(&opts.index_dir, &opts.generation)?;

    if opts.generation == current {
        return Ok(ActivationReport {
            schema_version: 1,
            kind: "openxref-activate-generation",
            previous_generation: current.clone(),
            new_generation: current,
            noop: true,
            pointer_updated: false,
            atomic_visibility_only: true,
            durable_across_power_loss: false,
            running_readers_hot_reloaded: false,
            newly_started_readers_only: true,
            note: ACTIVATION_NOTE,
        });
    }

    let (temp_path, mut file, mut guard) = create_staging_temp(&opts.index_dir)?;
    file.write_all(opts.generation.as_bytes())
        .context("write activation staging file")?;
    file.flush().context("flush activation staging file")?;
    drop(file);

    // Second expected check immediately before replacement (still under lock);
    // also re-check the target WAL immediately before the pointer swap.
    let current_before_replace = read_current_exact(&opts.index_dir)?;
    if current_before_replace != opts.expected_current {
        bail!(
            "CURRENT changed before activation replace (now '{current_before_replace}', expected '{}'); refusing to activate",
            opts.expected_current
        );
    }
    ensure_generation_sqlite_sidecars_usable(
        &opts.index_dir.join("generations").join(&opts.generation),
        &opts.generation,
    )?;

    maybe_fail_rename()?;
    fs::rename(&temp_path, opts.index_dir.join("CURRENT"))
        .context("atomically replace CURRENT with activation staging file")?;
    guard.disarm();

    Ok(ActivationReport {
        schema_version: 1,
        kind: "openxref-activate-generation",
        previous_generation: current,
        new_generation: opts.generation.clone(),
        noop: false,
        pointer_updated: true,
        atomic_visibility_only: true,
        durable_across_power_loss: false,
        running_readers_hot_reloaded: false,
        newly_started_readers_only: true,
        note: ACTIVATION_NOTE,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::{build_index, IndexOptions};

    fn write(root: &Path, rel: &str, content: &str) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn build(root: &Path, index: &Path) -> String {
        let report = build_index(&IndexOptions::new(root, index)).unwrap();
        assert!(!report.noop);
        fs::read_to_string(index.join("CURRENT"))
            .unwrap()
            .trim()
            .to_string()
    }

    fn tree_snapshot(root: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
        fn walk(root: &Path, rel: &Path, out: &mut std::collections::BTreeMap<String, Vec<u8>>) {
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
        let mut out = std::collections::BTreeMap::new();
        walk(root, Path::new(""), &mut out);
        out
    }

    #[test]
    fn activation_validation_noop_preflight_failures_and_staging_cleanup() {
        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        write(root.path(), "a.c", "int a(void) { return 1; }\n");
        let gen_a = build(root.path(), idx.path());
        write(root.path(), "a.c", "int a(void) { return 2; }\n");
        let gen_b = build(root.path(), idx.path());
        let current_b = fs::read(idx.path().join("CURRENT")).unwrap();
        let generations_before = tree_snapshot(&idx.path().join("generations"));

        // Validation/apply gating before any mutation.
        let base = |expected: &str, generation: &str, apply: bool| ActivationOptions {
            index_dir: idx.path().to_path_buf(),
            expected_current: expected.to_string(),
            generation: generation.to_string(),
            apply,
        };
        for (expected, generation, apply, needle) in [
            (&gen_b[..], &gen_a[..], false, "--apply is required"),
            ("", gen_a.as_str(), true, "expected-current"),
            (
                "../escape",
                gen_a.as_str(),
                true,
                "invalid expected-current",
            ),
            (
                gen_b.as_str(),
                "../escape",
                true,
                "invalid target generation",
            ),
            (gen_b.as_str(), "a/b", true, "invalid target generation"),
            (gen_b.as_str(), "/abs", true, "invalid target generation"),
            (gen_b.as_str(), "CURRENT", true, "reserved name CURRENT"),
            (gen_b.as_str(), " gen", true, "whitespace"),
            (gen_b.as_str(), "gen\n", true, "whitespace"),
            (&gen_a[..], &gen_b[..], true, "expected-current mismatch"),
            (gen_b.as_str(), "gen-missing", true, "gen-missing"),
        ] {
            let error = activate_generation(&base(expected, generation, apply))
                .expect_err("negative activation must fail");
            let message = format!("{error:#}");
            assert!(
                message.contains(needle),
                "expected {needle:?} in: {message}"
            );
            assert_eq!(fs::read(idx.path().join("CURRENT")).unwrap(), current_b);
        }

        // Unknown index path: never create a directory.
        let missing_idx = root.path().join("does-not-exist");
        let error = activate_generation(&ActivationOptions {
            index_dir: missing_idx.clone(),
            expected_current: gen_b.clone(),
            generation: gen_a.clone(),
            apply: true,
        })
        .expect_err("missing index must fail");
        assert!(
            format!("{error:#}").contains("index directory is missing"),
            "{error:#}"
        );
        assert!(!missing_idx.exists());

        // A->A no-op validates target but never rewrites CURRENT bytes.
        let noop = activate_generation(&base(&gen_b, &gen_b, true)).unwrap();
        assert!(noop.noop);
        assert!(!noop.pointer_updated);
        assert_eq!(noop.previous_generation, gen_b);
        assert_eq!(noop.new_generation, gen_b);
        assert_eq!(fs::read(idx.path().join("CURRENT")).unwrap(), current_b);
        assert!(!noop.running_readers_hot_reloaded);
        assert!(noop.newly_started_readers_only);
        assert!(!noop.durable_across_power_loss);

        // Pre-create stale staging-prefix entries (including real symlinks on
        // Unix pointing outside) plus CURRENT.tmp; activation must skip them
        // without following/overwriting and must clean its own temp on failure.
        let sentinel = root.path().join("outside-sentinel.txt");
        fs::write(&sentinel, b"do-not-touch").unwrap();
        let stale_current_tmp = idx.path().join("CURRENT.tmp");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&sentinel, &stale_current_tmp).unwrap();
            for sequence in 1..=16u64 {
                let stale = idx.path().join(format!(
                    ".CURRENT.activate-{}-{sequence}.tmp",
                    std::process::id()
                ));
                std::os::unix::fs::symlink(&sentinel, stale).unwrap();
            }
        }
        #[cfg(not(unix))]
        {
            fs::write(&stale_current_tmp, b"stale-current-tmp").unwrap();
            for sequence in 1..=16u64 {
                let stale = idx.path().join(format!(
                    ".CURRENT.activate-{}-{sequence}.tmp",
                    std::process::id()
                ));
                fs::write(&stale, format!("stale-{sequence}")).unwrap();
            }
        }
        let sentinel_before = fs::read(&sentinel).unwrap();

        // Test-only rename failure: CURRENT stays B, temp is cleaned up, and
        // stale staging-prefix entries/sentinel remain untouched.
        test_hooks::arm_rename_failure();
        let error = activate_generation(&base(&gen_b, &gen_a, true))
            .expect_err("injected rename failure must fail activation");
        assert!(
            format!("{error:#}").contains("injected CURRENT rename failure"),
            "{error:#}"
        );
        assert_eq!(fs::read(idx.path().join("CURRENT")).unwrap(), current_b);
        assert_eq!(fs::read(&sentinel).unwrap(), sentinel_before);
        #[cfg(unix)]
        {
            assert!(fs::symlink_metadata(&stale_current_tmp)
                .unwrap()
                .file_type()
                .is_symlink());
            for sequence in 1..=16u64 {
                let stale = idx.path().join(format!(
                    ".CURRENT.activate-{}-{sequence}.tmp",
                    std::process::id()
                ));
                assert!(fs::symlink_metadata(stale)
                    .unwrap()
                    .file_type()
                    .is_symlink());
            }
        }
        // Our own temporary (sequence 17 after skipping 1..=16) was removed.
        let own_temp = idx
            .path()
            .join(format!(".CURRENT.activate-{}-17.tmp", std::process::id()));
        assert!(!own_temp.exists());
        // Preflight must not create/change any WAL/SHM or generation/pack file.
        assert_eq!(
            tree_snapshot(&idx.path().join("generations")),
            generations_before
        );
        assert_eq!(fs::read(idx.path().join("CURRENT")).unwrap(), current_b);

        // Recovery: the next healthy activation succeeds (sequence 18) and
        // leaves stale prefix entries/sentinel untouched.
        let report = activate_generation(&base(&gen_b, &gen_a, true)).unwrap();
        assert!(!report.noop);
        assert!(report.pointer_updated);
        assert_eq!(report.previous_generation, gen_b);
        assert_eq!(report.new_generation, gen_a);
        assert_eq!(
            fs::read(idx.path().join("CURRENT")).unwrap(),
            gen_a.as_bytes()
        );
        assert_eq!(fs::read(&sentinel).unwrap(), sentinel_before);
        #[cfg(unix)]
        {
            assert!(fs::symlink_metadata(&stale_current_tmp)
                .unwrap()
                .file_type()
                .is_symlink());
        }
        assert!(!own_temp.exists());
        assert!(!idx
            .path()
            .join(format!(".CURRENT.activate-{}-18.tmp", std::process::id()))
            .exists());
        // Pointer-only change: every generation/pack/WAL/SHM byte is unchanged.
        assert_eq!(
            tree_snapshot(&idx.path().join("generations")),
            generations_before
        );
    }
}
