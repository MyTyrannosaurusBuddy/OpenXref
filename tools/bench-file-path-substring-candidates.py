#!/usr/bin/env python3
"""Offline empirical benchmark + verifier for legacy file-path literal substring
candidates (#259).

Scope: only `GET /api/v1/files?path=...` legacy escaped SQLite LIKE substring
semantics.  Benchmark/validator-only: no production Rust/SQL/index/schema/route/
cache/deployment changes.  The single candidate studied is a bounded in-memory
literal trigram candidate over captured sorted path facts, with exact
ASCII-fold/literal parity and complete filtering/ordering.  Queries shorter than
three bytes or containing NUL use the full original path scan fallback.

The report binds HTTP production captures, independent full-table Python oracle,
read-only SQLite baseline work (EXPLAIN QUERY PLAN, SQLite VM steps/progress
ticks, rows, wall), and candidate offline core work/recall/latency.  It never
claims HTTP/Web improvement from offline timings.
"""

from __future__ import annotations

import argparse
import array as array_mod
import bisect
import copy
import ctypes
import ctypes.util
import gc
import hashlib
import importlib.util
import json
import math
import os
import re
import shutil
import sqlite3
import stat
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

SCRIPT_PATH = Path(__file__).resolve()
REPO_ROOT = SCRIPT_PATH.parent.parent


def _load_tool(module_name: str, filename: str):
    path = SCRIPT_PATH.with_name(filename)
    spec = importlib.util.spec_from_file_location(module_name, path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load {filename}")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


NAV = _load_tool("xref_file_candidates_nav", "bench-navigation-scale.py")

SCHEMA_VERSION = 1
KIND = "openxref-file-path-substring-candidate-benchmark"
HARNESS_NAME = "tools/bench-file-path-substring-candidates.py"
DEFAULT_SEED = NAV.DEFAULT_SEED
SYNTHETIC_GENERATOR_VERSION = NAV.SYNTHETIC_GENERATOR_VERSION
MIN_WARM_SAMPLES = 20
MIN_OFFLINE_SAMPLES = 20
DEFAULT_WARMUP = 1
DEFAULT_WARM = 20
DEFAULT_REOPENED = 1
DEFAULT_OFFLINE_WARMUP = 1
DEFAULT_OFFLINE_SAMPLES = 20
DEFAULT_HTTP_TIMEOUT_S = 30.0
ROUTE = "/api/v1/files"
WRONG_PIN = "wrong-pin-file-candidate-000000"
DEFAULT_LIMIT = 100
MAX_LIMIT = 500
MAX_OFFSET = 10000

KIND_SYNTHETIC = "synthetic-paths"
KIND_LINUX = "git-public-linux-slice"
KIND_SPECIAL = "git-special-ab"
FIXTURE_KINDS = {
    "synthetic": KIND_SYNTHETIC,
    "linux": KIND_LINUX,
    "special": KIND_SPECIAL,
}
KIND_TO_FIXTURE = {v: k for k, v in FIXTURE_KINDS.items()}

SPECIAL_VARIANT_POSIX = "posix-backslash"
SPECIAL_VARIANT_WINDOWS = "windows-safe"
SPECIAL_VARIANTS = {SPECIAL_VARIANT_POSIX, SPECIAL_VARIANT_WINDOWS}

OUTPUT_MARKER_NAME = ".openxref-file-path-candidates-output.json"
OUTPUT_MARKER_KIND = "openxref-file-path-candidates-output"
OUTPUT_MARKER_SCHEMA_VERSION = 1

SQL_FILES_LEGACY = (
    "SELECT path, lang, size, mtime FROM files "
    "WHERE path LIKE ? ESCAPE '\\' ORDER BY path LIMIT ?"
)
SQLITE_OPEN_READONLY = 1
SQLITE_OK = 0
SQLITE_ROW = 100
SQLITE_DONE = 101
SQLITE_STMTSTATUS_VM_STEP = 4

# SQLite built-in LIKE default folds only ASCII A-Z, never Unicode.
_FOLD_TABLE = bytes(
    (b + 32 if 65 <= b <= 90 else b) for b in range(256)
)

# Expected deterministic commits are filled below by fixture constants.
LINUX_EXPECTED_COMMIT = "99927b5bb967d2613fe5326286d2d08f6b47b4aa"
SPECIAL_EXPECTED_COMMITS: dict[str, dict[str, str]] = {
    SPECIAL_VARIANT_WINDOWS: {
        "A": "fe070f5028552015594bae4dab601b6cb7ffba6a",
        "B": "7bb81c15b15977f9a08a528b9b09cfbd4093ab6a",
    },
    SPECIAL_VARIANT_POSIX: {
        "A": "b9a0c12dc74cf21f16f109bd593123dcee11624f",
        "B": "018ec7b4f0de5eca9e9e2b1b6a707d7df2f16ada",
    },
}

BenchError = NAV.BenchError
fail = NAV.fail
canonical_digest = NAV.canonical_digest
percentile_summary = NAV.percentile_summary


class VerificationError(ValueError):
    def __init__(self, code: str, message: str):
        super().__init__(message)
        self.code = code
        self.message = message


def _require(cond: bool, code: str, message: str) -> None:
    if not cond:
        raise VerificationError(code, message)


def _exact_keys(obj: Any, keys: set[str], code: str, context: str) -> None:
    _require(isinstance(obj, dict), code, f"{context} must be object")
    actual = set(obj.keys())
    _require(
        actual == keys,
        code,
        f"{context} keys mismatch: missing={sorted(keys - actual)} extra={sorted(actual - keys)}",
    )


# ---------------------------------------------------------------------------
# Path semantics / independent full-table oracle / candidate index
# ---------------------------------------------------------------------------


def ascii_fold_bytes(data: bytes) -> bytes:
    return data.translate(_FOLD_TABLE)


def escape_like_literal(text: str) -> str:
    return text.replace("\\", "\\\\").replace("%", "\\%").replace("_", "\\_")


def sql_like_pattern_for_path(path: str) -> str:
    return "%" + escape_like_literal(path) + "%"


def sqlite_like_matches(folded_path: bytes, raw_query: str) -> bool:
    """Exact model of escaped literal `%query%` SQLite LIKE parity.

    SQLite LIKE folds ASCII A-Z only; no Unicode casefold/NFC/NFD.  Embedded
    NUL truncates the constructed pattern, yielding `%escaped_prefix` (no
    trailing wildcard): paths must end with that literal prefix.
    """
    q = ascii_fold_bytes(raw_query.encode("utf-8"))
    nul = q.find(b"\x00")
    if nul != -1:
        return folded_path.endswith(q[:nul])
    return q in folded_path


def effective_limit(params: dict[str, Any]) -> int:
    raw = params.get("limit", DEFAULT_LIMIT)
    return max(1, min(MAX_LIMIT, int(raw)))


def effective_offset(params: dict[str, Any]) -> int:
    return int(params.get("offset", 0))


def params_valid_legacy(params: dict[str, Any]) -> bool:
    try:
        limit = int(params.get("limit", DEFAULT_LIMIT))
        offset = int(params.get("offset", 0))
    except Exception:
        return False
    return limit >= 0 and 0 <= offset <= MAX_OFFSET


def page_from_fetched(
    fetched_rows: list[dict[str, Any]],
    *,
    offset: int,
    limit: int,
    pin: str,
) -> dict[str, Any]:
    page_rows = fetched_rows[offset : offset + limit]
    files = [
        {
            "path": r["path"],
            "lang": r["lang"],
            "size": r["size"],
            "mtime": r["mtime"],
        }
        for r in page_rows
    ]
    has_more = len(fetched_rows) > offset + len(files)
    next_offset = None
    if has_more and len(files) > 0 and offset + len(files) <= MAX_OFFSET:
        next_offset = offset + len(files)
    return {
        "snapshot_id": pin,
        "files": files,
        "next_offset": next_offset,
        "complete": not has_more,
    }


def oracle_files_query(
    rows_sorted: list[dict[str, Any]],
    params: dict[str, Any],
    pin: str,
) -> dict[str, Any]:
    if not params_valid_legacy(params):
        return {
            "status": 400,
            "error_code": "bad_request",
            "payload": None,
            "candidate_count": 0,
        }
    path_query = str(params.get("path", ""))
    limit = effective_limit(params)
    offset = effective_offset(params)
    folded_query = ascii_fold_bytes(path_query.encode("utf-8"))
    if b"\x00" in folded_query:
        prefix = folded_query.split(b"\x00", 1)[0]
        matches = [
            r for r in rows_sorted
            if ascii_fold_bytes(r["path"].encode("utf-8")).endswith(prefix)
        ]
    else:
        matches = [
            r for r in rows_sorted
            if folded_query in ascii_fold_bytes(r["path"].encode("utf-8"))
        ]
    fetch = offset + limit + 1
    fetched = matches[:fetch]
    payload = page_from_fetched(
        fetched, offset=offset, limit=limit, pin=pin
    )
    return {
        "status": 200,
        "error_code": None,
        "payload": payload,
        "candidate_count": len(matches),
    }


def oracle_public_fields(expected: dict[str, Any]) -> dict[str, Any]:
    status = expected["status"]
    payload = expected.get("payload")
    if status == 200:
        assert isinstance(payload, dict)
        files = payload["files"]
        complete = payload["complete"]
        partial = complete is False
        result = {
            "expected_status": 200,
            "expected_code": None,
            "expected_payload_sha256": canonical_digest(payload),
            "expected_result_count": len(files),
            "expected_partial": partial,
            "expected_empty": len(files) == 0,
            "expected_complete": complete,
            "expected_next_offset": payload["next_offset"],
            "candidate_count": int(expected["candidate_count"]),
            "work_availability": {
                "available": False,
                "reason": "route response does not expose query work counters",
                "source": "unavailable",
                "oracle_candidate_count": int(expected["candidate_count"]),
            },
        }
        return result
    return {
        "expected_status": status,
        "expected_code": expected.get("error_code"),
        "expected_payload_sha256": None,
        "expected_result_count": 0,
        "expected_partial": False,
        "expected_empty": False,
        "expected_complete": None,
        "expected_next_offset": None,
        "candidate_count": 0,
        "work_availability": {
            "available": False,
            "reason": "route response does not expose query work counters",
            "source": "unavailable",
            "oracle_candidate_count": 0,
        },
    }


class CandidatePathIndex:
    """Minimal in-memory literal trigram candidate over sorted path facts."""

    ALGORITHM = "in_memory_literal_trigram_v1"

    def __init__(self, rows_sorted: list[dict[str, Any]]):
        self.rows = rows_sorted
        self.folded = [
            ascii_fold_bytes(r["path"].encode("utf-8")) for r in rows_sorted
        ]
        self.path_bytes = sum(len(r["path"].encode("utf-8")) for r in rows_sorted)
        self.folded_bytes = sum(len(f) for f in self.folded)
        self.trigram_map: dict[bytes, array_mod.array] = {}
        for idx, fb in enumerate(self.folded):
            seen: set[bytes] = set()
            for pos in range(len(fb) - 2):
                gram = fb[pos : pos + 3]
                if gram in seen:
                    continue
                seen.add(gram)
                posting = self.trigram_map.get(gram)
                if posting is None:
                    self.trigram_map[gram] = array_mod.array("I", [idx])
                else:
                    posting.append(idx)
        self.unique_trigrams = len(self.trigram_map)
        self.posting_count = sum(len(v) for v in self.trigram_map.values())
        self.posting_bytes = self.posting_count * 4
        self.metadata_bytes = len(rows_sorted) * 32
        self.logical_bytes = (
            self.path_bytes
            + self.folded_bytes
            + self.posting_bytes
            + self.metadata_bytes
            + self.unique_trigrams * 64
        )

    def summary(self) -> dict[str, Any]:
        return {
            "algorithm": self.ALGORITHM,
            "paths": len(self.rows),
            "path_bytes": self.path_bytes,
            "folded_bytes": self.folded_bytes,
            "unique_trigrams": self.unique_trigrams,
            "posting_count": self.posting_count,
            "posting_bytes": self.posting_bytes,
            "metadata_bytes": self.metadata_bytes,
            "logical_bytes": self.logical_bytes,
            "persistent_extra_bytes": 0,
        }

    @staticmethod
    def _exact_match(qfold: bytes, folded_path: bytes) -> bool:
        nul = qfold.find(b"\x00")
        if nul != -1:
            return folded_path.endswith(qfold[:nul])
        return qfold in folded_path

    def query(
        self, params: dict[str, Any], pin: str
    ) -> tuple[dict[str, Any], dict[str, Any], int]:
        if not params_valid_legacy(params):
            raise ValueError("candidate query requires valid legacy params")
        path_query = str(params.get("path", ""))
        limit = effective_limit(params)
        offset = effective_offset(params)
        qfold = ascii_fold_bytes(path_query.encode("utf-8"))
        total = len(self.rows)
        fallback_reason: str | None = None
        if b"\x00" in qfold:
            fallback_reason = "nul_query_byte"
        elif len(qfold) < 3:
            fallback_reason = "query_shorter_than_3_bytes"

        query_trigrams: list[bytes] = []
        postings_length_sum = 0
        rarest_posting_len = 0
        posting_intersection_checks = 0
        if fallback_reason is None:
            query_trigrams = sorted(
                {qfold[i : i + 3] for i in range(len(qfold) - 2)}
            )
            postings = [self.trigram_map.get(g) for g in query_trigrams]
            postings_length_sum = sum(len(p) for p in postings if p is not None)
            if any(p is None for p in postings):
                candidate_indices: list[int] = []
            else:
                grams_and_postings = list(zip(query_trigrams, postings))
                rarest_gram, rarest = min(
                    grams_and_postings,
                    key=lambda gp: (len(gp[1]), gp[0]),
                )
                rarest_posting_len = len(rarest)
                others = [p for g, p in grams_and_postings if g != rarest_gram]
                candidate_indices = []
                for idx_val in rarest:
                    idx = int(idx_val)
                    keep = True
                    for posting in others:
                        posting_intersection_checks += 1
                        pos = bisect.bisect_left(posting, idx)
                        if pos >= len(posting) or posting[pos] != idx:
                            keep = False
                            break
                    if keep:
                        candidate_indices.append(idx)
            candidate_before_filter = len(candidate_indices)
            exact_filter_checks = len(candidate_indices)
            matches = [
                self.rows[idx]
                for idx in candidate_indices
                if self._exact_match(qfold, self.folded[idx])
            ]
            strategy = "trigram_candidate"
        else:
            candidate_before_filter = total
            exact_filter_checks = total
            matches = [
                row
                for row, fb in zip(self.rows, self.folded)
                if self._exact_match(qfold, fb)
            ]
            strategy = "full_path_fallback"

        fetch = offset + limit + 1
        fetched = matches[:fetch]
        payload = page_from_fetched(fetched, offset=offset, limit=limit, pin=pin)
        work = {
            "strategy": strategy,
            "fallback_reason": fallback_reason,
            "budget_exhausted": False,
            "query_folded_bytes": len(qfold),
            "query_trigram_count": len(query_trigrams),
            "postings_length_sum": postings_length_sum,
            "rarest_posting_len": rarest_posting_len,
            "posting_intersection_checks": posting_intersection_checks,
            "candidate_before_filter": candidate_before_filter,
            "exact_filter_checks": exact_filter_checks,
            "candidate_after_filter": len(matches),
            "returned_count": len(payload["files"]),
        }
        return payload, work, len(matches)


# ---------------------------------------------------------------------------
# Read-only SQLite baseline work / wall measurement
# ---------------------------------------------------------------------------


def read_raw_files(rows: list[dict[str, Any]]) -> list[dict[str, Any]]:
    out = []
    for row in rows:
        out.append({
            "path": row["path"],
            "lang": row["lang"],
            "size": int(row["size"]),
            "mtime": int(row["mtime"]),
        })
    out.sort(key=lambda r: r["path"].encode("utf-8"))
    return out


class SqliteReadSession:
    def __init__(self, db_path: Path):
        self.db_path = db_path
        self.uri = db_path.resolve().as_uri() + "?mode=ro"
        self.conn = sqlite3.connect(self.uri, uri=True)
        self.conn.execute("PRAGMA query_only = ON")
        self.sqlite_version = sqlite3.sqlite_version

    def close(self) -> None:
        self.conn.close()

    def query_plan(self, pattern: str, sql_limit: int) -> list[str]:
        rows = self.conn.execute(
            "EXPLAIN QUERY PLAN " + SQL_FILES_LEGACY, (pattern, sql_limit)
        ).fetchall()
        return [str(row[3]) for row in rows]

    def execute_rows(self, pattern: str, sql_limit: int) -> list[tuple[Any, ...]]:
        return self.conn.execute(
            SQL_FILES_LEGACY, (pattern, sql_limit)
        ).fetchall()

    def progress_ticks(self, pattern: str, sql_limit: int) -> int:
        ticks = 0

        def cb() -> int:
            nonlocal ticks
            ticks += 1
            return 0

        self.conn.set_progress_handler(cb, 1)
        try:
            self.conn.execute(SQL_FILES_LEGACY, (pattern, sql_limit)).fetchall()
        finally:
            self.conn.set_progress_handler(None, 0)
        return ticks


class SqliteCtypesSession:
    """Read-only sqlite3 C API statement status VM-step measurement."""

    def __init__(self, db_path: Path):
        self.libpath = self._find_library()
        self.lib = ctypes.CDLL(self.libpath)
        self.lib.sqlite3_libversion.restype = ctypes.c_char_p
        self.version = self.lib.sqlite3_libversion().decode("utf-8", "replace")
        self.lib.sqlite3_open_v2.argtypes = [
            ctypes.c_char_p,
            ctypes.POINTER(ctypes.c_void_p),
            ctypes.c_int,
            ctypes.c_char_p,
        ]
        self.lib.sqlite3_prepare_v2.argtypes = [
            ctypes.c_void_p,
            ctypes.c_char_p,
            ctypes.c_int,
            ctypes.POINTER(ctypes.c_void_p),
            ctypes.POINTER(ctypes.c_char_p),
        ]
        self.lib.sqlite3_bind_text.argtypes = [
            ctypes.c_void_p,
            ctypes.c_int,
            ctypes.c_char_p,
            ctypes.c_int,
            ctypes.c_void_p,
        ]
        self.lib.sqlite3_bind_int64.argtypes = [
            ctypes.c_void_p,
            ctypes.c_int,
            ctypes.c_longlong,
        ]
        self.lib.sqlite3_step.argtypes = [ctypes.c_void_p]
        self.lib.sqlite3_stmt_status.argtypes = [
            ctypes.c_void_p,
            ctypes.c_int,
            ctypes.c_int,
        ]
        self.lib.sqlite3_finalize.argtypes = [ctypes.c_void_p]
        self.lib.sqlite3_close.argtypes = [ctypes.c_void_p]
        self.db = ctypes.c_void_p()
        rc = self.lib.sqlite3_open_v2(
            str(db_path).encode("utf-8"),
            ctypes.byref(self.db),
            SQLITE_OPEN_READONLY,
            None,
        )
        if rc != SQLITE_OK:
            raise RuntimeError(f"sqlite3_open_v2 failed rc={rc}")

    @staticmethod
    def _find_library() -> str:
        candidates: list[str] = []
        if os.name == "nt":
            p = Path(sys.executable).parent / "DLLs" / "sqlite3.dll"
            if p.is_file():
                candidates.append(str(p))
            candidates.append("sqlite3.dll")
        else:
            found = ctypes.util.find_library("sqlite3")
            if found:
                candidates.append(found)
            candidates.extend(["libsqlite3.so.0", "libsqlite3.so"])
        for name in candidates:
            try:
                ctypes.CDLL(name)
                return name
            except OSError:
                continue
        raise OSError("sqlite3 shared library not found")

    def measure_vm_steps(self, pattern: str, sql_limit: int) -> tuple[int, int]:
        stmt = ctypes.c_void_p()
        rc = self.lib.sqlite3_prepare_v2(
            self.db,
            SQL_FILES_LEGACY.encode("utf-8"),
            -1,
            ctypes.byref(stmt),
            None,
        )
        if rc != SQLITE_OK:
            raise RuntimeError(f"sqlite3_prepare_v2 failed rc={rc}")
        pat_bytes = pattern.encode("utf-8")
        rc = self.lib.sqlite3_bind_text(
            stmt, 1, pat_bytes, len(pat_bytes), ctypes.c_void_p(-1)
        )
        if rc != SQLITE_OK:
            self.lib.sqlite3_finalize(stmt)
            raise RuntimeError(f"sqlite3_bind_text failed rc={rc}")
        rc = self.lib.sqlite3_bind_int64(stmt, 2, int(sql_limit))
        if rc != SQLITE_OK:
            self.lib.sqlite3_finalize(stmt)
            raise RuntimeError(f"sqlite3_bind_int64 failed rc={rc}")
        rows_returned = 0
        try:
            while True:
                step_rc = self.lib.sqlite3_step(stmt)
                if step_rc == SQLITE_ROW:
                    rows_returned += 1
                elif step_rc == SQLITE_DONE:
                    break
                else:
                    raise RuntimeError(f"sqlite3_step failed rc={step_rc}")
            vm_steps = int(
                self.lib.sqlite3_stmt_status(
                    stmt, SQLITE_STMTSTATUS_VM_STEP, 0
                )
            )
        finally:
            self.lib.sqlite3_finalize(stmt)
        return rows_returned, vm_steps

    def close(self) -> None:
        if self.db:
            self.lib.sqlite3_close(self.db)
            self.db = ctypes.c_void_p()


def build_sql_payload(
    conn: sqlite3.Connection,
    params: dict[str, Any],
    pin: str,
) -> dict[str, Any]:
    limit = effective_limit(params)
    offset = effective_offset(params)
    sql_limit = offset + limit + 1
    pattern = sql_like_pattern_for_path(str(params.get("path", "")))
    rows = conn.execute(SQL_FILES_LEGACY, (pattern, sql_limit)).fetchall()
    fetched = [
        {"path": r[0], "lang": r[1], "size": int(r[2]), "mtime": int(r[3])}
        for r in rows
    ]
    return page_from_fetched(fetched, offset=offset, limit=limit, pin=pin)


# ---------------------------------------------------------------------------
# Fixtures: synthetic (#256 generator), Linux public slice, special Git A/B
# ---------------------------------------------------------------------------


def linux_mtime_map(paths: list[str]) -> dict[str, int]:
    base = 1_700_003_000_000
    return {
        p: base + idx * 1000
        for idx, p in enumerate(sorted(paths, key=lambda x: x.encode("utf-8")))
    }


def special_mtime_map(variant: str, label: str, paths: list[str]) -> dict[str, int]:
    base = 1_700_005_000_000 if label == "A" else 1_700_006_000_000
    return {
        p: base + idx * 1000
        for idx, p in enumerate(sorted(paths, key=lambda x: x.encode("utf-8")))
    }


def special_base_paths() -> list[str]:
    return [
        "root.c",
        "same/a/dup.c",
        "same/b/dup.c",
        "same/deep/x/y/dup.c",
        "same/a/dup.c.txt",
        "case/File.c",
        "case/lower/file.c",
        "case/UPPER.C",
        "special/space dir/a b.c",
        "special/space dir/a  b.c",
        "special/space dir/a b2.c",
        "special/plus/a+b.c",
        "special/plus/a b.c",
        "special/plus/a+b+c.c",
        "special/pct/100%_x.c",
        "special/pct/100%_xy.c",
        "special/pct/100X_x.c",
        "special/wild/a_b.c",
        "special/wild/aXb.c",
        "special/wild/a_b_c.c",
        "special/cross/a/b/c/file.c",
        "special/cross/ab/c/file.c",
        "unicode/nfc/caf\u00e9.c",
        "unicode/nfd/cafe\u0301.c",
        "unicode/case/\u00e9clair.c",
        "unicode/\u4e2d\u6587/\u6587\u4ef6.c",
        "unicode/\u4e2d\u6587/\u6587\u4ef62.c",
        "unicode/emoji/\U0001F680/rocket\U0001F680.c",
        "deep/l01/l02/l03/l04/l05/l06/l07/l08/l09/l10/l11/l12/leaf.c",
        "deep/l01/l02/l03/l04/l05/l06/l07/l08/l09/l10/l11/l12/leaf2.c",
        "same_path.c",
    ]


def special_paths_for(variant: str, label: str) -> list[str]:
    if variant not in SPECIAL_VARIANTS:
        raise ValueError(f"unknown special variant {variant}")
    paths = list(special_base_paths())
    if variant == SPECIAL_VARIANT_POSIX:
        paths.extend(
            [
                "special/back\\slash/a\\b.c",
                "special/back\\slash/a_b.c",
            ]
        )
    if label == "A":
        paths.append("rename/old_name.c")
    else:
        paths.append("rename/new_name.c")
        paths.append("rename/new_name_extra.c")
        paths.append("added/extra.c")
    return sorted(paths, key=lambda x: x.encode("utf-8"))


def special_content_for(label: str, path: str) -> str:
    h = hashlib.sha256(f"special:{label}:{path}".encode("utf-8")).hexdigest()
    lines = [
        f"/* file path candidate fixture {label} path={path} */",
        f"int file_path_{h[:12]}(void) {{ return {h[12:14]}; }}",
        "/* unicode caf\u00e9 \u4e2d\u6587 \U0001F680 */",
        f"/* tail {label} {path} */",
    ]
    if path == "same_path.c" and label == "B":
        lines.append("/* generation B changed same_path content and size */")
    return "\n".join(lines) + "\n"


def special_lang_for_path(path: str) -> str:
    return "c" if path.lower().endswith(".c") else "other"


def special_files_for(variant: str, label: str) -> dict[str, str]:
    return {
        path: special_content_for(label, path)
        for path in special_paths_for(variant, label)
    }


def current_special_variant() -> str:
    return SPECIAL_VARIANT_POSIX if os.name != "nt" else SPECIAL_VARIANT_WINDOWS


# Query spec helpers ---------------------------------------------------------


def qspec(
    query_id: str,
    variant: str,
    category: str,
    tags: list[str],
    params: dict[str, Any],
) -> dict[str, Any]:
    return {
        "query_id": query_id,
        "variant": variant,
        "category": category,
        "tags": tags,
        "params": params,
    }


def synthetic_query_specs() -> list[dict[str, Any]]:
    return [
        qspec("s-files-empty-all", "legacy_substring", "high_frequency",
              ["empty_query", "dense", "all_files"], {"path": "", "limit": 20}),
        qspec("s-files-empty-deep-9998-k1", "legacy_substring_offset", "deep_page",
              ["empty_query", "offset", "9998"], {"path": "", "limit": 1, "offset": 9998}),
        qspec("s-files-empty-deep-9998-k20", "legacy_substring_offset", "deep_page",
              ["empty_query", "offset", "9998"], {"path": "", "limit": 20, "offset": 9998}),
        qspec("s-files-empty-offset-10000", "legacy_substring_offset", "deep_page",
              ["empty_query", "offset", "10000"], {"path": "", "limit": 20, "offset": 10000}),
        qspec("s-files-offset-10001-error", "legacy_substring_offset_error", "error",
              ["offset", "10001", "error"], {"path": "", "limit": 20, "offset": 10001}),
        qspec("s-files-short-a", "legacy_substring", "high_frequency",
              ["short_substring", "fallback"], {"path": "a", "limit": 100}),
        qspec("s-files-short-dot", "legacy_substring", "high_frequency",
              ["short_substring", "fallback"], {"path": ".", "limit": 100}),
        qspec("s-files-short-nohit", "legacy_substring", "no_hit",
              ["short_substring", "no_hit", "fallback"], {"path": "Q", "limit": 50}),
        qspec("s-files-unique-root", "legacy_substring", "unique_hit",
              ["unique_hit"], {"path": "root.c", "limit": 20}),
        qspec("s-files-long-deep", "legacy_substring", "long_substring",
              ["long_substring", "deep_directory", "unique_hit"],
              {"path": "deep/l1/l2/l3/l4/l5/l6/l7/l8/l9/l10/l11/l12/leaf", "limit": 20}),
        qspec("s-files-dense-src", "legacy_substring", "high_frequency",
              ["dense_hit"], {"path": "src/", "limit": 100}),
        qspec("s-files-dense-shared", "legacy_substring", "high_frequency",
              ["dense_hit", "repeated_basename"], {"path": "shared", "limit": 100}),
        qspec("s-files-dup-basename", "legacy_substring", "same_basename",
              ["repeated_basename", "same_name_different_dirs"], {"path": "dup.c", "limit": 20}),
        qspec("s-files-same-name-dir", "legacy_substring", "same_basename",
              ["full_path", "same_name_different_dirs"],
              {"path": "same/deep/x/y/dup.c", "limit": 20}),
        qspec("s-files-cross-slash", "legacy_substring", "cross_slash",
              ["cross_slash"], {"path": "same/a/dup", "limit": 20}),
        qspec("s-files-case-upper-query", "legacy_substring", "case",
              ["ascii_case_insensitive"], {"path": "FILE.C", "limit": 50}),
        qspec("s-files-case-lower-query", "legacy_substring", "case",
              ["ascii_case_insensitive"], {"path": "file.c", "limit": 50}),
        qspec("s-files-space", "legacy_substring", "literal_space",
              ["literal_space"], {"path": "space dir", "limit": 50}),
        qspec("s-files-plus", "legacy_substring", "literal_plus",
              ["literal_plus"], {"path": "a+b", "limit": 50}),
        qspec("s-files-pct", "legacy_substring", "literal_percent",
              ["literal_percent", "literal_underscore"], {"path": "100%_", "limit": 50}),
        qspec("s-files-underscore", "legacy_substring", "literal_underscore",
              ["literal_underscore"], {"path": "a_b", "limit": 50}),
        qspec("s-files-backslash-nohit", "legacy_substring", "literal_backslash",
              ["literal_backslash", "no_hit"], {"path": "a\\b", "limit": 50}),
        qspec("s-files-adjacent-a-b", "legacy_substring", "adjacent_special",
              ["adjacent_special", "literal_space"], {"path": "a b", "limit": 50}),
        qspec("s-files-nfc", "legacy_substring", "nfc",
              ["nfc", "unicode"], {"path": "caf\u00e9", "limit": 50}),
        qspec("s-files-nfd", "legacy_substring", "nfd",
              ["nfd", "unicode"], {"path": "cafe\u0301", "limit": 50}),
        qspec("s-files-chinese", "legacy_substring", "unicode",
              ["unicode", "chinese"], {"path": "\u4e2d\u6587", "limit": 50}),
        qspec("s-files-emoji-nohit", "legacy_substring", "no_hit",
              ["unicode", "emoji", "no_hit"], {"path": "\U0001F680", "limit": 50}),
        qspec("s-files-no-hit-long", "legacy_substring", "no_hit",
              ["no_hit", "long_substring"], {"path": "zzz_no_such_file_path_xyz", "limit": 50}),
        qspec("s-files-default-limit", "legacy_substring", "limit_default",
              ["limit_default"], {"path": "src/"}),
        qspec("s-files-clamp-limit-0", "legacy_substring", "limit_clamp",
              ["limit_clamp", "zero"], {"path": "src/", "limit": 0}),
        qspec("s-files-clamp-limit-999", "legacy_substring", "limit_clamp",
              ["limit_clamp", "max"], {"path": "src/", "limit": 999}),
        qspec("s-files-hardcap-next-offset", "legacy_substring_offset", "hard_cap",
              ["hard_cap", "offset", "9950"], {"path": "", "limit": 200, "offset": 9950}),
        qspec("s-files-offset-mid", "legacy_substring_offset", "offset_page",
              ["offset", "20"], {"path": "src/", "limit": 20, "offset": 20}),
    ]


def linux_query_specs() -> list[dict[str, Any]]:
    return [
        qspec("l-files-empty-all", "legacy_substring", "high_frequency",
              ["empty_query", "all_files"], {"path": "", "limit": 100}),
        qspec("l-files-short-a", "legacy_substring", "short_substring",
              ["short_substring", "fallback"], {"path": "a", "limit": 100}),
        qspec("l-files-cross-slash", "legacy_substring", "cross_slash",
              ["cross_slash"], {"path": "kernel/sched", "limit": 20}),
        qspec("l-files-sched", "legacy_substring", "high_frequency",
              ["dense_hit"], {"path": "sched", "limit": 20}),
        qspec("l-files-long-unique", "legacy_substring", "unique_hit",
              ["long_substring", "unique_hit"], {"path": "cpufreq_schedutil", "limit": 20}),
        qspec("l-files-case", "legacy_substring", "case",
              ["ascii_case_insensitive"], {"path": "CORE.C", "limit": 20}),
        qspec("l-files-nohit", "legacy_substring", "no_hit",
              ["no_hit"], {"path": "zzz_no_such_linux_path", "limit": 20}),
        qspec("l-files-default-limit", "legacy_substring", "limit_default",
              ["limit_default"], {"path": "kernel/sched/p"}),
        qspec("l-files-offset-mid", "legacy_substring_offset", "offset_page",
              ["offset"], {"path": "kernel/sched/", "limit": 2, "offset": 5}),
        qspec("l-files-offset-10001-error", "legacy_substring_offset_error", "error",
              ["offset", "10001", "error"], {"path": "", "limit": 2, "offset": 10001}),
    ]


def special_query_specs(label: str) -> list[dict[str, Any]]:
    p = label.lower() + "-files-"
    return [
        qspec(p + "empty-all", "legacy_substring", "high_frequency",
              ["empty_query", "all_files"], {"path": "", "limit": 100}),
        qspec(p + "short-a", "legacy_substring", "high_frequency",
              ["short_substring", "fallback"], {"path": "a", "limit": 50}),
        qspec(p + "dup-basename", "legacy_substring", "same_basename",
              ["repeated_basename", "same_name_different_dirs"], {"path": "dup.c", "limit": 20}),
        qspec(p + "dup-cross-slash", "legacy_substring", "cross_slash",
              ["cross_slash"], {"path": "same/a/dup", "limit": 20}),
        qspec(p + "case-upper", "legacy_substring", "case",
              ["ascii_case_insensitive"], {"path": "FILE.C", "limit": 20}),
        qspec(p + "case-lower", "legacy_substring", "case",
              ["ascii_case_insensitive"], {"path": "file.c", "limit": 20}),
        qspec(p + "nfc", "legacy_substring", "nfc",
              ["nfc", "unicode"], {"path": "caf\u00e9", "limit": 20}),
        qspec(p + "nfd", "legacy_substring", "nfd",
              ["nfd", "unicode"], {"path": "cafe\u0301", "limit": 20}),
        qspec(p + "unicode-case-lower", "legacy_substring", "unicode",
              ["unicode", "case"], {"path": "\u00e9clair", "limit": 20}),
        qspec(p + "unicode-case-upper", "legacy_substring", "unicode",
              ["unicode", "case", "no_hit"], {"path": "\u00c9clair", "limit": 20}),
        qspec(p + "chinese", "legacy_substring", "unicode",
              ["unicode", "chinese"], {"path": "\u4e2d\u6587", "limit": 20}),
        qspec(p + "emoji", "legacy_substring", "unicode",
              ["unicode", "emoji"], {"path": "\U0001F680", "limit": 20}),
        qspec(p + "space", "legacy_substring", "literal_space",
              ["literal_space", "adjacent_special"], {"path": "space dir", "limit": 20}),
        qspec(p + "double-space", "legacy_substring", "literal_space",
              ["literal_space", "adjacent_special"], {"path": "a  b", "limit": 20}),
        qspec(p + "plus", "legacy_substring", "literal_plus",
              ["literal_plus", "adjacent_special"], {"path": "a+b", "limit": 20}),
        qspec(p + "pct", "legacy_substring", "literal_percent",
              ["literal_percent", "literal_underscore"], {"path": "100%_", "limit": 20}),
        qspec(p + "underscore", "legacy_substring", "literal_underscore",
              ["literal_underscore"], {"path": "a_b", "limit": 20}),
        qspec(p + "backslash", "legacy_substring", "literal_backslash",
              ["literal_backslash"], {"path": "back\\slash", "limit": 20}),
        qspec(p + "backslash-a-b", "legacy_substring", "literal_backslash",
              ["literal_backslash"], {"path": "a\\b", "limit": 20}),
        qspec(p + "adjacent-a-b", "legacy_substring", "adjacent_special",
              ["adjacent_special", "literal_space"], {"path": "a b", "limit": 20}),
        qspec(p + "long-deep", "legacy_substring", "long_substring",
              ["long_substring", "deep_directory"],
              {"path": "deep/l01/l02/l03/l04/l05/l06/l07/l08/l09/l10/l11/l12/leaf",
               "limit": 20}),
        qspec(p + "nohit", "legacy_substring", "no_hit",
              ["no_hit"], {"path": "zzz_no_such_special_path", "limit": 20}),
        qspec(p + "rename-old", "legacy_substring", "rename",
              ["rename_before_after"], {"path": "rename/old_name", "limit": 20}),
        qspec(p + "rename-new", "legacy_substring", "rename",
              ["rename_before_after"], {"path": "rename/new_name", "limit": 20}),
        qspec(p + "same-path", "legacy_substring", "same_path",
              ["same_path", "metadata_change"], {"path": "same_path.c", "limit": 20}),
        qspec(p + "added-extra", "legacy_substring", "added_path",
              ["added_path"], {"path": "added/extra", "limit": 20}),
    ]


def frozen_queries(
    fixture_kind: str,
    generations: list[dict[str, Any]],
    special_variant: str | None,
) -> list[dict[str, Any]]:
    out: list[dict[str, Any]] = []
    for gen in generations:
        label = gen["label"]
        pin = gen["pin"]
        if fixture_kind == KIND_SYNTHETIC:
            specs = synthetic_query_specs()
        elif fixture_kind == KIND_LINUX:
            specs = linux_query_specs()
        else:
            specs = special_query_specs(label)
        for spec in specs:
            params = copy.deepcopy(spec["params"])
            params["snapshot_id"] = pin
            out.append({
                "query_id": spec["query_id"],
                "route": ROUTE,
                "variant": spec["variant"],
                "category": spec["category"],
                "tags": list(spec["tags"]),
                "generation": label,
                "params": params,
            })
    return out


def raw_sqlite_public(rows: list[dict[str, Any]]) -> dict[str, Any]:
    paths = [r["path"] for r in rows]
    basename_counts: dict[str, int] = {}
    for path in paths:
        base = path.rsplit("/", 1)[-1]
        basename_counts[base] = basename_counts.get(base, 0) + 1
    top = sorted(
        ((count, name) for name, count in basename_counts.items()),
        key=lambda x: (-x[0], x[1].encode("utf-8")),
    )[:1]
    return {
        "files": len(rows),
        "paths_sha256": NAV.paths_digest(paths),
        "metadata_sha256": metadata_digest(rows),
        "max_path_bytes": max((len(p.encode("utf-8")) for p in paths), default=0),
        "unicode_paths": sum(1 for p in paths if any(ord(c) > 127 for c in p)),
        "literal_space_paths": sum(1 for p in paths if " " in p),
        "literal_plus_paths": sum(1 for p in paths if "+" in p),
        "literal_percent_paths": sum(1 for p in paths if "%" in p),
        "literal_underscore_paths": sum(1 for p in paths if "_" in p),
        "literal_backslash_paths": sum(1 for p in paths if "\\" in p),
        "max_same_basename_bucket": top[0][0] if top else 0,
        "max_same_basename_bucket_name": top[0][1] if top else None,
        "first_path": paths[0] if paths else None,
        "last_path": paths[-1] if paths else None,
    }


def metadata_rows(rows: list[dict[str, Any]]) -> list[list[Any]]:
    return [
        [r["path"], r["lang"], int(r["size"]), int(r["mtime"])]
        for r in sorted(rows, key=lambda x: x["path"].encode("utf-8"))
    ]


def metadata_digest(rows: list[dict[str, Any]]) -> str:
    return canonical_digest(metadata_rows(rows))


def git_blob_sha1(data: bytes) -> str:
    return hashlib.sha1(
        f"blob {len(data)}\x00".encode("ascii") + data
    ).hexdigest()


def git_status_porcelain(repo_dir: Path) -> str:
    proc = subprocess.run(
        ["git", "-C", str(repo_dir), "status", "--porcelain"],
        capture_output=True,
        check=False,
        timeout=30,
    )
    if proc.returncode != 0:
        fail("git_failed", proc.stderr.decode("utf-8", "replace")[:300])
    return proc.stdout.decode("utf-8", "replace")


def worktree_digest(repo_dir: Path) -> str:
    h = hashlib.sha256()
    for p in sorted(
        (x for x in repo_dir.rglob("*") if x.is_file() and ".git" not in x.parts),
        key=lambda x: str(x.relative_to(repo_dir)),
    ):
        rel = str(p.relative_to(repo_dir)).replace("\\", "/")
        h.update(rel.encode("utf-8"))
        h.update(b"\0")
        h.update(hashlib.sha256(p.read_bytes()).hexdigest().encode("ascii"))
        h.update(b"\n")
    return h.hexdigest()


# ---------------------------------------------------------------------------
# Safety output guard / atomic writes / redaction
# ---------------------------------------------------------------------------


def _marker_validate(directory: Path, harness_sha256: str) -> dict[str, Any]:
    marker_path = directory / OUTPUT_MARKER_NAME
    if not os.path.lexists(marker_path):
        fail(
            "output_marker_missing",
            "existing output directory has no dedicated file-candidates marker; refusing to reuse or delete",
        )
    try:
        st = os.lstat(marker_path)
    except OSError:
        fail("output_marker_invalid", "file-candidates output marker unreadable")
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        fail("output_marker_invalid", "file-candidates marker must be a regular file")
    if int(st.st_nlink) != 1:
        fail("output_marker_invalid", "file-candidates marker must not be a hardlink")
    try:
        marker = json.loads(marker_path.read_text(encoding="utf-8"))
    except Exception as exc:
        fail("output_marker_invalid", f"file-candidates marker invalid JSON: {exc}")
    if not isinstance(marker, dict) or set(marker.keys()) != {
        "kind", "schema_version", "harness_sha256"
    }:
        fail("output_marker_mismatch", "file-candidates marker fields not recognized")
    if (
        marker.get("kind") != OUTPUT_MARKER_KIND
        or marker.get("schema_version") != OUTPUT_MARKER_SCHEMA_VERSION
    ):
        fail("output_marker_mismatch", "file-candidates marker kind/schema mismatch")
    if marker.get("harness_sha256") != harness_sha256:
        fail("output_marker_mismatch", "file-candidates marker harness identity mismatch")
    return marker


def _marker_bytes(harness_sha256: str) -> bytes:
    return (
        json.dumps(
            {
                "kind": OUTPUT_MARKER_KIND,
                "schema_version": OUTPUT_MARKER_SCHEMA_VERSION,
                "harness_sha256": harness_sha256,
            },
            ensure_ascii=False,
            indent=2,
            sort_keys=True,
        )
        + "\n"
    ).encode("utf-8")


def prepare_output_directory(
    path: Path,
    repo_root: Path,
    harness_sha256: str,
    *,
    force: bool = False,
    allow_existing_marked: bool = False,
) -> Path:
    resolved = NAV.ensure_outside_repo(Path(path), repo_root)
    if os.path.lexists(resolved):
        if not resolved.is_dir():
            fail("output_not_directory", "benchmark output path must be a directory")
        _marker_validate(resolved, harness_sha256)
        if force:
            _marker_validate(resolved, harness_sha256)
            shutil.rmtree(resolved)
        elif allow_existing_marked:
            return resolved
        else:
            fail("output_exists", f"output exists (use --force): {path}")
    if not os.path.lexists(resolved):
        resolved.mkdir(parents=True, exist_ok=True)
    NAV._safe_write_bytes(resolved / OUTPUT_MARKER_NAME, _marker_bytes(harness_sha256))
    return resolved


def write_json_atomic(path: Path, obj: Any) -> None:
    data = (json.dumps(obj, ensure_ascii=False, indent=2, sort_keys=True) + "\n").encode("utf-8")
    NAV._safe_write_bytes(path, data)


PUBLIC_KEYS = {
    "schema_version", "kind", "status", "identity", "environment", "measurement",
    "corpus", "query_manifest", "indexes", "builds", "servers", "queries",
    "controls", "recall_summary", "limitations", "redaction",
    "repo_commit", "repo_dirty", "tool_version", "index_format",
    "binary_sha256", "binary_bytes", "harness_sha256", "build_fingerprint_sha256",
    "platform", "kernel", "machine", "cpu_model", "cpu_count", "ram_total_kb",
    "disk_free_bytes", "disk_total_bytes", "python",
    "warmup_requests", "measured_warm_requests", "reopened_requests",
    "reopened_sequential_pass", "http_timeout_s", "latency_unit",
    "percentile_method", "warm_reopened_separated",
    "offline_warmup_repeats", "offline_measured_repeats", "offline_warm_separated",
    "fixture_id", "primary_generation", "files", "paths_sha256",
    "metadata_sha256", "generator", "upstream", "special_variant",
    "generations", "label", "pin", "entries", "path", "lang", "size", "mtime",
    "sha256", "text", "git_blob_sha1", "name", "version", "seed", "files_requested",
    "repository", "tag", "commit", "source_template", "file_count", "total_bytes",
    "bytes", "raw_sqlite", "max_path_bytes", "unicode_paths",
    "literal_space_paths", "literal_plus_paths", "literal_percent_paths",
    "literal_underscore_paths", "literal_backslash_paths",
    "max_same_basename_bucket", "max_same_basename_bucket_name",
    "first_path", "last_path",
    "queries", "bindings", "digest_sha256", "query_id", "route", "variant",
    "category", "tags", "generation", "params", "corpus_files",
    "corpus_paths_sha256", "corpus_metadata_sha256",
    "format", "extractor_version", "symbols", "refs", "index_dir_bytes",
    "generation_dir_bytes", "facts_bytes", "facts_files", "other_bytes",
    "generation_files", "manifest_files", "manifest_symbols", "manifest_refs",
    "raw_rows_match_oracle", "read_only_unchanged",
    "wall_s", "peak_rss_kb", "exit", "facts", "measurement_tool",
    "rayon_threads", "hits", "misses",
    "start_wall_s", "warm_rss", "reopened_sequential_pass_metrics", "rss",
    "sampled", "sample_count", "rss_samples_kb", "rss_start_kb", "rss_peak_kb",
    "rss_end_kb", "sampling_note",
    "git_dirty_before", "git_dirty_after", "worktree_unchanged",
    "oracle", "capture", "requests", "summary", "baseline_sql", "candidate",
    "expected_status", "expected_code", "expected_payload_sha256",
    "expected_result_count", "expected_partial", "expected_empty",
    "expected_complete", "expected_next_offset", "candidate_count",
    "work_availability", "available", "reason", "source", "oracle_candidate_count",
    "payload", "request_id", "phase", "seq", "status", "latency_ms",
    "body_bytes", "response_sha256", "result_count", "outcome", "partial",
    "empty", "complete", "next_offset", "work", "error_code", "error",
    "warmup", "warm", "reopened", "n", "errors", "p50_ms", "p95_ms", "max_ms",
    "control_id", "observed", "code",
    "plan", "sql_limit", "rows_returned", "rows_sha256", "vm_steps",
    "progress_ticks", "sqlite_version", "ctypes_sqlite_version", "work_method",
    "work_available", "work_reason", "warmup_ms", "warm_samples_ms",
    "strategy", "fallback_reason", "budget_exhausted", "query_folded_bytes",
    "query_trigram_count", "postings_length_sum", "rarest_posting_len",
    "posting_intersection_checks", "candidate_before_filter", "exact_filter_checks",
    "candidate_after_filter", "returned_count", "candidate_recall",
    "full_recall", "result_equals_oracle",
    "candidate_index", "algorithm", "paths", "path_bytes", "folded_bytes",
    "unique_trigrams", "posting_count", "posting_bytes", "metadata_bytes",
    "logical_bytes", "persistent_extra_bytes", "init_ms", "rss_before_kb",
    "rss_after_kb", "rss_delta_kb", "peak_rss_kb", "rss_method",
    "overall", "categories", "queries_status_200", "queries_error",
    "queries_with_positive_denominator", "oracle_candidate_denominator",
    "candidate_after_filter_numerator", "candidate_recall_rate",
    "queries_full_recall", "budget_exhausted_count", "partial_queries",
    "empty_queries", "allowlist_version", "allowlist_ok", "forbidden_hits",
    "absolute_path_scan_ok", "self_check", "snapshot_id", "limit", "offset",
    # preflight fields
    "executed", "allow_1m", "resource_estimate_ok", "checks",
    "disk_sufficient_estimate", "ram_sufficient_estimate", "estimate",
    "basis", "disk_required_bytes", "ram_required_kb", "estimated_candidate_memory_bytes",
    "estimated_symbols_note", "estimated_files_note", "blockers", "files_estimated",
    "rss_available", "candidate_index", "sqlite_python_version",
    "maybe_all_files", "fallback", "fields", "returned_fields",
    "query_count", "retryable",
}

FORBIDDEN_PATH_PATTERNS = [
    item for item in NAV.FORBIDDEN_PATH_PATTERNS
    if item[0] != "windows_drive_path"
] + [
    (
        "windows_drive_path",
        re.compile(
            r"(?<![A-Za-z0-9])[A-Za-z]:\\"
            r"(?:(?:[^\\\s\"']+\\)|(?:[^\\\s\"']{2,})(?=[\"'\s]|$))"
        ),
    ),
]


def walk_keys_and_strings(value: Any, keys: set[str], strings: list[str]) -> None:
    if isinstance(value, dict):
        for k, v in value.items():
            if not isinstance(k, str):
                fail("report_invalid", "non-string object key")
            keys.add(k)
            walk_keys_and_strings(v, keys, strings)
    elif isinstance(value, list):
        for item in value:
            walk_keys_and_strings(item, keys, strings)
    elif isinstance(value, str):
        strings.append(value)


def check_public_allowlist_and_redaction(
    report: dict[str, Any], forbidden_markers: list[str] | tuple[str, ...] = ()
) -> None:
    keys: set[str] = set()
    strings: list[str] = []
    walk_keys_and_strings(report, keys, strings)
    unknown = sorted(k for k in keys if k not in PUBLIC_KEYS)
    if unknown:
        fail(
            "unknown_public_field",
            f"report contains non-allowlisted field(s): {', '.join(unknown[:10])}",
        )
    hits = []
    for name, pattern in FORBIDDEN_PATH_PATTERNS:
        if any(pattern.search(s) for s in strings):
            hits.append(name)
    for marker in forbidden_markers:
        if marker and any(marker in s for s in strings):
            hits.append("custom_forbidden_marker")
    if hits:
        fail(
            "private_marker_leak",
            f"report failed redaction scan: {', '.join(sorted(set(hits)))}",
        )


def redaction_section(report: dict[str, Any], markers: list[str]) -> dict[str, Any]:
    check_public_allowlist_and_redaction(report, markers)
    return {
        "allowlist_version": 1,
        "allowlist_ok": True,
        "forbidden_hits": [],
        "absolute_path_scan_ok": True,
        "self_check": "passed",
    }


# ---------------------------------------------------------------------------
# Process RSS helper (actual Linux /proc or Windows GetProcessMemoryInfo)
# ---------------------------------------------------------------------------


def process_memory_kb() -> dict[str, Any]:
    if os.name == "nt":
        try:
            class PROCESS_MEMORY_COUNTERS(ctypes.Structure):
                _fields_ = [
                    ("cb", ctypes.c_ulong),
                    ("PageFaultCount", ctypes.c_ulong),
                    ("PeakWorkingSetSize", ctypes.c_size_t),
                    ("WorkingSetSize", ctypes.c_size_t),
                    ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
                    ("QuotaPagedPoolUsage", ctypes.c_size_t),
                    ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
                    ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
                    ("PagefileUsage", ctypes.c_size_t),
                    ("PeakPagefileUsage", ctypes.c_size_t),
                ]

            psapi = ctypes.windll.psapi
            kernel32 = ctypes.windll.kernel32
            counters = PROCESS_MEMORY_COUNTERS()
            counters.cb = ctypes.sizeof(counters)
            ok = psapi.GetProcessMemoryInfo(
                kernel32.GetCurrentProcess(),
                ctypes.byref(counters),
                counters.cb,
            )
            if ok:
                return {
                    "available": True,
                    "rss_kb": int(counters.WorkingSetSize // 1024),
                    "peak_rss_kb": int(counters.PeakWorkingSetSize // 1024),
                    "rss_method": "Windows GetProcessMemoryInfo working set",
                }
        except Exception:
            pass
        return {
            "available": False,
            "rss_kb": None,
            "peak_rss_kb": None,
            "rss_method": "unavailable on Windows",
        }
    try:
        status = {}
        for line in Path("/proc/self/status").read_text(
            encoding="utf-8", errors="replace"
        ).splitlines():
            if ":" in line:
                k, v = line.split(":", 1)
                status[k.strip()] = v.strip()
        rss = int(status["VmRSS"].split()[0])
        peak = int(status["VmHWM"].split()[0])
        return {
            "available": True,
            "rss_kb": rss,
            "peak_rss_kb": peak,
            "rss_method": "Linux /proc/self/status VmRSS/VmHWM",
        }
    except Exception:
        return {
            "available": False,
            "rss_kb": None,
            "peak_rss_kb": None,
            "rss_method": "unavailable on this host",
        }


# ---------------------------------------------------------------------------
# Preflight (1M preflight only; never executes)
# ---------------------------------------------------------------------------


def resource_preflight(files: int, out_dir: Path, allow_1m: bool) -> dict[str, Any]:
    env = NAV.environment(out_dir)
    disk_required = max(1_000_000_000, files * 8192 + 512 * 1024 * 1024)
    ram_required_kb = max(512 * 1024, files * 8 + 512 * 1024)
    candidate_est = files * 128
    disk_free = env.get("disk_free_bytes")
    ram_total = env.get("ram_total_kb")
    disk_ok = isinstance(disk_free, int) and disk_free >= disk_required
    ram_ok = isinstance(ram_total, int) and ram_total >= ram_required_kb
    blockers: list[str] = []
    if not disk_ok:
        blockers.append("estimated disk requirement exceeds available disk space")
    if not ram_ok:
        blockers.append("estimated RAM requirement exceeds reported total RAM")
    blockers.append("preflight only: no 1M corpus/index/query execution performed")
    if not allow_1m:
        blockers.append("1M execution requires explicit --allow-1m opt-in")
    return {
        "schema_version": 1,
        "kind": "openxref-file-path-candidates-preflight",
        "status": "preflight_only",
        "executed": False,
        "files_requested": files,
        "allow_1m": allow_1m,
        "resource_estimate_ok": bool(disk_ok and ram_ok),
        "checks": {
            "disk_sufficient_estimate": bool(disk_ok),
            "ram_sufficient_estimate": bool(ram_ok),
        },
        "estimate": {
            "label": "conservative planning estimate, not a 1M benchmark result",
            "basis": "8192 bytes/file + 512 MiB base disk; 8 KiB/file + 512 MiB RAM; candidate in-memory planning 128 bytes/file",
            "disk_required_bytes": disk_required,
            "ram_required_kb": ram_required_kb,
            "estimated_candidate_memory_bytes": candidate_est,
        },
        "environment": env,
        "blockers": blockers,
        "limitations": [
            "no 1M files were generated, indexed or measured by this preflight",
            "estimates are not extrapolated benchmark results",
        ],
    }


# ---------------------------------------------------------------------------
# Server / index helpers
# ---------------------------------------------------------------------------


def start_server(
    binary: str,
    index_dir: Path,
    root: Path,
    pin: str,
    *,
    timeout: float,
    log_path: Path,
) -> tuple[subprocess.Popen, int, dict[str, Any], float]:
    port = NAV.free_port()
    log_path.parent.mkdir(parents=True, exist_ok=True)
    log = open(log_path, "wb")
    cmd = [
        binary,
        "serve",
        "-i", str(index_dir),
        "--root", str(root),
        "--snapshot", pin,
        "--bind", "127.0.0.1",
        "-p", str(port),
    ]
    started = time.perf_counter()
    proc = subprocess.Popen(
        cmd,
        stdin=subprocess.DEVNULL,
        stdout=log,
        stderr=subprocess.STDOUT,
    )

    def cleanup_failed() -> None:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=10)
            except Exception:
                proc.kill()
                try:
                    proc.wait(timeout=10)
                except Exception:
                    pass

    try:
        deadline = time.monotonic() + timeout
        while True:
            if proc.poll() is not None:
                cleanup_failed()
                fail("server_exited", f"xref serve exited before ready with code {proc.returncode}")
            if time.monotonic() > deadline:
                cleanup_failed()
                fail("server_timeout", "xref serve did not become ready in time")
            res = NAV.http_json_request(port, "/api/v1/health", {}, timeout=2.0)
            if (
                res["status"] == 200
                and isinstance(res["payload"], dict)
                and res["payload"].get("ready") is True
                and res["payload"].get("snapshot_id") == pin
            ):
                return proc, port, res["payload"], time.perf_counter() - started
            time.sleep(0.05)
    except BaseException:
        cleanup_failed()
        raise
    finally:
        log.close()


def index_fingerprint(index_dir: Path) -> dict[str, Any]:
    current = (index_dir / "CURRENT").read_bytes()
    pin = current.decode().strip()
    gen_dir = index_dir / "generations" / pin
    entries = []
    for p in sorted([x for x in gen_dir.rglob("*") if x.is_file()]):
        if p.name.endswith("-shm"):
            continue
        entries.append({
            "path": str(p.relative_to(gen_dir)),
            "size": p.stat().st_size,
            "sha256": NAV.sha256_file(p),
        })
    return {"current_sha256": NAV.sha256_bytes(current), "files": entries}


def read_sqlite_files(db_path: Path) -> list[dict[str, Any]]:
    uri = db_path.resolve().as_uri() + "?mode=ro"
    conn = sqlite3.connect(uri, uri=True)
    conn.execute("PRAGMA query_only = ON")
    try:
        rows = [
            {
                "path": row[0],
                "lang": row[1],
                "size": int(row[2]),
                "mtime": int(row[3]),
            }
            for row in conn.execute(
                "SELECT path, lang, size, mtime FROM files ORDER BY path"
            )
        ]
    finally:
        conn.close()
    rows.sort(key=lambda r: r["path"].encode("utf-8"))
    return rows


def _verify_rss(rss: Any, context: str) -> None:
    _exact_keys(
        rss,
        {
            "sampled", "sample_count", "rss_samples_kb", "rss_start_kb",
            "rss_peak_kb", "rss_end_kb", "sampling_note",
        },
        "server_resource_invalid",
        context,
    )
    samples = rss["rss_samples_kb"]
    _require(
        isinstance(rss["sampled"], bool)
        and isinstance(samples, list)
        and isinstance(rss["sampling_note"], str)
        and rss["sampling_note"]
        and isinstance(rss["sample_count"], int)
        and not isinstance(rss["sample_count"], bool)
        and rss["sample_count"] == len(samples),
        "server_resource_invalid",
        f"{context} rss shape invalid",
    )
    if rss["sampled"]:
        _require(
            samples
            and all(isinstance(x, int) and not isinstance(x, bool) and x > 0 for x in samples)
            and rss["rss_start_kb"] == samples[0]
            and rss["rss_end_kb"] == samples[-1]
            and rss["rss_peak_kb"] == max(samples),
            "server_resource_invalid",
            f"{context} sampled RSS invalid",
        )
    else:
        _require(
            not samples
            and rss["rss_start_kb"] is None
            and rss["rss_peak_kb"] is None
            and rss["rss_end_kb"] is None,
            "server_resource_invalid",
            f"{context} unsampled RSS invalid",
        )


# ---------------------------------------------------------------------------
# Run path
# ---------------------------------------------------------------------------


def run_command(args: argparse.Namespace) -> int:
    repo_root = REPO_ROOT
    out_input = Path(args.out)
    out = NAV.ensure_outside_repo(out_input, repo_root)
    harness_sha256 = NAV.sha256_file(SCRIPT_PATH)
    out_prepared = False

    files = args.files
    if args.fixture == "synthetic":
        if files is None:
            files = 10_000
        if files < 64:
            fail("invalid_files", "synthetic fixture requires --files >= 64")
        if files >= 1_000_000:
            preflight = resource_preflight(files, out, bool(args.allow_1m))
            if not args.allow_1m or not preflight["resource_estimate_ok"]:
                out = prepare_output_directory(
                    out_input, repo_root, harness_sha256, force=bool(args.force)
                )
                out_prepared = True
                write_json_atomic(out / "preflight.json", preflight)
                print(json.dumps(preflight, ensure_ascii=False, indent=2))
                if not args.allow_1m:
                    print(
                        "1M file benchmark requires --allow-1m (opt-in) after resource preflight; "
                        "no 1M measurements were produced",
                        file=sys.stderr,
                    )
                    return 2
                print("resource preflight blocked 1M file run", file=sys.stderr)
                return 1
    else:
        if files is not None:
            fail("invalid_files", "--files applies only to the synthetic fixture")

    binary = str(Path(args.binary).resolve())
    if not Path(binary).is_file():
        fail("binary_missing", f"binary not found: {args.binary}")
    if args.samples < MIN_WARM_SAMPLES:
        fail("invalid_samples", f"--samples must be >= {MIN_WARM_SAMPLES}")
    if args.offline_samples < MIN_OFFLINE_SAMPLES:
        fail("invalid_samples", f"--offline-samples must be >= {MIN_OFFLINE_SAMPLES}")
    if args.warmup < 1 or args.reopened < 1 or args.offline_warmup < 1:
        fail("invalid_measurement", "--warmup/--reopened/--offline-warmup must be >= 1")

    if not out_prepared:
        out = prepare_output_directory(
            out_input, repo_root, harness_sha256, force=bool(args.force)
        )
    if args.fixture == "synthetic" and files >= 1_000_000:
        write_json_atomic(out / "preflight.json", resource_preflight(files, out, True))

    scratch = out / "scratch"
    scratch.mkdir()
    time_bin = (
        "/usr/bin/time"
        if os.name != "nt" and Path("/usr/bin/time").exists()
        else None
    )
    info = NAV.tool_info(binary)
    identity = {
        **info,
        "harness_sha256": harness_sha256,
        "build_fingerprint_sha256": "",
    }
    identity_body = {k: v for k, v in identity.items() if k != "build_fingerprint_sha256"}
    identity["build_fingerprint_sha256"] = canonical_digest(identity_body)
    env_public = NAV.environment(out)
    measurement_public = {
        "warmup_requests": args.warmup,
        "measured_warm_requests": args.samples,
        "reopened_requests": args.reopened,
        "reopened_sequential_pass": True,
        "http_timeout_s": args.http_timeout,
        "latency_unit": "ms",
        "percentile_method": "nearest_rank",
        "warm_reopened_separated": True,
        "offline_warmup_repeats": args.offline_warmup,
        "offline_measured_repeats": args.offline_samples,
        "offline_warm_separated": True,
    }

    fixture_kind = FIXTURE_KINDS[args.fixture]
    primary_label = "A" if args.fixture == "special" else "serving"
    corpus_public: dict[str, Any] = {
        "fixture_id": args.fixture,
        "kind": fixture_kind,
        "primary_generation": primary_label,
        "files": 0,
        "paths_sha256": "",
        "metadata_sha256": "",
        "generator": None,
        "upstream": None,
        "special_variant": None,
        "generations": [],
    }
    source_dirs: dict[str, Path] = {}
    generation_entries: dict[str, list[dict[str, Any]]] = {}
    generation_raw_rows: dict[str, list[dict[str, Any]]] = {}
    generation_commits: dict[str, str] = {}
    generation_public_pre: list[dict[str, Any]] = []
    git_repo_dir: Path | None = None
    git_dirty_before = False
    git_worktree_before = ""
    synthetic_entries_meta: list[dict[str, Any]] | None = None

    try:
        if args.fixture == "synthetic":
            corpus_public["generator"] = {
                "name": HARNESS_NAME,
                "version": SYNTHETIC_GENERATOR_VERSION,
                "seed": args.seed,
                "files_requested": files,
            }
            corpus_dir = scratch / "corpus"
            entries_meta: list[dict[str, Any]] = []
            for index in range(files):
                path = NAV.synthetic_path_for(index)
                text = NAV.synthetic_content_for(index, args.seed)
                data = text.encode("utf-8")
                p = corpus_dir / path
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_bytes(data)
                mtime = NAV.synthetic_mtime_for(index)
                os.utime(p, ns=(mtime * 1_000_000, mtime * 1_000_000))
                entries_meta.append({
                    "path": path,
                    "lang": "c",
                    "size": len(data),
                    "mtime": mtime,
                })
            entries_meta.sort(key=lambda r: r["path"].encode("utf-8"))
            synthetic_entries_meta = entries_meta
            source_dirs["serving"] = corpus_dir
            generation_entries["serving"] = entries_meta
            generation_public_pre.append({
                "label": "serving",
                "files": files,
                "pin": "",
                "paths_sha256": NAV.paths_digest([e["path"] for e in entries_meta]),
                "metadata_sha256": metadata_digest(entries_meta),
                "raw_sqlite": {},
            })
        elif args.fixture == "linux":
            if not args.linux_slice_dir:
                fail("linux_slice_missing", "--fixture linux requires --linux-slice-dir")
            slice_dir = Path(args.linux_slice_dir).resolve()
            if not slice_dir.is_dir():
                fail("linux_slice_missing", "linux slice directory not found")
            file_texts: dict[str, str] = {}
            for want in NAV.LINUX_SLICE_FILES:
                p = slice_dir / want["path"]
                if not p.is_file():
                    fail("linux_slice_invalid", f"missing slice file {want['path']}")
                data = p.read_bytes()
                if len(data) != want["bytes"] or hashlib.sha256(data).hexdigest() != want["sha256"]:
                    fail("linux_slice_invalid", f"slice hash mismatch {want['path']}")
                file_texts[want["path"]] = data.decode("utf-8")
            repo_dir = scratch / "git-repo"
            commits, tree_blobs = NAV.create_git_fixture(
                repo_dir,
                [{
                    "label": "serving",
                    "files": file_texts,
                    "date": "2026-01-04T00:00:00 +0000",
                    "message": "public linux v6.12 sched 7-file file-path slice",
                }],
            )
            records = tree_blobs["serving"]
            want_by_path = {f["path"]: f for f in NAV.LINUX_SLICE_FILES}
            if len(records) != len(NAV.LINUX_SLICE_FILES):
                fail("git_tree_mismatch", "linux git tree count mismatch")
            mtimes = linux_mtime_map(list(file_texts))
            entries = []
            for rec in records:
                want = want_by_path.get(rec["path"])
                if want is None:
                    fail("git_tree_mismatch", "linux unexpected git path")
                if git_blob_sha1(rec["bytes"]) != want["git_blob_sha1"]:
                    fail("git_blob_mismatch", f"linux blob sha mismatch {want['path']}")
                entries.append({
                    "path": rec["path"],
                    "lang": want["lang"],
                    "size": len(rec["bytes"]),
                    "mtime": mtimes[rec["path"]],
                    "sha256": hashlib.sha256(rec["bytes"]).hexdigest(),
                    "text": rec["bytes"].decode("utf-8"),
                    "git_blob_sha1": git_blob_sha1(rec["bytes"]),
                })
            entries.sort(key=lambda e: e["path"].encode("utf-8"))
            generation_entries["serving"] = entries
            generation_commits["serving"] = commits["serving"]
            src = scratch / "src-serving"
            NAV.materialize_git_tree(repo_dir, commits["serving"], src, mtimes)
            source_dirs["serving"] = src
            git_repo_dir = repo_dir
            git_dirty_before = bool(git_status_porcelain(repo_dir).strip())
            git_worktree_before = worktree_digest(repo_dir)
            if git_dirty_before:
                fail("git_dirty", "linux fixture git worktree is dirty before measurement")
            corpus_public["upstream"] = {
                "repository": NAV.LINUX_SLICE_REPOSITORY,
                "tag": NAV.LINUX_SLICE_TAG,
                "commit": NAV.LINUX_SLICE_COMMIT,
                "source_template": NAV.LINUX_SLICE_SOURCE_TEMPLATE,
                "file_count": len(NAV.LINUX_SLICE_FILES),
                "total_bytes": NAV.LINUX_SLICE_TOTAL_BYTES,
                "files": [
                    {
                        "path": f["path"],
                        "bytes": f["bytes"],
                        "sha256": f["sha256"],
                        "git_blob_sha1": f["git_blob_sha1"],
                    }
                    for f in NAV.LINUX_SLICE_FILES
                ],
            }
            generation_public_pre.append({
                "label": "serving",
                "files": len(entries),
                "pin": "",
                "paths_sha256": NAV.paths_digest([e["path"] for e in entries]),
                "metadata_sha256": metadata_digest(entries),
                "commit": commits["serving"],
                "entries": entries,
                "raw_sqlite": {},
                "git_dirty_before": False,
                "git_dirty_after": False,
                "worktree_unchanged": True,
            })
        else:
            variant = current_special_variant()
            corpus_public["special_variant"] = variant
            files_by_label = {
                "A": special_files_for(variant, "A"),
                "B": special_files_for(variant, "B"),
            }
            repo_dir = scratch / "git-repo"
            commits, tree_blobs = NAV.create_git_fixture(
                repo_dir,
                [
                    {
                        "label": "A",
                        "files": files_by_label["A"],
                        "date": "2026-01-05T00:00:00 +0000",
                        "message": "special file path A",
                    },
                    {
                        "label": "B",
                        "files": files_by_label["B"],
                        "date": "2026-01-06T00:00:00 +0000",
                        "message": "special file path B rename/metadata change",
                    },
                ],
            )
            git_repo_dir = repo_dir
            git_dirty_before = bool(git_status_porcelain(repo_dir).strip())
            git_worktree_before = worktree_digest(repo_dir)
            if git_dirty_before:
                fail("git_dirty", "special fixture git worktree is dirty before measurement")
            for label in ("A", "B"):
                text_files = files_by_label[label]
                records = tree_blobs[label]
                if {r["path"] for r in records} != set(text_files):
                    fail("git_tree_mismatch", f"special tree mismatch {label}")
                mtimes = special_mtime_map(variant, label, list(text_files))
                entries = []
                for rec in records:
                    path = rec["path"]
                    text = text_files[path]
                    data = rec["bytes"]
                    if data != text.encode("utf-8"):
                        fail("git_blob_mismatch", f"special blob mismatch {label}:{path}")
                    entries.append({
                        "path": path,
                        "lang": special_lang_for_path(path),
                        "size": len(data),
                        "mtime": mtimes[path],
                        "sha256": hashlib.sha256(data).hexdigest(),
                        "text": text,
                        "git_blob_sha1": git_blob_sha1(data),
                    })
                entries.sort(key=lambda e: e["path"].encode("utf-8"))
                generation_entries[label] = entries
                generation_commits[label] = commits[label]
                src = scratch / f"src-{label.lower()}"
                NAV.materialize_git_tree(repo_dir, commits[label], src, mtimes)
                source_dirs[label] = src
                generation_public_pre.append({
                    "label": label,
                    "files": len(entries),
                    "pin": "",
                    "paths_sha256": NAV.paths_digest([e["path"] for e in entries]),
                    "metadata_sha256": metadata_digest(entries),
                    "commit": commits[label],
                    "entries": entries,
                    "raw_sqlite": {},
                    "git_dirty_before": False,
                    "git_dirty_after": False,
                    "worktree_unchanged": True,
                })

        # Build indexes and inspect raw SQLite facts.
        indexes_public: list[dict[str, Any]] = []
        builds_public: list[dict[str, Any]] = []
        pins: dict[str, str] = {}
        gen_public_by_label: dict[str, dict[str, Any]] = {}
        for gen_pre in generation_public_pre:
            label = gen_pre["label"]
            entries = generation_entries[label]
            index_dir = scratch / f"index-{label.lower()}"
            pin, idx_pub, build_pub, _raw_meta = NAV.build_and_inspect_index(
                binary,
                source_dirs[label],
                index_dir,
                entries=entries,
                threads=args.threads,
                timeout=args.command_timeout,
                time_bin=time_bin,
            )
            if int(idx_pub["files"]) != len(entries):
                fail("index_files_mismatch", f"index files != raw entries for {label}")
            sqlite_path = index_dir / "generations" / pin / "index.sqlite"
            rows = read_sqlite_files(sqlite_path)
            expected_rows = sorted(
                [
                    {
                        "path": e["path"],
                        "lang": e["lang"],
                        "size": int(e["size"]),
                        "mtime": int(e["mtime"]),
                    }
                    for e in entries
                ],
                key=lambda r: r["path"].encode("utf-8"),
            )
            if rows != expected_rows:
                fail("index_metadata_mismatch", f"raw SQLite files differ from entries for {label}")
            pins[label] = pin
            gen_pre["pin"] = pin
            gen_pre["raw_sqlite"] = raw_sqlite_public(rows)
            generation_raw_rows[label] = rows
            idx_pub["generation"] = label
            build_pub["generation"] = label
            idx_pub["read_only_unchanged"] = True
            indexes_public.append(idx_pub)
            builds_public.append(build_pub)
            gen_public_by_label[label] = gen_pre

        corpus_public["files"] = len(generation_raw_rows[primary_label])
        corpus_public["paths_sha256"] = NAV.paths_digest(
            [r["path"] for r in generation_raw_rows[primary_label]]
        )
        corpus_public["metadata_sha256"] = metadata_digest(generation_raw_rows[primary_label])
        corpus_public["generations"] = [gen_public_by_label[g["label"]] for g in generation_public_pre]

        # Drop synthetic metadata list before candidate memory measurement.
        if synthetic_entries_meta is not None:
            generation_entries["serving"] = []
            synthetic_entries_meta = None
            entries = None
            gc.collect()

        # Freeze query manifest + independent raw oracle + expected payloads.
        manifest_queries: list[dict[str, Any]] = []
        result_items: list[dict[str, Any]] = []
        expected_by_qid: dict[str, dict[str, Any]] = {}
        manifest_by_qid: dict[str, dict[str, Any]] = {}
        for gen in corpus_public["generations"]:
            label = gen["label"]
            pin = gen["pin"]
            rows = generation_raw_rows[label]
            specs = frozen_queries(fixture_kind, [gen], corpus_public["special_variant"])
            for mq in specs:
                qid = mq["query_id"]
                expected = oracle_files_query(rows, mq["params"], pin)
                manifest_queries.append(mq)
                manifest_by_qid[qid] = mq
                expected_by_qid[qid] = expected
                result_items.append({
                    "query_id": qid,
                    "oracle": oracle_public_fields(expected),
                    "capture": None,
                    "requests": [],
                    "summary": {"warmup": {}, "warm": {}, "reopened": {}},
                    "baseline_sql": None,
                    "candidate": None,
                })
        result_by_qid = {r["query_id"]: r for r in result_items}

        index_fp_before = {
            label: index_fingerprint(scratch / f"index-{label.lower()}")
            for label in pins
        }

        # Start warm servers and drive real loopback HTTP.
        servers_state: dict[str, dict[str, Any]] = {}
        for label in pins:
            proc, port, _health, start_wall = start_server(
                binary,
                scratch / f"index-{label.lower()}",
                source_dirs[label],
                pins[label],
                timeout=args.server_timeout,
                log_path=scratch / f"serve-{label.lower()}-warm.log",
            )
            sampler = NAV.ResourceSampler(proc.pid)
            sampler.start()
            servers_state[label] = {
                "proc": proc,
                "port": port,
                "sampler": sampler,
                "start_wall_s": round(start_wall, 4),
            }

        request_counter = 0

        def next_request_id() -> str:
            nonlocal request_counter
            request_counter += 1
            return f"req-{request_counter:06d}"

        def execute(port: int, params: dict[str, Any]) -> dict[str, Any]:
            return NAV.http_json_request(port, ROUTE, params, timeout=args.http_timeout)

        def event_metrics(status: int, payload: Any) -> dict[str, Any]:
            if status != 200 or not isinstance(payload, dict):
                code = payload.get("code") if isinstance(payload, dict) else None
                return {
                    "outcome": "error",
                    "error_code": code,
                    "result_count": 0,
                    "partial": False,
                    "empty": False,
                    "complete": None,
                    "next_offset": None,
                    "work": None,
                }
            files = payload.get("files", [])
            complete = payload.get("complete")
            partial = complete is False
            return {
                "outcome": "partial" if partial else "success",
                "error_code": None,
                "result_count": len(files),
                "partial": partial,
                "empty": len(files) == 0,
                "complete": complete,
                "next_offset": payload.get("next_offset"),
                "work": None,
            }

        def verify_actual(qid: str, actual: dict[str, Any]) -> tuple[bool, str | None]:
            expected = expected_by_qid[qid]
            if actual["error_class"] != "none":
                return False, f"transport error {actual['error_class']} for {qid}"
            if actual["status"] != expected["status"]:
                return False, f"status mismatch {qid}: {actual['status']} != {expected['status']}"
            if expected["status"] == 200:
                if actual["payload"] != expected["payload"]:
                    return False, f"payload mismatch for {qid}"
            else:
                payload = actual["payload"]
                if (
                    not isinstance(payload, dict)
                    or set(payload.keys()) != {"error", "code", "retryable"}
                    or payload.get("code") != expected.get("error_code")
                    or payload.get("retryable") is not False
                    or not isinstance(payload.get("error"), str)
                    or not payload.get("error")
                ):
                    return False, f"error payload mismatch for {qid}"
            return True, None

        def make_event(
            qid: str, phase: str, seq: int, actual: dict[str, Any]
        ) -> dict[str, Any]:
            payload = actual["payload"] if actual["error_class"] == "none" else None
            metrics = event_metrics(actual["status"], payload)
            digest = canonical_digest(
                payload
                if payload is not None
                else {"transport_error": actual["error_class"], "status": actual["status"]}
            )
            return {
                "request_id": next_request_id(),
                "phase": phase,
                "seq": seq,
                "status": actual["status"],
                "outcome": metrics["outcome"],
                "error_code": metrics["error_code"],
                "latency_ms": round(actual["latency_ms"], 3),
                "body_bytes": actual["body_bytes"],
                "response_sha256": digest,
                "result_count": metrics["result_count"],
                "partial": metrics["partial"],
                "empty": metrics["empty"],
                "complete": metrics["complete"],
                "next_offset": metrics["next_offset"],
                "work": None,
            }

        errors: list[str] = []
        for mq in manifest_queries:
            qid = mq["query_id"]
            label = mq["generation"]
            port = servers_state[label]["port"]
            res = result_by_qid[qid]
            capture = None
            for phase, count in (("warmup", args.warmup), ("warm", args.samples)):
                for seq in range(count):
                    actual = execute(port, mq["params"])
                    ok, msg = verify_actual(qid, actual)
                    if not ok:
                        errors.append(msg or f"verification failed for {qid}")
                    event = make_event(qid, phase, seq, actual)
                    res["requests"].append(event)
                    if phase == "warm" and capture is None:
                        capture = {
                            "request_id": event["request_id"],
                            "status": actual["status"],
                            "payload": actual["payload"],
                        }
            res["capture"] = capture

        # Controls on live servers.
        controls: list[dict[str, Any]] = []

        def record_control(
            control_id: str,
            generation: str,
            params: dict[str, Any],
            expected_status: int,
            expected_code: str,
            *,
            server_generation: str | None = None,
        ) -> None:
            srv_label = server_generation or generation
            port = servers_state[srv_label]["port"]
            actual = execute(port, params)
            payload = actual["payload"] if isinstance(actual["payload"], dict) else {}
            code = payload.get("code") if isinstance(payload, dict) else None
            if actual["status"] != expected_status or code != expected_code:
                errors.append(
                    f"control {control_id} mismatch status={actual['status']} code={code!r} "
                    f"expected {expected_status}/{expected_code}"
                )
            controls.append({
                "control_id": control_id,
                "generation": generation,
                "route": ROUTE,
                "params": params,
                "expected_status": expected_status,
                "expected_code": expected_code,
                "observed": {
                    "status": actual["status"],
                    "code": code,
                    "response_sha256": canonical_digest(actual["payload"])
                    if actual["payload"] is not None
                    else canonical_digest({"status": actual["status"]}),
                    "body_bytes": actual["body_bytes"],
                    "latency_ms": round(actual["latency_ms"], 3),
                    "payload": actual["payload"],
                },
            })

        def first_params(label: str) -> dict[str, Any]:
            for mq in manifest_queries:
                if mq["generation"] == label:
                    return copy.deepcopy(mq["params"])
            fail("control_setup", f"no query for generation {label}")

        for label in pins:
            p = first_params(label)
            p["snapshot_id"] = WRONG_PIN
            record_control(f"wrong_pin_{label}", label, p, 409, "snapshot_mismatch")
            p2 = first_params(label)
            p2["snapshot_id"] = ""
            record_control(f"empty_pin_{label}", label, p2, 409, "snapshot_mismatch")
        if args.fixture == "special":
            a_params = first_params("A")
            record_control(
                "cross_pin_A_on_B", "B", a_params, 409, "snapshot_mismatch",
                server_generation="B",
            )
            b_params = first_params("B")
            record_control(
                "cross_pin_B_on_A", "A", b_params, 409, "snapshot_mismatch",
                server_generation="A",
            )

        for label in list(servers_state.keys()):
            state = servers_state[label]
            NAV.stop_server(state["proc"])
            state["warm_rss"] = state["sampler"].finish()

        # One sequential reopened pass per generation (not per-query OS cold).
        servers_public: list[dict[str, Any]] = []
        for gen in corpus_public["generations"]:
            label = gen["label"]
            proc, port, _health, start_wall = start_server(
                binary,
                scratch / f"index-{label.lower()}",
                source_dirs[label],
                pins[label],
                timeout=args.server_timeout,
                log_path=scratch / f"serve-{label.lower()}-reopened.log",
            )
            sampler = NAV.ResourceSampler(proc.pid)
            sampler.start()
            try:
                for mq in manifest_queries:
                    if mq["generation"] != label:
                        continue
                    qid = mq["query_id"]
                    res = result_by_qid[qid]
                    for seq in range(args.reopened):
                        actual = execute(port, mq["params"])
                        ok, msg = verify_actual(qid, actual)
                        if not ok:
                            errors.append(msg or f"reopened verification failed for {qid}")
                        event = make_event(qid, "reopened", seq, actual)
                        res["requests"].append(event)
            finally:
                NAV.stop_server(proc)
                reopened_rss = sampler.finish()
            servers_public.append({
                "generation": label,
                "pin": pins[label],
                "start_wall_s": round(servers_state[label]["start_wall_s"], 4),
                "warm_rss": servers_state[label]["warm_rss"],
                "reopened_sequential_pass": True,
                "reopened_sequential_pass_metrics": {
                    "start_wall_s": round(start_wall, 4),
                    "rss": reopened_rss,
                },
            })

        # HTTP summaries.
        for res in result_items:
            summary = {}
            for phase in ("warmup", "warm", "reopened"):
                events = [e for e in res["requests"] if e["phase"] == phase]
                summary[phase] = {
                    "n": len(events),
                    "errors": sum(1 for e in events if e["outcome"] == "error"),
                    "partial": sum(1 for e in events if e["partial"]),
                    "empty": sum(1 for e in events if e["empty"]),
                    **NAV.percentile_summary([e["latency_ms"] for e in events]),
                }
            res["summary"] = summary

        # Offline baseline SQL + candidate measurements per generation.
        def timed_samples(fn, warmup: int, count: int) -> tuple[list[float], list[float]]:
            warmup_ms: list[float] = []
            for _ in range(warmup):
                t0 = time.perf_counter()
                fn()
                warmup_ms.append(round((time.perf_counter() - t0) * 1000.0, 3))
            samples: list[float] = []
            for _ in range(count):
                t0 = time.perf_counter()
                fn()
                samples.append(round((time.perf_counter() - t0) * 1000.0, 3))
            return warmup_ms, samples

        for gen in corpus_public["generations"]:
            label = gen["label"]
            rows = generation_raw_rows[label]
            sqlite_path = scratch / f"index-{label.lower()}" / "generations" / pins[label] / "index.sqlite"
            session = SqliteReadSession(sqlite_path)
            ctypes_session: SqliteCtypesSession | None = None
            ctypes_error = ""
            try:
                ctypes_session = SqliteCtypesSession(sqlite_path)
            except Exception as exc:
                ctypes_error = str(exc)
            mem_before = process_memory_kb()
            t0 = time.perf_counter()
            cand = CandidatePathIndex(rows)
            init_ms = round((time.perf_counter() - t0) * 1000.0, 4)
            mem_after = process_memory_kb()
            rss_available = bool(
                mem_before.get("available") and mem_after.get("available")
                and isinstance(mem_before.get("rss_kb"), int)
                and isinstance(mem_after.get("rss_kb"), int)
            )
            candidate_index_public = {
                "generation": label,
                **cand.summary(),
                "init_ms": init_ms,
                "rss_available": rss_available,
                "rss_before_kb": mem_before.get("rss_kb") if rss_available else None,
                "rss_after_kb": mem_after.get("rss_kb") if rss_available else None,
                "rss_delta_kb": (
                    mem_after["rss_kb"] - mem_before["rss_kb"]
                    if rss_available else None
                ),
                "peak_rss_kb": mem_after.get("peak_rss_kb") if rss_available else None,
                "rss_method": mem_after.get("rss_method", ""),
            }
            gen["candidate_index"] = candidate_index_public
            try:
                for mq in manifest_queries:
                    if mq["generation"] != label:
                        continue
                    qid = mq["query_id"]
                    params = mq["params"]
                    expected = expected_by_qid[qid]
                    res = result_by_qid[qid]
                    pin = pins[label]
                    if expected["status"] != 200:
                        res["baseline_sql"] = {
                            "available": False,
                            "reason": "route validation error before SQLite query",
                            "plan": None,
                            "sql_limit": None,
                            "rows_returned": None,
                            "rows_sha256": None,
                            "vm_steps": None,
                            "progress_ticks": None,
                            "sqlite_version": session.sqlite_version,
                            "ctypes_sqlite_version": ctypes_session.version if ctypes_session else None,
                            "work_method": "not_executed",
                            "work_available": False,
                            "work_reason": "route validation error before SQLite query",
                            "warmup_ms": [],
                            "warm_samples_ms": [],
                            "summary": None,
                        }
                        res["candidate"] = {
                            "available": False,
                            "reason": "route validation error before candidate query",
                            "strategy": "not_run_error",
                            "fallback_reason": None,
                            "budget_exhausted": False,
                            "query_folded_bytes": None,
                            "query_trigram_count": None,
                            "postings_length_sum": None,
                            "rarest_posting_len": None,
                            "posting_intersection_checks": None,
                            "candidate_before_filter": None,
                            "exact_filter_checks": None,
                            "candidate_after_filter": None,
                            "returned_count": None,
                            "oracle_candidate_count": 0,
                            "candidate_recall": None,
                            "full_recall": None,
                            "result_equals_oracle": None,
                            "rows_sha256": None,
                            "warmup_ms": [],
                            "warm_samples_ms": [],
                            "summary": None,
                        }
                        continue

                    limit = effective_limit(params)
                    offset = effective_offset(params)
                    sql_limit = offset + limit + 1
                    pattern = sql_like_pattern_for_path(str(params.get("path", "")))
                    plan = session.query_plan(pattern, sql_limit)
                    ticks = session.progress_ticks(pattern, sql_limit)
                    rows_py = session.execute_rows(pattern, sql_limit)
                    rows_returned = len(rows_py)
                    fetched = [
                        {"path": r[0], "lang": r[1], "size": int(r[2]), "mtime": int(r[3])}
                        for r in rows_py
                    ]
                    payload_sql = page_from_fetched(
                        fetched, offset=offset, limit=limit, pin=pin
                    )
                    if payload_sql != expected["payload"]:
                        errors.append(f"offline SQL payload mismatch for {qid}")
                    rows_sha = canonical_digest(payload_sql)
                    vm_steps = None
                    ctypes_version = None
                    work_reason = ""
                    if ctypes_session is not None:
                        try:
                            rows_ctypes, vm_steps = ctypes_session.measure_vm_steps(
                                pattern, sql_limit
                            )
                            ctypes_version = ctypes_session.version
                            if rows_ctypes != rows_returned:
                                errors.append(f"ctypes SQL rows mismatch for {qid}")
                        except Exception as exc:
                            work_reason = f"ctypes VM step measurement failed: {exc}"
                            vm_steps = None
                    else:
                        work_reason = f"ctypes SQLite library unavailable: {ctypes_error}"
                    warmup_ms, warm_samples_ms = timed_samples(
                        lambda: build_sql_payload(session.conn, params, pin),
                        args.offline_warmup,
                        args.offline_samples,
                    )
                    baseline_public = {
                        "available": True,
                        "reason": "",
                        "plan": plan,
                        "sql_limit": sql_limit,
                        "rows_returned": rows_returned,
                        "rows_sha256": rows_sha,
                        "vm_steps": vm_steps,
                        "progress_ticks": ticks,
                        "sqlite_version": session.sqlite_version,
                        "ctypes_sqlite_version": ctypes_version,
                        "work_method": "sqlite3_stmt_status_vm_step+progress_handler_n1",
                        "work_available": vm_steps is not None,
                        "work_reason": work_reason,
                        "warmup_ms": warmup_ms,
                        "warm_samples_ms": warm_samples_ms,
                        "summary": percentile_summary(warm_samples_ms),
                    }
                    res["baseline_sql"] = baseline_public

                    cand_payload, cand_work, cand_matches = cand.query(params, pin)
                    if cand_payload != expected["payload"]:
                        errors.append(f"candidate payload mismatch for {qid}")
                    if cand_matches != expected["candidate_count"]:
                        errors.append(f"candidate recall mismatch for {qid}")
                    cand_digest = canonical_digest(cand_payload)
                    c_warm, c_samples = timed_samples(
                        lambda: cand.query(params, pin),
                        args.offline_warmup,
                        args.offline_samples,
                    )
                    denom = int(expected["candidate_count"])
                    after = int(cand_work["candidate_after_filter"])
                    recall = (after / denom) if denom > 0 else None
                    full_recall = bool(
                        after == denom
                        and cand_matches == denom
                        and cand_payload == expected["payload"]
                        and cand_digest == canonical_digest(expected["payload"])
                    )
                    if not full_recall:
                        errors.append(f"candidate full recall failed for {qid}")
                    res["candidate"] = {
                        "available": True,
                        "reason": "",
                        **cand_work,
                        "oracle_candidate_count": denom,
                        "candidate_recall": recall,
                        "full_recall": full_recall,
                        "result_equals_oracle": cand_payload == expected["payload"],
                        "rows_sha256": cand_digest,
                        "warmup_ms": c_warm,
                        "warm_samples_ms": c_samples,
                        "summary": percentile_summary(c_samples),
                    }
            finally:
                session.close()
                if ctypes_session is not None:
                    ctypes_session.close()
                del cand
                gc.collect()

        # Read-only index fingerprint after HTTP + offline read-only queries.
        index_fp_after = {
            label: index_fingerprint(scratch / f"index-{label.lower()}")
            for label in pins
        }
        for idx in indexes_public:
            label = idx["generation"]
            idx["read_only_unchanged"] = index_fp_before[label] == index_fp_after[label]
            if not idx["read_only_unchanged"]:
                errors.append(f"index {label} changed during read-only benchmark")

        # Git worktree/dirty checks for real Git fixtures.
        if git_repo_dir is not None:
            dirty_after = bool(git_status_porcelain(git_repo_dir).strip())
            worktree_after = worktree_digest(git_repo_dir)
            unchanged = worktree_after == git_worktree_before
            for gen in corpus_public["generations"]:
                gen["git_dirty_before"] = bool(git_dirty_before)
                gen["git_dirty_after"] = dirty_after
                gen["worktree_unchanged"] = bool(unchanged)
            if dirty_after or not unchanged:
                errors.append("Git fixture worktree/dirty state changed during benchmark")

        # Recall summary.
        def recall_agg(items: list[tuple[dict[str, Any], dict[str, Any]]]) -> dict[str, Any]:
            status200 = [x for x in items if x[0]["_expected_status"] == 200]
            denom = sum(int(x[1]["candidate"]["oracle_candidate_count"]) for x in status200)
            num = sum(int(x[1]["candidate"]["candidate_after_filter"]) for x in status200)
            return {
                "query_count": len(items),
                "queries_status_200": len(status200),
                "queries_error": len(items) - len(status200),
                "queries_with_positive_denominator": sum(
                    1 for x in status200 if x[1]["candidate"]["oracle_candidate_count"] > 0
                ),
                "oracle_candidate_denominator": denom,
                "candidate_after_filter_numerator": num,
                "candidate_recall_rate": (num / denom) if denom else None,
                "queries_full_recall": sum(
                    1 for x in status200 if x[1]["candidate"]["full_recall"] is True
                ),
                "budget_exhausted_count": sum(
                    1 for x in items
                    if x[1]["candidate"].get("budget_exhausted") is True
                ),
                "partial_queries": sum(
                    1 for x in status200 if x[1]["oracle"]["expected_complete"] is False
                ),
                "empty_queries": sum(
                    1 for x in status200 if x[1]["oracle"]["expected_empty"] is True
                ),
            }

        recall_items = []
        for mq in manifest_queries:
            qid = mq["query_id"]
            mq_for_agg = dict(mq)
            mq_for_agg["_expected_status"] = expected_by_qid[qid]["status"]
            recall_items.append((mq_for_agg, result_by_qid[qid]))
        categories = sorted({mq["category"] for mq in manifest_queries})
        recall_summary = {
            "overall": recall_agg(recall_items),
            "categories": [
                {
                    "category": cat,
                    **recall_agg([x for x in recall_items if x[0]["category"] == cat]),
                }
                for cat in categories
            ],
        }

        gen_bindings = [
            {
                "label": g["label"],
                "pin": g["pin"],
                "files": g["files"],
                "paths_sha256": g["paths_sha256"],
                "metadata_sha256": g["metadata_sha256"],
            }
            for g in corpus_public["generations"]
        ]
        bindings = {
            "binary_sha256": identity["binary_sha256"],
            "repo_commit": identity["repo_commit"],
            "index_format": identity["index_format"],
            "harness_sha256": identity["harness_sha256"],
            "primary_generation": primary_label,
            "corpus_files": corpus_public["files"],
            "corpus_paths_sha256": corpus_public["paths_sha256"],
            "corpus_metadata_sha256": corpus_public["metadata_sha256"],
            "generations": gen_bindings,
            "warmup_requests": args.warmup,
            "measured_warm_requests": args.samples,
            "reopened_requests": args.reopened,
            "offline_warmup_repeats": args.offline_warmup,
            "offline_measured_repeats": args.offline_samples,
        }
        query_manifest = {
            "schema_version": SCHEMA_VERSION,
            "queries": manifest_queries,
            "bindings": bindings,
            "digest_sha256": canonical_digest(
                {
                    "schema_version": SCHEMA_VERSION,
                    "queries": manifest_queries,
                    "bindings": bindings,
                }
            ),
        }
        limitations = [
            "offline in-memory trigram candidate experiment only; no production route/SQL/index/schema/cache changes",
            "synthetic corpus is the fixed #256 generator path corpus, not AOSP or a real repository distribution",
            "Linux corpus is only the public v6.12 seven-file kernel/sched slice; not a full tree",
            "candidate full recall is required; short queries and NUL queries use full-path fallback; no budget_exhausted outcome is allowed",
            "offline core timings are in-process work and are NOT HTTP/Web latency improvements; HTTP and offline phases are reported separately",
            "warmup, measured warm and one sequential reopened pass per generation are separate; reopened is not per-query OS cold",
            "no latency SLO, pass threshold or forced positive-gain claim",
            "1M is preflight-only unless explicit --allow-1m opt-in; no 1M measurements were claimed",
            "legacy files route does not expose public work; baseline SQLite work is measured read-only offline and its availability is recorded explicitly",
        ]
        status = "success" if not errors else "failed"
        report: dict[str, Any] = {
            "schema_version": SCHEMA_VERSION,
            "kind": KIND,
            "status": status,
            "identity": identity,
            "environment": env_public,
            "measurement": measurement_public,
            "corpus": corpus_public,
            "query_manifest": query_manifest,
            "indexes": indexes_public,
            "builds": builds_public,
            "servers": servers_public,
            "queries": result_items,
            "controls": controls,
            "recall_summary": recall_summary,
            "limitations": limitations,
            "redaction": {
                "allowlist_version": 1,
                "allowlist_ok": True,
                "forbidden_hits": [],
                "absolute_path_scan_ok": True,
                "self_check": "passed",
            },
        }
        forbidden_markers = [
            str(repo_root),
            str(out),
            str(scratch),
            str(Path.home()),
        ]
        try:
            report["redaction"] = redaction_section(report, forbidden_markers)
            report["status"] = "success" if not errors else "failed"
        except BenchError as exc:
            report["status"] = "failed"
            report["redaction"] = {
                "allowlist_version": 1,
                "allowlist_ok": False,
                "forbidden_hits": [exc.code],
                "absolute_path_scan_ok": False,
                "self_check": "failed",
            }
            write_json_atomic(out / "report.json", report)
            fail(exc.code, exc.message)
        write_json_atomic(out / "report.json", report)
        if errors:
            for err in errors[:20]:
                print(f"benchmark error: {err}", file=sys.stderr)
            print(f"report written with status=failed: {out / 'report.json'}", file=sys.stderr)
            return 1
        if not args.keep:
            shutil.rmtree(scratch, ignore_errors=True)
        print(out / "report.json")
        return 0
    finally:
        pass


# ---------------------------------------------------------------------------
# Offline verifier
# ---------------------------------------------------------------------------


def _fixture_commit_expected(
    fixture_kind: str, variant: str | None, label: str
) -> str | None:
    if fixture_kind == KIND_LINUX:
        return LINUX_EXPECTED_COMMIT
    if fixture_kind == KIND_SPECIAL and variant in SPECIAL_EXPECTED_COMMITS:
        return SPECIAL_EXPECTED_COMMITS[variant].get(label)
    return None


def _expected_controls(
    fixture_kind: str,
    frozen_queries: list[dict[str, Any]],
    gen_by_label: dict[str, dict[str, Any]],
) -> dict[str, dict[str, Any]]:
    first: dict[str, dict[str, Any]] = {}
    for mq in frozen_queries:
        label = mq["generation"]
        if label not in first:
            first[label] = copy.deepcopy(mq["params"])
    expected: dict[str, dict[str, Any]] = {}
    for label in gen_by_label:
        p = copy.deepcopy(first[label])
        p["snapshot_id"] = WRONG_PIN
        expected[f"wrong_pin_{label}"] = {
            "generation": label,
            "route": ROUTE,
            "params": p,
            "expected_status": 409,
            "expected_code": "snapshot_mismatch",
        }
        p2 = copy.deepcopy(first[label])
        p2["snapshot_id"] = ""
        expected[f"empty_pin_{label}"] = {
            "generation": label,
            "route": ROUTE,
            "params": p2,
            "expected_status": 409,
            "expected_code": "snapshot_mismatch",
        }
    if fixture_kind == KIND_SPECIAL:
        expected["cross_pin_A_on_B"] = {
            "generation": "B",
            "route": ROUTE,
            "params": copy.deepcopy(first["A"]),
            "expected_status": 409,
            "expected_code": "snapshot_mismatch",
        }
        expected["cross_pin_B_on_A"] = {
            "generation": "A",
            "route": ROUTE,
            "params": copy.deepcopy(first["B"]),
            "expected_status": 409,
            "expected_code": "snapshot_mismatch",
        }
    return expected


def _verify_samples_and_summary(
    obj: dict[str, Any],
    measurement: dict[str, Any],
    context: str,
    code: str,
) -> None:
    warmup = obj["warmup_ms"]
    samples = obj["warm_samples_ms"]
    _require(
        isinstance(warmup, list) and isinstance(samples, list),
        code,
        f"{context} samples must be lists",
    )
    _require(
        len(warmup) == measurement["offline_warmup_repeats"]
        and len(samples) == measurement["offline_measured_repeats"],
        code,
        f"{context} offline sample counts mismatch",
    )
    _require(
        all(
            isinstance(x, (int, float))
            and not isinstance(x, bool)
            and math.isfinite(float(x))
            and float(x) >= 0
            for x in warmup
        )
        and all(
            isinstance(x, (int, float))
            and not isinstance(x, bool)
            and math.isfinite(float(x))
            and float(x) >= 0
            for x in samples
        ),
        code,
        f"{context} offline latency invalid",
    )
    _exact_keys(
        obj["summary"],
        {"p50_ms", "p95_ms", "max_ms"},
        code,
        f"{context}.summary",
    )
    _require(
        obj["summary"] == percentile_summary(samples),
        code,
        f"{context} offline summary mismatch",
    )


def _verify_rss_public(rss: Any, context: str) -> None:
    _exact_keys(
        rss,
        {
            "sampled", "sample_count", "rss_samples_kb", "rss_start_kb",
            "rss_peak_kb", "rss_end_kb", "sampling_note",
        },
        "server_resource_invalid",
        context,
    )
    samples = rss["rss_samples_kb"]
    _require(
        isinstance(rss["sampled"], bool)
        and isinstance(samples, list)
        and isinstance(rss["sample_count"], int)
        and not isinstance(rss["sample_count"], bool)
        and rss["sample_count"] == len(samples)
        and isinstance(rss["sampling_note"], str)
        and rss["sampling_note"],
        "server_resource_invalid",
        f"{context} rss shape",
    )
    if rss["sampled"]:
        _require(
            samples
            and all(isinstance(x, int) and not isinstance(x, bool) and x > 0 for x in samples)
            and rss["rss_start_kb"] == samples[0]
            and rss["rss_end_kb"] == samples[-1]
            and rss["rss_peak_kb"] == max(samples),
            "server_resource_invalid",
            f"{context} sampled RSS mismatch",
        )
    else:
        _require(
            not samples
            and rss["rss_start_kb"] is None
            and rss["rss_peak_kb"] is None
            and rss["rss_end_kb"] is None,
            "server_resource_invalid",
            f"{context} unsampled RSS not empty",
        )


def _reconstruct_corpus(report: dict[str, Any]) -> dict[str, Any]:
    corpus = report["corpus"]
    _require(isinstance(corpus, dict), "corpus_invalid", "corpus must be object")
    _exact_keys(
        corpus,
        {
            "fixture_id", "kind", "primary_generation", "files", "paths_sha256",
            "metadata_sha256", "generator", "upstream", "special_variant",
            "generations",
        },
        "corpus_invalid",
        "corpus",
    )
    fixture_kind = corpus["kind"]
    _require(
        fixture_kind in (KIND_SYNTHETIC, KIND_LINUX, KIND_SPECIAL),
        "corpus_invalid",
        "unsupported corpus kind",
    )
    fixture_id = KIND_TO_FIXTURE[fixture_kind]
    _require(corpus["fixture_id"] == fixture_id, "corpus_invalid", "fixture_id mismatch")
    generations = corpus["generations"]
    _require(
        isinstance(generations, list) and generations,
        "corpus_invalid",
        "generations missing",
    )
    expected_labels = ["A", "B"] if fixture_kind == KIND_SPECIAL else ["serving"]
    _require(
        [g.get("label") for g in generations] == expected_labels,
        "corpus_invalid",
        "generation labels/order mismatch",
    )
    variant = corpus["special_variant"]
    if fixture_kind == KIND_SPECIAL:
        _require(variant in SPECIAL_VARIANTS, "corpus_invalid", "special variant invalid")
    else:
        _require(variant is None, "corpus_invalid", "unexpected special variant")
    generator = corpus["generator"]
    if fixture_kind == KIND_SYNTHETIC:
        _exact_keys(
            generator,
            {"name", "version", "seed", "files_requested"},
            "corpus_invalid",
            "generator",
        )
        _require(
            generator["name"] == HARNESS_NAME
            and generator["version"] == SYNTHETIC_GENERATOR_VERSION
            and isinstance(generator["seed"], int)
            and not isinstance(generator["seed"], bool)
            and generator["seed"] >= 0
            and isinstance(generator["files_requested"], int)
            and not isinstance(generator["files_requested"], bool)
            and generator["files_requested"] >= 64,
            "corpus_invalid",
            "generator fields invalid",
        )
    else:
        _require(generator is None, "corpus_invalid", "unexpected generator")
    upstream = corpus["upstream"]
    if fixture_kind == KIND_LINUX:
        _exact_keys(
            upstream,
            {
                "repository", "tag", "commit", "source_template", "file_count",
                "total_bytes", "files",
            },
            "corpus_invalid",
            "linux upstream",
        )
        _require(
            upstream["repository"] == NAV.LINUX_SLICE_REPOSITORY
            and upstream["tag"] == NAV.LINUX_SLICE_TAG
            and upstream["commit"] == NAV.LINUX_SLICE_COMMIT
            and upstream["source_template"] == NAV.LINUX_SLICE_SOURCE_TEMPLATE
            and upstream["file_count"] == len(NAV.LINUX_SLICE_FILES)
            and upstream["total_bytes"] == NAV.LINUX_SLICE_TOTAL_BYTES
            and isinstance(upstream["files"], list)
            and len(upstream["files"]) == len(NAV.LINUX_SLICE_FILES),
            "corpus_invalid",
            "linux upstream provenance mismatch",
        )
        for got, want in zip(upstream["files"], NAV.LINUX_SLICE_FILES):
            _exact_keys(
                got,
                {"path", "bytes", "sha256", "git_blob_sha1"},
                "corpus_invalid",
                "linux upstream file",
            )
            _require(
                got["path"] == want["path"]
                and got["bytes"] == want["bytes"]
                and got["sha256"] == want["sha256"]
                and got["git_blob_sha1"] == want["git_blob_sha1"],
                "corpus_invalid",
                "linux upstream file mismatch",
            )
    else:
        _require(upstream is None, "corpus_invalid", "unexpected upstream")

    rows_by_label: dict[str, list[dict[str, Any]]] = {}
    entries_by_label: dict[str, list[dict[str, Any]]] = {}
    commits: dict[str, str] = {}
    for gen in generations:
        _require(isinstance(gen, dict), "corpus_invalid", "generation invalid")
        label = gen["label"]
        if fixture_kind == KIND_SYNTHETIC:
            _exact_keys(
                gen,
                {
                    "label", "files", "pin", "paths_sha256", "metadata_sha256",
                    "raw_sqlite", "candidate_index",
                },
                "corpus_invalid",
                "synthetic generation",
            )
            files = generator["files_requested"]
            _require(
                gen["files"] == files
                and isinstance(gen["files"], int)
                and not isinstance(gen["files"], bool),
                "scale_mismatch",
                "synthetic files mismatch",
            )
            _require(isinstance(gen["pin"], str) and gen["pin"], "corpus_invalid", "pin invalid")
            seen = set()
            rows = []
            for index in range(files):
                path = NAV.synthetic_path_for(index)
                if path in seen:
                    raise VerificationError("corpus_invalid", "synthetic path collision")
                seen.add(path)
                text = NAV.synthetic_content_for(index, generator["seed"])
                rows.append({
                    "path": path,
                    "lang": "c",
                    "size": len(text.encode("utf-8")),
                    "mtime": NAV.synthetic_mtime_for(index),
                })
            rows.sort(key=lambda r: r["path"].encode("utf-8"))
        elif fixture_kind == KIND_LINUX:
            _exact_keys(
                gen,
                {
                    "label", "files", "pin", "paths_sha256", "metadata_sha256",
                    "commit", "entries", "raw_sqlite", "git_dirty_before",
                    "git_dirty_after", "worktree_unchanged", "candidate_index",
                },
                "corpus_invalid",
                "linux generation",
            )
            _require(isinstance(gen["pin"], str) and gen["pin"], "corpus_invalid", "pin invalid")
            _require(
                isinstance(gen["commit"], str)
                and re.fullmatch(r"[0-9a-f]{40}", gen["commit"]) is not None,
                "corpus_invalid",
                "commit invalid",
            )
            expected_commit = _fixture_commit_expected(fixture_kind, variant, label)
            if expected_commit is not None:
                _require(
                    gen["commit"] == expected_commit,
                    "corpus_invalid",
                    "linux git commit mismatch",
                )
            _require(
                gen["git_dirty_before"] is False
                and gen["git_dirty_after"] is False
                and gen["worktree_unchanged"] is True,
                "corpus_invalid",
                "linux git dirty/worktree invariant mismatch",
            )
            entries = gen["entries"]
            _require(isinstance(entries, list), "corpus_invalid", "entries missing")
            want_by_path = {f["path"]: f for f in NAV.LINUX_SLICE_FILES}
            _require(len(entries) == len(want_by_path), "scale_mismatch", "linux entries count")
            mtimes = linux_mtime_map(list(want_by_path))
            seen_paths = set()
            rows = []
            for entry in entries:
                _exact_keys(
                    entry,
                    {"path", "lang", "size", "mtime", "sha256", "text", "git_blob_sha1"},
                    "corpus_invalid",
                    "linux entry",
                )
                path = entry["path"]
                want = want_by_path.get(path)
                _require(want is not None and path not in seen_paths, "corpus_invalid", "linux unexpected/duplicate path")
                seen_paths.add(path)
                _require(isinstance(entry["text"], str), "corpus_invalid", "linux entry text invalid")
                data = entry["text"].encode("utf-8")
                _require(
                    entry["lang"] == want["lang"]
                    and entry["size"] == want["bytes"] == len(data)
                    and entry["sha256"] == want["sha256"] == hashlib.sha256(data).hexdigest()
                    and entry["git_blob_sha1"] == want["git_blob_sha1"] == git_blob_sha1(data)
                    and entry["mtime"] == mtimes[path],
                    "corpus_invalid",
                    "linux entry metadata/content mismatch",
                )
                rows.append({
                    "path": path,
                    "lang": entry["lang"],
                    "size": entry["size"],
                    "mtime": entry["mtime"],
                })
            _require(
                [e["path"] for e in entries] == sorted(seen_paths, key=lambda p: p.encode("utf-8")),
                "corpus_invalid",
                "linux entries not sorted",
            )
            rows.sort(key=lambda r: r["path"].encode("utf-8"))
            entries_by_label[label] = entries
            commits[label] = gen["commit"]
        else:
            _exact_keys(
                gen,
                {
                    "label", "files", "pin", "paths_sha256", "metadata_sha256",
                    "commit", "entries", "raw_sqlite", "git_dirty_before",
                    "git_dirty_after", "worktree_unchanged", "candidate_index",
                },
                "corpus_invalid",
                "special generation",
            )
            _require(isinstance(gen["pin"], str) and gen["pin"], "corpus_invalid", "pin invalid")
            _require(
                isinstance(gen["commit"], str)
                and re.fullmatch(r"[0-9a-f]{40}", gen["commit"]) is not None,
                "corpus_invalid",
                "commit invalid",
            )
            expected_commit = _fixture_commit_expected(fixture_kind, variant, label)
            if expected_commit is not None:
                _require(gen["commit"] == expected_commit, "corpus_invalid", "special commit mismatch")
            _require(
                gen["git_dirty_before"] is False
                and gen["git_dirty_after"] is False
                and gen["worktree_unchanged"] is True,
                "corpus_invalid",
                "special git dirty/worktree invariant mismatch",
            )
            expected_texts = special_files_for(variant, label)
            mtimes = special_mtime_map(variant, label, list(expected_texts))
            entries = gen["entries"]
            _require(isinstance(entries, list), "corpus_invalid", "entries missing")
            _require(
                len(entries) == len(expected_texts),
                "scale_mismatch",
                "special entries count mismatch",
            )
            seen_paths = set()
            rows = []
            for entry in entries:
                _exact_keys(
                    entry,
                    {"path", "lang", "size", "mtime", "sha256", "text", "git_blob_sha1"},
                    "corpus_invalid",
                    "special entry",
                )
                path = entry["path"]
                _require(path in expected_texts and path not in seen_paths, "corpus_invalid", "special path mismatch")
                seen_paths.add(path)
                data = expected_texts[path].encode("utf-8")
                _require(
                    entry["text"] == expected_texts[path]
                    and entry["lang"] == special_lang_for_path(path)
                    and entry["size"] == len(data)
                    and entry["mtime"] == mtimes[path]
                    and entry["sha256"] == hashlib.sha256(data).hexdigest()
                    and entry["git_blob_sha1"] == git_blob_sha1(data),
                    "corpus_invalid",
                    "special entry content/metadata mismatch",
                )
                rows.append({
                    "path": path,
                    "lang": entry["lang"],
                    "size": entry["size"],
                    "mtime": entry["mtime"],
                })
            _require(
                [e["path"] for e in entries] == sorted(expected_texts, key=lambda p: p.encode("utf-8")),
                "corpus_invalid",
                "special entries not sorted",
            )
            rows.sort(key=lambda r: r["path"].encode("utf-8"))
            entries_by_label[label] = entries
            commits[label] = gen["commit"]
        _require(isinstance(gen["files"], int) and gen["files"] == len(rows), "scale_mismatch", "generation files mismatch")
        expected_raw = raw_sqlite_public(rows)
        _require(
            gen["paths_sha256"] == expected_raw["paths_sha256"]
            and gen["metadata_sha256"] == expected_raw["metadata_sha256"]
            and gen["raw_sqlite"] == expected_raw,
            "raw_oracle_mismatch",
            f"generation {label} raw SQLite/path facts mismatch",
        )
        rows_by_label[label] = rows

    primary = corpus["primary_generation"]
    _require(primary in rows_by_label, "corpus_invalid", "primary_generation invalid")
    _require(
        corpus["files"] == len(rows_by_label[primary])
        and corpus["paths_sha256"] == raw_sqlite_public(rows_by_label[primary])["paths_sha256"]
        and corpus["metadata_sha256"] == raw_sqlite_public(rows_by_label[primary])["metadata_sha256"],
        "scale_mismatch",
        "corpus top-level primary scale/digest mismatch",
    )
    if fixture_kind == KIND_SPECIAL:
        a_paths = {r["path"] for r in rows_by_label["A"]}
        b_paths = {r["path"] for r in rows_by_label["B"]}
        _require(
            "rename/old_name.c" in a_paths
            and "rename/old_name.c" not in b_paths
            and "rename/new_name.c" in b_paths
            and "added/extra.c" in b_paths
            and "rename/new_name.c" not in a_paths,
            "corpus_invalid",
            "special A/B rename/added relation missing",
        )
        a_same = next(e for e in entries_by_label["A"] if e["path"] == "same_path.c")
        b_same = next(e for e in entries_by_label["B"] if e["path"] == "same_path.c")
        _require(
            a_same["text"] != b_same["text"]
            and a_same["size"] != b_same["size"]
            and a_same["mtime"] != b_same["mtime"],
            "corpus_invalid",
            "special same_path metadata/content change missing",
        )
    elif fixture_kind == KIND_LINUX:
        _require(
            isinstance(commits.get("serving"), str)
            and re.fullmatch(r"[0-9a-f]{40}", commits["serving"]) is not None,
            "corpus_invalid",
            "linux commit missing",
        )
    return {
        "fixture_kind": fixture_kind,
        "variant": variant,
        "generations": [
            {
                "label": g["label"],
                "pin": g["pin"],
                "files": g["files"],
                "entries": entries_by_label.get(g["label"]),
                "commit": commits.get(g["label"]),
            }
            for g in generations
        ],
        "rows_by_label": rows_by_label,
    }


def verify_report(
    report: Any,
    *,
    expect_binary_sha256: str | None = None,
    expect_commit: str | None = None,
    forbidden_markers: list[str] | tuple[str, ...] = (),
    script_path: Path | None = None,
) -> dict[str, Any]:
    _require(isinstance(report, dict), "schema_error", "report must be JSON object")
    try:
        check_public_allowlist_and_redaction(report, forbidden_markers)
    except BenchError as exc:
        raise VerificationError(exc.code, exc.message) from exc
    _exact_keys(
        report,
        {
            "schema_version", "kind", "status", "identity", "environment",
            "measurement", "corpus", "query_manifest", "indexes", "builds",
            "servers", "queries", "controls", "recall_summary", "limitations",
            "redaction",
        },
        "schema_error",
        "top-level report",
    )
    _require(report["schema_version"] == SCHEMA_VERSION, "schema_error", "schema_version")
    _require(report["kind"] == KIND, "schema_error", "kind mismatch")
    _require(report["status"] == "success", "status_not_success", "status not success")

    identity = report["identity"]
    _exact_keys(
        identity,
        {
            "repo_commit", "repo_dirty", "tool_version", "index_format",
            "binary_sha256", "binary_bytes", "harness_sha256",
            "build_fingerprint_sha256",
        },
        "identity_mismatch",
        "identity",
    )
    _require(
        isinstance(identity["repo_commit"], str)
        and re.fullmatch(r"[0-9a-f]{40}", identity["repo_commit"]) is not None
        and identity["repo_dirty"] == "false"
        and isinstance(identity["tool_version"], str)
        and isinstance(identity["binary_sha256"], str)
        and re.fullmatch(r"[0-9a-f]{64}", identity["binary_sha256"]) is not None
        and isinstance(identity["binary_bytes"], int)
        and not isinstance(identity["binary_bytes"], bool)
        and identity["binary_bytes"] > 0
        and isinstance(identity["index_format"], int)
        and not isinstance(identity["index_format"], bool)
        and identity["index_format"] > 0,
        "identity_mismatch",
        "identity fields invalid",
    )
    actual_script = script_path or SCRIPT_PATH
    _require(
        identity["harness_sha256"] == NAV.sha256_file(actual_script),
        "harness_hash_mismatch",
        "harness_sha256 mismatch",
    )
    body = {k: v for k, v in identity.items() if k != "build_fingerprint_sha256"}
    _require(
        identity["build_fingerprint_sha256"] == canonical_digest(body),
        "identity_mismatch",
        "build_fingerprint_sha256 mismatch",
    )
    if expect_binary_sha256 is not None:
        _require(identity["binary_sha256"] == expect_binary_sha256, "binary_mismatch", "binary pin mismatch")
    if expect_commit is not None:
        _require(identity["repo_commit"] == expect_commit, "commit_mismatch", "commit pin mismatch")

    env = report["environment"]
    _exact_keys(
        env,
        {
            "platform", "kernel", "machine", "cpu_model", "cpu_count",
            "ram_total_kb", "disk_free_bytes", "disk_total_bytes", "python",
        },
        "schema_error",
        "environment",
    )
    _require(
        all(isinstance(env[k], str) and env[k] for k in ("platform", "kernel", "machine", "python"))
        and (env["cpu_model"] is None or isinstance(env["cpu_model"], str))
        and isinstance(env["cpu_count"], int)
        and not isinstance(env["cpu_count"], bool)
        and env["cpu_count"] > 0
        and (
            env["ram_total_kb"] is None
            or (
                isinstance(env["ram_total_kb"], int)
                and not isinstance(env["ram_total_kb"], bool)
                and env["ram_total_kb"] > 0
            )
        )
        and isinstance(env["disk_free_bytes"], int)
        and not isinstance(env["disk_free_bytes"], bool)
        and env["disk_free_bytes"] >= 0
        and isinstance(env["disk_total_bytes"], int)
        and not isinstance(env["disk_total_bytes"], bool)
        and env["disk_total_bytes"] >= env["disk_free_bytes"],
        "schema_error",
        "environment invalid",
    )

    measurement = report["measurement"]
    _exact_keys(
        measurement,
        {
            "warmup_requests", "measured_warm_requests", "reopened_requests",
            "reopened_sequential_pass", "http_timeout_s", "latency_unit",
            "percentile_method", "warm_reopened_separated",
            "offline_warmup_repeats", "offline_measured_repeats",
            "offline_warm_separated",
        },
        "measurement_invalid",
        "measurement",
    )
    _require(
        isinstance(measurement["warmup_requests"], int)
        and not isinstance(measurement["warmup_requests"], bool)
        and measurement["warmup_requests"] >= 1
        and isinstance(measurement["measured_warm_requests"], int)
        and not isinstance(measurement["measured_warm_requests"], bool)
        and measurement["measured_warm_requests"] >= MIN_WARM_SAMPLES
        and isinstance(measurement["reopened_requests"], int)
        and not isinstance(measurement["reopened_requests"], bool)
        and measurement["reopened_requests"] >= 1
        and measurement["reopened_sequential_pass"] is True
        and measurement["warm_reopened_separated"] is True
        and isinstance(measurement["offline_warmup_repeats"], int)
        and not isinstance(measurement["offline_warmup_repeats"], bool)
        and measurement["offline_warmup_repeats"] >= 1
        and isinstance(measurement["offline_measured_repeats"], int)
        and not isinstance(measurement["offline_measured_repeats"], bool)
        and measurement["offline_measured_repeats"] >= MIN_OFFLINE_SAMPLES
        and measurement["offline_warm_separated"] is True,
        "measurement_invalid",
        "measurement counts/flags invalid",
    )
    _require(
        isinstance(measurement["http_timeout_s"], (int, float))
        and not isinstance(measurement["http_timeout_s"], bool)
        and math.isfinite(float(measurement["http_timeout_s"]))
        and measurement["http_timeout_s"] > 0
        and measurement["latency_unit"] == "ms"
        and measurement["percentile_method"] == "nearest_rank",
        "measurement_invalid",
        "measurement units/timeout invalid",
    )
    timeout_ms = float(measurement["http_timeout_s"]) * 1000.0

    reconstructed = _reconstruct_corpus(report)
    fixture_kind = reconstructed["fixture_kind"]
    variant = reconstructed["variant"]
    rows_by_label = reconstructed["rows_by_label"]
    gen_by_label = {g["label"]: g for g in reconstructed["generations"]}
    primary_label = report["corpus"]["primary_generation"]
    _require(primary_label in gen_by_label, "corpus_invalid", "primary_generation invalid")

    # Candidate index deterministic summary + RSS/init validation.
    candidate_objects: dict[str, CandidatePathIndex] = {}
    for gen in report["corpus"]["generations"]:
        label = gen["label"]
        cand = CandidatePathIndex(rows_by_label[label])
        candidate_objects[label] = cand
        ci = gen["candidate_index"]
        _exact_keys(
            ci,
            {
                "generation", "algorithm", "paths", "path_bytes", "folded_bytes",
                "unique_trigrams", "posting_count", "posting_bytes",
                "metadata_bytes", "logical_bytes", "persistent_extra_bytes",
                "init_ms", "rss_available", "rss_before_kb", "rss_after_kb",
                "rss_delta_kb", "peak_rss_kb", "rss_method",
            },
            "candidate_index_invalid",
            f"candidate_index[{label}]",
        )
        expected_summary = cand.summary()
        _require(
            ci["generation"] == label
            and ci["algorithm"] == expected_summary["algorithm"]
            and all(
                ci[k] == expected_summary[k]
                for k in (
                    "paths", "path_bytes", "folded_bytes", "unique_trigrams",
                    "posting_count", "posting_bytes", "metadata_bytes",
                    "logical_bytes", "persistent_extra_bytes",
                )
            )
            and ci["persistent_extra_bytes"] == 0,
            "candidate_index_invalid",
            f"candidate_index[{label}] deterministic summary mismatch",
        )
        _require(
            isinstance(ci["init_ms"], (int, float))
            and not isinstance(ci["init_ms"], bool)
            and math.isfinite(float(ci["init_ms"]))
            and float(ci["init_ms"]) > 0,
            "candidate_index_invalid",
            f"candidate_index[{label}] init_ms invalid",
        )
        _require(
            isinstance(ci["rss_available"], bool)
            and isinstance(ci["rss_method"], str)
            and ci["rss_method"],
            "candidate_index_invalid",
            f"candidate_index[{label}] rss flags invalid",
        )
        if ci["rss_available"]:
            _require(
                all(
                    isinstance(ci[k], int) and not isinstance(ci[k], bool) and ci[k] >= 0
                    for k in ("rss_before_kb", "rss_after_kb", "rss_delta_kb", "peak_rss_kb")
                )
                and ci["rss_delta_kb"] == ci["rss_after_kb"] - ci["rss_before_kb"]
                and ci["peak_rss_kb"] >= max(ci["rss_before_kb"], ci["rss_after_kb"]),
                "candidate_index_invalid",
                f"candidate_index[{label}] RSS arithmetic mismatch",
            )
        else:
            _require(
                all(
                    ci[k] is None
                    for k in ("rss_before_kb", "rss_after_kb", "rss_delta_kb", "peak_rss_kb")
                ),
                "candidate_index_invalid",
                f"candidate_index[{label}] unavailable RSS not null",
            )

    # Indexes / builds / servers.
    indexes = report["indexes"]
    builds = report["builds"]
    servers = report["servers"]
    _require(
        isinstance(indexes, list) and isinstance(builds, list) and isinstance(servers, list)
        and len(indexes) == len(report["corpus"]["generations"])
        == len(builds) == len(servers),
        "scale_mismatch",
        "indexes/builds/servers coverage mismatch",
    )
    index_by_label: dict[str, dict[str, Any]] = {}
    for idx in indexes:
        _require(isinstance(idx, dict), "index_invalid", "index item invalid")
        _exact_keys(
            idx,
            {
                "generation", "pin", "format", "extractor_version", "files",
                "symbols", "refs", "index_dir_bytes", "generation_dir_bytes",
                "facts_bytes", "facts_files", "other_bytes", "generation_files",
                "manifest_files", "manifest_symbols", "manifest_refs",
                "raw_rows_match_oracle", "read_only_unchanged",
            },
            "index_invalid",
            "index item",
        )
        label = idx["generation"]
        _require(label in gen_by_label and label not in index_by_label, "index_invalid", "index generation invalid")
        index_by_label[label] = idx
        _require(idx["pin"] == gen_by_label[label]["pin"], "identity_mismatch", "index pin mismatch")
        _require(idx["format"] == identity["index_format"], "index_invalid", "index format mismatch")
        _require(
            isinstance(idx["extractor_version"], int)
            and not isinstance(idx["extractor_version"], bool)
            and idx["extractor_version"] > 0,
            "index_invalid",
            "extractor_version invalid",
        )
        for key in ("files", "manifest_files"):
            _require(idx[key] == gen_by_label[label]["files"], "scale_mismatch", f"index {key} mismatch")
        _require(
            idx["manifest_symbols"] == idx["symbols"]
            and idx["manifest_refs"] == idx["refs"]
            and isinstance(idx["symbols"], int)
            and not isinstance(idx["symbols"], bool)
            and idx["symbols"] >= 0
            and isinstance(idx["refs"], int)
            and not isinstance(idx["refs"], bool)
            and idx["refs"] >= 0,
            "scale_mismatch",
            "index manifest symbol/ref mismatch",
        )
        _require(
            idx["raw_rows_match_oracle"] is True and idx["read_only_unchanged"] is True,
            "index_invalid",
            "index oracle/read-only flag false",
        )
        for key in ("index_dir_bytes", "generation_dir_bytes", "facts_bytes", "facts_files", "other_bytes"):
            _require(
                isinstance(idx[key], int)
                and not isinstance(idx[key], bool)
                and idx[key] >= 0,
                "index_size_mismatch",
                f"index {key} invalid",
            )
        _require(
            isinstance(idx["generation_files"], list) and idx["generation_files"],
            "index_size_mismatch",
            "generation_files invalid",
        )
        seen_names = set()
        for item in idx["generation_files"]:
            _require(
                isinstance(item, dict)
                and set(item.keys()) == {"name", "bytes", "sha256"}
                and isinstance(item["name"], str)
                and item["name"]
                and item["name"] not in seen_names
                and isinstance(item["bytes"], int)
                and not isinstance(item["bytes"], bool)
                and item["bytes"] >= 0
                and re.fullmatch(r"[0-9a-f]{64}", str(item["sha256"])) is not None,
                "index_size_mismatch",
                "generation file item invalid",
            )
            seen_names.add(item["name"])
        _require(
            idx["generation_dir_bytes"]
            == sum(item["bytes"] for item in idx["generation_files"])
            and idx["index_dir_bytes"]
            == idx["generation_dir_bytes"] + idx["facts_bytes"] + idx["other_bytes"]
            and idx["index_dir_bytes"] > 0,
            "index_size_mismatch",
            "index byte sum mismatch",
        )
    build_by_label: dict[str, dict[str, Any]] = {}
    for b in builds:
        _require(isinstance(b, dict), "build_invalid", "build item invalid")
        label = b.get("generation")
        _require(label in gen_by_label and label not in build_by_label, "build_invalid", "build generation invalid")
        build_by_label[label] = b
        _exact_keys(
            b,
            {
                "generation", "wall_s", "peak_rss_kb", "exit", "facts",
                "measurement_tool", "rayon_threads",
            },
            "build_invalid",
            "build item",
        )
        _require(
            isinstance(b["wall_s"], (int, float))
            and not isinstance(b["wall_s"], bool)
            and math.isfinite(float(b["wall_s"]))
            and b["wall_s"] > 0
            and b["exit"] == 0
            and b["measurement_tool"] in ("usr_bin_time_v", "wall_only")
            and isinstance(b["rayon_threads"], int)
            and not isinstance(b["rayon_threads"], bool)
            and b["rayon_threads"] >= 1,
            "build_invalid",
            "build fields invalid",
        )
        if b["measurement_tool"] == "usr_bin_time_v":
            _require(
                isinstance(b["peak_rss_kb"], int)
                and not isinstance(b["peak_rss_kb"], bool)
                and b["peak_rss_kb"] >= 1024,
                "build_invalid",
                "build peak RSS invalid",
            )
        facts = b["facts"]
        expected_l1 = sum(
            1 for r in rows_by_label[label] if r["lang"] != "other"
        )
        _require(
            isinstance(facts, dict)
            and set(facts.keys()) == {"hits", "misses"}
            and facts["hits"] == 0
            and facts["misses"] == expected_l1,
            "build_invalid",
            "build facts invalid",
        )
    server_by_label: dict[str, dict[str, Any]] = {}
    for srv in servers:
        _require(isinstance(srv, dict), "server_resource_invalid", "server item invalid")
        _exact_keys(
            srv,
            {
                "generation", "pin", "start_wall_s", "warm_rss",
                "reopened_sequential_pass", "reopened_sequential_pass_metrics",
            },
            "server_resource_invalid",
            "server item",
        )
        label = srv["generation"]
        _require(label in gen_by_label and label not in server_by_label, "server_resource_invalid", "server generation invalid")
        server_by_label[label] = srv
        _require(srv["pin"] == gen_by_label[label]["pin"], "identity_mismatch", "server pin mismatch")
        _require(
            isinstance(srv["start_wall_s"], (int, float))
            and not isinstance(srv["start_wall_s"], bool)
            and math.isfinite(float(srv["start_wall_s"]))
            and srv["start_wall_s"] > 0
            and srv["reopened_sequential_pass"] is True,
            "server_resource_invalid",
            "server timing/flag invalid",
        )
        _verify_rss_public(srv["warm_rss"], f"server[{label}].warm_rss")
        metrics = srv["reopened_sequential_pass_metrics"]
        _exact_keys(
            metrics,
            {"start_wall_s", "rss"},
            "server_resource_invalid",
            f"server[{label}].reopened_sequential_pass_metrics",
        )
        _require(
            isinstance(metrics["start_wall_s"], (int, float))
            and not isinstance(metrics["start_wall_s"], bool)
            and math.isfinite(float(metrics["start_wall_s"]))
            and metrics["start_wall_s"] > 0,
            "server_resource_invalid",
            "reopened start_wall invalid",
        )
        _verify_rss_public(metrics["rss"], f"server[{label}].reopened.rss")

    # Query manifest + frozen matrix.
    qm = report["query_manifest"]
    _exact_keys(qm, {"schema_version", "queries", "bindings", "digest_sha256"}, "manifest_mismatch", "query_manifest")
    _require(qm["schema_version"] == SCHEMA_VERSION, "manifest_mismatch", "manifest schema_version")
    manifest_queries = qm["queries"]
    _require(isinstance(manifest_queries, list) and manifest_queries, "manifest_mismatch", "manifest queries missing")
    for mq in manifest_queries:
        _require(
            isinstance(mq, dict)
            and set(mq.keys()) == {"query_id", "route", "variant", "category", "tags", "generation", "params"},
            "manifest_mismatch",
            "manifest query shape invalid",
        )
        _require(mq["route"] == ROUTE, "manifest_mismatch", "unknown route")
        _require(mq["generation"] in gen_by_label, "manifest_mismatch", "unknown generation")
        _require(
            isinstance(mq["params"], dict)
            and set(mq["params"].keys()).issubset({"snapshot_id", "path", "limit", "offset"})
            and isinstance(mq["params"].get("path"), str)
            and mq["params"].get("snapshot_id") == gen_by_label[mq["generation"]]["pin"],
            "manifest_mismatch",
            "manifest params invalid",
        )
    frozen = frozen_queries(fixture_kind, report["corpus"]["generations"], variant)
    _require(
        manifest_queries == frozen,
        "manifest_mismatch",
        "report query manifest differs from frozen fixture query matrix",
    )
    manifest_by_id = {q["query_id"]: q for q in frozen}
    _require(len(manifest_by_id) == len(frozen), "query_duplicate", "duplicate manifest query id")
    bindings = qm["bindings"]
    _exact_keys(
        bindings,
        {
            "binary_sha256", "repo_commit", "index_format", "harness_sha256",
            "primary_generation", "corpus_files", "corpus_paths_sha256",
            "corpus_metadata_sha256", "generations", "warmup_requests",
            "measured_warm_requests", "reopened_requests",
            "offline_warmup_repeats", "offline_measured_repeats",
        },
        "manifest_mismatch",
        "manifest bindings",
    )
    expected_bindings = {
        "binary_sha256": identity["binary_sha256"],
        "repo_commit": identity["repo_commit"],
        "index_format": identity["index_format"],
        "harness_sha256": identity["harness_sha256"],
        "primary_generation": primary_label,
        "corpus_files": report["corpus"]["files"],
        "corpus_paths_sha256": report["corpus"]["paths_sha256"],
        "corpus_metadata_sha256": report["corpus"]["metadata_sha256"],
        "generations": [
            {
                "label": g["label"],
                "pin": g["pin"],
                "files": g["files"],
                "paths_sha256": g["paths_sha256"],
                "metadata_sha256": g["metadata_sha256"],
            }
            for g in report["corpus"]["generations"]
        ],
        "warmup_requests": measurement["warmup_requests"],
        "measured_warm_requests": measurement["measured_warm_requests"],
        "reopened_requests": measurement["reopened_requests"],
        "offline_warmup_repeats": measurement["offline_warmup_repeats"],
        "offline_measured_repeats": measurement["offline_measured_repeats"],
    }
    _require(bindings == expected_bindings, "scale_mismatch", "manifest bindings mismatch")
    _require(
        qm["digest_sha256"]
        == canonical_digest(
            {
                "schema_version": qm["schema_version"],
                "queries": manifest_queries,
                "bindings": bindings,
            }
        ),
        "manifest_digest_mismatch",
        "manifest digest mismatch",
    )

    # Query results.
    results = report["queries"]
    _require(isinstance(results, list), "schema_error", "queries results invalid")
    results_by_id: dict[str, dict[str, Any]] = {}
    for res in results:
        _require(
            isinstance(res, dict)
            and set(res.keys()) == {
                "query_id", "oracle", "capture", "requests", "summary",
                "baseline_sql", "candidate",
            },
            "schema_error",
            "query result shape invalid",
        )
        qid = res["query_id"]
        _require(isinstance(qid, str) and qid and qid not in results_by_id, "query_duplicate", "duplicate query id")
        results_by_id[qid] = res
    _require(set(results_by_id) == set(manifest_by_id), "query_missing", "result ids differ from manifest")
    _require(
        [r["query_id"] for r in results] == [q["query_id"] for q in frozen],
        "manifest_mismatch",
        "result order differs from frozen manifest",
    )

    global_request_ids: set[str] = set()
    total_requests = 0
    verified_by_qid: dict[str, dict[str, Any]] = {}

    for mq in frozen:
        qid = mq["query_id"]
        res = results_by_id[qid]
        label = mq["generation"]
        pin = gen_by_label[label]["pin"]
        params = mq["params"]
        rows = rows_by_label[label]
        expected = oracle_files_query(rows, params, pin)
        expected_public = oracle_public_fields(expected)
        stored_oracle = res["oracle"]
        _exact_keys(
            stored_oracle,
            {
                "expected_status", "expected_code", "expected_payload_sha256",
                "expected_result_count", "expected_partial", "expected_empty",
                "expected_complete", "expected_next_offset", "candidate_count",
                "work_availability",
            },
            "oracle_mismatch",
            f"oracle[{qid}]",
        )
        _require(
            stored_oracle == expected_public,
            "oracle_mismatch",
            f"stored oracle differs from independent raw-fact derivation for {qid}",
        )
        expected_status = expected["status"]
        capture = res["capture"]
        _exact_keys(capture, {"request_id", "status", "payload"}, "schema_error", f"capture[{qid}]")
        _require(capture["status"] == expected_status, "status_mismatch", f"capture status mismatch {qid}")
        if expected_status == 200:
            actual_payload = capture["payload"]
            _require(
                isinstance(actual_payload, dict) and actual_payload == expected["payload"],
                "payload_mismatch",
                f"captured payload differs from independent expected for {qid}",
            )
            capture_digest = canonical_digest(actual_payload)
            _require(
                capture_digest == expected_public["expected_payload_sha256"],
                "oracle_mismatch",
                "expected payload digest mismatch",
            )
        else:
            payload = capture["payload"]
            _exact_keys(payload, {"error", "code", "retryable"}, "payload_mismatch", f"error payload[{qid}]")
            _require(
                payload["code"] == expected.get("error_code")
                and payload["retryable"] is False
                and isinstance(payload["error"], str)
                and payload["error"],
                "payload_mismatch",
                f"error payload mismatch {qid}",
            )
            capture_digest = canonical_digest(payload)
        expected_metrics = {
            "outcome": "error" if expected_status != 200 else ("partial" if expected_public["expected_complete"] is False else "success"),
            "error_code": expected.get("error_code") if expected_status != 200 else None,
            "result_count": expected_public["expected_result_count"],
            "partial": expected_public["expected_partial"],
            "empty": expected_public["expected_empty"],
            "complete": expected_public["expected_complete"],
            "next_offset": expected_public["expected_next_offset"],
            "work": None,
        }

        # Requests + HTTP summary.
        requests = res["requests"]
        _require(isinstance(requests, list), "schema_error", "requests invalid")
        phases = {"warmup": [], "warm": [], "reopened": []}
        request_by_id: dict[str, dict[str, Any]] = {}
        seen_seq: set[tuple[str, int]] = set()
        for req in requests:
            _require(isinstance(req, dict), "schema_error", "request not object")
            _exact_keys(
                req,
                {
                    "request_id", "phase", "seq", "status", "outcome",
                    "error_code", "latency_ms", "body_bytes", "response_sha256",
                    "result_count", "partial", "empty", "complete", "next_offset",
                    "work",
                },
                "schema_error",
                f"request[{qid}]",
            )
            rid = req["request_id"]
            _require(
                isinstance(rid, str) and rid and rid not in request_by_id and rid not in global_request_ids,
                "request_duplicate",
                f"duplicate request id {rid!r}",
            )
            request_by_id[rid] = req
            global_request_ids.add(rid)
            phase = req["phase"]
            _require(phase in phases, "outcome_mismatch", "invalid phase")
            seq = req["seq"]
            _require(
                isinstance(seq, int) and not isinstance(seq, bool) and seq >= 0 and (phase, seq) not in seen_seq,
                "request_duplicate",
                "invalid/duplicate seq",
            )
            seen_seq.add((phase, seq))
            phases[phase].append(req)
            _require(
                isinstance(req["status"], int) and not isinstance(req["status"], bool)
                and req["status"] == expected_status,
                "status_mismatch",
                f"request status mismatch {qid}/{rid}",
            )
            _require(req["response_sha256"] == capture_digest, "payload_mismatch", f"request digest mismatch {qid}/{rid}")
            _require(
                isinstance(req["latency_ms"], (int, float))
                and not isinstance(req["latency_ms"], bool)
                and math.isfinite(float(req["latency_ms"]))
                and req["latency_ms"] >= 0
                and req["latency_ms"] <= timeout_ms,
                "event_invalid",
                f"invalid/over-deadline latency {qid}/{rid}",
            )
            _require(
                isinstance(req["body_bytes"], int)
                and not isinstance(req["body_bytes"], bool)
                and req["body_bytes"] > 0,
                "event_invalid",
                f"accepted HTTP JSON body_bytes must be > 0 {qid}/{rid}",
            )
            for field in ("outcome", "error_code", "result_count", "partial", "empty", "complete", "next_offset", "work"):
                _require(
                    req[field] == expected_metrics[field],
                    "outcome_mismatch" if field in ("outcome", "partial", "empty", "complete", "next_offset") else "payload_mismatch",
                    f"request {field} mismatch {qid}/{rid}",
                )
        expected_counts = {
            "warmup": measurement["warmup_requests"],
            "warm": measurement["measured_warm_requests"],
            "reopened": measurement["reopened_requests"],
        }
        for phase, want_n in expected_counts.items():
            got = phases[phase]
            _require(len(got) == want_n, "request_count_mismatch", f"{qid}/{phase} count mismatch")
            _require(
                sorted(r["seq"] for r in got) == list(range(want_n)),
                "request_missing",
                f"{qid}/{phase} sequence invalid",
            )
        _require(len(phases["warm"]) >= MIN_WARM_SAMPLES, "measurement_invalid", "warm <20")
        _require(capture["request_id"] in request_by_id, "request_missing", "capture request missing")
        _require(
            request_by_id[capture["request_id"]]["phase"] == "warm",
            "measurement_invalid",
            "capture request not warm",
        )
        summary = res["summary"]
        _exact_keys(summary, {"warmup", "warm", "reopened"}, "summary_mismatch", f"summary[{qid}]")
        for phase in ("warmup", "warm", "reopened"):
            events = phases[phase]
            stored = summary[phase]
            _exact_keys(
                stored,
                {"n", "errors", "partial", "empty", "p50_ms", "p95_ms", "max_ms"},
                "summary_mismatch",
                f"summary[{qid}].{phase}",
            )
            expected_summary = {
                "n": len(events),
                "errors": sum(1 for e in events if e["outcome"] == "error"),
                "partial": sum(1 for e in events if e["partial"]),
                "empty": sum(1 for e in events if e["empty"]),
                **percentile_summary([e["latency_ms"] for e in events]),
            }
            _require(stored == expected_summary, "summary_mismatch", f"summary mismatch {qid}/{phase}")
            total_requests += len(events)

        # Offline baseline SQL validation.
        baseline = res["baseline_sql"]
        _exact_keys(
            baseline,
            {
                "available", "reason", "plan", "sql_limit", "rows_returned",
                "rows_sha256", "vm_steps", "progress_ticks", "sqlite_version",
                "ctypes_sqlite_version", "work_method", "work_available",
                "work_reason", "warmup_ms", "warm_samples_ms", "summary",
            },
            "baseline_sql_invalid",
            f"baseline_sql[{qid}]",
        )
        _require(
            isinstance(baseline["available"], bool)
            and isinstance(baseline["reason"], str)
            and isinstance(baseline["work_available"], bool)
            and isinstance(baseline["work_reason"], str)
            and isinstance(baseline["work_method"], str)
            and isinstance(baseline["sqlite_version"], str)
            and baseline["sqlite_version"],
            "baseline_sql_invalid",
            f"baseline_sql types invalid {qid}",
        )
        if expected_status != 200:
            _require(
                baseline["available"] is False
                and baseline["reason"]
                and baseline["plan"] is None
                and baseline["sql_limit"] is None
                and baseline["rows_returned"] is None
                and baseline["rows_sha256"] is None
                and baseline["vm_steps"] is None
                and baseline["progress_ticks"] is None
                and baseline["work_available"] is False
                and baseline["work_reason"]
                and baseline["work_method"] == "not_executed"
                and baseline["warmup_ms"] == []
                and baseline["warm_samples_ms"] == []
                and baseline["summary"] is None,
                "baseline_sql_invalid",
                f"expected unavailable baseline for error query {qid}",
            )
        else:
            limit = effective_limit(params)
            offset = effective_offset(params)
            sql_limit_expected = offset + limit + 1
            raw_plan = baseline["plan"]
            normalized_plan = (
                [" ".join(x.strip().lower().split()) for x in raw_plan]
                if isinstance(raw_plan, list)
                and raw_plan
                and all(isinstance(x, str) and x for x in raw_plan)
                else []
            )
            _require(
                baseline["available"] is True
                and baseline["reason"] == ""
                and isinstance(raw_plan, list)
                and raw_plan
                and all(isinstance(x, str) and x for x in raw_plan)
                and "scan files" in normalized_plan
                and "use temp b-tree for order by" in normalized_plan
                and baseline["sql_limit"] == sql_limit_expected
                and isinstance(baseline["rows_returned"], int)
                and not isinstance(baseline["rows_returned"], bool)
                and baseline["rows_returned"]
                == min(int(expected["candidate_count"]), sql_limit_expected)
                and baseline["rows_sha256"] == expected_public["expected_payload_sha256"],
                "baseline_sql_invalid",
                f"baseline SQL work/payload mismatch {qid}",
            )
            # Frozen generation row count + verified plain full-table scan:
            # SQLite must visit every row at least once, so positive counts
            # below this conservative lower bound cannot be real (do not bind
            # exact SQLite-build VM counts; measured values stay archived).
            full_scan_rows_lower_bound = gen_by_label[label]["files"]
            _require(
                isinstance(baseline["progress_ticks"], int)
                and not isinstance(baseline["progress_ticks"], bool)
                and baseline["progress_ticks"] > 0
                and baseline["progress_ticks"] >= full_scan_rows_lower_bound
                and baseline["progress_ticks"] >= baseline["rows_returned"],
                "baseline_sql_invalid",
                f"baseline progress ticks below verified full-scan row lower bound "
                f"{qid}: got {baseline['progress_ticks']!r}, "
                f"lower_bound={full_scan_rows_lower_bound}",
            )
            if baseline["work_available"]:
                _require(
                    isinstance(baseline["vm_steps"], int)
                    and not isinstance(baseline["vm_steps"], bool)
                    and baseline["vm_steps"] > 0
                    and baseline["vm_steps"] >= full_scan_rows_lower_bound
                    and baseline["vm_steps"] >= baseline["rows_returned"]
                    and isinstance(baseline["ctypes_sqlite_version"], str)
                    and baseline["ctypes_sqlite_version"]
                    and baseline["work_reason"] == ""
                    and baseline["work_method"]
                    == "sqlite3_stmt_status_vm_step+progress_handler_n1",
                    "baseline_sql_invalid",
                    f"baseline VM steps below verified full-scan row lower bound "
                    f"{qid}: got {baseline['vm_steps']!r}, "
                    f"lower_bound={full_scan_rows_lower_bound}",
                )
            else:
                _require(
                    baseline["vm_steps"] is None and baseline["work_reason"],
                    "baseline_sql_invalid",
                    f"unavailable VM steps faked {qid}",
                )
            _verify_samples_and_summary(
                baseline, measurement, f"baseline_sql[{qid}]", "baseline_sql_invalid"
            )

        # Candidate offline work / full recall validation.
        candidate = res["candidate"]
        _exact_keys(
            candidate,
            {
                "available", "reason", "strategy", "fallback_reason",
                "budget_exhausted", "query_folded_bytes", "query_trigram_count",
                "postings_length_sum", "rarest_posting_len",
                "posting_intersection_checks", "candidate_before_filter",
                "exact_filter_checks", "candidate_after_filter", "returned_count",
                "oracle_candidate_count", "candidate_recall", "full_recall",
                "result_equals_oracle", "rows_sha256", "warmup_ms",
                "warm_samples_ms", "summary",
            },
            "candidate_invalid",
            f"candidate[{qid}]",
        )
        _require(
            isinstance(candidate["available"], bool)
            and isinstance(candidate["reason"], str)
            and isinstance(candidate["strategy"], str)
            and isinstance(candidate["budget_exhausted"], bool),
            "candidate_invalid",
            f"candidate types invalid {qid}",
        )
        if expected_status != 200:
            _require(
                candidate["available"] is False
                and candidate["reason"]
                and candidate["strategy"] == "not_run_error"
                and candidate["fallback_reason"] is None
                and candidate["budget_exhausted"] is False
                and all(
                    candidate[k] is None
                    for k in (
                        "query_folded_bytes", "query_trigram_count",
                        "postings_length_sum", "rarest_posting_len",
                        "posting_intersection_checks", "candidate_before_filter",
                        "exact_filter_checks", "candidate_after_filter",
                        "returned_count", "candidate_recall", "full_recall",
                        "result_equals_oracle", "rows_sha256",
                    )
                )
                and candidate["oracle_candidate_count"] == 0
                and candidate["warmup_ms"] == []
                and candidate["warm_samples_ms"] == []
                and candidate["summary"] is None,
                "candidate_invalid",
                f"expected unavailable candidate for error query {qid}",
            )
        else:
            cand_payload, expected_work, expected_matches = candidate_objects[label].query(params, pin)
            expected_rate = (
                expected_work["candidate_after_filter"] / int(expected["candidate_count"])
                if int(expected["candidate_count"]) > 0
                else None
            )
            _require(
                candidate["budget_exhausted"] is False,
                "recall_mismatch",
                f"candidate budget_exhausted forbidden {qid}",
            )
            _require(
                candidate["available"] is True
                and candidate["reason"] == ""
                and candidate["strategy"] == expected_work["strategy"]
                and candidate["fallback_reason"] == expected_work["fallback_reason"],
                "candidate_invalid",
                f"candidate strategy mismatch {qid}",
            )
            for key in (
                "query_folded_bytes", "query_trigram_count",
                "postings_length_sum", "rarest_posting_len",
                "posting_intersection_checks", "candidate_before_filter",
                "exact_filter_checks", "candidate_after_filter",
            ):
                _require(
                    candidate[key] == expected_work[key],
                    "candidate_invalid",
                    f"candidate work {key} mismatch {qid}",
                )
            _require(
                candidate["returned_count"] == len(expected["payload"]["files"])
                and candidate["oracle_candidate_count"] == int(expected["candidate_count"])
                and candidate["candidate_recall"] == expected_rate
                and candidate["full_recall"] is True
                and candidate["result_equals_oracle"] is True
                and candidate["rows_sha256"] == expected_public["expected_payload_sha256"]
                and cand_payload == expected["payload"]
                and expected_matches == int(expected["candidate_count"])
                and expected_work["candidate_after_filter"] == int(expected["candidate_count"]),
                "recall_mismatch",
                f"candidate full recall/result mismatch {qid}",
            )
            _verify_samples_and_summary(
                candidate, measurement, f"candidate[{qid}]", "candidate_invalid"
            )
        verified_by_qid[qid] = {
            "oracle": stored_oracle,
            "candidate": candidate,
            "expected_status": expected_status,
        }

    # Recall summary independent recomputation.
    def recall_agg(items: list[tuple[dict[str, Any], dict[str, Any]]]) -> dict[str, Any]:
        status200 = [x for x in items if x[1]["expected_status"] == 200]
        denom = sum(
            int(x[1]["oracle"]["candidate_count"]) for x in status200
        )
        num = sum(
            int(x[1]["candidate"]["candidate_after_filter"]) for x in status200
        )
        return {
            "query_count": len(items),
            "queries_status_200": len(status200),
            "queries_error": len(items) - len(status200),
            "queries_with_positive_denominator": sum(
                1 for x in status200 if x[1]["oracle"]["candidate_count"] > 0
            ),
            "oracle_candidate_denominator": denom,
            "candidate_after_filter_numerator": num,
            "candidate_recall_rate": (num / denom) if denom else None,
            "queries_full_recall": sum(
                1 for x in status200 if x[1]["candidate"]["full_recall"] is True
            ),
            "budget_exhausted_count": sum(
                1 for x in items if x[1]["candidate"]["budget_exhausted"] is True
            ),
            "partial_queries": sum(
                1 for x in status200 if x[1]["oracle"]["expected_complete"] is False
            ),
            "empty_queries": sum(
                1 for x in status200 if x[1]["oracle"]["expected_empty"] is True
            ),
        }

    recall_items = [
        (mq, verified_by_qid[mq["query_id"]])
        for mq in frozen
    ]
    categories = sorted({mq["category"] for mq in frozen})
    expected_recall_summary = {
        "overall": recall_agg(recall_items),
        "categories": [
            {
                "category": cat,
                **recall_agg([x for x in recall_items if x[0]["category"] == cat]),
            }
            for cat in categories
        ],
    }
    _require(
        report["recall_summary"] == expected_recall_summary,
        "recall_mismatch",
        "recall_summary differs from independent recomputation",
    )
    _require(
        expected_recall_summary["overall"]["budget_exhausted_count"] == 0,
        "recall_mismatch",
        "budget_exhausted must not appear",
    )

    # Controls canonical binding.
    controls = report["controls"]
    _require(isinstance(controls, list) and controls, "control_mismatch", "controls missing")
    control_by_id: dict[str, dict[str, Any]] = {}
    for ctrl in controls:
        _exact_keys(
            ctrl,
            {
                "control_id", "generation", "route", "params",
                "expected_status", "expected_code", "observed",
            },
            "control_mismatch",
            "control shape",
        )
        cid = ctrl["control_id"]
        _require(
            isinstance(cid, str) and cid and cid not in control_by_id,
            "control_mismatch",
            "duplicate control id",
        )
        control_by_id[cid] = ctrl
        obs = ctrl["observed"]
        _exact_keys(
            obs,
            {
                "status", "code", "response_sha256", "body_bytes",
                "latency_ms", "payload",
            },
            "control_mismatch",
            f"control[{cid}].observed",
        )
        _exact_keys(
            obs["payload"],
            {"error", "code", "retryable"},
            "control_mismatch",
            f"control[{cid}].payload",
        )
        _require(
            obs["status"] == ctrl["expected_status"]
            and obs["code"] == ctrl["expected_code"]
            and obs["payload"]["code"] == ctrl["expected_code"]
            and obs["payload"]["retryable"] is False
            and isinstance(obs["payload"]["error"], str)
            and obs["payload"]["error"]
            and obs["response_sha256"] == canonical_digest(obs["payload"])
            and re.fullmatch(r"[0-9a-f]{64}", str(obs["response_sha256"])) is not None
            and isinstance(obs["body_bytes"], int)
            and not isinstance(obs["body_bytes"], bool)
            and obs["body_bytes"] > 0
            and isinstance(obs["latency_ms"], (int, float))
            and not isinstance(obs["latency_ms"], bool)
            and math.isfinite(float(obs["latency_ms"]))
            and 0 <= obs["latency_ms"] <= timeout_ms,
            "control_mismatch",
            f"control {cid} observed mismatch",
        )
    expected_controls = _expected_controls(
        fixture_kind,
        frozen,
        {g["label"]: g for g in report["corpus"]["generations"]},
    )
    _require(
        set(control_by_id.keys()) == set(expected_controls.keys()),
        "control_mismatch",
        "control id set mismatch",
    )
    for cid, exp_ctrl in expected_controls.items():
        ctrl = control_by_id[cid]
        _require(
            ctrl["generation"] == exp_ctrl["generation"]
            and ctrl["route"] == exp_ctrl["route"]
            and ctrl["params"] == exp_ctrl["params"]
            and ctrl["expected_status"] == exp_ctrl["expected_status"]
            and ctrl["expected_code"] == exp_ctrl["expected_code"],
            "control_mismatch",
            f"control {cid} canonical mismatch",
        )

    limitations = report["limitations"]
    _require(
        isinstance(limitations, list) and limitations
        and all(isinstance(x, str) and x for x in limitations),
        "limitations_invalid",
        "limitations invalid",
    )
    _require(
        report["redaction"] == {
            "allowlist_version": 1,
            "allowlist_ok": True,
            "forbidden_hits": [],
            "absolute_path_scan_ok": True,
            "self_check": "passed",
        },
        "allowlist_violation",
        "redaction fields mismatch",
    )
    return {
        "ok": True,
        "schema_version": SCHEMA_VERSION,
        "fixture": KIND_TO_FIXTURE[fixture_kind],
        "generations": len(report["corpus"]["generations"]),
        "queries_checked": len(frozen),
        "requests_checked": total_requests,
        "controls_checked": len(controls),
        "synthetic": fixture_kind == KIND_SYNTHETIC,
    }


def verify_command(args: argparse.Namespace) -> int:
    try:
        report = json.loads(Path(args.report).read_text(encoding="utf-8"))
    except Exception as exc:
        print(f"verification failed: schema_error: cannot read report JSON: {exc}", file=sys.stderr)
        return 1
    try:
        summary = verify_report(
            report,
            expect_binary_sha256=args.expect_binary_sha256,
            expect_commit=args.expect_commit,
            forbidden_markers=args.forbidden_marker or [],
        )
    except VerificationError as exc:
        print(f"verification failed: {exc.code}: {exc.message}", file=sys.stderr)
        return 1
    print(json.dumps(summary, ensure_ascii=False, sort_keys=True))
    return 0


def preflight_command(args: argparse.Namespace) -> int:
    harness_sha256 = NAV.sha256_file(SCRIPT_PATH)
    if args.out:
        out = prepare_output_directory(
            Path(args.out), REPO_ROOT, harness_sha256, allow_existing_marked=True
        )
        preflight = resource_preflight(args.files, out, bool(args.allow_1m))
        write_json_atomic(out / "preflight.json", preflight)
    else:
        preflight = resource_preflight(
            args.files, Path(tempfile.gettempdir()), bool(args.allow_1m)
        )
    print(json.dumps(preflight, ensure_ascii=False, indent=2, sort_keys=True))
    return 0 if preflight["resource_estimate_ok"] else 1


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Offline legacy file-path substring candidate benchmark (#259)"
    )
    sub = parser.add_subparsers(dest="command", required=True)
    run_p = sub.add_parser("run")
    run_p.add_argument("--fixture", choices=["synthetic", "linux", "special"], default="synthetic")
    run_p.add_argument("--out", required=True)
    run_p.add_argument("--binary", default="target/release/xref")
    run_p.add_argument("--files", type=int, default=None)
    run_p.add_argument("--seed", type=int, default=DEFAULT_SEED)
    run_p.add_argument("--samples", type=int, default=DEFAULT_WARM)
    run_p.add_argument("--warmup", type=int, default=DEFAULT_WARMUP)
    run_p.add_argument("--reopened", type=int, default=DEFAULT_REOPENED)
    run_p.add_argument("--offline-samples", type=int, default=DEFAULT_OFFLINE_SAMPLES)
    run_p.add_argument("--offline-warmup", type=int, default=DEFAULT_OFFLINE_WARMUP)
    run_p.add_argument("--threads", type=int, default=8)
    run_p.add_argument("--http-timeout", type=float, default=DEFAULT_HTTP_TIMEOUT_S)
    run_p.add_argument("--server-timeout", type=float, default=60.0)
    run_p.add_argument("--command-timeout", type=float, default=1800.0)
    run_p.add_argument("--linux-slice-dir", default=None)
    run_p.add_argument("--allow-1m", action="store_true")
    run_p.add_argument("--force", action="store_true")
    run_p.add_argument("--keep", action="store_true")
    verify_p = sub.add_parser("verify")
    verify_p.add_argument("--report", required=True)
    verify_p.add_argument("--expect-binary-sha256", default=None)
    verify_p.add_argument("--expect-commit", default=None)
    verify_p.add_argument("--forbidden-marker", action="append", default=[])
    preflight_p = sub.add_parser("preflight")
    preflight_p.add_argument("--files", type=int, default=1_000_000)
    preflight_p.add_argument("--out", default=None)
    preflight_p.add_argument("--allow-1m", action="store_true")
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        if args.command == "run":
            return run_command(args)
        if args.command == "verify":
            return verify_command(args)
        if args.command == "preflight":
            return preflight_command(args)
        parser.error("unknown command")
    except BenchError as exc:
        print(f"benchmark failed: {exc.code}: {exc.message}", file=sys.stderr)
        return 1
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
