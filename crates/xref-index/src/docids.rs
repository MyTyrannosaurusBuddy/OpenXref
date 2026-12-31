//! Persistent `path -> doc_id` allocator for one index lineage.
//!
//! Invariants:
//! - Monotonic: a new id is always `next_id`, and `next_id` only grows.
//! - Idempotent per path: re-allocating a known path returns its old id.
//! - No reuse: mappings are never deleted, so a removed path keeps its id if
//!   it comes back (a newer generation replaces the old postings/tombstones).
//! - Committed-but-unpublished ids are holes and are never reused; ids from
//!   a rolled-back transaction were never allocated and may be reused.
//!
//! SQLite provides the transactionality: allocation happens inside
//! `BEGIN IMMEDIATE`, so concurrent allocators serialize and a crash leaves
//! either the whole allocation or nothing.

use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use thiserror::Error;

const WAL_SWITCH_MAX_ATTEMPTS: u32 = 10;
const WAL_SWITCH_BACKOFF_BASE_MS: u64 = 5;
const WAL_SWITCH_BACKOFF_CAP_MS: u64 = 160;

#[derive(Debug, Error)]
pub enum DocIdOpenError {
    #[error("create doc id store directory {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("open doc id store in {path}: {source}")]
    Sqlite {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
    #[error("read SQLite journal_mode for {path}: {source}")]
    JournalModeRead {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
    #[error(
        "read SQLite journal_mode for {path} failed after {attempts} busy attempts: {last_error}"
    )]
    JournalModeReadBusy {
        path: PathBuf,
        attempts: u32,
        last_error: String,
    },
    #[error("SQLite journal_mode for {path} remained {mode:?} after WAL switch")]
    JournalModeNotWal { path: PathBuf, mode: String },
    #[error("SQLite journal_mode=WAL for {path} failed after {attempts} attempts: {last_error}")]
    JournalModeSwitch {
        path: PathBuf,
        attempts: u32,
        last_error: String,
    },
}

fn sqlite_busy(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(inner, _)
            if matches!(
                inner.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            )
    )
}

fn wal_retry_delay(attempt: u32) -> Duration {
    let delay = WAL_SWITCH_BACKOFF_BASE_MS
        .saturating_mul(1u64 << attempt.min(5))
        .min(WAL_SWITCH_BACKOFF_CAP_MS);
    Duration::from_millis(delay)
}

fn read_journal_mode_with_retry(
    conn: &Connection,
    path: &Path,
) -> std::result::Result<String, DocIdOpenError> {
    let mut last_error = String::new();
    for attempt in 0..WAL_SWITCH_MAX_ATTEMPTS {
        match conn.query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0)) {
            Ok(mode) => return Ok(mode),
            Err(source) if sqlite_busy(&source) => {
                last_error = source.to_string();
            }
            Err(source) => {
                return Err(DocIdOpenError::JournalModeRead {
                    path: path.to_path_buf(),
                    source,
                });
            }
        }
        if attempt + 1 < WAL_SWITCH_MAX_ATTEMPTS {
            thread::sleep(wal_retry_delay(attempt));
        }
    }
    Err(DocIdOpenError::JournalModeReadBusy {
        path: path.to_path_buf(),
        attempts: WAL_SWITCH_MAX_ATTEMPTS,
        last_error,
    })
}

fn ensure_wal_journal_mode(
    conn: &Connection,
    path: &Path,
) -> std::result::Result<(), DocIdOpenError> {
    let current = read_journal_mode_with_retry(conn, path)?;
    if current.eq_ignore_ascii_case("wal") {
        return Ok(());
    }

    let mut last_error = String::new();
    for attempt in 0..WAL_SWITCH_MAX_ATTEMPTS {
        match conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get::<_, String>(0)) {
            Ok(mode) if mode.eq_ignore_ascii_case("wal") => return Ok(()),
            Ok(mode) => {
                return Err(DocIdOpenError::JournalModeNotWal {
                    path: path.to_path_buf(),
                    mode,
                });
            }
            Err(source) if sqlite_busy(&source) => {
                last_error = source.to_string();
            }
            Err(source) => {
                return Err(DocIdOpenError::Sqlite {
                    path: path.to_path_buf(),
                    source,
                });
            }
        }
        if attempt + 1 < WAL_SWITCH_MAX_ATTEMPTS {
            thread::sleep(wal_retry_delay(attempt));
        }
    }
    Err(DocIdOpenError::JournalModeSwitch {
        path: path.to_path_buf(),
        attempts: WAL_SWITCH_MAX_ATTEMPTS,
        last_error,
    })
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS docids (
  path   TEXT PRIMARY KEY,
  doc_id INTEGER NOT NULL UNIQUE
);
CREATE TABLE IF NOT EXISTS meta (
  key   TEXT PRIMARY KEY,
  value INTEGER NOT NULL
);
INSERT OR IGNORE INTO meta(key, value) VALUES ('next_id', 0);
"#;

pub struct DocIdAllocator {
    conn: Connection,
}

impl DocIdAllocator {
    /// Open (or create) the allocator database under an index root.
    ///
    /// Concurrent opens of the same directory are safe: an already-WAL
    /// database skips the journal-mode switch, and an in-progress switch is
    /// retried a bounded number of times on SQLITE_BUSY before returning a
    /// typed `DocIdOpenError::JournalModeSwitch` (never panicking).
    pub fn open(index_root: &Path) -> std::result::Result<Self, DocIdOpenError> {
        std::fs::create_dir_all(index_root).map_err(|source| DocIdOpenError::Io {
            path: index_root.to_path_buf(),
            source,
        })?;
        let db_path = index_root.join("docids.sqlite");
        let conn = Connection::open(&db_path).map_err(|source| DocIdOpenError::Sqlite {
            path: db_path.clone(),
            source,
        })?;
        conn.execute_batch(
            "PRAGMA busy_timeout=5000;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;",
        )
        .map_err(|source| DocIdOpenError::Sqlite {
            path: db_path.clone(),
            source,
        })?;
        ensure_wal_journal_mode(&conn, &db_path)?;
        conn.execute_batch(SCHEMA)
            .map_err(|source| DocIdOpenError::Sqlite {
                path: db_path,
                source,
            })?;
        Ok(Self { conn })
    }

    /// Allocate (or return) the stable id for `path`.
    ///
    /// Paths are normalized to the index's relative form; absolute paths and
    /// paths escaping the root are rejected.
    pub fn allocate(&mut self, path: &str) -> Result<u32> {
        let path = normalize(path)?;
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let r = (|| -> Result<u32> {
            if let Some(id) = self
                .conn
                .query_row(
                    "SELECT doc_id FROM docids WHERE path=?1",
                    params![path],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?
            {
                return Ok(id as u32);
            }
            let next: i64 =
                self.conn
                    .query_row("SELECT value FROM meta WHERE key='next_id'", [], |r| {
                        r.get(0)
                    })?;
            // IndexBuilder::doc_count() is `max_doc + 1` in u32, so
            // u32::MAX itself cannot be assigned without overflowing it.
            anyhow::ensure!(next < u32::MAX as i64, "doc id exhausted");
            let id = next as u32;
            self.conn.execute(
                "INSERT INTO docids(path, doc_id) VALUES(?1, ?2)",
                params![path, next],
            )?;
            self.conn
                .execute("UPDATE meta SET value=value+1 WHERE key='next_id'", [])?;
            Ok(id)
        })();
        match r {
            Ok(id) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(id)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    /// Existing id for a path, without allocating.
    pub fn get(&self, path: &str) -> Result<Option<u32>> {
        let path = normalize(path)?;
        Ok(self
            .conn
            .query_row(
                "SELECT doc_id FROM docids WHERE path=?1",
                params![path],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .map(|v| v as u32))
    }

    /// Number of allocated ids (including holes from unpublished generations).
    /// u64 so an exhausted u32 space does not wrap.
    pub fn allocated(&self) -> Result<u64> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key='next_id'", [], |r| {
                r.get::<_, i64>(0)
            })? as u64)
    }
}

/// Canonical relative path for the allocator.
fn normalize(path: &str) -> Result<String> {
    anyhow::ensure!(
        !path.starts_with('/') && !path.starts_with('\\') && !path.contains(':'),
        "absolute path not allowed: {path}"
    );
    xref_core::path::clean_rel_path(path).with_context(|| format!("invalid path: {path}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_stable_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let first = {
            let mut a = DocIdAllocator::open(dir.path()).unwrap();
            let id = a.allocate("src/a.c").unwrap();
            a.allocate("src/b.c").unwrap();
            id
        };
        let mut a = DocIdAllocator::open(dir.path()).unwrap();
        assert_eq!(a.allocate("src/a.c").unwrap(), first);
        assert_eq!(a.get("src/a.c").unwrap(), Some(first));
    }

    #[test]
    fn rename_gets_a_new_id_and_revert_keeps_old_ids() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = DocIdAllocator::open(dir.path()).unwrap();
        let orig = a.allocate("src/a.c").unwrap();
        let renamed = a.allocate("src/renamed.c").unwrap();
        assert_ne!(orig, renamed);
        // Renaming back re-uses the original id (mappings are never deleted).
        assert_eq!(a.allocate("src/a.c").unwrap(), orig);
    }

    #[test]
    fn delete_then_readd_keeps_the_id() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = DocIdAllocator::open(dir.path()).unwrap();
        let id = a.allocate("src/gone.c").unwrap();
        // The file disappears from the tree, but the mapping is retained.
        assert_eq!(a.allocate("src/gone.c").unwrap(), id);
    }

    #[test]
    fn concurrent_open_on_fresh_directory_is_panic_free_and_succeeds() {
        for round in 0..10 {
            let dir = tempfile::tempdir().unwrap();
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
            let handles: Vec<_> = (0..8)
                .map(|t| {
                    let path = dir.path().to_path_buf();
                    let barrier = std::sync::Arc::clone(&barrier);
                    std::thread::spawn(move || {
                        barrier.wait();
                        let outcome =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                DocIdAllocator::open(&path).map(|_| ())
                            }));
                        assert!(
                            outcome.is_ok(),
                            "round {round} thread {t}: DocIdAllocator::open panicked"
                        );
                        let open_result = outcome.unwrap();
                        assert!(
                            open_result.is_ok(),
                            "round {round} thread {t}: open returned typed error: {:?}",
                            open_result.err()
                        );
                    })
                })
                .collect();
            for handle in handles {
                handle.join().unwrap();
            }
        }
    }

    #[test]
    fn ids_are_unique_under_concurrency() {
        let dir = tempfile::tempdir().unwrap();
        // Prime the db so all threads open an existing file.
        DocIdAllocator::open(dir.path()).unwrap();
        // Repeat to exercise lock contention beyond a single lucky run;
        // busy_timeout bounds waiting.
        for round in 0..3 {
            let handles: Vec<_> = (0..8)
                .map(|t| {
                    let dir = dir.path().to_path_buf();
                    std::thread::spawn(move || {
                        let mut a = DocIdAllocator::open(&dir).unwrap();
                        (0..25)
                            .map(|i| a.allocate(&format!("f{round}_{t}_{i}.c")).unwrap())
                            .collect::<Vec<u32>>()
                    })
                })
                .collect();
            let mut all: Vec<u32> = handles
                .into_iter()
                .flat_map(|h| h.join().unwrap())
                .collect();
            all.sort_unstable();
            let n = all.len();
            all.dedup();
            assert_eq!(all.len(), n, "doc ids must be unique (round {round})");
        }
    }

    #[test]
    fn same_path_concurrently_gets_one_id() {
        let dir = tempfile::tempdir().unwrap();
        DocIdAllocator::open(dir.path()).unwrap();
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let dir = dir.path().to_path_buf();
                std::thread::spawn(move || {
                    let mut a = DocIdAllocator::open(&dir).unwrap();
                    a.allocate("shared/path.c").unwrap()
                })
            })
            .collect();
        let ids: std::collections::HashSet<u32> =
            handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(ids.len(), 1);
    }

    #[test]
    fn committed_ids_are_never_reused() {
        let dir = tempfile::tempdir().unwrap();
        let first = {
            let mut a = DocIdAllocator::open(dir.path()).unwrap();
            // Allocated but the generation was never published: a hole.
            a.allocate("unpublished.c").unwrap()
        };
        let mut a = DocIdAllocator::open(dir.path()).unwrap();
        let next = a.allocate("other.c").unwrap();
        assert!(next > first, "committed ids must never be reused");
        assert_eq!(a.allocated().unwrap(), 2);
    }

    #[test]
    fn id_space_exhaustion_is_explicit() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = DocIdAllocator::open(dir.path()).unwrap();
        a.conn
            .execute(
                "UPDATE meta SET value=?1 WHERE key='next_id'",
                params![u32::MAX as i64 - 1],
            )
            .unwrap();
        // The last usable id is u32::MAX - 1: IndexBuilder::doc_count() is
        // max_doc + 1 in u32 and would overflow on u32::MAX.
        assert_eq!(a.allocate("last.c").unwrap(), u32::MAX - 1);
        let err = a.allocate("beyond.c").unwrap_err().to_string();
        assert!(err.contains("exhausted"), "unexpected error: {err}");
        // No wraparound: the exhausted id is not handed out again.
        assert_eq!(a.allocate("last.c").unwrap(), u32::MAX - 1);
        assert_eq!(a.allocated().unwrap(), u32::MAX as u64);
    }

    #[test]
    fn paths_are_normalized_and_absolute_paths_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = DocIdAllocator::open(dir.path()).unwrap();
        let b = a.allocate("src/b.c").unwrap();
        assert_eq!(a.allocate("src/./x/../b.c").unwrap(), b);
        assert!(a.allocate("/etc/passwd").is_err());
        assert!(a.allocate("C:/Windows").is_err());
        assert!(a.allocate("../outside").is_err());
    }

    #[test]
    fn rolled_back_ids_may_be_reused() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = DocIdAllocator::open(dir.path()).unwrap();
        a.conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        a.conn
            .execute("INSERT INTO docids(path, doc_id) VALUES('tmp.c', 0)", [])
            .unwrap();
        a.conn.execute_batch("ROLLBACK").unwrap();
        // Never allocated: the id is free again.
        assert_eq!(a.allocate("real.c").unwrap(), 0);
    }
}
