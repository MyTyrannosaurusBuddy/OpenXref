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
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use walkdir::WalkDir;

use crate::pipeline::INDEX_FORMAT;
use crate::search::validate_generation_id;
use crate::segments::{doc_states, is_safe_component, segment_refs};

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
    require_file(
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
            "generation '{generation}' has unsupported index format {format} (expected {INDEX_FORMAT})"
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

/// Holds a read-only SQLite transaction (SHARED lock) on an existing builder
/// lock file while the final consistency validation runs. A concurrent
/// builder/import using the normal `BEGIN EXCLUSIVE` protocol either already
/// held the lock (our probe fails closed with BUSY/LOCKED) or is rejected by
/// SQLite until this guard is dropped. It never writes or creates files.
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
    let connection = rusqlite::Connection::open_with_flags(
        &lock_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| {
        anyhow::anyhow!("unable to verify builder lock state {lock_path:?}: {error}")
    })?;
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
        Err(error) if lock_state_is_busy(&error) => bail!(
            "index builder/import lock is held; publication may be in progress; refusing to emit a diagnostic plan"
        ),
        Err(error) => bail!("unable to verify builder lock state: {error}"),
    }
}

/// Revalidate the on-disk state after scanning and before emitting the plan.
/// A SHARED read transaction is taken first (when the lock file exists) so a
/// writer that appeared after CURRENT was read is either already holding
/// EXCLUSIVE (fail closed) or blocked until validation finishes. Re-reading
/// CURRENT, the generation set, every manifest hash and every dependency /
/// size catches writers that ran without respecting the lock. It never
/// creates or modifies a lock file.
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
        let now = parse_generation(index_dir, name)?;
        if now.manifest_hash != before.manifest_hash
            || now.bytes != before.bytes
            || now.edges != before.edges
        {
            bail!(
                "generation '{name}' changed during diagnostic scan; refusing to emit a diagnostic plan"
            );
        }
    }
    // Final presence checks cover a lock/CURRENT.tmp appearing while the lock
    // file was initially absent (when no SHARED lock could be taken).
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

/// Read-only builder lock probe. Opening the existing lock file read-write
/// without CREATE does not write its contents for the empty lock database;
/// querying sqlite_master fails with BUSY/LOCKED while a builder/import holds
/// `BEGIN EXCLUSIVE`, which is the fail-closed signal for an in-progress
/// publication. The probe never creates, deletes, or rewrites files.
fn check_not_publishing(index_dir: &Path) -> Result<()> {
    if index_dir.join("CURRENT.tmp").exists() {
        bail!(
            "CURRENT.tmp exists; index publication may be in progress; refusing to emit a diagnostic plan"
        );
    }
    let lock_path = index_dir.join(".lock.sqlite");
    if !lock_path.exists() {
        return Ok(());
    }
    let connection = rusqlite::Connection::open_with_flags(
        &lock_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| {
        anyhow::anyhow!("unable to verify builder lock state {lock_path:?}: {error}")
    })?;
    connection
        .busy_timeout(Duration::ZERO)
        .context("set builder lock probe timeout")?;
    match connection.query_row("SELECT count(*) FROM sqlite_master", [], |row| {
        row.get::<_, i64>(0)
    }) {
        Ok(_) => Ok(()),
        Err(error) if lock_state_is_busy(&error) => bail!(
            "index builder/import lock is held; publication may be in progress; refusing to emit a diagnostic plan"
        ),
        Err(error) => bail!("unable to verify builder lock state: {error}"),
    }
}

/// Build a diagnostic-only retained-generation plan.
///
/// The function fails closed on missing/corrupt/unsupported manifests,
/// missing referenced segment/content-pack files, missing generations, or an
/// apparent in-progress publication. On success the returned JSON is always
/// marked diagnostic-only / not safe to delete because active reader
/// information is unavailable.
pub fn diagnostic_plan(index_dir: &Path, retained_roots: &[String]) -> Result<Value> {
    diagnostic_plan_inner(index_dir, retained_roots, |_| {}, |_| {})
}

fn diagnostic_plan_inner<F: FnOnce(&Path), G: FnOnce(&Path)>(
    index_dir: &Path,
    retained_roots: &[String],
    after_current: F,
    before_output: G,
) -> Result<Value> {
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

    let orphan_candidates: Vec<Value> = parsed
        .iter()
        .filter(|(generation, _)| !protected.contains_key(*generation))
        .map(|(generation, info)| {
            json!({
                "generation": generation,
                "bytes": info.bytes,
                "diagnostic_only": true,
                "reason": "not_reachable_from_current_or_explicit_retained_roots",
            })
        })
        .collect();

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

    let plan = json!({
        "schema_version": 1,
        "kind": "openxref-retained-gc-diagnostic",
        "diagnostic_only": true,
        "safe_to_delete": false,
        "actionable_cleanup_list": false,
        "blocked_reasons": ["active_reader_information_unavailable"],
        "note": "Diagnostic dependency closure and disk estimate only. This command never deletes or modifies CURRENT, files, catalogs, or generations. Orphan candidates are not a safe deletion list because active reader/lease information is unavailable.",
        "current_generation": current,
        "retained_roots": requested_roots.into_iter().collect::<Vec<_>>(),
        "protected_generations": protected_generations,
        "dependencies": {
            "content_packs": content_packs,
            "segments": segments,
        },
        "orphan_candidates": orphan_candidates,
        "disk_estimate": {
            "bytes_kind": "logical_file_bytes_sum_of_generation_directories",
            "total_generation_bytes": total_generation_bytes,
            "protected_bytes": protected_bytes,
            "orphan_candidate_bytes": orphan_candidate_bytes,
            "notes": "Logical file lengths only; excludes filesystem block allocation, sparse/link accounting nuances, and data outside generations/.",
        },
        "active_reader_information": {
            "available": false,
            "reason": "no active-reader/lease registry exists; this dry-run cannot prove that an orphan candidate is unused",
        },
    });
    // Deterministic seam: optionally mutate the index between scan and output.
    before_output(index_dir);
    let _stable_view = verify_state_unchanged(
        index_dir,
        &initial_current,
        initial_lock_existed,
        &names,
        &parsed,
    )?;
    Ok(plan)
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
}
