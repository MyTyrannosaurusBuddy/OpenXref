#!/usr/bin/env python3
"""Compare refs target-posting scan vs ordered occurrence keyset seek.

This is a synthetic SQLite work benchmark, not an HTTP latency claim. It uses
the same old REFS_PAGE_KEYS SQL and the new ref_occurrence_keys seek for
first/middle/last pages, reporting wall time and progress-handler VM ticks.
"""

import argparse
import sqlite3
import statistics
import time

OLD_SQL = """
SELECT r.file_id, r.start_byte, r.end_byte,
       MIN(r.line), MIN(r.col), MIN(r.end_line), MIN(r.end_col), f.path
FROM ref_targets req
JOIN refs r ON r.id=req.ref_id
JOIN files f ON f.id=r.file_id
WHERE req.symbol_id IN (?1, ?2)
  AND ((?3 IS NULL AND (r.origin!='l1' OR NOT EXISTS (
          SELECT 1 FROM document_coverage dc WHERE dc.file_id=r.file_id)))
       OR (?3 IS NOT NULL AND (r.origin=?3 OR (r.origin='l1' AND NOT EXISTS (
          SELECT 1 FROM document_coverage dc
          WHERE dc.file_id=r.file_id AND dc.origin=?3)))))
GROUP BY r.file_id, r.start_byte, r.end_byte, f.path
HAVING (?6 IS NULL
        OR f.path > ?6
        OR (f.path = ?6
            AND (r.start_byte > ?7
                 OR (r.start_byte = ?7 AND r.end_byte > ?8))))
ORDER BY f.path, r.start_byte, r.end_byte, MIN(r.line), MIN(r.col)
LIMIT ?4 OFFSET ?5
"""

NEW_SQL = """
SELECT path, file_id, start_byte, end_byte, line, col, end_line, end_col
FROM ref_occurrence_keys
WHERE symbol_id=?1
  AND (path, start_byte, end_byte) > (?2, ?3, ?4)
ORDER BY path, start_byte, end_byte
LIMIT ?5
"""

SCHEMA = """
CREATE TABLE files(id INTEGER PRIMARY KEY, path TEXT NOT NULL);
CREATE TABLE document_coverage(file_id INTEGER, origin TEXT, state TEXT,
  PRIMARY KEY(file_id, origin));
CREATE TABLE refs(id INTEGER PRIMARY KEY, file_id INTEGER NOT NULL,
  start_byte INTEGER, end_byte INTEGER, line INTEGER, col INTEGER,
  end_line INTEGER, end_col INTEGER, name TEXT, kind TEXT,
  resolution_status TEXT, origin TEXT);
CREATE INDEX idx_refs_occurrence ON refs(file_id,start_byte,end_byte,origin);
CREATE TABLE ref_targets(ref_id INTEGER, symbol_id INTEGER, rank INTEGER,
  origin TEXT, confidence TEXT, PRIMARY KEY(ref_id,symbol_id));
CREATE INDEX idx_reftargets_symbol ON ref_targets(symbol_id);
CREATE TABLE ref_occurrence_keys(symbol_id INTEGER, file_id INTEGER,
  path TEXT, start_byte INTEGER, end_byte INTEGER, line INTEGER, col INTEGER,
  end_line INTEGER, end_col INTEGER,
  PRIMARY KEY(symbol_id,path,start_byte,end_byte)) WITHOUT ROWID;
"""


def build(conn, count, files, hidden_covered=False):
    conn.executescript(SCHEMA)
    per = (count + files - 1) // files
    rows = []
    targets = []
    keys = []
    made = 0
    for f in range(files):
        path = f"src/f{f:05}.c"
        conn.execute("INSERT INTO files(id,path) VALUES(?,?)", (f + 1, path))
        if hidden_covered:
            conn.execute(
                "INSERT INTO document_coverage(file_id,origin,state) VALUES(?,?,?)",
                (f + 1, "ctx-a", "covered"),
            )
        for i in range(per):
            if made >= count:
                break
            start = i * 10
            line = i + 1
            rows.append((made + 1, f + 1, start, start + 1, line, 1, line, 2,
                         "a", "function", "resolved", "l1"))
            targets.append((made + 1, 1, 0, "l1", "heuristic"))
            if not hidden_covered:
                keys.append((1, f + 1, path, start, start + 1, line, 1, line, 2))
            made += 1
    conn.executemany("INSERT INTO refs VALUES(?,?,?,?,?,?,?,?,?,?,?,?)", rows)
    conn.executemany("INSERT INTO ref_targets VALUES(?,?,?,?,?)", targets)
    conn.executemany("INSERT INTO ref_occurrence_keys VALUES(?,?,?,?,?,?,?,?,?)", keys)
    conn.commit()
    return made


def measure(conn, sql, params):
    ticks = [0]
    conn.set_progress_handler(lambda: (ticks.__setitem__(0, ticks[0] + 1) or 0), 100)
    start = time.perf_counter()
    conn.execute(sql, params).fetchall()
    elapsed = (time.perf_counter() - start) * 1000
    conn.set_progress_handler(None, 0)
    return elapsed, ticks[0] * 100


def key_at(conn, idx):
    return conn.execute(
        "SELECT path,start_byte,end_byte FROM ref_occurrence_keys "
        "WHERE symbol_id=1 ORDER BY path,start_byte,end_byte LIMIT 1 OFFSET ?",
        (idx,),
    ).fetchone()


def median3(conn, sql, params):
    vals = [measure(conn, sql, params) for _ in range(3)]
    return statistics.median(v[0] for v in vals), statistics.median(v[1] for v in vals)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--count", type=int, default=100_000)
    ap.add_argument("--files", type=int, default=1)
    ap.add_argument("--page", type=int, default=100)
    ap.add_argument(
        "--hidden-covered",
        action="store_true",
        help="all L1 refs are hidden by a covered document; postings must be empty",
    )
    args = ap.parse_args()

    conn = sqlite3.connect(":memory:")
    count = build(conn, args.count, args.files, hidden_covered=args.hidden_covered)
    if args.hidden_covered:
        postings = conn.execute("SELECT COUNT(*) FROM ref_occurrence_keys").fetchone()[0]
        print(f"hidden_l1_refs={count} files={args.files} page={args.page} postings={postings}")
        print("plan:", conn.execute("EXPLAIN QUERY PLAN " + NEW_SQL, (1, "", 0, 0, args.page)).fetchall())
        new = median3(conn, NEW_SQL, (1, "", 0, 0, args.page))
        old = median3(
            conn, OLD_SQL, (1, 1, None, args.page, 0, None, None, None)
        )
        print("path\tms\tvm_ticks")
        print(f"new_postings_empty\t{new[0]:.3f}\t{new[1]}")
        print(f"old_target_scan_hidden\t{old[0]:.3f}\t{old[1]}")
        return

    positions = {
        "first": 0,
        "middle": max(0, count // 2 - args.page),
        "last": max(0, count - args.page),
    }
    print(f"occurrences={count} files={args.files} page={args.page}")
    print("page\told_ms\told_vm\tnew_ms\tnew_vm")
    for name, idx in positions.items():
        old = median3(conn, OLD_SQL, (1, 1, None, args.page, idx, None, None, None))
        if idx == 0:
            cursor = ("", 0, 0)
        else:
            cursor = key_at(conn, idx - 1)
        if name == "middle":
            print("plan:", conn.execute("EXPLAIN QUERY PLAN " + NEW_SQL, (1, *cursor, args.page)).fetchall())
        new = median3(conn, NEW_SQL, (1, *cursor, args.page))
        print(f"{name}\t{old[0]:.3f}\t{old[1]}\t{new[0]:.3f}\t{new[1]}")


if __name__ == "__main__":
    main()
