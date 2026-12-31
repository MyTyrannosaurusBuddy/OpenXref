//! Read-only retained-generation dependency and disk diagnostic plan (#34).
//!
//! This module never deletes or modifies CURRENT, catalogs, generation
//! directories, segments, or content packs. It computes a conservative
//! dependency closure from CURRENT plus explicitly requested retained roots
//! and fails closed on corrupt, incomplete, unsupported, or in-progress
//! indexes. Orphan generations are diagnostic candidates only: active reader
//! information is unavailable, so the result is never an actionable cleanup
//! list.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use walkdir::WalkDir;

use crate::pipeline::INDEX_FORMAT;
use crate::search::validate_generation_id;
use crate::segments::{doc_states, is_safe_component, segment_refs};

/// Advisory local-process reader lease directory. Lease files are created only
/// by explicit retained readers, never by the read-only diagnostic command.
const READER_LEASE_DIR: &str = ".reader-leases";
const READER_LEASE_KIND: &str = "openxref-reader-lease";
const READER_LEASE_SCHEMA_VERSION: u64 = 1;
static READER_LEASE_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
enum ReaderLeasePathBinding {
    Bound,
    Missing(std::io::Error),
    Different,
    Unverifiable(std::io::Error),
}

/// Confirm that the visible lease path still resolves to the open file
/// descriptor we created and locked. A concurrent ReaderLease::drop can remove
/// the empty generation/registry directories; on macOS APFS an open/new-file
/// race was observed where acquire returned success even though the visible
/// path was already gone. Never guess: compare real open-handle identity and
/// let acquire retry a fresh unique path when detached.
fn verify_reader_lease_path(file: &fs::File, path: &Path) -> ReaderLeasePathBinding {
    // same-file compares real open-handle identity on both Unix (dev/ino) and
    // Windows (volume serial + file index), keeping both handles alive through
    // the comparison. Windows size/mtime attributes are mutable metadata and
    // are not used.
    let fd_handle = match file.try_clone() {
        Ok(clone) => match same_file::Handle::from_file(clone) {
            Ok(handle) => handle,
            Err(error) => return ReaderLeasePathBinding::Unverifiable(error),
        },
        Err(error) => return ReaderLeasePathBinding::Unverifiable(error),
    };
    match same_file::Handle::from_path(path) {
        Ok(path_handle) => {
            if fd_handle == path_handle {
                ReaderLeasePathBinding::Bound
            } else {
                ReaderLeasePathBinding::Different
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            ReaderLeasePathBinding::Missing(error)
        }
        Err(error) => ReaderLeasePathBinding::Unverifiable(error),
    }
}

/// Remove only the lease file that is still bound to our locked descriptor.
/// On identity mismatch the visible path may belong to another lease, so keep
/// it untouched (strictly protect other leases).
fn remove_reader_lease_path_if_bound(file: &fs::File, path: &Path) -> bool {
    if matches!(
        verify_reader_lease_path(file, path),
        ReaderLeasePathBinding::Bound
    ) {
        // Remove while the original handle is still open (and locked by the
        // caller when lock/write succeeded). If the visible name no longer
        // proves our identity, leave it untouched: an unlocked stale marker is
        // safer than deleting another owner's file.
        fs::remove_file(path).is_ok()
    } else {
        false
    }
}

fn is_transient_lease_directory_race(error: &std::io::Error) -> bool {
    if matches!(
        error.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::AlreadyExists
    ) {
        return true;
    }
    // macOS APFS can surface EINVAL when the empty lease directory disappears
    // concurrently with create_dir_all/open. Linux only surfaces ENOENT/EEXIST
    // in the same concurrent removal race, so keep the EINVAL retry
    // macOS-specific. Windows delete-pending can surface ERROR_ACCESS_DENIED
    // (5) or the sharing/delete-pending codes below.
    if cfg!(target_os = "macos") && error.raw_os_error() == Some(22) {
        return true;
    }
    cfg!(windows)
        && (error.kind() == std::io::ErrorKind::PermissionDenied
            || matches!(error.raw_os_error(), Some(32) | Some(303)))
}

/// Explicit retained-generation reader lease. Creation is local and
/// advisory: an exclusive OS file lock is held for the lifetime of this
/// handle, so diagnostics can distinguish an active local process from a stale
/// lease left by an abnormal exit. No distributed lock, no deletion, and never
/// modifies CURRENT or generations.
#[derive(Debug)]
pub struct ReaderLease {
    path: PathBuf,
    file: Option<fs::File>,
    generation: String,
    lease_id: String,
    pid: u32,
}

impl ReaderLease {
    pub fn acquire(index_dir: &Path, generation: &str) -> Result<Self> {
        Self::acquire_with_verifier(index_dir, generation, verify_reader_lease_path)
    }

    fn acquire_with_verifier<F>(
        index_dir: &Path,
        generation: &str,
        mut verify_path: F,
    ) -> Result<Self>
    where
        F: FnMut(&fs::File, &Path) -> ReaderLeasePathBinding,
    {
        validate_generation_id(generation)?;
        let leases_dir = index_dir.join(READER_LEASE_DIR);
        let generation_dir = leases_dir.join(generation);
        let pid = std::process::id();
        let now_nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        // A concurrent ReaderLease::drop removes its lease file and then tries
        // to remove the now-empty generation and registry directories. Retry
        // within the bounded attempt budget when create_dir_all or create_new
        // observes an empty directory disappearing between calls. Callers that
        // intentionally degrade to unleased serving keep their existing
        // semantics.
        let mut last_retryable_error: Option<(String, std::io::Error)> = None;
        for attempt in 0..1000u64 {
            if let Err(error) = fs::create_dir_all(&generation_dir) {
                if is_transient_lease_directory_race(&error) {
                    last_retryable_error = Some((
                        format!("create reader lease directory {}", generation_dir.display()),
                        error,
                    ));
                    std::thread::yield_now();
                    continue;
                }
                return Err(error).with_context(|| {
                    format!("create reader lease directory {}", generation_dir.display())
                });
            }
            let sequence = READER_LEASE_COUNTER.fetch_add(1, Ordering::Relaxed);
            let lease_id = format!("{pid}-{now_nanos}-{sequence}-{attempt}");
            let path = generation_dir.join(format!("{lease_id}.lease"));
            let mut file = match fs::OpenOptions::new()
                .create_new(true)
                .read(true)
                .write(true)
                .open(&path)
            {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) if is_transient_lease_directory_race(&error) => {
                    last_retryable_error =
                        Some((format!("create reader lease {}", path.display()), error));
                    std::thread::yield_now();
                    continue;
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("create reader lease {}", path.display()))
                }
            };
            if let Err(error) = file.lock() {
                let removed = remove_reader_lease_path_if_bound(&file, &path);
                let _ = file.unlock();
                drop(file);
                if removed {
                    let _ = fs::remove_dir(&generation_dir);
                    let _ = fs::remove_dir(&leases_dir);
                }
                return Err(error).with_context(|| format!("lock reader lease {}", path.display()));
            }
            // Metadata is also encoded in the path (generation directory +
            // pid-prefixed lease filename) so diagnostics can identify the
            // holder without reading a locked file (Windows denies cross-handle
            // reads while an exclusive lock is held).
            let metadata = json!({
                "schema_version": READER_LEASE_SCHEMA_VERSION,
                "kind": READER_LEASE_KIND,
                "generation": generation,
                "pid": pid,
                "lease_id": lease_id,
            });
            if let Err(error) = serde_json::to_vec(&metadata)
                .map_err(std::io::Error::other)
                .and_then(|bytes| {
                    file.write_all(&bytes)?;
                    file.flush()
                })
            {
                let removed = remove_reader_lease_path_if_bound(&file, &path);
                let _ = file.unlock();
                drop(file);
                if removed {
                    let _ = fs::remove_dir(&generation_dir);
                    let _ = fs::remove_dir(&leases_dir);
                }
                return Err(error)
                    .with_context(|| format!("write reader lease {}", path.display()));
            }
            match verify_path(&file, &path) {
                ReaderLeasePathBinding::Bound => {
                    return Ok(Self {
                        path,
                        file: Some(file),
                        generation: generation.to_string(),
                        lease_id,
                        pid,
                    });
                }
                ReaderLeasePathBinding::Missing(error) => {
                    let _ = file.unlock();
                    drop(file);
                    last_retryable_error = Some((
                        format!("verify reader lease path {}", path.display()),
                        error,
                    ));
                    std::thread::yield_now();
                    continue;
                }
                ReaderLeasePathBinding::Different => {
                    let _ = file.unlock();
                    drop(file);
                    last_retryable_error = Some((
                        format!("verify reader lease path {}", path.display()),
                        std::io::Error::new(
                            std::io::ErrorKind::AlreadyExists,
                            "visible reader lease path no longer refers to the locked file",
                        ),
                    ));
                    std::thread::yield_now();
                    continue;
                }
                ReaderLeasePathBinding::Unverifiable(error) => {
                    // The pathname metadata check failed without proving which
                    // inode currently occupies the visible name: never delete
                    // that path (it may be another lease/marker). Close our
                    // locked fd and retry a fresh unique name when the lookup
                    // error is a transient directory race.
                    let _ = file.unlock();
                    drop(file);
                    if is_transient_lease_directory_race(&error) {
                        last_retryable_error = Some((
                            format!("verify reader lease path {}", path.display()),
                            error,
                        ));
                        std::thread::yield_now();
                        continue;
                    }
                    return Err(error)
                        .with_context(|| format!("verify reader lease path {}", path.display()));
                }
            }
        }
        if let Some((context, error)) = last_retryable_error {
            return Err(error).with_context(|| context);
        }
        bail!(
            "could not allocate a unique reader lease file under {}",
            generation_dir.display()
        );
    }

    pub fn generation(&self) -> &str {
        &self.generation
    }

    pub fn lease_id(&self) -> &str {
        &self.lease_id
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ReaderLease {
    fn drop(&mut self) {
        // Verify and remove the visible path while our own handle is still
        // open and locked. Only a proven bound path is removed; if it was
        // unlinked/replaced by another owner, leave it (and its directories)
        // untouched. Ordinary local readers cooperate through unique lease
        // names; this guard protects against accidental name replacement, not
        // an adversarial external actor racing the final unlink.
        let removed = self
            .file
            .as_ref()
            .is_some_and(|file| remove_reader_lease_path_if_bound(file, &self.path));
        if let Some(file) = self.file.take() {
            let _ = file.unlock();
            drop(file);
        }
        if removed {
            if let Some(parent) = self.path.parent() {
                let _ = fs::remove_dir(parent);
                if let Some(grandparent) = parent.parent() {
                    let _ = fs::remove_dir(grandparent);
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveReaderLease {
    pub generation: String,
    pub pid: u32,
    pub lease_id: String,
}

const READER_LEASE_UNAVAILABLE_REASON: &str = "local reader lease registry is absent or unavailable; an explicit retained reader may be serving without a lease (for example on a read-only index), so active reader information cannot be proven";
const READER_REGISTRY_COVERAGE_NOTE: &str = "local reader lease registry is advisory and observed only; explicit retained readers whose lease could not be created (for example on a read-only index) are not registered, so coverage is incomplete and active_readers is an observed lower bound";
const ORPHAN_UNOBSERVED_REASON: &str = "not_observed_in_reader_registry; coverage incomplete, unregistered readers may still hold this generation";

#[derive(Debug, Default)]
struct ReaderLeaseScan {
    registry_available: bool,
    /// Advisory local leases can never prove that every retained reader is
    /// registered (a reader may have degraded to unleased serving), so
    /// coverage stays explicitly incomplete in this slice.
    coverage_complete: bool,
    active: Vec<ActiveReaderLease>,
    stale_ignored: usize,
}

/// Scan advisory local reader leases without creating/modifying anything.
/// A missing registry is reported as unavailable rather than as zero active
/// readers: a retained reader whose advisory lease could not be created must
/// not be silently treated as absent. An unlocked lease file is stale (e.g.
/// process crash); a locked file with malformed path metadata fails closed
/// rather than being ignored as reclaimable.
fn scan_reader_leases(index_dir: &Path) -> Result<ReaderLeaseScan> {
    let leases_dir = index_dir.join(READER_LEASE_DIR);
    if !leases_dir.exists() {
        return Ok(ReaderLeaseScan {
            registry_available: false,
            ..ReaderLeaseScan::default()
        });
    }
    if !leases_dir.is_dir() {
        bail!(
            "reader lease path {} is not a directory",
            leases_dir.display()
        );
    }
    let mut generation_dirs = Vec::new();
    for entry in fs::read_dir(&leases_dir)
        .with_context(|| format!("read reader lease directory {}", leases_dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_type()?.is_dir() {
            bail!(
                "unsupported entry in reader lease directory: {}",
                path.display()
            );
        }
        let generation = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("non-UTF-8 reader lease generation directory"))?;
        validate_generation_id(&generation)?;
        generation_dirs.push((generation, path));
    }
    generation_dirs.sort_by(|a, b| a.0.cmp(&b.0));
    let mut active = Vec::new();
    let mut stale_ignored = 0usize;
    for (generation, generation_dir) in generation_dirs {
        let mut files = Vec::new();
        for entry in fs::read_dir(&generation_dir)
            .with_context(|| format!("read reader lease directory {}", generation_dir.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            if !entry.file_type()?.is_file() {
                bail!(
                    "unsupported entry in reader lease generation directory: {}",
                    path.display()
                );
            }
            if path.extension().and_then(|ext| ext.to_str()) != Some("lease") {
                bail!("unsupported reader lease file name: {}", path.display());
            }
            files.push(path);
        }
        files.sort();
        for path in files {
            let file = match fs::File::open(&path) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("open reader lease {}", path.display()))
                }
            };
            match file.try_lock_shared() {
                Ok(()) => {
                    let _ = file.unlock();
                    stale_ignored += 1;
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    let lease_id = path
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                        .ok_or_else(|| {
                            anyhow::anyhow!("invalid reader lease file name {}", path.display())
                        })?
                        .to_string();
                    let mut components = lease_id.split('-');
                    let pid = components
                        .next()
                        .and_then(|pid| pid.parse::<u32>().ok())
                        .ok_or_else(|| {
                            anyhow::anyhow!("invalid reader lease file name {}", path.display())
                        })?;
                    anyhow::ensure!(
                        components.next().is_some()
                            && components.next().is_some()
                            && components.next().is_some()
                            && components.next().is_none(),
                        "invalid reader lease file name {}",
                        path.display()
                    );
                    active.push(ActiveReaderLease {
                        generation: generation.clone(),
                        pid,
                        lease_id,
                    });
                }
                Err(std::fs::TryLockError::Error(error)) => {
                    bail!("cannot probe reader lease {}: {error}", path.display());
                }
            }
        }
    }
    active.sort_by(|a, b| {
        a.generation
            .cmp(&b.generation)
            .then_with(|| a.lease_id.cmp(&b.lease_id))
            .then_with(|| a.pid.cmp(&b.pid))
    });
    Ok(ReaderLeaseScan {
        registry_available: true,
        coverage_complete: false,
        active,
        stale_ignored,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DependencyEdge {
    kind: &'static str,
    source_generation: String,
    target_generation: String,
    file: String,
    bytes: u64,
}

struct ParsedGeneration {
    bytes: u64,
    manifest_hash: String,
    sqlite_len: u64,
    edges: Vec<DependencyEdge>,
}

fn require_file(path: &Path, description: &str) -> Result<u64> {
    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("{description}: missing or unreadable ({})", path.display()))?;
    if !meta.file_type().is_file() {
        bail!(
            "{description}: expected a regular file ({})",
            path.display()
        );
    }
    Ok(meta.len())
}

fn generation_bytes(dir: &Path, generation: &str) -> Result<u64> {
    let mut total = 0u64;
    for entry in WalkDir::new(dir).follow_links(false) {
        let entry =
            entry.with_context(|| format!("walk generation '{generation}' for disk estimate"))?;
        if entry.file_type().is_file() {
            let len = entry
                .metadata()
                .with_context(|| format!("stat {}", entry.path().display()))?
                .len();
            total = total.saturating_add(len);
        }
    }
    Ok(total)
}

fn parse_generation(index_dir: &Path, generation: &str) -> Result<ParsedGeneration> {
    let generation_dir = index_dir.join("generations").join(generation);
    if !generation_dir.is_dir() {
        bail!("generation '{generation}' directory is missing");
    }
    require_file(
        &generation_dir.join("manifest.json"),
        &format!("generation '{generation}' manifest"),
    )?;
    let sqlite_len = require_file(
        &generation_dir.join("index.sqlite"),
        &format!("generation '{generation}' index.sqlite"),
    )?;
    let manifest_bytes = fs::read(generation_dir.join("manifest.json"))
        .with_context(|| format!("read generation '{generation}' manifest"))?;
    let manifest: Value = serde_json::from_slice(&manifest_bytes)
        .with_context(|| format!("generation '{generation}' manifest is not valid JSON"))?;
    let manifest_hash = blake3::hash(&manifest_bytes).to_hex().to_string();
    let manifest_generation = manifest
        .get("generation")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("generation '{generation}' manifest has no generation"))?;
    if manifest_generation != generation {
        bail!("generation '{generation}' manifest declares generation '{manifest_generation}'");
    }
    let format = manifest
        .get("format")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            anyhow::anyhow!("generation '{generation}' manifest has no numeric format")
        })?;
    if format != INDEX_FORMAT as u64 {
        bail!(
            "generation '{generation}' has unsupported index format {format} (expected {INDEX_FORMAT}); rebuild with `xref index`"
        );
    }

    let mut edges = Vec::new();
    let segments = segment_refs(&manifest, generation)
        .with_context(|| format!("generation '{generation}' segments"))?;
    doc_states(&manifest).with_context(|| format!("generation '{generation}' doc_states"))?;
    for segment in segments {
        if !is_safe_component(&segment.name) || !is_safe_component(&segment.generation) {
            bail!(
                "generation '{generation}' has an unsafe segment reference '{}':{}",
                segment.generation,
                segment.name
            );
        }
        let path = index_dir
            .join("generations")
            .join(&segment.generation)
            .join(&segment.name);
        let bytes = require_file(
            &path,
            &format!(
                "generation '{generation}' segment '{}':{}",
                segment.generation, segment.name
            ),
        )?;
        edges.push(DependencyEdge {
            kind: "segment",
            source_generation: generation.to_string(),
            target_generation: segment.generation,
            file: segment.name,
            bytes,
        });
    }

    let content = manifest
        .get("content")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "generation '{generation}' manifest has an unsupported/missing content block"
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
            anyhow::anyhow!("generation '{generation}' manifest content.packs is not an array")
        })?;
    let mut seen_pack_ids = HashSet::new();
    for pack in packs {
        let object = pack.as_object().ok_or_else(|| {
            anyhow::anyhow!("generation '{generation}' has a non-object content pack entry")
        })?;
        let id = object
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| anyhow::anyhow!("generation '{generation}' content pack has no id"))?;
        if !seen_pack_ids.insert(id.to_string()) {
            bail!("generation '{generation}' has duplicate content pack id '{id}'");
        }
        let file = object.get("file").and_then(Value::as_str).ok_or_else(|| {
            anyhow::anyhow!("generation '{generation}' content pack '{id}' has no file")
        })?;
        if !is_safe_component(file) {
            bail!("generation '{generation}' has unsafe content pack file {file:?}");
        }
        let pack_generation = match object.get("generation") {
            None | Some(Value::Null) => generation,
            Some(Value::String(generation)) => generation.as_str(),
            Some(_) => {
                bail!("generation '{generation}' content pack '{id}' has a non-string generation")
            }
        };
        if !is_safe_component(pack_generation) {
            bail!(
                "generation '{generation}' has unsafe content pack generation {pack_generation:?}"
            );
        }
        let path = index_dir
            .join("generations")
            .join(pack_generation)
            .join(file);
        let bytes = require_file(
            &path,
            &format!("generation '{generation}' content pack '{id}' ({pack_generation}/{file})"),
        )?;
        edges.push(DependencyEdge {
            kind: "content_pack",
            source_generation: generation.to_string(),
            target_generation: pack_generation.to_string(),
            file: file.to_string(),
            bytes,
        });
    }

    Ok(ParsedGeneration {
        bytes: generation_bytes(&generation_dir, generation)?,
        manifest_hash,
        sqlite_len,
        edges,
    })
}

fn list_generation_names(index_dir: &Path) -> Result<Vec<String>> {
    let generations_root = index_dir.join("generations");
    let entries = fs::read_dir(&generations_root)
        .with_context(|| format!("read {}", generations_root.display()))?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("read {}", generations_root.display()))?;
        let file_type = entry.file_type()?;
        if !file_type.is_dir() {
            bail!(
                "unexpected non-directory entry in generations: {}",
                entry.file_name().to_string_lossy()
            );
        }
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("non-UTF-8 generation directory name"))?;
        validate_generation_id(&name)?;
        names.push(name);
    }
    names.sort();
    if names.is_empty() {
        bail!("no generations found; refusing to emit a diagnostic plan");
    }
    Ok(names)
}

fn reject_hot_journal(index_dir: &Path) -> Result<()> {
    let journal_path = index_dir.join(".lock.sqlite-journal");
    if fs::symlink_metadata(&journal_path).is_ok() {
        bail!(
            "builder lock has a pending SQLite journal ({}); publication or recovery may be in progress; refusing to emit a diagnostic plan",
            journal_path.display()
        );
    }
    Ok(())
}

/// Open the existing builder lock file without write or create flags. This
/// never rolls back a hot journal or modifies the lock database; SQLITE_OPEN_READ_ONLY
/// (not immutable=1) still participates in SHARED/EXCLUSIVE lock coordination.
fn open_lock_read_only(lock_path: &Path) -> Result<rusqlite::Connection> {
    rusqlite::Connection::open_with_flags(
        lock_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| {
        anyhow::anyhow!(
            "unable to verify builder lock state in read-only mode {lock_path:?}: {error}"
        )
    })
}

fn lock_probe_failure(error: rusqlite::Error) -> anyhow::Error {
    if lock_state_is_busy(&error) {
        anyhow::anyhow!(
            "index builder/import lock is held; publication may be in progress; refusing to emit a diagnostic plan"
        )
    } else if matches!(
        &error,
        rusqlite::Error::SqliteFailure(inner, _)
            if inner.code == rusqlite::ErrorCode::ReadOnly
                || inner.code == rusqlite::ErrorCode::DatabaseCorrupt
    ) {
        anyhow::anyhow!(
            "builder lock state requires recovery (read-only rollback/hot journal); refusing to emit a diagnostic plan: {error}"
        )
    } else {
        anyhow::anyhow!("unable to verify builder lock state: {error}")
    }
}

/// Holds a read-only SQLite transaction (SHARED lock) on an existing builder
/// lock file while the final consistency validation runs. A concurrent
/// builder/import using the normal `BEGIN EXCLUSIVE` protocol either already
/// held the lock (our probe fails closed with BUSY/LOCKED) or is rejected by
/// SQLite until this guard is dropped. It opens READ_ONLY and never writes,
/// rolls back journals, or creates files.
#[derive(Debug)]
struct StableLockGuard {
    conn: Option<rusqlite::Connection>,
}

impl Drop for StableLockGuard {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            let _ = conn.execute_batch("ROLLBACK");
        }
    }
}

fn acquire_stable_view(index_dir: &Path, initial_lock_existed: bool) -> Result<StableLockGuard> {
    if index_dir.join("CURRENT.tmp").exists() {
        bail!(
            "CURRENT.tmp exists; index publication may be in progress; refusing to emit a diagnostic plan"
        );
    }
    reject_hot_journal(index_dir)?;
    let lock_path = index_dir.join(".lock.sqlite");
    let lock_exists_now = lock_path.exists();
    if lock_exists_now != initial_lock_existed {
        bail!(
            "builder lock file presence changed during diagnostic scan (initial {initial_lock_existed}, now {lock_exists_now}); refusing to emit a diagnostic plan"
        );
    }
    if !lock_exists_now {
        return Ok(StableLockGuard { conn: None });
    }
    let connection = open_lock_read_only(&lock_path)?;
    connection
        .busy_timeout(Duration::ZERO)
        .context("set builder lock probe timeout")?;
    let probe = connection.execute_batch("BEGIN").and_then(|_| {
        connection
            .query_row("SELECT count(*) FROM sqlite_master", [], |row| {
                row.get::<_, i64>(0)
            })
            .map(|_| ())
    });
    match probe {
        Ok(()) => Ok(StableLockGuard {
            conn: Some(connection),
        }),
        Err(error) => Err(lock_probe_failure(error)),
    }
}

/// Revalidate the on-disk state after scanning and before emitting the plan.
/// A SHARED read transaction is taken first (when the lock file exists) so a
/// writer that appeared after CURRENT was read is either already holding
/// EXCLUSIVE (fail closed) or blocked until validation and output finish.
/// Under the lock only the necessary fingerprint checks run: CURRENT bytes,
/// generation directory set, each manifest raw hash, index.sqlite length and
/// referenced dependency file lengths. No manifest JSON parsing or WalkDir
/// disk scan happens inside the lock window. When the lock file was absent at
/// the start, it is never created; any lock/CURRENT.tmp appearance fails closed.
fn verify_state_unchanged(
    index_dir: &Path,
    initial_current: &[u8],
    initial_lock_existed: bool,
    initial_names: &[String],
    initial: &BTreeMap<String, ParsedGeneration>,
) -> Result<StableLockGuard> {
    let guard = acquire_stable_view(index_dir, initial_lock_existed)?;
    let current_now = fs::read(index_dir.join("CURRENT"))
        .with_context(|| format!("re-read {}", index_dir.join("CURRENT").display()))?;
    if current_now != initial_current {
        bail!("CURRENT changed during diagnostic scan; refusing to emit a diagnostic plan");
    }
    let names_now = list_generation_names(index_dir)?;
    if names_now != initial_names {
        bail!("generation set changed during diagnostic scan; refusing to emit a diagnostic plan");
    }
    for name in initial_names {
        let before = initial.get(name).ok_or_else(|| {
            anyhow::anyhow!("internal diagnostic state missing generation '{name}'")
        })?;
        let gen_dir = index_dir.join("generations").join(name);
        let manifest_path = gen_dir.join("manifest.json");
        let manifest_bytes = fs::read(&manifest_path)
            .with_context(|| format!("re-read generation '{name}' manifest"))?;
        let manifest_hash = blake3::hash(&manifest_bytes).to_hex().to_string();
        if manifest_hash != before.manifest_hash {
            bail!(
                "generation '{name}' changed during diagnostic scan; refusing to emit a diagnostic plan"
            );
        }
        let sqlite_len = require_file(
            &gen_dir.join("index.sqlite"),
            &format!("generation '{name}' index.sqlite"),
        )?;
        if sqlite_len != before.sqlite_len {
            bail!(
                "generation '{name}' changed during diagnostic scan; refusing to emit a diagnostic plan"
            );
        }
        for edge in &before.edges {
            let path = index_dir
                .join("generations")
                .join(&edge.target_generation)
                .join(&edge.file);
            let now = require_file(
                &path,
                &format!(
                    "generation '{name}' dependency {}/{}",
                    edge.target_generation, edge.file
                ),
            )?;
            if now != edge.bytes {
                bail!(
                    "generation '{name}' dependency {}/{} changed during diagnostic scan; refusing to emit a diagnostic plan",
                    edge.target_generation,
                    edge.file
                );
            }
        }
    }
    if index_dir.join("CURRENT.tmp").exists() {
        bail!(
            "CURRENT.tmp exists; index publication may be in progress; refusing to emit a diagnostic plan"
        );
    }
    let lock_exists_after = index_dir.join(".lock.sqlite").exists();
    if lock_exists_after != initial_lock_existed {
        bail!(
            "builder lock file presence changed during diagnostic scan (initial {initial_lock_existed}, now {lock_exists_after}); refusing to emit a diagnostic plan"
        );
    }
    Ok(guard)
}

fn lock_state_is_busy(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(inner, _)
            if inner.code == rusqlite::ErrorCode::DatabaseBusy
                || inner.code == rusqlite::ErrorCode::DatabaseLocked
    )
}

/// Read-only builder lock probe. Opening the existing lock file READ_ONLY
/// (never CREATE, never immutable=1) participates in SQLite SHARED/EXCLUSIVE
/// coordination without writing or rolling back journals. A pending journal
/// or SQLITE_READONLY/READONLY_ROLLBACK fail closed before any filesystem
/// mutation could occur.
fn check_not_publishing(index_dir: &Path) -> Result<()> {
    if index_dir.join("CURRENT.tmp").exists() {
        bail!(
            "CURRENT.tmp exists; index publication may be in progress; refusing to emit a diagnostic plan"
        );
    }
    reject_hot_journal(index_dir)?;
    let lock_path = index_dir.join(".lock.sqlite");
    if !lock_path.exists() {
        return Ok(());
    }
    let connection = open_lock_read_only(&lock_path)?;
    connection
        .busy_timeout(Duration::ZERO)
        .context("set builder lock probe timeout")?;
    match connection.query_row("SELECT count(*) FROM sqlite_master", [], |row| {
        row.get::<_, i64>(0)
    }) {
        Ok(_) => Ok(()),
        Err(error) => Err(lock_probe_failure(error)),
    }
}

/// Opaque guard that keeps the final SHARED validation lock alive while a
/// CLI prints the already-validated plan. Drop it immediately after output so
/// writers are blocked only for the short final-validation/output window.
pub struct DiagnosticPlanGuard {
    _lock: StableLockGuard,
}

/// Build a diagnostic-only retained-generation plan.
///
/// The function fails closed on missing/corrupt/unsupported manifests,
/// missing referenced segment/content-pack files, missing generations, or an
/// apparent in-progress publication. On success the returned JSON is always
/// marked diagnostic-only / not safe to delete because active reader
/// information is unavailable.
pub fn diagnostic_plan(index_dir: &Path, retained_roots: &[String]) -> Result<Value> {
    Ok(diagnostic_plan_guarded(index_dir, retained_roots)?.0)
}

/// Same as [`diagnostic_plan`], but returns an opaque guard that keeps the
/// final SHARED validation lock until the caller drops it (after printing).
pub fn diagnostic_plan_guarded(
    index_dir: &Path,
    retained_roots: &[String],
) -> Result<(Value, DiagnosticPlanGuard)> {
    let (plan, lock) = diagnostic_plan_inner(index_dir, retained_roots, |_| {}, |_| {})?;
    Ok((plan, DiagnosticPlanGuard { _lock: lock }))
}

fn diagnostic_plan_inner<F: FnOnce(&Path), G: FnOnce(&Path)>(
    index_dir: &Path,
    retained_roots: &[String],
    after_current: F,
    before_output: G,
) -> Result<(Value, StableLockGuard)> {
    if !index_dir.is_dir() {
        bail!("index directory does not exist: {}", index_dir.display());
    }
    let lock_path = index_dir.join(".lock.sqlite");
    let initial_lock_existed = lock_path.exists();
    check_not_publishing(index_dir)?;

    let current_path = index_dir.join("CURRENT");
    let initial_current =
        fs::read(&current_path).with_context(|| format!("read {}", current_path.display()))?;
    let current_raw = std::str::from_utf8(&initial_current)
        .with_context(|| format!("CURRENT is not valid UTF-8: {}", current_path.display()))?;
    let current = current_raw.trim().to_string();
    if current.is_empty() {
        bail!("CURRENT is empty; refusing to emit a diagnostic plan");
    }
    validate_generation_id(&current)?;

    // Deterministic test seam: simulate a writer starting only after CURRENT
    // has been read and before the generation scan. Production uses a no-op.
    after_current(index_dir);

    let names = list_generation_names(index_dir)?;
    let mut parsed: BTreeMap<String, ParsedGeneration> = BTreeMap::new();
    for name in &names {
        parsed.insert(name.clone(), parse_generation(index_dir, name)?);
    }
    if !parsed.contains_key(&current) {
        bail!("CURRENT generation '{current}' is missing from generations/");
    }

    let mut requested_roots = BTreeSet::new();
    for root in retained_roots {
        validate_generation_id(root)?;
        if !parsed.contains_key(root) {
            bail!("retained root generation '{root}' is not available in generations/");
        }
        requested_roots.insert(root.clone());
    }

    let lease_scan = scan_reader_leases(index_dir)?;
    let mut protected: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    protected
        .entry(current.clone())
        .or_default()
        .insert("current".to_string());
    for root in &requested_roots {
        protected
            .entry(root.clone())
            .or_default()
            .insert("explicit_retained_root".to_string());
    }
    for lease in &lease_scan.active {
        if !parsed.contains_key(&lease.generation) {
            bail!(
                "active reader lease '{}' references unavailable generation '{}'",
                lease.lease_id,
                lease.generation
            );
        }
        protected
            .entry(lease.generation.clone())
            .or_default()
            .insert("active_reader_lease".to_string());
    }

    // Dependency closure: each protected generation protects the generation
    // owning every segment/content pack it references, recursively.
    let mut scheduled: BTreeSet<String> = protected.keys().cloned().collect();
    let mut queue: VecDeque<String> = protected.keys().cloned().collect();
    let mut processed: BTreeSet<String> = BTreeSet::new();
    let mut dependency_details: BTreeMap<(String, String, String), (u64, BTreeSet<String>)> =
        BTreeMap::new();
    while let Some(generation) = queue.pop_front() {
        if !processed.insert(generation.clone()) {
            continue;
        }
        let info = parsed.get(&generation).ok_or_else(|| {
            anyhow::anyhow!("protected generation '{generation}' is missing from generations/")
        })?;
        for edge in &info.edges {
            // Local segments/content packs live inside the generation's own
            // directory and are protected with that generation; only
            // cross-generation references create dependency protection.
            if edge.target_generation == edge.source_generation {
                continue;
            }
            if !parsed.contains_key(&edge.target_generation) {
                bail!(
                    "generation '{}' references missing dependency generation '{}'",
                    edge.source_generation,
                    edge.target_generation
                );
            }
            let reason = match edge.kind {
                "segment" => format!("segment_referenced_by:{}", edge.source_generation),
                "content_pack" => {
                    format!("content_pack_referenced_by:{}", edge.source_generation)
                }
                _ => format!("referenced_by:{}", edge.source_generation),
            };
            protected
                .entry(edge.target_generation.clone())
                .or_default()
                .insert(reason);
            if scheduled.insert(edge.target_generation.clone()) {
                queue.push_back(edge.target_generation.clone());
            }
            let detail = dependency_details
                .entry((
                    edge.kind.to_string(),
                    edge.target_generation.clone(),
                    edge.file.clone(),
                ))
                .or_insert_with(|| (edge.bytes, BTreeSet::new()));
            detail.1.insert(edge.source_generation.clone());
        }
    }

    let protected_generations: Vec<Value> = protected
        .iter()
        .map(|(generation, reasons)| {
            json!({
                "generation": generation,
                "reasons": reasons.iter().cloned().collect::<Vec<_>>(),
                "bytes": parsed.get(generation).map(|info| info.bytes).unwrap_or(0),
            })
        })
        .collect();

    // Orphan generations' own outgoing cross-generation references are
    // reported even though they do not enter the protected closure. When
    // reader coverage is not complete, describe only what was observed and
    // never assert that the generation is unreachable or reclaimable.
    let orphan_reason = if lease_scan.registry_available && lease_scan.coverage_complete {
        "not_reachable_from_current_or_explicit_retained_roots"
    } else {
        ORPHAN_UNOBSERVED_REASON
    };
    let orphan_candidates: Vec<Value> = parsed
        .iter()
        .filter(|(generation, _)| !protected.contains_key(*generation))
        .map(|(generation, info)| {
            let cross_generation_dependencies: Vec<Value> = info
                .edges
                .iter()
                .filter(|edge| edge.target_generation != *generation)
                .map(|edge| {
                    json!({
                        "kind": edge.kind,
                        "target_generation": edge.target_generation,
                        "file": edge.file,
                        "bytes": edge.bytes,
                        "target_is_protected": protected.contains_key(&edge.target_generation),
                    })
                })
                .collect();
            json!({
                "generation": generation,
                "bytes": info.bytes,
                "diagnostic_only": true,
                "reclaimable": false,
                "reason": orphan_reason,
                "cross_generation_dependencies": cross_generation_dependencies,
            })
        })
        .collect();
    let mut orphan_dependencies: Vec<Value> = Vec::new();
    for (generation, info) in parsed
        .iter()
        .filter(|(generation, _)| !protected.contains_key(*generation))
    {
        for edge in info
            .edges
            .iter()
            .filter(|edge| edge.target_generation != *generation)
        {
            orphan_dependencies.push(json!({
                "source_generation": generation,
                "kind": edge.kind,
                "target_generation": edge.target_generation,
                "file": edge.file,
                "bytes": edge.bytes,
                "target_is_protected": protected.contains_key(&edge.target_generation),
            }));
        }
    }

    let mut content_packs = Vec::new();
    let mut segments = Vec::new();
    for ((kind, generation, file), (bytes, referenced_by)) in &dependency_details {
        let entry = json!({
            "kind": kind,
            "generation": generation,
            "file": file,
            "bytes": bytes,
            "referenced_by": referenced_by.iter().cloned().collect::<Vec<_>>(),
        });
        if kind == "content_pack" {
            content_packs.push(entry);
        } else {
            segments.push(entry);
        }
    }

    let total_generation_bytes: u64 = parsed.values().map(|info| info.bytes).sum();
    let protected_bytes: u64 = protected
        .keys()
        .filter_map(|generation| parsed.get(generation).map(|info| info.bytes))
        .sum();
    let orphan_candidate_bytes: u64 = parsed
        .iter()
        .filter(|(generation, _)| !protected.contains_key(*generation))
        .map(|(_, info)| info.bytes)
        .sum();

    // Derived from the actual report state. `available` means only that the
    // local lease registry could be scanned; it never proves complete reader
    // coverage because advisory lease creation may fail and degrade to
    // unleased serving.
    let active_reader_information = if lease_scan.registry_available {
        json!({
            "available": true,
            "registry_scan_available": true,
            "coverage_complete": lease_scan.coverage_complete,
            "unregistered_readers_possible": true,
            "coverage_note": READER_REGISTRY_COVERAGE_NOTE,
            "active_readers": lease_scan.active.len(),
            "readers": lease_scan.active.iter().map(|lease| json!({
                "generation": lease.generation,
                "pid": lease.pid,
                "lease_id": lease.lease_id,
            })).collect::<Vec<_>>(),
            "stale_leases_ignored": lease_scan.stale_ignored,
            "reason": Value::Null,
        })
    } else {
        json!({
            "available": false,
            "registry_scan_available": false,
            "coverage_complete": lease_scan.coverage_complete,
            "unregistered_readers_possible": true,
            "coverage_note": READER_REGISTRY_COVERAGE_NOTE,
            "active_readers": Value::Null,
            "readers": Value::Null,
            "stale_leases_ignored": Value::Null,
            "reason": READER_LEASE_UNAVAILABLE_REASON,
        })
    };
    let mut blocked_reasons: Vec<&str> = Vec::new();
    if !lease_scan.registry_available {
        blocked_reasons.push("active_reader_information_unavailable");
    } else if !lease_scan.coverage_complete {
        blocked_reasons.push("reader_registry_coverage_incomplete");
    }
    if !orphan_dependencies.is_empty() {
        blocked_reasons.push("orphan_cross_generation_dependencies_present");
    }
    if !orphan_candidates.is_empty() {
        blocked_reasons.push("orphan_candidates_present");
    }

    let plan = json!({
        "schema_version": 1,
        "kind": "openxref-retained-gc-diagnostic",
        "diagnostic_only": true,
        "safe_to_delete": false,
        "actionable_cleanup_list": false,
        "blocked_reasons": blocked_reasons,
        "note": "Diagnostic dependency closure and disk estimate only. This command does not create, delete, or modify CURRENT, files, catalogs, or generations; it opens the builder lock read-only and never rolls back journals. Active local reader leases protect their generation and dependencies when the lease registry is available; an absent registry is reported as active_reader_information_unavailable and an existing registry only proves registry-only coverage (coverage_complete=false, unregistered readers may still exist), so orphan candidates are never described as confirmed reclaimable or actionable and no deletion is performed.",
        "current_generation": current,
        "retained_roots": requested_roots.into_iter().collect::<Vec<_>>(),
        "protected_generations": protected_generations,
        "dependencies": {
            "content_packs": content_packs,
            "segments": segments,
        },
        "orphan_candidates": orphan_candidates,
        "orphan_dependencies": orphan_dependencies,
        "disk_estimate": {
            "bytes_kind": "logical_file_bytes_sum_of_generation_directories",
            "total_generation_bytes": total_generation_bytes,
            "protected_bytes": protected_bytes,
            "orphan_candidate_bytes": orphan_candidate_bytes,
            "notes": "Logical file lengths only; excludes filesystem block allocation, sparse/link accounting nuances, and data outside generations/.",
        },
        "active_reader_information": active_reader_information,
    });
    // Deterministic seam: optionally mutate the index between scan and output.
    before_output(index_dir);
    let stable_view = verify_state_unchanged(
        index_dir,
        &initial_current,
        initial_lock_existed,
        &names,
        &parsed,
    )?;
    Ok((plan, stable_view))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::{build_index, IndexOptions};

    fn fixture() -> (tempfile::TempDir, tempfile::TempDir, String) {
        let root = tempfile::tempdir().unwrap();
        let idx = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.c"), "int a(void) { return 0; }\n").unwrap();
        build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
        let current = std::fs::read_to_string(idx.path().join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();
        (root, idx, current)
    }

    #[test]
    fn writer_lock_acquired_after_current_read_fails_closed() {
        let (_root, idx, _current) = fixture();
        let mut held: Option<rusqlite::Connection> = None;
        let result = diagnostic_plan_inner(
            idx.path(),
            &[],
            |dir| {
                let conn = rusqlite::Connection::open(dir.join(".lock.sqlite")).unwrap();
                conn.execute_batch("BEGIN EXCLUSIVE").unwrap();
                held = Some(conn);
            },
            |_| {},
        );
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("lock") || err.contains("publication"),
            "writer lock acquired after CURRENT read must fail closed: {err}"
        );
        drop(held);
        assert!(diagnostic_plan(idx.path(), &[]).is_ok());
    }

    #[test]
    fn current_change_during_scan_fails_closed_even_if_lock_unlocked() {
        let (_root, idx, current) = fixture();
        let original = std::fs::read(idx.path().join("CURRENT")).unwrap();
        let result = diagnostic_plan_inner(
            idx.path(),
            &[],
            |dir| {
                let mut changed = original.clone();
                changed.extend_from_slice(b"\n");
                std::fs::write(dir.join("CURRENT"), changed).unwrap();
            },
            |_| {},
        );
        let err = result.unwrap_err().to_string();
        assert!(err.contains("CURRENT changed"), "{err}");
        assert_eq!(
            std::fs::read_to_string(idx.path().join("CURRENT"))
                .unwrap()
                .trim(),
            current
        );
        std::fs::write(idx.path().join("CURRENT"), original).unwrap();
        assert!(diagnostic_plan(idx.path(), &[]).is_ok());
    }

    #[test]
    fn lock_file_created_mid_scan_fails_closed_and_absent_lock_is_not_created() {
        let (_root, idx, _current) = fixture();
        let lock_path = idx.path().join(".lock.sqlite");
        std::fs::remove_file(&lock_path).unwrap();
        assert!(!lock_path.exists());

        let result = diagnostic_plan_inner(
            idx.path(),
            &[],
            |dir| {
                std::fs::write(dir.join(".lock.sqlite"), b"").unwrap();
            },
            |_| {},
        );
        let err = result.unwrap_err().to_string();
        assert!(err.contains("lock file presence changed"), "{err}");
        assert!(
            lock_path.exists(),
            "test hook created the simulated writer lock"
        );

        std::fs::remove_file(&lock_path).unwrap();
        let plan = diagnostic_plan(idx.path(), &[]).unwrap();
        assert_eq!(plan["safe_to_delete"], false);
        assert!(
            !lock_path.exists(),
            "diagnostic_plan must not create .lock.sqlite when it was absent"
        );
    }

    #[test]
    fn writer_lock_acquired_after_scan_before_output_fails_closed() {
        let (_root, idx, _current) = fixture();
        let mut held: Option<rusqlite::Connection> = None;
        let result = diagnostic_plan_inner(
            idx.path(),
            &[],
            |_| {},
            |dir| {
                let conn = rusqlite::Connection::open(dir.join(".lock.sqlite")).unwrap();
                conn.busy_timeout(Duration::ZERO).unwrap();
                conn.execute_batch("BEGIN EXCLUSIVE").unwrap();
                held = Some(conn);
            },
        );
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("lock") || err.contains("publication"),
            "writer lock acquired after scan but before output must fail closed: {err}"
        );
        drop(held);
        assert!(diagnostic_plan(idx.path(), &[]).is_ok());
    }

    #[test]
    fn stable_view_lock_blocks_a_concurrent_builder_until_released() {
        let (_root, idx, _current) = fixture();
        let guard = acquire_stable_view(idx.path(), true).unwrap();
        let writer = rusqlite::Connection::open(idx.path().join(".lock.sqlite")).unwrap();
        writer.busy_timeout(Duration::ZERO).unwrap();
        let err = writer.execute_batch("BEGIN EXCLUSIVE").unwrap_err();
        assert!(
            lock_state_is_busy(&err),
            "diagnostic stable view must reject a concurrent builder's BEGIN EXCLUSIVE: {err}"
        );
        drop(guard);
        let writer_after = rusqlite::Connection::open(idx.path().join(".lock.sqlite")).unwrap();
        writer_after.busy_timeout(Duration::ZERO).unwrap();
        writer_after
            .execute_batch("BEGIN EXCLUSIVE")
            .expect("writer can enter after diagnostic releases its stable view");
        writer_after.execute_batch("ROLLBACK").unwrap();
    }

    #[test]
    fn generation_state_change_during_scan_fails_closed() {
        let (_root, idx, current) = fixture();
        let result = diagnostic_plan_inner(
            idx.path(),
            &[],
            |_| {},
            |dir| {
                let path = dir.join("generations").join(&current).join("manifest.json");
                let mut bytes = std::fs::read(&path).unwrap();
                bytes.extend_from_slice(b" \n");
                std::fs::write(&path, bytes).unwrap();
            },
        );
        let err = result.unwrap_err().to_string();
        assert!(err.contains("changed during diagnostic scan"), "{err}");
    }

    fn test_tree_snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
        fn walk(root: &Path, rel: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
            let mut entries: Vec<_> = std::fs::read_dir(root.join(rel))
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
                        std::fs::read(entry.path()).unwrap(),
                    );
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(root, Path::new(""), &mut out);
        out
    }

    #[test]
    fn hot_journal_fails_closed_without_creating_or_modifying_files() {
        let (_root, idx, _current) = fixture();
        let journal_path = idx.path().join(".lock.sqlite-journal");
        std::fs::write(&journal_path, b"pending-hot-journal").unwrap();
        let before = test_tree_snapshot(idx.path());
        let err = diagnostic_plan(idx.path(), &[]).unwrap_err().to_string();
        assert!(
            err.contains("journal") || err.contains("recovery"),
            "hot journal must fail closed: {err}"
        );
        assert_eq!(test_tree_snapshot(idx.path()), before);
        assert_eq!(
            std::fs::read(&journal_path).unwrap(),
            b"pending-hot-journal"
        );
        std::fs::remove_file(&journal_path).unwrap();
        assert!(diagnostic_plan(idx.path(), &[]).is_ok());
    }

    #[test]
    fn writer_can_acquire_lock_during_scan_when_final_window_is_quiescent() {
        let (_root, idx, _current) = fixture();
        let writer: std::sync::Mutex<Option<rusqlite::Connection>> = std::sync::Mutex::new(None);
        let result = diagnostic_plan_inner(
            idx.path(),
            &[],
            |dir| {
                let conn = rusqlite::Connection::open(dir.join(".lock.sqlite")).unwrap();
                conn.busy_timeout(Duration::ZERO).unwrap();
                conn.execute_batch("BEGIN EXCLUSIVE").unwrap();
                *writer.lock().unwrap() = Some(conn);
            },
            |_| {
                if let Some(conn) = writer.lock().unwrap().take() {
                    conn.execute_batch("ROLLBACK").unwrap();
                }
            },
        );
        assert!(
            result.is_ok(),
            "scan must not hold SHARED lock and reject a writer: {:?}",
            result.err().map(|error| error.to_string())
        );
    }

    #[test]
    fn writer_completing_publication_during_scan_fails_closed() {
        let (root, idx, _current) = fixture();
        let result = diagnostic_plan_inner(
            idx.path(),
            &[],
            |_| {
                std::fs::write(root.path().join("a.c"), "int a(void) { return 99; }\n").unwrap();
                build_index(&IndexOptions::new(root.path(), idx.path())).unwrap();
            },
            |_| {},
        );
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("CURRENT changed") || err.contains("generation set changed"),
            "completed publish during scan must not yield a stale plan: {err}"
        );
        assert!(diagnostic_plan(idx.path(), &[]).is_ok());
    }

    #[test]
    fn diagnostic_plan_guard_holds_shared_lock_until_dropped() {
        let (_root, idx, _current) = fixture();
        let (_plan, guard) = diagnostic_plan_guarded(idx.path(), &[]).unwrap();
        let writer = rusqlite::Connection::open(idx.path().join(".lock.sqlite")).unwrap();
        writer.busy_timeout(Duration::ZERO).unwrap();
        let err = writer.execute_batch("BEGIN EXCLUSIVE").unwrap_err();
        assert!(
            lock_state_is_busy(&err),
            "guard must keep final SHARED lock until output finishes: {err}"
        );
        drop(guard);
        writer.execute_batch("BEGIN EXCLUSIVE").unwrap();
        writer.execute_batch("ROLLBACK").unwrap();
    }

    #[test]
    fn reader_lease_path_identity_detects_missing_or_replaced_visible_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lease.one");
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        file.write_all(b"{}").unwrap();
        file.flush().unwrap();
        assert!(matches!(
            verify_reader_lease_path(&file, &path),
            ReaderLeasePathBinding::Bound
        ));
        // Replace the visible path with a different inode/file: identity
        // mismatch must be detected and cleanup must not delete the replacement.
        let replacement = dir.path().join("replacement");
        fs::write(&replacement, b"{\"other\":true}").unwrap();
        fs::rename(&replacement, &path).unwrap();
        assert!(matches!(
            verify_reader_lease_path(&file, &path),
            ReaderLeasePathBinding::Different
        ));
        assert!(!remove_reader_lease_path_if_bound(&file, &path));
        assert!(path.is_file(), "replacement lease path must survive");
        // Unlink the path: missing must be detected and safe cleanup is a no-op.
        fs::remove_file(&path).unwrap();
        assert!(matches!(
            verify_reader_lease_path(&file, &path),
            ReaderLeasePathBinding::Missing(_)
        ));
        assert!(!remove_reader_lease_path_if_bound(&file, &path));
        assert!(!path.exists());
        let _ = file.unlock();

        // A still-bound path is removed while its descriptor remains open;
        // this is the cleanup guard used by lock/write errors and Drop.
        let bound_path = dir.path().join("lease.bound");
        let mut bound_file = fs::OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&bound_path)
            .unwrap();
        bound_file.write_all(b"{}").unwrap();
        bound_file.flush().unwrap();
        assert!(remove_reader_lease_path_if_bound(&bound_file, &bound_path));
        assert!(!bound_path.exists());
        let _ = bound_file.unlock();
    }

    #[test]
    fn reader_lease_drop_does_not_unlink_replaced_visible_path() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index");
        fs::create_dir_all(&index).unwrap();
        let lease = ReaderLease::acquire(&index, "gen-drop-replace").unwrap();
        let original_path = lease.path().to_path_buf();
        let displaced = original_path.with_extension("displaced");
        fs::rename(&original_path, &displaced).unwrap();
        fs::write(&original_path, b"{\"marker\":true}").unwrap();
        drop(lease);
        assert!(
            original_path.is_file(),
            "replacement marker must survive Drop"
        );
        assert_eq!(fs::read(&original_path).unwrap(), b"{\"marker\":true}");
        let _ = fs::remove_file(&original_path);
        let _ = fs::remove_file(&displaced);
        let _ = fs::remove_dir(index.join(".reader-leases").join("gen-drop-replace"));
        let _ = fs::remove_dir(index.join(".reader-leases"));
    }

    #[test]
    fn distinct_files_with_same_size_and_mtime_are_not_same_lease_identity() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        fs::write(&a, b"same bytes").unwrap();
        fs::write(&b, b"same bytes").unwrap();
        let timestamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let times = fs::FileTimes::new().set_modified(timestamp);
        let file_a = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&a)
            .unwrap();
        let file_b = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&b)
            .unwrap();
        file_a.set_times(times).unwrap();
        file_b.set_times(times).unwrap();
        assert_eq!(
            fs::metadata(&a).unwrap().len(),
            fs::metadata(&b).unwrap().len()
        );
        assert_eq!(
            fs::metadata(&a).unwrap().modified().unwrap(),
            fs::metadata(&b).unwrap().modified().unwrap()
        );
        assert!(matches!(
            verify_reader_lease_path(&file_a, &a),
            ReaderLeasePathBinding::Bound
        ));
        assert!(matches!(
            verify_reader_lease_path(&file_a, &b),
            ReaderLeasePathBinding::Different
        ));
        assert!(matches!(
            verify_reader_lease_path(&file_b, &b),
            ReaderLeasePathBinding::Bound
        ));
    }

    #[test]
    fn acquire_one_shot_unverifiable_path_retries_without_deleting_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index");
        fs::create_dir_all(&index).unwrap();
        let generation = "gen-acquire-fault";
        let sibling = ReaderLease::acquire(&index, generation).unwrap();
        assert!(sibling.path().is_file());
        let displaced = dir.path().join("displaced.lease");
        let marker = b"{\"marker\":true}";
        let mut injected = false;
        let mut created_path: Option<PathBuf> = None;
        let lease = ReaderLease::acquire_with_verifier(&index, generation, |file, path| {
            if !injected {
                injected = true;
                created_path = Some(path.to_path_buf());
                fs::rename(path, &displaced).unwrap();
                fs::write(path, marker).unwrap();
                return ReaderLeasePathBinding::Unverifiable(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "injected one-shot pathname metadata race",
                ));
            }
            verify_reader_lease_path(file, path)
        })
        .expect("transient unverifiable binding must retry and succeed");
        assert!(injected);
        let original_path = created_path.unwrap();
        assert_ne!(lease.path(), original_path.as_path());
        assert_eq!(fs::read(&original_path).unwrap(), marker);
        assert!(
            fs::read(&displaced).is_ok(),
            "displaced original fd remains on disk"
        );
        assert!(sibling.path().is_file(), "sibling lease must stay visible");
        assert!(lease.path().is_file(), "fresh retry lease must be visible");

        let scan = scan_reader_leases(&index).unwrap();
        assert!(scan
            .active
            .iter()
            .any(|reader| reader.lease_id == sibling.lease_id()));
        assert!(scan
            .active
            .iter()
            .any(|reader| reader.lease_id == lease.lease_id()));
        assert_eq!(
            scan.stale_ignored, 1,
            "unlocked replacement marker is diagnosable stale"
        );

        let retry_path = lease.path().to_path_buf();
        drop(lease);
        assert!(
            !retry_path.exists(),
            "owned retry lease must release normally"
        );
        assert_eq!(fs::read(&original_path).unwrap(), marker);
        assert!(
            sibling.path().is_file(),
            "sibling lease survives retry release"
        );
        assert_eq!(scan_reader_leases(&index).unwrap().active.len(), 1);

        let sibling_path = sibling.path().to_path_buf();
        drop(sibling);
        assert!(!sibling_path.exists());
        assert_eq!(fs::read(&original_path).unwrap(), marker);
        let _ = fs::remove_file(&original_path);
        let _ = fs::remove_file(&displaced);
        let _ = fs::remove_dir(index.join(".reader-leases").join(generation));
        let _ = fs::remove_dir(index.join(".reader-leases"));
    }

    #[test]
    fn transient_lease_directory_race_classification_includes_platform_specific_errors() {
        assert!(is_transient_lease_directory_race(&std::io::Error::from(
            std::io::ErrorKind::NotFound
        )));
        assert!(is_transient_lease_directory_race(&std::io::Error::from(
            std::io::ErrorKind::AlreadyExists
        )));
        #[cfg(target_os = "macos")]
        assert!(is_transient_lease_directory_race(
            &std::io::Error::from_raw_os_error(22)
        ));
        #[cfg(all(unix, not(target_os = "macos")))]
        assert!(!is_transient_lease_directory_race(
            &std::io::Error::from_raw_os_error(22)
        ));
        #[cfg(windows)]
        {
            assert!(is_transient_lease_directory_race(
                &std::io::Error::from_raw_os_error(5)
            ));
            assert!(is_transient_lease_directory_race(
                &std::io::Error::from_raw_os_error(32)
            ));
            assert!(is_transient_lease_directory_race(
                &std::io::Error::from_raw_os_error(303)
            ));
        }
        assert!(!is_transient_lease_directory_race(&std::io::Error::from(
            std::io::ErrorKind::InvalidData
        )));
    }

    #[cfg(unix)]
    #[test]
    fn readonly_lock_file_and_directory_still_run_without_mutation() {
        use std::os::unix::fs::PermissionsExt;
        let (_root, idx, _current) = fixture();
        let lock_path = idx.path().join(".lock.sqlite");
        let before = test_tree_snapshot(idx.path());
        let original_dir = std::fs::metadata(idx.path()).unwrap().permissions();
        std::fs::set_permissions(&lock_path, std::fs::Permissions::from_mode(0o444)).unwrap();
        std::fs::set_permissions(idx.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = diagnostic_plan(idx.path(), &[]);
        std::fs::set_permissions(idx.path(), original_dir).unwrap();
        std::fs::set_permissions(&lock_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(result.is_ok(), "{:?}", result.err().map(|e| e.to_string()));
        assert_eq!(test_tree_snapshot(idx.path()), before);
    }
}
