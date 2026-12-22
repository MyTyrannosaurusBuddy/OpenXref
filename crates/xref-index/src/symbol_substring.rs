//! Fixed-snapshot literal symbol-name substring Top-K query (#108).
//!
//! This module is library-only. The public entry point is the pinned
//! [`crate::search::Searcher::symbol_name_substring_top_k`] method; the
//! low-level SQLite helper stays `pub(crate)` so external callers cannot mix
//! loaded snapshot metadata or bypass the explicit snapshot pin check.
//!
//! A substring cannot be answered with a prefix range predicate and this query
//! never uses an unbounded `LIKE`: `%`/`_` must stay ordinary characters and
//! matching is case-sensitive. It instead streams one ordered SQLite cursor
//! over the existing `idx_symbols_name` index order (`name ASC, id ASC`) with
//! `LIMIT <scan_budget>`, performs the literal UTF-8 `contains` check in
//! application code, and stops immediately at K+1 observed matches, ordered
//! cursor exhaustion, or the independent hard scan budget
//! ([`MAX_SYMBOL_SUBSTRING_SCAN_ROWS`]). There is no re-seek/keyset loop, so
//! duplicate same-name rows never cause repeated index traversals outside the
//! reported `scanned_rows`. It does not change
//! [`crate::pipeline::INDEX_FORMAT`] and does not claim a no-scan large-index
//! algorithm; the single cursor scan is bounded.
//!
//! The low-level SQLite helper is crate-private; external callers must use
//! the pinned [`crate::search::Searcher::symbol_name_substring_top_k`] entry:
//!
//! ```compile_fail
//! use xref_index::symbol_substring::query_symbol_name_substring_top_k;
//! ```

use rusqlite::{params, Connection, StatementStatus};
use thiserror::Error;

/// Default K for literal symbol-name substring Top-K queries.
pub const DEFAULT_SYMBOL_SUBSTRING_LIMIT: usize = 20;
/// Hard cap for literal symbol-name substring Top-K queries.
pub const MAX_SYMBOL_SUBSTRING_LIMIT: usize = 100;
/// Maximum accepted UTF-8 byte length for a literal substring query.
pub const MAX_SYMBOL_SUBSTRING_BYTES: usize = 4096;
/// Hard maximum number of symbol rows inspected by one substring query.
///
/// This budget is independent of K and of the number of unrelated symbols in
/// the snapshot. Reaching it before seeing K+1 matches or exhausting the
/// ordered cursor yields [`SymbolSubstringOutcome::BudgetExhausted`], even
/// when no rows matched; it must never be presented as "no such symbol" or as
/// a complete result.
pub const MAX_SYMBOL_SUBSTRING_SCAN_ROWS: usize = 4096;

/// One symbol identity candidate from a fixed snapshot.
///
/// Only identity fields stored in the snapshot's `symbols` table are exposed:
/// no location/path is joined or fabricated, and candidates are not filtered
/// by whether they have a navigable location. `container` is `None` when the
/// stored value is SQL NULL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolSubstringEntry {
    pub symbol_id: i64,
    pub name: String,
    pub scheme: String,
    pub kind: String,
    pub lang: String,
    pub container: Option<String>,
}

/// Explicit terminal state of one bounded substring query.
///
/// The three states are intentionally distinct:
/// - [`Complete`](Self::Complete): the ordered cursor was exhausted; `entries`
///   contains every matching identity (at most K) and there are no more
///   matches.
/// - [`Truncated`](Self::Truncated): a (K+1)-th matching identity was
///   observed; `entries` contains the first K matches and more matches are
///   provably available.
/// - [`BudgetExhausted`](Self::BudgetExhausted): the independent scan budget
///   was reached before K+1 matches or cursor exhaustion; `entries` contains
///   at most K observed matches and whether more matches exist is unknown.
///   This is a partial result, never a "no such symbol" answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolSubstringOutcome {
    Complete,
    Truncated,
    BudgetExhausted,
}

impl SymbolSubstringOutcome {
    /// True when the ordered cursor was exhausted and no more matches exist.
    pub fn is_complete(self) -> bool {
        matches!(self, Self::Complete)
    }

    /// True when a K+1th match was observed and more matches provably exist.
    pub fn is_truncated(self) -> bool {
        matches!(self, Self::Truncated)
    }

    /// True when the fixed scan budget stopped the query; more matches are
    /// unknown and the result is partial.
    pub fn is_budget_exhausted(self) -> bool {
        matches!(self, Self::BudgetExhausted)
    }
}

/// Work counters for one bounded substring query.
///
/// `scanned_rows` counts every symbol row actually read from the ordered
/// cursor (matching and nonmatching) and is hard-capped by `scan_budget`
/// ([`MAX_SYMBOL_SUBSTRING_SCAN_ROWS`]). `matches_seen` reports matching rows
/// separately from scanned rows and includes the K+1th lookahead match when
/// `outcome == Truncated`; it equals `entries_returned` for `Complete` and
/// `BudgetExhausted`. `entries_returned` is the number of identities placed
/// in the page (at most K). `cursor_probes` is the number of bounded SQL
/// statements executed (always 1 for the single streaming cursor), and
/// `sqlite_vm_steps` is the measured SQLite `StatementStatus::VmStep` count
/// for that statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SymbolSubstringTopKWork {
    pub algorithm: &'static str,
    pub scan_budget: usize,
    pub scanned_rows: usize,
    pub matches_seen: usize,
    pub entries_returned: usize,
    pub cursor_probes: usize,
    pub sqlite_vm_steps: usize,
}

/// Result of the pinned symbol-name literal substring Top-K query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolSubstringTopKPage {
    /// Actual loaded snapshot id that answered the query.
    pub snapshot_id: String,
    /// Echoed literal UTF-8 substring query.
    pub substring: String,
    pub limit: usize,
    /// Candidates ordered by `name` UTF-8 bytes ascending, then stable
    /// `symbols.id` ascending; equal-name identities are never merged.
    pub entries: Vec<SymbolSubstringEntry>,
    /// Explicit Complete / Truncated / BudgetExhausted terminal state.
    pub outcome: SymbolSubstringOutcome,
    pub work: SymbolSubstringTopKWork,
}

const SYMBOL_SUBSTRING_ALGORITHM: &str = "sqlite_symbols_name_index_substring_cursor";

/// Single streaming ordered cursor over `idx_symbols_name`.
///
/// The existing index is only on `symbols(name)` (SQLite rowid tables order
/// equal names by rowid/id), so `ORDER BY name ASC, id ASC` is satisfied by
/// the index natural order with no temporary B-tree. `LIMIT` caps the
/// statement at the hard scan budget; Rust reads rows one by one from this
/// single cursor and stops early at K+1 matches, so no duplicate-name rows
/// are revisited by later keyset probes.
pub(crate) const SYMBOL_SUBSTRING_SCAN_SQL: &str = "\
SELECT id, name, scheme, kind, lang, container
FROM symbols
ORDER BY name ASC, id ASC
LIMIT ?1";

fn storage_error(error: rusqlite::Error) -> SymbolSubstringQueryError {
    SymbolSubstringQueryError::Storage {
        message: error.to_string(),
    }
}

fn validate_symbol_substring_limit(limit: usize) -> Result<(), SymbolSubstringQueryError> {
    if !(1..=MAX_SYMBOL_SUBSTRING_LIMIT).contains(&limit) {
        return Err(SymbolSubstringQueryError::InvalidLimit {
            limit,
            max: MAX_SYMBOL_SUBSTRING_LIMIT,
        });
    }
    Ok(())
}

/// Literal substring validation: non-empty, <= 4096 UTF-8 bytes, no NUL. There
/// is no trimming, case folding or Unicode normalization, and `%`, `_`, `+`,
/// `*` are ordinary characters (matching uses literal `str::contains`).
fn validate_symbol_substring(substring: &str) -> Result<(), SymbolSubstringQueryError> {
    if substring.is_empty() {
        return Err(SymbolSubstringQueryError::InvalidSubstring {
            message: "symbol name substring must not be empty".to_string(),
        });
    }
    if substring.len() > MAX_SYMBOL_SUBSTRING_BYTES {
        return Err(SymbolSubstringQueryError::InvalidSubstring {
            message: format!("symbol name substring exceeds {MAX_SYMBOL_SUBSTRING_BYTES} bytes"),
        });
    }
    if substring.contains('\0') {
        return Err(SymbolSubstringQueryError::InvalidSubstring {
            message: "symbol name substring must not contain NUL".to_string(),
        });
    }
    Ok(())
}

/// Typed errors for the library symbol-name literal substring Top-K query.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SymbolSubstringQueryError {
    #[error(
        "symbol substring query snapshot pin {requested:?} does not match loaded snapshot {loaded:?}"
    )]
    SnapshotMismatch { requested: String, loaded: String },
    #[error("symbol substring limit {limit} must be between 1 and {max}")]
    InvalidLimit { limit: usize, max: usize },
    #[error("invalid symbol name substring: {message}")]
    InvalidSubstring { message: String },
    #[error("symbol substring query storage error: {message}")]
    Storage { message: String },
}

/// Crate-internal bounded single-cursor traversal used by the pinned public
/// `Searcher` entry and module work-count tests.
///
/// Validation order is limit then substring (the public Searcher checks the
/// explicit pin first). The returned entries are in `(name bytes asc, id
/// asc)` order with same-name identities preserved. The hard scan cap is
/// checked independently of SQLite row parsing/push success, and the single
/// streaming cursor stops immediately at the K+1th matching row.
pub(crate) fn query_symbol_name_substring_top_k(
    conn: &Connection,
    substring: &str,
    limit: usize,
) -> Result<
    (
        Vec<SymbolSubstringEntry>,
        SymbolSubstringOutcome,
        SymbolSubstringTopKWork,
    ),
    SymbolSubstringQueryError,
> {
    validate_symbol_substring_limit(limit)?;
    validate_symbol_substring(substring)?;

    let mut entries = Vec::with_capacity(limit);
    let mut scanned_rows = 0usize;
    let mut matches_seen = 0usize;
    let mut truncated = false;
    let mut budget_exhausted = false;

    let mut stmt = conn
        .prepare(SYMBOL_SUBSTRING_SCAN_SQL)
        .map_err(storage_error)?;
    let sqlite_vm_steps;
    {
        let mut rows = stmt
            .query(params![MAX_SYMBOL_SUBSTRING_SCAN_ROWS as i64])
            .map_err(storage_error)?;
        loop {
            // Independent hard row budget: never fetch another row once the
            // fixed scan budget has been consumed.
            if scanned_rows >= MAX_SYMBOL_SUBSTRING_SCAN_ROWS {
                budget_exhausted = true;
                break;
            }
            let Some(row) = rows.next().map_err(storage_error)? else {
                break;
            };
            scanned_rows += 1;
            let symbol_id: i64 = row.get(0).map_err(storage_error)?;
            let name: String = row.get(1).map_err(storage_error)?;
            let scheme: String = row.get(2).map_err(storage_error)?;
            let kind: String = row.get(3).map_err(storage_error)?;
            let lang: String = row.get(4).map_err(storage_error)?;
            let container: Option<String> = row.get(5).map_err(storage_error)?;
            if name.contains(substring) {
                matches_seen += 1;
                if entries.len() == limit {
                    // K+1th matching row: lookahead proves more exist; stop
                    // streaming immediately without reading the rest.
                    truncated = true;
                    break;
                }
                entries.push(SymbolSubstringEntry {
                    symbol_id,
                    name,
                    scheme,
                    kind,
                    lang,
                    container,
                });
            }
        }
    }
    sqlite_vm_steps = stmt.get_status(StatementStatus::VmStep).max(0) as usize;

    let outcome = if truncated {
        SymbolSubstringOutcome::Truncated
    } else if budget_exhausted {
        SymbolSubstringOutcome::BudgetExhausted
    } else {
        SymbolSubstringOutcome::Complete
    };
    let work = SymbolSubstringTopKWork {
        algorithm: SYMBOL_SUBSTRING_ALGORITHM,
        scan_budget: MAX_SYMBOL_SUBSTRING_SCAN_ROWS,
        scanned_rows,
        matches_seen,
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
        let path = dir.keep().join("symbol-substring-test.sqlite");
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
        names: impl Iterator<Item = (i64, String, String)>,
    ) {
        let conn = store.conn();
        conn.execute_batch("BEGIN").unwrap();
        let mut stmt = conn
            .prepare(
                "INSERT INTO symbols(id, scheme, key, raw_symbol, lang, name, kind, container, origin, confidence)
                 VALUES(?1, 'l1', ?2, NULL, 'c', ?3, 'function', NULL, 'l1', 'exact')",
            )
            .unwrap();
        let mut next_id = start_id;
        for (id_override, name, key) in names {
            let id = if id_override > 0 {
                id_override
            } else {
                next_id
            };
            next_id = next_id.max(id + 1);
            stmt.execute(params![id, key, name]).unwrap();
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
    fn validation_rejects_empty_nul_overlong_and_out_of_range_limits() {
        let store = build_store(&[(1, "l1", "k1", "c", "alpha", "function", None)]);
        for (limit, expected) in [
            (0usize, 0usize),
            (
                MAX_SYMBOL_SUBSTRING_LIMIT + 1,
                MAX_SYMBOL_SUBSTRING_LIMIT + 1,
            ),
        ] {
            match query_symbol_name_substring_top_k(store.conn(), "lph", limit) {
                Err(SymbolSubstringQueryError::InvalidLimit { limit: got, max }) => {
                    assert_eq!(got, expected);
                    assert_eq!(max, MAX_SYMBOL_SUBSTRING_LIMIT);
                }
                other => panic!("expected InvalidLimit for {limit}, got {other:?}"),
            }
        }
        for bad in ["", "alpha\0beta"] {
            assert!(matches!(
                query_symbol_name_substring_top_k(store.conn(), bad, 20),
                Err(SymbolSubstringQueryError::InvalidSubstring { .. })
            ));
        }
        assert!(matches!(
            query_symbol_name_substring_top_k(
                store.conn(),
                &"x".repeat(MAX_SYMBOL_SUBSTRING_BYTES + 1),
                20,
            ),
            Err(SymbolSubstringQueryError::InvalidSubstring { .. })
        ));
        // Validation order: limit before substring.
        assert!(matches!(
            query_symbol_name_substring_top_k(store.conn(), "", 0),
            Err(SymbolSubstringQueryError::InvalidLimit { .. })
        ));
        // Exact 4096-byte boundary is valid (no matches).
        let boundary = query_symbol_name_substring_top_k(
            store.conn(),
            &"x".repeat(MAX_SYMBOL_SUBSTRING_BYTES),
            20,
        )
        .unwrap();
        assert!(boundary.0.is_empty());
        assert_eq!(boundary.1, SymbolSubstringOutcome::Complete);
        assert_eq!(boundary.2.scanned_rows, 1);
        assert_eq!(boundary.2.matches_seen, 0);
        assert_eq!(boundary.2.cursor_probes, 1);
        assert_eq!(boundary.2.scan_budget, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
    }

    #[test]
    fn query_plan_uses_single_symbols_name_index_cursor_without_temp_sort() {
        let store = build_store(&[
            (1, "l1", "k1", "c", "alpha", "function", None),
            (2, "scip", "k2", "c", "alphabet", "function", Some("ns")),
        ]);
        let plan = plan_details(
            store.conn(),
            SYMBOL_SUBSTRING_SCAN_SQL,
            &[&(MAX_SYMBOL_SUBSTRING_SCAN_ROWS as i64)],
        );
        eprintln!("[symbol-substring] single cursor plan: {plan}");
        assert!(
            plan.contains("idx_symbols_name"),
            "single bounded cursor must use symbols(name) index: {plan}"
        );
        assert!(
            !plan.to_ascii_uppercase().contains("TEMP B-TREE"),
            "single cursor must not sort in a temp B-tree: {plan}"
        );
    }

    #[test]
    fn budget_boundary_is_explicit_partial_not_complete_or_empty() {
        // Exactly the scan budget rows, no matches: reaching the budget
        // without observing cursor exhaustion is an explicit partial state.
        let mut full_budget = build_store(&[]);
        insert_mass_symbols(
            &mut full_budget,
            1,
            (0..MAX_SYMBOL_SUBSTRING_SCAN_ROWS).map(|index| {
                (
                    0,
                    format!("noise_{index:06}"),
                    format!("budget_key_{index:06}"),
                )
            }),
        );
        let (entries, outcome, work) = query_symbol_name_substring_top_k(
            full_budget.conn(),
            "needle",
            DEFAULT_SYMBOL_SUBSTRING_LIMIT,
        )
        .unwrap();
        assert!(entries.is_empty());
        assert_eq!(outcome, SymbolSubstringOutcome::BudgetExhausted);
        assert_eq!(work.scanned_rows, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
        assert_eq!(work.matches_seen, 0);
        assert_eq!(work.entries_returned, 0);
        assert_eq!(work.cursor_probes, 1);
        assert!(work.sqlite_vm_steps > 0);
        assert!(!outcome.is_complete());
        assert!(!outcome.is_truncated());
        assert!(outcome.is_budget_exhausted());

        // One fewer row shows cursor exhaustion => Complete (no more matches).
        let mut under_budget = build_store(&[]);
        insert_mass_symbols(
            &mut under_budget,
            1,
            (0..MAX_SYMBOL_SUBSTRING_SCAN_ROWS - 1).map(|index| {
                (
                    0,
                    format!("noise_{index:06}"),
                    format!("under_key_{index:06}"),
                )
            }),
        );
        let (entries, outcome, work) = query_symbol_name_substring_top_k(
            under_budget.conn(),
            "needle",
            DEFAULT_SYMBOL_SUBSTRING_LIMIT,
        )
        .unwrap();
        assert!(entries.is_empty());
        assert_eq!(outcome, SymbolSubstringOutcome::Complete);
        assert_eq!(work.scanned_rows, MAX_SYMBOL_SUBSTRING_SCAN_ROWS - 1);
        assert_eq!(work.matches_seen, 0);
        assert_eq!(work.entries_returned, 0);
        assert_eq!(work.cursor_probes, 1);

        // One match inside the budget but fewer than K+1 and reached budget:
        // found match is kept, and the result is still explicit partial.
        let mut sparse = build_store(&[]);
        insert_mass_symbols(
            &mut sparse,
            1,
            (0..MAX_SYMBOL_SUBSTRING_SCAN_ROWS).map(|index| {
                (
                    0,
                    if index == 5 {
                        "noise_needle_middle".to_string()
                    } else {
                        format!("noise_{index:06}")
                    },
                    format!("sparse_key_{index:06}"),
                )
            }),
        );
        let (entries, outcome, work) = query_symbol_name_substring_top_k(
            sparse.conn(),
            "needle",
            DEFAULT_SYMBOL_SUBSTRING_LIMIT,
        )
        .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "noise_needle_middle");
        assert_eq!(outcome, SymbolSubstringOutcome::BudgetExhausted);
        assert_eq!(work.scanned_rows, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
        assert_eq!(work.matches_seen, 1);
        assert_eq!(work.entries_returned, 1);
    }

    #[test]
    fn single_cursor_preserves_same_name_duplicates_across_budget_and_complete_scan() {
        let mut rows = Vec::with_capacity(555);
        for index in 0..255i64 {
            rows.push((
                1 + index,
                format!("a_noise_{index:03}"),
                format!("a_key_{index:03}"),
            ));
        }
        for index in 0..300i64 {
            rows.push((
                1000 + index,
                "b_dup".to_string(),
                format!("b_key_{index:03}"),
            ));
        }
        let mut store = build_store(&[]);
        insert_mass_symbols(&mut store, 1, rows.into_iter());

        let (entries, outcome, work) =
            query_symbol_name_substring_top_k(store.conn(), "b_dup", 20).unwrap();
        assert_eq!(entries.len(), 20);
        assert_eq!(outcome, SymbolSubstringOutcome::Truncated);
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.symbol_id)
                .collect::<Vec<_>>(),
            (1000..1020).collect::<Vec<_>>()
        );
        assert_eq!(work.matches_seen, 21);
        assert_eq!(work.scanned_rows, 255 + 21);
        assert_eq!(work.entries_returned, 20);
        assert_eq!(work.cursor_probes, 1);

        let (entries, outcome, work) =
            query_symbol_name_substring_top_k(store.conn(), "b_dup", 100).unwrap();
        assert_eq!(entries.len(), 100);
        assert_eq!(outcome, SymbolSubstringOutcome::Truncated);
        assert_eq!(entries[0].symbol_id, 1000);
        assert_eq!(entries[99].symbol_id, 1099);
        assert_eq!(work.matches_seen, 101);
        assert_eq!(work.scanned_rows, 255 + 101);
        assert_eq!(work.cursor_probes, 1);

        let (entries, outcome, work) =
            query_symbol_name_substring_top_k(store.conn(), "zzz", 20).unwrap();
        assert!(entries.is_empty());
        assert_eq!(outcome, SymbolSubstringOutcome::Complete);
        assert_eq!(work.matches_seen, 0);
        assert_eq!(work.scanned_rows, 555);
        assert_eq!(work.entries_returned, 0);
        assert_eq!(work.cursor_probes, 1);
        assert!(work.sqlite_vm_steps > 0);
    }

    #[test]
    fn large_same_name_group_and_distinct_distribution_share_single_cursor_budget_work() {
        // Distinct names, 5,000 rows, no match: reach the fixed scan budget.
        let mut distinct = build_store(&[]);
        insert_mass_symbols(
            &mut distinct,
            1,
            (0..5000i64).map(|index| {
                (
                    0,
                    format!("noise_{index:06}"),
                    format!("distinct_key_{index:06}"),
                )
            }),
        );
        let (entries, distinct_outcome, distinct_work) =
            query_symbol_name_substring_top_k(distinct.conn(), "needle", 20).unwrap();
        assert!(entries.is_empty());
        assert_eq!(distinct_outcome, SymbolSubstringOutcome::BudgetExhausted);
        assert_eq!(distinct_work.scanned_rows, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
        assert_eq!(distinct_work.matches_seen, 0);
        assert_eq!(distinct_work.entries_returned, 0);
        assert_eq!(distinct_work.cursor_probes, 1);
        assert!(distinct_work.sqlite_vm_steps > 0);

        // One large same-name group with distinct ids: the single streaming
        // cursor must visit exactly the same number of index entries and VM
        // steps as the all-distinct distribution (no hidden repeated seeks
        // over already-read ids of the same name).
        let mut same = build_store(&[]);
        insert_mass_symbols(
            &mut same,
            1,
            (0..5000i64).map(|index| (0, "same_name".to_string(), format!("same_key_{index:06}"))),
        );
        let (entries, same_outcome, same_work) =
            query_symbol_name_substring_top_k(same.conn(), "needle", 20).unwrap();
        assert!(entries.is_empty());
        assert_eq!(same_outcome, SymbolSubstringOutcome::BudgetExhausted);
        assert_eq!(same_work.scanned_rows, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
        assert_eq!(same_work.matches_seen, 0);
        assert_eq!(same_work.entries_returned, 0);
        assert_eq!(same_work.cursor_probes, 1);
        assert_eq!(
            same_work.scanned_rows, distinct_work.scanned_rows,
            "same-name group must not add hidden scanned rows"
        );
        assert_eq!(
            same_work.sqlite_vm_steps, distinct_work.sqlite_vm_steps,
            "same-name group must not cause repeated index traversal: distinct={} same={}",
            distinct_work.sqlite_vm_steps, same_work.sqlite_vm_steps
        );
        assert!(
            distinct_work.sqlite_vm_steps < 50_000,
            "single-cursor 4096-row budget VM steps must stay bounded: {}",
            distinct_work.sqlite_vm_steps
        );
        assert!(
            same_work.sqlite_vm_steps < 50_000,
            "same-name group 4096-row budget VM steps must stay bounded: {}",
            same_work.sqlite_vm_steps
        );

        // Same-name group followed by matching rows around the budget edge:
        // rows 1..=4091 are same_prefix, rows 4092..=4097 are z_needle_*.
        let mut boundary = build_store(&[]);
        let mut rows = Vec::with_capacity(4097);
        for index in 0..4091i64 {
            rows.push((
                1 + index,
                "same_prefix".to_string(),
                format!("same_prefix_key_{index:04}"),
            ));
        }
        for index in 0..6i64 {
            rows.push((
                5000 + index,
                format!("z_needle_{index}"),
                format!("needle_key_{index}"),
            ));
        }
        insert_mass_symbols(&mut boundary, 1, rows.into_iter());

        // limit=4: the K+1th (=5th) match is the last budget row (row 4096);
        // Truncated takes priority and stops immediately at the budget edge.
        let (entries, outcome, work) =
            query_symbol_name_substring_top_k(boundary.conn(), "needle", 4).unwrap();
        assert_eq!(outcome, SymbolSubstringOutcome::Truncated);
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.symbol_id)
                .collect::<Vec<_>>(),
            (5000..5004).collect::<Vec<_>>()
        );
        assert_eq!(work.matches_seen, 5);
        assert_eq!(work.entries_returned, 4);
        assert_eq!(work.scanned_rows, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
        assert_eq!(work.cursor_probes, 1);
        assert_eq!(
            work.sqlite_vm_steps, distinct_work.sqlite_vm_steps,
            "boundary truncated scan must read the same 4096 cursor rows"
        );

        // limit=5: five matches fit through row 4096, while the 6th lookahead
        // match is row 4097 outside the budget; more matches are unknown, so
        // the result is explicit BudgetExhausted (not Complete/Truncated/empty).
        let (entries, outcome, work) =
            query_symbol_name_substring_top_k(boundary.conn(), "needle", 5).unwrap();
        assert_eq!(outcome, SymbolSubstringOutcome::BudgetExhausted);
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.symbol_id)
                .collect::<Vec<_>>(),
            (5000..5005).collect::<Vec<_>>()
        );
        assert_eq!(work.matches_seen, 5);
        assert_eq!(work.entries_returned, 5);
        assert_eq!(work.scanned_rows, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
        assert_eq!(work.cursor_probes, 1);
        assert_eq!(
            work.sqlite_vm_steps, distinct_work.sqlite_vm_steps,
            "budget boundary scan must read exactly the same 4096 cursor rows"
        );
    }

    #[test]
    fn ten_k_to_hundred_k_sparse_and_no_hit_scans_stay_fixed_and_bounded() {
        let mut measurements = Vec::new();
        for count in [10_000usize, 100_000usize] {
            let mut rows = Vec::with_capacity(count + 26);
            // Lexicographically first sparse match; budget still runs out
            // because fewer than K+1 matches are found.
            rows.push((0, "a_sparse_one".to_string(), "sparse_key".to_string()));
            for index in 0..count {
                rows.push((
                    0,
                    format!("noise_{index:06}"),
                    format!("noise_key_{index:06}"),
                ));
            }
            // Lexicographically last 25 targets: outside the scan budget, so
            // the query must report explicit BudgetExhausted, not empty.
            for index in 0..25 {
                rows.push((
                    0,
                    format!("zz_target_{index:02}"),
                    format!("target_key_{index:02}"),
                ));
            }
            let mut store = build_store(&[]);
            insert_mass_symbols(&mut store, 1, rows.into_iter());

            let (empty_entries, no_hit_outcome, no_hit_work) = query_symbol_name_substring_top_k(
                store.conn(),
                "target",
                DEFAULT_SYMBOL_SUBSTRING_LIMIT,
            )
            .unwrap();
            assert!(empty_entries.is_empty());
            assert_eq!(no_hit_outcome, SymbolSubstringOutcome::BudgetExhausted);
            assert_eq!(no_hit_work.scanned_rows, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
            assert_eq!(no_hit_work.matches_seen, 0);
            assert_eq!(no_hit_work.entries_returned, 0);
            assert_eq!(no_hit_work.cursor_probes, 1);

            let (sparse_entries, sparse_outcome, sparse_work) = query_symbol_name_substring_top_k(
                store.conn(),
                "sparse",
                DEFAULT_SYMBOL_SUBSTRING_LIMIT,
            )
            .unwrap();
            assert_eq!(sparse_entries.len(), 1);
            assert_eq!(sparse_entries[0].name, "a_sparse_one");
            assert_eq!(sparse_outcome, SymbolSubstringOutcome::BudgetExhausted);
            assert_eq!(sparse_work.scanned_rows, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
            assert_eq!(sparse_work.matches_seen, 1);
            assert_eq!(sparse_work.entries_returned, 1);

            // Dense prefix of matching names stops at K+1 rows in one probe.
            let (dense_entries, dense_outcome, dense_work) = query_symbol_name_substring_top_k(
                store.conn(),
                "noise_000",
                DEFAULT_SYMBOL_SUBSTRING_LIMIT,
            )
            .unwrap();
            assert_eq!(dense_entries.len(), 20);
            assert_eq!(dense_outcome, SymbolSubstringOutcome::Truncated);
            // `a_sparse_one` sorts before noise_* and is one nonmatching row
            // scanned before the K+1 matching rows stop the cursor.
            assert_eq!(dense_work.scanned_rows, 22);
            assert_eq!(dense_work.matches_seen, 21);
            assert_eq!(dense_work.entries_returned, 20);
            assert_eq!(dense_work.cursor_probes, 1);

            eprintln!(
                "[symbol-substring] rows={count} no_hit_outcome={no_hit_outcome:?} scanned={} probes={} steps={} sparse_steps={} dense_scanned={} dense_steps={}",
                no_hit_work.scanned_rows,
                no_hit_work.cursor_probes,
                no_hit_work.sqlite_vm_steps,
                sparse_work.sqlite_vm_steps,
                dense_work.scanned_rows,
                dense_work.sqlite_vm_steps,
            );
            measurements.push((
                count,
                no_hit_work.scanned_rows,
                no_hit_work.cursor_probes,
                no_hit_work.sqlite_vm_steps,
                sparse_work.sqlite_vm_steps,
                dense_work.scanned_rows,
                dense_work.sqlite_vm_steps,
            ));
        }
        let (
            small_count,
            small_scanned,
            small_probes,
            small_steps,
            small_sparse,
            small_dense_scanned,
            small_dense_steps,
        ) = measurements[0];
        let (
            large_count,
            large_scanned,
            large_probes,
            large_steps,
            large_sparse,
            large_dense_scanned,
            large_dense_steps,
        ) = measurements[1];
        assert_eq!((small_count, large_count), (10_000, 100_000));
        assert_eq!(small_scanned, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
        assert_eq!(large_scanned, MAX_SYMBOL_SUBSTRING_SCAN_ROWS);
        assert_eq!(small_probes, large_probes);
        assert_eq!(small_dense_scanned, 22);
        assert_eq!(large_dense_scanned, 22);
        assert!(
            large_steps <= small_steps + 500,
            "10k->100k sparse/no-hit VM steps must stay bounded: {small_steps} -> {large_steps}"
        );
        assert!(
            large_steps < 50_000,
            "single-cursor 4096-row budget VM steps must stay bounded: {large_steps}"
        );
        assert!(
            large_sparse < 50_000,
            "single-cursor sparse budget VM steps must stay bounded: {large_sparse}"
        );
        assert!(
            large_sparse <= small_sparse + 500,
            "10k->100k sparse VM steps must stay bounded: {small_sparse} -> {large_sparse}"
        );
        assert!(
            large_dense_steps <= small_dense_steps + 200,
            "10k->100k dense K+1 VM steps must stay bounded: {small_dense_steps} -> {large_dense_steps}"
        );
        assert!(
            large_dense_steps < 2_000,
            "dense K+1 early-stop VM steps must stay bounded: {large_dense_steps}"
        );
    }
}
