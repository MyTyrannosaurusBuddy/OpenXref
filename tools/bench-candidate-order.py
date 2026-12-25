#!/usr/bin/env python3
"""Public reproducible candidate-order reuse benchmark (#168).

Compares a fixed clean baseline binary (commit 85401c0) with a clean candidate
binary on the same host and the same public synthetic #166 fixture/query set.
Runs 10k/100k corpora (seed 166166, non-ASCII ratio 0.25, 3 warm repeats + 1
warmup by default), records per-run normal/instrumented wall and phase ns,
candidate-order work counters, precompute memory/load cost, exact parity
fields, and validates every hit/order/coordinate/counter against an independent
raw Git blob oracle. Probes are explicitly pinned immutable read-only opening
of one generation and never read CURRENT or create SQLite sidecars.

This is an environment diagnostic, not a latency SLO, and it does not explain
#164, private corpora or AOSP behavior. Output is a strict allowlisted new
public JSON report; existing/symlink/reserved output paths are refused.
"""

from __future__ import annotations

import argparse
import copy
import importlib.util
import json
import math
import os
import platform
import re
import shutil
import sys
import tempfile
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent


def _load_166():
    path = HERE / "bench-search-latency.py"
    spec = importlib.util.spec_from_file_location("bench_search_latency_166", path)
    if spec is None or spec.loader is None:
        raise RuntimeError("cannot load #166 public harness")
    module = importlib.util.module_from_spec(spec)
    sys.modules["bench_search_latency_166"] = module
    spec.loader.exec_module(module)
    return module


B166 = _load_166()

TOOL = "tools/bench-candidate-order.py"
SCHEMA = "openxref-candidate-order-168-v1"
SCHEMA_VERSION = 1
KIND = "public-environment-diagnostic"
BASELINE_COMMIT = "85401c079bacf82361c4d5d51829add8220a500b"
BASELINE_PROBE_SCHEMA = "openxref-search-phase-probe-v2"
BASELINE_PROBE_SCHEMA_VERSION = 2
CANDIDATE_PROBE_SCHEMA = "openxref-candidate-order-probe-v1"
CANDIDATE_PROBE_SCHEMA_VERSION = 1
MEASUREMENT_ORDER = "normal_then_instrumented"
DEFAULT_SEED = 166166
DEFAULT_NON_ASCII_RATIO = 0.25
DEFAULT_SIZES = (10000, 100000)
DEFAULT_REPEATS = 3
DEFAULT_WARMUP = 1
MIN_REPEATS = 3
MAX_REPEATS = 50
MIN_WARMUP = 1
MAX_WARMUP = 10
MAX_FILES = 200000
MAX_SIZES = 4

# The frozen #166 public query set plus one #168 zero-candidate query so the
# report records the finite sparse (1 candidate) and zero (0 candidate) paths
# at 10k/100k without touching the #166 archive/docs.
BENCH_QUERIES = list(B166.FROZEN_QUERIES) + [
    {
        "id": "zero_candidate_case_sensitive",
        "category": "zero_candidate_case_sensitive_no_hit",
        "text": "no_such_166token",
        "case_sensitive": True,
        "path_regex": None,
        "limit": 20,
    }
]

PHASE_FIELDS = tuple(B166.PHASE_FIELDS)
COUNTER_FIELDS = tuple(B166.COUNTER_FIELDS)
HIT_KEYS = tuple(B166.HIT_KEYS)
PUBLIC_HIT_KEYS = tuple(B166.PUBLIC_HIT_KEYS)
BUILD_INFO_KEYS = {"version", "commit", "dirty", "index_format"}
BINARY_KEYS = {"name", "sha256", "build_info"}
PROBE_KEYS = {
    "name",
    "sha256",
    "build_info",
    "schema",
    "schema_version",
    "measurement_order",
}
ENVIRONMENT_KEYS = {
    "platform",
    "system",
    "machine",
    "cpu_count",
    "ram_total_kb",
    "available_memory_bytes",
    "disk_free_bytes",
    "python",
    "timing_method",
}
PARAMETER_KEYS = {
    "sizes",
    "seed",
    "non_ascii_ratio",
    "repeats",
    "warmup",
    "query_ids",
    "measurement_order",
    "baseline_commit",
}
SIZE_KEYS = {
    "files",
    "fixture",
    "index",
    "candidate_precompute",
    "queries",
    "controls",
}
FIXTURE_KEYS = set(B166.FIXTURE_KEYS)
INDEX_KEYS = set(B166.INDEX_KEYS)
PRECOMPUTE_KEYS = {
    "memory",
    "order_sort_ns",
    "rank_map_build_ns",
    "precompute_ns",
    "snapshot_load_ns",
    "probe_invocations",
}
PRECOMPUTE_MEMORY_KEYS = {
    "files",
    "file_scan_order_entries",
    "file_scan_order_estimated_heap_bytes",
    "doc_order_rank_entries",
    "doc_order_rank_estimated_heap_bytes",
    "estimated_heap_bytes",
}
QUERY_KEYS = {
    "id",
    "category",
    "limit",
    "oracle",
    "baseline",
    "candidate",
    "comparison",
    "parity",
}
WALL_KEYS = set(B166.WALL_KEYS)
SIDE_KEYS_BASE = {
    "wall_ns",
    "normal_wall_ns",
    "candidate_order_ns",
    "phase_ns",
    "phase_sum_ns",
    "counters",
    "outcome",
    "search_outcome",
    "full_hits_sha256",
    "hits",
    "runs",
}
SIDE_KEYS_CANDIDATE = SIDE_KEYS_BASE | {"candidate_order_work"}
RUN_KEYS_BASE = {
    "run",
    "wall_ns",
    "normal_wall_ns",
    "phase_ns",
    "phase_sum_ns",
    "counts",
    "outcome",
    "search_outcome",
    "hits_sha256",
}
RUN_KEYS_CANDIDATE = RUN_KEYS_BASE | {"candidate_order_work"}
WORK_KEYS = {"full_scan_direct", "rank_lookups", "sorted_files"}
SEARCH_OUTCOME_KEYS = {
    "candidate_files",
    "scanned_files",
    "files_matched",
    "hits_returned",
    "full_scan",
    "truncated",
    "degraded",
}
PAGE_OUTCOME_KEYS = {"complete", "truncated", "next_offset", "hits_returned"}
ORACLE_KEYS = {
    "passed",
    "hit_count",
    "order_and_coords",
    "complete_truncated_next_offset",
    "counters_and_flags",
    "expected_complete",
    "expected_truncated",
    "expected_next_offset",
    "expected_candidate_files",
    "expected_scanned_files",
    "expected_content_read_files",
    "expected_content_read_bytes",
    "expected_files_matched",
    "expected_hits_returned",
    "expected_non_ascii_files",
    "expected_non_ascii_superset_applied",
    "expected_full_scan",
    "expected_candidate_order_full_scan_direct",
    "expected_candidate_order_rank_lookups",
    "expected_candidate_order_sorted_files",
}
PARITY_KEYS = {
    "hits_equal",
    "full_hits_sha256_equal",
    "counters_equal",
    "outcome_equal",
    "search_outcome_equal",
    "runs_counts_equal",
    "runs_outcome_equal",
    "oracle_passed_both",
}
COMPARISON_KEYS = {
    "wall_p50_delta_ns",
    "wall_p50_ratio",
    "normal_wall_p50_delta_ns",
    "normal_wall_p50_ratio",
    "candidate_order_p50_delta_ns",
    "candidate_order_p50_ratio",
    "candidate_order_p95_delta_ns",
    "candidate_order_p95_ratio",
    "candidate_order_max_delta_ns",
    "candidate_order_max_ratio",
    "note",
}
SIZE_CONTROL_KEYS = {
    "oracle_passed",
    "exact_baseline_candidate_parity",
    "phase_no_double_count",
    "candidate_order_work_verified",
}
TOP_CONTROL_KEYS = set(SIZE_CONTROL_KEYS)
PHASE_BOUNDARY_KEYS = {
    "ordering",
    "non_overlapping_sequential",
    "double_counted",
    "note",
    "candidate_order_work_note",
    "precompute_note",
}
FORBIDDEN_KEYS = set(B166.FORBIDDEN_KEYS)

PHASE_BOUNDARIES = {
    "ordering": list(PHASE_FIELDS),
    "non_overlapping_sequential": True,
    "double_counted": False,
    "note": (
        "Sequential non-overlapping elapsed buckets around existing search "
        "work: regex_compile -> candidate_trigram_eval -> non_ascii_superset "
        "-> candidate_order (include/exclude/lang filter compile + candidate "
        "id/rank ordering) -> per-candidate candidate_filter -> content_read "
        "-> verify -> hit_collect -> final_sort. No precompute sweep or added "
        "metadata pass runs inside a timed phase; the new work counters are "
        "O(1) values derived from the already planned candidate set, only "
        "reported on the opt-in instrumented path."
    ),
    "candidate_order_work_note": (
        "candidate_order_full_scan_direct is true for an unconstrained full "
        "scan iterating the snapshot's immutable sorted file_scan_order "
        "directly (zero id collection/sort, zero path comparisons). "
        "candidate_order_rank_lookups and candidate_order_sorted_files count "
        "the finite-candidate doc_id->fixed rank lookups and sorted u32 rank "
        "keys, respectively; empty candidates report 0/0 and sparse candidates "
        "report only their own count, never O(F) files."
    ),
    "precompute_note": (
        "Candidate-order structures are built once at snapshot load: "
        "fixed (path,id) file_scan_order sort (reused) plus a doc_id -> order "
        "rank HashMap<u32,u32> (replacing the old doc->file HashMap<u32,i64>). "
        "Memory values are capacity estimates, not RSS; load timings include "
        "the fixed-order sort, rank map build, and whole immutable snapshot "
        "open of the probe invocation."
    ),
}

LIMITATIONS = [
    "Environment diagnostic only; not a latency SLO, production guarantee, or cross-machine comparison.",
    "One host, one warm in-process probe process per query invocation; no cold cache, concurrency, HTTP/MCP or write path.",
    "Public synthetic tiny-file fixture from the #166 harness (seed 166166, non-ASCII ratio 0.25); cannot explain or attribute #164 musl aggregates, private corpora, or AOSP/Android17 production behavior.",
    "Baseline binary is fixed clean commit 85401c0 (dirty=false); candidate binary must be a clean exact commit (dirty=false) from a clean checkout of that commit. Both probe schemas/identities are bound and verified; the baseline #166 probe has no #168 work counters or precompute stats, so those are reported only for the candidate.",
    "Phase timers are sequential non-overlapping buckets; sum may be below outer wall due to untimed checkpoints/observer overhead and is checked not to exceed wall time.",
    "content_read_bytes is logical captured content-pack bytes (mmap), not filesystem/disk I/O bytes.",
    "The candidate precompute load timing is a one-time per-probe snapshot load/sort/rank-map measurement (in-memory capacity estimates, not RSS); it is not part of query phase ns.",
    "Public report allowlist contains only public synthetic identifiers, timings, counters, oracle-checked synthetic hit coordinates and hashes; no raw query text, private paths, fixture revision or source snippets.",
]


class BenchError(Exception):
    def __init__(self, code: str, message: str):
        super().__init__(message)
        self.code = code
        self.message = message


def fail(code: str, message: str) -> None:
    raise BenchError(code, message)


def parse_sizes(text: str) -> list[int]:
    raw = str(text).strip()
    if not raw:
        fail("bad_arguments", "--sizes must be a comma-separated list of positive integers")
    sizes: list[int] = []
    for part in raw.split(","):
        token = part.strip()
        if not token or not re.fullmatch(r"[0-9]+", token):
            fail("bad_arguments", "--sizes must contain positive decimal integers")
        value = int(token)
        if value <= 0:
            fail("bad_arguments", "--sizes entries must be positive")
        if value > MAX_FILES:
            fail("insufficient_resources", f"size {value} exceeds supported maximum {MAX_FILES}")
        if value in sizes:
            fail("bad_arguments", "--sizes entries must be distinct")
        sizes.append(value)
    if not (1 <= len(sizes) <= MAX_SIZES):
        fail("bad_arguments", f"--sizes supports 1..={MAX_SIZES} entries")
    sizes.sort()
    return sizes


def validate_int(value: Any, name: str, *, minimum: int = 0) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or value < minimum:
        fail("oracle_mismatch", f"{name} must be an integer >= {minimum}")
    return value


def check_exact_keys(value: Any, expected: set[str], context: str, code: str) -> None:
    if not isinstance(value, dict) or set(value.keys()) != expected:
        fail(code, f"{context} fields are missing or mismatched")


def _copy_num(value: int | float | None) -> int | float | None:
    return value


def ratio_or_none(candidate: int, baseline: int) -> float | None:
    return round(candidate / baseline, 6) if baseline > 0 else None


def comparison_stats(baseline_side: dict[str, Any], candidate_side: dict[str, Any]) -> dict[str, Any]:
    base_wall = baseline_side["wall_ns"]
    cand_wall = candidate_side["wall_ns"]
    base_norm = baseline_side["normal_wall_ns"]
    cand_norm = candidate_side["normal_wall_ns"]
    base_order = baseline_side["candidate_order_ns"]
    cand_order = candidate_side["candidate_order_ns"]
    return {
        "wall_p50_delta_ns": cand_wall["p50"] - base_wall["p50"],
        "wall_p50_ratio": ratio_or_none(cand_wall["p50"], base_wall["p50"]),
        "normal_wall_p50_delta_ns": cand_norm["p50"] - base_norm["p50"],
        "normal_wall_p50_ratio": ratio_or_none(cand_norm["p50"], base_norm["p50"]),
        "candidate_order_p50_delta_ns": cand_order["p50"] - base_order["p50"],
        "candidate_order_p50_ratio": ratio_or_none(cand_order["p50"], base_order["p50"]),
        "candidate_order_p95_delta_ns": cand_order["p95"] - base_order["p95"],
        "candidate_order_p95_ratio": ratio_or_none(cand_order["p95"], base_order["p95"]),
        "candidate_order_max_delta_ns": cand_order["max"] - base_order["max"],
        "candidate_order_max_ratio": ratio_or_none(cand_order["max"], base_order["max"]),
        "note": "descriptive_same_host_public_synthetic_only_not_a_threshold",
    }


def expected_candidate_order_work(expected: dict[str, Any]) -> dict[str, Any]:
    if expected["full_scan"]:
        return {"full_scan_direct": True, "rank_lookups": 0, "sorted_files": 0}
    return {
        "full_scan_direct": False,
        "rank_lookups": int(expected["candidate_files"]),
        "sorted_files": int(expected["candidate_files"]),
    }


def expected_counters(expected: dict[str, Any], fixture_info: dict[str, Any]) -> dict[str, Any]:
    return {
        "candidate_files": int(expected["candidate_files"]),
        "scanned_files": int(expected["scanned_files"]),
        "content_read_files": int(expected["content_read_files"]),
        "content_read_bytes": int(expected["content_read_bytes"]),
        "files_matched": int(expected["files_matched"]),
        "hits_returned": int(expected["hit_count"]),
        "non_ascii_files": int(fixture_info["non_ascii_files"]),
        "non_ascii_superset_applied": bool(expected["non_ascii_superset_applied"]),
        "full_scan": bool(expected["full_scan"]),
        "truncated": bool(expected["truncated"]),
    }


def expected_search_outcome(
    expected: dict[str, Any], fixture_info: dict[str, Any]
) -> dict[str, Any]:
    counters = expected_counters(expected, fixture_info)
    return {
        "candidate_files": counters["candidate_files"],
        "scanned_files": counters["scanned_files"],
        "files_matched": counters["files_matched"],
        "hits_returned": counters["hits_returned"],
        "full_scan": counters["full_scan"],
        "truncated": counters["truncated"],
        "degraded": False,
    }


def oracle_result(spec: dict[str, Any], expected: dict[str, Any], fixture_info: dict[str, Any]) -> dict[str, Any]:
    work = expected_candidate_order_work(expected)
    return {
        "passed": True,
        "hit_count": len(expected["hits"]),
        "order_and_coords": True,
        "complete_truncated_next_offset": True,
        "counters_and_flags": True,
        "expected_complete": bool(expected["complete"]),
        "expected_truncated": bool(expected["truncated"]),
        "expected_next_offset": expected["next_offset"],
        "expected_candidate_files": int(expected["candidate_files"]),
        "expected_scanned_files": int(expected["scanned_files"]),
        "expected_content_read_files": int(expected["content_read_files"]),
        "expected_content_read_bytes": int(expected["content_read_bytes"]),
        "expected_files_matched": int(expected["files_matched"]),
        "expected_hits_returned": int(expected["hit_count"]),
        "expected_non_ascii_files": int(fixture_info["non_ascii_files"]),
        "expected_non_ascii_superset_applied": bool(expected["non_ascii_superset_applied"]),
        "expected_full_scan": bool(expected["full_scan"]),
        "expected_candidate_order_full_scan_direct": work["full_scan_direct"],
        "expected_candidate_order_rank_lookups": work["rank_lookups"],
        "expected_candidate_order_sorted_files": work["sorted_files"],
    }


def normalize_probe_hit(hit: dict[str, Any]) -> dict[str, Any]:
    return {key: hit.get(key) for key in HIT_KEYS}


PROBE_TOP_KEYS_BASELINE = {
    "schema",
    "schema_version",
    "kind",
    "tool",
    "probe_binary_sha256",
    "snapshot_id",
    "query",
    "limit",
    "warmup",
    "repeats",
    "measurement_order",
    "runs",
    "outcome",
    "counts",
    "hits",
    "hits_sha256",
}
PROBE_TOP_KEYS_CANDIDATE = PROBE_TOP_KEYS_BASELINE | {
    "snapshot_load_ns",
    "candidate_order_stats",
    "candidate_order_work",
}
PROBE_RUN_KEYS_BASELINE = {
    "run",
    "wall_ns",
    "normal_wall_ns",
    "phase_ns",
    "counts",
    "outcome",
    "hits_sha256",
}
PROBE_RUN_KEYS_CANDIDATE = PROBE_RUN_KEYS_BASELINE | {"candidate_order_work"}
PROBE_OUTCOME_KEYS = SEARCH_OUTCOME_KEYS
STATS_KEYS = {
    "files",
    "file_scan_order_entries",
    "file_scan_order_estimated_heap_bytes",
    "doc_order_rank_entries",
    "doc_order_rank_estimated_heap_bytes",
    "estimated_heap_bytes",
    "order_sort_ns",
    "rank_map_build_ns",
    "precompute_ns",
}


def run_probe_query(
    probe: Path,
    kind: str,
    index_dir: Path,
    snapshot: str,
    spec: dict[str, Any],
    *,
    repeats: int,
    warmups: int,
    expected_build_info: dict[str, Any],
    expected_probe_sha256: str,
    timeout: int = 300,
) -> dict[str, Any]:
    result = B166.run_capture(
        [
            probe,
            "--index",
            index_dir,
            "--snapshot",
            snapshot,
            "--query",
            B166.query_string(spec),
            "--limit",
            str(spec["limit"]),
            "--repeats",
            str(repeats),
            "--warmup",
            str(warmups),
        ],
        timeout=timeout,
        env=B166.git_env(),
    )
    if result.returncode != 0:
        stderr = result.stderr.decode("utf-8", errors="replace")[-500:]
        fail("probe_failed", f"probe failed ({result.returncode}): {stderr!r}")
    try:
        payload = json.loads(result.stdout.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError):
        fail("probe_failed", "probe did not emit valid JSON")
    is_candidate = kind == "candidate"
    if is_candidate:
        check_exact_keys(payload, PROBE_TOP_KEYS_CANDIDATE, "candidate probe payload", "probe_identity_mismatch")
        expected_schema = CANDIDATE_PROBE_SCHEMA
        expected_version = CANDIDATE_PROBE_SCHEMA_VERSION
        expected_kind = "openxref-candidate-order-probe"
        run_keys = PROBE_RUN_KEYS_CANDIDATE
    else:
        check_exact_keys(payload, PROBE_TOP_KEYS_BASELINE, "baseline probe payload", "probe_identity_mismatch")
        expected_schema = BASELINE_PROBE_SCHEMA
        expected_version = BASELINE_PROBE_SCHEMA_VERSION
        expected_kind = "openxref-search-phase-probe"
        run_keys = PROBE_RUN_KEYS_BASELINE
    if payload["schema"] != expected_schema or payload["schema_version"] != expected_version:
        fail("probe_identity_mismatch", "probe schema/version mismatch")
    if payload["kind"] != expected_kind:
        fail("probe_identity_mismatch", "unexpected probe kind")
    check_exact_keys(payload["tool"], BUILD_INFO_KEYS, "probe tool identity", "probe_identity_mismatch")
    if payload["tool"] != expected_build_info:
        fail("probe_identity_mismatch", "probe build identity differs from binary identity")
    probe_sha = payload["probe_binary_sha256"]
    if not isinstance(probe_sha, str) or not re.fullmatch(r"[0-9a-f]{64}", probe_sha):
        fail("probe_identity_mismatch", "probe binary sha256 missing or malformed")
    if probe_sha != expected_probe_sha256:
        fail("probe_identity_mismatch", "probe binary sha256 differs from executed probe")
    if payload["snapshot_id"] != snapshot:
        fail("probe_identity_mismatch", "probe echoed wrong snapshot pin")
    if payload["query"] != B166.query_string(spec):
        fail("probe_identity_mismatch", "probe echoed wrong query")
    if payload["limit"] != int(spec["limit"]):
        fail("probe_identity_mismatch", "probe echoed wrong limit")
    if payload["warmup"] != int(warmups) or int(warmups) < MIN_WARMUP:
        fail("probe_identity_mismatch", "probe echoed wrong warmup")
    if payload["repeats"] != int(repeats):
        fail("probe_identity_mismatch", "probe echoed wrong repeats")
    if payload["measurement_order"] != MEASUREMENT_ORDER:
        fail("probe_identity_mismatch", "probe measurement_order mismatch")
    runs = payload["runs"]
    if not isinstance(runs, list) or len(runs) != repeats:
        fail("probe_identity_mismatch", "probe emitted wrong number of measured runs")
    counters = payload["counts"]
    check_exact_keys(counters, set(COUNTER_FIELDS), "probe counts", "probe_failed")
    outcome = payload["outcome"]
    check_exact_keys(outcome, PROBE_OUTCOME_KEYS, "probe outcome", "probe_failed")
    hits_raw = payload["hits"]
    if not isinstance(hits_raw, list):
        fail("probe_failed", "probe hits schema mismatch")
    hits = [normalize_probe_hit(hit) for hit in hits_raw]
    hits_digest = B166.canonical_hits_sha256(hits)
    if payload["hits_sha256"] != hits_digest:
        fail("probe_identity_mismatch", "probe hits digest differs from observed hits")
    if outcome.get("hits_returned") != len(hits) or counters.get("hits_returned") != len(hits):
        fail("probe_failed", "probe hits count disagrees with outcome/counts")
    if outcome.get("full_scan") != counters.get("full_scan") or outcome.get("truncated") != counters.get("truncated"):
        fail("probe_failed", "probe counts flags disagree with outcome")
    if not isinstance(outcome.get("degraded"), bool) or outcome.get("degraded"):
        fail("probe_failed", "probe degraded flag invalid")

    candidate_work = None
    stats = None
    snapshot_load_ns = None
    if is_candidate:
        candidate_work = payload["candidate_order_work"]
        check_exact_keys(candidate_work, WORK_KEYS, "candidate_order_work", "probe_failed")
        for key in ("full_scan_direct",):
            if not isinstance(candidate_work[key], bool):
                fail("probe_failed", "candidate_order_work bool invalid")
        for key in ("rank_lookups", "sorted_files"):
            validate_int(candidate_work[key], f"candidate_order_work.{key}")
        stats = payload["candidate_order_stats"]
        check_exact_keys(stats, STATS_KEYS, "candidate_order_stats", "probe_failed")
        for key in STATS_KEYS:
            validate_int(stats[key], f"candidate_order_stats.{key}")
        if stats["files"] != stats["file_scan_order_entries"] or stats["files"] != stats["doc_order_rank_entries"]:
            fail("probe_failed", "candidate_order_stats entry counts disagree")
        if stats["estimated_heap_bytes"] != (
            stats["file_scan_order_estimated_heap_bytes"] + stats["doc_order_rank_estimated_heap_bytes"]
        ):
            fail("probe_failed", "candidate_order_stats heap totals disagree")
        if stats["precompute_ns"] != stats["order_sort_ns"] + stats["rank_map_build_ns"]:
            fail("probe_failed", "candidate_order_stats precompute sum disagrees")
        snapshot_load_ns = validate_int(payload["snapshot_load_ns"], "snapshot_load_ns")

    runs_normalized: list[dict[str, Any]] = []
    for expected_index, run in enumerate(runs):
        check_exact_keys(run, run_keys, "probe run", "probe_failed")
        if run["run"] != expected_index:
            fail("probe_identity_mismatch", "probe run index/order mismatch")
        wall_ns = validate_int(run["wall_ns"], "probe run wall_ns")
        normal_wall_ns = validate_int(run["normal_wall_ns"], "probe run normal_wall_ns")
        if run["hits_sha256"] != hits_digest:
            fail("probe_identity_mismatch", "probe run hits digest mismatch")
        check_exact_keys(run["counts"], set(COUNTER_FIELDS), "probe run counts", "probe_failed")
        check_exact_keys(run["outcome"], PROBE_OUTCOME_KEYS, "probe run outcome", "probe_failed")
        if run["counts"] != counters or run["outcome"] != outcome:
            fail("probe_identity_mismatch", "probe run evidence disagrees with top-level evidence")
        check_exact_keys(run["phase_ns"], set(PHASE_FIELDS), "probe run phase_ns", "probe_failed")
        for field in PHASE_FIELDS:
            validate_int(run["phase_ns"][field], f"probe run phase_ns.{field}")
        try:
            B166.validate_phase_run(run, int(spec["limit"]))
        except B166.BenchError as exc:
            raise BenchError(exc.code, exc.message) from exc
        run_work = None
        if is_candidate:
            run_work = run["candidate_order_work"]
            check_exact_keys(run_work, WORK_KEYS, "probe run candidate_order_work", "probe_failed")
            if run_work != candidate_work:
                fail("probe_identity_mismatch", "probe run candidate_order_work disagrees with top-level evidence")
        runs_normalized.append(
            {
                "run": expected_index,
                "wall_ns": wall_ns,
                "normal_wall_ns": normal_wall_ns,
                "phase_ns": {field: int(run["phase_ns"][field]) for field in PHASE_FIELDS},
                "phase_sum_ns": B166.phase_sum(run["phase_ns"]),
                "counts": dict(run["counts"]),
                "search_outcome": dict(run["outcome"]),
                "outcome": B166.page_envelope(
                    int(spec["limit"]), bool(run["outcome"]["truncated"]), len(hits)
                ),
                "hits_sha256": hits_digest,
                **(
                    {"candidate_order_work": dict(run_work)}
                    if is_candidate
                    else {}
                ),
            }
        )
    phase_ns_median = {
        field: B166.median_int([run["phase_ns"][field] for run in runs_normalized])
        for field in PHASE_FIELDS
    }
    observation: dict[str, Any] = {
        "kind": kind,
        "timing_method": "probe_in_process",
        "measurement_order": payload["measurement_order"],
        "repeats": int(repeats),
        "warmup": int(warmups),
        "phase_ns": phase_ns_median,
        "phase_sum_ns": B166.phase_sum(phase_ns_median),
        "wall_samples_ns": [run["wall_ns"] for run in runs_normalized],
        "normal_wall_samples_ns": [run["normal_wall_ns"] for run in runs_normalized],
        "runs": runs_normalized,
        "counters": dict(counters),
        "search_outcome": dict(outcome),
        "outcome": B166.page_envelope(
            int(spec["limit"]), bool(outcome["truncated"]), len(hits)
        ),
        "hits": hits,
        "hits_sha256": hits_digest,
        "probe_identity": {
            "schema": payload["schema"],
            "schema_version": payload["schema_version"],
            "probe_binary_sha256": probe_sha,
            "build_info": expected_build_info,
            "measurement_order": payload["measurement_order"],
        },
    }
    if is_candidate:
        observation["candidate_order_work"] = dict(candidate_work)
        observation["candidate_order_stats"] = dict(stats)
        observation["snapshot_load_ns"] = snapshot_load_ns
    return observation


def validate_observation_against_oracle(
    spec: dict[str, Any],
    observation: dict[str, Any],
    expected: dict[str, Any],
    fixture_info: dict[str, Any],
) -> dict[str, Any]:
    observed_hits = observation["hits"]
    expected_hits = expected["hits"]
    if len(observed_hits) != len(expected_hits):
        fail("oracle_mismatch", f"{spec['id']}: hit count differs from oracle")
    for index, (observed, oracle_hit) in enumerate(zip(observed_hits, expected_hits)):
        for field in HIT_KEYS:
            if observed.get(field) != oracle_hit[field]:
                fail("oracle_mismatch", f"{spec['id']}: hit {index} field {field} differs from oracle")
    digest = B166.canonical_hits_sha256(expected_hits)
    if observation["hits_sha256"] != digest:
        fail("oracle_mismatch", f"{spec['id']}: observed full hit digest differs from oracle")
    exp_counters = expected_counters(expected, fixture_info)
    check_exact_keys(observation["counters"], set(COUNTER_FIELDS), "observation counters", "oracle_mismatch")
    if observation["counters"] != exp_counters:
        fail("oracle_mismatch", f"{spec['id']}: counters differ from oracle")
    expected_outcome = expected_search_outcome(expected, fixture_info)
    check_exact_keys(observation["search_outcome"], PROBE_OUTCOME_KEYS, "observation outcome", "oracle_mismatch")
    if observation["search_outcome"] != expected_outcome:
        fail("oracle_mismatch", f"{spec['id']}: search outcome differs from oracle")
    expected_page = B166.page_envelope(
        int(spec["limit"]), bool(expected["truncated"]), len(expected_hits)
    )
    check_exact_keys(observation["outcome"], PAGE_OUTCOME_KEYS, "observation page outcome", "oracle_mismatch")
    if observation["outcome"] != expected_page:
        fail("oracle_mismatch", f"{spec['id']}: page outcome differs from oracle")
    expected_work = expected_candidate_order_work(expected)
    if observation["kind"] == "candidate":
        check_exact_keys(
            observation["candidate_order_work"], WORK_KEYS, "observation candidate_order_work", "oracle_mismatch"
        )
        if observation["candidate_order_work"] != expected_work:
            fail("oracle_mismatch", f"{spec['id']}: candidate order work differs from oracle")
    for run in observation["runs"]:
        if run["counts"] != exp_counters:
            fail("oracle_mismatch", f"{spec['id']}: run counts differ from oracle")
        if run["search_outcome"] != expected_outcome:
            fail("oracle_mismatch", f"{spec['id']}: run outcome differs from oracle")
        if run["hits_sha256"] != digest:
            fail("oracle_mismatch", f"{spec['id']}: run hit digest differs from oracle")
        if observation["kind"] == "candidate" and run["candidate_order_work"] != expected_work:
            fail("oracle_mismatch", f"{spec['id']}: run candidate order work differs from oracle")
    return oracle_result(spec, expected, fixture_info)


def build_side(observation: dict[str, Any], limit: int, *, candidate: bool) -> dict[str, Any]:
    runs = []
    for run in observation["runs"]:
        item = {
            "run": run["run"],
            "wall_ns": run["wall_ns"],
            "normal_wall_ns": run["normal_wall_ns"],
            "phase_ns": dict(run["phase_ns"]),
            "phase_sum_ns": run["phase_sum_ns"],
            "counts": dict(run["counts"]),
            "outcome": dict(run["outcome"]),
            "search_outcome": dict(run["search_outcome"]),
            "hits_sha256": run["hits_sha256"],
        }
        if candidate:
            item["candidate_order_work"] = dict(run["candidate_order_work"])
        runs.append(item)
    side: dict[str, Any] = {
        "wall_ns": B166.wall_stats(observation["wall_samples_ns"]),
        "normal_wall_ns": B166.wall_stats(observation["normal_wall_samples_ns"]),
        "candidate_order_ns": B166.wall_stats(
            [run["phase_ns"]["candidate_order_ns"] for run in observation["runs"]]
        ),
        "phase_ns": dict(observation["phase_ns"]),
        "phase_sum_ns": observation["phase_sum_ns"],
        "counters": dict(observation["counters"]),
        "outcome": dict(observation["outcome"]),
        "search_outcome": dict(observation["search_outcome"]),
        "full_hits_sha256": observation["hits_sha256"],
        "hits": [{key: hit.get(key) for key in PUBLIC_HIT_KEYS} for hit in observation["hits"]],
        "runs": runs,
    }
    if candidate:
        side["candidate_order_work"] = dict(observation["candidate_order_work"])
    return side


def parity_fields(baseline_side: dict[str, Any], candidate_side: dict[str, Any]) -> dict[str, Any]:
    return {
        "hits_equal": baseline_side["hits"] == candidate_side["hits"],
        "full_hits_sha256_equal": baseline_side["full_hits_sha256"] == candidate_side["full_hits_sha256"],
        "counters_equal": baseline_side["counters"] == candidate_side["counters"],
        "outcome_equal": baseline_side["outcome"] == candidate_side["outcome"],
        "search_outcome_equal": baseline_side["search_outcome"] == candidate_side["search_outcome"],
        "runs_counts_equal": [r["counts"] for r in baseline_side["runs"]]
        == [r["counts"] for r in candidate_side["runs"]],
        "runs_outcome_equal": [r["search_outcome"] for r in baseline_side["runs"]]
        == [r["search_outcome"] for r in candidate_side["runs"]],
        "oracle_passed_both": True,
    }


def _check_keys(value: Any, expected: set[str], context: str) -> None:
    if not isinstance(value, dict):
        fail("report_allowlist_violation", f"{context} must be an object")
    keys = set(value.keys())
    if keys != expected:
        extra = sorted(keys - expected)
        missing = sorted(expected - keys)
        fail("report_allowlist_violation", f"{context} keys mismatch (extra={extra}, missing={missing})")
    for key in keys:
        if key in FORBIDDEN_KEYS:
            fail("report_allowlist_violation", f"{context} contains forbidden key {key!r}")


def _consistency(condition: Any, message: str) -> None:
    if not condition:
        fail("report_consistency_violation", message)


def _is_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _check_hex64(value: Any, context: str) -> None:
    _consistency(
        isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) is not None,
        f"{context} must be a 64-char lowercase hex sha256",
    )


def _check_build_info(value: Any, context: str) -> None:
    _check_keys(value, BUILD_INFO_KEYS, context)
    _consistency(isinstance(value["version"], str) and bool(value["version"]), f"{context}.version invalid")
    _consistency(
        isinstance(value["commit"], str)
        and re.fullmatch(r"[0-9a-f]{40}", value["commit"]) is not None,
        f"{context}.commit invalid",
    )
    _consistency(
        isinstance(value["dirty"], str) and value["dirty"] in ("true", "false"),
        f"{context}.dirty invalid",
    )
    _consistency(_is_int(value["index_format"]) and value["index_format"] > 0, f"{context}.index_format invalid")


def _check_wall_obj(obj: Any, context: str) -> None:
    _check_keys(obj, WALL_KEYS, context)
    samples = obj["samples_ns"]
    _consistency(
        isinstance(samples, list) and len(samples) >= MIN_REPEATS,
        f"{context} samples must have >= {MIN_REPEATS} runs",
    )
    for key in ("p50", "p95", "max", "min"):
        B166.validate_bounded_ns(obj[key], f"{context}.{key}")
    for sample in samples:
        B166.validate_bounded_ns(sample, f"{context}.samples_ns[]")
    expected = B166.wall_stats([int(sample) for sample in samples])
    _consistency(obj == expected, f"{context} does not match recomputed stats")


def _check_precompute_wall(obj: Any, context: str) -> None:
    _check_keys(obj, WALL_KEYS, context)
    samples = obj["samples_ns"]
    _consistency(
        isinstance(samples, list) and len(samples) >= MIN_REPEATS,
        f"{context} samples must have >= {MIN_REPEATS} samples",
    )
    for key in ("p50", "p95", "max", "min"):
        B166.validate_bounded_ns(obj[key], f"{context}.{key}")
    for sample in samples:
        B166.validate_bounded_ns(sample, f"{context}.samples_ns[]")
    expected = B166.wall_stats([int(sample) for sample in samples])
    _consistency(obj == expected, f"{context} does not match recomputed stats")


def _check_counters_obj(counters: Any, expected: dict[str, Any], context: str) -> None:
    _check_keys(counters, set(COUNTER_FIELDS), context)
    for field in (
        "candidate_files",
        "scanned_files",
        "content_read_files",
        "content_read_bytes",
        "files_matched",
        "hits_returned",
        "non_ascii_files",
    ):
        validate_int(counters[field], f"{context}.{field}")
    for field in ("non_ascii_superset_applied", "full_scan", "truncated"):
        _consistency(isinstance(counters[field], bool), f"{context}.{field} must be boolean")
    _consistency(counters == expected, f"{context} differs from recomputed oracle counters")


def _check_search_outcome(outcome: Any, expected: dict[str, Any], context: str) -> None:
    _check_keys(outcome, SEARCH_OUTCOME_KEYS, context)
    _consistency(isinstance(outcome["degraded"], bool), f"{context}.degraded must be boolean")
    _consistency(outcome == expected, f"{context} differs from recomputed oracle outcome")


def _check_page_outcome(outcome: Any, expected: dict[str, Any], context: str) -> None:
    _check_keys(outcome, PAGE_OUTCOME_KEYS, context)
    _consistency(outcome == expected, f"{context} differs from recomputed oracle page outcome")


def _check_work(work: Any, expected: dict[str, Any], context: str) -> None:
    _check_keys(work, WORK_KEYS, context)
    _consistency(isinstance(work["full_scan_direct"], bool), f"{context}.full_scan_direct invalid")
    validate_int(work["rank_lookups"], f"{context}.rank_lookups")
    validate_int(work["sorted_files"], f"{context}.sorted_files")
    _consistency(work == expected, f"{context} differs from recomputed oracle work")


def _check_public_hits(hits: Any, expected_hits: list[dict[str, Any]], fixture_bytes: int, context: str) -> None:
    _consistency(isinstance(hits, list), f"{context} must be a list")
    expected_public = [{key: hit.get(key) for key in PUBLIC_HIT_KEYS} for hit in expected_hits]
    _consistency(hits == expected_public, f"{context} differs from recomputed raw Git blob oracle")
    for index, hit in enumerate(hits):
        _check_keys(hit, set(PUBLIC_HIT_KEYS), f"{context}[{index}]")
        _consistency(
            isinstance(hit["path"], str)
            and hit["path"]
            and not hit["path"].startswith("/")
            and not hit["path"].startswith("\\")
            and ".." not in hit["path"].split("/"),
            f"{context}[{index}].path invalid",
        )
        for key in ("line", "col"):
            _consistency(_is_int(hit[key]) and hit[key] >= 1, f"{context}[{index}].{key} invalid")
        for key in ("start_byte", "end_byte"):
            _consistency(_is_int(hit[key]) and 0 <= hit[key] <= fixture_bytes, f"{context}[{index}].{key} invalid")
        _consistency(hit["start_byte"] <= hit["end_byte"], f"{context}[{index}] range invalid")
        for key in ("start_line", "end_line", "start_character", "end_character"):
            _consistency(_is_int(hit[key]) and hit[key] >= 0, f"{context}[{index}].{key} invalid")
        for key in ("highlight_start", "highlight_end"):
            _consistency(
                hit[key] is None or (_is_int(hit[key]) and hit[key] >= 0),
                f"{context}[{index}].{key} invalid",
            )


def _check_side(
    side: Any,
    *,
    kind: str,
    spec: dict[str, Any],
    expected: dict[str, Any],
    fixture_info: dict[str, Any],
    repeats: int,
    context: str,
) -> None:
    candidate = kind == "candidate"
    _check_keys(side, SIDE_KEYS_CANDIDATE if candidate else SIDE_KEYS_BASE, context)
    _check_wall_obj(side["wall_ns"], f"{context}.wall_ns")
    _check_wall_obj(side["normal_wall_ns"], f"{context}.normal_wall_ns")
    _check_wall_obj(side["candidate_order_ns"], f"{context}.candidate_order_ns")
    phase = side["phase_ns"]
    _check_keys(phase, set(PHASE_FIELDS), f"{context}.phase_ns")
    for field in PHASE_FIELDS:
        B166.validate_bounded_ns(phase[field], f"{context}.phase_ns.{field}")
    _consistency(
        side["phase_sum_ns"] == sum(int(phase[field]) for field in PHASE_FIELDS),
        f"{context}.phase_sum_ns mismatch",
    )
    exp_counters = expected_counters(expected, fixture_info)
    _check_counters_obj(side["counters"], exp_counters, f"{context}.counters")
    exp_search = expected_search_outcome(expected, fixture_info)
    _check_search_outcome(side["search_outcome"], exp_search, f"{context}.search_outcome")
    exp_page = B166.page_envelope(int(spec["limit"]), bool(expected["truncated"]), len(expected["hits"]))
    _check_page_outcome(side["outcome"], exp_page, f"{context}.outcome")
    digest = B166.canonical_hits_sha256(expected["hits"])
    _consistency(side["full_hits_sha256"] == digest, f"{context}.full_hits_sha256 differs from oracle")
    _check_public_hits(side["hits"], expected["hits"], int(fixture_info["bytes"]), f"{context}.hits")
    exp_work = expected_candidate_order_work(expected)
    if candidate:
        _check_work(side["candidate_order_work"], exp_work, f"{context}.candidate_order_work")
    runs = side["runs"]
    _consistency(isinstance(runs, list) and len(runs) == repeats, f"{context}.runs count mismatch")
    for index, run in enumerate(runs):
        _check_keys(run, RUN_KEYS_CANDIDATE if candidate else RUN_KEYS_BASE, f"{context}.runs[{index}]")
        _consistency(run["run"] == index, f"{context}.runs[{index}] order mismatch")
        wall_ns = B166.validate_bounded_ns(run["wall_ns"], f"{context}.runs[{index}].wall_ns")
        B166.validate_bounded_ns(run["normal_wall_ns"], f"{context}.runs[{index}].normal_wall_ns")
        _check_keys(run["phase_ns"], set(PHASE_FIELDS), f"{context}.runs[{index}].phase_ns")
        for field in PHASE_FIELDS:
            B166.validate_bounded_ns(run["phase_ns"][field], f"{context}.runs[{index}].phase_ns.{field}")
        _consistency(
            run["phase_sum_ns"] == sum(int(run["phase_ns"][field]) for field in PHASE_FIELDS),
            f"{context}.runs[{index}].phase_sum_ns mismatch",
        )
        _consistency(
            run["phase_sum_ns"] <= wall_ns + max(1000, wall_ns // 1000),
            f"{context}.runs[{index}] phase sum exceeds wall",
        )
        _check_counters_obj(run["counts"], exp_counters, f"{context}.runs[{index}].counts")
        _check_search_outcome(
            run["search_outcome"], exp_search, f"{context}.runs[{index}].search_outcome"
        )
        _check_page_outcome(run["outcome"], exp_page, f"{context}.runs[{index}].outcome")
        _consistency(run["hits_sha256"] == digest, f"{context}.runs[{index}].hits_sha256 differs from oracle")
        if candidate:
            _check_work(
                run["candidate_order_work"], exp_work, f"{context}.runs[{index}].candidate_order_work"
            )
    _consistency(
        side["wall_ns"] == B166.wall_stats([int(run["wall_ns"]) for run in runs]),
        f"{context}.wall_ns does not match runs",
    )
    _consistency(
        side["normal_wall_ns"] == B166.wall_stats([int(run["normal_wall_ns"]) for run in runs]),
        f"{context}.normal_wall_ns does not match runs",
    )
    _consistency(
        side["candidate_order_ns"]
        == B166.wall_stats([int(run["phase_ns"]["candidate_order_ns"]) for run in runs]),
        f"{context}.candidate_order_ns does not match runs",
    )
    for field in PHASE_FIELDS:
        _consistency(
            phase[field] == B166.median_int([int(run["phase_ns"][field]) for run in runs]),
            f"{context}.phase_ns.{field} does not match runs",
        )


def validate_public_report(report: Any, forbidden_substrings: list[str] | tuple[str, ...] = ()) -> None:
    """Strict allowlist/consistency validator with independent oracle recompute."""
    try:
        _validate_public_report_impl(report, forbidden_substrings)
    except B166.BenchError as exc:
        raise BenchError(exc.code, exc.message) from exc


def _validate_public_report_impl(
    report: Any, forbidden_substrings: list[str] | tuple[str, ...] = ()
) -> None:
    _check_keys(
        report,
        {
            "schema",
            "schema_version",
            "kind",
            "baseline_binary",
            "baseline_probe",
            "candidate_binary",
            "candidate_probe",
            "environment",
            "parameters",
            "sizes",
            "phase_boundaries",
            "limitations",
            "controls",
        },
        "report",
    )
    if report["schema"] != SCHEMA or report["schema_version"] != SCHEMA_VERSION:
        fail("report_allowlist_violation", "report schema identity mismatch")
    if report["kind"] != KIND:
        fail("report_allowlist_violation", "report kind mismatch")
    _check_keys(report["baseline_binary"], BINARY_KEYS, "baseline_binary")
    _check_keys(report["candidate_binary"], BINARY_KEYS, "candidate_binary")
    _check_build_info(report["baseline_binary"]["build_info"], "baseline_binary.build_info")
    _check_build_info(report["candidate_binary"]["build_info"], "candidate_binary.build_info")
    _check_hex64(report["baseline_binary"]["sha256"], "baseline_binary.sha256")
    _check_hex64(report["candidate_binary"]["sha256"], "candidate_binary.sha256")
    _consistency(report["baseline_binary"]["build_info"]["commit"] == BASELINE_COMMIT, "baseline commit mismatch")
    _consistency(report["baseline_binary"]["build_info"]["dirty"] == "false", "baseline binary dirty")
    _consistency(report["candidate_binary"]["build_info"]["dirty"] == "false", "candidate binary dirty")
    _consistency(
        report["candidate_binary"]["build_info"]["commit"] != BASELINE_COMMIT,
        "candidate commit must differ from baseline commit",
    )
    _consistency(
        report["baseline_binary"]["build_info"]["index_format"]
        == report["candidate_binary"]["build_info"]["index_format"],
        "index formats differ between baseline and candidate",
    )
    for side_name, expected_schema, expected_version in (
        ("baseline_probe", BASELINE_PROBE_SCHEMA, BASELINE_PROBE_SCHEMA_VERSION),
        ("candidate_probe", CANDIDATE_PROBE_SCHEMA, CANDIDATE_PROBE_SCHEMA_VERSION),
    ):
        probe = report[side_name]
        _check_keys(probe, PROBE_KEYS, side_name)
        _check_hex64(probe["sha256"], f"{side_name}.sha256")
        _check_build_info(probe["build_info"], f"{side_name}.build_info")
        binary_key = "baseline_binary" if side_name == "baseline_probe" else "candidate_binary"
        _consistency(
            probe["build_info"] == report[binary_key]["build_info"],
            f"{side_name} build info differs from its binary",
        )
        _consistency(probe["schema"] == expected_schema, f"{side_name} schema mismatch")
        _consistency(probe["schema_version"] == expected_version, f"{side_name} schema_version mismatch")
        _consistency(probe["measurement_order"] == MEASUREMENT_ORDER, f"{side_name} measurement_order mismatch")
    _check_keys(report["environment"], ENVIRONMENT_KEYS, "environment")
    _consistency(report["environment"]["timing_method"] == "probe_in_process", "timing_method mismatch")
    _check_keys(report["parameters"], PARAMETER_KEYS, "parameters")
    params = report["parameters"]
    _consistency(params["baseline_commit"] == BASELINE_COMMIT, "parameters.baseline_commit mismatch")
    _consistency(params["measurement_order"] == MEASUREMENT_ORDER, "parameters.measurement_order mismatch")
    _consistency(_is_int(params["repeats"]) and MIN_REPEATS <= params["repeats"] <= MAX_REPEATS, "parameters.repeats invalid")
    _consistency(_is_int(params["warmup"]) and MIN_WARMUP <= params["warmup"] <= MAX_WARMUP, "parameters.warmup invalid")
    params_sizes = params.get("sizes")
    _consistency(
        isinstance(params_sizes, list)
        and 1 <= len(params_sizes) <= MAX_SIZES
        and all(_is_int(value) and 0 < value <= MAX_FILES for value in params_sizes),
        "parameters.sizes must be a non-empty bounded list of positive integers",
    )
    expected_ids = [spec["id"] for spec in BENCH_QUERIES]
    _consistency(params["query_ids"] == expected_ids, "parameters.query_ids mismatch")
    _check_keys(report["phase_boundaries"], PHASE_BOUNDARY_KEYS, "phase_boundaries")
    if report["phase_boundaries"]["double_counted"] is not False:
        fail("report_allowlist_violation", "phase boundaries must state no double counting")
    if report["phase_boundaries"]["non_overlapping_sequential"] is not True:
        fail("report_allowlist_violation", "phase boundaries must state sequential non-overlap")
    if list(report["phase_boundaries"]["ordering"]) != list(PHASE_FIELDS):
        fail("report_allowlist_violation", "phase boundary ordering mismatch")
    if not isinstance(report["limitations"], list) or not report["limitations"]:
        fail("report_allowlist_violation", "limitations must be a non-empty list")
    if not all(isinstance(item, str) for item in report["limitations"]):
        fail("report_allowlist_violation", "limitations entries must be strings")
    _check_keys(report["controls"], TOP_CONTROL_KEYS, "controls")
    for key in TOP_CONTROL_KEYS:
        _consistency(report["controls"][key] is True, f"report.controls.{key} not true")
    sizes = report["sizes"]
    _consistency(isinstance(sizes, list) and sizes, "sizes must be a non-empty list")
    report_sizes = [item.get("files") if isinstance(item, dict) else None for item in sizes]
    if report_sizes != params_sizes:
        fail("report_allowlist_violation", "sizes list differs from parameters.sizes")
    spec_by_id = {spec["id"]: spec for spec in BENCH_QUERIES}
    prev_size: int | None = None
    for size_entry in sizes:
        _check_keys(size_entry, SIZE_KEYS, "size")
        _consistency(_is_int(size_entry["files"]) and size_entry["files"] > 0, "size.files invalid")
        size = int(size_entry["files"])
        _consistency(prev_size is None or size > prev_size, "sizes must be strictly ordered")
        prev_size = size
        fixture = size_entry["fixture"]
        _check_keys(fixture, FIXTURE_KEYS, "size.fixture")
        _check_hex64(fixture["manifest_sha256"], "fixture.manifest_sha256")
        _consistency(fixture["manifest_algorithm"] == B166.MANIFEST_ALGORITHM, "fixture manifest algorithm mismatch")
        _consistency(fixture["files"] == size, "fixture files mismatch")
        _consistency(fixture["seed"] == params["seed"], "fixture seed mismatch")
        _consistency(fixture["non_ascii_ratio"] == params["non_ascii_ratio"], "fixture ratio mismatch")
        recomputed_blobs = B166.fixture_blobs_from_params(size, int(params["seed"]), float(params["non_ascii_ratio"]))
        recomputed_manifest = B166.fixture_manifest_sha256(recomputed_blobs)
        recomputed_bytes = sum(len(raw) for _, raw in recomputed_blobs)
        recomputed_non_ascii = B166.non_ascii_target(size, float(params["non_ascii_ratio"]))
        _consistency(fixture["manifest_sha256"] == recomputed_manifest, "fixture manifest digest mismatch")
        _consistency(fixture["bytes"] == recomputed_bytes, "fixture bytes differ from manifest")
        _consistency(fixture["non_ascii_files"] == recomputed_non_ascii, "fixture non_ascii count differs from manifest")
        fixture_info = {
            "files": size,
            "bytes": recomputed_bytes,
            "non_ascii_files": recomputed_non_ascii,
            "seed": int(params["seed"]),
            "non_ascii_ratio": float(params["non_ascii_ratio"]),
            "manifest_sha256": recomputed_manifest,
            "manifest_algorithm": B166.MANIFEST_ALGORITHM,
        }
        index_entry = size_entry["index"]
        _check_keys(index_entry, INDEX_KEYS, "size.index")
        _consistency(
            index_entry["format"] == report["candidate_binary"]["build_info"]["index_format"],
            "index format mismatch",
        )
        _consistency(index_entry["indexed_files"] == size, "indexed file count mismatch")
        precompute = size_entry["candidate_precompute"]
        _check_keys(precompute, PRECOMPUTE_KEYS, "size.candidate_precompute")
        memory = precompute["memory"]
        _check_keys(memory, PRECOMPUTE_MEMORY_KEYS, "candidate_precompute.memory")
        for key in PRECOMPUTE_MEMORY_KEYS:
            validate_int(memory[key], f"candidate_precompute.memory.{key}")
        _consistency(memory["files"] == size, "precompute files mismatch")
        _consistency(memory["file_scan_order_entries"] == size, "precompute order entries mismatch")
        _consistency(memory["doc_order_rank_entries"] == size, "precompute rank entries mismatch")
        _consistency(
            memory["estimated_heap_bytes"]
            == memory["file_scan_order_estimated_heap_bytes"]
            + memory["doc_order_rank_estimated_heap_bytes"],
            "precompute heap total mismatch",
        )
        _consistency(memory["estimated_heap_bytes"] > 0, "precompute heap estimate must be positive")
        invocations = validate_int(precompute["probe_invocations"], "candidate_precompute.probe_invocations")
        _consistency(invocations == len(BENCH_QUERIES), "candidate precompute invocation count mismatch")
        for field in ("order_sort_ns", "rank_map_build_ns", "precompute_ns", "snapshot_load_ns"):
            _check_precompute_wall(precompute[field], f"candidate_precompute.{field}")
            _consistency(
                len(precompute[field]["samples_ns"]) == invocations,
                f"candidate_precompute.{field} sample count mismatch",
            )
        for index in range(invocations):
            total = (
                int(precompute["order_sort_ns"]["samples_ns"][index])
                + int(precompute["rank_map_build_ns"]["samples_ns"][index])
            )
            _consistency(
                total == int(precompute["precompute_ns"]["samples_ns"][index]),
                "precompute_ns sample does not equal sort + rank map build",
            )
        _check_keys(size_entry["controls"], SIZE_CONTROL_KEYS, "size.controls")
        for key in SIZE_CONTROL_KEYS:
            _consistency(size_entry["controls"][key] is True, f"size.controls.{key} not true")
        queries = size_entry["queries"]
        _consistency(isinstance(queries, list) and len(queries) == len(BENCH_QUERIES), "size.queries mismatch")
        _consistency(
            [item.get("id") if isinstance(item, dict) else None for item in queries] == expected_ids,
            "size.queries must be frozen ids in exact order",
        )
        for query in queries:
            _check_keys(query, QUERY_KEYS, "query")
            spec = spec_by_id[query["id"]]
            _consistency(query["category"] == spec["category"], "query category mismatch")
            _consistency(query["limit"] == int(spec["limit"]), "query limit mismatch")
            expected = B166.build_oracle(spec, recomputed_blobs)
            oracle = query["oracle"]
            _check_keys(oracle, ORACLE_KEYS, "query.oracle")
            _consistency(oracle == oracle_result(spec, expected, fixture_info), "query.oracle mismatch")
            _consistency(oracle["passed"] is True, "query oracle not passed")
            _check_side(
                query["baseline"],
                kind="baseline",
                spec=spec,
                expected=expected,
                fixture_info=fixture_info,
                repeats=int(params["repeats"]),
                context=f"{size}/{query['id']}.baseline",
            )
            _check_side(
                query["candidate"],
                kind="candidate",
                spec=spec,
                expected=expected,
                fixture_info=fixture_info,
                repeats=int(params["repeats"]),
                context=f"{size}/{query['id']}.candidate",
            )
            expected_parity = parity_fields(query["baseline"], query["candidate"])
            _consistency(query["parity"] == expected_parity, "query.parity mismatch")
            for key in PARITY_KEYS:
                _consistency(query["parity"][key] is True, f"query.parity.{key} not true")
            _check_keys(query["comparison"], COMPARISON_KEYS, "query.comparison")
            _consistency(
                query["comparison"] == comparison_stats(query["baseline"], query["candidate"]),
                "query.comparison mismatch",
            )
    def walk(value: Any) -> None:
        if isinstance(value, dict):
            for key, child in value.items():
                if str(key) in FORBIDDEN_KEYS:
                    fail("report_allowlist_violation", f"forbidden key {key!r}")
                walk(child)
        elif isinstance(value, list):
            for child in value:
                walk(child)
    walk(report)
    if forbidden_substrings:
        serialized = json.dumps(report, ensure_ascii=False, sort_keys=True)
        leaked = [marker for marker in forbidden_substrings if marker and marker in serialized]
        if leaked:
            fail("report_allowlist_violation", f"public report contains {len(leaked)} forbidden path/marker(s)")


def resolve_probe(binary: Path, explicit: str | None, *, candidate: bool) -> Path:
    if explicit:
        probe = Path(explicit)
        if not probe.is_file():
            fail("probe_failed", "explicit probe path does not exist")
        return probe
    env_name = "XREF_CANDIDATE_PROBE" if candidate else "XREF_BASELINE_PROBE"
    env_probe = os.environ.get(env_name, "")
    if env_probe:
        probe = Path(env_probe)
        if not probe.is_file():
            fail("probe_failed", f"{env_name} path does not exist")
        return probe
    suffix = ".exe" if os.name == "nt" else ""
    names = ["candidate_order_probe", "search_phase_probe"] if candidate else ["search_phase_probe"]
    candidates: list[Path] = []
    for name in names:
        candidates.append(binary.resolve().parent / "examples" / f"{name}{suffix}")
        candidates.append(binary.resolve().parent / "examples" / name)
        for profile in ("release", "debug"):
            candidates.append(HERE.parent / "target" / profile / "examples" / f"{name}{suffix}")
    for probe in candidates:
        if probe.is_file():
            return probe
    fail("probe_failed", "probe executable not found")


def is_windows_reserved_name(name: str) -> bool:
    return B166.is_windows_reserved_name(name)


def output_guard(path_text: str) -> Path | None:
    if path_text == "-":
        return None
    if not isinstance(path_text, str) or not path_text:
        fail("bad_arguments", "--out must be '-' or a file path")
    raw_path = Path(path_text)
    if str(raw_path) in ("", "."):
        fail("output_path_unsafe", "refusing invalid output path")
    if raw_path.name == "" or raw_path.name in (".", ".."):
        fail("output_path_unsafe", "refusing invalid output leaf")
    for part in raw_path.parts:
        if part not in ("/", "\\") and is_windows_reserved_name(part):
            fail("output_reserved_name", "refusing reserved Windows device file name")
    try:
        if os.path.lexists(str(raw_path)):
            if os.path.islink(str(raw_path)):
                fail("output_symlink", "refusing symlink output path (including dangling symlink)")
            fail("output_exists", "refusing to overwrite an existing output path")
    except OSError:
        fail("output_path_unsafe", "unable to inspect output path")
    if raw_path.is_symlink():
        fail("output_symlink", "refusing symlink output path")
    probe = raw_path.absolute()
    current = Path(probe.anchor) if probe.anchor else Path()
    for part in probe.parts[len(current.parts) if current.anchor else 0 :]:
        current = current / part
        try:
            if os.path.islink(str(current)):
                fail("output_symlink", "refusing output path with symlink component")
            if current.exists() and current != probe and not current.is_dir():
                fail("output_parent_missing", "output ancestor is not a directory")
        except OSError:
            fail("output_path_unsafe", "unable to inspect output path")
    if not raw_path.parent.is_dir():
        fail("output_parent_missing", "output parent directory does not exist")
    return raw_path


def write_json_new(path: Path | None, obj: Any) -> None:
    data = json.dumps(obj, ensure_ascii=True, indent=2) + "\n"
    if path is None:
        sys.stdout.write(data)
        sys.stdout.flush()
        return
    try:
        fd = os.open(str(path), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
    except FileExistsError:
        fail("output_exists", "refusing to overwrite an existing output path")
    except FileNotFoundError:
        fail("output_parent_missing", "output parent directory does not exist")
    except OSError:
        fail("output_path_unsafe", "unable to create output file")
    with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as handle:
        handle.write(data)


def _precompute_sample_stats(samples: list[int]) -> dict[str, Any]:
    return B166.wall_stats(samples)


def run_benchmark(args: argparse.Namespace) -> dict[str, Any]:
    sizes = (
        parse_sizes(args.sizes)
        if isinstance(args.sizes, str)
        else sorted(int(value) for value in args.sizes)
    )
    if (
        not sizes
        or len(sizes) > MAX_SIZES
        or len(set(sizes)) != len(sizes)
        or any(value <= 0 or value > MAX_FILES for value in sizes)
    ):
        fail("bad_arguments", "sizes must be 1..=4 distinct positive bounded integers")
    if not isinstance(args.seed, int) or args.seed <= 0:
        fail("bad_arguments", "--seed must be a positive integer")
    if (
        isinstance(args.non_ascii_ratio, bool)
        or not isinstance(args.non_ascii_ratio, (int, float))
        or not math.isfinite(float(args.non_ascii_ratio))
        or not (0.0 <= float(args.non_ascii_ratio) <= 1.0)
    ):
        fail("bad_arguments", "--non-ascii-ratio must be in [0, 1]")
    if not isinstance(args.repeats, int) or not (MIN_REPEATS <= args.repeats <= MAX_REPEATS):
        fail("bad_arguments", f"--repeats must be in {MIN_REPEATS}..={MAX_REPEATS}")
    if not isinstance(args.warmup, int) or not (MIN_WARMUP <= args.warmup <= MAX_WARMUP):
        fail("bad_arguments", f"--warmup must be in {MIN_WARMUP}..={MAX_WARMUP}")
    output_path = output_guard(args.out)

    baseline_binary = Path(args.baseline_binary)
    candidate_binary = Path(args.binary)
    if not baseline_binary.is_file():
        fail("binary_not_found", "baseline xref binary not found")
    if not candidate_binary.is_file():
        fail("binary_not_found", "candidate xref binary not found")
    baseline_build = B166.get_build_info(baseline_binary)
    candidate_build = B166.get_build_info(candidate_binary)
    if baseline_build["commit"] != BASELINE_COMMIT or baseline_build["dirty"] != "false":
        fail("binary_identity_invalid", "baseline must be clean 85401c0 binary")
    if candidate_build["dirty"] != "false" or not re.fullmatch(r"[0-9a-f]{40}", candidate_build["commit"]):
        fail("binary_identity_invalid", "candidate must be a clean exact commit binary")
    if candidate_build["commit"] == BASELINE_COMMIT:
        fail("binary_identity_invalid", "candidate commit must differ from baseline commit")
    if candidate_build["index_format"] != baseline_build["index_format"]:
        fail("binary_identity_invalid", "baseline/candidate index_format differ")
    baseline_probe = resolve_probe(baseline_binary, args.baseline_probe or None, candidate=False)
    candidate_probe = resolve_probe(candidate_binary, args.probe or None, candidate=True)
    baseline_probe_sha = B166.file_sha256(baseline_probe)
    candidate_probe_sha = B166.file_sha256(candidate_probe)

    with tempfile.TemporaryDirectory(prefix="xref-candidate-order-") as tmp:
        work_root = Path(tmp)
        resources = B166.check_resources(sizes, float(args.non_ascii_ratio), work_root)
        size_reports: list[dict[str, Any]] = []
        all_oracle_ok = True
        all_parity_ok = True
        all_phase_ok = True
        all_work_ok = True
        for size in sizes:
            size_dir = work_root / f"size-{size}"
            repo_dir = size_dir / "repo"
            index_dir = size_dir / "index"
            fixture_info = B166.generate_fixture(
                repo_dir, size, int(args.seed), float(args.non_ascii_ratio)
            )
            B166.create_git_fixture(repo_dir)
            blobs = B166.read_git_blobs(repo_dir)
            if len(blobs) != size:
                fail("oracle_failed", f"raw Git blob count {len(blobs)} != fixture size {size}")
            if sum(len(raw) for _, raw in blobs) != fixture_info["bytes"]:
                fail("oracle_failed", "raw Git blob byte total differs from fixture")
            fixture_info["manifest_sha256"] = B166.fixture_manifest_sha256(blobs)
            fixture_info["manifest_algorithm"] = B166.MANIFEST_ALGORITHM
            index_result = B166.run_capture(
                [candidate_binary, "index", repo_dir, "--out", index_dir, "--json"],
                timeout=900,
                env=B166.git_env(),
            )
            if index_result.returncode != 0:
                stderr = index_result.stderr.decode("utf-8", errors="replace")[-1000:]
                fail("index_failed", f"xref index failed ({index_result.returncode}): {stderr!r}")
            try:
                index_summary = json.loads(index_result.stdout.decode("utf-8", errors="replace"))
            except json.JSONDecodeError:
                fail("index_failed", "xref index --json did not emit valid JSON")
            if int(index_summary.get("files", -1)) != size:
                fail("index_failed", "indexed file count differs from fixture size")
            if not (index_dir / "CURRENT").is_file():
                fail("index_failed", "index output is missing CURRENT")
            snapshot = (index_dir / "CURRENT").read_text(encoding="utf-8").strip()
            if not snapshot:
                fail("index_failed", "index CURRENT is empty")
            index_files, index_bytes = B166.dir_stats(index_dir)
            query_reports: list[dict[str, Any]] = []
            precompute_samples: dict[str, list[int]] = {
                "order_sort_ns": [],
                "rank_map_build_ns": [],
                "precompute_ns": [],
                "snapshot_load_ns": [],
            }
            precompute_memory: dict[str, Any] | None = None
            size_oracle_ok = True
            size_parity_ok = True
            size_phase_ok = True
            size_work_ok = True
            for spec in BENCH_QUERIES:
                baseline_obs = run_probe_query(
                    baseline_probe,
                    "baseline",
                    index_dir,
                    snapshot,
                    spec,
                    repeats=int(args.repeats),
                    warmups=int(args.warmup),
                    expected_build_info=baseline_build,
                    expected_probe_sha256=baseline_probe_sha,
                )
                candidate_obs = run_probe_query(
                    candidate_probe,
                    "candidate",
                    index_dir,
                    snapshot,
                    spec,
                    repeats=int(args.repeats),
                    warmups=int(args.warmup),
                    expected_build_info=candidate_build,
                    expected_probe_sha256=candidate_probe_sha,
                )
                expected = B166.build_oracle(spec, blobs)
                baseline_oracle = validate_observation_against_oracle(
                    spec, baseline_obs, expected, fixture_info
                )
                candidate_oracle = validate_observation_against_oracle(
                    spec, candidate_obs, expected, fixture_info
                )
                if baseline_oracle["passed"] is not True or candidate_oracle["passed"] is not True:
                    size_oracle_ok = False
                baseline_side = build_side(baseline_obs, int(spec["limit"]), candidate=False)
                candidate_side = build_side(candidate_obs, int(spec["limit"]), candidate=True)
                parity = parity_fields(baseline_side, candidate_side)
                if not all(parity[key] for key in PARITY_KEYS):
                    fail("parity_mismatch", f"{spec['id']}: baseline/candidate exact parity failed: {parity}")
                comparison = comparison_stats(baseline_side, candidate_side)
                stats = candidate_obs["candidate_order_stats"]
                memory = {
                    "files": stats["files"],
                    "file_scan_order_entries": stats["file_scan_order_entries"],
                    "file_scan_order_estimated_heap_bytes": stats["file_scan_order_estimated_heap_bytes"],
                    "doc_order_rank_entries": stats["doc_order_rank_entries"],
                    "doc_order_rank_estimated_heap_bytes": stats["doc_order_rank_estimated_heap_bytes"],
                    "estimated_heap_bytes": stats["estimated_heap_bytes"],
                }
                if precompute_memory is None:
                    precompute_memory = memory
                elif precompute_memory != memory:
                    fail("report_consistency_violation", "candidate precompute memory stats changed across probes")
                precompute_samples["order_sort_ns"].append(int(stats["order_sort_ns"]))
                precompute_samples["rank_map_build_ns"].append(int(stats["rank_map_build_ns"]))
                precompute_samples["precompute_ns"].append(int(stats["precompute_ns"]))
                precompute_samples["snapshot_load_ns"].append(int(candidate_obs["snapshot_load_ns"]))
                query_reports.append(
                    {
                        "id": spec["id"],
                        "category": spec["category"],
                        "limit": int(spec["limit"]),
                        "oracle": candidate_oracle,
                        "baseline": baseline_side,
                        "candidate": candidate_side,
                        "comparison": comparison,
                        "parity": parity,
                    }
                )
            assert precompute_memory is not None
            size_report = {
                "files": size,
                "fixture": B166.public_fixture_info(fixture_info),
                "index": {
                    "indexed_files": int(index_summary.get("files", size)),
                    "skipped_files": int(index_summary.get("skipped_files", 0)),
                    "symbols": int(index_summary.get("symbols", 0)),
                    "refs": int(index_summary.get("refs", 0)),
                    "index_files": int(index_files),
                    "index_bytes": int(index_bytes),
                    "format": int(index_summary.get("index_format", candidate_build["index_format"]))
                    if isinstance(index_summary.get("index_format"), int)
                    else int(candidate_build["index_format"]),
                },
                "candidate_precompute": {
                    "memory": precompute_memory,
                    "order_sort_ns": _precompute_sample_stats(precompute_samples["order_sort_ns"]),
                    "rank_map_build_ns": _precompute_sample_stats(precompute_samples["rank_map_build_ns"]),
                    "precompute_ns": _precompute_sample_stats(precompute_samples["precompute_ns"]),
                    "snapshot_load_ns": _precompute_sample_stats(precompute_samples["snapshot_load_ns"]),
                    "probe_invocations": len(BENCH_QUERIES),
                },
                "queries": query_reports,
                "controls": {
                    "oracle_passed": bool(size_oracle_ok),
                    "exact_baseline_candidate_parity": bool(size_parity_ok),
                    "phase_no_double_count": bool(size_phase_ok),
                    "candidate_order_work_verified": bool(size_work_ok),
                },
            }
            size_reports.append(size_report)
            all_oracle_ok = all_oracle_ok and size_oracle_ok
            all_parity_ok = all_parity_ok and size_parity_ok
            all_phase_ok = all_phase_ok and size_phase_ok
            all_work_ok = all_work_ok and size_work_ok

        environment = B166.collect_resources(work_root)
        environment["timing_method"] = "probe_in_process"
        report = {
            "schema": SCHEMA,
            "schema_version": SCHEMA_VERSION,
            "kind": KIND,
            "baseline_binary": {
                "name": baseline_binary.name,
                "sha256": B166.file_sha256(baseline_binary),
                "build_info": baseline_build,
            },
            "baseline_probe": {
                "name": baseline_probe.name,
                "sha256": baseline_probe_sha,
                "build_info": baseline_build,
                "schema": BASELINE_PROBE_SCHEMA,
                "schema_version": BASELINE_PROBE_SCHEMA_VERSION,
                "measurement_order": MEASUREMENT_ORDER,
            },
            "candidate_binary": {
                "name": candidate_binary.name,
                "sha256": B166.file_sha256(candidate_binary),
                "build_info": candidate_build,
            },
            "candidate_probe": {
                "name": candidate_probe.name,
                "sha256": candidate_probe_sha,
                "build_info": candidate_build,
                "schema": CANDIDATE_PROBE_SCHEMA,
                "schema_version": CANDIDATE_PROBE_SCHEMA_VERSION,
                "measurement_order": MEASUREMENT_ORDER,
            },
            "environment": environment,
            "parameters": {
                "sizes": sizes,
                "seed": int(args.seed),
                "non_ascii_ratio": float(args.non_ascii_ratio),
                "repeats": int(args.repeats),
                "warmup": int(args.warmup),
                "query_ids": [spec["id"] for spec in BENCH_QUERIES],
                "measurement_order": MEASUREMENT_ORDER,
                "baseline_commit": BASELINE_COMMIT,
            },
            "sizes": size_reports,
            "phase_boundaries": copy.deepcopy(PHASE_BOUNDARIES),
            "limitations": list(LIMITATIONS),
            "controls": {
                "oracle_passed": bool(all_oracle_ok),
                "exact_baseline_candidate_parity": bool(all_parity_ok),
                "phase_no_double_count": bool(all_phase_ok),
                "candidate_order_work_verified": bool(all_work_ok),
            },
        }
        forbidden = [
            str(work_root),
            str(repo_dir) if "repo_dir" in locals() else "",
            str(index_dir) if "index_dir" in locals() else "",
            str(baseline_binary.resolve().parent),
            str(candidate_binary.resolve().parent),
            str(baseline_probe.resolve()),
            str(candidate_probe.resolve()),
        ] + [B166.query_string(spec) for spec in BENCH_QUERIES] + [
            spec["text"] for spec in BENCH_QUERIES
        ]
        validate_public_report(report, forbidden)
        write_json_new(output_path, report)
        return report


class JsonArgumentParser(argparse.ArgumentParser):
    def error(self, message: str) -> None:  # type: ignore[override]
        fail("bad_arguments", message)


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = JsonArgumentParser(description=__doc__, add_help=True)
    parser.add_argument(
        "--baseline-binary",
        default=os.environ.get("XREF_BASELINE_BIN", ""),
        help="clean 85401c0 xref binary used as baseline",
    )
    parser.add_argument(
        "--baseline-probe",
        default="",
        help="explicit baseline search_phase_probe executable",
    )
    parser.add_argument(
        "--binary",
        default=os.environ.get("XREF_BIN", "target/release/xref"),
        help="clean candidate xref binary",
    )
    parser.add_argument(
        "--probe",
        default="",
        help="explicit candidate_order_probe executable",
    )
    parser.add_argument(
        "--sizes",
        default=",".join(str(size) for size in DEFAULT_SIZES),
        help="comma-separated fixture file counts (default: 10000,100000)",
    )
    parser.add_argument("--seed", type=int, default=DEFAULT_SEED)
    parser.add_argument(
        "--non-ascii-ratio",
        "--non-ascii-fraction",
        dest="non_ascii_ratio",
        type=float,
        default=DEFAULT_NON_ASCII_RATIO,
    )
    parser.add_argument("--repeats", type=int, default=DEFAULT_REPEATS)
    parser.add_argument("--warmup", type=int, default=DEFAULT_WARMUP)
    parser.add_argument("--out", default="-", help="new report path or '-' for stdout")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    try:
        args = parse_args(argv)
        run_benchmark(args)
        return 0
    except BenchError as exc:
        payload = {
            "ok": False,
            "status": "failed",
            "schema": SCHEMA,
            "error": {"code": exc.code, "message": exc.message},
        }
        sys.stdout.write(json.dumps(payload, ensure_ascii=True, indent=2) + "\n")
        sys.stdout.flush()
        if exc.code in (
            "output_exists",
            "output_symlink",
            "output_reserved_name",
            "output_parent_missing",
            "output_path_unsafe",
            "bad_arguments",
            "insufficient_disk",
            "insufficient_memory",
            "insufficient_resources",
            "binary_not_found",
            "binary_identity_invalid",
        ):
            return 2
        return 1
    except KeyboardInterrupt:
        payload = {
            "ok": False,
            "status": "failed",
            "schema": SCHEMA,
            "error": {"code": "interrupted", "message": "interrupted"},
        }
        sys.stdout.write(json.dumps(payload, ensure_ascii=True, indent=2) + "\n")
        return 1
    except B166.BenchError as exc:
        payload = {
            "ok": False,
            "status": "failed",
            "schema": SCHEMA,
            "error": {"code": exc.code, "message": exc.message},
        }
        sys.stdout.write(json.dumps(payload, ensure_ascii=True, indent=2) + "\n")
        return 1
    except Exception as exc:  # pragma: no cover - defensive boundary
        payload = {
            "ok": False,
            "status": "failed",
            "schema": SCHEMA,
            "error": {"code": "internal_error", "message": f"{type(exc).__name__}: {exc}"},
        }
        sys.stdout.write(json.dumps(payload, ensure_ascii=True, indent=2) + "\n")
        return 1


if __name__ == "__main__":
    sys.exit(main())
