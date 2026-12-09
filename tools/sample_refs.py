#!/usr/bin/env python3
"""Sample references from an OpenXref index for manual precision checks.

Usage:
  sample_refs.py <index.sqlite> --root <source tree> --lang c --n 20 --seed 42

The sampling population is *all* references of the given language in the
index (unsupported included), then a fixed-seed sample is drawn.
"""

import argparse
import json
import os
import random
import sqlite3


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("db")
    ap.add_argument("--root", required=True)
    ap.add_argument("--lang", required=True)
    ap.add_argument("--n", type=int, default=20)
    ap.add_argument("--seed", type=int, default=42)
    args = ap.parse_args()

    conn = sqlite3.connect(args.db)
    conn.row_factory = sqlite3.Row
    rows = conn.execute(
        """
        SELECT r.id, r.name, r.kind, r.resolution_status AS status,
               r.enclosing_key,
               f.path AS path, r.line, r.col,
               t.symbol_id AS target_id, t.rank, t.confidence,
               s2.name AS target_name, f2.path AS target_path,
               l2.line AS target_line, l2.role AS target_role
        FROM refs r
        JOIN files f ON f.id = r.file_id
        LEFT JOIN ref_targets t ON t.ref_id = r.id AND t.rank = 0
        LEFT JOIN symbols s2 ON s2.id = t.symbol_id
        LEFT JOIN symbol_locations l2 ON l2.id =
            (SELECT x.id FROM symbol_locations x WHERE x.symbol_id = s2.id
             ORDER BY CASE x.role WHEN 'definition' THEN 0 ELSE 1 END, x.id
             LIMIT 1)
        LEFT JOIN files f2 ON f2.id = l2.file_id
        WHERE f.lang = ?
        ORDER BY r.id
        """,
        (args.lang,),
    ).fetchall()

    dist = {}
    for r in rows:
        dist[r["status"]] = dist.get(r["status"], 0) + 1
    print(f"# language={args.lang} population={len(rows)} refs")
    print(f"# distribution={json.dumps(dist, sort_keys=True)}")

    rnd = random.Random(args.seed)
    sample = rnd.sample(rows, min(args.n, len(rows)))
    shown = 0
    n_resolved = sum(1 for r in sample if r["status"] == "resolved")
    print(f"# sample={len(sample)} resolved_in_sample={n_resolved} (all resolved are shown)")
    for i, r in enumerate(sample):
        print(f"[{i:02}] {r['path']}:{r['line']}:{r['col']} {r['name']} ({r['kind']}) status={r['status']}")
        if r["target_id"] is not None:
            print(
                f"     -> {r['target_name']} @ {r['target_path']}:{r['target_line']}"
                f" role={r['target_role']} rank={r['rank']} conf={r['confidence']}"
            )
        if r["enclosing_key"]:
            print(f"     enclosing={r['enclosing_key']}")
        if r["status"] == "resolved":
            shown += 1
            print_file(args.root, r["path"], r["line"], "  ")
            if r["target_path"] and r["target_line"]:
                print_file(args.root, r["target_path"], r["target_line"], "  >")


def print_file(root: str, rel: str, line: int, prefix: str) -> None:
    try:
        with open(os.path.join(root, rel), encoding="utf-8", errors="replace") as f:
            lines = f.read().splitlines()
    except OSError as e:
        print(f"{prefix} (unavailable: {e})")
        return
    for k in range(max(1, line - 1), min(len(lines), line + 1) + 1):
        mark = ">>" if k == line else "  "
        print(f"{prefix}{mark} {k:5} | {lines[k - 1]}")


if __name__ == "__main__":
    main()
