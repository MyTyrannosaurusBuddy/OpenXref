//! Offline Rust UTF-8 trigram candidate probe (#113).
//!
//! This module is deliberately **not** wired into the production searcher,
//! server, API, Web UI or index format. It provides a narrow, explicitly
//! snapshot-bound in-memory index used by the offline probe example and tests:
//! symbols are loaded read-only from one pinned generation through the
//! existing validated [`crate::search::Searcher::open_generation`] path, and
//! the resulting index keeps the generation, canonical database path and a
//! deterministic symbol-table fingerprint as its bound identity. No external
//! symbol table can be injected and queries cannot ask it to read another
//! snapshot.
//!
//! Query semantics mirror the #112 Python prototype:
//! - UTF-8 3-byte grams generate candidates only; the original name is
//!   rechecked with literal UTF-8 byte containment (case-sensitive, no trim,
//!   no Unicode normalization, `+`, `%`, `_`, `*` ordinary characters);
//! - queries shorter than 3 UTF-8 bytes are explicit `unsupported`, never
//!   "no match";
//! - results are ordered by `(name UTF-8 bytes, symbol_id)` and equal names
//!   keep distinct identities;
//! - `total_postings_reads` is a hard cap of 4096 covering every postings
//!   element read (driver sequential read + binary-search midpoint probes +
//!   final equality confirmation); candidate verification has its own 4096
//!   row cap; no temporary full materialization is performed. Budget exhaustion
//!   before the driver is exhausted or the current candidate is proven returns
//!   explicit `partial` while retaining previously found ordered entries.

use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

use thiserror::Error;

use crate::search::Searcher;
use crate::symbol_substring::SymbolSubstringEntry;

/// Literal UTF-8 byte length of one candidate gram.
pub const OFFLINE_TRIGRAM_BYTES: usize = 3;
/// Fixed Top-K limit matching #108/#112.
pub const OFFLINE_TRIGRAM_K: usize = 20;
/// Driver sequential postings-entry hard cap (the total-read cap is the
/// effective tighter bound; kept in work output for #112 parity).
pub const OFFLINE_MAX_POSTINGS_ENTRIES_ACCESSED: usize = 4096;
/// Hard cap over every postings element read: driver + binary probes + final
/// equality confirmations.
pub const OFFLINE_MAX_TOTAL_POSTINGS_READS: usize = 4096;
/// Separate hard cap over candidates that pass all gram membership checks and
/// undergo original-name exact verification.
pub const OFFLINE_MAX_CANDIDATE_ROWS_ACCESSED: usize = 4096;
/// Algorithm label echoed in work counters and the probe report.
pub const OFFLINE_TRIGRAM_ALGORITHM: &str = "rust_offline_utf8_trigram_probe";

/// Typed errors for the offline bound snapshot entry and query path.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum OfflineTrigramError {
    /// A query pin did not match the generation bound to this index instance.
    #[error("offline trigram snapshot pin {requested:?} does not match bound snapshot {loaded:?}")]
    SnapshotMismatch { requested: String, loaded: String },
    /// The explicit generation could not be opened from the pinned index dir.
    #[error("failed to open bound generation {generation:?} from {index_dir}: {message}")]
    BoundOpen {
        index_dir: String,
        generation: String,
        message: String,
    },
    /// Defensive check: the offline entry must use a read-only store.
    #[error("offline trigram index requires a read-only store: {database_path}")]
    StoreNotReadOnly { database_path: String },
    /// Read-only SQLite symbol-table error.
    #[error("offline trigram symbol table storage error: {message}")]
    Storage { message: String },
    /// The report output path already exists; probe output never overwrites.
    #[error("report output path {path:?} already exists; refusing to overwrite existing file")]
    OutputPathAlreadyExists { path: String },
    /// The report output path is inside the read-only index tree.
    #[error("report output path {output:?} is inside the read-only index tree {index_dir:?}")]
    OutputPathInsideIndex { output: String, index_dir: String },
    /// Reserved index file names are never accepted as probe output anywhere.
    #[error("report output path {path:?} uses reserved index file name {name:?}")]
    OutputPathReservedName { path: String, name: String },
    /// Probe report output I/O error.
    #[error("report output error at {path:?}: {message}")]
    OutputIo { path: String, message: String },
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// Validate the probe report output path: it must be outside the canonical
/// index tree (never CURRENT/generation files/SQLite) and must not exist yet.
/// Returns the resolved target path without creating anything.
pub fn validate_report_output_path(
    index_dir: &Path,
    output: &Path,
) -> Result<PathBuf, OfflineTrigramError> {
    let canonical_index =
        fs::canonicalize(index_dir).map_err(|error| OfflineTrigramError::OutputIo {
            path: index_dir.display().to_string(),
            message: error.to_string(),
        })?;
    let absolute = if output.is_absolute() {
        output.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| OfflineTrigramError::OutputIo {
                path: output.display().to_string(),
                message: error.to_string(),
            })?
            .join(output)
    };
    let normalized = lexical_normalize(&absolute);
    if let Some(name) = normalized.file_name().and_then(|value| value.to_str()) {
        if matches!(name, "CURRENT" | "index.sqlite" | "manifest.json") {
            return Err(OfflineTrigramError::OutputPathReservedName {
                path: normalized.display().to_string(),
                name: name.to_string(),
            });
        }
    }
    match fs::symlink_metadata(&normalized) {
        Ok(_) => {
            let resolved = fs::canonicalize(&normalized).map_err(|_| {
                OfflineTrigramError::OutputPathAlreadyExists {
                    path: normalized.display().to_string(),
                }
            })?;
            if resolved.starts_with(&canonical_index) {
                return Err(OfflineTrigramError::OutputPathInsideIndex {
                    output: normalized.display().to_string(),
                    index_dir: canonical_index.display().to_string(),
                });
            }
            return Err(OfflineTrigramError::OutputPathAlreadyExists {
                path: normalized.display().to_string(),
            });
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(OfflineTrigramError::OutputIo {
                path: normalized.display().to_string(),
                message: error.to_string(),
            })
        }
    }
    let mut cursor = normalized.as_path();
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match fs::canonicalize(cursor) {
            Ok(mut resolved) => {
                for name in suffix.iter().rev() {
                    resolved.push(name);
                }
                if resolved.starts_with(&canonical_index) {
                    return Err(OfflineTrigramError::OutputPathInsideIndex {
                        output: normalized.display().to_string(),
                        index_dir: canonical_index.display().to_string(),
                    });
                }
                return Ok(resolved);
            }
            Err(_) => {
                let Some(name) = cursor.file_name() else {
                    return Err(OfflineTrigramError::OutputIo {
                        path: normalized.display().to_string(),
                        message: "cannot resolve output parent directory".to_string(),
                    });
                };
                suffix.push(name.to_os_string());
                let Some(parent) = cursor.parent() else {
                    return Err(OfflineTrigramError::OutputIo {
                        path: normalized.display().to_string(),
                        message: "cannot resolve output parent directory".to_string(),
                    });
                };
                cursor = parent;
            }
        }
    }
}

/// Create a new probe report file without overwriting any existing path.
/// Callers must validate the path with [`validate_report_output_path`] first.
pub fn write_report_new(path: &Path, text: &str) -> Result<(), OfflineTrigramError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|error| OfflineTrigramError::OutputIo {
                path: parent.display().to_string(),
                message: error.to_string(),
            })?;
        }
    }
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(OfflineTrigramError::OutputPathAlreadyExists {
                path: path.display().to_string(),
            })
        }
        Err(error) => {
            return Err(OfflineTrigramError::OutputIo {
                path: path.display().to_string(),
                message: error.to_string(),
            })
        }
    };
    file.write_all(text.as_bytes())
        .map_err(|error| OfflineTrigramError::OutputIo {
            path: path.display().to_string(),
            message: error.to_string(),
        })
}

/// Immutable binding identity attached to an [`OfflineTrigramIndex`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineTrigramBinding {
    /// Generation id the symbol table was loaded from.
    pub snapshot_id: String,
    /// Canonical absolute SQLite database path captured at open time.
    pub database_path: String,
    /// Always true for this entry point; recorded explicitly in reports.
    pub read_only: bool,
    /// Number of symbol identities loaded into the retained symbol table.
    pub symbol_count: usize,
    /// Algorithm description for the symbol-table fingerprint.
    pub symbol_table_fingerprint_algorithm: String,
    /// Deterministic blake3 fingerprint over all sorted loaded identities.
    pub symbol_table_fingerprint: String,
}

/// Build measurements captured while opening the pinned generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineTrigramBuildMeasurements {
    pub open_searcher_ns: u64,
    pub load_symbols_ns: u64,
    pub sort_symbols_ns: u64,
    pub symbol_table_fingerprint_ns: u64,
    pub build_postings_ns: u64,
    pub total_build_ns: u64,
    pub rss_before_kb: Option<u64>,
    pub vm_hwm_before_kb: Option<u64>,
    pub rss_after_open_kb: Option<u64>,
    pub rss_after_symbols_load_kb: Option<u64>,
    pub rss_after_store_drop_kb: Option<u64>,
    pub rss_after_sort_kb: Option<u64>,
    pub rss_after_index_build_kb: Option<u64>,
    pub vm_hwm_after_index_build_kb: Option<u64>,
}

/// Structural statistics of the retained trigram postings index.
#[derive(Debug, Clone, PartialEq)]
pub struct OfflineTrigramIndexStats {
    pub symbols_total: usize,
    pub symbols_skipped_short_than_3_bytes: usize,
    pub symbols_indexed_with_trigrams: usize,
    pub raw_trigram_occurrences: usize,
    pub duplicate_occurrences_removed_within_symbol: usize,
    pub distinct_grams: usize,
    pub postings_entries: usize,
    pub min_postings_length: usize,
    pub max_postings_length: usize,
    pub mean_postings_length: f64,
}

/// Explicit logical-size model for the retained offline structures.
///
/// Payload bytes use string/ordinal lengths (not allocator capacity);
/// `hashmap_bucket_estimate_bytes` is an explicit estimate from
/// `HashMap::capacity` and the key/value size plus one control byte. It is
/// intentionally kept separate from process RSS, which also contains the
/// binary, allocator slack, thread stacks, SQLite/page-cache history, etc.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineTrigramLogicalMemory {
    pub binding_text_bytes: u64,
    pub symbols_vec_struct_bytes: u64,
    pub symbol_struct_bytes: u64,
    pub symbol_text_payload_bytes: u64,
    pub postings_hashmap_struct_bytes: u64,
    pub hashmap_capacity_entries: u64,
    pub hashmap_bucket_estimate_bytes: u64,
    pub postings_gram_key_bytes: u64,
    pub postings_vec_header_bytes: u64,
    pub postings_ordinal_payload_bytes: u64,
    pub total_estimated_bytes: u64,
}

/// Explicit terminal state for one offline trigram query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfflineTrigramOutcome {
    Complete,
    Truncated,
    Partial,
    Unsupported,
}

impl OfflineTrigramOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Truncated => "truncated",
            Self::Partial => "partial",
            Self::Unsupported => "unsupported",
        }
    }
}

/// Why a supported offline query returned `partial`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfflineTrigramPartialReason {
    PostingsBudgetExhausted,
    CandidateBudgetExhausted,
}

impl OfflineTrigramPartialReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PostingsBudgetExhausted => "postings_budget_exhausted",
            Self::CandidateBudgetExhausted => "candidate_budget_exhausted",
        }
    }
}

/// Work counters for one offline trigram query (#112-compatible naming).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineTrigramQueryWork {
    pub algorithm: &'static str,
    pub trigram_bytes: usize,
    pub k: usize,
    pub max_postings_entries_accessed: usize,
    pub max_total_postings_reads: usize,
    pub max_candidate_rows_accessed: usize,
    pub query_bytes_len: usize,
    pub query_trigram_occurrences: usize,
    pub distinct_query_trigrams: usize,
    pub postings_lists_fetched: usize,
    pub missing_trigram_count: usize,
    pub postings_entries_accessed: usize,
    pub total_postings_reads: usize,
    pub postings_membership_probes: usize,
    pub postings_membership_equality_reads: usize,
    pub gram_membership_checks: usize,
    pub candidate_rows_accessed: usize,
    pub exact_matches_seen: usize,
    pub entries_returned: usize,
    pub driver_gram_hex: Option<String>,
    pub driver_postings_length: usize,
}

/// Result of one snapshot-pinned offline trigram query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineTrigramQueryPage {
    pub snapshot_id: String,
    pub query: String,
    pub outcome: OfflineTrigramOutcome,
    pub partial_reason: Option<OfflineTrigramPartialReason>,
    pub entries: Vec<SymbolSubstringEntry>,
    pub work: OfflineTrigramQueryWork,
}

/// Snapshot-bound in-memory trigram candidate index (offline probe only).
#[derive(Debug)]
pub struct OfflineTrigramIndex {
    binding: OfflineTrigramBinding,
    symbols: Vec<SymbolSubstringEntry>,
    postings: HashMap<[u8; OFFLINE_TRIGRAM_BYTES], Vec<u32>>,
    stats: OfflineTrigramIndexStats,
    logical_memory: OfflineTrigramLogicalMemory,
    build: OfflineTrigramBuildMeasurements,
}

impl OfflineTrigramIndex {
    /// Open one explicitly pinned generation read-only and build the retained
    /// symbol table + in-memory trigram postings. No persistent sidecar is
    /// written. The resulting instance can only answer queries pinned to this
    /// same generation; it never consults CURRENT or switches snapshots.
    pub fn open_generation(
        index_dir: &Path,
        generation: &str,
    ) -> Result<Self, OfflineTrigramError> {
        let total_started = Instant::now();
        let (rss_before_kb, vm_hwm_before_kb) = read_process_memory_kb();
        let open_started = Instant::now();
        let searcher =
            Searcher::open_generation(Path::new(""), index_dir, generation).map_err(|error| {
                OfflineTrigramError::BoundOpen {
                    index_dir: index_dir.display().to_string(),
                    generation: generation.to_string(),
                    message: format!("{error:#}"),
                }
            })?;
        let open_searcher_ns = elapsed_ns(open_started.elapsed().as_nanos());
        let loaded_generation = searcher.snapshot_id().to_string();
        if loaded_generation != generation {
            return Err(OfflineTrigramError::SnapshotMismatch {
                requested: generation.to_string(),
                loaded: loaded_generation,
            });
        }
        let (rss_after_open_kb, _) = read_process_memory_kb();
        let store = searcher.into_store();
        let database_path = store.database_path().to_path_buf();
        if !store.is_read_only() {
            return Err(OfflineTrigramError::StoreNotReadOnly {
                database_path: database_path.display().to_string(),
            });
        }
        match store
            .get_meta("generation")
            .map_err(|error| OfflineTrigramError::Storage {
                message: format!("{error:#}"),
            })? {
            Some(store_generation) if store_generation == generation => {}
            Some(store_generation) => {
                return Err(OfflineTrigramError::SnapshotMismatch {
                    requested: generation.to_string(),
                    loaded: store_generation,
                })
            }
            None => {
                return Err(OfflineTrigramError::SnapshotMismatch {
                    requested: generation.to_string(),
                    loaded: "<missing meta.generation>".to_string(),
                })
            }
        }

        let load_started = Instant::now();
        let mut symbols = load_symbols_from_store(&store)?;
        let load_symbols_ns = elapsed_ns(load_started.elapsed().as_nanos());
        let (rss_after_symbols_load_kb, _) = read_process_memory_kb();
        drop(store);
        let (rss_after_store_drop_kb, _) = read_process_memory_kb();

        let sort_started = Instant::now();
        symbols.sort_by(|left, right| {
            left.name
                .as_bytes()
                .cmp(right.name.as_bytes())
                .then_with(|| left.symbol_id.cmp(&right.symbol_id))
        });
        let sort_symbols_ns = elapsed_ns(sort_started.elapsed().as_nanos());
        let (rss_after_sort_kb, _) = read_process_memory_kb();

        let fingerprint_started = Instant::now();
        let fingerprint = symbol_table_fingerprint(&symbols);
        let symbol_table_fingerprint_ns = elapsed_ns(fingerprint_started.elapsed().as_nanos());
        let build_started = Instant::now();
        let (postings, stats) = build_trigram_postings(&symbols);
        let build_postings_ns = elapsed_ns(build_started.elapsed().as_nanos());
        let (rss_after_index_build_kb, vm_hwm_after_index_build_kb) = read_process_memory_kb();

        let binding = OfflineTrigramBinding {
            snapshot_id: loaded_generation,
            database_path: database_path.display().to_string(),
            read_only: true,
            symbol_count: symbols.len(),
            symbol_table_fingerprint_algorithm:
                "blake3 over sorted (id,name,scheme,kind,lang,container), little-endian u64 lengths"
                    .to_string(),
            symbol_table_fingerprint: fingerprint,
        };
        let logical_memory = logical_memory_for(&binding, &symbols, &postings);
        let build = OfflineTrigramBuildMeasurements {
            open_searcher_ns,
            load_symbols_ns,
            sort_symbols_ns,
            symbol_table_fingerprint_ns,
            build_postings_ns,
            total_build_ns: elapsed_ns(total_started.elapsed().as_nanos()),
            rss_before_kb,
            vm_hwm_before_kb,
            rss_after_open_kb,
            rss_after_symbols_load_kb,
            rss_after_store_drop_kb,
            rss_after_sort_kb,
            rss_after_index_build_kb,
            vm_hwm_after_index_build_kb,
        };
        Ok(Self {
            binding,
            symbols,
            postings,
            stats,
            logical_memory,
            build,
        })
    }

    pub fn binding(&self) -> &OfflineTrigramBinding {
        &self.binding
    }

    pub fn snapshot_id(&self) -> &str {
        &self.binding.snapshot_id
    }

    pub fn stats(&self) -> &OfflineTrigramIndexStats {
        &self.stats
    }

    pub fn logical_memory(&self) -> &OfflineTrigramLogicalMemory {
        &self.logical_memory
    }

    pub fn build_measurements(&self) -> &OfflineTrigramBuildMeasurements {
        &self.build
    }

    /// Run one fixed-snapshot query with the #112-compatible 4096 total
    /// postings-read cap, 4096 candidate-row cap and K=20.
    ///
    /// `snapshot_id` is a required explicit pin; any mismatch returns typed
    /// [`OfflineTrigramError::SnapshotMismatch`] before any work is done.
    pub fn query(
        &self,
        snapshot_id: &str,
        query: &str,
    ) -> Result<OfflineTrigramQueryPage, OfflineTrigramError> {
        if snapshot_id != self.binding.snapshot_id {
            return Err(OfflineTrigramError::SnapshotMismatch {
                requested: snapshot_id.to_string(),
                loaded: self.binding.snapshot_id.clone(),
            });
        }
        Ok(query_core(
            &self.binding.snapshot_id,
            query,
            &self.symbols,
            &self.postings,
            OfflineTrigramQueryLimits::default(),
        ))
    }
}

/// Internal budget set (public query uses the fixed constants).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OfflineTrigramQueryLimits {
    k: usize,
    max_postings_entries_accessed: usize,
    max_total_postings_reads: usize,
    max_candidate_rows_accessed: usize,
}

impl Default for OfflineTrigramQueryLimits {
    fn default() -> Self {
        Self {
            k: OFFLINE_TRIGRAM_K,
            max_postings_entries_accessed: OFFLINE_MAX_POSTINGS_ENTRIES_ACCESSED,
            max_total_postings_reads: OFFLINE_MAX_TOTAL_POSTINGS_READS,
            max_candidate_rows_accessed: OFFLINE_MAX_CANDIDATE_ROWS_ACCESSED,
        }
    }
}

/// Internal abstraction over a postings sequence so unit tests can count every
/// real element read independently (the production probe uses `Vec<u32>`).
trait PostingSeq {
    fn seq_len(&self) -> usize;
    fn seq_get(&self, index: usize) -> u32;
}

impl PostingSeq for Vec<u32> {
    fn seq_len(&self) -> usize {
        self.len()
    }

    fn seq_get(&self, index: usize) -> u32 {
        self[index]
    }
}

fn storage_error(error: rusqlite::Error) -> OfflineTrigramError {
    OfflineTrigramError::Storage {
        message: error.to_string(),
    }
}

fn elapsed_ns(nanos: u128) -> u64 {
    u64::try_from(nanos).unwrap_or(u64::MAX)
}

/// Read `VmRSS` and `VmHWM` (KiB) from `/proc/self/status`; `None` elsewhere.
fn read_process_memory_kb() -> (Option<u64>, Option<u64>) {
    let mut rss = None;
    let mut hwm = None;
    let Ok(text) = fs::read_to_string("/proc/self/status") else {
        return (rss, hwm);
    };
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            rss = rest
                .split_whitespace()
                .next()
                .and_then(|value| value.parse::<u64>().ok());
        } else if let Some(rest) = line.strip_prefix("VmHWM:") {
            hwm = rest
                .split_whitespace()
                .next()
                .and_then(|value| value.parse::<u64>().ok());
        }
    }
    (rss, hwm)
}

fn load_symbols_from_store(
    store: &crate::store::Store,
) -> Result<Vec<SymbolSubstringEntry>, OfflineTrigramError> {
    let mut symbols = Vec::new();
    let mut stmt = store
        .conn()
        .prepare("SELECT id, name, scheme, kind, lang, container FROM symbols")
        .map_err(storage_error)?;
    let rows = stmt
        .query_map([], |row| {
            Ok(SymbolSubstringEntry {
                symbol_id: row.get(0)?,
                name: row.get(1)?,
                scheme: row.get(2)?,
                kind: row.get(3)?,
                lang: row.get(4)?,
                container: row.get(5)?,
            })
        })
        .map_err(storage_error)?;
    for row in rows {
        symbols.push(row.map_err(storage_error)?);
    }
    Ok(symbols)
}

fn hash_len_prefixed(hasher: &mut blake3::Hasher, bytes: &[u8]) {
    hasher.update(&(bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn symbol_table_fingerprint(symbols: &[SymbolSubstringEntry]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"openxref-offline-symbol-table-v1");
    hasher.update(&(symbols.len() as u64).to_le_bytes());
    for symbol in symbols {
        hasher.update(&symbol.symbol_id.to_le_bytes());
        hash_len_prefixed(&mut hasher, symbol.name.as_bytes());
        hash_len_prefixed(&mut hasher, symbol.scheme.as_bytes());
        hash_len_prefixed(&mut hasher, symbol.kind.as_bytes());
        hash_len_prefixed(&mut hasher, symbol.lang.as_bytes());
        match &symbol.container {
            Some(container) => {
                hasher.update(&[1u8]);
                hash_len_prefixed(&mut hasher, container.as_bytes());
            }
            None => {
                hasher.update(&[0u8]);
            }
        }
    }
    hasher.finalize().to_hex().to_string()
}

fn build_trigram_postings(
    symbols: &[SymbolSubstringEntry],
) -> (
    HashMap<[u8; OFFLINE_TRIGRAM_BYTES], Vec<u32>>,
    OfflineTrigramIndexStats,
) {
    let mut postings: HashMap<[u8; OFFLINE_TRIGRAM_BYTES], Vec<u32>> = HashMap::new();
    let mut raw_occurrences = 0usize;
    let mut short_symbols_skipped = 0usize;
    let mut duplicates_removed = 0usize;
    for (ordinal, symbol) in symbols.iter().enumerate() {
        let bytes = symbol.name.as_bytes();
        if bytes.len() < OFFLINE_TRIGRAM_BYTES {
            short_symbols_skipped += 1;
            continue;
        }
        let ordinal = u32::try_from(ordinal).expect("offline snapshot symbol ordinal exceeds u32");
        raw_occurrences += bytes.len() - OFFLINE_TRIGRAM_BYTES + 1;
        for window in bytes.windows(OFFLINE_TRIGRAM_BYTES) {
            let gram = [window[0], window[1], window[2]];
            match postings.entry(gram) {
                Entry::Vacant(entry) => {
                    entry.insert(vec![ordinal]);
                }
                Entry::Occupied(mut entry) => {
                    let list = entry.get_mut();
                    if list.last() == Some(&ordinal) {
                        duplicates_removed += 1;
                    } else {
                        list.push(ordinal);
                    }
                }
            }
        }
    }
    let lengths: Vec<usize> = postings.values().map(Vec::len).collect();
    let postings_entries = lengths.iter().sum();
    let min_postings_length = lengths.iter().copied().min().unwrap_or(0);
    let max_postings_length = lengths.iter().copied().max().unwrap_or(0);
    let mean_postings_length = if lengths.is_empty() {
        0.0
    } else {
        let mean = postings_entries as f64 / lengths.len() as f64;
        (mean * 10_000.0).round() / 10_000.0
    };
    let stats = OfflineTrigramIndexStats {
        symbols_total: symbols.len(),
        symbols_skipped_short_than_3_bytes: short_symbols_skipped,
        symbols_indexed_with_trigrams: symbols.len() - short_symbols_skipped,
        raw_trigram_occurrences: raw_occurrences,
        duplicate_occurrences_removed_within_symbol: duplicates_removed,
        distinct_grams: postings.len(),
        postings_entries,
        min_postings_length,
        max_postings_length,
        mean_postings_length,
    };
    (postings, stats)
}

fn logical_memory_for(
    binding: &OfflineTrigramBinding,
    symbols: &[SymbolSubstringEntry],
    postings: &HashMap<[u8; OFFLINE_TRIGRAM_BYTES], Vec<u32>>,
) -> OfflineTrigramLogicalMemory {
    let binding_text_bytes = (binding.snapshot_id.len()
        + binding.database_path.len()
        + binding.symbol_table_fingerprint_algorithm.len()
        + binding.symbol_table_fingerprint.len()) as u64;
    let symbols_vec_struct_bytes = std::mem::size_of::<Vec<SymbolSubstringEntry>>() as u64;
    let symbol_struct_bytes = std::mem::size_of_val(symbols) as u64;
    let mut symbol_text_payload_bytes = 0u64;
    for symbol in symbols {
        symbol_text_payload_bytes += symbol.name.len() as u64
            + symbol.scheme.len() as u64
            + symbol.kind.len() as u64
            + symbol.lang.len() as u64
            + symbol
                .container
                .as_ref()
                .map_or(0, |value| value.len() as u64);
    }
    let postings_hashmap_struct_bytes =
        std::mem::size_of::<HashMap<[u8; OFFLINE_TRIGRAM_BYTES], Vec<u32>>>() as u64;
    let distinct_grams = postings.len() as u64;
    let postings_entries: u64 = postings.values().map(|list| list.len() as u64).sum();
    let hashmap_capacity_entries = postings.capacity() as u64;
    let hashmap_bucket_estimate_bytes = hashmap_capacity_entries
        * (std::mem::size_of::<([u8; OFFLINE_TRIGRAM_BYTES], Vec<u32>)>() as u64 + 1);
    let postings_gram_key_bytes = distinct_grams * OFFLINE_TRIGRAM_BYTES as u64;
    let postings_vec_header_bytes = distinct_grams * std::mem::size_of::<Vec<u32>>() as u64;
    let postings_ordinal_payload_bytes = postings_entries * std::mem::size_of::<u32>() as u64;
    let total_estimated_bytes = binding_text_bytes
        + symbols_vec_struct_bytes
        + symbol_struct_bytes
        + symbol_text_payload_bytes
        + postings_hashmap_struct_bytes
        + hashmap_bucket_estimate_bytes
        + postings_gram_key_bytes
        + postings_vec_header_bytes
        + postings_ordinal_payload_bytes;
    OfflineTrigramLogicalMemory {
        binding_text_bytes,
        symbols_vec_struct_bytes,
        symbol_struct_bytes,
        symbol_text_payload_bytes,
        postings_hashmap_struct_bytes,
        hashmap_capacity_entries,
        hashmap_bucket_estimate_bytes,
        postings_gram_key_bytes,
        postings_vec_header_bytes,
        postings_ordinal_payload_bytes,
        total_estimated_bytes,
    }
}

fn membership_contains<P: PostingSeq>(
    ordered_list: &P,
    ordinal: u32,
    max_total_postings_reads: usize,
    total_reads: &mut usize,
    membership_probes: &mut usize,
    membership_equality_reads: &mut usize,
) -> Option<bool> {
    let mut low = 0usize;
    let mut high = ordered_list.seq_len();
    while low < high {
        if *total_reads >= max_total_postings_reads {
            return None;
        }
        let middle = (low + high) / 2;
        let value = ordered_list.seq_get(middle);
        *total_reads += 1;
        *membership_probes += 1;
        if value < ordinal {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    if low < ordered_list.seq_len() {
        if *total_reads >= max_total_postings_reads {
            return None;
        }
        let value = ordered_list.seq_get(low);
        *total_reads += 1;
        *membership_equality_reads += 1;
        Some(value == ordinal)
    } else {
        Some(false)
    }
}

fn base_work(limits: OfflineTrigramQueryLimits, query_bytes_len: usize) -> OfflineTrigramQueryWork {
    OfflineTrigramQueryWork {
        algorithm: OFFLINE_TRIGRAM_ALGORITHM,
        trigram_bytes: OFFLINE_TRIGRAM_BYTES,
        k: limits.k,
        max_postings_entries_accessed: limits.max_postings_entries_accessed,
        max_total_postings_reads: limits.max_total_postings_reads,
        max_candidate_rows_accessed: limits.max_candidate_rows_accessed,
        query_bytes_len,
        query_trigram_occurrences: 0,
        distinct_query_trigrams: 0,
        postings_lists_fetched: 0,
        missing_trigram_count: 0,
        postings_entries_accessed: 0,
        total_postings_reads: 0,
        postings_membership_probes: 0,
        postings_membership_equality_reads: 0,
        gram_membership_checks: 0,
        candidate_rows_accessed: 0,
        exact_matches_seen: 0,
        entries_returned: 0,
        driver_gram_hex: None,
        driver_postings_length: 0,
    }
}

fn gram_hex(gram: [u8; OFFLINE_TRIGRAM_BYTES]) -> String {
    format!("{:02x}{:02x}{:02x}", gram[0], gram[1], gram[2])
}

fn query_core<P: PostingSeq>(
    snapshot_id: &str,
    query: &str,
    symbols: &[SymbolSubstringEntry],
    postings: &HashMap<[u8; OFFLINE_TRIGRAM_BYTES], P>,
    limits: OfflineTrigramQueryLimits,
) -> OfflineTrigramQueryPage {
    let query_bytes = query.as_bytes();
    let mut work = base_work(limits, query_bytes.len());
    if query_bytes.len() < OFFLINE_TRIGRAM_BYTES {
        return OfflineTrigramQueryPage {
            snapshot_id: snapshot_id.to_string(),
            query: query.to_string(),
            outcome: OfflineTrigramOutcome::Unsupported,
            partial_reason: None,
            entries: Vec::new(),
            work,
        };
    }

    let occurrences = query_bytes.len() - OFFLINE_TRIGRAM_BYTES + 1;
    let mut grams: Vec<[u8; OFFLINE_TRIGRAM_BYTES]> = Vec::new();
    for window in query_bytes.windows(OFFLINE_TRIGRAM_BYTES) {
        let gram = [window[0], window[1], window[2]];
        if !grams.contains(&gram) {
            grams.push(gram);
        }
    }
    work.query_trigram_occurrences = occurrences;
    work.distinct_query_trigrams = grams.len();
    work.postings_lists_fetched = grams.len();

    let mut lists: Vec<Option<&P>> = Vec::with_capacity(grams.len());
    let mut missing = 0usize;
    for gram in &grams {
        match postings.get(gram) {
            Some(list) => lists.push(Some(list)),
            None => {
                missing += 1;
                lists.push(None);
            }
        }
    }
    work.missing_trigram_count = missing;
    if missing > 0 {
        return OfflineTrigramQueryPage {
            snapshot_id: snapshot_id.to_string(),
            query: query.to_string(),
            outcome: OfflineTrigramOutcome::Complete,
            partial_reason: None,
            entries: Vec::new(),
            work,
        };
    }

    let driver_position = (0..grams.len())
        .min_by(|&left, &right| {
            let left_list = lists[left].expect("missing gram counted above");
            let right_list = lists[right].expect("missing gram counted above");
            left_list
                .seq_len()
                .cmp(&right_list.seq_len())
                .then_with(|| grams[left].cmp(&grams[right]))
        })
        .expect("at least one trigram");
    let driver_gram = grams[driver_position];
    let driver = lists[driver_position].expect("missing gram counted above");
    let other_lists: Vec<&P> = (0..grams.len())
        .filter(|&position| position != driver_position)
        .map(|position| lists[position].expect("missing gram counted above"))
        .collect();

    let mut entries: Vec<SymbolSubstringEntry> = Vec::new();
    let mut postings_entries_accessed = 0usize;
    let mut total_postings_reads = 0usize;
    let mut membership_probes = 0usize;
    let mut membership_equality_reads = 0usize;
    let mut gram_membership_checks = 0usize;
    let mut candidate_rows_accessed = 0usize;
    let mut exact_matches_seen = 0usize;
    let mut truncated = false;
    let mut partial_reason: Option<OfflineTrigramPartialReason> = None;
    let mut cursor = 0usize;
    let driver_len = driver.seq_len();

    while cursor < driver_len {
        if postings_entries_accessed >= limits.max_postings_entries_accessed
            || total_postings_reads >= limits.max_total_postings_reads
        {
            partial_reason = Some(OfflineTrigramPartialReason::PostingsBudgetExhausted);
            break;
        }
        let ordinal = driver.seq_get(cursor);
        cursor += 1;
        postings_entries_accessed += 1;
        total_postings_reads += 1;
        let mut all_present = true;
        for &other in &other_lists {
            if total_postings_reads >= limits.max_total_postings_reads {
                partial_reason = Some(OfflineTrigramPartialReason::PostingsBudgetExhausted);
                break;
            }
            gram_membership_checks += 1;
            match membership_contains(
                other,
                ordinal,
                limits.max_total_postings_reads,
                &mut total_postings_reads,
                &mut membership_probes,
                &mut membership_equality_reads,
            ) {
                None => {
                    partial_reason = Some(OfflineTrigramPartialReason::PostingsBudgetExhausted);
                    break;
                }
                Some(false) => {
                    all_present = false;
                    break;
                }
                Some(true) => {}
            }
        }
        if partial_reason.is_some() {
            break;
        }
        if !all_present {
            continue;
        }
        if candidate_rows_accessed >= limits.max_candidate_rows_accessed {
            partial_reason = Some(OfflineTrigramPartialReason::CandidateBudgetExhausted);
            break;
        }
        candidate_rows_accessed += 1;
        let symbol = &symbols[ordinal as usize];
        if symbol.name.contains(query) {
            exact_matches_seen += 1;
            if entries.len() == limits.k {
                truncated = true;
                break;
            }
            entries.push(symbol.clone());
        }
    }

    let outcome = if truncated {
        OfflineTrigramOutcome::Truncated
    } else if partial_reason.is_some() {
        OfflineTrigramOutcome::Partial
    } else {
        OfflineTrigramOutcome::Complete
    };
    work.postings_entries_accessed = postings_entries_accessed;
    work.total_postings_reads = total_postings_reads;
    work.postings_membership_probes = membership_probes;
    work.postings_membership_equality_reads = membership_equality_reads;
    work.gram_membership_checks = gram_membership_checks;
    work.candidate_rows_accessed = candidate_rows_accessed;
    work.exact_matches_seen = exact_matches_seen;
    work.entries_returned = entries.len();
    work.driver_gram_hex = Some(gram_hex(driver_gram));
    work.driver_postings_length = driver_len;
    OfflineTrigramQueryPage {
        snapshot_id: snapshot_id.to_string(),
        query: query.to_string(),
        outcome,
        partial_reason: if outcome == OfflineTrigramOutcome::Partial {
            partial_reason
        } else {
            None
        },
        entries,
        work,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    struct CountingList {
        values: Vec<u32>,
        reads: Cell<usize>,
    }

    impl CountingList {
        fn new(values: Vec<u32>) -> Self {
            Self {
                values,
                reads: Cell::new(0),
            }
        }
    }

    impl PostingSeq for CountingList {
        fn seq_len(&self) -> usize {
            self.values.len()
        }

        fn seq_get(&self, index: usize) -> u32 {
            self.reads.set(self.reads.get() + 1);
            self.values[index]
        }
    }

    fn entry(symbol_id: i64, name: &str) -> SymbolSubstringEntry {
        SymbolSubstringEntry {
            symbol_id,
            name: name.to_string(),
            scheme: "l1".to_string(),
            kind: "function".to_string(),
            lang: "c".to_string(),
            container: None,
        }
    }

    fn sorted_symbols(mut symbols: Vec<SymbolSubstringEntry>) -> Vec<SymbolSubstringEntry> {
        symbols.sort_by(|left, right| {
            left.name
                .as_bytes()
                .cmp(right.name.as_bytes())
                .then_with(|| left.symbol_id.cmp(&right.symbol_id))
        });
        symbols
    }

    fn dense_symbols(total: usize) -> Vec<SymbolSubstringEntry> {
        let half = total / 2;
        let mut symbols = Vec::with_capacity(total);
        for index in 0..half {
            symbols.push(entry(index as i64 + 1, "abc_x_bcd"));
        }
        for index in 0..(total - half) {
            symbols.push(entry(1_000_000 + index as i64, "bcd"));
        }
        sorted_symbols(symbols)
    }

    #[test]
    fn report_output_must_be_outside_index_tree_and_never_overwrite_existing() {
        let temp = tempfile::tempdir().unwrap();
        let index = temp.path().join("index");
        fs::create_dir_all(&index).unwrap();
        let current = index.join("CURRENT");
        let sqlite = index.join("index.sqlite");
        fs::write(&current, "gen-abc-123456789\n").unwrap();
        fs::write(&sqlite, "SQLITE_SENTINEL_BYTES").unwrap();
        let current_before = fs::read(&current).unwrap();
        let sqlite_before = fs::read(&sqlite).unwrap();

        for (target, expected_name) in [
            (current.clone(), "CURRENT"),
            (sqlite.clone(), "index.sqlite"),
        ] {
            match validate_report_output_path(&index, &target) {
                Err(OfflineTrigramError::OutputPathReservedName { name, .. }) => {
                    assert_eq!(name, expected_name);
                }
                other => {
                    panic!("index critical file {target:?} must be rejected as reserved: {other:?}")
                }
            }
        }
        for target in [index.join("new-report.json"), index.clone()] {
            match validate_report_output_path(&index, &target) {
                Err(OfflineTrigramError::OutputPathInsideIndex { .. }) => {}
                other => {
                    panic!("index target {target:?} must be rejected as inside index: {other:?}")
                }
            }
        }
        assert_eq!(fs::read(&current).unwrap(), current_before);
        assert_eq!(fs::read(&sqlite).unwrap(), sqlite_before);
        assert!(!index.join("new-report.json").exists());

        // Reserved index file names are rejected anywhere, even outside the
        // index tree or when they do not exist yet.
        for name in ["CURRENT", "index.sqlite", "manifest.json"] {
            let reserved = temp.path().join("other-dir").join(name);
            match validate_report_output_path(&index, &reserved) {
                Err(OfflineTrigramError::OutputPathReservedName { name: got, .. }) => {
                    assert_eq!(got, name);
                }
                other => panic!("reserved name {name} must be rejected: {other:?}"),
            }
            assert!(!reserved.exists());
        }

        // Lexical `..` entry back into the index tree is still rejected.
        let dotted = temp
            .path()
            .join("index")
            .join("..")
            .join("index")
            .join("report.json");
        assert!(matches!(
            validate_report_output_path(&index, &dotted),
            Err(OfflineTrigramError::OutputPathInsideIndex { .. })
        ));
        assert!(!index.join("report.json").exists());

        // Existing file outside the tree is never overwritten.
        let existing = temp.path().join("existing-report.json");
        fs::write(&existing, "keep-me\n").unwrap();
        assert!(matches!(
            validate_report_output_path(&index, &existing),
            Err(OfflineTrigramError::OutputPathAlreadyExists { .. })
        ));
        assert_eq!(fs::read_to_string(&existing).unwrap(), "keep-me\n");
        assert!(matches!(
            write_report_new(&existing, "overwrite\n"),
            Err(OfflineTrigramError::OutputPathAlreadyExists { .. })
        ));
        assert_eq!(fs::read_to_string(&existing).unwrap(), "keep-me\n");

        // Positive control: a fresh report outside the tree succeeds, even
        // when its parent directory does not exist yet.
        let new_output = temp.path().join("reports/sub/rust-probe.json");
        let resolved = validate_report_output_path(&index, &new_output).unwrap();
        write_report_new(&resolved, "{\"ok\":true}\n").unwrap();
        assert_eq!(fs::read_to_string(&new_output).unwrap(), "{\"ok\":true}\n");
        assert_eq!(fs::read(&current).unwrap(), current_before);
        assert_eq!(fs::read(&sqlite).unwrap(), sqlite_before);
        assert!(matches!(
            validate_report_output_path(&index, &new_output),
            Err(OfflineTrigramError::OutputPathAlreadyExists { .. })
        ));

        #[cfg(unix)]
        {
            let link = temp.path().join("link-to-current");
            std::os::unix::fs::symlink(&current, &link).unwrap();
            assert!(matches!(
                validate_report_output_path(&index, &link),
                Err(OfflineTrigramError::OutputPathInsideIndex { .. })
            ));
            assert_eq!(fs::read(&current).unwrap(), current_before);
        }
    }

    #[test]
    fn dense_false_candidate_total_postings_reads_are_budgeted_10k_and_100k() {
        for (total, expected_driver) in [(10_000usize, 267usize), (100_000usize, 220usize)] {
            let symbols = dense_symbols(total);
            let (postings, _) = build_trigram_postings(&symbols);
            let counting: HashMap<[u8; 3], CountingList> = postings
                .into_iter()
                .map(|(gram, values)| (gram, CountingList::new(values)))
                .collect();
            let page = query_core(
                "dense-test",
                "abcd",
                &symbols,
                &counting,
                OfflineTrigramQueryLimits::default(),
            );
            assert_eq!(page.outcome, OfflineTrigramOutcome::Partial, "{total}");
            assert_eq!(
                page.partial_reason,
                Some(OfflineTrigramPartialReason::PostingsBudgetExhausted),
                "{total}"
            );
            assert!(page.entries.is_empty(), "{total}");
            let work = &page.work;
            assert_eq!(work.total_postings_reads, 4096, "{total}");
            assert_eq!(work.postings_entries_accessed, expected_driver, "{total}");
            assert!(work.postings_membership_probes > 0, "{total}");
            assert_eq!(
                work.total_postings_reads,
                work.postings_entries_accessed
                    + work.postings_membership_probes
                    + work.postings_membership_equality_reads,
                "{total}"
            );
            let actual_reads: usize = counting.values().map(|list| list.reads.get()).sum();
            assert_eq!(actual_reads, work.total_postings_reads, "{total}");
            let driver_hex = work.driver_gram_hex.as_deref().unwrap();
            assert_eq!(driver_hex, "616263", "{total}");
            let driver_gram = [0x61, 0x62, 0x63];
            assert_eq!(
                counting[&driver_gram].reads.get(),
                work.postings_entries_accessed,
                "{total}"
            );
            assert_eq!(work.exact_matches_seen, 0, "{total}");
            assert_eq!(work.entries_returned, 0, "{total}");
        }
    }

    fn query_with_limits(
        symbols: &[SymbolSubstringEntry],
        query: &str,
        limits: OfflineTrigramQueryLimits,
    ) -> OfflineTrigramQueryPage {
        let (postings, _) = build_trigram_postings(symbols);
        query_core("bound-test", query, symbols, &postings, limits)
    }

    fn small_limits(total: usize, candidates: usize) -> OfflineTrigramQueryLimits {
        OfflineTrigramQueryLimits {
            k: OFFLINE_TRIGRAM_K,
            max_postings_entries_accessed: OFFLINE_MAX_POSTINGS_ENTRIES_ACCESSED,
            max_total_postings_reads: total,
            max_candidate_rows_accessed: candidates,
        }
    }

    #[test]
    fn zero_exact_unproven_and_k_plus_one_last_read_boundaries() {
        let one = sorted_symbols(vec![entry(1, "abcd")]);
        let zero = query_with_limits(&one, "abcd", small_limits(0, 4096));
        assert_eq!(zero.outcome, OfflineTrigramOutcome::Partial);
        assert_eq!(
            zero.partial_reason,
            Some(OfflineTrigramPartialReason::PostingsBudgetExhausted)
        );
        assert!(zero.entries.is_empty());
        assert_eq!(zero.work.total_postings_reads, 0);
        assert_eq!(zero.work.postings_entries_accessed, 0);
        assert_eq!(zero.work.candidate_rows_accessed, 0);

        // One `abcd` candidate needs driver 1 + binary probe 1 + equality
        // confirmation 1 = 3 postings reads.
        let exact = query_with_limits(&one, "abcd", small_limits(3, 4096));
        assert_eq!(exact.outcome, OfflineTrigramOutcome::Complete);
        assert_eq!(exact.entries.len(), 1);
        assert_eq!(exact.work.total_postings_reads, 3);
        assert_eq!(exact.work.postings_entries_accessed, 1);
        assert_eq!(exact.work.postings_membership_probes, 1);
        assert_eq!(exact.work.postings_membership_equality_reads, 1);

        let unproven = query_with_limits(&one, "abcd", small_limits(2, 4096));
        assert_eq!(unproven.outcome, OfflineTrigramOutcome::Partial);
        assert_eq!(
            unproven.partial_reason,
            Some(OfflineTrigramPartialReason::PostingsBudgetExhausted)
        );
        assert!(unproven.entries.is_empty());
        assert_eq!(unproven.work.total_postings_reads, 2);
        assert_eq!(unproven.work.candidate_rows_accessed, 0);
        assert_eq!(unproven.work.postings_membership_equality_reads, 0);

        // K+1 match on the exactly last allowed postings read: truncated at
        // budget boundary, not partial. One read less stops at K matches and is
        // explicit partial (it cannot claim complete/truncated without K+1).
        let twenty_one = sorted_symbols(
            (0..21)
                .map(|index| entry(index as i64 + 1, &format!("xyz_{index:02}")))
                .collect(),
        );
        let truncated = query_with_limits(&twenty_one, "xyz", small_limits(21, 4096));
        assert_eq!(truncated.outcome, OfflineTrigramOutcome::Truncated);
        assert_eq!(truncated.entries.len(), 20);
        assert_eq!(truncated.work.exact_matches_seen, 21);
        assert_eq!(truncated.work.total_postings_reads, 21);
        assert_eq!(truncated.work.postings_membership_probes, 0);

        let partial = query_with_limits(&twenty_one, "xyz", small_limits(20, 4096));
        assert_eq!(partial.outcome, OfflineTrigramOutcome::Partial);
        assert_eq!(
            partial.partial_reason,
            Some(OfflineTrigramPartialReason::PostingsBudgetExhausted)
        );
        assert_eq!(partial.entries.len(), 20);
        assert_eq!(partial.work.exact_matches_seen, 20);
        assert_eq!(partial.work.total_postings_reads, 20);
    }

    #[test]
    fn partial_retains_prior_ordered_matches_when_later_false_candidates_exhaust_budget() {
        let mut symbols = vec![entry(1, "abcd_a"), entry(2, "abcd_b")];
        for index in 0..5000 {
            symbols.push(entry(1000 + index, &format!("abc~bcd_{index:04}")));
        }
        let symbols = sorted_symbols(symbols);
        let page = query_with_limits(&symbols, "abcd", small_limits(4096, 4096));
        assert_eq!(page.outcome, OfflineTrigramOutcome::Partial);
        assert_eq!(
            page.partial_reason,
            Some(OfflineTrigramPartialReason::PostingsBudgetExhausted)
        );
        let ids: Vec<i64> = page.entries.iter().map(|entry| entry.symbol_id).collect();
        assert_eq!(ids, vec![1, 2]);
        assert_eq!(page.work.exact_matches_seen, 2);
        assert_eq!(page.work.total_postings_reads, 4096);
    }

    #[test]
    fn candidate_verification_budget_is_separate_from_postings_reads() {
        let symbols = sorted_symbols(vec![
            entry(1, "abc_bcd_cde"),
            entry(2, "abc_bcd_cde_2"),
            entry(3, "abcde"),
        ]);
        let limits = OfflineTrigramQueryLimits {
            k: OFFLINE_TRIGRAM_K,
            max_postings_entries_accessed: OFFLINE_MAX_POSTINGS_ENTRIES_ACCESSED,
            max_total_postings_reads: OFFLINE_MAX_TOTAL_POSTINGS_READS,
            max_candidate_rows_accessed: 1,
        };
        let page = query_with_limits(&symbols, "abcde", limits);
        assert_eq!(page.outcome, OfflineTrigramOutcome::Partial);
        assert_eq!(
            page.partial_reason,
            Some(OfflineTrigramPartialReason::CandidateBudgetExhausted)
        );
        assert!(page.entries.is_empty());
        assert_eq!(page.work.candidate_rows_accessed, 1);
        assert_eq!(page.work.exact_matches_seen, 0);
        assert!(page.work.total_postings_reads < OFFLINE_MAX_TOTAL_POSTINGS_READS);
    }

    #[test]
    fn same_name_unicode_literal_false_candidate_and_unsupported_semantics() {
        let symbols = sorted_symbols(vec![
            entry(30, "dup"),
            entry(10, "dup"),
            entry(20, "dup"),
            entry(1, "abc_bcd_cde"),
            entry(2, "abcde"),
            entry(3, "caf\u{e9}_x"),
            entry(4, "cafe\u{301}_x"),
            entry(5, "op+a"),
            entry(6, "a%b"),
            entry(7, "a_b"),
            entry(8, "a*b"),
            entry(9, "axb"),
        ]);
        let (postings, _) = build_trigram_postings(&symbols);

        let dup = query_core(
            "bound-test",
            "dup",
            &symbols,
            &postings,
            OfflineTrigramQueryLimits::default(),
        );
        assert_eq!(dup.outcome, OfflineTrigramOutcome::Complete);
        assert_eq!(
            dup.entries
                .iter()
                .map(|entry| entry.symbol_id)
                .collect::<Vec<_>>(),
            vec![10, 20, 30]
        );

        let false_candidate = query_core(
            "bound-test",
            "abcde",
            &symbols,
            &postings,
            OfflineTrigramQueryLimits::default(),
        );
        assert_eq!(false_candidate.outcome, OfflineTrigramOutcome::Complete);
        assert_eq!(
            false_candidate
                .entries
                .iter()
                .map(|entry| entry.symbol_id)
                .collect::<Vec<_>>(),
            vec![2]
        );
        assert_eq!(false_candidate.work.exact_matches_seen, 1);
        assert!(false_candidate.work.candidate_rows_accessed >= 2);

        for (query, expected) in [
            ("caf\u{e9}", vec![3]),
            ("cafe\u{301}", vec![4]),
            ("op+", vec![5]),
            ("a%b", vec![6]),
            ("a_b", vec![7]),
            ("a*b", vec![8]),
        ] {
            let page = query_core(
                "bound-test",
                query,
                &symbols,
                &postings,
                OfflineTrigramQueryLimits::default(),
            );
            assert_eq!(page.outcome, OfflineTrigramOutcome::Complete, "{query}");
            assert_eq!(
                page.entries
                    .iter()
                    .map(|entry| entry.symbol_id)
                    .collect::<Vec<_>>(),
                expected,
                "{query}"
            );
        }

        for query in ["a", "ab", "\u{e9}"] {
            let page = query_core(
                "bound-test",
                query,
                &symbols,
                &postings,
                OfflineTrigramQueryLimits::default(),
            );
            assert_eq!(page.outcome, OfflineTrigramOutcome::Unsupported, "{query}");
            assert!(page.entries.is_empty());
            assert_eq!(page.work.total_postings_reads, 0);
            assert_eq!(page.work.candidate_rows_accessed, 0);
        }
        let boundary = query_core(
            "bound-test",
            "\u{4e2d}",
            &symbols,
            &postings,
            OfflineTrigramQueryLimits::default(),
        );
        assert_eq!(boundary.outcome, OfflineTrigramOutcome::Complete);
        assert!(boundary.entries.is_empty());
        assert_eq!(boundary.work.missing_trigram_count, 1);
        assert_eq!(boundary.work.total_postings_reads, 0);
    }
}
