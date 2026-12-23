//! Fixed-snapshot qualified symbol exact Top-K query (#118).
//!
//! This module is library-only. The public entry point is the pinned
//! [`crate::search::Searcher::symbol_name_qualified_top_k`] method; the
//! low-level SQLite helper stays `pub(crate)` so external callers cannot mix
//! loaded snapshot metadata or bypass the explicit snapshot pin check.
//!
//! Callers provide two independent literal inputs: a required stored
//! `container` and a symbol `name`. No `::`/`.` splitting, classification
//! guessing or name-only full-repository fallback is performed. The query
//! reuses the existing `idx_symbols_name` index with an exact equality
//! predicate on `name` and a single ordered streaming cursor (name bytes
//! ascending, then stable `symbols.id` ascending); rows are filtered in
//! application code by exact stored `container` equality. The cursor is hard
//! capped at [`MAX_SYMBOL_QUALIFIED_SCAN_ROWS`] same-name rows and stops
//! immediately at the K+1th exact match. It never changes
//! [`crate::pipeline::INDEX_FORMAT`] and never scans unrelated names.
//!
//! Symbols without stored container metadata (`container IS NULL` or empty)
//! are never matched or guessed as unqualified fallback. If no exact match is
//! returned for a name that has such rows, the explicit outcome is
//! [`SymbolQualifiedOutcome::MissingQualificationMetadata`] rather than a
//! silent complete/no-match; when exact matches are returned,
//! [`SymbolQualifiedTopKWork::unqualified_container_rows`] reports how many
//! same-name rows were skipped for missing metadata. Languages/schemes whose
//! indexer rows do not carry container metadata therefore have explicit
//! not-a-match/partial behavior instead of silent fallback.
//!
//! The low-level helper is crate-private; external callers must use the pinned
//! [`crate::search::Searcher::symbol_name_qualified_top_k`] entry:
//!
//! ```compile_fail
//! use xref_index::symbol_qualified::query_symbol_name_qualified_top_k;
//! ```

use rusqlite::{params, Connection, StatementStatus};
use thiserror::Error;

/// Default K for qualified symbol-name exact Top-K queries.
pub const DEFAULT_SYMBOL_QUALIFIED_LIMIT: usize = 20;
/// Hard cap for qualified symbol-name exact Top-K queries.
pub const MAX_SYMBOL_QUALIFIED_LIMIT: usize = 100;
/// Maximum accepted UTF-8 byte length for container or symbol name inputs.
pub const MAX_SYMBOL_QUALIFIED_BYTES: usize = 4096;
/// Hard maximum number of same-name symbol rows inspected by one query.
///
/// The scan covers only rows returned by the `idx_symbols_name` equality
/// lookup for the requested name; unrelated symbols are never accessed. When
/// this bound is reached before K+1 exact container matches or cursor
/// exhaustion, the outcome is [`SymbolQualifiedOutcome::BudgetExhausted`] and
/// must not be presented as complete/no-match.
pub const MAX_SYMBOL_QUALIFIED_SCAN_ROWS: usize = 4096;

/// One qualified symbol identity from a fixed snapshot.
///
/// Only identity fields stored in `symbols` are exposed; no location/path is
/// joined or fabricated. `container` is the exact non-empty stored value
/// matched against the caller's `container` input and is never `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolQualifiedEntry {
    pub symbol_id: i64,
    pub name: String,
    pub scheme: String,
    pub kind: String,
    pub lang: String,
    pub container: String,
}

/// Explicit terminal state of one bounded qualified-name query.
///
/// - [`Complete`](Self::Complete): the ordered same-name cursor was exhausted;
///   `entries` contains every exact `(container, name)` match (at most K) and
///   there are no more matches. Empty entries are a complete no-match only
///   when `work.unqualified_container_rows == 0` (otherwise the outcome is
///   [`MissingQualificationMetadata`](Self::MissingQualificationMetadata)).
/// - [`Truncated`](Self::Truncated): a (K+1)-th exact match was observed;
///   `entries` contains the first K matches in ascending `symbol_id` order and
///   more matches provably exist.
/// - [`BudgetExhausted`](Self::BudgetExhausted): the fixed same-name scan
///   budget was reached before K+1 matches or cursor exhaustion; whether more
///   matches exist is unknown and must not be treated as "no such symbol".
/// - [`MissingQualificationMetadata`](Self::MissingQualificationMetadata): the
///   cursor was exhausted with no exact match, but at least one same-name row
///   had missing/empty stored container metadata. This is not a complete
///   no-match answer and never falls back to a name-only query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolQualifiedOutcome {
    Complete,
    Truncated,
    BudgetExhausted,
    MissingQualificationMetadata,
}

impl SymbolQualifiedOutcome {
    pub fn is_complete(self) -> bool {
        matches!(self, Self::Complete)
    }

    pub fn is_truncated(self) -> bool {
        matches!(self, Self::Truncated)
    }

    pub fn is_budget_exhausted(self) -> bool {
        matches!(self, Self::BudgetExhausted)
    }

    pub fn is_missing_qualification_metadata(self) -> bool {
        matches!(self, Self::MissingQualificationMetadata)
    }
}

/// Work counters for one bounded qualified exact-name query.
///
/// `scanned_rows` counts every same-name row actually read from the
/// `idx_symbols_name` equality cursor (matching, other-container, and
/// unqualified rows alike) and is hard-capped by `scan_budget`
/// ([`MAX_SYMBOL_QUALIFIED_SCAN_ROWS`]); unrelated names are never counted or
/// accessed. `matches_seen` reports exact `(container, name)` matches and
/// includes the K+1th lookahead match when `outcome == Truncated`.
/// `unqualified_container_rows` reports scanned same-name rows whose stored
/// container was NULL/empty. `entries_returned` is the number of identities
/// placed in the page. `cursor_probes` is the number of bounded statements
/// executed (always 1 for the single streaming cursor), and `sqlite_vm_steps`
/// is the measured SQLite `StatementStatus::VmStep` count for that statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SymbolQualifiedTopKWork {
    pub algorithm: &'static str,
    pub scan_budget: usize,
    pub scanned_rows: usize,
    pub matches_seen: usize,
    pub unqualified_container_rows: usize,
    pub entries_returned: usize,
    pub cursor_probes: usize,
    pub sqlite_vm_steps: usize,
}

/// Result of the pinned qualified symbol-name exact Top-K query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolQualifiedTopKPage {
    /// Actual loaded snapshot id that answered the query.
    pub snapshot_id: String,
    /// Echoed literal stored-container input.
    pub container: String,
    /// Echoed literal symbol-name input.
    pub name: String,
    pub limit: usize,
    /// Exact `(container, name)` matches ordered by stable `symbols.id`
    /// ascending; same-name/same-container identities are never merged.
    pub entries: Vec<SymbolQualifiedEntry>,
    /// Explicit Complete / Truncated / BudgetExhausted /
    /// MissingQualificationMetadata terminal state.
    pub outcome: SymbolQualifiedOutcome,
    pub work: SymbolQualifiedTopKWork,
}

const SYMBOL_QUALIFIED_ALGORITHM: &str = "sqlite_symbols_name_index_qualified_cursor";

/// Single ordered streaming cursor over the existing `idx_symbols_name` index
/// equality lookup. `WHERE name = ?1` uses the existing index; `ORDER BY name
/// ASC, id ASC` is the index natural order (equal names ordered by rowid id)
/// with no temporary B-tree. `LIMIT ?2` hard-caps same-name rows read.
pub(crate) const SYMBOL_QUALIFIED_SCAN_SQL: &str = "\
SELECT id, name, scheme, kind, lang, container
FROM symbols
WHERE name = ?1
ORDER BY name ASC, id ASC
LIMIT ?2";

fn storage_error(error: rusqlite::Error) -> SymbolQualifiedQueryError {
    SymbolQualifiedQueryError::Storage {
        message: error.to_string(),
    }
}

fn validate_symbol_qualified_limit(limit: usize) -> Result<(), SymbolQualifiedQueryError> {
    if !(1..=MAX_SYMBOL_QUALIFIED_LIMIT).contains(&limit) {
        return Err(SymbolQualifiedQueryError::InvalidLimit {
            limit,
            max: MAX_SYMBOL_QUALIFIED_LIMIT,
        });
    }
    Ok(())
}

fn validate_symbol_qualified_container(container: &str) -> Result<(), SymbolQualifiedQueryError> {
    if container.is_empty() {
        return Err(SymbolQualifiedQueryError::InvalidContainer {
            message: "qualified symbol container must not be empty".to_string(),
        });
    }
    if container.len() > MAX_SYMBOL_QUALIFIED_BYTES {
        return Err(SymbolQualifiedQueryError::InvalidContainer {
            message: format!(
                "qualified symbol container exceeds {MAX_SYMBOL_QUALIFIED_BYTES} bytes"
            ),
        });
    }
    if container.contains('\0') {
        return Err(SymbolQualifiedQueryError::InvalidContainer {
            message: "qualified symbol container must not contain NUL".to_string(),
        });
    }
    Ok(())
}

fn validate_symbol_qualified_name(name: &str) -> Result<(), SymbolQualifiedQueryError> {
    if name.is_empty() {
        return Err(SymbolQualifiedQueryError::InvalidSymbolName {
            message: "qualified symbol name must not be empty".to_string(),
        });
    }
    if name.len() > MAX_SYMBOL_QUALIFIED_BYTES {
        return Err(SymbolQualifiedQueryError::InvalidSymbolName {
            message: format!("qualified symbol name exceeds {MAX_SYMBOL_QUALIFIED_BYTES} bytes"),
        });
    }
    if name.contains('\0') {
        return Err(SymbolQualifiedQueryError::InvalidSymbolName {
            message: "qualified symbol name must not contain NUL".to_string(),
        });
    }
    Ok(())
}

/// Typed errors for the fixed-snapshot qualified symbol-name exact query.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SymbolQualifiedQueryError {
    #[error(
        "qualified symbol query snapshot pin {requested:?} does not match loaded snapshot {loaded:?}"
    )]
    SnapshotMismatch { requested: String, loaded: String },
    #[error("qualified symbol limit {limit} must be between 1 and {max}")]
    InvalidLimit { limit: usize, max: usize },
    #[error("invalid qualified symbol container: {message}")]
    InvalidContainer { message: String },
    #[error("invalid qualified symbol name: {message}")]
    InvalidSymbolName { message: String },
    #[error("qualified symbol query storage error: {message}")]
    Storage { message: String },
}

/// Crate-internal bounded streaming lookup used by the pinned public
/// `Searcher` entry and module work-count tests.
///
/// Validation order is limit, then container, then name (the public Searcher
/// checks the explicit snapshot pin first). Matching is literal and
/// case-sensitive against the stored `container` and `name`; no `::`/`.` text
/// splitting, trimming, case folding or Unicode normalization occurs. Rows
/// without stored container metadata are skipped and counted; they are never
/// guessed or treated as a name-only fallback.
pub(crate) fn query_symbol_name_qualified_top_k(
    conn: &Connection,
    container: &str,
    name: &str,
    limit: usize,
) -> Result<
    (
        Vec<SymbolQualifiedEntry>,
        SymbolQualifiedOutcome,
        SymbolQualifiedTopKWork,
    ),
    SymbolQualifiedQueryError,
> {
    validate_symbol_qualified_limit(limit)?;
    validate_symbol_qualified_container(container)?;
    validate_symbol_qualified_name(name)?;

    let mut entries = Vec::with_capacity(limit);
    let mut scanned_rows = 0usize;
    let mut matches_seen = 0usize;
    let mut unqualified_container_rows = 0usize;
    let mut truncated = false;
    let mut budget_exhausted = false;

    let mut stmt = conn
        .prepare(SYMBOL_QUALIFIED_SCAN_SQL)
        .map_err(storage_error)?;
    {
        let mut rows = stmt
            .query(params![name, MAX_SYMBOL_QUALIFIED_SCAN_ROWS as i64])
            .map_err(storage_error)?;
        loop {
            // Independent hard row budget: never fetch another row once the
            // fixed scan budget has been consumed.
            if scanned_rows >= MAX_SYMBOL_QUALIFIED_SCAN_ROWS {
                budget_exhausted = true;
                break;
            }
            let Some(row) = rows.next().map_err(storage_error)? else {
                break;
            };
            scanned_rows += 1;
            let symbol_id: i64 = row.get(0).map_err(storage_error)?;
            let row_name: String = row.get(1).map_err(storage_error)?;
            let scheme: String = row.get(2).map_err(storage_error)?;
            let kind: String = row.get(3).map_err(storage_error)?;
            let lang: String = row.get(4).map_err(storage_error)?;
            let stored_container: String = row
                .get::<_, Option<String>>(5)
                .map_err(storage_error)?
                .unwrap_or_default();
            if stored_container == container {
                matches_seen += 1;
                if entries.len() == limit {
                    // K+1th exact match: lookahead proves more exist; stop
                    // streaming immediately without reading the rest.
                    truncated = true;
                    break;
                }
                entries.push(SymbolQualifiedEntry {
                    symbol_id,
                    name: row_name,
                    scheme,
                    kind,
                    lang,
                    container: stored_container,
                });
            } else if stored_container.is_empty() {
                unqualified_container_rows += 1;
            }
        }
    }
    let sqlite_vm_steps = stmt.get_status(StatementStatus::VmStep).max(0) as usize;

    let outcome = if truncated {
        SymbolQualifiedOutcome::Truncated
    } else if budget_exhausted {
        SymbolQualifiedOutcome::BudgetExhausted
    } else if entries.is_empty() && unqualified_container_rows > 0 {
        SymbolQualifiedOutcome::MissingQualificationMetadata
    } else {
        SymbolQualifiedOutcome::Complete
    };
    let work = SymbolQualifiedTopKWork {
        algorithm: SYMBOL_QUALIFIED_ALGORITHM,
        scan_budget: MAX_SYMBOL_QUALIFIED_SCAN_ROWS,
        scanned_rows,
        matches_seen,
        unqualified_container_rows,
        entries_returned: entries.len(),
        cursor_probes: 1,
        sqlite_vm_steps,
    };
    Ok((entries, outcome, work))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use rusqlite::Connection;

    type SymbolRow<'a> = (
        i64,
        &'a str,
        &'a str,
        &'a str,
        &'a str,
        &'a str,
        Option<&'a str>,
    );

    fn build_store(rows: &[SymbolRow<'_>]) -> Store {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.keep().join("symbol-qualified-test.sqlite");
        let store = Store::create(&path).unwrap();
        store.conn().execute_batch("BEGIN").unwrap();
        {
            let mut stmt = store
                .conn()
                .prepare(
                    "INSERT INTO symbols(id, scheme, key, raw_symbol, lang, name, kind, container, origin, confidence)
                     VALUES(?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, 'l1', 'exact')",
                )
                .unwrap();
            for (id, scheme, key, lang, name, kind, container) in rows {
                stmt.execute(params![id, scheme, key, lang, name, kind, container])
                    .unwrap();
            }
        }
        store.conn().execute_batch("COMMIT").unwrap();
        store
    }

    fn insert_mass_symbols(
        store: &mut Store,
        start_id: i64,
        names: impl Iterator<Item = (i64, String, String, Option<String>)>,
    ) {
        let conn = store.conn();
        conn.execute_batch("BEGIN").unwrap();
        let mut stmt = conn
            .prepare(
                "INSERT INTO symbols(id, scheme, key, raw_symbol, lang, name, kind, container, origin, confidence)
                 VALUES(?1, 'l1', ?2, NULL, 'c', ?3, 'function', ?4, 'l1', 'exact')",
            )
            .unwrap();
        let mut next_id = start_id;
        for (id_override, name, key, container) in names {
            let id = if id_override > 0 {
                id_override
            } else {
                next_id
            };
            next_id = next_id.max(id + 1);
            stmt.execute(params![id, key, name, container]).unwrap();
        }
        drop(stmt);
        conn.execute_batch("COMMIT").unwrap();
    }

    fn plan_details(conn: &Connection, sql: &str, args: &[&dyn rusqlite::ToSql]) -> String {
        let explain = format!("EXPLAIN QUERY PLAN {sql}");
        let mut stmt = conn.prepare(&explain).unwrap();
        let mut details = Vec::new();
        let rows = stmt.query_map(args, |row| row.get::<_, String>(3)).unwrap();
        for row in rows {
            details.push(row.unwrap());
        }
        details.join("; ")
    }

    #[test]
    fn validation_rejects_invalid_inputs_and_checks_limit_container_name_order() {
        let store = build_store(&[(1, "l1", "k1", "c", "alpha", "function", Some("Outer"))]);
        for (limit, expected) in [
            (0usize, 0usize),
            (
                MAX_SYMBOL_QUALIFIED_LIMIT + 1,
                MAX_SYMBOL_QUALIFIED_LIMIT + 1,
            ),
        ] {
            match query_symbol_name_qualified_top_k(store.conn(), "Outer", "alpha", limit) {
                Err(SymbolQualifiedQueryError::InvalidLimit { limit: got, max }) => {
                    assert_eq!(got, expected);
                    assert_eq!(max, MAX_SYMBOL_QUALIFIED_LIMIT);
                }
                other => panic!("expected InvalidLimit for {limit}, got {other:?}"),
            }
        }
        for bad in ["", "Outer\0Inner"] {
            assert!(matches!(
                query_symbol_name_qualified_top_k(store.conn(), bad, "alpha", 20),
                Err(SymbolQualifiedQueryError::InvalidContainer { .. })
            ));
            assert!(matches!(
                query_symbol_name_qualified_top_k(store.conn(), "Outer", bad, 20),
                Err(SymbolQualifiedQueryError::InvalidSymbolName { .. })
            ));
        }
        assert!(matches!(
            query_symbol_name_qualified_top_k(
                store.conn(),
                &"x".repeat(MAX_SYMBOL_QUALIFIED_BYTES + 1),
                "alpha",
                20,
            ),
            Err(SymbolQualifiedQueryError::InvalidContainer { .. })
        ));
        assert!(matches!(
            query_symbol_name_qualified_top_k(
                store.conn(),
                "Outer",
                &"x".repeat(MAX_SYMBOL_QUALIFIED_BYTES + 1),
                20,
            ),
            Err(SymbolQualifiedQueryError::InvalidSymbolName { .. })
        ));
        // Validation order: limit, then container, then name.
        assert!(matches!(
            query_symbol_name_qualified_top_k(store.conn(), "", "", 0),
            Err(SymbolQualifiedQueryError::InvalidLimit { .. })
        ));
        assert!(matches!(
            query_symbol_name_qualified_top_k(store.conn(), "", "", 20),
            Err(SymbolQualifiedQueryError::InvalidContainer { .. })
        ));
        let boundary_container = query_symbol_name_qualified_top_k(
            store.conn(),
            &"x".repeat(MAX_SYMBOL_QUALIFIED_BYTES),
            &"y".repeat(MAX_SYMBOL_QUALIFIED_BYTES),
            20,
        )
        .unwrap();
        assert!(boundary_container.0.is_empty());
        assert_eq!(boundary_container.1, SymbolQualifiedOutcome::Complete);
        assert_eq!(boundary_container.2.scanned_rows, 0);
    }

    #[test]
    fn query_plan_uses_symbols_name_index_without_full_scan_or_temp_sort() {
        let store = build_store(&[
            (1, "l1", "k1", "c", "run", "method", Some("Outer")),
            (2, "scip", "k2", "c", "run", "function", Some("Other")),
        ]);
        let plan = plan_details(
            store.conn(),
            SYMBOL_QUALIFIED_SCAN_SQL,
            &[&"run", &(MAX_SYMBOL_QUALIFIED_SCAN_ROWS as i64)],
        );
        eprintln!("[symbol-qualified] EXPLAIN QUERY PLAN: {plan}");
        assert!(
            plan.contains("idx_symbols_name"),
            "plan must use existing symbols(name) index: {plan}"
        );
        assert!(
            plan.contains("SEARCH"),
            "plan must be an index equality search: {plan}"
        );
        assert!(
            !plan.contains("SCAN symbols"),
            "plan must not full-scan symbols: {plan}"
        );
        assert!(
            !plan.to_ascii_uppercase().contains("TEMP B-TREE"),
            "plan must not sort in a temporary B-tree: {plan}"
        );
    }

    #[test]
    fn exact_container_name_matching_is_literal_ordered_and_reports_missing_metadata() {
        let store = build_store(&[
            (
                30,
                "l1",
                "k-run-other",
                "python",
                "run",
                "function",
                Some("Other"),
            ),
            (
                10,
                "l1",
                "k-run-outer",
                "python",
                "run",
                "function",
                Some("Outer"),
            ),
            (
                20,
                "scip",
                "k-run-outer-scip",
                "python",
                "run",
                "method",
                Some("Outer"),
            ),
            (
                5,
                "l1",
                "k-run-lower",
                "python",
                "run",
                "function",
                Some("outer"),
            ),
            (40, "l1", "k-free-top", "python", "free", "function", None),
            (
                41,
                "l1",
                "k-free-unqualified",
                "mig",
                "free",
                "function",
                None,
            ),
            (
                42,
                "l1",
                "k-free-other",
                "python",
                "free",
                "function",
                Some("Other"),
            ),
            (
                50,
                "l1",
                "k-nfc",
                "python",
                "caf\u{e9}",
                "function",
                Some("Caf\u{e9}"),
            ),
            (
                51,
                "l1",
                "k-nfd",
                "python",
                "cafe\u{301}",
                "function",
                Some("Cafe\u{301}"),
            ),
            (
                52,
                "l1",
                "k-nfc-case",
                "python",
                "caf\u{e9}",
                "function",
                Some("caf\u{e9}"),
            ),
        ]);

        let (outer_entries, outer_outcome, outer_work) =
            query_symbol_name_qualified_top_k(store.conn(), "Outer", "run", 20).unwrap();
        assert_eq!(
            outer_entries
                .iter()
                .map(|entry| entry.symbol_id)
                .collect::<Vec<_>>(),
            vec![10, 20]
        );
        assert_eq!(outer_outcome, SymbolQualifiedOutcome::Complete);
        assert_eq!(outer_work.scanned_rows, 4);
        assert_eq!(outer_work.matches_seen, 2);
        assert_eq!(outer_work.unqualified_container_rows, 0);
        assert_eq!(outer_work.entries_returned, 2);
        assert_eq!(outer_work.cursor_probes, 1);
        assert!(outer_work.sqlite_vm_steps > 0);
        for entry in &outer_entries {
            assert_eq!(entry.container, "Outer");
            assert_eq!(entry.name, "run");
        }

        // Case-sensitive literal equality, no name-only fallback and no
        // splitting guessed from punctuation.
        let (lower_entries, lower_outcome, _) =
            query_symbol_name_qualified_top_k(store.conn(), "outer", "run", 20).unwrap();
        assert_eq!(lower_entries.len(), 1);
        assert_eq!(lower_entries[0].symbol_id, 5);
        assert_eq!(lower_outcome, SymbolQualifiedOutcome::Complete);
        let (punct_entries, punct_outcome, _) =
            query_symbol_name_qualified_top_k(store.conn(), "Outer.run", "run", 20).unwrap();
        assert!(punct_entries.is_empty());
        assert_eq!(punct_outcome, SymbolQualifiedOutcome::Complete);
        let (punct_name_entries, _, _) =
            query_symbol_name_qualified_top_k(store.conn(), "Outer", "Outer.run", 20).unwrap();
        assert!(punct_name_entries.is_empty());

        // Same-name rows with different containers: complete empty no-match.
        let (missing_container_entries, missing_container_outcome, missing_container_work) =
            query_symbol_name_qualified_top_k(store.conn(), "Missing", "run", 20).unwrap();
        assert!(missing_container_entries.is_empty());
        assert_eq!(missing_container_outcome, SymbolQualifiedOutcome::Complete);
        assert_eq!(missing_container_work.scanned_rows, 4);
        assert_eq!(missing_container_work.matches_seen, 0);

        // Missing container metadata is explicit, never a silent complete
        // empty or a fallback name-only result.
        let (free_entries, free_outcome, free_work) =
            query_symbol_name_qualified_top_k(store.conn(), "Outer", "free", 20).unwrap();
        assert!(free_entries.is_empty());
        assert_eq!(
            free_outcome,
            SymbolQualifiedOutcome::MissingQualificationMetadata
        );
        assert_eq!(free_work.scanned_rows, 3);
        assert_eq!(free_work.matches_seen, 0);
        assert_eq!(free_work.unqualified_container_rows, 2);

        // When exact matches exist alongside unqualified same-name rows the
        // valid matches are returned and the skipped rows are explicit in work.
        let store_with_mixed = build_store(&[
            (
                60,
                "l1",
                "mixed-qualified",
                "python",
                "mixed",
                "method",
                Some("Outer"),
            ),
            (
                61,
                "l1",
                "mixed-unqualified",
                "python",
                "mixed",
                "function",
                None,
            ),
        ]);
        let (mixed_entries, mixed_outcome, mixed_work) =
            query_symbol_name_qualified_top_k(store_with_mixed.conn(), "Outer", "mixed", 20)
                .unwrap();
        assert_eq!(mixed_entries.len(), 1);
        assert_eq!(mixed_entries[0].symbol_id, 60);
        assert_eq!(mixed_outcome, SymbolQualifiedOutcome::Complete);
        assert_eq!(mixed_work.unqualified_container_rows, 1);

        // Exact Unicode bytes: NFC/NFD and case are preserved without
        // normalization or folding.
        let (nfc_entries, _, _) =
            query_symbol_name_qualified_top_k(store.conn(), "Caf\u{e9}", "caf\u{e9}", 20).unwrap();
        assert_eq!(
            nfc_entries
                .iter()
                .map(|entry| entry.symbol_id)
                .collect::<Vec<_>>(),
            vec![50]
        );
        let (nfd_entries, _, _) =
            query_symbol_name_qualified_top_k(store.conn(), "Cafe\u{301}", "cafe\u{301}", 20)
                .unwrap();
        assert_eq!(
            nfd_entries
                .iter()
                .map(|entry| entry.symbol_id)
                .collect::<Vec<_>>(),
            vec![51]
        );
        let (nfc_nfd_miss, _, _) =
            query_symbol_name_qualified_top_k(store.conn(), "Caf\u{e9}", "cafe\u{301}", 20)
                .unwrap();
        assert!(nfc_nfd_miss.is_empty());
        let (lower_query, _, _) =
            query_symbol_name_qualified_top_k(store.conn(), "caf\u{e9}", "caf\u{e9}", 20).unwrap();
        assert_eq!(lower_query[0].symbol_id, 52);
    }

    #[test]
    fn k_plus_1_truncation_exact_k_complete_and_id_order_are_explicit() {
        let mut rows = Vec::new();
        for index in 0..21 {
            rows.push((
                1000 - index as i64,
                "l1",
                format!("over-key-{index:02}"),
                "python",
                "tick",
                "method",
                Some("Over"),
            ));
        }
        let store = build_store(
            &rows
                .iter()
                .map(|(id, scheme, key, lang, name, kind, container)| {
                    (*id, *scheme, key.as_str(), *lang, *name, *kind, *container)
                })
                .collect::<Vec<_>>(),
        );

        let (entries20, outcome20, work20) =
            query_symbol_name_qualified_top_k(store.conn(), "Over", "tick", 20).unwrap();
        assert_eq!(entries20.len(), 20);
        assert_eq!(outcome20, SymbolQualifiedOutcome::Truncated);
        assert!(outcome20.is_truncated());
        assert_eq!(work20.matches_seen, 21);
        assert_eq!(work20.entries_returned, 20);
        assert_eq!(work20.scanned_rows, 21);
        assert!(entries20
            .windows(2)
            .all(|pair| pair[0].symbol_id < pair[1].symbol_id));
        assert_eq!(entries20[0].symbol_id, 980);
        assert_eq!(entries20[19].symbol_id, 999);

        let (entries21, outcome21, work21) =
            query_symbol_name_qualified_top_k(store.conn(), "Over", "tick", 21).unwrap();
        assert_eq!(entries21.len(), 21);
        assert_eq!(outcome21, SymbolQualifiedOutcome::Complete);
        assert!(outcome21.is_complete());
        assert_eq!(work21.matches_seen, 21);
        assert_eq!(work21.scanned_rows, 21);

        let (entries1, outcome1, work1) =
            query_symbol_name_qualified_top_k(store.conn(), "Over", "tick", 1).unwrap();
        assert_eq!(entries1.len(), 1);
        assert_eq!(entries1[0].symbol_id, 980);
        assert_eq!(outcome1, SymbolQualifiedOutcome::Truncated);
        assert_eq!(work1.matches_seen, 2);
        assert_eq!(work1.scanned_rows, 2);
    }

    #[test]
    fn high_duplicate_group_work_counts_are_bounded_and_independent_of_unrelated_symbols() {
        let mut diagnostics = Vec::new();
        for unrelated_count in [10_000usize, 100_000usize] {
            let mut store = build_store(&[]);
            insert_mass_symbols(
                &mut store,
                1,
                (0..unrelated_count).map(|index| {
                    (
                        0,
                        format!("noise_{index:06}"),
                        format!("noise_key_{index:06}"),
                        Some(format!("NoiseContainer{index}")),
                    )
                }),
            );
            // High duplicate name group: 2048 same-name rows in other
            // containers plus one exact match at the end of the group.
            let base = unrelated_count as i64 + 1_000;
            insert_mass_symbols(
                &mut store,
                base,
                (0..2048).map(|index| {
                    (
                        0,
                        "hot".to_string(),
                        format!("hot-key-{index:04}"),
                        Some(format!("OtherContainer{index:04}")),
                    )
                }),
            );
            insert_mass_symbols(
                &mut store,
                base + 2048,
                std::iter::once((
                    base + 2048,
                    "hot".to_string(),
                    "hot-key-target".to_string(),
                    Some("TargetContainer".to_string()),
                )),
            );

            let (entries, outcome, work) =
                query_symbol_name_qualified_top_k(store.conn(), "TargetContainer", "hot", 20)
                    .unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].symbol_id, base + 2048);
            assert_eq!(outcome, SymbolQualifiedOutcome::Complete);
            assert_eq!(work.scanned_rows, 2049);
            assert_eq!(work.matches_seen, 1);
            assert_eq!(work.unqualified_container_rows, 0);
            assert_eq!(work.entries_returned, 1);
            assert!(work.sqlite_vm_steps > 0);
            assert!(work.scanned_rows <= MAX_SYMBOL_QUALIFIED_SCAN_ROWS);
            diagnostics.push((
                unrelated_count,
                work.scanned_rows,
                work.matches_seen,
                work.sqlite_vm_steps,
            ));
        }
        eprintln!(
            "[symbol-qualified] scale diagnostics (unrelated, scanned_rows, matches_seen, vm_steps): {diagnostics:?}"
        );
        assert_eq!(diagnostics[0].1, diagnostics[1].1);
    }

    #[test]
    fn high_duplicate_group_over_scan_budget_returns_explicit_budget_exhausted() {
        let mut store = build_store(&[]);
        insert_mass_symbols(
            &mut store,
            1,
            (0..4200).map(|index| {
                (
                    0,
                    "hot".to_string(),
                    format!("hot-key-{index:04}"),
                    Some(format!("OtherContainer{index:04}")),
                )
            }),
        );
        insert_mass_symbols(
            &mut store,
            5000,
            std::iter::once((
                5000,
                "hot".to_string(),
                "hot-key-target".to_string(),
                Some("TargetContainer".to_string()),
            )),
        );
        let (entries, outcome, work) =
            query_symbol_name_qualified_top_k(store.conn(), "TargetContainer", "hot", 20).unwrap();
        assert!(entries.is_empty());
        assert_eq!(outcome, SymbolQualifiedOutcome::BudgetExhausted);
        assert!(outcome.is_budget_exhausted());
        assert_eq!(work.scanned_rows, MAX_SYMBOL_QUALIFIED_SCAN_ROWS);
        assert_eq!(work.matches_seen, 0);
        assert_eq!(work.scan_budget, MAX_SYMBOL_QUALIFIED_SCAN_ROWS);
    }
}
