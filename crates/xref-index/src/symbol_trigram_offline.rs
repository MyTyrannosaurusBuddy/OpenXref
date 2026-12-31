//! Offline Rust UTF-8 trigram candidate probe (#113).
//!
//! This module is deliberately **not** wired into the production searcher,
//! server, API, Web UI or index format. It provides a narrow, explicitly
//! snapshot-bound in-memory index used by the offline probe example and tests:
//! symbols are loaded read-only from one pinned published generation through
//! an immutable SQLite connection (`mode=ro&immutable=1`, validated
//! manifest/meta/format/relationship-schema/canonical path, no WAL/SHM
//! creation, no CURRENT lookup), and the resulting index keeps the generation,
//! canonical database path and a deterministic symbol-table fingerprint as its
//! bound identity. No external symbol table can be injected and queries cannot
//! ask it to read another snapshot.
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
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

use rusqlite::OptionalExtension;
use thiserror::Error;

use crate::search::validate_generation_id;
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
/// Independent offline sidecar magic (not the production index format).
pub const OFFLINE_SIDECAR_MAGIC: &[u8; 8] = b"OXTRSIDE";
/// Independent offline sidecar format version; unknown versions reject.
pub const OFFLINE_SIDECAR_FORMAT_VERSION: u32 = 1;
const MAX_OFFLINE_SIDECAR_BYTES: u64 = 1 << 30;
const MAX_OFFLINE_SIDECAR_STRING_BYTES: usize = 65_536;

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
    /// The SQLite connection actually opened a different database path than
    /// the canonical path bound by the snapshot identity.
    #[error("opened SQLite database path {opened:?} does not match bound path {expected:?}")]
    OpenedDatabaseMismatch { expected: String, opened: String },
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
    /// Sidecar read-only input I/O error.
    #[error("sidecar input error at {path:?}: {message}")]
    SidecarIo { path: String, message: String },
    /// Sidecar magic/header/field format error.
    #[error("invalid offline sidecar format: {message}")]
    SidecarFormat { message: String },
    /// Sidecar version is not supported.
    #[error("unsupported offline sidecar format version {version} (expected {expected})")]
    SidecarUnsupportedVersion { version: u32, expected: u32 },
    /// Sidecar ended before all declared data was read.
    #[error("offline sidecar is truncated: {message}")]
    SidecarTruncated { message: String },
    /// Sidecar counts/order/stats are inconsistent or corrupted.
    #[error("offline sidecar is corrupt/inconsistent: {message}")]
    SidecarCorrupt { message: String },
    /// Sidecar payload/header checksum mismatch.
    #[error("offline sidecar checksum mismatch: expected {expected}, actual {actual}")]
    SidecarChecksumMismatch { expected: String, actual: String },
    /// Sidecar's bound snapshot generation differs from the loaded snapshot.
    #[error(
        "offline sidecar snapshot generation mismatch: sidecar {sidecar:?}, loaded {loaded:?}"
    )]
    SidecarSnapshotMismatch { sidecar: String, loaded: String },
    /// Sidecar's bound canonical database path differs (same generation name
    /// across different roots is not a snapshot identity).
    #[error(
        "offline sidecar database path mismatch (generation names are not unique across roots): sidecar {sidecar:?}, loaded {loaded:?}"
    )]
    SidecarDatabasePathMismatch { sidecar: String, loaded: String },
    /// Sidecar's symbol-table count/fingerprint differs from the loaded table.
    #[error(
        "offline sidecar symbol table identity mismatch: sidecar count {sidecar_symbol_count} fingerprint {sidecar_fingerprint:?}, loaded count {loaded_symbol_count} fingerprint {loaded_fingerprint:?}"
    )]
    SidecarSymbolTableMismatch {
        sidecar_symbol_count: usize,
        loaded_symbol_count: usize,
        sidecar_fingerprint: String,
        loaded_fingerprint: String,
    },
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

/// Result of writing one deterministic offline sidecar new file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineSidecarWriteReport {
    pub bytes_written: u64,
    pub blake3: String,
}

/// Fresh-process open measurements for opening a bound snapshot symbol table
/// plus one validated offline sidecar (no trigram rebuild).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineSidecarLoadMeasurements {
    pub open_searcher_ns: u64,
    pub load_symbols_ns: u64,
    pub sort_symbols_ns: u64,
    pub symbol_table_fingerprint_ns: u64,
    pub sidecar_decode_ns: u64,
    pub total_open_ns: u64,
    pub sidecar_file_bytes: u64,
    pub sidecar_checksum_blake3: String,
    pub rss_before_kb: Option<u64>,
    pub vm_hwm_before_kb: Option<u64>,
    pub rss_after_open_kb: Option<u64>,
    pub rss_after_symbols_load_kb: Option<u64>,
    pub rss_after_store_drop_kb: Option<u64>,
    pub rss_after_sort_kb: Option<u64>,
    pub rss_after_sidecar_decode_kb: Option<u64>,
    pub vm_hwm_after_open_kb: Option<u64>,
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
    index_root: PathBuf,
    sidecar_load: Option<OfflineSidecarLoadMeasurements>,
}

struct LoadedBoundSymbols {
    binding: OfflineTrigramBinding,
    symbols: Vec<SymbolSubstringEntry>,
    index_root: PathBuf,
    open_searcher_ns: u64,
    load_symbols_ns: u64,
    sort_symbols_ns: u64,
    symbol_table_fingerprint_ns: u64,
    rss_before_kb: Option<u64>,
    vm_hwm_before_kb: Option<u64>,
    rss_after_open_kb: Option<u64>,
    rss_after_symbols_load_kb: Option<u64>,
    rss_after_store_drop_kb: Option<u64>,
    rss_after_sort_kb: Option<u64>,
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
        let loaded = load_bound_symbols(index_dir, generation)?;
        let build_started = Instant::now();
        let (postings, stats) = build_trigram_postings(&loaded.symbols);
        let build_postings_ns = elapsed_ns(build_started.elapsed().as_nanos());
        let (rss_after_index_build_kb, vm_hwm_after_index_build_kb) = read_process_memory_kb();
        let logical_memory = logical_memory_for(&loaded.binding, &loaded.symbols, &postings);
        let build = OfflineTrigramBuildMeasurements {
            open_searcher_ns: loaded.open_searcher_ns,
            load_symbols_ns: loaded.load_symbols_ns,
            sort_symbols_ns: loaded.sort_symbols_ns,
            symbol_table_fingerprint_ns: loaded.symbol_table_fingerprint_ns,
            build_postings_ns,
            total_build_ns: elapsed_ns(total_started.elapsed().as_nanos()),
            rss_before_kb: loaded.rss_before_kb,
            vm_hwm_before_kb: loaded.vm_hwm_before_kb,
            rss_after_open_kb: loaded.rss_after_open_kb,
            rss_after_symbols_load_kb: loaded.rss_after_symbols_load_kb,
            rss_after_store_drop_kb: loaded.rss_after_store_drop_kb,
            rss_after_sort_kb: loaded.rss_after_sort_kb,
            rss_after_index_build_kb,
            vm_hwm_after_index_build_kb,
        };
        Ok(Self {
            binding: loaded.binding,
            symbols: loaded.symbols,
            postings,
            stats,
            logical_memory,
            build,
            index_root: loaded.index_root,
            sidecar_load: None,
        })
    }

    /// Open one explicit fixed snapshot symbol table read-only and decode one
    /// offline sidecar candidate file, validating independent format/version,
    /// snapshot generation + canonical database path + symbol-table identity,
    /// payload checksum, counts and deterministic ordering before returning.
    /// Any mismatch/corruption is typed rejected; there is no fallback to
    /// rebuilding, CURRENT or another snapshot, and the input files are never
    /// modified.
    pub fn open_sidecar_generation(
        index_dir: &Path,
        generation: &str,
        sidecar_path: &Path,
    ) -> Result<Self, OfflineTrigramError> {
        let total_started = Instant::now();
        let loaded = load_bound_symbols(index_dir, generation)?;
        let decode_started = Instant::now();
        let decoded = decode_sidecar_file(sidecar_path, &loaded.binding, &loaded.symbols)?;
        let sidecar_decode_ns = elapsed_ns(decode_started.elapsed().as_nanos());
        let (rss_after_sidecar_decode_kb, vm_hwm_after_open_kb) = read_process_memory_kb();
        let total_open_ns = elapsed_ns(total_started.elapsed().as_nanos());
        let logical_memory =
            logical_memory_for(&loaded.binding, &loaded.symbols, &decoded.postings);
        let build = OfflineTrigramBuildMeasurements {
            open_searcher_ns: loaded.open_searcher_ns,
            load_symbols_ns: loaded.load_symbols_ns,
            sort_symbols_ns: loaded.sort_symbols_ns,
            symbol_table_fingerprint_ns: loaded.symbol_table_fingerprint_ns,
            build_postings_ns: 0,
            total_build_ns: total_open_ns,
            rss_before_kb: loaded.rss_before_kb,
            vm_hwm_before_kb: loaded.vm_hwm_before_kb,
            rss_after_open_kb: loaded.rss_after_open_kb,
            rss_after_symbols_load_kb: loaded.rss_after_symbols_load_kb,
            rss_after_store_drop_kb: loaded.rss_after_store_drop_kb,
            rss_after_sort_kb: loaded.rss_after_sort_kb,
            rss_after_index_build_kb: rss_after_sidecar_decode_kb,
            vm_hwm_after_index_build_kb: vm_hwm_after_open_kb,
        };
        let sidecar_load = OfflineSidecarLoadMeasurements {
            open_searcher_ns: loaded.open_searcher_ns,
            load_symbols_ns: loaded.load_symbols_ns,
            sort_symbols_ns: loaded.sort_symbols_ns,
            symbol_table_fingerprint_ns: loaded.symbol_table_fingerprint_ns,
            sidecar_decode_ns,
            total_open_ns,
            sidecar_file_bytes: decoded.file_bytes,
            sidecar_checksum_blake3: decoded.checksum_blake3,
            rss_before_kb: loaded.rss_before_kb,
            vm_hwm_before_kb: loaded.vm_hwm_before_kb,
            rss_after_open_kb: loaded.rss_after_open_kb,
            rss_after_symbols_load_kb: loaded.rss_after_symbols_load_kb,
            rss_after_store_drop_kb: loaded.rss_after_store_drop_kb,
            rss_after_sort_kb: loaded.rss_after_sort_kb,
            rss_after_sidecar_decode_kb,
            vm_hwm_after_open_kb,
        };
        Ok(Self {
            binding: loaded.binding,
            symbols: loaded.symbols,
            postings: decoded.postings,
            stats: decoded.stats,
            logical_memory,
            build,
            index_root: loaded.index_root,
            sidecar_load: Some(sidecar_load),
        })
    }

    /// Write this bound index's candidate postings to one fresh offline sidecar
    /// file outside the bound index tree. Never overwrites existing paths and
    /// never writes into the index tree; deterministic sorted order + checksum.
    pub fn write_sidecar_file(
        &self,
        path: &Path,
    ) -> Result<OfflineSidecarWriteReport, OfflineTrigramError> {
        let target = validate_report_output_path(&self.index_root, path)?;
        write_sidecar_to_new_file(self, &target)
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

    pub fn sidecar_load_measurements(&self) -> Option<&OfflineSidecarLoadMeasurements> {
        self.sidecar_load.as_ref()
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

fn bound_open_error(index_dir: &Path, generation: &str, message: String) -> OfflineTrigramError {
    OfflineTrigramError::BoundOpen {
        index_dir: index_dir.display().to_string(),
        generation: generation.to_string(),
        message,
    }
}

fn percent_encode_sqlite_uri_path(path: &str) -> String {
    let mut encoded = String::with_capacity(path.len());
    for &byte in path.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/' | b':') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

pub(crate) fn immutable_sqlite_uri(database_path: &Path) -> Result<String, OfflineTrigramError> {
    let text = database_path
        .to_str()
        .ok_or_else(|| OfflineTrigramError::Storage {
            message: format!(
                "non-UTF-8 SQLite path {} cannot be used in immutable URI",
                database_path.display()
            ),
        })?;
    if cfg!(windows) {
        // On Windows backslash is a path separator; convert to URI '/' and
        // strip Rust canonicalize's extended-length `\\?\` (or `\\?\UNC\`)
        // prefix before using the standard file:///C:/... or file://server/...
        // URI forms.
        let normalized = text.replace('\\', "/");
        if let Some(unc_path) = normalized.strip_prefix("//?/UNC/") {
            let encoded = percent_encode_sqlite_uri_path(unc_path);
            Ok(format!("file://{}?mode=ro&immutable=1", encoded))
        } else {
            let normalized = normalized
                .strip_prefix("//?/")
                .unwrap_or(normalized.as_str());
            let encoded = percent_encode_sqlite_uri_path(normalized);
            let trimmed = encoded.trim_start_matches('/');
            Ok(format!("file:///{}?mode=ro&immutable=1", trimmed))
        }
    } else {
        // On Unix backslash is an ordinary filename byte and must stay part
        // of the same path component: percent-encode it literally (%5C), never
        // treat it as a directory separator (which could alias another index
        // root that has the corresponding nested directory).
        let encoded = percent_encode_sqlite_uri_path(text);
        let path = if encoded.starts_with('/') {
            encoded
        } else {
            format!("/{encoded}")
        };
        Ok(format!("file:{}?mode=ro&immutable=1", path))
    }
}

pub(crate) struct OfflineImmutableSnapshot {
    pub(crate) connection: rusqlite::Connection,
    pub(crate) database_path: PathBuf,
    pub(crate) index_root: PathBuf,
}

/// Open one explicit fixed published generation through a truly read-only
/// immutable SQLite connection (`mode=ro&immutable=1`): no WAL/SHM creation,
/// no locks/writes in the index tree, no CURRENT lookup. Manifest/meta/format/
/// canonical-path/relationship-schema and actual-opened-path checks mirror
/// the bound offline index identity path.
pub(crate) fn open_immutable_generation_snapshot(
    index_dir: &Path,
    generation: &str,
) -> Result<OfflineImmutableSnapshot, OfflineTrigramError> {
    validate_generation_id(generation)
        .map_err(|error| bound_open_error(index_dir, generation, format!("{error:#}")))?;
    let index_root = fs::canonicalize(index_dir).map_err(|error| {
        bound_open_error(
            index_dir,
            generation,
            format!("canonicalize index directory: {error}"),
        )
    })?;
    let generation_dir = index_root.join("generations").join(generation);
    let manifest_path = generation_dir.join("manifest.json");
    let manifest_bytes = fs::read(&manifest_path).map_err(|error| {
        bound_open_error(
            index_dir,
            generation,
            format!(
                "requested generation '{generation}' is not available (read {}): {error}",
                manifest_path.display()
            ),
        )
    })?;
    let manifest: serde_json::Value = serde_json::from_slice(&manifest_bytes).map_err(|error| {
        bound_open_error(
            index_dir,
            generation,
            format!("parse generation '{generation}' manifest: {error}"),
        )
    })?;
    if manifest
        .get("generation")
        .and_then(serde_json::Value::as_str)
        != Some(generation)
    {
        return Err(bound_open_error(
            index_dir,
            generation,
            format!(
                "generation '{generation}' manifest mismatch: manifest declares {:?}",
                manifest
                    .get("generation")
                    .and_then(serde_json::Value::as_str)
            ),
        ));
    }
    let manifest_format = manifest
        .get("format")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| {
            bound_open_error(
                index_dir,
                generation,
                format!("generation '{generation}' manifest is missing numeric format"),
            )
        })?;
    if manifest_format != crate::pipeline::INDEX_FORMAT as u64 {
        return Err(bound_open_error(
            index_dir,
            generation,
            format!(
                "generation '{generation}' has incompatible index format {manifest_format} (expected {}); rebuild with `xref index`",
                crate::pipeline::INDEX_FORMAT
            ),
        ));
    }
    let sqlite_path_raw = generation_dir.join("index.sqlite");
    let database_path = fs::canonicalize(&sqlite_path_raw).map_err(|error| {
        bound_open_error(
            index_dir,
            generation,
            format!("canonicalize generation '{generation}' index.sqlite: {error}"),
        )
    })?;
    if !database_path.starts_with(&index_root) {
        return Err(bound_open_error(
            index_dir,
            generation,
            format!(
                "generation database {} resolves outside index root {}",
                database_path.display(),
                index_root.display()
            ),
        ));
    }
    // Open the fixed published database immutable+read-only: unlike a normal
    // WAL read-only SQLite connection this never creates or touches
    // index.sqlite-shm/-wal inside the read-only index tree.
    let uri = immutable_sqlite_uri(&database_path)?;
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
        | rusqlite::OpenFlags::SQLITE_OPEN_URI
        | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let connection = rusqlite::Connection::open_with_flags(&uri, flags).map_err(|error| {
        bound_open_error(
            index_dir,
            generation,
            format!(
                "open immutable read-only SQLite {}: {error}",
                database_path.display()
            ),
        )
    })?;
    connection
        .execute_batch("PRAGMA query_only=ON;")
        .map_err(|error| OfflineTrigramError::Storage {
            message: format!("set immutable read-only query_only: {error}"),
        })?;
    // Verify the connection actually opened the expected canonical database
    // file, not a path-alias target from URI parsing.
    let opened_file: Option<String> = connection
        .query_row(
            "SELECT file FROM pragma_database_list WHERE name='main'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| OfflineTrigramError::Storage {
            message: format!("read pragma database_list: {error}"),
        })?;
    let opened_file = opened_file.unwrap_or_default();
    let opened_canonical = if opened_file.is_empty() {
        None
    } else {
        fs::canonicalize(&opened_file).ok()
    };
    if opened_canonical.as_deref() != Some(database_path.as_path()) {
        return Err(OfflineTrigramError::OpenedDatabaseMismatch {
            expected: database_path.display().to_string(),
            opened: opened_file,
        });
    }
    let meta_generation: Option<String> = connection
        .query_row("SELECT value FROM meta WHERE key='generation'", [], |row| {
            row.get(0)
        })
        .optional()
        .map_err(|error| OfflineTrigramError::Storage {
            message: format!("read meta.generation: {error}"),
        })?;
    match meta_generation {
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
    let meta_format: Option<String> = connection
        .query_row("SELECT value FROM meta WHERE key='format'", [], |row| {
            row.get(0)
        })
        .optional()
        .map_err(|error| OfflineTrigramError::Storage {
            message: format!("read meta.format: {error}"),
        })?;
    let meta_format = meta_format
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(0);
    if meta_format != crate::pipeline::INDEX_FORMAT {
        return Err(bound_open_error(
            index_dir,
            generation,
            format!(
                "index format {meta_format} is not supported (expected {}); rebuild with `xref index`",
                crate::pipeline::INDEX_FORMAT
            ),
        ));
    }
    crate::store::verify_relationship_schema(&connection).map_err(|error| {
        OfflineTrigramError::Storage {
            message: format!("verify relationship schema: {error:#}"),
        }
    })?;
    Ok(OfflineImmutableSnapshot {
        connection,
        database_path,
        index_root,
    })
}

fn load_bound_symbols(
    index_dir: &Path,
    generation: &str,
) -> Result<LoadedBoundSymbols, OfflineTrigramError> {
    let (rss_before_kb, vm_hwm_before_kb) = read_process_memory_kb();
    let open_started = Instant::now();
    let snapshot = open_immutable_generation_snapshot(index_dir, generation)?;
    let database_path = snapshot.database_path;
    let index_root = snapshot.index_root;
    let connection = snapshot.connection;
    let open_searcher_ns = elapsed_ns(open_started.elapsed().as_nanos());
    let (rss_after_open_kb, _) = read_process_memory_kb();

    let load_started = Instant::now();
    let mut symbols = load_symbols_from_conn(&connection)?;
    let load_symbols_ns = elapsed_ns(load_started.elapsed().as_nanos());
    let (rss_after_symbols_load_kb, _) = read_process_memory_kb();
    drop(connection);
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
    let binding = OfflineTrigramBinding {
        snapshot_id: generation.to_string(),
        database_path: database_path.display().to_string(),
        read_only: true,
        symbol_count: symbols.len(),
        symbol_table_fingerprint_algorithm:
            "blake3 over sorted (id,name,scheme,kind,lang,container), little-endian u64 lengths"
                .to_string(),
        symbol_table_fingerprint: fingerprint,
    };
    Ok(LoadedBoundSymbols {
        binding,
        symbols,
        index_root,
        open_searcher_ns,
        load_symbols_ns,
        sort_symbols_ns,
        symbol_table_fingerprint_ns,
        rss_before_kb,
        vm_hwm_before_kb,
        rss_after_open_kb,
        rss_after_symbols_load_kb,
        rss_after_store_drop_kb,
        rss_after_sort_kb,
    })
}

fn load_symbols_from_conn(
    connection: &rusqlite::Connection,
) -> Result<Vec<SymbolSubstringEntry>, OfflineTrigramError> {
    let mut symbols = Vec::new();
    let mut stmt = connection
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

struct DecodedSidecar {
    postings: HashMap<[u8; OFFLINE_TRIGRAM_BYTES], Vec<u32>>,
    stats: OfflineTrigramIndexStats,
    file_bytes: u64,
    checksum_blake3: String,
}

struct HashingReader<R: Read> {
    inner: R,
    hasher: blake3::Hasher,
}

impl<R: Read> Read for HashingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf)?;
        if read > 0 {
            self.hasher.update(&buf[..read]);
        }
        Ok(read)
    }
}

fn sidecar_read_error(error: std::io::Error, path: &Path, what: &str) -> OfflineTrigramError {
    if error.kind() == std::io::ErrorKind::UnexpectedEof {
        OfflineTrigramError::SidecarTruncated {
            message: format!("unexpected EOF while reading {what}"),
        }
    } else {
        OfflineTrigramError::SidecarIo {
            path: path.display().to_string(),
            message: format!("{what}: {error}"),
        }
    }
}

fn read_sidecar_exact<R: Read>(
    reader: &mut R,
    buf: &mut [u8],
    path: &Path,
    what: &str,
) -> Result<(), OfflineTrigramError> {
    reader
        .read_exact(buf)
        .map_err(|error| sidecar_read_error(error, path, what))
}

fn read_sidecar_u32<R: Read>(
    reader: &mut R,
    path: &Path,
    what: &str,
) -> Result<u32, OfflineTrigramError> {
    let mut bytes = [0u8; 4];
    read_sidecar_exact(reader, &mut bytes, path, what)?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_sidecar_u64<R: Read>(
    reader: &mut R,
    path: &Path,
    what: &str,
) -> Result<u64, OfflineTrigramError> {
    let mut bytes = [0u8; 8];
    read_sidecar_exact(reader, &mut bytes, path, what)?;
    Ok(u64::from_le_bytes(bytes))
}

fn read_sidecar_usize<R: Read>(
    reader: &mut R,
    path: &Path,
    what: &str,
) -> Result<usize, OfflineTrigramError> {
    let value = read_sidecar_u64(reader, path, what)?;
    usize::try_from(value).map_err(|_| OfflineTrigramError::SidecarCorrupt {
        message: format!("{what} value {value} does not fit usize"),
    })
}

fn read_sidecar_string<R: Read>(
    reader: &mut R,
    path: &Path,
    what: &str,
) -> Result<String, OfflineTrigramError> {
    let length = read_sidecar_u32(reader, path, what)? as usize;
    if length > MAX_OFFLINE_SIDECAR_STRING_BYTES {
        return Err(OfflineTrigramError::SidecarFormat {
            message: format!(
                "{what} length {length} exceeds limit {MAX_OFFLINE_SIDECAR_STRING_BYTES}"
            ),
        });
    }
    let mut bytes = vec![0u8; length];
    read_sidecar_exact(reader, &mut bytes, path, what)?;
    String::from_utf8(bytes).map_err(|_| OfflineTrigramError::SidecarFormat {
        message: format!("{what} is not valid UTF-8"),
    })
}

fn read_sidecar_varint_u32<R: Read>(
    reader: &mut R,
    path: &Path,
    what: &str,
) -> Result<u32, OfflineTrigramError> {
    let mut value = 0u64;
    for index in 0..5u32 {
        let mut byte = [0u8; 1];
        read_sidecar_exact(reader, &mut byte, path, what)?;
        if index == 4 && (byte[0] & 0xF0) != 0 {
            return Err(OfflineTrigramError::SidecarCorrupt {
                message: format!("{what} varint overflows u32"),
            });
        }
        value |= ((byte[0] & 0x7F) as u64) << (7 * index);
        if (byte[0] & 0x80) == 0 {
            if value > u32::MAX as u64 {
                return Err(OfflineTrigramError::SidecarCorrupt {
                    message: format!("{what} varint overflows u32"),
                });
            }
            return Ok(value as u32);
        }
    }
    Err(OfflineTrigramError::SidecarCorrupt {
        message: format!("{what} varint has too many bytes"),
    })
}

fn write_sidecar_hashed<W: Write>(
    writer: &mut W,
    hasher: &mut blake3::Hasher,
    bytes: &[u8],
    path: &Path,
) -> Result<(), OfflineTrigramError> {
    writer
        .write_all(bytes)
        .map_err(|error| OfflineTrigramError::OutputIo {
            path: path.display().to_string(),
            message: error.to_string(),
        })?;
    hasher.update(bytes);
    Ok(())
}

fn write_sidecar_u32<W: Write>(
    writer: &mut W,
    hasher: &mut blake3::Hasher,
    value: u32,
    path: &Path,
) -> Result<(), OfflineTrigramError> {
    write_sidecar_hashed(writer, hasher, &value.to_le_bytes(), path)
}

fn write_sidecar_u64<W: Write>(
    writer: &mut W,
    hasher: &mut blake3::Hasher,
    value: u64,
    path: &Path,
) -> Result<(), OfflineTrigramError> {
    write_sidecar_hashed(writer, hasher, &value.to_le_bytes(), path)
}

fn write_sidecar_string<W: Write>(
    writer: &mut W,
    hasher: &mut blake3::Hasher,
    value: &str,
    path: &Path,
) -> Result<(), OfflineTrigramError> {
    let length = u32::try_from(value.len()).map_err(|_| OfflineTrigramError::SidecarCorrupt {
        message: "sidecar string too long".to_string(),
    })?;
    write_sidecar_u32(writer, hasher, length, path)?;
    write_sidecar_hashed(writer, hasher, value.as_bytes(), path)
}

fn write_sidecar_varint<W: Write>(
    writer: &mut W,
    hasher: &mut blake3::Hasher,
    mut value: u32,
    path: &Path,
) -> Result<(), OfflineTrigramError> {
    let mut bytes = [0u8; 5];
    let mut length = 0usize;
    loop {
        let mut byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        bytes[length] = byte;
        length += 1;
        if value == 0 {
            break;
        }
    }
    write_sidecar_hashed(writer, hasher, &bytes[..length], path)
}

fn write_sidecar_to_new_file(
    index: &OfflineTrigramIndex,
    path: &Path,
) -> Result<OfflineSidecarWriteReport, OfflineTrigramError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|error| OfflineTrigramError::OutputIo {
                path: parent.display().to_string(),
                message: error.to_string(),
            })?;
        }
    }
    let file = match fs::OpenOptions::new()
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
    let mut writer = BufWriter::with_capacity(64 * 1024, file);
    let mut hasher = blake3::Hasher::new();
    let binding = &index.binding;
    let stats = &index.stats;
    write_sidecar_hashed(&mut writer, &mut hasher, OFFLINE_SIDECAR_MAGIC, path)?;
    write_sidecar_u32(
        &mut writer,
        &mut hasher,
        OFFLINE_SIDECAR_FORMAT_VERSION,
        path,
    )?;
    write_sidecar_u32(&mut writer, &mut hasher, 0, path)?;
    write_sidecar_string(&mut writer, &mut hasher, &binding.snapshot_id, path)?;
    write_sidecar_string(&mut writer, &mut hasher, &binding.database_path, path)?;
    write_sidecar_u64(
        &mut writer,
        &mut hasher,
        u64::try_from(binding.symbol_count).unwrap_or(u64::MAX),
        path,
    )?;
    write_sidecar_string(
        &mut writer,
        &mut hasher,
        &binding.symbol_table_fingerprint,
        path,
    )?;
    write_sidecar_u64(&mut writer, &mut hasher, stats.symbols_total as u64, path)?;
    write_sidecar_u64(
        &mut writer,
        &mut hasher,
        stats.symbols_skipped_short_than_3_bytes as u64,
        path,
    )?;
    write_sidecar_u64(
        &mut writer,
        &mut hasher,
        stats.symbols_indexed_with_trigrams as u64,
        path,
    )?;
    write_sidecar_u64(
        &mut writer,
        &mut hasher,
        stats.raw_trigram_occurrences as u64,
        path,
    )?;
    write_sidecar_u64(
        &mut writer,
        &mut hasher,
        stats.duplicate_occurrences_removed_within_symbol as u64,
        path,
    )?;
    write_sidecar_u64(&mut writer, &mut hasher, stats.distinct_grams as u64, path)?;
    write_sidecar_u64(
        &mut writer,
        &mut hasher,
        stats.postings_entries as u64,
        path,
    )?;
    write_sidecar_u64(
        &mut writer,
        &mut hasher,
        stats.min_postings_length as u64,
        path,
    )?;
    write_sidecar_u64(
        &mut writer,
        &mut hasher,
        stats.max_postings_length as u64,
        path,
    )?;

    let mut grams: Vec<[u8; OFFLINE_TRIGRAM_BYTES]> = index.postings.keys().copied().collect();
    grams.sort_unstable();
    for gram in grams {
        let list = index
            .postings
            .get(&gram)
            .expect("gram collected from postings map");
        if list.is_empty() {
            return Err(OfflineTrigramError::SidecarCorrupt {
                message: "internal empty postings list cannot be encoded".to_string(),
            });
        }
        write_sidecar_hashed(&mut writer, &mut hasher, &gram, path)?;
        let count = u32::try_from(list.len()).map_err(|_| OfflineTrigramError::SidecarCorrupt {
            message: "postings list length exceeds u32".to_string(),
        })?;
        write_sidecar_varint(&mut writer, &mut hasher, count, path)?;
        let mut previous = 0u32;
        for (position, &ordinal) in list.iter().enumerate() {
            if ordinal as usize >= index.symbols.len() {
                return Err(OfflineTrigramError::SidecarCorrupt {
                    message: format!("posting ordinal {ordinal} out of range"),
                });
            }
            if position > 0 && ordinal <= previous {
                return Err(OfflineTrigramError::SidecarCorrupt {
                    message: "postings ordinals are not strictly ascending".to_string(),
                });
            }
            let delta = ordinal - previous;
            write_sidecar_varint(&mut writer, &mut hasher, delta, path)?;
            previous = ordinal;
        }
    }
    let digest = hasher.finalize();
    let digest_hex = digest.to_hex().to_string();
    writer
        .write_all(digest.as_bytes())
        .map_err(|error| OfflineTrigramError::OutputIo {
            path: path.display().to_string(),
            message: error.to_string(),
        })?;
    writer
        .flush()
        .map_err(|error| OfflineTrigramError::OutputIo {
            path: path.display().to_string(),
            message: error.to_string(),
        })?;
    let bytes_written = writer
        .get_ref()
        .metadata()
        .map_err(|error| OfflineTrigramError::OutputIo {
            path: path.display().to_string(),
            message: error.to_string(),
        })?
        .len();
    Ok(OfflineSidecarWriteReport {
        bytes_written,
        blake3: digest_hex,
    })
}

fn decode_sidecar_file(
    path: &Path,
    expected_binding: &OfflineTrigramBinding,
    symbols: &[SymbolSubstringEntry],
) -> Result<DecodedSidecar, OfflineTrigramError> {
    let file = fs::File::open(path).map_err(|error| OfflineTrigramError::SidecarIo {
        path: path.display().to_string(),
        message: error.to_string(),
    })?;
    let metadata = file
        .metadata()
        .map_err(|error| OfflineTrigramError::SidecarIo {
            path: path.display().to_string(),
            message: error.to_string(),
        })?;
    if !metadata.is_file() {
        return Err(OfflineTrigramError::SidecarIo {
            path: path.display().to_string(),
            message: "sidecar input is not a regular file".to_string(),
        });
    }
    let file_bytes = metadata.len();
    if file_bytes > MAX_OFFLINE_SIDECAR_BYTES {
        return Err(OfflineTrigramError::SidecarFormat {
            message: format!(
                "sidecar file size {file_bytes} exceeds limit {MAX_OFFLINE_SIDECAR_BYTES}"
            ),
        });
    }
    let mut reader = HashingReader {
        inner: BufReader::with_capacity(64 * 1024, file),
        hasher: blake3::Hasher::new(),
    };
    let mut magic = [0u8; 8];
    read_sidecar_exact(&mut reader, &mut magic, path, "magic")?;
    if &magic != OFFLINE_SIDECAR_MAGIC {
        return Err(OfflineTrigramError::SidecarFormat {
            message: "sidecar magic mismatch".to_string(),
        });
    }
    let version = read_sidecar_u32(&mut reader, path, "format_version")?;
    if version != OFFLINE_SIDECAR_FORMAT_VERSION {
        return Err(OfflineTrigramError::SidecarUnsupportedVersion {
            version,
            expected: OFFLINE_SIDECAR_FORMAT_VERSION,
        });
    }
    let flags = read_sidecar_u32(&mut reader, path, "flags")?;
    if flags != 0 {
        return Err(OfflineTrigramError::SidecarFormat {
            message: format!("unsupported sidecar flags {flags}"),
        });
    }
    let snapshot_id = read_sidecar_string(&mut reader, path, "snapshot_id")?;
    let database_path = read_sidecar_string(&mut reader, path, "database_path")?;
    let sidecar_symbol_count = read_sidecar_usize(&mut reader, path, "symbol_count")?;
    let fingerprint = read_sidecar_string(&mut reader, path, "symbol_table_fingerprint")?;
    let symbols_total = read_sidecar_usize(&mut reader, path, "symbols_total")?;
    let skipped_short = read_sidecar_usize(&mut reader, path, "skipped_short")?;
    let indexed_with_trigrams =
        read_sidecar_usize(&mut reader, path, "symbols_indexed_with_trigrams")?;
    let raw_occurrences = read_sidecar_usize(&mut reader, path, "raw_trigram_occurrences")?;
    let duplicates_removed =
        read_sidecar_usize(&mut reader, path, "duplicate_occurrences_removed")?;
    let distinct_grams = read_sidecar_usize(&mut reader, path, "distinct_grams")?;
    let postings_entries = read_sidecar_usize(&mut reader, path, "postings_entries")?;
    let min_postings_length = read_sidecar_usize(&mut reader, path, "min_postings_length")?;
    let max_postings_length = read_sidecar_usize(&mut reader, path, "max_postings_length")?;

    if snapshot_id != expected_binding.snapshot_id {
        return Err(OfflineTrigramError::SidecarSnapshotMismatch {
            sidecar: snapshot_id,
            loaded: expected_binding.snapshot_id.clone(),
        });
    }
    if database_path != expected_binding.database_path {
        return Err(OfflineTrigramError::SidecarDatabasePathMismatch {
            sidecar: database_path,
            loaded: expected_binding.database_path.clone(),
        });
    }
    if sidecar_symbol_count != expected_binding.symbol_count
        || sidecar_symbol_count != symbols.len()
        || fingerprint != expected_binding.symbol_table_fingerprint
    {
        return Err(OfflineTrigramError::SidecarSymbolTableMismatch {
            sidecar_symbol_count,
            loaded_symbol_count: symbols.len(),
            sidecar_fingerprint: fingerprint,
            loaded_fingerprint: expected_binding.symbol_table_fingerprint.clone(),
        });
    }

    let mut computed_skipped = 0usize;
    let mut computed_raw = 0usize;
    for symbol in symbols {
        let length = symbol.name.len();
        if length < OFFLINE_TRIGRAM_BYTES {
            computed_skipped += 1;
        } else {
            computed_raw += length - OFFLINE_TRIGRAM_BYTES + 1;
        }
    }
    let computed_total = symbols.len();
    let computed_indexed = computed_total - computed_skipped;
    if symbols_total != computed_total
        || skipped_short != computed_skipped
        || indexed_with_trigrams != computed_indexed
        || raw_occurrences != computed_raw
    {
        return Err(OfflineTrigramError::SidecarCorrupt {
            message: "sidecar symbol/gram count stats do not match the bound symbol table"
                .to_string(),
        });
    }
    if postings_entries > raw_occurrences || distinct_grams > postings_entries {
        return Err(OfflineTrigramError::SidecarCorrupt {
            message: "sidecar postings counts exceed bounded raw occurrences".to_string(),
        });
    }
    if duplicates_removed != raw_occurrences - postings_entries {
        return Err(OfflineTrigramError::SidecarCorrupt {
            message: "sidecar duplicate-removed count is inconsistent".to_string(),
        });
    }
    if distinct_grams == 0 {
        if postings_entries != 0 || min_postings_length != 0 || max_postings_length != 0 {
            return Err(OfflineTrigramError::SidecarCorrupt {
                message: "sidecar empty postings stats are inconsistent".to_string(),
            });
        }
    } else if min_postings_length == 0
        || max_postings_length < min_postings_length
        || max_postings_length > symbols.len()
    {
        return Err(OfflineTrigramError::SidecarCorrupt {
            message: "sidecar min/max postings lengths are inconsistent".to_string(),
        });
    }

    let mut postings: HashMap<[u8; OFFLINE_TRIGRAM_BYTES], Vec<u32>> = HashMap::new();
    let mut previous_gram: Option<[u8; OFFLINE_TRIGRAM_BYTES]> = None;
    let mut entries_seen = 0usize;
    let mut actual_min = usize::MAX;
    let mut actual_max = 0usize;
    for gram_index in 0..distinct_grams {
        let mut gram_bytes = [0u8; OFFLINE_TRIGRAM_BYTES];
        read_sidecar_exact(&mut reader, &mut gram_bytes, path, "posting gram")?;
        let gram = gram_bytes;
        if let Some(previous) = previous_gram {
            if gram <= previous {
                return Err(OfflineTrigramError::SidecarCorrupt {
                    message: format!(
                        "posting gram order is not strictly ascending at {gram_index}"
                    ),
                });
            }
        }
        previous_gram = Some(gram);
        let count = read_sidecar_varint_u32(&mut reader, path, "posting count")? as usize;
        if count == 0 {
            return Err(OfflineTrigramError::SidecarCorrupt {
                message: format!("posting list for gram {gram_index} is empty"),
            });
        }
        if count > postings_entries.saturating_sub(entries_seen) || count > symbols.len() {
            return Err(OfflineTrigramError::SidecarCorrupt {
                message: format!("posting list length {count} exceeds declared/bounded count"),
            });
        }
        entries_seen += count;
        let mut list = Vec::with_capacity(count);
        let mut previous_ordinal: Option<u32> = None;
        for item_index in 0..count {
            let delta = read_sidecar_varint_u32(&mut reader, path, "posting delta")?;
            let ordinal = match previous_ordinal {
                None => delta,
                Some(previous) => {
                    if delta == 0 {
                        return Err(OfflineTrigramError::SidecarCorrupt {
                            message: format!(
                                "postings ordinals are not strictly ascending at gram {gram_index}[{item_index}]"
                            ),
                        });
                    }
                    previous.checked_add(delta).ok_or_else(|| {
                        OfflineTrigramError::SidecarCorrupt {
                            message: "posting ordinal overflow".to_string(),
                        }
                    })?
                }
            };
            if ordinal as usize >= symbols.len() {
                return Err(OfflineTrigramError::SidecarCorrupt {
                    message: format!("posting ordinal {ordinal} out of range"),
                });
            }
            if let Some(previous) = previous_ordinal {
                if ordinal <= previous {
                    return Err(OfflineTrigramError::SidecarCorrupt {
                        message: "postings ordinals are not strictly ascending".to_string(),
                    });
                }
            }
            list.push(ordinal);
            previous_ordinal = Some(ordinal);
        }
        actual_min = actual_min.min(count);
        actual_max = actual_max.max(count);
        if postings.insert(gram, list).is_some() {
            return Err(OfflineTrigramError::SidecarCorrupt {
                message: "duplicate gram in sidecar postings".to_string(),
            });
        }
    }
    if entries_seen != postings_entries {
        return Err(OfflineTrigramError::SidecarCorrupt {
            message: format!(
                "decoded postings entries {entries_seen} != declared {postings_entries}"
            ),
        });
    }
    if distinct_grams == 0 {
        actual_min = 0;
    }
    if actual_min != min_postings_length || actual_max != max_postings_length {
        return Err(OfflineTrigramError::SidecarCorrupt {
            message: "decoded min/max postings lengths do not match header stats".to_string(),
        });
    }

    let HashingReader { mut inner, hasher } = reader;
    let computed_digest = hasher.finalize();
    let mut trailer = [0u8; 32];
    read_sidecar_exact(&mut inner, &mut trailer, path, "checksum trailer")?;
    let mut extra = [0u8; 1];
    let extra_read = inner
        .read(&mut extra)
        .map_err(|error| sidecar_read_error(error, path, "trailing bytes check"))?;
    if extra_read != 0 {
        return Err(OfflineTrigramError::SidecarCorrupt {
            message: "trailing bytes after sidecar checksum".to_string(),
        });
    }
    let computed_hex = computed_digest.to_hex().to_string();
    let trailer_hex = blake3::Hash::from_bytes(trailer).to_hex().to_string();
    if trailer != *computed_digest.as_bytes() {
        return Err(OfflineTrigramError::SidecarChecksumMismatch {
            expected: computed_hex,
            actual: trailer_hex,
        });
    }
    let mean_postings_length = if distinct_grams == 0 {
        0.0
    } else {
        let mean = postings_entries as f64 / distinct_grams as f64;
        (mean * 10_000.0).round() / 10_000.0
    };
    let stats = OfflineTrigramIndexStats {
        symbols_total,
        symbols_skipped_short_than_3_bytes: skipped_short,
        symbols_indexed_with_trigrams: indexed_with_trigrams,
        raw_trigram_occurrences: raw_occurrences,
        duplicate_occurrences_removed_within_symbol: duplicates_removed,
        distinct_grams,
        postings_entries,
        min_postings_length,
        max_postings_length,
        mean_postings_length,
    };
    Ok(DecodedSidecar {
        postings,
        stats,
        file_bytes,
        checksum_blake3: computed_hex,
    })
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

    #[cfg(unix)]
    #[test]
    fn unix_immutable_uri_preserves_literal_backslash_as_path_byte() {
        let uri =
            immutable_sqlite_uri(Path::new("/tmp/root with space/a\\b/index.sqlite")).unwrap();
        assert!(uri.starts_with("file:/tmp/root%20with%20space/a%5Cb/index.sqlite"));
        assert!(uri.ends_with("?mode=ro&immutable=1"));
        assert!(!uri.contains("/a/b/"));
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

    fn synthetic_index(temp: &Path, mut symbols: Vec<SymbolSubstringEntry>) -> OfflineTrigramIndex {
        symbols.sort_by(|left, right| {
            left.name
                .as_bytes()
                .cmp(right.name.as_bytes())
                .then_with(|| left.symbol_id.cmp(&right.symbol_id))
        });
        let (postings, stats) = build_trigram_postings(&symbols);
        let index_root = temp.join("fake-index");
        fs::create_dir_all(&index_root).unwrap();
        let binding = OfflineTrigramBinding {
            snapshot_id: "gen-sidecar-test".to_string(),
            database_path: index_root
                .join("generations")
                .join("gen-sidecar-test")
                .join("index.sqlite")
                .display()
                .to_string(),
            read_only: true,
            symbol_count: symbols.len(),
            symbol_table_fingerprint_algorithm:
                "blake3 over sorted (id,name,scheme,kind,lang,container), little-endian u64 lengths"
                    .to_string(),
            symbol_table_fingerprint: symbol_table_fingerprint(&symbols),
        };
        let logical_memory = logical_memory_for(&binding, &symbols, &postings);
        let build = OfflineTrigramBuildMeasurements {
            open_searcher_ns: 0,
            load_symbols_ns: 0,
            sort_symbols_ns: 0,
            symbol_table_fingerprint_ns: 0,
            build_postings_ns: 0,
            total_build_ns: 0,
            rss_before_kb: None,
            vm_hwm_before_kb: None,
            rss_after_open_kb: None,
            rss_after_symbols_load_kb: None,
            rss_after_store_drop_kb: None,
            rss_after_sort_kb: None,
            rss_after_index_build_kb: None,
            vm_hwm_after_index_build_kb: None,
        };
        OfflineTrigramIndex {
            binding,
            symbols,
            postings,
            stats,
            logical_memory,
            build,
            index_root,
            sidecar_load: None,
        }
    }

    fn sidecar_roundtrip_symbols() -> Vec<SymbolSubstringEntry> {
        let mut symbols = vec![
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
        ];
        for index in 0..21 {
            symbols.push(entry(100 + index, &format!("match_{index:02}")));
        }
        for index in 0..600 {
            symbols.push(entry(1000 + index, &format!("vwx_wxy_xyz_{index:04}")));
        }
        symbols
    }

    fn recompute_sidecar_checksum(bytes: &mut [u8]) {
        let length = bytes.len();
        let digest = blake3::hash(&bytes[..length - 32]);
        bytes[length - 32..].copy_from_slice(digest.as_bytes());
    }

    fn skip_test_string(bytes: &[u8], position: &mut usize) {
        let length =
            u32::from_le_bytes(bytes[*position..*position + 4].try_into().unwrap()) as usize;
        *position += 4 + length;
    }

    fn skip_test_varint(bytes: &[u8], position: &mut usize) {
        loop {
            let byte = bytes[*position];
            *position += 1;
            if byte & 0x80 == 0 {
                return;
            }
        }
    }

    fn read_test_varint(bytes: &[u8], position: &mut usize) -> u32 {
        let mut value = 0u32;
        let mut shift = 0u32;
        loop {
            let byte = bytes[*position];
            *position += 1;
            value |= ((byte & 0x7F) as u32) << shift;
            if byte & 0x80 == 0 {
                return value;
            }
            shift += 7;
        }
    }

    fn sidecar_header_layout(bytes: &[u8]) -> (usize, usize, usize) {
        let mut position = 16usize;
        skip_test_string(bytes, &mut position); // snapshot_id
        skip_test_string(bytes, &mut position); // database_path
        position += 8; // symbol_count
        skip_test_string(bytes, &mut position); // fingerprint
        let stats_start = position;
        let postings_entries_offset = stats_start + 6 * 8;
        let payload_start = stats_start + 9 * 8;
        (payload_start, postings_entries_offset, stats_start)
    }

    fn sidecar_gram_positions(bytes: &[u8]) -> Vec<usize> {
        let (mut position, _, stats_start) = sidecar_header_layout(bytes);
        let distinct_grams = u64::from_le_bytes(
            bytes[stats_start + 5 * 8..stats_start + 6 * 8]
                .try_into()
                .unwrap(),
        ) as usize;
        let mut positions = Vec::with_capacity(distinct_grams);
        for _ in 0..distinct_grams {
            positions.push(position);
            position += 3;
            let count = read_test_varint(bytes, &mut position) as usize;
            for _ in 0..count {
                skip_test_varint(bytes, &mut position);
            }
        }
        positions
    }

    #[test]
    fn sidecar_roundtrip_matches_memory_state_order_work_and_deterministic_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let index = synthetic_index(temp.path(), sidecar_roundtrip_symbols());
        let sidecar = temp.path().join("out/sidecar-a.bin");
        let report = index.write_sidecar_file(&sidecar).unwrap();
        assert_eq!(report.bytes_written, fs::metadata(&sidecar).unwrap().len());
        assert_eq!(report.blake3.len(), 64);
        assert!(report.bytes_written > 32);

        let second_sidecar = temp.path().join("out/sidecar-b.bin");
        let second = index.write_sidecar_file(&second_sidecar).unwrap();
        assert_eq!(report, second);
        assert_eq!(
            fs::read(&sidecar).unwrap(),
            fs::read(&second_sidecar).unwrap()
        );

        let decoded = decode_sidecar_file(&sidecar, &index.binding, &index.symbols).unwrap();
        assert_eq!(decoded.postings, index.postings);
        assert_eq!(decoded.stats, index.stats);
        assert_eq!(decoded.checksum_blake3, report.blake3);
        assert_eq!(decoded.file_bytes, report.bytes_written);

        for query in [
            "dup",
            "abcde",
            "caf\u{e9}",
            "cafe\u{301}",
            "op+",
            "a%b",
            "a_b",
            "a*b",
            "match",
            "vwxyz",
            "a",
            "ab",
            "\u{e9}",
            "\u{4e2d}",
        ] {
            let memory = index.query(&index.binding.snapshot_id, query).unwrap();
            let from_sidecar = query_core(
                &index.binding.snapshot_id,
                query,
                &index.symbols,
                &decoded.postings,
                OfflineTrigramQueryLimits::default(),
            );
            assert_eq!(memory, from_sidecar, "query {query:?}");
            if query == "dup" {
                assert_eq!(memory.outcome, OfflineTrigramOutcome::Complete);
                assert_eq!(
                    memory
                        .entries
                        .iter()
                        .map(|entry| entry.symbol_id)
                        .collect::<Vec<_>>(),
                    vec![10, 20, 30]
                );
            } else if query == "abcde" {
                assert_eq!(memory.outcome, OfflineTrigramOutcome::Complete);
                assert_eq!(
                    memory
                        .entries
                        .iter()
                        .map(|entry| entry.symbol_id)
                        .collect::<Vec<_>>(),
                    vec![2]
                );
            } else if query == "match" {
                assert_eq!(memory.outcome, OfflineTrigramOutcome::Truncated);
                assert_eq!(memory.entries.len(), OFFLINE_TRIGRAM_K);
                assert_eq!(memory.work.exact_matches_seen, OFFLINE_TRIGRAM_K + 1);
            } else if query == "vwxyz" {
                assert_eq!(memory.outcome, OfflineTrigramOutcome::Partial);
                assert_eq!(
                    memory.partial_reason,
                    Some(OfflineTrigramPartialReason::PostingsBudgetExhausted)
                );
                assert!(memory.entries.is_empty());
                assert_eq!(
                    memory.work.total_postings_reads,
                    OFFLINE_MAX_TOTAL_POSTINGS_READS
                );
            } else if query == "a" || query == "ab" || query == "\u{e9}" {
                assert_eq!(memory.outcome, OfflineTrigramOutcome::Unsupported);
                assert_eq!(memory.work.total_postings_reads, 0);
            }
        }

        let in_index = index.index_root.join("candidate.sidecar");
        assert!(matches!(
            index.write_sidecar_file(&in_index),
            Err(OfflineTrigramError::OutputPathInsideIndex { .. })
        ));
        assert!(!in_index.exists());
        assert!(matches!(
            index.write_sidecar_file(&index.index_root.join("CURRENT")),
            Err(OfflineTrigramError::OutputPathReservedName { .. })
        ));
        assert!(matches!(
            index.write_sidecar_file(&sidecar),
            Err(OfflineTrigramError::OutputPathAlreadyExists { .. })
        ));
        assert_eq!(
            fs::read(&sidecar).unwrap(),
            fs::read(&second_sidecar).unwrap()
        );
    }

    #[test]
    fn sidecar_rejects_wrong_identity_version_truncation_checksum_counts_and_order() {
        let temp = tempfile::tempdir().unwrap();
        let mut symbols = vec![
            entry(1, "dup"),
            entry(2, "duplicate"),
            entry(3, "caf\u{e9}"),
            entry(4, "alpha"),
        ];
        symbols.push(entry(5, "match_00"));
        let index = synthetic_index(temp.path(), symbols);
        let valid_path = temp.path().join("out/valid.sidecar");
        let report = index.write_sidecar_file(&valid_path).unwrap();
        let valid_bytes = fs::read(&valid_path).unwrap();

        let mut wrong_snapshot = index.binding.clone();
        wrong_snapshot.snapshot_id = "other-gen".to_string();
        assert!(matches!(
            decode_sidecar_file(&valid_path, &wrong_snapshot, &index.symbols),
            Err(OfflineTrigramError::SidecarSnapshotMismatch { .. })
        ));
        let mut wrong_db = index.binding.clone();
        wrong_db.database_path =
            "/other/root/generations/gen-sidecar-test/index.sqlite".to_string();
        assert!(matches!(
            decode_sidecar_file(&valid_path, &wrong_db, &index.symbols),
            Err(OfflineTrigramError::SidecarDatabasePathMismatch { .. })
        ));
        let mut wrong_fingerprint = index.binding.clone();
        wrong_fingerprint.symbol_table_fingerprint = "00".repeat(32);
        assert!(matches!(
            decode_sidecar_file(&valid_path, &wrong_fingerprint, &index.symbols),
            Err(OfflineTrigramError::SidecarSymbolTableMismatch { .. })
        ));
        let mut wrong_count = index.binding.clone();
        wrong_count.symbol_count += 1;
        assert!(matches!(
            decode_sidecar_file(&valid_path, &wrong_count, &index.symbols),
            Err(OfflineTrigramError::SidecarSymbolTableMismatch { .. })
        ));

        let mut bad_version = valid_bytes.clone();
        bad_version[8..12].copy_from_slice(&2u32.to_le_bytes());
        let path = temp.path().join("out/bad-version.sidecar");
        fs::write(&path, &bad_version).unwrap();
        assert!(matches!(
            decode_sidecar_file(&path, &index.binding, &index.symbols),
            Err(OfflineTrigramError::SidecarUnsupportedVersion {
                version: 2,
                expected: 1
            })
        ));

        let mut bad_magic = valid_bytes.clone();
        bad_magic[0] ^= 0xFF;
        let path = temp.path().join("out/bad-magic.sidecar");
        fs::write(&path, &bad_magic).unwrap();
        assert!(matches!(
            decode_sidecar_file(&path, &index.binding, &index.symbols),
            Err(OfflineTrigramError::SidecarFormat { .. })
        ));

        let path = temp.path().join("out/truncated.sidecar");
        fs::write(&path, &valid_bytes[..valid_bytes.len() - 5]).unwrap();
        assert!(matches!(
            decode_sidecar_file(&path, &index.binding, &index.symbols),
            Err(OfflineTrigramError::SidecarTruncated { .. })
        ));

        let mut bad_checksum = valid_bytes.clone();
        let last = bad_checksum.len() - 1;
        bad_checksum[last] ^= 0x01;
        let path = temp.path().join("out/bad-checksum.sidecar");
        fs::write(&path, &bad_checksum).unwrap();
        assert!(matches!(
            decode_sidecar_file(&path, &index.binding, &index.symbols),
            Err(OfflineTrigramError::SidecarChecksumMismatch { .. })
        ));

        let (payload_start, postings_entries_offset, _stats_start) =
            sidecar_header_layout(&valid_bytes);
        let mut bad_count = valid_bytes.clone();
        assert!(postings_entries_offset + 8 <= payload_start);
        let old_entries = u64::from_le_bytes(
            bad_count[postings_entries_offset..postings_entries_offset + 8]
                .try_into()
                .unwrap(),
        );
        bad_count[postings_entries_offset..postings_entries_offset + 8]
            .copy_from_slice(&(old_entries + 1).to_le_bytes());
        recompute_sidecar_checksum(&mut bad_count);
        let path = temp.path().join("out/bad-count.sidecar");
        fs::write(&path, &bad_count).unwrap();
        assert!(matches!(
            decode_sidecar_file(&path, &index.binding, &index.symbols),
            Err(OfflineTrigramError::SidecarCorrupt { .. })
        ));

        let gram_positions = sidecar_gram_positions(&valid_bytes);
        assert!(gram_positions.len() >= 2);
        let mut bad_order = valid_bytes.clone();
        let first = gram_positions[0];
        let second = gram_positions[1];
        let first_gram = bad_order[first..first + 3].to_vec();
        let second_gram = bad_order[second..second + 3].to_vec();
        bad_order[first..first + 3].copy_from_slice(&second_gram);
        bad_order[second..second + 3].copy_from_slice(&first_gram);
        recompute_sidecar_checksum(&mut bad_order);
        let path = temp.path().join("out/bad-order.sidecar");
        fs::write(&path, &bad_order).unwrap();
        assert!(matches!(
            decode_sidecar_file(&path, &index.binding, &index.symbols),
            Err(OfflineTrigramError::SidecarCorrupt { .. })
        ));

        // Errors never modify the valid input, and the original bound index
        // remains queryable after every failed open.
        assert_eq!(fs::read(&valid_path).unwrap(), valid_bytes);
        let memory_before = index.query(&index.binding.snapshot_id, "dup").unwrap();
        for bad in [
            "bad-version.sidecar",
            "bad-magic.sidecar",
            "truncated.sidecar",
            "bad-checksum.sidecar",
            "bad-count.sidecar",
            "bad-order.sidecar",
        ] {
            assert!(decode_sidecar_file(
                &temp.path().join("out").join(bad),
                &index.binding,
                &index.symbols
            )
            .is_err());
        }
        assert_eq!(
            index.query(&index.binding.snapshot_id, "dup").unwrap(),
            memory_before
        );
        let decoded_again =
            decode_sidecar_file(&valid_path, &index.binding, &index.symbols).unwrap();
        assert_eq!(decoded_again.stats, index.stats);
        assert_eq!(decoded_again.checksum_blake3, report.blake3);
    }
}
