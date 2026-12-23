//! Offline fixed-snapshot short/long symbol-name substring routing entry (#115).
//!
//! This is an offline validation-only module. It is not wired into the
//! production searcher, HTTP API, Web UI, schema, index format/release or
//! default budget. One bound snapshot instance owns two existing backends:
//!
//! - UTF-8 byte length < 3 (and otherwise valid query): existing #108 bounded
//!   SQLite cursor query implementation
//!   [`query_symbol_name_substring_top_k`] on a truly non-writing immutable
//!   read-only connection ([`OfflineBaseline108Reader`], exact same query
//!   contract/validation/order/work as
//!   [`crate::search::Searcher::symbol_name_substring_top_k`]; production
//!   Searcher/Store opening path unchanged);
//! - UTF-8 byte length >= 3: existing #113 offline in-memory trigram prototype
//!   [`crate::symbol_trigram_offline::OfflineTrigramIndex`].
//!
//! Routing is per query and mutually exclusive: exactly one backend is called
//! once; results are never merged, and a backend error/partial is returned
//! directly without retrying or falling back to the other backend. The router
//! records which backend was selected, the bound identity, the selected
//! backend's original outcome and its own unmodified work counters.

use std::cell::Cell;
use std::fs;
use std::path::Path;
use std::time::Instant;

use thiserror::Error;

use crate::symbol_substring::{
    query_symbol_name_substring_top_k, SymbolSubstringEntry, SymbolSubstringOutcome,
    SymbolSubstringQueryError, SymbolSubstringTopKPage, DEFAULT_SYMBOL_SUBSTRING_LIMIT,
    MAX_SYMBOL_SUBSTRING_BYTES,
};
use crate::symbol_trigram_offline::{
    open_immutable_generation_snapshot, OfflineTrigramBinding, OfflineTrigramBuildMeasurements,
    OfflineTrigramError, OfflineTrigramIndex, OfflineTrigramIndexStats,
    OfflineTrigramLogicalMemory, OfflineTrigramQueryPage,
};

/// UTF-8 byte threshold: queries strictly shorter route to #108, otherwise
/// to the #113 prototype.
pub const OFFLINE_ROUTER_SHORT_MAX_BYTES: usize = 2;
/// Fixed Top-K limit retained from #108/#112/#113.
pub const OFFLINE_ROUTER_K: usize = 20;

/// Which backend actually served a routed query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfflineSubstringBackend {
    Baseline108Short,
    Prototype113Long,
}

impl OfflineSubstringBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Baseline108Short => "baseline_108_short",
            Self::Prototype113Long => "prototype_113_long",
        }
    }
}

/// Typed errors for the offline routing entry.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum OfflineSubstringRouteError {
    /// Query pin did not match the snapshot bound to this router instance;
    /// rejected before validation or backend selection.
    #[error("offline router snapshot pin {requested:?} does not match bound snapshot {loaded:?}")]
    SnapshotMismatch { requested: String, loaded: String },
    /// Shared query validation follows the existing #108 invalid-input
    /// contract (empty, >4096 UTF-8 bytes or NUL); rejected before any backend.
    #[error("invalid symbol name substring: {message}")]
    InvalidSubstring { message: String },
    /// #108 baseline searcher could not be opened for the explicit generation.
    #[error("failed to open #108 baseline searcher for generation {generation:?} in {index_dir}: {message}")]
    BaselineOpen {
        index_dir: String,
        generation: String,
        message: String,
    },
    /// #113 memory prototype could not be opened for the explicit generation.
    #[error(
        "failed to open #113 prototype for generation {generation:?} in {index_dir}: {message}"
    )]
    PrototypeOpen {
        index_dir: String,
        generation: String,
        message: String,
    },
    /// The two backends reported different bound snapshot generations.
    #[error("offline router backends bound different snapshots: baseline {baseline:?}, prototype {prototype:?}")]
    BackendSnapshotMismatch { baseline: String, prototype: String },
    /// The two backends opened different canonical database files (generation
    /// names are not unique across roots).
    #[error("offline router backends bound different canonical databases: baseline {baseline:?}, prototype {prototype:?}")]
    BackendDatabasePathMismatch { baseline: String, prototype: String },
    /// Error from the selected #108 backend (never retried on #113).
    #[error(transparent)]
    Baseline108(#[from] SymbolSubstringQueryError),
    /// Error from the selected #113 backend (never retried on #108).
    #[error(transparent)]
    Prototype113(#[from] OfflineTrigramError),
}

/// Initialization measurements captured while binding both backends to the
/// same explicit generation/canonical database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineRouterInitMeasurements {
    pub open_baseline_108_ns: u64,
    pub open_prototype_113_ns: u64,
    pub total_init_ns: u64,
    pub rss_before_kb: Option<u64>,
    pub vm_hwm_before_kb: Option<u64>,
    pub rss_after_baseline_kb: Option<u64>,
    pub vm_hwm_after_baseline_kb: Option<u64>,
    pub rss_after_prototype_kb: Option<u64>,
    pub vm_hwm_after_prototype_kb: Option<u64>,
}

/// Result of one routed query. Exactly one of `baseline_108` /
/// `prototype_113` is `Some`, matching `backend`; each page is the unchanged
/// original backend result (identity order, outcome, and own work counters).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineSubstringRouteResult {
    pub snapshot_id: String,
    pub query: String,
    pub backend: OfflineSubstringBackend,
    pub baseline_108: Option<SymbolSubstringTopKPage>,
    pub prototype_113: Option<OfflineTrigramQueryPage>,
}

impl OfflineSubstringRouteResult {
    pub fn entries(&self) -> &[SymbolSubstringEntry] {
        match (&self.baseline_108, &self.prototype_113) {
            (Some(page), None) => &page.entries,
            (None, Some(page)) => &page.entries,
            _ => &[],
        }
    }

    pub fn outcome_str(&self) -> &'static str {
        match (&self.baseline_108, &self.prototype_113) {
            (Some(page), None) => baseline_outcome_str(page.outcome),
            (None, Some(page)) => page.outcome.as_str(),
            _ => "missing",
        }
    }

    pub fn partial_reason_str(&self) -> Option<&'static str> {
        match (&self.baseline_108, &self.prototype_113) {
            (Some(_), None) => None,
            (None, Some(page)) => page.partial_reason.map(|reason| reason.as_str()),
            _ => None,
        }
    }
}

fn baseline_outcome_str(outcome: SymbolSubstringOutcome) -> &'static str {
    match outcome {
        SymbolSubstringOutcome::Complete => "complete",
        SymbolSubstringOutcome::Truncated => "truncated",
        SymbolSubstringOutcome::BudgetExhausted => "budget_exhausted",
    }
}

fn validate_route_query(query: &str) -> Result<(), OfflineSubstringRouteError> {
    if query.is_empty() {
        return Err(OfflineSubstringRouteError::InvalidSubstring {
            message: "symbol name substring must not be empty".to_string(),
        });
    }
    if query.len() > MAX_SYMBOL_SUBSTRING_BYTES {
        return Err(OfflineSubstringRouteError::InvalidSubstring {
            message: format!("symbol name substring exceeds {MAX_SYMBOL_SUBSTRING_BYTES} bytes"),
        });
    }
    if query.contains('\0') {
        return Err(OfflineSubstringRouteError::InvalidSubstring {
            message: "symbol name substring must not contain NUL".to_string(),
        });
    }
    Ok(())
}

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

fn elapsed_ns(nanos: u128) -> u64 {
    u64::try_from(nanos).unwrap_or(u64::MAX)
}

/// Offline #108 baseline reader over one explicit fixed published generation.
///
/// It runs the exact #108 bounded cursor query implementation
/// [`query_symbol_name_substring_top_k`] on a truly non-writing immutable
/// read-only SQLite connection (`mode=ro&immutable=1`), so offline
/// router/probe runs never create `index.sqlite-wal`/`index.sqlite-shm` or
/// lock the index tree, and never fall back to CURRENT. This is validation-only
/// tooling: the production `Searcher`/`Store` opening path, query budget and
/// schema are unchanged.
pub struct OfflineBaseline108Reader {
    snapshot_id: String,
    database_path: String,
    conn: rusqlite::Connection,
}

impl OfflineBaseline108Reader {
    pub fn open_generation(
        index_dir: &Path,
        generation: &str,
    ) -> Result<Self, OfflineTrigramError> {
        let snapshot = open_immutable_generation_snapshot(index_dir, generation)?;
        Ok(Self {
            snapshot_id: generation.to_string(),
            database_path: snapshot.database_path.display().to_string(),
            conn: snapshot.connection,
        })
    }

    pub fn snapshot_id(&self) -> &str {
        &self.snapshot_id
    }

    pub fn database_path(&self) -> &str {
        &self.database_path
    }

    /// Same query contract, validation order, ordering and work counters as
    /// `Searcher::symbol_name_substring_top_k`: explicit pin first, then limit
    /// and literal substring validation, bounded single-cursor scan.
    pub fn symbol_name_substring_top_k(
        &self,
        snapshot_id: &str,
        substring: &str,
        limit: Option<usize>,
    ) -> Result<SymbolSubstringTopKPage, SymbolSubstringQueryError> {
        if snapshot_id != self.snapshot_id {
            return Err(SymbolSubstringQueryError::SnapshotMismatch {
                requested: snapshot_id.to_string(),
                loaded: self.snapshot_id.clone(),
            });
        }
        let limit = limit.unwrap_or(DEFAULT_SYMBOL_SUBSTRING_LIMIT);
        let (entries, outcome, work) =
            query_symbol_name_substring_top_k(&self.conn, substring, limit)?;
        Ok(SymbolSubstringTopKPage {
            snapshot_id: self.snapshot_id.clone(),
            substring: substring.to_string(),
            limit,
            entries,
            outcome,
            work,
        })
    }
}

/// Offline snapshot-bound two-backend router (validation-only entry).
pub struct OfflineSubstringRouter {
    snapshot_id: String,
    database_path: String,
    /// #108 uses the exact same low-level query function on a truly
    /// non-writing immutable read-only SQLite connection, never the normal
    /// WAL-capable production Searcher/Store connection.
    baseline: OfflineBaseline108Reader,
    prototype: OfflineTrigramIndex,
    init_measurements: OfflineRouterInitMeasurements,
    short_calls: Cell<usize>,
    long_calls: Cell<usize>,
}

impl OfflineSubstringRouter {
    /// Bind both existing backends to one explicit fixed generation. The two
    /// backends must agree on generation and canonical database path; no
    /// external symbol table or alternate snapshot can be supplied.
    pub fn open_generation(
        index_dir: &Path,
        generation: &str,
    ) -> Result<Self, OfflineSubstringRouteError> {
        let total_started = Instant::now();
        let (rss_before_kb, vm_hwm_before_kb) = read_process_memory_kb();

        let baseline_started = Instant::now();
        let baseline =
            OfflineBaseline108Reader::open_generation(index_dir, generation).map_err(|error| {
                OfflineSubstringRouteError::BaselineOpen {
                    index_dir: index_dir.display().to_string(),
                    generation: generation.to_string(),
                    message: format!("{error:#}"),
                }
            })?;
        let open_baseline_108_ns = elapsed_ns(baseline_started.elapsed().as_nanos());
        let (rss_after_baseline_kb, vm_hwm_after_baseline_kb) = read_process_memory_kb();

        let prototype_started = Instant::now();
        let prototype =
            OfflineTrigramIndex::open_generation(index_dir, generation).map_err(|error| {
                OfflineSubstringRouteError::PrototypeOpen {
                    index_dir: index_dir.display().to_string(),
                    generation: generation.to_string(),
                    message: format!("{error:#}"),
                }
            })?;
        let open_prototype_113_ns = elapsed_ns(prototype_started.elapsed().as_nanos());
        let (rss_after_prototype_kb, vm_hwm_after_prototype_kb) = read_process_memory_kb();

        let baseline_snapshot = baseline.snapshot_id().to_string();
        let prototype_snapshot = prototype.snapshot_id().to_string();
        if baseline_snapshot != generation {
            return Err(OfflineSubstringRouteError::SnapshotMismatch {
                requested: generation.to_string(),
                loaded: baseline_snapshot,
            });
        }
        if prototype_snapshot != generation {
            return Err(OfflineSubstringRouteError::SnapshotMismatch {
                requested: generation.to_string(),
                loaded: prototype_snapshot,
            });
        }
        if baseline_snapshot != prototype_snapshot {
            return Err(OfflineSubstringRouteError::BackendSnapshotMismatch {
                baseline: baseline_snapshot,
                prototype: prototype_snapshot,
            });
        }
        let baseline_db = Path::new(baseline.database_path()).to_path_buf();
        let prototype_db = Path::new(&prototype.binding().database_path).to_path_buf();
        let baseline_canonical = fs::canonicalize(&baseline_db).unwrap_or(baseline_db);
        let prototype_canonical = fs::canonicalize(&prototype_db).unwrap_or(prototype_db);
        if baseline_canonical != prototype_canonical {
            return Err(OfflineSubstringRouteError::BackendDatabasePathMismatch {
                baseline: baseline_canonical.display().to_string(),
                prototype: prototype_canonical.display().to_string(),
            });
        }
        let database_path = prototype.binding().database_path.clone();
        let total_init_ns = elapsed_ns(total_started.elapsed().as_nanos());
        let init_measurements = OfflineRouterInitMeasurements {
            open_baseline_108_ns,
            open_prototype_113_ns,
            total_init_ns,
            rss_before_kb,
            vm_hwm_before_kb,
            rss_after_baseline_kb,
            vm_hwm_after_baseline_kb,
            rss_after_prototype_kb,
            vm_hwm_after_prototype_kb,
        };
        Ok(Self {
            snapshot_id: generation.to_string(),
            database_path,
            baseline,
            prototype,
            init_measurements,
            short_calls: Cell::new(0),
            long_calls: Cell::new(0),
        })
    }

    pub fn snapshot_id(&self) -> &str {
        &self.snapshot_id
    }

    pub fn baseline_snapshot_id(&self) -> &str {
        self.baseline.snapshot_id()
    }

    pub fn prototype_snapshot_id(&self) -> &str {
        self.prototype.snapshot_id()
    }

    pub fn database_path(&self) -> &str {
        &self.database_path
    }

    pub fn binding(&self) -> &OfflineTrigramBinding {
        self.prototype.binding()
    }

    pub fn prototype_build_measurements(&self) -> &OfflineTrigramBuildMeasurements {
        self.prototype.build_measurements()
    }

    pub fn prototype_stats(&self) -> &OfflineTrigramIndexStats {
        self.prototype.stats()
    }

    pub fn prototype_logical_memory(&self) -> &OfflineTrigramLogicalMemory {
        self.prototype.logical_memory()
    }

    pub fn init_measurements(&self) -> &OfflineRouterInitMeasurements {
        &self.init_measurements
    }

    /// (short #108 call count, long #113 call count); neither includes
    /// validation/pin failures. Exactly one counter increments per valid
    /// routed query, proving no cross-backend fallback/retry.
    pub fn backend_call_counts(&self) -> (usize, usize) {
        (self.short_calls.get(), self.long_calls.get())
    }

    pub fn prototype(&self) -> &OfflineTrigramIndex {
        &self.prototype
    }

    /// Route one literal query exclusively by UTF-8 byte length:
    /// `<3` -> #108 bounded short path; `>=3` -> #113 memory prototype.
    /// Empty/NUL/>4096-byte queries are rejected before any backend call.
    pub fn query(
        &self,
        snapshot_id: &str,
        query: &str,
    ) -> Result<OfflineSubstringRouteResult, OfflineSubstringRouteError> {
        if snapshot_id != self.snapshot_id {
            return Err(OfflineSubstringRouteError::SnapshotMismatch {
                requested: snapshot_id.to_string(),
                loaded: self.snapshot_id.clone(),
            });
        }
        validate_route_query(query)?;
        if query.len() <= OFFLINE_ROUTER_SHORT_MAX_BYTES {
            self.short_calls.set(self.short_calls.get() + 1);
            let page = self.baseline.symbol_name_substring_top_k(
                snapshot_id,
                query,
                Some(OFFLINE_ROUTER_K),
            )?;
            Ok(OfflineSubstringRouteResult {
                snapshot_id: snapshot_id.to_string(),
                query: query.to_string(),
                backend: OfflineSubstringBackend::Baseline108Short,
                baseline_108: Some(page),
                prototype_113: None,
            })
        } else {
            self.long_calls.set(self.long_calls.get() + 1);
            let page = self.prototype.query(snapshot_id, query)?;
            Ok(OfflineSubstringRouteResult {
                snapshot_id: snapshot_id.to_string(),
                query: query.to_string(),
                backend: OfflineSubstringBackend::Prototype113Long,
                baseline_108: None,
                prototype_113: Some(page),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_invalid_query_contract_matches_108_messages_and_never_routes() {
        assert_eq!(
            validate_route_query(""),
            Err(OfflineSubstringRouteError::InvalidSubstring {
                message: "symbol name substring must not be empty".to_string()
            })
        );
        assert_eq!(
            validate_route_query("a\0b"),
            Err(OfflineSubstringRouteError::InvalidSubstring {
                message: "symbol name substring must not contain NUL".to_string()
            })
        );
        let long = "x".repeat(MAX_SYMBOL_SUBSTRING_BYTES + 1);
        assert_eq!(
            validate_route_query(&long),
            Err(OfflineSubstringRouteError::InvalidSubstring {
                message: format!(
                    "symbol name substring exceeds {MAX_SYMBOL_SUBSTRING_BYTES} bytes"
                )
            })
        );
        assert!(validate_route_query("ab").is_ok());
        assert!(validate_route_query("abc").is_ok());
        assert_eq!(
            OfflineSubstringBackend::Baseline108Short.as_str(),
            "baseline_108_short"
        );
        assert_eq!(
            OfflineSubstringBackend::Prototype113Long.as_str(),
            "prototype_113_long"
        );
    }
}
