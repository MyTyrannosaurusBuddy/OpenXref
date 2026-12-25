#!/usr/bin/env python3
"""Public reproducible Android17 line-table deferral A/B measurement (#177).

This harness measures the #175 deferred full-text line-table construction on
the same fixed existing authorized Android17 three-repo immutable format22
snapshot and the same frozen #164 2 `search_unique` + 1 `search_no_hit`
queries.  Two independent measurements are kept strictly separate:

- Loopback HTTP warm single-read A/B: two independent read-only `xref serve`
  readers on read-only copies of the source artifact, fixed pin, 3 interleaved
  AB/BA/AB groups x 3 measured repeats per query/side, one discarded warmup
  pass per side.  Raw ordered responses are validated against the frozen local
  oracle and required to be exactly paired between baseline and candidate.
- In-process probe measurement on the same read-only copies via immutable
  read-only SQLite (`mode=ro&immutable=1`): baseline #166
  `search_phase_probe` v2 and candidate #175 `line_table_probe` v1, 3 AB/BA/AB
  groups x 3 measured runs per query/side (warmup=1 per invocation), reporting
  baseline legacy `content_read_files` line-table builds, candidate actual
  `line_table_builds`, semantic counters, 9 phases, normal vs metric wall and
  observer overhead.  HTTP wall and probe wall are never mixed.

Two modes:
- `authorized`: exact clean static-musl release baseline commit
  `27f9d019f19f4f19e4c65d229ce2e5752c94c0f5` versus candidate commit
  `c00a5b513cef4fa6a11db6f19c8d6cb7873abaa3`, existing immutable artifact
  and existing read-only copies, frozen #164 private workload and verified
  frozen #169 public reference counts.  No capture/index rebuild/deploy.
- `synthetic`: public deterministic real temporary Git A/B two-generation
  fixture with dirty/future-C state, wrong-pin and cross-generation controls,
  normal/zero-hit/post-limit semantics, real local binaries and probes.

Public output is a strict allowlisted, redacted JSON report; raw probe
stdout/hits, queries, pins, private config/oracles and optional raw HTTP
responses are only written to an optional 0600 private evidence file.
`--verify-report PATH` offline verifies current script digest, schema,
allowlist, frozen reference/synthetic oracle constraints and recomputes every
summary/p50/p95/delta/ratio/observer-overhead/phase/verdict from raw events.
"""

from __future__ import annotations

import argparse
import copy
import hashlib
import importlib.util
import json
import math
import os
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent


def _load_module(name: str, filename: str):
    path = HERE / filename
    spec = importlib.util.spec_from_file_location(name, path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load {filename}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


B164 = _load_module("bench_musl_mixed_workload_177", "bench-musl-mixed-workload.py")
B166 = _load_module("bench_search_latency_177", "bench-search-latency.py")
B169 = _load_module("bench_android17_search_ab_177", "bench-android17-search-ab.py")
B171 = _load_module("bench_android17_search_phase_177", "bench-android17-search-phase.py")


class BenchError(Exception):
    """Typed harness failure with a stable code."""

    def __init__(self, code: str, message: str):
        super().__init__(message)
        self.code = code
        self.message = message


HarnessError = BenchError


def fail(code: str, message: str) -> None:
    raise BenchError(code, message)


_seen_modules: set[int] = set()


def _unify_errors(module: Any) -> None:
    if module is None or id(module) in _seen_modules:
        return
    _seen_modules.add(id(module))
    if hasattr(module, "BenchError"):
        module.BenchError = BenchError
    if hasattr(module, "fail"):
        module.fail = fail
    for attr in ("B164", "B166", "B169", "B171", "BENCH"):
        _unify_errors(getattr(module, attr, None))


for _module in (B164, B166, B169, B171):
    _unify_errors(_module)

TOOL = "tools/bench-android17-line-table-ab.py"
SCHEMA = "openxref-android17-line-table-ab-v1"
SCHEMA_VERSION = 1
KIND = "public-environment-diagnostic"
PRIVATE_SCHEMA = "openxref-android17-line-table-ab-private-evidence-v1"
PROVENANCE_SCHEMA = "openxref-build-provenance-v1"
PROVENANCE_KEYS = {
    "schema",
    "code_commit",
    "version",
    "index_format",
    "dirty",
    "target",
    "profile",
    "cargo_locked",
    "binary_sha256",
    "rustc_version",
}

BASELINE_COMMIT = "27f9d019f19f4f19e4c65d229ce2e5752c94c0f5"
CANDIDATE_COMMIT = "c00a5b513cef4fa6a11db6f19c8d6cb7873abaa3"
AUTHORIZED_VERSION = "0.1.0"
AUTHORIZED_INDEX_FORMAT = 22
AUTHORIZED_MUSL_TARGET = "x86_64-unknown-linux-musl"
AUTHORIZED_PROFILE = "release"
AUTHORIZED_SNAPSHOT_FIXED_SCALE = {
    "files": 103033,
    "symbols": 2866954,
    "refs": 19139032,
}
AUTHORIZED_SNAPSHOT_AGGREGATE = {**AUTHORIZED_SNAPSHOT_FIXED_SCALE, "mounts": 3}
FIXTURE_KINDS = ("authorized_existing_fixed_snapshot", "public_synthetic_git_ab")
EXPECTED_LABELS = {
    "authorized_existing_fixed_snapshot": {
        "public_workload_id": "musl-146-fixed-3mount-mixed-v1",
        "pin_alias": "pin-current",
        "mount_aliases": ["repo-a", "repo-b", "repo-c"],
    },
    "public_synthetic_git_ab": {
        "public_workload_id": "public-synthetic-git-ab-v1",
        "pin_alias": "pin-a",
        "mount_aliases": ["fixture-mount-a", "fixture-mount-b"],
    },
}
REFERENCE_169_RELATIVE = "docs/data/android17-search-ab-169.results.json"
REFERENCE_169_SHA256 = "feb24f8795ab00e6c704a85c607e4d9eef04e641fa5d8824c5c009877124ea6b"
FROZEN_REFERENCE_169_PATH = HERE.parent / "docs" / "data" / "android17-search-ab-169.results.json"
REFERENCE_171_RELATIVE = "docs/data/android17-search-phase-attribution-171.results.json"
REFERENCE_171_SHA256 = "39bb192148854c023b05d7a6ff6b3c7ee9c4ee0d989581a668acc0a905af3f5c"
FROZEN_REFERENCE_171_PATH = HERE.parent / "docs" / "data" / "android17-search-phase-attribution-171.results.json"
# Historical verifier identity is accepted ONLY for the exact original
# archived #177 report bytes; any other report must bind the current script.
LEGACY_ARCHIVED_TOOL_SHA256 = "9c7830e1e5b4032c651b57691c4b50aad361ec8dae80ec609a047076ff5579c7"
LEGACY_ARCHIVED_REPORT_SHA256 = "64cc58aa11cfff178d47ebc9677e6c2fb783e7d4d2d783ac8cb9ce58e57cef75"
PROBE_REFERENCE_COUNTER_FIELDS = (
    "candidate_files",
    "scanned_files",
    "content_read_files",
    "content_read_bytes",
    "files_matched",
    "hits_returned",
    "non_ascii_files",
    "non_ascii_superset_applied",
    "full_scan",
    "truncated",
)
PROBE_REFERENCE_OUTCOME_FIELDS = (
    "complete",
    "truncated",
    "degraded",
    "full_scan",
    "hits_returned",
)

BASELINE_PROBE_SCHEMA = "openxref-search-phase-probe-v2"
BASELINE_PROBE_SCHEMA_VERSION = 2
BASELINE_PROBE_KIND = "openxref-search-phase-probe"
CANDIDATE_PROBE_SCHEMA = "openxref-line-table-probe-v1"
CANDIDATE_PROBE_SCHEMA_VERSION = 1
CANDIDATE_PROBE_KIND = "openxref-line-table-probe"
PROBE_SCHEMAS = {
    "baseline": (BASELINE_PROBE_SCHEMA, BASELINE_PROBE_SCHEMA_VERSION, BASELINE_PROBE_KIND),
    "candidate": (CANDIDATE_PROBE_SCHEMA, CANDIDATE_PROBE_SCHEMA_VERSION, CANDIDATE_PROBE_KIND),
}
LEGACY_LINE_TABLE_SOURCE = "legacy_unconditional_equals_content_read_files"
ACTUAL_LINE_TABLE_SOURCE = "actual_opt_in_line_table_builds"
PHASE_FIELDS = tuple(B166.PHASE_FIELDS)
COUNTER_FIELDS = tuple(B166.COUNTER_FIELDS)
NUMERIC_COUNTER_FIELDS = (
    "candidate_files",
    "scanned_files",
    "content_read_files",
    "content_read_bytes",
    "files_matched",
    "hits_returned",
    "non_ascii_files",
)
FLAG_COUNTER_FIELDS = (
    "non_ascii_superset_applied",
    "full_scan",
    "truncated",
)
SELECTED_CLASSES = ("search_no_hit", "search_unique")
CLASS_COUNTS = {"search_no_hit": 1, "search_unique": 2}
QUERY_ORDER = (
    ("search_unique", 0),
    ("search_unique", 1),
    ("search_no_hit", 0),
)
GROUPS = 3
HTTP_REPEATS = 3
HTTP_WARMUP_PASSES = 1
PROBE_REPEATS = 3
PROBE_WARMUP = 1
HTTP_TIMEOUT_DEFAULT_S = 30.0
PHASE_TIMEOUT_DEFAULT_S = 30.0
PROBE_TIMEOUT_S = 180
MAX_RUN_NS = PROBE_TIMEOUT_S * 1_000_000_000
MAX_DURATION_NS = 24 * 60 * 60 * 1_000_000_000
MAX_COUNT_VALUE = 10**15
BLOCK_GRACE_NS = 500 * 1_000_000
HTTP_GRACE_NS = 500 * 1_000_000
MEASUREMENT_ORDER = B166.MEASUREMENT_ORDER
SCHEDULE = (
    ("baseline", "candidate"),
    ("candidate", "baseline"),
    ("baseline", "candidate"),
)
BOUNDS = {
    "timeout_min": 0.01,
    "timeout_max": 60.0,
}

DEFAULT_SEED = 177177
DEFAULT_NON_ASCII_RATIO = 0.25
DEFAULT_SYNTHETIC_FILES = 12
MIN_SYNTHETIC_FILES = 6
MAX_SYNTHETIC_FILES = 60

SYNTHETIC_SPECS = (
    {
        "id": "unique_hit_normal",
        "category": "unique_hit_case_insensitive",
        "class": "search_unique",
        "slot": 0,
        "text": "zqx166uniquemarker",
        "case_sensitive": False,
        "path_regex": None,
        "limit": 20,
    },
    {
        "id": "limit_reached_then_misses_and_further_hit",
        "category": "post_limit_lookahead_truncated",
        "class": "search_unique",
        "slot": 1,
        "text": "q7",
        "case_sensitive": False,
        "path_regex": None,
        "limit": 1,
    },
    {
        "id": "absent_no_hit",
        "category": "absent_no_hit",
        "class": "search_no_hit",
        "slot": 0,
        "text": "no_such_177token",
        "case_sensitive": False,
        "path_regex": None,
        "limit": 20,
    },
)

OUTCOMES = ("success", "partial", "busy", "error")
ERROR_CLASSES = ("none", "transport", "timeout", "invalid_json", "busy", "http_error")
HTTP_PAYLOAD_KEYS = {
    "snapshot_id",
    "hits",
    "next_offset",
    "complete",
    "truncated",
    "candidate_files",
    "scanned_files",
    "full_scan",
}
HTTP_HIT_KEYS = {
    "path",
    "kind",
    "text",
    "start_byte",
    "end_byte",
    "start_line",
    "start_character",
    "end_line",
    "end_character",
    "highlight_start",
    "highlight_end",
}
HTTP_COUNTS_KEYS = {"candidate_files", "scanned_files", "full_scan"}

# Public report allowlist.
TOP_KEYS = {
    "schema",
    "schema_version",
    "tool",
    "tool_sha256",
    "kind",
    "fixture_kind",
    "status",
    "baseline",
    "candidate",
    "environment",
    "workload",
    "http",
    "probe",
    "controls",
    "verdict",
    "redaction",
    "limitations",
}
AUTHORIZED_EXTRA_KEYS = {"artifact", "snapshot_aggregate"}
SYNTHETIC_EXTRA_KEYS = {"fixture"}
BINARY_KEYS = {
    "code_commit",
    "version",
    "index_format",
    "dirty",
    "binary_sha256",
    "static_elf",
    "musl_release",
    "probe_binary_sha256",
    "probe_static_elf",
    "probe_musl_release",
    "probe_schema",
    "probe_schema_version",
    "provenance_verified",
}
ENVIRONMENT_KEYS = {"os_family", "os_arch", "python", "cpu_logical"}
WORKLOAD_KEYS = {
    "public_workload_id",
    "pin_alias",
    "mount_aliases",
    "selected_classes",
    "class_counts",
    "query_order",
    "groups",
    "http_warmup_passes",
    "http_repeats_per_query_per_side",
    "probe_warmup_runs",
    "probe_repeats_per_probe",
    "schedule",
    "measurement_order",
    "http_timeout_s",
    "phase_timeout_s",
    "probe_timeout_s",
    "single_read",
    "mixed_heavy_included",
}
QUERY_ORDER_ITEM_KEYS = {"class", "slot"}
HTTP_KEYS = {"events", "summary"}
HTTP_EVENT_KEYS = {
    "group",
    "side",
    "class",
    "slot",
    "repeat",
    "sequence",
    "wall_ns",
    "http_status",
    "body_bytes",
    "error_class",
    "outcome",
    "complete",
    "truncated",
    "result_count",
    "counts",
    "oracle_ok",
    "parity_ok",
}
HTTP_SUMMARY_KEYS = {
    "baseline",
    "candidate",
    "by_group",
    "comparison",
    "pair_deltas",
    "parity",
}
HTTP_SIDE_CLASS_KEYS = {
    "samples",
    "wall_ns",
    "outcomes",
    "error_classes",
    "complete_counts",
    "truncated_counts",
    "total_body_bytes",
    "result_count_total",
    "counts_summary",
    "oracle_ok_count",
    "oracle_fail_count",
    "oracle_all_ok",
    "parity_ok_count",
    "parity_fail_count",
    "parity_all_ok",
}
NS_STATS_KEYS = {"p50", "p95", "min", "max", "sum"}
HTTP_COUNTS_SUMMARY_KEYS = {
    "candidate_files_min",
    "candidate_files_max",
    "scanned_files_min",
    "scanned_files_max",
    "full_scan_true",
    "full_scan_false",
    "full_scan_null",
}
STAT_COMPARE_KEYS = {
    "baseline_p50",
    "candidate_p50",
    "delta_p50",
    "ratio_p50",
    "baseline_p95",
    "candidate_p95",
    "delta_p95",
    "ratio_p95",
}
PAIR_DELTA_KEYS = {
    "pairs",
    "median_delta_ns",
    "min_delta_ns",
    "max_delta_ns",
    "positive_pairs",
    "negative_pairs",
    "zero_pairs",
}
HTTP_PAIR_DELTAS_CLASS_KEYS = {"pairs", "wall_ns", "by_group"}
HTTP_PAIR_DELTAS_GROUP_KEYS = {"pairs", "wall_ns"}
PARITY_KEYS = {"all_classes_parity_ok", "by_class"}
PROBE_KEYS = {"events", "summary"}
PROBE_EVENT_KEYS = {
    "group",
    "side",
    "class",
    "slot",
    "repeat",
    "sequence",
    "wall_ns",
    "normal_wall_ns",
    "phase_ns",
    "phase_sum_ns",
    "residual_ns",
    "counts",
    "outcome",
    "line_table_work",
    "oracle_ok",
    "normal_instrumented_parity_ok",
    "parity_ok",
}
PROBE_OUTCOME_KEYS = {
    "complete",
    "truncated",
    "degraded",
    "full_scan",
    "hits_returned",
}
LINE_TABLE_WORK_KEYS = {"line_table_builds", "source"}
PROBE_SUMMARY_KEYS = {
    "baseline",
    "candidate",
    "by_group",
    "comparison",
    "pair_deltas",
    "parity",
}
PROBE_SIDE_CLASS_KEYS = {
    "samples",
    "wall_ns",
    "normal_wall_ns",
    "residual_ns",
    "phase_sum_ns",
    "phase_ns",
    "observer_overhead",
    "counts",
    "outcome",
    "line_table_work",
    "oracle_ok_count",
    "oracle_fail_count",
    "oracle_all_ok",
    "normal_parity_ok_count",
    "normal_parity_fail_count",
    "normal_parity_all_ok",
    "parity_ok_count",
    "parity_fail_count",
    "parity_all_ok",
}
PHASE_STATS_KEYS = {"p50", "p95"}
OBSERVER_KEYS = {
    "normal_p50_ns",
    "instrumented_p50_ns",
    "delta_p50_ns",
    "ratio_p50",
}
COUNTS_SUMMARY_KEYS = {"numeric", "flags"}
NUMERIC_STAT_KEYS = {"min", "max", "sum"}
FLAG_STAT_KEYS = {"true", "false"}
OUTCOME_SUMMARY_KEYS = {
    "complete",
    "truncated",
    "degraded",
    "full_scan",
    "hits_returned",
}
LINE_TABLE_SUMMARY_KEYS = {"source", "line_table_builds"}
PROBE_COMPARISON_KEYS = {
    "wall_ns",
    "normal_wall_ns",
    "residual_ns",
    "phase_sum_ns",
    "phase_ns",
    "line_table_builds",
}
LINE_TABLE_COMPARISON_KEYS = {
    "baseline_source",
    "candidate_source",
    "baseline_p50",
    "candidate_p50",
    "delta_p50",
    "ratio_p50",
    "baseline_p95",
    "candidate_p95",
    "delta_p95",
    "ratio_p95",
    "baseline_sum",
    "candidate_sum",
    "delta_sum",
    "ratio_sum",
}
PROBE_PAIR_DELTAS_CLASS_KEYS = {"pairs", "metrics", "by_group"}
PROBE_PAIR_DELTAS_GROUP_KEYS = {"pairs", "metrics"}
PROBE_PAIR_METRICS_KEYS = {
    "wall_ns",
    "normal_wall_ns",
    "phase_sum_ns",
    "residual_ns",
    "line_table_builds",
}
CONTROL_KEYS = {
    "binary_identity_ok",
    "binary_probe_identity_bound",
    "probe_schema_expected_ok",
    "normal_instrumented_parity_ok",
    "oracle_all_ok",
    "result_parity_ok",
    "schedule_interleaved_ok",
    "all_events_bounded",
    "phase_sum_within_tolerance_ok",
    "wrong_pin_rejected",
    "probe_immutable_read_only",
    "artifact_identity_unchanged",
    "reader_matches_source_artifact",
    "line_table_work_verified",
    "redaction_self_check_ok",
}
VERDICT_KEYS = {
    "measurement_valid",
    "parity_ok",
    "controls_ok",
    "http_search_unique_p50_improved",
    "http_search_no_hit_p50_improved",
    "probe_search_unique_instrumented_p50_improved",
    "probe_search_no_hit_instrumented_p50_improved",
    "line_table_work_reduced_by_class",
    "line_table_work_reduced",
    "conclusion",
}
CONCLUSIONS = {
    "measurement_invalid",
    "http_both_search_classes_p50_improved",
    "http_one_search_class_p50_improved",
    "http_no_search_class_p50_improved_measured",
}
REDACTION_KEYS = {"self_check_ok", "private_markers_checked"}
SNAPSHOT_KEYS = {"files", "symbols", "refs", "mounts"}
AUTHORIZED_ARTIFACT_KEYS = {
    "reused_existing_immutable_artifact",
    "index_rebuilt",
    "capture_performed",
    "read_only_reader_started",
    "probe_immutable_read_only",
    "reader_used_temporary_copy",
    "reader_copies_independent",
    "reader_copies_realpath_distinct",
    "reader_no_shared_hardlinks",
    "reader_matches_source_artifact",
    "artifact_identity_unchanged",
    "full_tree_fingerprint_unchanged",
    "no_wal_or_current_changed",
    "reader_operational_sidecars_only",
    "stats_identity_bound",
    "manifest_mounts_verified",
    "reference_report_validated",
    "reference_counts_matched",
}
SYNTHETIC_FIXTURE_KEYS = {
    "synthetic_public",
    "files",
    "bytes",
    "non_ascii_files",
    "seed",
    "non_ascii_ratio",
    "manifest_sha256",
    "git_generations",
    "generations_distinct",
    "cross_generation_content_differs",
    "wrong_pin_cross_generation_409",
    "dirty_c_present",
    "dirty_c_invisible",
    "old_generation_readable",
    "current_pin_unchanged",
    "original_repo_unchanged",
    "git_index_unchanged",
    "index_tree_unchanged",
    "reader_operational_sidecars_only",
    "no_wal_or_current_changed",
    "post_limit_semantics_ok",
}
FORBIDDEN_PUBLIC_KEYS = {
    "query",
    "query_text",
    "raw_query",
    "hits",
    "hit",
    "hit_text",
    "root",
    "repo",
    "repo_path",
    "index_path",
    "work_dir",
    "revision",
    "pin",
    "wrong_pin",
    "snapshot_id",
    "config",
    "oracle",
    "private",
    "raw_output",
    "stderr",
    "stdout",
    "hits_sha256",
    "text_sha256",
    "path",
    "start_line",
    "url",
}

PUBLIC_LIMITATIONS = [
    "Fixed existing Android17 three-repo musl snapshot single-read warm loopback HTTP and in-process probe diagnostic only; not a full-tree/Soong/deployment validation, mixed-read isolation test, or production SLO.",
    "Measurements are same-host warm single-read observations; no cache drop, concurrency, cross-host, significance or causal claims are made, and if p50 does not improve the result is reported honestly as a negative result without any forced latency target.",
    "Baseline and candidate are exact clean public commits 27f9d019f19f4f19e4c65d229ce2e5752c94c0f5 and c00a5b513cef4fa6a11db6f19c8d6cb7873abaa3 built for x86_64-unknown-linux-musl with locked release provenance; no floating main or historical #164 reader binary is substituted.",
    "The existing immutable format22 artifact, existing read-only copies, frozen #164 2 search_unique + 1 search_no_hit queries and frozen #169 public reference counts are reused without capture, index rebuild, deployment, extra directory access or service changes.",
    "HTTP loopback end-to-end wall latency and in-process probe wall latency are measured separately; their difference is never subtracted or attributed to a single phase and the two timings are never mixed.",
    "Baseline #166 search_phase_probe v2 has no line_table_work field; baseline legacy line-table builds are derived from its actual content_read_files (unconditional legacy placement), while candidate #175 line_table_probe v1 reports actual opt-in line_table_builds; no candidate or baseline fields are fabricated.",
    "Phase timers are sequential non-overlapping elapsed buckets around existing search work; sum(phases) is checked <= metric wall + small tolerance, residual_ns is reported separately, and content_read_ns -> hit_collect_ns phase transfer is not reported as total wall improvement.",
    "content_read_bytes is logical captured content-pack bytes read via mmap, not filesystem or disk I/O bytes; no physical I/O inference is made.",
    "Read-only artifact identity excludes only transient SQLite reader shm and reader lease operational sidecars as verified by #169/#171; WAL/CURRENT are checked unchanged, probes use immutable read-only SQLite and never write the index tree.",
    "Public report contains only anonymous classes/slots/groups, aggregate scale/counts, timings/deltas/ratios, public code/tool/binary/probe SHA-256 values, identity/oracle/parity booleans and fixed text; private query/path/source/coordinate/pin/root/URL/IP/raw response/raw error/private digest data never enters it.",
    "The public synthetic Git fixture scale is not the authorized Android17 snapshot; authorized mode scale is the fixed #146 public aggregate only. No claim is made about all of Android17, Soong or mixed workloads.",
]


def is_windows_reserved_name(name: str) -> bool:
    return B169.is_windows_reserved_name(name)


def _path_is_within(child: Path, parent: Path) -> bool:
    try:
        child.resolve().relative_to(parent.resolve())
        return True
    except (ValueError, OSError):
        return False


def _repo_root_if_present() -> Path | None:
    root = HERE.parent
    return root if (root / ".git").exists() else None


def current_tool_sha256() -> str:
    data = Path(__file__).resolve().read_bytes().replace(b"\r\n", b"\n")
    return hashlib.sha256(data).hexdigest()


def output_guard(path_text: str, forbidden_roots: list[Path] | tuple[Path, ...] = ()) -> Path:
    if not isinstance(path_text, str) or not path_text or path_text == "-":
        fail("bad_arguments", "output path must be a new tree-external file path")
    if any(ord(ch) < 32 for ch in path_text):
        fail("output_path_unsafe", "refusing control character in output path")
    if "\\\\?\\" in path_text or "\\\\.\\" in path_text or path_text.startswith("\\\\"):
        fail("output_path_unsafe", "refusing Windows namespace output path")
    raw = Path(path_text)
    if str(raw) in ("", ".") or raw.name in ("", ".", ".."):
        fail("output_path_unsafe", "refusing invalid output path or leaf")
    for part in raw.parts:
        if part in (raw.anchor, "/", "\\"):
            continue
        if re.fullmatch(r"[A-Za-z]:[\\/]?", part):
            continue
        if part in ("", ".", ".."):
            fail("output_path_unsafe", "refusing invalid output path component")
        if ":" in part:
            fail("output_path_unsafe", "refusing colon/stream output path component")
        if part.endswith((" ", ".")):
            fail("output_reserved_name", "refusing Windows trailing dot/space output leaf")
        if is_windows_reserved_name(part):
            fail("output_reserved_name", "refusing reserved Windows device file name")
    return B169.output_guard(path_text, forbidden_roots)


def write_json_new(path: Path, obj: Any, *, private: bool = False) -> None:
    B169.write_json_new(path, obj, private=private)


def _create_temp_work_dir(prefix: str, forbidden_roots: list[Path] | tuple[Path, ...]) -> Path:
    temp_parent = Path(tempfile.gettempdir())
    for root in forbidden_roots:
        if _path_is_within(temp_parent, Path(root)):
            fail(
                "output_inside_protected_tree",
                "refusing default temporary work directory inside protected artifact/source/repo tree",
            )
    created = Path(tempfile.mkdtemp(prefix=prefix))
    for root in forbidden_roots:
        if _path_is_within(created, Path(root)):
            shutil.rmtree(created, ignore_errors=True)
            fail(
                "output_inside_protected_tree",
                "refusing created temporary work directory inside protected artifact/source/repo tree",
            )
    return created


def ensure_private_work_dir(
    path_text: str | None, forbidden_roots: list[Path] | tuple[Path, ...] = ()
) -> tuple[Path, bool]:
    if not path_text:
        return _create_temp_work_dir("openxref-177-work-", forbidden_roots), True
    path = Path(path_text)
    if not path.is_dir() or path.is_symlink():
        fail("workdir_missing", "private work directory missing or symlink")
    resolved = path.resolve()
    for root in forbidden_roots:
        if _path_is_within(resolved, Path(root)):
            fail(
                "output_inside_protected_tree",
                "refusing private work directory inside protected artifact/source/repo tree",
            )
    return resolved, False


def _reject_path_inside_roots(path: Path | None, roots: list[Path], context: str) -> None:
    if path is None:
        return
    resolved = path.absolute().resolve()
    for root in roots:
        if _path_is_within(resolved, root):
            fail(
                "output_inside_protected_tree",
                f"refusing {context} path inside protected artifact/source/repo tree",
            )


def _is_operational_sidecar(rel: str) -> bool:
    return (
        rel == ".reader-leases"
        or rel.startswith(".reader-leases/")
        or rel.rsplit("/", 1)[-1] == "index.sqlite-shm"
    )


def full_tree_fingerprint(root: Path) -> dict[str, Any]:
    """Strict full-tree relative path + size + SHA-256 (all files, no excludes)."""
    root = Path(root)
    if not root.is_dir() or root.is_symlink():
        fail("artifact_invalid", "artifact/root path must be a real directory")
    entries: list[dict[str, Any]] = []
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        dirnames.sort()
        filenames.sort()
        base = Path(dirpath)
        for dirname in dirnames:
            if (base / dirname).is_symlink():
                fail("reader_not_independent", "artifact tree contains a symlinked directory")
        for filename in filenames:
            path = base / filename
            if path.is_symlink():
                fail("reader_not_independent", "artifact tree contains a symlinked file")
            rel = path.relative_to(root).as_posix()
            try:
                st = path.stat()
                digest = B164.sha256_file(path)
            except OSError:
                fail("artifact_invalid", "unable to fingerprint artifact file")
            entries.append({"rel": rel, "size": int(st.st_size), "sha256": digest})
    entries.sort(key=lambda item: item["rel"].encode("utf-8"))
    return {"entries": entries}


def immutable_tree_fingerprint(root: Path) -> dict[str, Any]:
    """Full-tree immutable identity excluding transient shm/reader lease sidecars."""
    root = Path(root)
    if not root.is_dir() or root.is_symlink():
        fail("artifact_invalid", "artifact/root path must be a real directory")
    entries: list[dict[str, Any]] = []
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        dirnames.sort()
        filenames.sort()
        base = Path(dirpath)
        kept_dirs: list[str] = []
        for dirname in dirnames:
            if (base / dirname).is_symlink():
                fail("reader_not_independent", "artifact tree contains a symlinked directory")
            rel_dir = (base / dirname).relative_to(root).as_posix()
            if rel_dir == ".reader-leases":
                continue
            kept_dirs.append(dirname)
        dirnames[:] = kept_dirs
        for filename in filenames:
            path = base / filename
            if path.is_symlink():
                fail("reader_not_independent", "artifact tree contains a symlinked file")
            if filename == "index.sqlite-shm":
                continue
            rel = path.relative_to(root).as_posix()
            try:
                st = path.stat()
                digest = B164.sha256_file(path)
            except OSError:
                fail("artifact_invalid", "unable to fingerprint artifact file")
            entries.append({"rel": rel, "size": int(st.st_size), "sha256": digest})
    entries.sort(key=lambda item: item["rel"].encode("utf-8"))
    return {"entries": entries}


def _fingerprint_digest(fp: dict[str, Any]) -> str:
    return B164.canonical_digest(fp)


def _operational_diff_only(before: dict[str, Any], after: dict[str, Any]) -> bool:
    b = {item["rel"]: item for item in before["entries"]}
    a = {item["rel"]: item for item in after["entries"]}
    for rel in set(b) | set(a):
        if b.get(rel) == a.get(rel):
            continue
        if not _is_operational_sidecar(rel):
            return False
    return True


def _no_wal_or_current_changed(before: dict[str, Any], after: dict[str, Any]) -> bool:
    b = {item["rel"]: item for item in before["entries"]}
    a = {item["rel"]: item for item in after["entries"]}
    for rel in set(b) | set(a):
        base = rel.rsplit("/", 1)[-1]
        if base in ("CURRENT", "index.sqlite-wal"):
            if b.get(rel) != a.get(rel):
                return False
    return True


def _is_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _hex64(value: Any, context: str, code: str = "binary_identity_mismatch") -> str:
    if not isinstance(value, str) or re.fullmatch(r"[0-9a-f]{64}", value) is None:
        fail(code, f"{context} must be lowercase hex64")
    return value


def _is_finite_number(value: Any) -> bool:
    return (
        isinstance(value, (int, float))
        and not isinstance(value, bool)
        and math.isfinite(float(value))
    )


# ---------------------------------------------------------------------------
# Identity, provenance, probe ELF, frozen reference, authorized workload.
# ---------------------------------------------------------------------------


def _validate_build_info(info: Any, side: str) -> dict[str, Any]:
    if not isinstance(info, dict):
        fail("binary_identity_mismatch", f"{side} build-info invalid")
    if info.get("dirty") != "false":
        fail("binary_identity_mismatch", f"{side} binary is not clean (dirty must be false)")
    if info.get("index_format") != AUTHORIZED_INDEX_FORMAT:
        fail("binary_identity_mismatch", f"{side} binary index_format must be 22")
    if re.fullmatch(r"[0-9a-f]{40}", str(info.get("commit", ""))) is None:
        fail("binary_identity_mismatch", f"{side} binary commit invalid")
    if not isinstance(info.get("version"), str) or re.fullmatch(
        r"[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.-]+)?", info["version"]
    ) is None:
        fail("binary_identity_mismatch", f"{side} binary version invalid")
    return {
        "version": info["version"],
        "commit": info["commit"],
        "dirty": info["dirty"],
        "index_format": int(info["index_format"]),
    }


def read_xref_identity(
    path_text: str,
    side: str,
    fixture_kind: str,
    expected_sha: str | None,
    expected_commit: str | None,
) -> dict[str, Any]:
    if not path_text:
        fail("binary_not_found", f"{side} binary path missing")
    path = Path(path_text)
    if not path.is_file():
        fail("binary_not_found", f"{side} binary not found")
    path = path.resolve()
    actual_sha = B164.sha256_file(path)
    if expected_sha is not None:
        _hex64(expected_sha, f"{side} expected binary sha256")
        if actual_sha != expected_sha:
            fail("binary_identity_mismatch", f"{side} binary sha256 does not match explicit expected digest")
    try:
        info = B164.read_build_info(str(path))
    except BenchError as exc:
        fail("binary_identity_mismatch", f"{side} binary build-info failed ({exc.code})")
    except Exception:
        fail("binary_identity_mismatch", f"{side} binary build-info failed")
    info = _validate_build_info(info, side)
    elf = B169.inspect_elf_binary(path)
    static_elf = bool(elf.get("static_elf"))
    musl_release = bool(B169.elf_musl_release_ok(elf))
    if fixture_kind == "authorized_existing_fixed_snapshot":
        if info["commit"] != expected_commit or info["version"] != AUTHORIZED_VERSION:
            fail(
                "binary_identity_mismatch",
                f"authorized {side} binary must be clean exact expected commit and version",
            )
        if not static_elf or not musl_release:
            fail(
                "binary_identity_mismatch",
                f"authorized {side} binary must be static ELF x86_64 with musl release identity",
            )
    return {
        "path": path,
        "sha256": actual_sha,
        "build_info": info,
        "static_elf": static_elf,
        "musl_release": musl_release,
    }


def read_probe_identity(
    path_text: str,
    side: str,
    fixture_kind: str,
    expected_sha: str | None,
    expected_commit: str | None,
) -> dict[str, Any]:
    if not path_text:
        fail("binary_not_found", f"{side} probe path missing")
    path = Path(path_text)
    if not path.is_file():
        fail("binary_not_found", f"{side} probe not found")
    path = path.resolve()
    actual_sha = B164.sha256_file(path)
    if expected_sha is not None:
        _hex64(expected_sha, f"{side} expected probe sha256")
        if actual_sha != expected_sha:
            fail(
                "binary_identity_mismatch",
                f"{side} probe sha256 does not match explicit expected digest",
            )
    elf = B171.inspect_probe_elf(path)
    static_elf = bool(elf["static_elf"])
    musl_release = bool(elf["musl_release"])
    if fixture_kind == "authorized_existing_fixed_snapshot":
        if not static_elf or not musl_release:
            fail(
                "binary_identity_mismatch",
                f"authorized {side} probe must be static ELF x86_64 with probe musl markers and no glibc markers",
            )
    return {
        "path": path,
        "sha256": actual_sha,
        "static_elf": static_elf,
        "musl_release": musl_release,
    }


def _load_provenance_json(path_text: str, label: str) -> dict[str, Any]:
    if not path_text:
        fail("build_provenance_missing", f"authorized mode requires {label} provenance")
    path = Path(path_text)
    if not path.is_file():
        fail("build_provenance_missing", f"{label} build provenance file missing")
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except Exception:
        fail("build_provenance_invalid", f"{label} build provenance is not valid JSON")
    if not isinstance(data, dict) or set(data.keys()) != PROVENANCE_KEYS:
        fail("build_provenance_invalid", f"{label} build provenance schema/keys invalid")
    return data


def _validate_provenance_for_sha(
    data: dict[str, Any],
    side: str,
    expected_commit: str,
    actual_sha: str,
) -> dict[str, Any]:
    info = {
        "code_commit": expected_commit,
        "version": AUTHORIZED_VERSION,
        "binary_sha256": actual_sha,
    }
    try:
        return B169.validate_provenance_data(data, info, side)
    except BenchError as exc:
        fail("build_provenance_invalid", exc.message)


def bind_authorized_provenance(
    path_text: str,
    side: str,
    expected_commit: str,
    binary_identity: dict[str, Any],
    probe_identity: dict[str, Any],
    extra_probe_path: str = "",
) -> dict[str, Any]:
    data = _load_provenance_json(path_text, side)
    if data.get("binary_sha256") == binary_identity["sha256"]:
        provenance = _validate_provenance_for_sha(
            data, side, expected_commit, binary_identity["sha256"]
        )
        matched = "binary"
    elif data.get("binary_sha256") == probe_identity["sha256"]:
        provenance = _validate_provenance_for_sha(
            data, side, expected_commit, probe_identity["sha256"]
        )
        matched = "probe"
    else:
        fail(
            "build_provenance_invalid",
            f"{side} provenance binary_sha256 matches neither actual xref binary nor actual probe",
        )
    extra_probe = None
    if extra_probe_path:
        extra_data = _load_provenance_json(extra_probe_path, f"{side} probe")
        extra_probe = _validate_provenance_for_sha(
            extra_data, side, expected_commit, probe_identity["sha256"]
        )
    return {
        "provenance": provenance,
        "matched_artifact": matched,
        "extra_probe_provenance": extra_probe,
    }


def parse_authorized_queries(config: Any, snapshot: str) -> tuple[list[dict[str, Any]], dict[str, Any]]:
    queries = B171.validate_authorized_workload(config, snapshot)
    by_key = {(q["class"], int(q["slot"])): q for q in queries}
    if set(by_key) != set(QUERY_ORDER):
        fail("config_invalid", "frozen workload must select exactly two search_unique and one search_no_hit")
    ordered: list[dict[str, Any]] = []
    for cls, slot in QUERY_ORDER:
        source = copy.deepcopy(by_key[(cls, slot)])
        q = source["query"]
        limit = int(source["limit"])
        ordered.append(
            {
                "class": cls,
                "slot": int(slot),
                "query": q,
                "limit": limit,
                "params": {"q": q, "limit": limit},
                "endpoint": "/api/v1/search",
                "oracle": copy.deepcopy(source["oracle"]),
                "alias": source.get("alias"),
            }
        )
    return ordered, config


def load_reference_169_counts(reference_path: str) -> dict[tuple[str, str, int], dict[str, Any]]:
    if not reference_path:
        fail("reference_report_missing", "authorized mode requires --reference-report")
    expected = B171.load_reference_counts(str(reference_path))
    path = Path(reference_path)
    try:
        raw = path.read_bytes()
    except OSError:
        fail("reference_report_missing", "#169 reference report file missing")
    if hashlib.sha256(raw).hexdigest() != REFERENCE_169_SHA256:
        fail("reference_report_invalid", "#169 reference report SHA-256 does not match frozen archive hash")
    try:
        report = json.loads(raw.decode("utf-8"))
    except Exception:
        fail("reference_report_invalid", "#169 reference report is not valid JSON")
    events = report.get("events", [])
    for cls in SELECTED_CLASSES:
        for side in ("baseline", "candidate"):
            for slot in range(CLASS_COUNTS[cls]):
                rows = [
                    e
                    for e in events
                    if e.get("side") == side
                    and e.get("class") == cls
                    and e.get("slot") == slot
                ]
                body_values = {row.get("body_bytes") for row in rows}
                if (
                    len(body_values) != 1
                    or not _is_int(next(iter(body_values)))
                    or int(next(iter(body_values))) <= 0
                ):
                    fail(
                        "reference_report_invalid",
                        "#169 reference report success body_bytes missing, non-positive or non-deterministic",
                    )
                expected[(side, cls, slot)]["body_bytes"] = int(next(iter(body_values)))
    return expected


def load_reference_171_counts(
    probe_reference_path: str | Path | None = None,
) -> dict[tuple[str, int], dict[str, Any]]:
    """Load per-slot immutable search counts/outcome from the exact frozen
    #171 archive bytes (SHA-256 39bb1921...).

    Only common, invariant per-slot evidence (10 counters + 5 outcome fields)
    is bound. Optimizable line_table_builds, line_table_work.source and all
    wall/phase timings stay separate and are recomputed from raw events; they
    are deliberately not constrained by #171.
    """
    path = (
        Path(probe_reference_path)
        if probe_reference_path is not None
        else FROZEN_REFERENCE_171_PATH
    )
    if not path.is_file():
        fail("reference_report_missing", "#171 probe reference report file missing")
    try:
        raw = path.read_bytes()
    except OSError:
        fail("reference_report_missing", "#171 probe reference report file missing")
    if hashlib.sha256(raw).hexdigest() != REFERENCE_171_SHA256:
        fail(
            "reference_report_invalid",
            "#171 probe reference report SHA-256 does not match frozen archive hash",
        )
    try:
        reference = json.loads(raw.decode("utf-8"))
    except Exception:
        fail("reference_report_invalid", "#171 probe reference report is not valid JSON")
    if (
        reference.get("schema") != "openxref-android17-search-phase-attribution-v1"
        or reference.get("fixture_kind") != "authorized_existing_fixed_snapshot"
        or reference.get("status") != "passed"
    ):
        fail("reference_report_invalid", "#171 probe reference report identity mismatch")
    events = reference.get("events")
    if not isinstance(events, list):
        fail("reference_report_invalid", "#171 probe reference report events invalid")
    expected: dict[tuple[str, int], dict[str, Any]] = {}
    for cls in SELECTED_CLASSES:
        for slot in range(CLASS_COUNTS[cls]):
            slot_evidence: list[dict[str, Any]] = []
            for side in ("baseline", "candidate"):
                rows = [
                    e
                    for e in events
                    if e.get("side") == side
                    and e.get("class") == cls
                    and e.get("slot") == slot
                ]
                if not rows:
                    fail(
                        "reference_report_invalid",
                        "#171 probe reference report missing frozen search events",
                    )
                counts = {}
                outcome = {}
                for row in rows:
                    row_counts = row.get("counts")
                    row_outcome = row.get("outcome")
                    if not isinstance(row_counts, dict) or not isinstance(row_outcome, dict):
                        fail(
                            "reference_report_invalid",
                            "#171 probe reference report counts/outcome invalid",
                        )
                    norm_counts = {
                        field: row_counts.get(field) for field in PROBE_REFERENCE_COUNTER_FIELDS
                    }
                    norm_outcome = {
                        field: row_outcome.get(field) for field in PROBE_REFERENCE_OUTCOME_FIELDS
                    }
                    if (
                        set(row_counts) != set(PROBE_REFERENCE_COUNTER_FIELDS)
                        or set(row_outcome) != set(PROBE_REFERENCE_OUTCOME_FIELDS)
                        or any(not _is_int(norm_counts[f]) or int(norm_counts[f]) < 0 for f in PROBE_REFERENCE_COUNTER_FIELDS if f not in ("non_ascii_superset_applied", "full_scan", "truncated"))
                        or not all(isinstance(norm_counts[f], bool) for f in ("non_ascii_superset_applied", "full_scan", "truncated"))
                        or not isinstance(norm_outcome["hits_returned"], int)
                        or isinstance(norm_outcome["hits_returned"], bool)
                        or not all(isinstance(norm_outcome[f], bool) for f in ("complete", "truncated", "degraded", "full_scan"))
                    ):
                        fail(
                            "reference_report_invalid",
                            "#171 probe reference report counts/outcome field shape invalid",
                        )
                    if counts and (norm_counts != counts or norm_outcome != outcome):
                        fail(
                            "reference_report_invalid",
                            "#171 probe reference report per-slot evidence not deterministic",
                        )
                    counts = norm_counts
                    outcome = norm_outcome
                slot_evidence.append({"side": side, "counts": counts, "outcome": outcome})
            first = slot_evidence[0]
            if any(
                item["counts"] != first["counts"] or item["outcome"] != first["outcome"]
                for item in slot_evidence[1:]
            ):
                fail(
                    "reference_report_invalid",
                    "#171 probe reference report baseline/candidate per-slot evidence differs",
                )
            expected[(cls, slot)] = {
                "counts": copy.deepcopy(first["counts"]),
                "outcome": copy.deepcopy(first["outcome"]),
            }
    return expected


# ---------------------------------------------------------------------------
# Synthetic public fixture and raw Git blob oracles.
# ---------------------------------------------------------------------------


def _synthetic_spec(spec: dict[str, Any]) -> dict[str, Any]:
    return {
        "id": spec["id"],
        "category": spec["category"],
        "text": spec["text"],
        "case_sensitive": bool(spec["case_sensitive"]),
        "path_regex": spec["path_regex"],
        "limit": int(spec["limit"]),
    }


def synthetic_queries(blobs: list[tuple[str, bytes]]) -> list[dict[str, Any]]:
    queries: list[dict[str, Any]] = []
    for spec in SYNTHETIC_SPECS:
        full = _synthetic_spec(spec)
        q_text = B166.query_string(full)
        limit = int(full["limit"])
        queries.append(
            {
                "class": spec["class"],
                "slot": int(spec["slot"]),
                "query": q_text,
                "limit": limit,
                "params": {"q": q_text, "limit": limit},
                "endpoint": "/api/v1/search",
                "spec": full,
                "alias": spec["id"],
            }
        )
    return queries


def synthetic_http_expected(
    spec: dict[str, Any], blobs: list[tuple[str, bytes]]
) -> dict[str, Any]:
    limit = int(spec["limit"])
    full = B166.build_oracle({**spec, "limit": limit + 1}, blobs)
    page_hits = copy.deepcopy(full["hits"][:limit])
    has_more = len(full["hits"]) > limit
    complete = (not bool(full["truncated"])) and (not has_more)
    truncated = bool(full["truncated"])
    next_offset = limit if (has_more and page_hits and limit <= 10000) else None
    outcome = "partial" if ((not complete) or truncated) else "success"
    return {
        "hits": page_hits,
        "candidate_files": int(full["candidate_files"]),
        "scanned_files": int(full["scanned_files"]),
        "full_scan": bool(full["full_scan"]),
        "complete": bool(complete),
        "truncated": bool(truncated),
        "result_count": len(page_hits),
        "next_offset": next_offset,
        "outcome": outcome,
    }


def _http_payload_shape_ok(payload: Any, pin: str) -> bool:
    if not isinstance(payload, dict) or set(payload.keys()) != HTTP_PAYLOAD_KEYS:
        return False
    if payload.get("snapshot_id") != pin:
        return False
    hits = payload.get("hits")
    if not isinstance(hits, list):
        return False
    for hit in hits:
        if not isinstance(hit, dict) or set(hit.keys()) != HTTP_HIT_KEYS:
            return False
        if not isinstance(hit["path"], str) or not hit["path"]:
            return False
        if not isinstance(hit["kind"], str) or not hit["kind"]:
            return False
        if not isinstance(hit["text"], str):
            return False
        for key in ("start_byte", "end_byte", "start_line", "start_character", "end_line", "end_character"):
            if not _is_int(hit[key]) or hit[key] < 0:
                return False
        if hit["end_byte"] < hit["start_byte"]:
            return False
        if hit["end_line"] < hit["start_line"]:
            return False
        if hit["start_line"] == hit["end_line"] and hit["end_character"] < hit["start_character"]:
            return False
        hs = hit["highlight_start"]
        he = hit["highlight_end"]
        if (hs is None) != (he is None):
            return False
        if hs is not None:
            if not _is_int(hs) or not _is_int(he) or hs < 0 or he < hs:
                return False
            if he > B166.utf16_len(hit["text"]):
                return False
    for key in ("complete", "truncated", "full_scan"):
        if not isinstance(payload.get(key), bool):
            return False
    for key in ("candidate_files", "scanned_files"):
        if not _is_int(payload.get(key)) or payload[key] < 0:
            return False
    if payload["scanned_files"] > payload["candidate_files"]:
        return False
    next_offset = payload.get("next_offset")
    if next_offset is not None and (not _is_int(next_offset) or next_offset < 0):
        return False
    if payload["complete"] is True and next_offset is not None:
        return False
    return True


def judge_http_synthetic(
    q: dict[str, Any],
    payload: Any,
    outcome: str,
    pin: str,
    blobs: list[tuple[str, bytes]],
) -> bool:
    if not _http_payload_shape_ok(payload, pin):
        return False
    expected = synthetic_http_expected(q["spec"], blobs)
    if outcome != expected["outcome"]:
        return False
    if (
        payload["complete"] is not expected["complete"]
        or payload["truncated"] is not expected["truncated"]
        or payload["next_offset"] != expected["next_offset"]
        or payload["candidate_files"] != expected["candidate_files"]
        or payload["scanned_files"] != expected["scanned_files"]
        or payload["full_scan"] is not expected["full_scan"]
    ):
        return False
    hits = payload["hits"]
    if len(hits) != len(expected["hits"]):
        return False
    for observed, exp_hit in zip(hits, expected["hits"]):
        for field in B166.HIT_COMPARE_FIELDS:
            if observed.get(field) != exp_hit.get(field):
                return False
    return True


def judge_http_authorized(
    q: dict[str, Any],
    payload: Any,
    outcome: str,
    *,
    pin: str,
    side: str,
    reference_counts: dict[tuple[str, str, int], dict[str, Any]],
    snapshot_aggregate: dict[str, Any],
) -> bool:
    if not _http_payload_shape_ok(payload, pin):
        return False
    if outcome != "success":
        return False
    cls = q["class"]
    slot = int(q["slot"])
    oracle = q["oracle"]
    hits = payload["hits"]
    if payload["complete"] is not True or payload["truncated"] is not False:
        return False
    ref = reference_counts[(side, cls, slot)]
    if (
        payload["candidate_files"] != ref["candidate_files"]
        or payload["scanned_files"] != ref["scanned_files"]
        or payload["full_scan"] is not ref["full_scan"]
        or payload["complete"] is not ref["response_complete"]
        or payload["truncated"] is not ref["response_truncated"]
        or len(hits) != ref["result_count"]
    ):
        return False
    if payload["full_scan"] is not False:
        return False
    if payload["candidate_files"] <= 0 or payload["scanned_files"] != payload["candidate_files"]:
        return False
    if payload["candidate_files"] > int(snapshot_aggregate["files"]):
        return False
    if payload["next_offset"] is not None:
        return False
    if oracle.get("expected_outcome", "success") != "success":
        return False
    if oracle.get("expected_complete", True) is not True or oracle.get("expected_truncated", False) is not False:
        return False
    if cls == "search_unique":
        expected_hits = int(oracle.get("expected_hits", 1))
        if expected_hits != 1 or len(hits) != 1:
            return False
        hit = hits[0]
        if hit.get("path") != oracle.get("path"):
            return False
        if hit.get("start_line") != oracle.get("start_line"):
            return False
        text = hit.get("text")
        if not isinstance(text, str):
            return False
        if hashlib.sha256(text.encode("utf-8")).hexdigest() != oracle.get("text_sha256"):
            return False
        if ref["result_count"] != 1:
            return False
    else:
        if hits != [] or ref["result_count"] != 0:
            return False
    return True


# ---------------------------------------------------------------------------
# Probe execution / validation.
# ---------------------------------------------------------------------------


def _validate_probe_tool(tool: Any, expected_tool: dict[str, Any] | None) -> dict[str, Any]:
    B166.check_exact_keys(
        tool, set(B166.BUILD_INFO_KEYS), "probe tool identity", "probe_identity_mismatch"
    )
    if not isinstance(tool["version"], str) or not tool["version"]:
        fail("probe_identity_mismatch", "probe tool version invalid")
    if re.fullmatch(r"[0-9a-f]{40}", str(tool["commit"])) is None:
        fail("probe_identity_mismatch", "probe tool commit invalid")
    if tool["dirty"] != "false":
        fail("probe_identity_mismatch", "probe tool dirty must be false")
    if not _is_int(tool["index_format"]) or tool["index_format"] != AUTHORIZED_INDEX_FORMAT:
        fail("probe_identity_mismatch", "probe tool index_format must be 22")
    if expected_tool is not None and dict(tool) != expected_tool:
        fail("probe_identity_mismatch", "probe tool build identity differs from expected identity")
    return dict(tool)


def _validate_payload_counts_and_outcome(
    counts: Any, outcome: Any, *, hits_len: int, limit: int, context: str
) -> None:
    B166.check_exact_keys(
        counts, set(COUNTER_FIELDS), f"{context} counts", "probe_failed"
    )
    B166.check_exact_keys(
        outcome, set(B166.PROBE_OUTCOME_KEYS), f"{context} outcome", "probe_failed"
    )
    for field in NUMERIC_COUNTER_FIELDS:
        value = counts[field]
        if not _is_int(value) or value < 0 or value > MAX_COUNT_VALUE:
            fail("probe_failed", f"{context} counts.{field} invalid")
    for field in FLAG_COUNTER_FIELDS:
        if not isinstance(counts[field], bool):
            fail("probe_failed", f"{context} counts.{field} must be bool")
    if counts["scanned_files"] > counts["candidate_files"]:
        fail("probe_failed", f"{context} scanned_files exceeds candidate_files")
    if counts["content_read_files"] > counts["scanned_files"]:
        fail("probe_failed", f"{context} content_read_files exceeds scanned_files")
    if counts["content_read_files"] == 0 and counts["content_read_bytes"] != 0:
        fail("probe_failed", f"{context} zero content_read_files with non-zero content_read_bytes")
    if counts["files_matched"] > counts["scanned_files"]:
        fail("probe_failed", f"{context} files_matched exceeds scanned_files")
    if counts["full_scan"] is not outcome["full_scan"] or counts["truncated"] is not outcome["truncated"]:
        fail("probe_failed", f"{context} counts/outcome flags disagree")
    if (
        counts["candidate_files"] != outcome["candidate_files"]
        or counts["scanned_files"] != outcome["scanned_files"]
        or counts["files_matched"] != outcome["files_matched"]
        or counts["hits_returned"] != outcome["hits_returned"]
    ):
        fail("probe_failed", f"{context} counts/outcome counts disagree")
    for field in ("candidate_files", "scanned_files", "files_matched", "hits_returned"):
        if not _is_int(outcome[field]) or outcome[field] < 0:
            fail("probe_failed", f"{context} outcome.{field} invalid")
    if outcome["degraded"] is not False:
        fail("probe_failed", f"{context} degraded flag must be false")
    if counts["hits_returned"] != hits_len or outcome["hits_returned"] != hits_len:
        fail("probe_failed", f"{context} hits_returned disagrees with hits length")
    if counts["hits_returned"] > limit and counts["truncated"] is False:
        fail("probe_failed", f"{context} hits_returned exceeds limit without truncation")


def validate_probe_payload(
    payload: Any,
    *,
    side: str,
    probe_sha256: str,
    snapshot: str,
    query: str,
    limit: int,
    repeats: int = PROBE_REPEATS,
    warmup: int = PROBE_WARMUP,
    expected_tool: dict[str, Any] | None = None,
) -> tuple[dict[str, Any], dict[str, Any]]:
    expected_schema, expected_version, expected_kind = PROBE_SCHEMAS[side]
    top_keys = set(B166.PROBE_TOP_KEYS)
    run_keys = set(B166.PROBE_RUN_KEYS)
    if side == "candidate":
        top_keys |= {"snapshot_load_ns", "line_table_work"}
        run_keys |= {"line_table_work"}
    if not isinstance(payload, dict):
        fail("probe_failed", "probe payload must be an object")
    B166.check_exact_keys(payload, top_keys, "probe payload", "probe_identity_mismatch")
    if payload["schema"] != expected_schema or payload["schema_version"] != expected_version:
        fail("probe_identity_mismatch", "probe schema/version mismatch")
    if payload["kind"] != expected_kind:
        fail("probe_identity_mismatch", "unexpected probe kind")
    tool = _validate_probe_tool(payload["tool"], expected_tool)
    probe_sha = payload["probe_binary_sha256"]
    if not isinstance(probe_sha, str) or re.fullmatch(r"[0-9a-f]{64}", probe_sha) is None:
        fail("probe_identity_mismatch", "probe binary sha256 missing or malformed")
    if probe_sha != probe_sha256:
        fail("probe_identity_mismatch", "probe binary sha256 differs from executed probe")
    if payload["snapshot_id"] != snapshot:
        fail("probe_identity_mismatch", "probe echoed wrong snapshot pin")
    if payload["query"] != query:
        fail("probe_identity_mismatch", "probe echoed wrong query")
    if not _is_int(payload["limit"]) or payload["limit"] != int(limit):
        fail("probe_identity_mismatch", "probe echoed wrong limit")
    if not _is_int(payload["warmup"]) or payload["warmup"] != int(warmup):
        fail("probe_identity_mismatch", "probe echoed wrong warmup")
    if not _is_int(payload["repeats"]) or payload["repeats"] != int(repeats):
        fail("probe_identity_mismatch", "probe echoed wrong repeats")
    if payload["measurement_order"] != MEASUREMENT_ORDER:
        fail("probe_identity_mismatch", "probe measurement_order mismatch")
    if side == "candidate":
        load_ns = payload["snapshot_load_ns"]
        if not _is_int(load_ns) or load_ns < 0 or load_ns > MAX_RUN_NS:
            fail("probe_failed", "probe snapshot_load_ns invalid or out of bounded range")
    hits_raw = payload["hits"]
    if not isinstance(hits_raw, list):
        fail("probe_failed", "probe hits schema mismatch")
    for hit in hits_raw:
        if not isinstance(hit, dict) or set(hit.keys()) != set(B166.HIT_KEYS):
            fail("probe_failed", "probe hit schema mismatch")
    hits = [B166.normalize_probe_hit(hit) for hit in hits_raw]
    hits_digest = B166.canonical_hits_sha256(hits)
    if payload["hits_sha256"] != hits_digest:
        fail("probe_identity_mismatch", "probe hits digest differs from observed full hits")
    counters = payload["counts"]
    outcome = payload["outcome"]
    _validate_payload_counts_and_outcome(
        counters,
        outcome,
        hits_len=len(hits),
        limit=int(limit),
        context="probe top",
    )
    runs = payload["runs"]
    if not isinstance(runs, list) or len(runs) != int(repeats):
        fail("probe_identity_mismatch", "probe emitted wrong number of measured runs")
    top_work = payload.get("line_table_work")
    if side == "candidate":
        B166.check_exact_keys(
            top_work, {"line_table_builds"}, "probe line_table_work", "probe_failed"
        )
        if not _is_int(top_work["line_table_builds"]) or top_work["line_table_builds"] < 0:
            fail("probe_failed", "probe line_table_builds invalid")
        if int(top_work["line_table_builds"]) != int(counters["files_matched"]):
            fail("probe_failed", "candidate actual line_table_builds must equal files_matched")
    normalized_runs: list[dict[str, Any]] = []
    last_work = None
    for expected_index, run in enumerate(runs):
        B166.check_exact_keys(run, run_keys, "probe run", "probe_failed")
        if not _is_int(run["run"]) or run["run"] != expected_index:
            fail("probe_identity_mismatch", "probe run index/order mismatch")
        if not _is_int(run["wall_ns"]) or run["wall_ns"] < 0 or run["wall_ns"] > MAX_RUN_NS:
            fail("probe_failed", "probe run wall_ns invalid or out of bounded range")
        if (
            not _is_int(run["normal_wall_ns"])
            or run["normal_wall_ns"] < 0
            or run["normal_wall_ns"] > MAX_RUN_NS
        ):
            fail("probe_failed", "probe run normal_wall_ns invalid or out of bounded range")
        if run["hits_sha256"] != hits_digest:
            fail("probe_identity_mismatch", "probe run hits digest mismatch")
        B166.check_exact_keys(
            run["phase_ns"], set(PHASE_FIELDS), "probe run phase_ns", "probe_failed"
        )
        for field in PHASE_FIELDS:
            value = run["phase_ns"][field]
            if not _is_int(value) or value < 0 or value > MAX_RUN_NS:
                fail("probe_failed", "probe phase value out of bounded range")
        if run["counts"] != counters or run["outcome"] != outcome:
            fail("probe_identity_mismatch", "probe run evidence disagrees with top-level evidence")
        try:
            B166.validate_phase_run(run, int(limit))
        except BenchError as exc:
            fail("probe_failed", f"probe run phase/counter validation failed ({exc.code})")
        run_work_builds = None
        if side == "candidate":
            work = run["line_table_work"]
            B166.check_exact_keys(
                work, {"line_table_builds"}, "probe run line_table_work", "probe_failed"
            )
            if not _is_int(work["line_table_builds"]) or work["line_table_builds"] < 0:
                fail("probe_failed", "probe run line_table_builds invalid")
            if int(work["line_table_builds"]) != int(run["counts"]["files_matched"]):
                fail("probe_failed", "candidate run actual line_table_builds must equal files_matched")
            run_work_builds = int(work["line_table_builds"])
            if last_work is not None and work != last_work:
                fail("probe_identity_mismatch", "probe line_table_work changed between runs")
            last_work = work
        normalized_runs.append(
            {
                "run": expected_index,
                "wall_ns": int(run["wall_ns"]),
                "normal_wall_ns": int(run["normal_wall_ns"]),
                "phase_ns": {field: int(run["phase_ns"][field]) for field in PHASE_FIELDS},
                "phase_sum_ns": B166.phase_sum(run["phase_ns"]),
                "counts": dict(run["counts"]),
                "outcome": B166.page_envelope(
                    int(limit), bool(run["outcome"]["truncated"]), len(hits)
                ),
                "probe_outcome": {key: run["outcome"][key] for key in B166.PROBE_OUTCOME_KEYS},
                "hits_sha256": hits_digest,
                "line_table_builds": run_work_builds,
            }
        )
    if side == "candidate" and last_work != top_work:
        fail("probe_identity_mismatch", "probe top line_table_work differs from last run")
    phase_ns_median = {
        field: int(B166.median_int([run["phase_ns"][field] for run in normalized_runs]))
        for field in PHASE_FIELDS
    }
    observation = {
        "timing_method": "probe_in_process",
        "measurement_order": payload["measurement_order"],
        "repeats": int(repeats),
        "warmup": int(warmup),
        "phase_ns": phase_ns_median,
        "phase_sum_ns": B166.phase_sum(phase_ns_median),
        "wall_samples_ns": [run["wall_ns"] for run in normalized_runs],
        "normal_wall_samples_ns": [run["normal_wall_ns"] for run in normalized_runs],
        "runs": normalized_runs,
        "counters": dict(counters),
        "outcome": B166.page_envelope(int(limit), bool(outcome["truncated"]), len(hits)),
        "hits": hits,
        "hits_sha256": hits_digest,
        "probe_outcome": {key: outcome[key] for key in B166.PROBE_OUTCOME_KEYS},
        "probe_identity": {
            "schema": payload["schema"],
            "schema_version": payload["schema_version"],
            "probe_binary_sha256": probe_sha,
            "build_info": tool,
            "measurement_order": payload["measurement_order"],
        },
    }
    try:
        B166.validate_probe_phase_counters(observation, int(limit))
    except BenchError as exc:
        fail("probe_failed", f"probe observation counters failed ({exc.code})")
    if side == "candidate":
        work_public = {
            "line_table_builds": int(top_work["line_table_builds"]),
            "source": ACTUAL_LINE_TABLE_SOURCE,
        }
    else:
        work_public = {
            "line_table_builds": int(counters["content_read_files"]),
            "source": LEGACY_LINE_TABLE_SOURCE,
        }
    meta = {
        "tool": tool,
        "probe_binary_sha256": probe_sha,
        "hits": hits,
        "hits_sha256": hits_digest,
        "counts": dict(counters),
        "outcome": dict(outcome),
        "observation": observation,
        "line_table_work": work_public,
    }
    return observation, meta


def _run_probe_process(
    probe: Path,
    index_dir: Path,
    snapshot: str,
    query: str,
    limit: int,
    repeats: int,
    warmup: int,
    *,
    timeout: int = PROBE_TIMEOUT_S,
) -> subprocess.CompletedProcess[bytes]:
    cmd = [
        str(Path(probe).resolve()),
        "--index",
        str(index_dir),
        "--snapshot",
        snapshot,
        "--query",
        query,
        "--limit",
        str(int(limit)),
        "--repeats",
        str(int(repeats)),
        "--warmup",
        str(int(warmup)),
    ]
    try:
        return subprocess.run(
            cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=timeout,
            env=B166.git_env(),
            check=False,
        )
    except subprocess.TimeoutExpired:
        fail("probe_timeout", "probe timed out")
    except OSError:
        fail("probe_failed", "failed to execute probe")


def run_probe_measured(
    probe: Path,
    probe_sha256: str,
    index_dir: Path,
    snapshot: str,
    query: str,
    limit: int,
    *,
    side: str,
    expected_tool: dict[str, Any] | None,
    repeats: int = PROBE_REPEATS,
    warmup: int = PROBE_WARMUP,
    timeout: int = PROBE_TIMEOUT_S,
) -> tuple[dict[str, Any], dict[str, Any], str]:
    result = _run_probe_process(
        probe, index_dir, snapshot, query, limit, repeats, warmup, timeout=timeout
    )
    if result.returncode != 0:
        fail("probe_failed", f"probe exited with status {result.returncode}")
    try:
        raw_text = result.stdout.decode("utf-8")
    except UnicodeDecodeError:
        fail("probe_failed", "probe output was not valid UTF-8")
    try:
        payload = json.loads(raw_text)
    except json.JSONDecodeError:
        fail("probe_failed", "probe did not emit valid JSON")
    observation, meta = validate_probe_payload(
        payload,
        side=side,
        probe_sha256=probe_sha256,
        snapshot=snapshot,
        query=query,
        limit=limit,
        repeats=repeats,
        warmup=warmup,
        expected_tool=expected_tool,
    )
    return payload, meta, raw_text


def run_probe_expect_wrong_pin_failure(
    probe: Path,
    side: str,
    index_dir: Path,
    wrong_snapshot: str,
    query: str,
    limit: int,
    *,
    timeout: int = PROBE_TIMEOUT_S,
) -> bool:
    result = _run_probe_process(
        probe, index_dir, wrong_snapshot, query, limit, 1, 1, timeout=timeout
    )
    if result.returncode == 0:
        fail("wrong_pin_control_failed", "probe unexpectedly succeeded with wrong snapshot pin")
    expected_schema = PROBE_SCHEMAS[side][0]
    try:
        parsed = json.loads(result.stdout.decode("utf-8"))
        if isinstance(parsed, dict) and parsed.get("schema") == expected_schema:
            fail("wrong_pin_control_failed", "probe emitted a report for wrong snapshot pin")
    except BenchError:
        raise
    except Exception:
        pass
    return True


# ---------------------------------------------------------------------------
# HTTP request / probe measurement loops.
# ---------------------------------------------------------------------------


def perform_http_request(
    port: int,
    q: dict[str, Any],
    pin: str,
    *,
    timeout: float,
    deadline: float | None,
    judge,
) -> tuple[dict[str, Any], dict[str, Any]]:
    params = copy.deepcopy(q["params"])
    params["snapshot_id"] = pin
    res = B169.http_json_request(
        port, q["endpoint"], params, timeout=timeout, deadline=deadline
    )
    wall_ns = max(0, int(round((res["ended"] - res["started"]) * 1_000_000_000)))
    status = res["status"]
    payload = res["payload"]
    error_class = res["error_class"]
    outcome, _partial = B164.classify_outcome(
        q["endpoint"], status, payload, error_class
    )
    complete: bool | None = None
    truncated: bool | None = None
    result_count: int | None = None
    counts = {"candidate_files": None, "scanned_files": None, "full_scan": None}
    if outcome in ("success", "partial") and isinstance(payload, dict):
        c = payload.get("complete")
        t = payload.get("truncated")
        hits = payload.get("hits")
        cf = payload.get("candidate_files")
        sf = payload.get("scanned_files")
        fs = payload.get("full_scan")
        if isinstance(c, bool):
            complete = c
        if isinstance(t, bool):
            truncated = t
        if isinstance(hits, list):
            result_count = len(hits)
        if _is_int(cf) and cf >= 0:
            counts["candidate_files"] = int(cf)
        if _is_int(sf) and sf >= 0:
            counts["scanned_files"] = int(sf)
        if isinstance(fs, bool):
            counts["full_scan"] = fs
    oracle_ok = False
    if outcome in ("success", "partial") and payload is not None:
        try:
            oracle_ok = bool(judge(q, payload, outcome))
        except Exception:
            oracle_ok = False
    event = {
        "group": None,
        "side": None,
        "class": q["class"],
        "slot": int(q["slot"]),
        "repeat": None,
        "sequence": None,
        "wall_ns": int(wall_ns),
        "http_status": int(status),
        "body_bytes": int(res["body_bytes"]),
        "error_class": error_class,
        "outcome": outcome,
        "complete": complete,
        "truncated": truncated,
        "result_count": result_count,
        "counts": dict(counts),
        "oracle_ok": bool(oracle_ok),
        "parity_ok": False,
    }
    private = {
        "response_digest": B164.canonical_digest(payload)
        if (outcome in ("success", "partial") and payload is not None)
        else None,
        "http_status": int(status),
        "body_bytes": int(res["body_bytes"]),
        "error_class": error_class,
        "outcome": outcome,
        "oracle_ok": bool(oracle_ok),
        "wall_ns": int(wall_ns),
        "response": copy.deepcopy(payload) if payload is not None else None,
    }
    return event, private


def run_http_measurement(
    ports: dict[str, int],
    pin: str,
    queries: list[dict[str, Any]],
    *,
    http_timeout_s: float,
    phase_timeout_s: float,
    judge_factory,
) -> tuple[list[dict[str, Any]], dict[str, Any], int]:
    warmup_count = 0
    for side in ("baseline", "candidate"):
        for _ in range(HTTP_WARMUP_PASSES):
            for q in queries:
                deadline = time.monotonic() + phase_timeout_s
                res = B169.http_json_request(
                    ports[side],
                    q["endpoint"],
                    {**q["params"], "snapshot_id": pin},
                    timeout=http_timeout_s,
                    deadline=deadline,
                )
                if res["error_class"] != "none" or res["status"] != 200:
                    fail("warmup_failed", "warmup request failed; refusing to continue")
                warmup_count += 1
    events: list[dict[str, Any]] = []
    private_events: list[dict[str, Any]] = []
    private_by_key: dict[tuple[int, str, str, int, int], dict[str, Any]] = {}
    event_by_key: dict[tuple[int, str, str, int, int], dict[str, Any]] = {}
    sequence = 0
    for group in range(GROUPS):
        for side in SCHEDULE[group]:
            block_deadline = time.monotonic() + phase_timeout_s
            judge = judge_factory(side)
            for q in queries:
                for repeat in range(HTTP_REPEATS):
                    if time.monotonic() > block_deadline:
                        fail(
                            "phase_timeout_incomplete",
                            "bounded HTTP request block exceeded phase deadline",
                        )
                    event, private = perform_http_request(
                        ports[side],
                        q,
                        pin,
                        timeout=http_timeout_s,
                        deadline=block_deadline,
                        judge=judge,
                    )
                    event.update(
                        {
                            "group": group,
                            "side": side,
                            "repeat": repeat,
                            "sequence": sequence,
                        }
                    )
                    events.append(event)
                    private_events.append(
                        {
                            **private,
                            "sequence": sequence,
                            "group": group,
                            "side": side,
                            "class": q["class"],
                            "slot": int(q["slot"]),
                            "repeat": repeat,
                        }
                    )
                    key = (group, side, q["class"], int(q["slot"]), repeat)
                    event_by_key[key] = event
                    private_by_key[key] = private
                    sequence += 1
            if time.monotonic() > block_deadline + (BLOCK_GRACE_NS / 1_000_000_000):
                fail(
                    "phase_timeout_incomplete",
                    "HTTP request block exceeded phase deadline",
                )
    if not all(e["oracle_ok"] is True for e in events):
        fail("oracle_mismatch", "HTTP response failed frozen local oracle validation")
    any_parity_fail = False
    for group in range(GROUPS):
        for cls, slot in QUERY_ORDER:
            for repeat in range(HTTP_REPEATS):
                b = event_by_key[(group, "baseline", cls, slot, repeat)]
                c = event_by_key[(group, "candidate", cls, slot, repeat)]
                bp = private_by_key[(group, "baseline", cls, slot, repeat)]
                cp = private_by_key[(group, "candidate", cls, slot, repeat)]
                expected = bool(
                    b["oracle_ok"] is True
                    and c["oracle_ok"] is True
                    and b["outcome"] in ("success", "partial")
                    and c["outcome"] in ("success", "partial")
                    and b["outcome"] == c["outcome"]
                    and b["http_status"] == c["http_status"]
                    and b["error_class"] == c["error_class"]
                    and b["complete"] == c["complete"]
                    and b["truncated"] == c["truncated"]
                    and b["result_count"] == c["result_count"]
                    and b["counts"] == c["counts"]
                    and bp["response_digest"] is not None
                    and bp["response_digest"] == cp["response_digest"]
                )
                b["parity_ok"] = expected
                c["parity_ok"] = expected
                if not expected:
                    any_parity_fail = True
    if any_parity_fail:
        fail("result_parity_failed", "baseline/candidate HTTP response parity failed")
    for side in ("baseline", "candidate"):
        for cls, slot in QUERY_ORDER:
            ref = None
            for group in range(GROUPS):
                for repeat in range(HTTP_REPEATS):
                    event = event_by_key[(group, side, cls, slot, repeat)]
                    priv = private_by_key[(group, side, cls, slot, repeat)]
                    cur = (
                        event["outcome"],
                        event["http_status"],
                        event["error_class"],
                        event["complete"],
                        event["truncated"],
                        event["result_count"],
                        event["counts"],
                        priv["response_digest"],
                    )
                    if ref is None:
                        ref = cur
                    elif cur != ref:
                        fail(
                            "result_parity_failed",
                            f"HTTP response was non-deterministic for {side} class {cls} slot {slot}",
                        )
    return events, {"events": private_events}, warmup_count


def run_probe_measurement(
    probes: dict[str, dict[str, Any]],
    indexes: dict[str, Path],
    pin: str,
    queries: list[dict[str, Any]],
    expected_tools: dict[str, dict[str, Any] | None],
    *,
    judge_factory,
) -> tuple[list[dict[str, Any]], dict[str, Any]]:
    events: list[dict[str, Any]] = []
    private_events: list[dict[str, Any]] = []
    private_invocations: list[dict[str, Any]] = []
    event_by_key: dict[tuple[int, str, str, int, int], dict[str, Any]] = {}
    hits_by_key: dict[tuple[str, str, int, int, int], str] = {}
    sequence = 0
    invocation_index = 0
    first_judge_error: BenchError | None = None
    for group in range(GROUPS):
        for side in SCHEDULE[group]:
            probe = probes[side]
            judge = judge_factory(side)
            for q in queries:
                cls = q["class"]
                slot = int(q["slot"])
                payload, meta, raw_stdout = run_probe_measured(
                    probe["path"],
                    probe["sha256"],
                    indexes[side],
                    pin,
                    q["query"],
                    int(q["limit"]),
                    side=side,
                    expected_tool=expected_tools[side],
                    repeats=PROBE_REPEATS,
                    warmup=PROBE_WARMUP,
                )
                if expected_tools[side] is None:
                    expected_tools[side] = dict(meta["tool"])
                elif meta["tool"] != expected_tools[side]:
                    fail("probe_identity_mismatch", "probe tool identity changed between invocations")
                observation = meta["observation"]
                try:
                    oracle_ok = bool(judge(q, observation, payload))
                except BenchError as exc:
                    oracle_ok = False
                    if first_judge_error is None:
                        first_judge_error = exc
                except Exception:
                    oracle_ok = False
                public_outcome = {
                    "complete": not bool(payload["outcome"]["truncated"]),
                    "truncated": bool(payload["outcome"]["truncated"]),
                    "degraded": bool(payload["outcome"]["degraded"]),
                    "full_scan": bool(payload["outcome"]["full_scan"]),
                    "hits_returned": int(payload["outcome"]["hits_returned"]),
                }
                hits_sha = str(meta["hits_sha256"])
                private_invocations.append(
                    {
                        "index": invocation_index,
                        "group": group,
                        "side": side,
                        "class": cls,
                        "slot": slot,
                        "query": q["query"],
                        "limit": int(q["limit"]),
                        "warmup": PROBE_WARMUP,
                        "repeats": PROBE_REPEATS,
                        "returncode": 0,
                        "raw_stdout": raw_stdout,
                        "hits": copy.deepcopy(meta["hits"]),
                        "hits_sha256": hits_sha,
                        "counts": copy.deepcopy(meta["counts"]),
                        "outcome": copy.deepcopy(meta["outcome"]),
                        "line_table_work": copy.deepcopy(meta["line_table_work"]),
                    }
                )
                for run in observation["runs"]:
                    repeat = int(run["run"])
                    phase_ns = {field: int(run["phase_ns"][field]) for field in PHASE_FIELDS}
                    phase_sum = int(run["phase_sum_ns"])
                    wall_ns = int(run["wall_ns"])
                    if side == "baseline":
                        work = {
                            "line_table_builds": int(run["counts"]["content_read_files"]),
                            "source": LEGACY_LINE_TABLE_SOURCE,
                        }
                    else:
                        work = {
                            "line_table_builds": int(run["line_table_builds"]),
                            "source": ACTUAL_LINE_TABLE_SOURCE,
                        }
                    event = {
                        "group": group,
                        "side": side,
                        "class": cls,
                        "slot": slot,
                        "repeat": repeat,
                        "sequence": sequence,
                        "wall_ns": wall_ns,
                        "normal_wall_ns": int(run["normal_wall_ns"]),
                        "phase_ns": phase_ns,
                        "phase_sum_ns": phase_sum,
                        "residual_ns": wall_ns - phase_sum,
                        "counts": {field: run["counts"][field] for field in COUNTER_FIELDS},
                        "outcome": copy.deepcopy(public_outcome),
                        "line_table_work": work,
                        "oracle_ok": bool(oracle_ok),
                        "normal_instrumented_parity_ok": True,
                        "parity_ok": False,
                    }
                    events.append(event)
                    key = (group, side, cls, slot, repeat)
                    event_by_key[key] = event
                    hits_by_key[(side, cls, slot, group, repeat)] = hits_sha
                    private_events.append(
                        {
                            "group": group,
                            "side": side,
                            "class": cls,
                            "slot": slot,
                            "repeat": repeat,
                            "sequence": sequence,
                            "query": q["query"],
                            "limit": int(q["limit"]),
                            "invocation": invocation_index,
                            "hits_sha256": hits_sha,
                            "line_table_work": work,
                        }
                    )
                    sequence += 1
                invocation_index += 1
    if not all(e["oracle_ok"] is True for e in events):
        if first_judge_error is not None:
            raise first_judge_error
        fail("oracle_mismatch", "probe observation failed frozen local oracle validation")
    any_parity_fail = False
    for group in range(GROUPS):
        for cls, slot in QUERY_ORDER:
            for repeat in range(PROBE_REPEATS):
                b = event_by_key[(group, "baseline", cls, slot, repeat)]
                c = event_by_key[(group, "candidate", cls, slot, repeat)]
                b_hits = hits_by_key[("baseline", cls, slot, group, repeat)]
                c_hits = hits_by_key[("candidate", cls, slot, group, repeat)]
                expected = bool(
                    b["oracle_ok"] is True
                    and c["oracle_ok"] is True
                    and b["normal_instrumented_parity_ok"] is True
                    and c["normal_instrumented_parity_ok"] is True
                    and b["counts"] == c["counts"]
                    and b["outcome"] == c["outcome"]
                    and b_hits == c_hits
                )
                b["parity_ok"] = expected
                c["parity_ok"] = expected
                if not expected:
                    any_parity_fail = True
    if any_parity_fail:
        fail("result_parity_failed", "baseline/candidate probe result parity failed")
    for side in ("baseline", "candidate"):
        for cls, slot in QUERY_ORDER:
            ref = None
            for group in range(GROUPS):
                for repeat in range(PROBE_REPEATS):
                    event = event_by_key[(group, side, cls, slot, repeat)]
                    cur = (
                        event["counts"],
                        event["outcome"],
                        hits_by_key[(side, cls, slot, group, repeat)],
                    )
                    if ref is None:
                        ref = cur
                    elif cur != ref:
                        fail(
                            "result_parity_failed",
                            f"probe result was non-deterministic for {side} class {cls} slot {slot}",
                        )
    private = {
        "events": private_events,
        "invocations": private_invocations,
    }
    return events, private


# ---------------------------------------------------------------------------
# Summary/verdict builders (strictly recomputed by the offline verifier).
# ---------------------------------------------------------------------------


def phase_tolerance_ns(wall_ns: int) -> int:
    return max(1000, int(wall_ns) // 1000)


def _ns_stats(values: list[int]) -> dict[str, int]:
    samples = [int(v) for v in values]
    if not samples:
        fail("report_consistency_violation", "no timing samples")
    return {
        "p50": int(B166.median_int(samples)),
        "p95": int(B166.percentile_nearest_rank(samples, 95)),
        "min": min(samples),
        "max": max(samples),
        "sum": sum(samples),
    }


def _ratio(candidate: int, baseline: int) -> float | None:
    return round(candidate / baseline, 6) if baseline > 0 else None


def compare_stat_pair(base: dict[str, Any], cand: dict[str, Any]) -> dict[str, Any]:
    bp50 = int(base["p50"])
    cp50 = int(cand["p50"])
    bp95 = int(base["p95"])
    cp95 = int(cand["p95"])
    return {
        "baseline_p50": bp50,
        "candidate_p50": cp50,
        "delta_p50": cp50 - bp50,
        "ratio_p50": _ratio(cp50, bp50),
        "baseline_p95": bp95,
        "candidate_p95": cp95,
        "delta_p95": cp95 - bp95,
        "ratio_p95": _ratio(cp95, bp95),
    }


def _exact_median_value(values: list[int]) -> int | float:
    ordered = sorted(int(v) for v in values)
    if not ordered:
        fail("report_consistency_violation", "no paired delta samples")
    middle = len(ordered) // 2
    if len(ordered) % 2:
        return int(ordered[middle])
    total = ordered[middle - 1] + ordered[middle]
    if total % 2 == 0:
        return int(total // 2)
    return total / 2


def pair_delta_stats(base_values: list[int], cand_values: list[int]) -> dict[str, Any]:
    if len(base_values) != len(cand_values) or not base_values:
        fail("report_consistency_violation", "matched pair sample counts invalid")
    deltas = [int(c) - int(b) for b, c in zip(base_values, cand_values)]
    return {
        "pairs": len(deltas),
        "median_delta_ns": _exact_median_value(deltas),
        "min_delta_ns": min(deltas),
        "max_delta_ns": max(deltas),
        "positive_pairs": sum(1 for d in deltas if d > 0),
        "negative_pairs": sum(1 for d in deltas if d < 0),
        "zero_pairs": sum(1 for d in deltas if d == 0),
    }


def _http_side_class_summary(events: list[dict[str, Any]]) -> dict[str, Any]:
    if not events:
        fail("report_consistency_violation", "empty HTTP summary subset")
    outcomes = {name: 0 for name in OUTCOMES}
    error_classes = {name: 0 for name in ERROR_CLASSES}
    complete_counts = {"true": 0, "false": 0, "null": 0}
    truncated_counts = {"true": 0, "false": 0, "null": 0}
    for event in events:
        outcomes[event["outcome"]] += 1
        error_classes[event["error_class"]] += 1
        for value, counter in (
            (event["complete"], complete_counts),
            (event["truncated"], truncated_counts),
        ):
            counter["null" if value is None else ("true" if value else "false")] += 1
    cands = [
        int(e["counts"]["candidate_files"])
        for e in events
        if _is_int(e["counts"].get("candidate_files"))
    ]
    scans = [
        int(e["counts"]["scanned_files"])
        for e in events
        if _is_int(e["counts"].get("scanned_files"))
    ]
    oracle_ok = sum(1 for e in events if e["oracle_ok"] is True)
    parity_ok = sum(1 for e in events if e["parity_ok"] is True)
    return {
        "samples": len(events),
        "wall_ns": _ns_stats([int(e["wall_ns"]) for e in events]),
        "outcomes": outcomes,
        "error_classes": error_classes,
        "complete_counts": complete_counts,
        "truncated_counts": truncated_counts,
        "total_body_bytes": sum(int(e["body_bytes"]) for e in events),
        "result_count_total": sum(
            int(e["result_count"]) for e in events if _is_int(e["result_count"])
        ),
        "counts_summary": {
            "candidate_files_min": min(cands) if cands else None,
            "candidate_files_max": max(cands) if cands else None,
            "scanned_files_min": min(scans) if scans else None,
            "scanned_files_max": max(scans) if scans else None,
            "full_scan_true": sum(1 for e in events if e["counts"].get("full_scan") is True),
            "full_scan_false": sum(1 for e in events if e["counts"].get("full_scan") is False),
            "full_scan_null": sum(1 for e in events if e["counts"].get("full_scan") is None),
        },
        "oracle_ok_count": oracle_ok,
        "oracle_fail_count": len(events) - oracle_ok,
        "oracle_all_ok": oracle_ok == len(events),
        "parity_ok_count": parity_ok,
        "parity_fail_count": len(events) - parity_ok,
        "parity_all_ok": parity_ok == len(events),
    }


def _http_pair_events(
    events: list[dict[str, Any]],
    *,
    group: int | None = None,
) -> dict[tuple[str, int], tuple[dict[str, Any], dict[str, Any]]]:
    base_map: dict[tuple[int, str, int, int], dict[str, Any]] = {}
    cand_map: dict[tuple[int, str, int, int], dict[str, Any]] = {}
    for event in events:
        if group is not None and event.get("group") != group:
            continue
        key = (
            int(event.get("group", -1)),
            str(event.get("class")),
            int(event.get("slot", -1)),
            int(event.get("repeat", -1)),
        )
        if event.get("side") == "baseline":
            base_map[key] = event
        elif event.get("side") == "candidate":
            cand_map[key] = event
    if set(base_map) != set(cand_map):
        fail("report_consistency_violation", "HTTP baseline/candidate pairs incomplete")
    out: dict[tuple[str, int], list[tuple[dict[str, Any], dict[str, Any]]]] = {}
    for key in sorted(base_map):
        out.setdefault((key[1], key[2]), []).append((base_map[key], cand_map[key]))
    return out  # type: ignore[return-value]


def build_http_summary(events: list[dict[str, Any]]) -> dict[str, Any]:
    summary: dict[str, Any] = {
        "baseline": {},
        "candidate": {},
        "by_group": {},
        "comparison": {},
        "pair_deltas": {},
        "parity": {},
    }
    for side in ("baseline", "candidate"):
        for cls in SELECTED_CLASSES:
            subset = [e for e in events if e["side"] == side and e["class"] == cls]
            summary[side][cls] = _http_side_class_summary(subset)
    for group in range(GROUPS):
        summary["by_group"][str(group)] = {"baseline": {}, "candidate": {}}
        for side in ("baseline", "candidate"):
            for cls in SELECTED_CLASSES:
                subset = [
                    e
                    for e in events
                    if e["group"] == group and e["side"] == side and e["class"] == cls
                ]
                summary["by_group"][str(group)][side][cls] = _http_side_class_summary(subset)
    for cls in SELECTED_CLASSES:
        summary["comparison"][cls] = compare_stat_pair(
            summary["baseline"][cls]["wall_ns"], summary["candidate"][cls]["wall_ns"]
        )
    for cls in SELECTED_CLASSES:
        pairs_all: list[tuple[dict[str, Any], dict[str, Any]]] = []
        by_group: dict[str, Any] = {}
        for group in range(GROUPS):
            subset = [e for e in events if e["group"] == group]
            grouped = _http_pair_events(subset)
            for (pair_cls, _slot), group_pairs in sorted(grouped.items()):
                if pair_cls != cls:
                    continue
                pairs_all.extend(group_pairs)
                by_group.setdefault(str(group), {"pairs": 0, "items": []})
                by_group[str(group)]["items"].extend(group_pairs)
        if not pairs_all:
            fail("report_consistency_violation", "HTTP matched pairs missing")
        overall = pair_delta_stats(
            [int(b["wall_ns"]) for b, _ in pairs_all],
            [int(c["wall_ns"]) for _, c in pairs_all],
        )
        group_obj: dict[str, Any] = {}
        for group in range(GROUPS):
            items = by_group.get(str(group), {"pairs": 0, "items": []})["items"]
            if not items:
                fail("report_consistency_violation", "HTTP group matched pairs missing")
            group_obj[str(group)] = {
                "pairs": len(items),
                "wall_ns": pair_delta_stats(
                    [int(b["wall_ns"]) for b, _ in items],
                    [int(c["wall_ns"]) for _, c in items],
                ),
            }
        summary["pair_deltas"][cls] = {
            "pairs": len(pairs_all),
            "wall_ns": overall,
            "by_group": group_obj,
        }
    by_class = {}
    for cls in SELECTED_CLASSES:
        subset = [e for e in events if e["class"] == cls]
        by_class[cls] = bool(subset) and all(e["parity_ok"] is True for e in subset)
    summary["parity"] = {
        "all_classes_parity_ok": bool(all(by_class.values())),
        "by_class": by_class,
    }
    return summary


def _probe_side_class_summary(events: list[dict[str, Any]]) -> dict[str, Any]:
    if not events:
        fail("report_consistency_violation", "empty probe summary subset")
    wall_stats = _ns_stats([int(e["wall_ns"]) for e in events])
    normal_stats = _ns_stats([int(e["normal_wall_ns"]) for e in events])
    residual_stats = _ns_stats([int(e["residual_ns"]) for e in events])
    phase_sum_stats = _ns_stats([int(e["phase_sum_ns"]) for e in events])
    phase_stats = {
        field: {
            "p50": int(B166.median_int([int(e["phase_ns"][field]) for e in events])),
            "p95": int(B166.percentile_nearest_rank([int(e["phase_ns"][field]) for e in events], 95)),
        }
        for field in PHASE_FIELDS
    }
    normal_p50 = normal_stats["p50"]
    observed_p50 = wall_stats["p50"]
    observer = {
        "normal_p50_ns": normal_p50,
        "instrumented_p50_ns": observed_p50,
        "delta_p50_ns": observed_p50 - normal_p50,
        "ratio_p50": _ratio(observed_p50, normal_p50),
    }
    numeric_counts = {}
    for field in NUMERIC_COUNTER_FIELDS:
        values = [int(e["counts"][field]) for e in events]
        numeric_counts[field] = {
            "min": min(values),
            "max": max(values),
            "sum": sum(values),
        }
    flag_counts = {}
    for field in FLAG_COUNTER_FIELDS:
        true_n = sum(1 for e in events if e["counts"][field] is True)
        flag_counts[field] = {"true": true_n, "false": len(events) - true_n}
    outcome_summary: dict[str, Any] = {}
    for field in ("complete", "truncated", "degraded", "full_scan"):
        true_n = sum(1 for e in events if e["outcome"][field] is True)
        outcome_summary[field] = {"true": true_n, "false": len(events) - true_n}
    hits_values = [int(e["outcome"]["hits_returned"]) for e in events]
    outcome_summary["hits_returned"] = {
        "min": min(hits_values),
        "max": max(hits_values),
        "sum": sum(hits_values),
    }
    sources = {e["line_table_work"]["source"] for e in events}
    if len(sources) != 1:
        fail("report_consistency_violation", "probe line_table_work source not deterministic")
    builds = [int(e["line_table_work"]["line_table_builds"]) for e in events]
    oracle_ok = sum(1 for e in events if e["oracle_ok"] is True)
    normal_ok = sum(1 for e in events if e["normal_instrumented_parity_ok"] is True)
    parity_ok = sum(1 for e in events if e["parity_ok"] is True)
    return {
        "samples": len(events),
        "wall_ns": wall_stats,
        "normal_wall_ns": normal_stats,
        "residual_ns": residual_stats,
        "phase_sum_ns": phase_sum_stats,
        "phase_ns": phase_stats,
        "observer_overhead": observer,
        "counts": {"numeric": numeric_counts, "flags": flag_counts},
        "outcome": outcome_summary,
        "line_table_work": {
            "source": next(iter(sources)),
            "line_table_builds": {
                "min": min(builds),
                "max": max(builds),
                "sum": sum(builds),
            },
        },
        "oracle_ok_count": oracle_ok,
        "oracle_fail_count": len(events) - oracle_ok,
        "oracle_all_ok": oracle_ok == len(events),
        "normal_parity_ok_count": normal_ok,
        "normal_parity_fail_count": len(events) - normal_ok,
        "normal_parity_all_ok": normal_ok == len(events),
        "parity_ok_count": parity_ok,
        "parity_fail_count": len(events) - parity_ok,
        "parity_all_ok": parity_ok == len(events),
    }


def _line_table_compare_from_events(
    base_events: list[dict[str, Any]], cand_events: list[dict[str, Any]]
) -> dict[str, Any]:
    bvals = [int(e["line_table_work"]["line_table_builds"]) for e in base_events]
    cvals = [int(e["line_table_work"]["line_table_builds"]) for e in cand_events]
    if not bvals or not cvals:
        fail("report_consistency_violation", "empty line table comparison samples")
    bp50 = int(B166.median_int(bvals))
    cp50 = int(B166.median_int(cvals))
    bp95 = int(B166.percentile_nearest_rank(bvals, 95))
    cp95 = int(B166.percentile_nearest_rank(cvals, 95))
    bsum = sum(bvals)
    csum = sum(cvals)
    return {
        "baseline_source": base_events[0]["line_table_work"]["source"],
        "candidate_source": cand_events[0]["line_table_work"]["source"],
        "baseline_p50": bp50,
        "candidate_p50": cp50,
        "delta_p50": cp50 - bp50,
        "ratio_p50": _ratio(cp50, bp50),
        "baseline_p95": bp95,
        "candidate_p95": cp95,
        "delta_p95": cp95 - bp95,
        "ratio_p95": _ratio(cp95, bp95),
        "baseline_sum": bsum,
        "candidate_sum": csum,
        "delta_sum": csum - bsum,
        "ratio_sum": _ratio(csum, bsum),
    }


def _probe_pair_items(
    events: list[dict[str, Any]], cls: str, group: int | None = None
) -> list[tuple[dict[str, Any], dict[str, Any]]]:
    base_map: dict[tuple[int, int, int], dict[str, Any]] = {}
    cand_map: dict[tuple[int, int, int], dict[str, Any]] = {}
    for event in events:
        if event.get("class") != cls:
            continue
        if group is not None and event.get("group") != group:
            continue
        key = (
            int(event.get("group", -1)),
            int(event.get("slot", -1)),
            int(event.get("repeat", -1)),
        )
        if event.get("side") == "baseline":
            base_map[key] = event
        elif event.get("side") == "candidate":
            cand_map[key] = event
    if set(base_map) != set(cand_map) or not base_map:
        fail("report_consistency_violation", "probe baseline/candidate pairs incomplete")
    return [(base_map[key], cand_map[key]) for key in sorted(base_map)]


def build_probe_summary(events: list[dict[str, Any]]) -> dict[str, Any]:
    summary: dict[str, Any] = {
        "baseline": {},
        "candidate": {},
        "by_group": {},
        "comparison": {},
        "pair_deltas": {},
        "parity": {},
    }
    for side in ("baseline", "candidate"):
        for cls in SELECTED_CLASSES:
            subset = [e for e in events if e["side"] == side and e["class"] == cls]
            summary[side][cls] = _probe_side_class_summary(subset)
    for group in range(GROUPS):
        summary["by_group"][str(group)] = {"baseline": {}, "candidate": {}}
        for side in ("baseline", "candidate"):
            for cls in SELECTED_CLASSES:
                subset = [
                    e
                    for e in events
                    if e["group"] == group and e["side"] == side and e["class"] == cls
                ]
                summary["by_group"][str(group)][side][cls] = _probe_side_class_summary(subset)
    for cls in SELECTED_CLASSES:
        base_events = [e for e in events if e["side"] == "baseline" and e["class"] == cls]
        cand_events = [e for e in events if e["side"] == "candidate" and e["class"] == cls]
        summary["comparison"][cls] = {
            "wall_ns": compare_stat_pair(
                summary["baseline"][cls]["wall_ns"], summary["candidate"][cls]["wall_ns"]
            ),
            "normal_wall_ns": compare_stat_pair(
                summary["baseline"][cls]["normal_wall_ns"],
                summary["candidate"][cls]["normal_wall_ns"],
            ),
            "residual_ns": compare_stat_pair(
                summary["baseline"][cls]["residual_ns"],
                summary["candidate"][cls]["residual_ns"],
            ),
            "phase_sum_ns": compare_stat_pair(
                summary["baseline"][cls]["phase_sum_ns"],
                summary["candidate"][cls]["phase_sum_ns"],
            ),
            "phase_ns": {
                field: compare_stat_pair(
                    summary["baseline"][cls]["phase_ns"][field],
                    summary["candidate"][cls]["phase_ns"][field],
                )
                for field in PHASE_FIELDS
            },
            "line_table_builds": _line_table_compare_from_events(base_events, cand_events),
        }
        pairs_all = _probe_pair_items(events, cls)
        metrics = {}
        for name in ("wall_ns", "normal_wall_ns", "phase_sum_ns", "residual_ns"):
            metrics[name] = pair_delta_stats(
                [int(b[name]) for b, _ in pairs_all],
                [int(c[name]) for _, c in pairs_all],
            )
        metrics["line_table_builds"] = pair_delta_stats(
            [int(b["line_table_work"]["line_table_builds"]) for b, _ in pairs_all],
            [int(c["line_table_work"]["line_table_builds"]) for _, c in pairs_all],
        )
        by_group: dict[str, Any] = {}
        for group in range(GROUPS):
            group_pairs = _probe_pair_items(events, cls, group=group)
            group_metrics = {}
            for name in ("wall_ns", "normal_wall_ns", "phase_sum_ns", "residual_ns"):
                group_metrics[name] = pair_delta_stats(
                    [int(b[name]) for b, _ in group_pairs],
                    [int(c[name]) for _, c in group_pairs],
                )
            group_metrics["line_table_builds"] = pair_delta_stats(
                [int(b["line_table_work"]["line_table_builds"]) for b, _ in group_pairs],
                [int(c["line_table_work"]["line_table_builds"]) for _, c in group_pairs],
            )
            by_group[str(group)] = {
                "pairs": len(group_pairs),
                "metrics": group_metrics,
            }
        summary["pair_deltas"][cls] = {
            "pairs": len(pairs_all),
            "metrics": metrics,
            "by_group": by_group,
        }
    by_class = {}
    for cls in SELECTED_CLASSES:
        subset = [e for e in events if e["class"] == cls]
        by_class[cls] = bool(subset) and all(e["parity_ok"] is True for e in subset)
    summary["parity"] = {
        "all_classes_parity_ok": bool(all(by_class.values())),
        "by_class": by_class,
    }
    return summary


def _events_bounded(
    http_events: list[dict[str, Any]],
    probe_events: list[dict[str, Any]],
    workload: dict[str, Any],
) -> bool:
    try:
        http_bound = int(round((float(workload["http_timeout_s"]) * 1_000_000_000))) + HTTP_GRACE_NS
        phase_bound = int(round((float(workload["phase_timeout_s"]) * 1_000_000_000))) + BLOCK_GRACE_NS
        probe_bound = int(workload["probe_timeout_s"]) * 1_000_000_000
        for event in http_events:
            if int(event["wall_ns"]) < 0 or int(event["wall_ns"]) > http_bound:
                return False
        for group in range(GROUPS):
            for side in ("baseline", "candidate"):
                total = sum(
                    int(e["wall_ns"])
                    for e in http_events
                    if e["group"] == group and e["side"] == side
                )
                if total > phase_bound:
                    return False
        for event in probe_events:
            if (
                int(event["wall_ns"]) < 0
                or int(event["wall_ns"]) > probe_bound
                or int(event["normal_wall_ns"]) < 0
                or int(event["normal_wall_ns"]) > probe_bound
            ):
                return False
            for field in PHASE_FIELDS:
                if int(event["phase_ns"][field]) < 0 or int(event["phase_ns"][field]) > probe_bound:
                    return False
        return True
    except Exception:
        return False


def _phase_sums_within_tolerance(probe_events: list[dict[str, Any]]) -> bool:
    try:
        for event in probe_events:
            wall = int(event["wall_ns"])
            total = sum(int(event["phase_ns"][field]) for field in PHASE_FIELDS)
            if total > wall + phase_tolerance_ns(wall):
                return False
        return True
    except Exception:
        return False


def _line_table_work_verified(probe_events: list[dict[str, Any]]) -> bool:
    try:
        for event in probe_events:
            work = event["line_table_work"]
            if event["side"] == "baseline":
                if work.get("source") != LEGACY_LINE_TABLE_SOURCE:
                    return False
                if int(work["line_table_builds"]) != int(event["counts"]["content_read_files"]):
                    return False
            elif event["side"] == "candidate":
                if work.get("source") != ACTUAL_LINE_TABLE_SOURCE:
                    return False
                if int(work["line_table_builds"]) != int(event["counts"]["files_matched"]):
                    return False
            else:
                return False
        for group in range(GROUPS):
            for cls, slot in QUERY_ORDER:
                for repeat in range(PROBE_REPEATS):
                    b = next(
                        e
                        for e in probe_events
                        if e["group"] == group
                        and e["side"] == "baseline"
                        and e["class"] == cls
                        and e["slot"] == slot
                        and e["repeat"] == repeat
                    )
                    c = next(
                        e
                        for e in probe_events
                        if e["group"] == group
                        and e["side"] == "candidate"
                        and e["class"] == cls
                        and e["slot"] == slot
                        and e["repeat"] == repeat
                    )
                    if int(c["line_table_work"]["line_table_builds"]) > int(
                        b["line_table_work"]["line_table_builds"]
                    ):
                        return False
        return True
    except Exception:
        return False


def _binary_identity_ok(baseline: dict[str, Any], candidate: dict[str, Any], fixture_kind: str) -> bool:
    try:
        for side, ident in (("baseline", baseline), ("candidate", candidate)):
            expected_schema, expected_version, _kind = PROBE_SCHEMAS[side]
            if ident["code_commit"] != ident["code_commit"].lower():
                return False
            if re.fullmatch(r"[0-9a-f]{40}", str(ident["code_commit"])) is None:
                return False
            if re.fullmatch(r"[0-9a-f]{64}", str(ident["binary_sha256"])) is None:
                return False
            if re.fullmatch(r"[0-9a-f]{64}", str(ident["probe_binary_sha256"])) is None:
                return False
            if ident["dirty"] != "false" or ident["index_format"] != AUTHORIZED_INDEX_FORMAT:
                return False
            if not isinstance(ident["version"], str) or not ident["version"]:
                return False
            if (
                ident["probe_schema"] != expected_schema
                or ident["probe_schema_version"] != expected_version
            ):
                return False
            for flag in (
                "static_elf",
                "musl_release",
                "probe_static_elf",
                "probe_musl_release",
                "provenance_verified",
            ):
                if not isinstance(ident[flag], bool):
                    return False
            if ident["musl_release"] and not ident["static_elf"]:
                return False
            if ident["probe_musl_release"] and not ident["probe_static_elf"]:
                return False
            if fixture_kind == "authorized_existing_fixed_snapshot":
                expected_commit = BASELINE_COMMIT if side == "baseline" else CANDIDATE_COMMIT
                if ident["code_commit"] != expected_commit:
                    return False
                if ident["version"] != AUTHORIZED_VERSION:
                    return False
                if not (
                    ident["static_elf"]
                    and ident["musl_release"]
                    and ident["probe_static_elf"]
                    and ident["probe_musl_release"]
                    and ident["provenance_verified"]
                ):
                    return False
            else:
                if ident["provenance_verified"] is not False:
                    return False
        return True
    except Exception:
        return False


def build_verdict(
    *,
    fixture_kind: str,
    baseline: dict[str, Any],
    candidate: dict[str, Any],
    http_summary: dict[str, Any],
    probe_summary: dict[str, Any],
    http_events: list[dict[str, Any]],
    probe_events: list[dict[str, Any]],
    controls: dict[str, Any],
    redaction_ok: bool,
) -> dict[str, Any]:
    parity_ok = bool(
        http_summary["parity"]["all_classes_parity_ok"]
        and probe_summary["parity"]["all_classes_parity_ok"]
    )
    controls_ok = all(controls.get(key) is True for key in CONTROL_KEYS)
    oracle_all_ok = all(
        e["oracle_ok"] is True for e in http_events
    ) and all(e["oracle_ok"] is True for e in probe_events)
    measurement_valid = bool(
        parity_ok
        and controls_ok
        and oracle_all_ok
        and redaction_ok
        and controls.get("redaction_self_check_ok") is True
    )
    http_ids = {
        "search_unique": bool(
            http_summary["comparison"]["search_unique"]["candidate_p50"]
            < http_summary["comparison"]["search_unique"]["baseline_p50"]
        ),
        "search_no_hit": bool(
            http_summary["comparison"]["search_no_hit"]["candidate_p50"]
            < http_summary["comparison"]["search_no_hit"]["baseline_p50"]
        ),
    }
    probe_ids = {
        "search_unique": bool(
            probe_summary["comparison"]["search_unique"]["wall_ns"]["candidate_p50"]
            < probe_summary["comparison"]["search_unique"]["wall_ns"]["baseline_p50"]
        ),
        "search_no_hit": bool(
            probe_summary["comparison"]["search_no_hit"]["wall_ns"]["candidate_p50"]
            < probe_summary["comparison"]["search_no_hit"]["wall_ns"]["baseline_p50"]
        ),
    }
    reduced_by_class = {}
    for cls in SELECTED_CLASSES:
        base_ev = [e for e in probe_events if e["side"] == "baseline" and e["class"] == cls]
        cand_ev = [e for e in probe_events if e["side"] == "candidate" and e["class"] == cls]
        reduced_by_class[cls] = bool(
            sum(int(e["line_table_work"]["line_table_builds"]) for e in cand_ev)
            < sum(int(e["line_table_work"]["line_table_builds"]) for e in base_ev)
        )
    if not measurement_valid:
        conclusion = "measurement_invalid"
    elif http_ids["search_unique"] and http_ids["search_no_hit"]:
        conclusion = "http_both_search_classes_p50_improved"
    elif http_ids["search_unique"] or http_ids["search_no_hit"]:
        conclusion = "http_one_search_class_p50_improved"
    else:
        conclusion = "http_no_search_class_p50_improved_measured"
    return {
        "measurement_valid": measurement_valid,
        "parity_ok": parity_ok,
        "controls_ok": controls_ok,
        "http_search_unique_p50_improved": http_ids["search_unique"],
        "http_search_no_hit_p50_improved": http_ids["search_no_hit"],
        "probe_search_unique_instrumented_p50_improved": probe_ids["search_unique"],
        "probe_search_no_hit_instrumented_p50_improved": probe_ids["search_no_hit"],
        "line_table_work_reduced_by_class": reduced_by_class,
        "line_table_work_reduced": bool(all(reduced_by_class.values())),
        "conclusion": conclusion,
    }


def _compute_controls(
    *,
    binary_identity_ok: bool,
    binary_probe_identity_bound: bool,
    probe_schema_expected_ok: bool,
    normal_instrumented_parity_ok: bool,
    oracle_all_ok: bool,
    result_parity_ok: bool,
    schedule_interleaved_ok: bool,
    all_events_bounded: bool,
    phase_sum_within_tolerance_ok: bool,
    wrong_pin_rejected: bool,
    probe_immutable_read_only: bool,
    artifact_identity_unchanged: bool,
    reader_matches_source_artifact: bool,
    line_table_work_verified: bool,
    redaction_self_check_ok: bool,
) -> dict[str, bool]:
    return {
        "binary_identity_ok": bool(binary_identity_ok),
        "binary_probe_identity_bound": bool(binary_probe_identity_bound),
        "probe_schema_expected_ok": bool(probe_schema_expected_ok),
        "normal_instrumented_parity_ok": bool(normal_instrumented_parity_ok),
        "oracle_all_ok": bool(oracle_all_ok),
        "result_parity_ok": bool(result_parity_ok),
        "schedule_interleaved_ok": bool(schedule_interleaved_ok),
        "all_events_bounded": bool(all_events_bounded),
        "phase_sum_within_tolerance_ok": bool(phase_sum_within_tolerance_ok),
        "wrong_pin_rejected": bool(wrong_pin_rejected),
        "probe_immutable_read_only": bool(probe_immutable_read_only),
        "artifact_identity_unchanged": bool(artifact_identity_unchanged),
        "reader_matches_source_artifact": bool(reader_matches_source_artifact),
        "line_table_work_verified": bool(line_table_work_verified),
        "redaction_self_check_ok": bool(redaction_self_check_ok),
    }


def _build_report(
    *,
    fixture_kind: str,
    baseline_info: dict[str, Any],
    candidate_info: dict[str, Any],
    workload: dict[str, Any],
    http_events: list[dict[str, Any]],
    probe_events: list[dict[str, Any]],
    controls: dict[str, bool],
    tool_sha256: str,
    extra: dict[str, Any],
) -> dict[str, Any]:
    http_summary = build_http_summary(http_events)
    probe_summary = build_probe_summary(probe_events)
    environment = {
        "os_family": platform.system(),
        "os_arch": platform.machine(),
        "python": sys.version.split()[0],
        "cpu_logical": int(os.cpu_count() or 1),
    }
    redaction_placeholder = {"self_check_ok": True, "private_markers_checked": 1}
    controls_sorted = {key: bool(controls.get(key) is True) for key in sorted(CONTROL_KEYS)}
    verdict = build_verdict(
        fixture_kind=fixture_kind,
        baseline=baseline_info,
        candidate=candidate_info,
        http_summary=http_summary,
        probe_summary=probe_summary,
        http_events=http_events,
        probe_events=probe_events,
        controls=controls_sorted,
        redaction_ok=True,
    )
    measurement_valid = bool(verdict["measurement_valid"] and controls_sorted.get("redaction_self_check_ok") is True)
    report = {
        "schema": SCHEMA,
        "schema_version": SCHEMA_VERSION,
        "tool": TOOL,
        "tool_sha256": tool_sha256,
        "kind": KIND,
        "fixture_kind": fixture_kind,
        "status": "passed" if measurement_valid else "failed",
        "baseline": baseline_info,
        "candidate": candidate_info,
        "environment": environment,
        "workload": workload,
        "http": {"events": http_events, "summary": http_summary},
        "probe": {"events": probe_events, "summary": probe_summary},
        "controls": controls_sorted,
        "verdict": verdict,
        "redaction": redaction_placeholder,
        "limitations": list(PUBLIC_LIMITATIONS),
    }
    report.update(extra)
    return report


def _redaction_check(report: dict[str, Any], forbidden: set[str]) -> dict[str, Any]:
    try:
        result = B164.redaction_self_check(report, forbidden)
    except BenchError as exc:
        fail("redaction_self_check_failed", exc.message)
    return {
        "self_check_ok": True,
        "private_markers_checked": max(1, int(result.get("private_markers_checked", len(forbidden)))),
    }


def _identity_public(
    xref: dict[str, Any],
    probe: dict[str, Any],
    side: str,
    provenance_verified: bool,
) -> dict[str, Any]:
    schema, version, _kind = PROBE_SCHEMAS[side]
    info = xref["build_info"]
    return {
        "code_commit": info["commit"],
        "version": info["version"],
        "index_format": int(info["index_format"]),
        "dirty": info["dirty"],
        "binary_sha256": xref["sha256"],
        "static_elf": bool(xref["static_elf"]),
        "musl_release": bool(xref["musl_release"]),
        "probe_binary_sha256": probe["sha256"],
        "probe_static_elf": bool(probe["static_elf"]),
        "probe_musl_release": bool(probe["musl_release"]),
        "probe_schema": schema,
        "probe_schema_version": version,
        "provenance_verified": bool(provenance_verified),
    }


def _workload_public(
    fixture_kind: str,
    *,
    http_timeout_s: float,
    phase_timeout_s: float,
) -> dict[str, Any]:
    labels = EXPECTED_LABELS[fixture_kind]
    return {
        "public_workload_id": labels["public_workload_id"],
        "pin_alias": labels["pin_alias"],
        "mount_aliases": list(labels["mount_aliases"]),
        "selected_classes": sorted(SELECTED_CLASSES),
        "class_counts": dict(CLASS_COUNTS),
        "query_order": [{"class": cls, "slot": slot} for cls, slot in QUERY_ORDER],
        "groups": GROUPS,
        "http_warmup_passes": HTTP_WARMUP_PASSES,
        "http_repeats_per_query_per_side": HTTP_REPEATS,
        "probe_warmup_runs": PROBE_WARMUP,
        "probe_repeats_per_probe": PROBE_REPEATS,
        "schedule": [list(row) for row in SCHEDULE],
        "measurement_order": MEASUREMENT_ORDER,
        "http_timeout_s": float(http_timeout_s),
        "phase_timeout_s": float(phase_timeout_s),
        "probe_timeout_s": PROBE_TIMEOUT_S,
        "single_read": True,
        "mixed_heavy_included": False,
    }


def _synthetic_stats_identity(
    payload: Any, pin: str, build_info: dict[str, Any], side: str
) -> dict[str, int]:
    if not isinstance(payload, dict):
        fail("stats_identity_mismatch", f"{side} stats payload is not an object")
    if payload.get("snapshot_id") != pin:
        fail("stats_identity_mismatch", f"{side} stats snapshot_id differs from fixed pin")
    build = payload.get("build")
    if not isinstance(build, dict):
        fail("stats_identity_mismatch", f"{side} stats build identity missing")
    if (
        build.get("commit") != build_info["commit"]
        or build.get("version") != build_info["version"]
        or build.get("index_format") != AUTHORIZED_INDEX_FORMAT
        or build.get("dirty") != "false"
    ):
        fail("stats_identity_mismatch", f"{side} stats build identity differs from binary identity")
    files = payload.get("files", payload.get("indexed_files"))
    symbols = payload.get("symbols")
    refs = payload.get("refs")
    if not all(_is_int(v) and v >= 0 for v in (files, symbols, refs)):
        fail("artifact_aggregate_mismatch", f"{side} stats scale counts missing")
    return {"files": int(files), "symbols": int(symbols), "refs": int(refs)}


def _git_checked(repo: Path, *args: str) -> str:
    result = subprocess.run(
        ["git", "-C", str(repo), *args],
        capture_output=True,
        text=True,
        timeout=60,
        encoding="utf-8",
        errors="replace",
        env=B166.git_env(),
    )
    if result.returncode != 0:
        fail("fixture_failed", f"git command failed: {' '.join(args[:2])}")
    return result.stdout.strip()


def _default_xref_binary(args: argparse.Namespace, side: str) -> str:
    explicit = getattr(args, f"{side}_binary", "") or getattr(args, "binary", "")
    if explicit:
        return explicit
    env = os.environ.get("XREF_BASELINE_BIN" if side == "baseline" else "XREF_CANDIDATE_BIN", "")
    if not env:
        env = os.environ.get("XREF_BIN", "")
    if env:
        return env
    for candidate in (
        HERE.parent / "target" / "release" / "xref.exe",
        HERE.parent / "target" / "release" / "xref",
    ):
        if candidate.is_file():
            return str(candidate)
    return str(HERE.parent / "target" / "release" / "xref.exe")


def _default_probe_binary(args: argparse.Namespace, side: str) -> str:
    explicit = getattr(args, f"{side}_probe", "")
    if explicit:
        return explicit
    env = os.environ.get(
        "XREF_BASELINE_PROBE_BIN" if side == "baseline" else "XREF_CANDIDATE_PROBE_BIN", ""
    )
    if not env and side == "baseline":
        env = os.environ.get("XREF_PROBE_BIN", "")
    if env:
        return env
    name = "search_phase_probe" if side == "baseline" else "line_table_probe"
    for candidate in (
        HERE.parent / "target" / "release" / "examples" / f"{name}.exe",
        HERE.parent / "target" / "release" / "examples" / name,
        HERE.parent / "target" / "debug" / "examples" / f"{name}.exe",
        HERE.parent / "target" / "debug" / "examples" / name,
    ):
        if candidate.is_file():
            return str(candidate)
    return str(HERE.parent / "target" / "release" / "examples" / f"{name}.exe")


def _setup_synthetic_fixture(
    work: Path,
    index_binary: Path,
    size: int,
) -> dict[str, Any]:
    if not _is_int(size) or not (MIN_SYNTHETIC_FILES <= size <= MAX_SYNTHETIC_FILES):
        fail(
            "bad_arguments",
            f"--synthetic-size must be in {MIN_SYNTHETIC_FILES}..={MAX_SYNTHETIC_FILES}",
        )
    repo = work / "repo"
    repo.mkdir(parents=True, exist_ok=False)
    info = B166.generate_fixture(repo, size, DEFAULT_SEED, DEFAULT_NON_ASCII_RATIO)
    B166.create_git_fixture(repo)
    _git_checked(repo, "config", "user.email", "line-table-ab-fixture@example.invalid")
    _git_checked(repo, "config", "user.name", "Line Table AB Fixture")
    _git_checked(repo, "config", "core.autocrlf", "false")
    blobs_a = B166.read_git_blobs(repo)
    expected_blobs = B166.fixture_blobs_from_params(size, DEFAULT_SEED, DEFAULT_NON_ASCII_RATIO)
    if blobs_a != expected_blobs:
        fail("fixture_failed", "synthetic raw Git blobs differ from deterministic fixture")
    manifest_sha, bytes_expected, non_ascii_expected = B166.fixture_manifest_from_params(
        size, DEFAULT_SEED, DEFAULT_NON_ASCII_RATIO
    )
    manifest_actual = B166.fixture_manifest_sha256(blobs_a)
    if (
        manifest_actual != manifest_sha
        or int(info["bytes"]) != bytes_expected
        or int(info["non_ascii_files"]) != non_ascii_expected
    ):
        fail("fixture_failed", "synthetic fixture manifest/scale mismatch")
    git_index_path = repo / ".git" / "index"
    git_index_before = B164.sha256_file(git_index_path) if git_index_path.is_file() else None
    index_dir = work / "index"
    try:
        result = subprocess.run(
            [str(index_binary), "index", str(repo), "-o", str(index_dir)],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=120,
            env=B166.git_env(),
            check=False,
        )
    except subprocess.TimeoutExpired:
        fail("fixture_index_failed", "synthetic fixture indexing timed out")
    except OSError:
        fail("fixture_index_failed", "synthetic fixture indexing failed to start")
    if result.returncode != 0:
        fail("fixture_index_failed", "synthetic fixture indexing failed")
    try:
        pin_a = (index_dir / "CURRENT").read_text(encoding="utf-8").strip()
    except OSError:
        fail("fixture_index_failed", "synthetic fixture CURRENT missing")
    if not pin_a:
        fail("fixture_index_failed", "synthetic fixture CURRENT is empty")
    boot_log = work / "boot.log"
    boot_proc, _boot_port, _boot_health = B169._start_server_private(
        str(index_binary),
        index_dir,
        repo,
        pin_a,
        timeout=30,
        log_path=boot_log,
    )
    B164.stop_server(boot_proc)
    reader_base = work / "reader-baseline"
    reader_cand = work / "reader-candidate"
    shutil.copytree(index_dir, reader_base)
    shutil.copytree(index_dir, reader_cand)
    reader_layout = B169._validate_reader_layout(
        index_dir, {"baseline": reader_base, "candidate": reader_cand}
    )
    source_before = B169._validate_artifact_before(
        index_dir, {"baseline": reader_base, "candidate": reader_cand}
    )
    snapshot_a_immutable = _fingerprint_digest(immutable_tree_fingerprint(reader_base))
    if (
        _fingerprint_digest(immutable_tree_fingerprint(reader_cand)) != snapshot_a_immutable
        or _fingerprint_digest(immutable_tree_fingerprint(index_dir)) != snapshot_a_immutable
    ):
        fail("reader_artifact_mismatch", "synthetic reader copies do not match generation A artifact")

    # Commit generation B and build it into the same index directory so the old
    # generation A remains readable after CURRENT advances to B.
    file0 = repo / "src" / "alpha" / "file_000000.c"
    if not file0.is_file():
        fail("fixture_failed", "synthetic generation A file missing")
    text_a = file0.read_text(encoding="utf-8")
    needle = "ZQX166UNIQUEMARKER"
    if needle not in text_a:
        fail("fixture_failed", "synthetic unique marker missing in generation A")
    lines = text_a.splitlines()
    changed = False
    for idx, line in enumerate(lines):
        if needle in line:
            lines[idx] = line + " /* GENB177MARKER */"
            changed = True
            break
    if not changed:
        fail("fixture_failed", "failed to prepare generation B change")
    file0.write_text("\n".join(lines) + ("\n" if text_a.endswith("\n") else ""), encoding="utf-8")
    gen_b_only = repo / "src" / "gen_b_only.c"
    gen_b_only.write_text("// GENBONLY177MARKER\n", encoding="utf-8")
    _git_checked(repo, "add", "-A")
    _git_checked(repo, "commit", "-q", "-m", "fixture generation B")
    commit_b = _git_checked(repo, "rev-parse", "HEAD")
    index_result = subprocess.run(
        [str(index_binary), "index", str(repo), "-o", str(index_dir)],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=120,
        env=B166.git_env(),
        check=False,
    )
    if index_result.returncode != 0:
        fail("fixture_index_failed", "synthetic generation B indexing failed")
    try:
        pin_b = (index_dir / "CURRENT").read_text(encoding="utf-8").strip()
    except OSError:
        fail("fixture_index_failed", "synthetic generation B CURRENT missing")
    if pin_a == pin_b:
        fail("fixture_pin_collision", "synthetic A/B pins must differ")
    old_manifest = index_dir / "generations" / pin_a / "manifest.json"
    old_generation_readable = old_manifest.is_file()
    if not old_generation_readable:
        fail("fixture_failed", "old generation A manifest missing after generation B build")
    fixture_b_copy = work / "fixture-b-copy"
    shutil.copytree(index_dir, fixture_b_copy)

    # Dirty uncommitted modification and untracked future-C after generation B.
    file0.write_text(file0.read_text(encoding="utf-8") + "// DIRTY177MARKER\n", encoding="utf-8")
    future_c = repo / "src" / "future_c.c"
    future_c.write_text("// FUTURE177MARKER\n", encoding="utf-8")
    status = _git_checked(repo, "status", "--porcelain")
    dirty_c_present = (
        "src/alpha/file_000000.c" in status and "src/future_c.c" in status
    )
    if not dirty_c_present:
        fail("fixture_failed", "worktree dirty/future-C state was not created")
    if _git_checked(repo, "rev-parse", "HEAD") != commit_b:
        fail("fixture_failed", "dirty worktree changed HEAD commit")
    repo_before = full_tree_fingerprint(repo)
    git_index_after_dirty = (
        B164.sha256_file(git_index_path) if git_index_path.is_file() else None
    )
    source_strict_before = full_tree_fingerprint(index_dir)
    readers_strict_before = {
        "baseline": full_tree_fingerprint(reader_base),
        "candidate": full_tree_fingerprint(reader_cand),
    }
    readers_immutable_before = {
        "baseline": _fingerprint_digest(immutable_tree_fingerprint(reader_base)),
        "candidate": _fingerprint_digest(immutable_tree_fingerprint(reader_cand)),
    }
    if (
        readers_immutable_before["baseline"] != snapshot_a_immutable
        or readers_immutable_before["candidate"] != snapshot_a_immutable
    ):
        fail("artifact_identity_changed", "synthetic reader copies changed during setup")
    return {
        "repo": repo,
        "index_dir": index_dir,
        "reader_base": reader_base,
        "reader_cand": reader_cand,
        "fixture_b_copy": fixture_b_copy,
        "pin_a": pin_a,
        "pin_b": pin_b,
        "wrong_pin": "wrong-pin-177-synthetic-absent",
        "blobs_a": blobs_a,
        "manifest_sha256": manifest_sha,
        "info": {
            "files": int(info["files"]),
            "bytes": int(info["bytes"]),
            "non_ascii_files": int(info["non_ascii_files"]),
            "seed": DEFAULT_SEED,
            "non_ascii_ratio": DEFAULT_NON_ASCII_RATIO,
            "manifest_sha256": manifest_sha,
        },
        "fixture_info": {
            "files": int(info["files"]),
            "bytes": int(info["bytes"]),
            "non_ascii_files": int(info["non_ascii_files"]),
            "seed": DEFAULT_SEED,
            "non_ascii_ratio": DEFAULT_NON_ASCII_RATIO,
            "manifest_sha256": manifest_sha,
        },
        "source_before": source_before,
        "source_strict_before": source_strict_before,
        "readers_strict_before": readers_strict_before,
        "readers_immutable_before": readers_immutable_before,
        "snapshot_a_immutable": snapshot_a_immutable,
        "reader_layout": reader_layout,
        "repo_before": repo_before,
        "commit_b": commit_b,
        "git_index_before": git_index_before,
        "git_index_after_dirty": git_index_after_dirty,
        "dirty_c_present": bool(dirty_c_present),
        "old_generation_readable": bool(old_generation_readable),
    }


def _http_query_hits_empty(port: int, query_text: str, pin: str, timeout: float = 30.0) -> bool:
    res = B169.http_json_request(
        port,
        "/api/v1/search",
        {"q": query_text, "limit": 10, "snapshot_id": pin},
        timeout=timeout,
    )
    payload = res["payload"]
    return bool(
        res["status"] == 200
        and res["error_class"] == "none"
        and isinstance(payload, dict)
        and payload.get("snapshot_id") == pin
        and payload.get("hits") == []
        and payload.get("complete") is True
        and payload.get("truncated") is False
    )


def _run_synthetic(args: argparse.Namespace, tool_sha: str) -> tuple[dict[str, Any], dict[str, Any]]:
    repo_root = _repo_root_if_present()
    base_protected = [repo_root] if repo_root is not None else []
    out_path = output_guard(args.out, base_protected)
    private_path = output_guard(args.private_out, base_protected) if args.private_out else None
    if private_path is not None and private_path.resolve() == out_path.resolve():
        fail("output_exists", "public and private output paths must differ")
    size = getattr(args, "synthetic_size", DEFAULT_SYNTHETIC_FILES)
    if not _is_int(size) or not (MIN_SYNTHETIC_FILES <= size <= MAX_SYNTHETIC_FILES):
        fail(
            "bad_arguments",
            f"--synthetic-size must be in {MIN_SYNTHETIC_FILES}..={MAX_SYNTHETIC_FILES}",
        )
    baseline_binary_text = _default_xref_binary(args, "baseline")
    candidate_binary_text = _default_xref_binary(args, "candidate")
    baseline_probe_text = _default_probe_binary(args, "baseline")
    candidate_probe_text = _default_probe_binary(args, "candidate")
    baseline_xref = read_xref_identity(
        baseline_binary_text,
        "baseline",
        "public_synthetic_git_ab",
        args.expect_baseline_sha256,
        None,
    )
    candidate_xref = read_xref_identity(
        candidate_binary_text,
        "candidate",
        "public_synthetic_git_ab",
        args.expect_candidate_sha256,
        None,
    )
    baseline_probe = read_probe_identity(
        baseline_probe_text,
        "baseline",
        "public_synthetic_git_ab",
        args.expect_baseline_probe_sha256,
        None,
    )
    candidate_probe = read_probe_identity(
        candidate_probe_text,
        "candidate",
        "public_synthetic_git_ab",
        args.expect_candidate_probe_sha256,
        None,
    )
    work = _create_temp_work_dir("openxref-177-synth-", base_protected)
    baseline_proc = candidate_proc = fixture_b_proc = None
    try:
        _reject_path_inside_roots(out_path, [work], "public output")
        _reject_path_inside_roots(private_path, [work], "private evidence")
        index_binary = candidate_xref["path"]
        fixture = _setup_synthetic_fixture(work, index_binary, size)
        blobs = fixture["blobs_a"]
        queries = synthetic_queries(blobs)
        preflight_config = {"min_disk_free_bytes": 1024 * 1024, "min_mem_available_kb": 1024}
        preflight = B164.resource_preflight(fixture["reader_base"], preflight_config)
        if not preflight.get("ok"):
            fail("resource_blocker", "insufficient disk or memory for synthetic fixture benchmark")
        pin_a = fixture["pin_a"]
        pin_b = fixture["pin_b"]
        wrong_pin = fixture["wrong_pin"]
        http_timeout_s = HTTP_TIMEOUT_DEFAULT_S
        phase_timeout_s = PHASE_TIMEOUT_DEFAULT_S
        logs = {
            "baseline": work / "serve-baseline.log",
            "candidate": work / "serve-candidate.log",
            "fixture-b": work / "serve-fixture-b.log",
        }
        baseline_proc, port_base, _ = B169._start_server_private(
            str(baseline_xref["path"]),
            fixture["reader_base"],
            fixture["repo"],
            pin_a,
            timeout=30,
            log_path=logs["baseline"],
        )
        candidate_proc, port_cand, _ = B169._start_server_private(
            str(candidate_xref["path"]),
            fixture["reader_cand"],
            fixture["repo"],
            pin_a,
            timeout=30,
            log_path=logs["candidate"],
        )
        fixture_b_proc, port_b, _ = B169._start_server_private(
            str(candidate_xref["path"]),
            fixture["fixture_b_copy"],
            fixture["repo"],
            pin_b,
            timeout=30,
            log_path=logs["fixture-b"],
        )
        stats_by_side: dict[str, dict[str, int]] = {}
        for side, port, xinfo in (
            ("baseline", port_base, baseline_xref),
            ("candidate", port_cand, candidate_xref),
        ):
            stats = B169.http_json_request(port, "/api/v1/stats", {}, timeout=30.0)
            if stats["status"] != 200:
                fail("stats_identity_mismatch", f"{side} reader stats request failed")
            stats_by_side[side] = _synthetic_stats_identity(
                stats["payload"], pin_a, xinfo["build_info"], side
            )
        if stats_by_side["baseline"] != stats_by_side["candidate"]:
            fail("artifact_aggregate_mismatch", "baseline/candidate synthetic reader scale differs")
        if stats_by_side["baseline"]["files"] != fixture["info"]["files"]:
            fail("artifact_aggregate_mismatch", "synthetic stats file count differs from fixture")
        q0 = queries[0]
        direct_a = B169.http_json_request(
            port_base,
            "/api/v1/search",
            {**q0["params"], "snapshot_id": pin_a},
            timeout=30.0,
        )
        direct_b = B169.http_json_request(
            port_b,
            "/api/v1/search",
            {**q0["params"], "snapshot_id": pin_b},
            timeout=30.0,
        )
        cross_generation_content_differs = bool(
            direct_a["status"] == 200
            and direct_b["status"] == 200
            and isinstance(direct_a["payload"], dict)
            and isinstance(direct_b["payload"], dict)
            and isinstance(direct_a["payload"].get("hits"), list)
            and isinstance(direct_b["payload"].get("hits"), list)
            and direct_a["payload"]["hits"] != direct_b["payload"]["hits"]
        )
        if not cross_generation_content_differs:
            fail("fixture_cross_generation_failed", "synthetic generation A/B responses do not differ")
        wrong_a_on_b = B169.http_json_request(
            port_b,
            "/api/v1/search",
            {**q0["params"], "snapshot_id": pin_a},
            timeout=30.0,
        )
        wrong_b_on_a = B169.http_json_request(
            port_base,
            "/api/v1/search",
            {**q0["params"], "snapshot_id": pin_b},
            timeout=30.0,
        )
        code_a_on_b = wrong_a_on_b["payload"].get("code") if isinstance(wrong_a_on_b["payload"], dict) else None
        code_b_on_a = wrong_b_on_a["payload"].get("code") if isinstance(wrong_b_on_a["payload"], dict) else None
        wrong_pin_cross_generation_409 = bool(
            wrong_a_on_b["status"] == 409
            and code_a_on_b == "snapshot_mismatch"
            and wrong_b_on_a["status"] == 409
            and code_b_on_a == "snapshot_mismatch"
        )
        if not wrong_pin_cross_generation_409:
            fail("fixture_cross_generation_failed", "synthetic cross-generation wrong pin was not 409 snapshot_mismatch")
        controls_wrong = {
            "baseline": B169._wrong_pin_control(port_base, q0, wrong_pin, http_timeout_s),
            "candidate": B169._wrong_pin_control(port_cand, q0, wrong_pin, http_timeout_s),
            "fixture-b": B169._wrong_pin_control(port_b, q0, wrong_pin, http_timeout_s),
        }
        http_wrong_ok = all(
            v["typed_409"]
            and v["no_fallback_success"]
            and v["error_class_is_http_error"]
            and v["partial_is_none"]
            for v in controls_wrong.values()
        )
        dirty_http_ok = True
        for marker in ("DIRTY177MARKER", "FUTURE177MARKER"):
            for port, pin in ((port_base, pin_a), (port_cand, pin_a), (port_b, pin_b)):
                if not _http_query_hits_empty(port, marker, pin, http_timeout_s):
                    dirty_http_ok = False
        if not dirty_http_ok:
            fail("dirty_c_leak", "dirty/future-C marker leaked into a pinned synthetic snapshot")

        def http_judge_factory(side: str):
            def judge(q: dict[str, Any], payload: Any, outcome: str) -> bool:
                return judge_http_synthetic(q, payload, outcome, pin_a, blobs)

            return judge

        http_events, http_private, warmup_count = run_http_measurement(
            {"baseline": port_base, "candidate": port_cand},
            pin_a,
            queries,
            http_timeout_s=http_timeout_s,
            phase_timeout_s=phase_timeout_s,
            judge_factory=http_judge_factory,
        )
        B164.stop_server(baseline_proc)
        baseline_proc = None
        B164.stop_server(candidate_proc)
        candidate_proc = None
        B164.stop_server(fixture_b_proc)
        fixture_b_proc = None
        source_after_http = full_tree_fingerprint(fixture["index_dir"])
        repo_after_http = full_tree_fingerprint(fixture["repo"])
        readers_strict_after_http = {
            "baseline": full_tree_fingerprint(fixture["reader_base"]),
            "candidate": full_tree_fingerprint(fixture["reader_cand"]),
        }
        http_identity_ok = bool(
            _fingerprint_digest(source_after_http) == _fingerprint_digest(fixture["source_strict_before"])
            and _fingerprint_digest(repo_after_http) == _fingerprint_digest(fixture["repo_before"])
            and all(
                _operational_diff_only(fixture["readers_strict_before"][side], readers_strict_after_http[side])
                and _no_wal_or_current_changed(
                    fixture["readers_strict_before"][side], readers_strict_after_http[side]
                )
                for side in ("baseline", "candidate")
            )
        )
        if not http_identity_ok:
            fail("artifact_identity_changed", "synthetic source/repo/reader identity changed during HTTP measurement")

        # Independent immutable probe measurement on the same read-only copies.
        probe_before = {
            "baseline": full_tree_fingerprint(fixture["reader_base"]),
            "candidate": full_tree_fingerprint(fixture["reader_cand"]),
            "source": full_tree_fingerprint(fixture["index_dir"]),
            "repo": full_tree_fingerprint(fixture["repo"]),
        }
        probes = {"baseline": baseline_probe, "candidate": candidate_probe}
        indexes = {"baseline": fixture["reader_base"], "candidate": fixture["reader_cand"]}
        expected_tools: dict[str, dict[str, Any] | None] = {
            "baseline": dict(baseline_xref["build_info"]),
            "candidate": dict(candidate_xref["build_info"]),
        }

        def probe_judge_factory(side: str):
            def judge(q: dict[str, Any], observation: dict[str, Any], payload: dict[str, Any]) -> bool:
                expected = B166.build_oracle(q["spec"], blobs)
                try:
                    result = B166.validate_query_observation(
                        q["spec"], observation, expected, fixture["fixture_info"], blobs
                    )
                except BenchError:
                    return False
                return result.get("passed") is True

            return judge

        probe_events, probe_private = run_probe_measurement(
            probes,
            indexes,
            pin_a,
            queries,
            expected_tools,
            judge_factory=probe_judge_factory,
        )
        probe_wrong_ok = bool(
            run_probe_expect_wrong_pin_failure(
                baseline_probe["path"],
                "baseline",
                fixture["reader_base"],
                wrong_pin,
                q0["query"],
                int(q0["limit"]),
            )
            and run_probe_expect_wrong_pin_failure(
                candidate_probe["path"],
                "candidate",
                fixture["reader_cand"],
                wrong_pin,
                q0["query"],
                int(q0["limit"]),
            )
        )
        dirty_probe_ok = True
        for marker in ("DIRTY177MARKER", "FUTURE177MARKER"):
            for side, proberef, idxdir in (
                ("baseline", baseline_probe, fixture["reader_base"]),
                ("candidate", candidate_probe, fixture["reader_cand"]),
            ):
                try:
                    _payload, meta, _raw = run_probe_measured(
                        proberef["path"],
                        proberef["sha256"],
                        idxdir,
                        pin_a,
                        marker,
                        10,
                        side=side,
                        expected_tool=expected_tools[side],
                        repeats=1,
                        warmup=1,
                    )
                    if meta["hits"] != []:
                        dirty_probe_ok = False
                except BenchError:
                    dirty_probe_ok = False
        if not dirty_probe_ok:
            fail("dirty_c_leak", "dirty/future-C marker leaked into a pinned synthetic probe result")
        for side, proberef in probes.items():
            if B164.sha256_file(proberef["path"]) != proberef["sha256"]:
                fail("binary_identity_mismatch", f"{side} probe binary changed during run")
        if B164.sha256_file(baseline_xref["path"]) != baseline_xref["sha256"] or B164.sha256_file(
            candidate_xref["path"]
        ) != candidate_xref["sha256"]:
            fail("binary_identity_mismatch", "xref binary changed during run")
        probe_after = {
            "baseline": full_tree_fingerprint(fixture["reader_base"]),
            "candidate": full_tree_fingerprint(fixture["reader_cand"]),
            "source": full_tree_fingerprint(fixture["index_dir"]),
            "repo": full_tree_fingerprint(fixture["repo"]),
        }
        probe_immutable = all(
            _fingerprint_digest(probe_before[name]) == _fingerprint_digest(probe_after[name])
            for name in ("baseline", "candidate", "source", "repo")
        )
        if not probe_immutable:
            fail("artifact_identity_changed", "synthetic probe phase changed reader/source/repo identity")
        final_readers_immutable = {
            "baseline": _fingerprint_digest(immutable_tree_fingerprint(fixture["reader_base"])),
            "candidate": _fingerprint_digest(immutable_tree_fingerprint(fixture["reader_cand"])),
        }
        final_readers_strict = probe_after
        readers_operational_only = all(
            _operational_diff_only(fixture["readers_strict_before"][side], final_readers_strict[side])
            and _no_wal_or_current_changed(fixture["readers_strict_before"][side], final_readers_strict[side])
            for side in ("baseline", "candidate")
        )
        readers_match_source_a = all(
            final_readers_immutable[side] == fixture["snapshot_a_immutable"]
            for side in ("baseline", "candidate")
        )
        source_unchanged = _fingerprint_digest(probe_after["source"]) == _fingerprint_digest(
            fixture["source_strict_before"]
        )
        repo_unchanged = _fingerprint_digest(probe_after["repo"]) == _fingerprint_digest(
            fixture["repo_before"]
        )
        git_index_path = fixture["repo"] / ".git" / "index"
        git_index_after = (
            B164.sha256_file(git_index_path) if git_index_path.is_file() else None
        )
        git_index_unchanged = (
            fixture["git_index_after_dirty"] == git_index_after
            and git_index_after is not None
        )
        artifact_identity_unchanged = bool(
            source_unchanged
            and repo_unchanged
            and git_index_unchanged
            and readers_match_source_a
            and readers_operational_only
        )
        if not artifact_identity_unchanged:
            fail("artifact_identity_changed", "synthetic final artifact identity check failed")
        try:
            current_b = (fixture["index_dir"] / "CURRENT").read_text(encoding="utf-8").strip()
            current_base = (fixture["reader_base"] / "CURRENT").read_text(encoding="utf-8").strip()
            current_cand = (fixture["reader_cand"] / "CURRENT").read_text(encoding="utf-8").strip()
            current_fb = (fixture["fixture_b_copy"] / "CURRENT").read_text(encoding="utf-8").strip()
        except OSError:
            fail("artifact_invalid", "synthetic CURRENT missing at final check")
        current_pin_unchanged = bool(
            current_b == pin_b and current_base == pin_a and current_cand == pin_a and current_fb == pin_b
        )
        old_generation_readable = bool(
            (fixture["index_dir"] / "generations" / pin_a / "manifest.json").is_file()
            and (fixture["fixture_b_copy"] / "generations" / pin_a / "manifest.json").is_file()
        )
        if not current_pin_unchanged or not old_generation_readable:
            fail("artifact_identity_changed", "synthetic CURRENT or old generation A changed")

        workload = _workload_public(
            "public_synthetic_git_ab",
            http_timeout_s=http_timeout_s,
            phase_timeout_s=phase_timeout_s,
        )
        baseline_info = _identity_public(baseline_xref, baseline_probe, "baseline", False)
        candidate_info = _identity_public(candidate_xref, candidate_probe, "candidate", False)
        post_limit_semantics_ok = bool(
            all(
                e["complete"] is False
                and e["truncated"] is True
                and e["outcome"] == "partial"
                for e in http_events
                if e["class"] == "search_unique" and e["slot"] == 1
            )
            and all(
                e["outcome"]["complete"] is False
                and e["outcome"]["truncated"] is True
                and e["outcome"]["degraded"] is False
                for e in probe_events
                if e["class"] == "search_unique" and e["slot"] == 1
            )
        )
        if not post_limit_semantics_ok:
            fail("fixture_failed", "synthetic post-limit semantics control failed")
        fixture_public = {
            "synthetic_public": True,
            "files": int(fixture["info"]["files"]),
            "bytes": int(fixture["info"]["bytes"]),
            "non_ascii_files": int(fixture["info"]["non_ascii_files"]),
            "seed": DEFAULT_SEED,
            "non_ascii_ratio": DEFAULT_NON_ASCII_RATIO,
            "manifest_sha256": fixture["manifest_sha256"],
            "git_generations": 2,
            "generations_distinct": bool(pin_a != pin_b),
            "cross_generation_content_differs": bool(cross_generation_content_differs),
            "wrong_pin_cross_generation_409": bool(wrong_pin_cross_generation_409),
            "dirty_c_present": bool(fixture["dirty_c_present"]),
            "dirty_c_invisible": bool(dirty_http_ok and dirty_probe_ok),
            "old_generation_readable": bool(old_generation_readable),
            "current_pin_unchanged": bool(current_pin_unchanged),
            "original_repo_unchanged": bool(repo_unchanged),
            "git_index_unchanged": bool(git_index_unchanged),
            "index_tree_unchanged": bool(source_unchanged),
            "reader_operational_sidecars_only": bool(readers_operational_only),
            "no_wal_or_current_changed": bool(
                all(
                    _no_wal_or_current_changed(
                        fixture["readers_strict_before"][side], final_readers_strict[side]
                    )
                    for side in ("baseline", "candidate")
                )
            ),
            "post_limit_semantics_ok": bool(post_limit_semantics_ok),
        }
        controls = _compute_controls(
            binary_identity_ok=_binary_identity_ok(
                baseline_info, candidate_info, "public_synthetic_git_ab"
            ),
            binary_probe_identity_bound=True,
            probe_schema_expected_ok=True,
            normal_instrumented_parity_ok=all(
                e["normal_instrumented_parity_ok"] is True for e in probe_events
            ),
            oracle_all_ok=all(e["oracle_ok"] is True for e in http_events)
            and all(e["oracle_ok"] is True for e in probe_events),
            result_parity_ok=all(e["parity_ok"] is True for e in http_events)
            and all(e["parity_ok"] is True for e in probe_events),
            schedule_interleaved_ok=True,
            all_events_bounded=_events_bounded(http_events, probe_events, workload),
            phase_sum_within_tolerance_ok=_phase_sums_within_tolerance(probe_events),
            wrong_pin_rejected=bool(
                http_wrong_ok and probe_wrong_ok and wrong_pin_cross_generation_409
            ),
            probe_immutable_read_only=bool(probe_immutable),
            artifact_identity_unchanged=bool(artifact_identity_unchanged),
            reader_matches_source_artifact=bool(readers_match_source_a),
            line_table_work_verified=_line_table_work_verified(probe_events),
            redaction_self_check_ok=True,
        )
        report = _build_report(
            fixture_kind="public_synthetic_git_ab",
            baseline_info=baseline_info,
            candidate_info=candidate_info,
            workload=workload,
            http_events=http_events,
            probe_events=probe_events,
            controls=controls,
            tool_sha256=tool_sha,
            extra={"fixture": fixture_public},
        )
        forbidden: set[str] = {
            pin_a,
            pin_b,
            wrong_pin,
            "DIRTY177MARKER",
            "FUTURE177MARKER",
            "GENB177MARKER",
            "GENBONLY177MARKER",
            "ZQX166UNIQUEMARKER",
            "zqx166uniquemarker",
            "no_such_177token",
            "127.0.0.1",
            "http://",
            "https://",
            "fixture generation B",
            fixture["commit_b"],
        }
        for q in queries:
            forbidden.add(q["query"])
            forbidden.add(q["alias"])
            if "spec" in q:
                forbidden.add(q["spec"]["category"])
                forbidden.add(q["spec"]["text"])
        extra_paths = [
            fixture["repo"],
            fixture["index_dir"],
            fixture["reader_base"],
            fixture["reader_cand"],
            fixture["fixture_b_copy"],
            work,
            baseline_xref["path"],
            candidate_xref["path"],
            baseline_probe["path"],
            candidate_probe["path"],
            *logs.values(),
        ]
        if args.private_out:
            extra_paths.append(Path(args.private_out).resolve())
        for item in extra_paths:
            text = str(item)
            if len(text) >= 4:
                forbidden.add(text)
        forbidden = {marker for marker in forbidden if isinstance(marker, str) and len(marker) >= 4}
        redaction = _redaction_check(report, forbidden)
        report["redaction"] = redaction
        report["controls"]["redaction_self_check_ok"] = True
        controls["redaction_self_check_ok"] = True
        report["verdict"] = build_verdict(
            fixture_kind="public_synthetic_git_ab",
            baseline=baseline_info,
            candidate=candidate_info,
            http_summary=report["http"]["summary"],
            probe_summary=report["probe"]["summary"],
            http_events=http_events,
            probe_events=probe_events,
            controls=report["controls"],
            redaction_ok=True,
        )
        report["status"] = "passed" if report["verdict"]["measurement_valid"] else "failed"
        validate_public_report(report, require_passed=True)
        private_evidence = {
            "schema": PRIVATE_SCHEMA,
            "fixture_kind": "public_synthetic_git_ab",
            "tool": TOOL,
            "tool_sha256": tool_sha,
            "pin": pin_a,
            "pin_b": pin_b,
            "wrong_pin": wrong_pin,
            "workload_selection": {
                "classes": sorted(SELECTED_CLASSES),
                "counts": dict(CLASS_COUNTS),
                "query_order": [{"class": cls, "slot": slot} for cls, slot in QUERY_ORDER],
            },
            "queries": [
                {
                    "class": q["class"],
                    "slot": q["slot"],
                    "query": q["query"],
                    "limit": q["limit"],
                    "spec": q["spec"],
                    "oracle": B166.build_oracle(q["spec"], blobs),
                }
                for q in queries
            ],
            "fixture": {
                **fixture_public,
                "repo_path": str(fixture["repo"]),
                "index_path": str(fixture["index_dir"]),
                "reader_baseline_path": str(fixture["reader_base"]),
                "reader_candidate_path": str(fixture["reader_cand"]),
                "fixture_b_copy_path": str(fixture["fixture_b_copy"]),
                "commit_b": fixture["commit_b"],
            },
            "binary_identities": {
                "baseline": {
                    "path": str(baseline_xref["path"]),
                    "sha256": baseline_xref["sha256"],
                    "build_info": baseline_xref["build_info"],
                },
                "candidate": {
                    "path": str(candidate_xref["path"]),
                    "sha256": candidate_xref["sha256"],
                    "build_info": candidate_xref["build_info"],
                },
            },
            "probe_identities": {
                "baseline": {
                    "path": str(baseline_probe["path"]),
                    "sha256": baseline_probe["sha256"],
                },
                "candidate": {
                    "path": str(candidate_probe["path"]),
                    "sha256": candidate_probe["sha256"],
                },
            },
            "reader_layout": fixture["reader_layout"],
            "warmup_discarded_events": warmup_count,
            "wrong_pin_control": {
                "http": controls_wrong,
                "probe_rejected": bool(probe_wrong_ok),
                "cross_generation_409": bool(wrong_pin_cross_generation_409),
            },
            "http": {
                "private_events": http_private["events"],
                "events": http_private["events"],
            },
            "probe": {
                "invocations": probe_private["invocations"],
                "events": probe_private["events"],
            },
        }
        write_json_new(out_path, report)
        if private_path is not None:
            write_json_new(private_path, private_evidence, private=True)
        return report, private_evidence
    finally:
        for proc in (baseline_proc, candidate_proc, fixture_b_proc):
            B164.stop_server(proc)
        shutil.rmtree(work, ignore_errors=True)


def _run_authorized(args: argparse.Namespace, tool_sha: str) -> tuple[dict[str, Any], dict[str, Any]]:
    required = (
        "baseline_binary",
        "candidate_binary",
        "baseline_probe",
        "candidate_probe",
        "baseline_provenance",
        "candidate_provenance",
        "baseline_index",
        "candidate_index",
        "identity_index",
        "root",
        "snapshot",
        "config",
        "reference_report",
    )
    for attr in required:
        if not getattr(args, attr, ""):
            fail("config_invalid", f"authorized mode requires --{attr.replace('_', '-')}")
    config_path = Path(args.config)
    if not config_path.is_file():
        fail("config_invalid", "private workload config file missing")
    try:
        config = json.loads(config_path.read_text(encoding="utf-8"))
    except Exception:
        fail("config_invalid", "private workload config is not valid JSON")
    snapshot = str(args.snapshot)
    queries, config = parse_authorized_queries(config, snapshot)
    reference_counts = load_reference_169_counts(args.reference_report)
    probe_reference_counts = load_reference_171_counts(
        args.probe_reference_report or None
    )

    source = Path(args.identity_index)
    base_copy = Path(args.baseline_index)
    cand_copy = Path(args.candidate_index)
    root = Path(args.root)
    for name, path in (
        ("identity", source),
        ("baseline", base_copy),
        ("candidate", cand_copy),
        ("root", root),
    ):
        if not path.is_dir() or path.is_symlink():
            fail("artifact_invalid", f"{name} path missing or not a real directory")
    repo_root = _repo_root_if_present()
    protected_roots = [source, base_copy, cand_copy, root]
    if repo_root is not None:
        protected_roots.append(repo_root)
    out_path = output_guard(args.out, protected_roots)
    private_path = output_guard(args.private_out, protected_roots) if args.private_out else None
    if private_path is not None and private_path.resolve() == out_path.resolve():
        fail("output_exists", "public and private output paths must differ")
    work_dir, created_work = ensure_private_work_dir(args.work_dir, protected_roots)
    _reject_path_inside_roots(out_path, [work_dir], "public output")
    _reject_path_inside_roots(private_path, [work_dir], "private evidence")
    baseline_log = None
    candidate_log = None
    baseline_proc = candidate_proc = None
    try:
        baseline_xref = read_xref_identity(
            args.baseline_binary,
            "baseline",
            "authorized_existing_fixed_snapshot",
            args.expect_baseline_sha256,
            BASELINE_COMMIT,
        )
        candidate_xref = read_xref_identity(
            args.candidate_binary,
            "candidate",
            "authorized_existing_fixed_snapshot",
            args.expect_candidate_sha256,
            CANDIDATE_COMMIT,
        )
        baseline_probe = read_probe_identity(
            args.baseline_probe,
            "baseline",
            "authorized_existing_fixed_snapshot",
            args.expect_baseline_probe_sha256,
            BASELINE_COMMIT,
        )
        candidate_probe = read_probe_identity(
            args.candidate_probe,
            "candidate",
            "authorized_existing_fixed_snapshot",
            args.expect_candidate_probe_sha256,
            CANDIDATE_COMMIT,
        )
        baseline_prov = bind_authorized_provenance(
            args.baseline_provenance,
            "baseline",
            BASELINE_COMMIT,
            baseline_xref,
            baseline_probe,
            getattr(args, "baseline_probe_provenance", ""),
        )
        candidate_prov = bind_authorized_provenance(
            args.candidate_provenance,
            "candidate",
            CANDIDATE_COMMIT,
            candidate_xref,
            candidate_probe,
            getattr(args, "candidate_probe_provenance", ""),
        )
        try:
            current_pin = (source / "CURRENT").read_text(encoding="utf-8").strip()
        except OSError:
            fail("artifact_invalid", "identity CURRENT missing")
        if current_pin != snapshot:
            fail("artifact_pin_mismatch", "identity CURRENT differs from explicit fixed pin")
        for side, path in (("baseline", base_copy), ("candidate", cand_copy)):
            try:
                reader_pin = (path / "CURRENT").read_text(encoding="utf-8").strip()
            except OSError:
                fail("artifact_invalid", f"{side} index CURRENT missing")
            if reader_pin != snapshot:
                fail("artifact_pin_mismatch", f"{side} index CURRENT differs from explicit fixed pin")
        reader_layout = B169._validate_reader_layout(
            source, {"baseline": base_copy, "candidate": cand_copy}
        )
        manifest_identity = B169._manifest_identity(source, snapshot)
        if manifest_identity["mounts"] != len(config["mount_aliases"]):
            fail(
                "artifact_aggregate_mismatch",
                "manifest mount count differs from frozen workload mount aliases",
            )
        if {
            k: manifest_identity[k] for k in ("files", "symbols", "refs")
        } != AUTHORIZED_SNAPSHOT_FIXED_SCALE or manifest_identity["mounts"] != int(
            AUTHORIZED_SNAPSHOT_AGGREGATE["mounts"]
        ):
            fail(
                "artifact_aggregate_mismatch",
                "manifest scale/mounts differ from fixed public aggregate",
            )
        snapshot_aggregate = dict(manifest_identity)
        source_before = B169._validate_artifact_before(
            source, {"baseline": base_copy, "candidate": cand_copy}
        )
        B169._check_resources_preflight(base_copy, config)
        source_strict_before = full_tree_fingerprint(source)
        copies_strict_before = {
            "baseline": full_tree_fingerprint(base_copy),
            "candidate": full_tree_fingerprint(cand_copy),
        }
        source_immutable_before = _fingerprint_digest(immutable_tree_fingerprint(source))
        copies_immutable_before = {
            "baseline": _fingerprint_digest(immutable_tree_fingerprint(base_copy)),
            "candidate": _fingerprint_digest(immutable_tree_fingerprint(cand_copy)),
        }
        if (
            copies_immutable_before["baseline"] != source_immutable_before
            or copies_immutable_before["candidate"] != source_immutable_before
        ):
            fail("reader_artifact_mismatch", "reader copy immutable tree differs from source artifact")
        baseline_log = B169._server_log_path(work_dir, "baseline")
        candidate_log = B169._server_log_path(work_dir, "candidate")
        baseline_proc, port_base, _ = B169._start_server_private(
            str(baseline_xref["path"]),
            base_copy,
            root,
            snapshot,
            timeout=30,
            log_path=baseline_log,
        )
        candidate_proc, port_cand, _ = B169._start_server_private(
            str(candidate_xref["path"]),
            cand_copy,
            root,
            snapshot,
            timeout=30,
            log_path=candidate_log,
        )
        stats_by_side: dict[str, dict[str, int]] = {}
        for side, port, xinfo in (
            ("baseline", port_base, baseline_xref),
            ("candidate", port_cand, candidate_xref),
        ):
            stats = B169.http_json_request(port, "/api/v1/stats", {}, timeout=30.0)
            if stats["status"] != 200:
                fail("stats_identity_mismatch", f"{side} reader stats request failed")
            stats_by_side[side] = B169._stats_identity_aggregate(
                stats["payload"],
                snapshot,
                {
                    "code_commit": xinfo["build_info"]["commit"],
                    "version": xinfo["build_info"]["version"],
                },
                side,
                manifest_identity,
            )
        if stats_by_side["baseline"] != stats_by_side["candidate"]:
            fail("artifact_aggregate_mismatch", "baseline/candidate reader scale aggregates differ")
        snapshot_aggregate = dict(stats_by_side["baseline"])
        q0 = queries[0]
        http_wrong = {
            "baseline": B169._wrong_pin_control(
                port_base, q0, config["wrong_pin"], float(config["http_timeout_s"])
            ),
            "candidate": B169._wrong_pin_control(
                port_cand, q0, config["wrong_pin"], float(config["http_timeout_s"])
            ),
        }
        http_wrong_ok = all(
            v["typed_409"]
            and v["no_fallback_success"]
            and v["error_class_is_http_error"]
            and v["partial_is_none"]
            for v in http_wrong.values()
        )

        def http_judge_factory(side: str):
            def judge(q: dict[str, Any], payload: Any, outcome: str) -> bool:
                return judge_http_authorized(
                    q,
                    payload,
                    outcome,
                    pin=snapshot,
                    side=side,
                    reference_counts=reference_counts,
                    snapshot_aggregate=snapshot_aggregate,
                )

            return judge

        http_events, http_private, warmup_count = run_http_measurement(
            {"baseline": port_base, "candidate": port_cand},
            snapshot,
            queries,
            http_timeout_s=float(config["http_timeout_s"]),
            phase_timeout_s=float(config["phase_timeout_s"]),
            judge_factory=http_judge_factory,
        )
        B164.stop_server(baseline_proc)
        baseline_proc = None
        B164.stop_server(candidate_proc)
        candidate_proc = None
        source_after_http = full_tree_fingerprint(source)
        copies_strict_after_http = {
            "baseline": full_tree_fingerprint(base_copy),
            "candidate": full_tree_fingerprint(cand_copy),
        }
        http_identity_ok = bool(
            _fingerprint_digest(source_after_http) == _fingerprint_digest(source_strict_before)
            and all(
                _operational_diff_only(copies_strict_before[side], copies_strict_after_http[side])
                and _no_wal_or_current_changed(copies_strict_before[side], copies_strict_after_http[side])
                for side in ("baseline", "candidate")
            )
        )
        if not http_identity_ok:
            fail("artifact_identity_changed", "source artifact or reader copy identity changed during HTTP measurement")
        probe_phase_before = {
            "source": full_tree_fingerprint(source),
            "baseline": full_tree_fingerprint(base_copy),
            "candidate": full_tree_fingerprint(cand_copy),
        }
        probes = {"baseline": baseline_probe, "candidate": candidate_probe}
        indexes = {"baseline": base_copy, "candidate": cand_copy}
        expected_tools: dict[str, dict[str, Any] | None] = {
            "baseline": dict(baseline_xref["build_info"]),
            "candidate": dict(candidate_xref["build_info"]),
        }

        def probe_judge_factory(side: str):
            def judge(q: dict[str, Any], observation: dict[str, Any], payload: dict[str, Any]) -> bool:
                if not B171._authorized_oracle_check(
                    q,
                    observation,
                    payload,
                    side=side,
                    reference_counts=reference_counts,
                    snapshot_aggregate=snapshot_aggregate,
                ):
                    return False
                probe_ref = probe_reference_counts[(q["class"], int(q["slot"]))]
                return (
                    payload.get("counts") == probe_ref["counts"]
                    and payload.get("outcome") == probe_ref["outcome"]
                )

            return judge

        probe_events, probe_private = run_probe_measurement(
            probes,
            indexes,
            snapshot,
            queries,
            expected_tools,
            judge_factory=probe_judge_factory,
        )
        probe_wrong_ok = bool(
            run_probe_expect_wrong_pin_failure(
                baseline_probe["path"],
                "baseline",
                base_copy,
                str(config["wrong_pin"]),
                q0["query"],
                int(q0["limit"]),
            )
            and run_probe_expect_wrong_pin_failure(
                candidate_probe["path"],
                "candidate",
                cand_copy,
                str(config["wrong_pin"]),
                q0["query"],
                int(q0["limit"]),
            )
        )
        for side, proberef in probes.items():
            if B164.sha256_file(proberef["path"]) != proberef["sha256"]:
                fail("binary_identity_mismatch", f"{side} probe binary changed during run")
        if B164.sha256_file(baseline_xref["path"]) != baseline_xref["sha256"] or B164.sha256_file(
            candidate_xref["path"]
        ) != candidate_xref["sha256"]:
            fail("binary_identity_mismatch", "xref binary changed during run")
        probe_phase_after = {
            "source": full_tree_fingerprint(source),
            "baseline": full_tree_fingerprint(base_copy),
            "candidate": full_tree_fingerprint(cand_copy),
        }
        probe_immutable = all(
            _fingerprint_digest(probe_phase_before[name])
            == _fingerprint_digest(probe_phase_after[name])
            for name in ("source", "baseline", "candidate")
        )
        if not probe_immutable:
            fail("artifact_identity_changed", "probe phase changed source artifact or reader copy identity")
        final_immutable = {
            "source": _fingerprint_digest(immutable_tree_fingerprint(source)),
            "baseline": _fingerprint_digest(immutable_tree_fingerprint(base_copy)),
            "candidate": _fingerprint_digest(immutable_tree_fingerprint(cand_copy)),
        }
        final_strict = {
            "source": full_tree_fingerprint(source),
            "baseline": full_tree_fingerprint(base_copy),
            "candidate": full_tree_fingerprint(cand_copy),
        }
        source_strict_unchanged = (
            _fingerprint_digest(final_strict["source"])
            == _fingerprint_digest(source_strict_before)
        )
        readers_operational_only = all(
            _operational_diff_only(copies_strict_before[side], final_strict[side])
            and _no_wal_or_current_changed(copies_strict_before[side], final_strict[side])
            for side in ("baseline", "candidate")
        )
        copies_immutable_ok = all(
            final_immutable[side] == source_immutable_before
            and copies_immutable_before[side] == source_immutable_before
            for side in ("baseline", "candidate")
        )
        after = B169._validate_artifact_after(
            source, {"baseline": base_copy, "candidate": cand_copy}, source_before
        )
        if not (
            source_strict_unchanged
            and readers_operational_only
            and copies_immutable_ok
            and after["artifact_identity_unchanged"]
            and after["reader_matches_source_artifact"]
        ):
            fail("artifact_identity_changed", "source artifact or reader copy identity changed during run")
        artifact_identity_unchanged = bool(
            source_strict_unchanged
            and copies_immutable_ok
            and after["artifact_identity_unchanged"]
            and after["reader_matches_source_artifact"]
            and readers_operational_only
        )
        workload = _workload_public(
            "authorized_existing_fixed_snapshot",
            http_timeout_s=float(config["http_timeout_s"]),
            phase_timeout_s=float(config["phase_timeout_s"]),
        )
        baseline_info = _identity_public(baseline_xref, baseline_probe, "baseline", True)
        candidate_info = _identity_public(candidate_xref, candidate_probe, "candidate", True)
        artifact_public = {
            "reused_existing_immutable_artifact": True,
            "index_rebuilt": False,
            "capture_performed": False,
            "read_only_reader_started": True,
            "probe_immutable_read_only": bool(probe_immutable),
            "reader_used_temporary_copy": bool(reader_layout["reader_copies_realpath_distinct"]),
            "reader_copies_independent": bool(reader_layout["reader_copies_independent"]),
            "reader_copies_realpath_distinct": bool(reader_layout["reader_copies_realpath_distinct"]),
            "reader_no_shared_hardlinks": bool(reader_layout["reader_no_shared_hardlinks"]),
            "reader_matches_source_artifact": bool(
                copies_immutable_ok and after["reader_matches_source_artifact"]
            ),
            "artifact_identity_unchanged": bool(artifact_identity_unchanged),
            "full_tree_fingerprint_unchanged": bool(
                source_strict_unchanged and copies_immutable_ok
            ),
            "no_wal_or_current_changed": bool(
                all(
                    _no_wal_or_current_changed(copies_strict_before[side], final_strict[side])
                    for side in ("baseline", "candidate")
                )
            ),
            "reader_operational_sidecars_only": bool(readers_operational_only),
            "stats_identity_bound": True,
            "manifest_mounts_verified": True,
            "reference_report_validated": True,
            "reference_counts_matched": True,
        }
        controls = _compute_controls(
            binary_identity_ok=_binary_identity_ok(
                baseline_info, candidate_info, "authorized_existing_fixed_snapshot"
            ),
            binary_probe_identity_bound=True,
            probe_schema_expected_ok=True,
            normal_instrumented_parity_ok=all(
                e["normal_instrumented_parity_ok"] is True for e in probe_events
            ),
            oracle_all_ok=all(e["oracle_ok"] is True for e in http_events)
            and all(e["oracle_ok"] is True for e in probe_events),
            result_parity_ok=all(e["parity_ok"] is True for e in http_events)
            and all(e["parity_ok"] is True for e in probe_events),
            schedule_interleaved_ok=True,
            all_events_bounded=_events_bounded(http_events, probe_events, workload),
            phase_sum_within_tolerance_ok=_phase_sums_within_tolerance(probe_events),
            wrong_pin_rejected=bool(http_wrong_ok and probe_wrong_ok),
            probe_immutable_read_only=bool(probe_immutable),
            artifact_identity_unchanged=bool(artifact_identity_unchanged),
            reader_matches_source_artifact=bool(
                copies_immutable_ok and after["reader_matches_source_artifact"]
            ),
            line_table_work_verified=_line_table_work_verified(probe_events),
            redaction_self_check_ok=True,
        )
        report = _build_report(
            fixture_kind="authorized_existing_fixed_snapshot",
            baseline_info=baseline_info,
            candidate_info=candidate_info,
            workload=workload,
            http_events=http_events,
            probe_events=probe_events,
            controls=controls,
            tool_sha256=tool_sha,
            extra={"artifact": artifact_public, "snapshot_aggregate": snapshot_aggregate},
        )
        forbidden_config = {
            key: value for key, value in config.items() if key not in ("light_queries", "heavy_query")
        }
        forbidden_config["light_queries"] = [
            query
            for query in config.get("light_queries", [])
            if isinstance(query, dict) and query.get("opcode") in SELECTED_CLASSES
        ]
        extras = [
            snapshot,
            str(config.get("wrong_pin", "")),
            str(source),
            str(base_copy),
            str(cand_copy),
            str(root),
            str(config_path),
            str(args.reference_report),
            str(baseline_xref["path"]),
            str(candidate_xref["path"]),
            str(baseline_probe["path"]),
            str(candidate_probe["path"]),
            str(Path(args.baseline_provenance).resolve()),
            str(Path(args.candidate_provenance).resolve()),
            str(work_dir),
            str(baseline_log),
            str(candidate_log),
        ]
        if getattr(args, "baseline_probe_provenance", ""):
            extras.append(str(Path(args.baseline_probe_provenance).resolve()))
        if getattr(args, "candidate_probe_provenance", ""):
            extras.append(str(Path(args.candidate_probe_provenance).resolve()))
        if args.private_out:
            extras.append(str(Path(args.private_out).resolve()))
        forbidden = B169._collect_extra_forbidden(forbidden_config, extras)
        redaction = _redaction_check(report, forbidden)
        report["redaction"] = redaction
        report["controls"]["redaction_self_check_ok"] = True
        controls["redaction_self_check_ok"] = True
        report["verdict"] = build_verdict(
            fixture_kind="authorized_existing_fixed_snapshot",
            baseline=baseline_info,
            candidate=candidate_info,
            http_summary=report["http"]["summary"],
            probe_summary=report["probe"]["summary"],
            http_events=http_events,
            probe_events=probe_events,
            controls=report["controls"],
            redaction_ok=True,
        )
        report["status"] = "passed" if report["verdict"]["measurement_valid"] else "failed"
        validate_authorized_public_report(
            report,
            args.reference_report,
            args.probe_reference_report or None,
        )
        private_evidence = {
            "schema": PRIVATE_SCHEMA,
            "fixture_kind": "authorized_existing_fixed_snapshot",
            "tool": TOOL,
            "tool_sha256": tool_sha,
            "pin": snapshot,
            "wrong_pin": config.get("wrong_pin"),
            "workload_selection": {
                "classes": sorted(SELECTED_CLASSES),
                "counts": dict(CLASS_COUNTS),
                "query_order": [{"class": cls, "slot": slot} for cls, slot in QUERY_ORDER],
            },
            "frozen_workload_config": config,
            "queries": [
                {
                    "class": q["class"],
                    "slot": q["slot"],
                    "query": q["query"],
                    "limit": q["limit"],
                    "alias": q.get("alias"),
                    "oracle": q["oracle"],
                }
                for q in queries
            ],
            "oracles": {f"{q['class']}:{q['slot']}": q["oracle"] for q in queries},
            "reference_counts": {
                f"{side}:{cls}:{slot}": ref
                for (side, cls, slot), ref in reference_counts.items()
            },
            "binary_identities": {
                "baseline": {
                    "path": str(baseline_xref["path"]),
                    "sha256": baseline_xref["sha256"],
                    "build_info": baseline_xref["build_info"],
                    "static_elf": baseline_xref["static_elf"],
                    "musl_release": baseline_xref["musl_release"],
                    "provenance": baseline_prov,
                },
                "candidate": {
                    "path": str(candidate_xref["path"]),
                    "sha256": candidate_xref["sha256"],
                    "build_info": candidate_xref["build_info"],
                    "static_elf": candidate_xref["static_elf"],
                    "musl_release": candidate_xref["musl_release"],
                    "provenance": candidate_prov,
                },
            },
            "probe_identities": {
                "baseline": {
                    "path": str(baseline_probe["path"]),
                    "sha256": baseline_probe["sha256"],
                    "static_elf": baseline_probe["static_elf"],
                    "musl_release": baseline_probe["musl_release"],
                },
                "candidate": {
                    "path": str(candidate_probe["path"]),
                    "sha256": candidate_probe["sha256"],
                    "static_elf": candidate_probe["static_elf"],
                    "musl_release": candidate_probe["musl_release"],
                },
            },
            "manifest_identity": manifest_identity,
            "reader_layout": reader_layout,
            "source_copies_fingerprint_digests": {
                "source": B164.canonical_digest(source_before["source"]),
                "baseline": B164.canonical_digest(source_before["copies"]["baseline"]),
                "candidate": B164.canonical_digest(source_before["copies"]["candidate"]),
            },
            "strict_fingerprint_digests": {
                "source_before": _fingerprint_digest(source_strict_before),
                "baseline_before": _fingerprint_digest(copies_strict_before["baseline"]),
                "candidate_before": _fingerprint_digest(copies_strict_before["candidate"]),
                "source_final": _fingerprint_digest(final_strict["source"]),
                "baseline_final": _fingerprint_digest(final_strict["baseline"]),
                "candidate_final": _fingerprint_digest(final_strict["candidate"]),
                "source_immutable": source_immutable_before,
                "baseline_immutable_final": final_immutable["baseline"],
                "candidate_immutable_final": final_immutable["candidate"],
            },
            "artifact_identity_after": after,
            "wrong_pin_controls": http_wrong,
            "probe_wrong_pin_rejected": bool(probe_wrong_ok),
            "warmup_discarded_events": warmup_count,
            "http": {
                "private_events": http_private["events"],
                "events": http_private["events"],
            },
            "probe": {
                "invocations": probe_private["invocations"],
                "events": probe_private["events"],
            },
        }
        write_json_new(out_path, report)
        if private_path is not None:
            write_json_new(private_path, private_evidence, private=True)
        return report, private_evidence
    finally:
        B164.stop_server(baseline_proc)
        B164.stop_server(candidate_proc)
        if created_work:
            shutil.rmtree(work_dir, ignore_errors=True)


# ---------------------------------------------------------------------------
# Strict offline public verifier.
# ---------------------------------------------------------------------------


def _verify_fail(code: str, message: str) -> None:
    raise BenchError(code, message)


def _req(cond: Any, code: str, message: str) -> None:
    if not cond:
        _verify_fail(code, message)


def _exact_keys(obj: Any, keys: set[str], context: str) -> None:
    if not isinstance(obj, dict):
        _verify_fail("report_schema_invalid", f"{context} must be an object")
    actual = set(obj.keys())
    if actual != keys:
        code = "report_allowlist_violation" if actual - keys else "report_schema_invalid"
        _verify_fail(code, f"{context} keys mismatch")


def _hex64_verify(value: Any, context: str) -> None:
    _req(
        isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) is not None,
        "report_schema_invalid",
        f"{context} must be lowercase hex64",
    )


def _hex40_verify(value: Any, context: str) -> None:
    _req(
        isinstance(value, str) and re.fullmatch(r"[0-9a-f]{40}", value) is not None,
        "report_schema_invalid",
        f"{context} must be lowercase hex40",
    )


def _nonneg_int_verify(
    value: Any, context: str, *, maximum: int | None = None, allow_negative: bool = False
) -> int:
    if allow_negative:
        ok = _is_int(value) and (maximum is None or value <= maximum)
    else:
        ok = _is_int(value) and value >= 0 and (maximum is None or value <= maximum)
    _req(ok, "report_schema_invalid", f"{context} must be an integer in range")
    return int(value)


def _check_forbidden_public_keys(value: Any, context: str = "report") -> None:
    if isinstance(value, dict):
        for key, child in value.items():
            if not isinstance(key, str):
                _verify_fail("report_schema_invalid", f"{context} non-string key")
            if key in FORBIDDEN_PUBLIC_KEYS:
                _verify_fail("report_allowlist_violation", f"{context} forbidden key present")
            _check_forbidden_public_keys(child, f"{context}.{key}")
    elif isinstance(value, list):
        for idx, child in enumerate(value):
            _check_forbidden_public_keys(child, f"{context}[{idx}]")


def _check_identity(identity: Any, side: str, fixture_kind: str) -> None:
    _exact_keys(identity, BINARY_KEYS, side)
    _hex40_verify(identity["code_commit"], f"{side}.code_commit")
    _req(
        isinstance(identity["version"], str)
        and re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.-]+)?", identity["version"])
        is not None,
        "report_schema_invalid",
        f"{side}.version invalid",
    )
    _req(
        _is_int(identity["index_format"]) and identity["index_format"] == AUTHORIZED_INDEX_FORMAT,
        "report_consistency_violation",
        f"{side}.index_format must be 22",
    )
    _req(identity["dirty"] == "false", "report_consistency_violation", f"{side}.dirty must be 'false'")
    _hex64_verify(identity["binary_sha256"], f"{side}.binary_sha256")
    _hex64_verify(identity["probe_binary_sha256"], f"{side}.probe_binary_sha256")
    for flag in (
        "static_elf",
        "musl_release",
        "probe_static_elf",
        "probe_musl_release",
        "provenance_verified",
    ):
        _req(isinstance(identity[flag], bool), "report_schema_invalid", f"{side}.{flag} must be bool")
    if identity["musl_release"]:
        _req(identity["static_elf"] is True, "report_consistency_violation", f"{side} musl_release requires static_elf")
    if identity["probe_musl_release"]:
        _req(identity["probe_static_elf"] is True, "report_consistency_violation", f"{side} probe_musl_release requires probe_static_elf")
    expected_schema, expected_version, _kind = PROBE_SCHEMAS[side]
    _req(
        identity["probe_schema"] == expected_schema
        and identity["probe_schema_version"] == expected_version,
        "report_consistency_violation",
        f"{side}.probe_schema/version mismatch",
    )
    if fixture_kind == "authorized_existing_fixed_snapshot":
        expected_commit = BASELINE_COMMIT if side == "baseline" else CANDIDATE_COMMIT
        _req(identity["code_commit"] == expected_commit, "report_consistency_violation", f"authorized {side} commit mismatch")
        _req(identity["version"] == AUTHORIZED_VERSION, "report_consistency_violation", f"authorized {side} version mismatch")
        _req(
            identity["static_elf"] is True
            and identity["musl_release"] is True
            and identity["probe_static_elf"] is True
            and identity["probe_musl_release"] is True
            and identity["provenance_verified"] is True,
            "report_consistency_violation",
            f"authorized {side} requires verified static ELF/musl binary+probe identity and provenance",
        )
    else:
        _req(
            identity["provenance_verified"] is False,
            "report_consistency_violation",
            "synthetic identity provenance_verified must be false",
        )


def _check_http_summary_shape(summary: Any) -> None:
    _exact_keys(summary, HTTP_SUMMARY_KEYS, "http.summary")
    for side in ("baseline", "candidate"):
        _exact_keys(summary[side], set(SELECTED_CLASSES), f"http.summary.{side}")
        for cls in SELECTED_CLASSES:
            obj = summary[side][cls]
            _exact_keys(obj, HTTP_SIDE_CLASS_KEYS, f"http.summary.{side}.{cls}")
            _exact_keys(obj["wall_ns"], NS_STATS_KEYS, f"http.summary.{side}.{cls}.wall_ns")
            _exact_keys(obj["outcomes"], set(OUTCOMES), f"http.summary.{side}.{cls}.outcomes")
            _exact_keys(obj["error_classes"], set(ERROR_CLASSES), f"http.summary.{side}.{cls}.error_classes")
            for key in ("complete_counts", "truncated_counts"):
                _exact_keys(obj[key], {"true", "false", "null"}, f"http.summary.{side}.{cls}.{key}")
            _exact_keys(obj["counts_summary"], HTTP_COUNTS_SUMMARY_KEYS, f"http.summary.{side}.{cls}.counts_summary")
    _exact_keys(summary["by_group"], {str(g) for g in range(GROUPS)}, "http.summary.by_group")
    for group in range(GROUPS):
        gobj = summary["by_group"][str(group)]
        _exact_keys(gobj, {"baseline", "candidate"}, f"http.summary.by_group.{group}")
        for side in ("baseline", "candidate"):
            _exact_keys(gobj[side], set(SELECTED_CLASSES), f"http.summary.by_group.{group}.{side}")
            for cls in SELECTED_CLASSES:
                _exact_keys(gobj[side][cls], HTTP_SIDE_CLASS_KEYS, f"http.summary.by_group.{group}.{side}.{cls}")
    _exact_keys(summary["comparison"], set(SELECTED_CLASSES), "http.summary.comparison")
    for cls in SELECTED_CLASSES:
        _exact_keys(summary["comparison"][cls], STAT_COMPARE_KEYS, f"http.summary.comparison.{cls}")
    _exact_keys(summary["pair_deltas"], set(SELECTED_CLASSES), "http.summary.pair_deltas")
    for cls in SELECTED_CLASSES:
        cobj = summary["pair_deltas"][cls]
        _exact_keys(cobj, HTTP_PAIR_DELTAS_CLASS_KEYS, f"http.summary.pair_deltas.{cls}")
        _exact_keys(cobj["wall_ns"], PAIR_DELTA_KEYS, f"http.summary.pair_deltas.{cls}.wall_ns")
        _exact_keys(cobj["by_group"], {str(g) for g in range(GROUPS)}, f"http.summary.pair_deltas.{cls}.by_group")
        for group in range(GROUPS):
            gobj = cobj["by_group"][str(group)]
            _exact_keys(gobj, HTTP_PAIR_DELTAS_GROUP_KEYS, f"http.summary.pair_deltas.{cls}.by_group.{group}")
            _exact_keys(gobj["wall_ns"], PAIR_DELTA_KEYS, f"http.summary.pair_deltas.{cls}.by_group.{group}.wall_ns")
    _exact_keys(summary["parity"], PARITY_KEYS, "http.summary.parity")
    _exact_keys(summary["parity"]["by_class"], set(SELECTED_CLASSES), "http.summary.parity.by_class")


def _check_probe_summary_shape(summary: Any) -> None:
    _exact_keys(summary, PROBE_SUMMARY_KEYS, "probe.summary")
    for side in ("baseline", "candidate"):
        _exact_keys(summary[side], set(SELECTED_CLASSES), f"probe.summary.{side}")
        for cls in SELECTED_CLASSES:
            obj = summary[side][cls]
            _exact_keys(obj, PROBE_SIDE_CLASS_KEYS, f"probe.summary.{side}.{cls}")
            for key in ("wall_ns", "normal_wall_ns", "residual_ns", "phase_sum_ns"):
                _exact_keys(obj[key], NS_STATS_KEYS, f"probe.summary.{side}.{cls}.{key}")
            _exact_keys(obj["phase_ns"], set(PHASE_FIELDS), f"probe.summary.{side}.{cls}.phase_ns")
            for field in PHASE_FIELDS:
                _exact_keys(obj["phase_ns"][field], PHASE_STATS_KEYS, f"probe.summary.{side}.{cls}.phase_ns.{field}")
            _exact_keys(obj["observer_overhead"], OBSERVER_KEYS, f"probe.summary.{side}.{cls}.observer_overhead")
            _exact_keys(obj["counts"], COUNTS_SUMMARY_KEYS, f"probe.summary.{side}.{cls}.counts")
            _exact_keys(obj["counts"]["numeric"], set(NUMERIC_COUNTER_FIELDS), f"probe.summary.{side}.{cls}.counts.numeric")
            for field in NUMERIC_COUNTER_FIELDS:
                _exact_keys(obj["counts"]["numeric"][field], NUMERIC_STAT_KEYS, f"probe.summary.{side}.{cls}.counts.numeric.{field}")
            _exact_keys(obj["counts"]["flags"], set(FLAG_COUNTER_FIELDS), f"probe.summary.{side}.{cls}.counts.flags")
            for field in FLAG_COUNTER_FIELDS:
                _exact_keys(obj["counts"]["flags"][field], FLAG_STAT_KEYS, f"probe.summary.{side}.{cls}.counts.flags.{field}")
            _exact_keys(obj["outcome"], OUTCOME_SUMMARY_KEYS, f"probe.summary.{side}.{cls}.outcome")
            _exact_keys(obj["outcome"]["hits_returned"], NUMERIC_STAT_KEYS, f"probe.summary.{side}.{cls}.outcome.hits_returned")
            _exact_keys(obj["line_table_work"], LINE_TABLE_SUMMARY_KEYS, f"probe.summary.{side}.{cls}.line_table_work")
            _exact_keys(obj["line_table_work"]["line_table_builds"], NUMERIC_STAT_KEYS, f"probe.summary.{side}.{cls}.line_table_work.line_table_builds")
    _exact_keys(summary["by_group"], {str(g) for g in range(GROUPS)}, "probe.summary.by_group")
    for group in range(GROUPS):
        gobj = summary["by_group"][str(group)]
        _exact_keys(gobj, {"baseline", "candidate"}, f"probe.summary.by_group.{group}")
        for side in ("baseline", "candidate"):
            _exact_keys(gobj[side], set(SELECTED_CLASSES), f"probe.summary.by_group.{group}.{side}")
            for cls in SELECTED_CLASSES:
                _exact_keys(gobj[side][cls], PROBE_SIDE_CLASS_KEYS, f"probe.summary.by_group.{group}.{side}.{cls}")
    _exact_keys(summary["comparison"], set(SELECTED_CLASSES), "probe.summary.comparison")
    for cls in SELECTED_CLASSES:
        cobj = summary["comparison"][cls]
        _exact_keys(cobj, PROBE_COMPARISON_KEYS, f"probe.summary.comparison.{cls}")
        for key in ("wall_ns", "normal_wall_ns", "residual_ns", "phase_sum_ns"):
            _exact_keys(cobj[key], STAT_COMPARE_KEYS, f"probe.summary.comparison.{cls}.{key}")
        _exact_keys(cobj["phase_ns"], set(PHASE_FIELDS), f"probe.summary.comparison.{cls}.phase_ns")
        for field in PHASE_FIELDS:
            _exact_keys(cobj["phase_ns"][field], STAT_COMPARE_KEYS, f"probe.summary.comparison.{cls}.phase_ns.{field}")
        _exact_keys(cobj["line_table_builds"], LINE_TABLE_COMPARISON_KEYS, f"probe.summary.comparison.{cls}.line_table_builds")
    _exact_keys(summary["pair_deltas"], set(SELECTED_CLASSES), "probe.summary.pair_deltas")
    for cls in SELECTED_CLASSES:
        cobj = summary["pair_deltas"][cls]
        _exact_keys(cobj, PROBE_PAIR_DELTAS_CLASS_KEYS, f"probe.summary.pair_deltas.{cls}")
        _exact_keys(cobj["metrics"], PROBE_PAIR_METRICS_KEYS, f"probe.summary.pair_deltas.{cls}.metrics")
        for name in PROBE_PAIR_METRICS_KEYS:
            _exact_keys(cobj["metrics"][name], PAIR_DELTA_KEYS, f"probe.summary.pair_deltas.{cls}.metrics.{name}")
        _exact_keys(cobj["by_group"], {str(g) for g in range(GROUPS)}, f"probe.summary.pair_deltas.{cls}.by_group")
        for group in range(GROUPS):
            gobj = cobj["by_group"][str(group)]
            _exact_keys(gobj, PROBE_PAIR_DELTAS_GROUP_KEYS, f"probe.summary.pair_deltas.{cls}.by_group.{group}")
            _exact_keys(gobj["metrics"], PROBE_PAIR_METRICS_KEYS, f"probe.summary.pair_deltas.{cls}.by_group.{group}.metrics")
            for name in PROBE_PAIR_METRICS_KEYS:
                _exact_keys(gobj["metrics"][name], PAIR_DELTA_KEYS, f"probe.summary.pair_deltas.{cls}.by_group.{group}.metrics.{name}")
    _exact_keys(summary["parity"], PARITY_KEYS, "probe.summary.parity")
    _exact_keys(summary["parity"]["by_class"], set(SELECTED_CLASSES), "probe.summary.parity.by_class")


def _check_http_event(
    event: Any,
    index: int,
    fixture_kind: str,
    *,
    snapshot_aggregate: dict[str, Any] | None,
    reference_counts: dict[tuple[str, str, int], dict[str, Any]] | None,
    synthetic_http_map: dict[tuple[str, int], dict[str, Any]] | None,
) -> None:
    _exact_keys(event, HTTP_EVENT_KEYS, f"http.events[{index}]")
    _nonneg_int_verify(event["wall_ns"], f"http.events[{index}].wall_ns", maximum=MAX_DURATION_NS)
    _req(_is_int(event["http_status"]) and 0 <= event["http_status"] <= 599, "report_schema_invalid", f"http.events[{index}].http_status invalid")
    _nonneg_int_verify(event["body_bytes"], f"http.events[{index}].body_bytes", maximum=10**12)
    _req(event["error_class"] in ERROR_CLASSES, "report_schema_invalid", f"http.events[{index}].error_class invalid")
    _req(event["outcome"] in OUTCOMES, "report_schema_invalid", f"http.events[{index}].outcome invalid")
    _req(isinstance(event["oracle_ok"], bool) and isinstance(event["parity_ok"], bool), "report_schema_invalid", f"http.events[{index}] booleans invalid")
    _req(event["complete"] is None or isinstance(event["complete"], bool), "report_schema_invalid", f"http.events[{index}].complete invalid")
    _req(event["truncated"] is None or isinstance(event["truncated"], bool), "report_schema_invalid", f"http.events[{index}].truncated invalid")
    _req(event["result_count"] is None or (_is_int(event["result_count"]) and event["result_count"] >= 0), "report_schema_invalid", f"http.events[{index}].result_count invalid")
    counts = event["counts"]
    _exact_keys(counts, HTTP_COUNTS_KEYS, f"http.events[{index}].counts")
    for key in ("candidate_files", "scanned_files"):
        _req(counts[key] is None or (_is_int(counts[key]) and counts[key] >= 0 and counts[key] <= MAX_COUNT_VALUE), "report_schema_invalid", f"http.events[{index}].counts.{key} invalid")
    _req(counts["full_scan"] is None or isinstance(counts["full_scan"], bool), "report_schema_invalid", f"http.events[{index}].counts.full_scan invalid")
    if _is_int(counts["candidate_files"]) and _is_int(counts["scanned_files"]):
        _req(counts["scanned_files"] <= counts["candidate_files"], "report_consistency_violation", f"http.events[{index}] scanned_files exceeds candidate_files")
    if event["outcome"] in ("success", "partial"):
        _req(event["error_class"] == "none" and event["http_status"] == 200, "report_consistency_violation", f"http.events[{index}] success/partial has error status/class")
        _req(isinstance(event["complete"], bool) and isinstance(event["truncated"], bool), "report_consistency_violation", f"http.events[{index}] success/partial missing complete/truncated")
        _req(_is_int(event["result_count"]) and event["result_count"] >= 0, "report_consistency_violation", f"http.events[{index}] success/partial missing result_count")
        _req(_is_int(counts["candidate_files"]) and _is_int(counts["scanned_files"]) and isinstance(counts["full_scan"], bool), "report_consistency_violation", f"http.events[{index}] success/partial missing counts")
        _req(event["body_bytes"] > 0, "report_consistency_violation", f"http.events[{index}] success/partial JSON body_bytes must be positive")
        partial = (event["complete"] is False) or (event["truncated"] is True)
        _req(event["outcome"] == ("partial" if partial else "success"), "report_consistency_violation", f"http.events[{index}] outcome/complete/truncated mismatch")
    elif event["outcome"] == "busy":
        _req(event["error_class"] == "busy", "report_consistency_violation", f"http.events[{index}] busy error_class mismatch")
    else:
        _req(event["error_class"] in ("transport", "timeout", "invalid_json", "http_error"), "report_consistency_violation", f"http.events[{index}] error error_class mismatch")
    cls = event["class"]
    slot = int(event["slot"])
    if fixture_kind == "authorized_existing_fixed_snapshot":
        assert reference_counts is not None and snapshot_aggregate is not None
        ref = reference_counts[(event["side"], cls, slot)]
        _req(event["outcome"] == "success", "report_consistency_violation", "authorized frozen HTTP event must be complete success")
        _req(event["complete"] is True and event["truncated"] is False, "report_consistency_violation", "authorized frozen HTTP event must be complete and not truncated")
        _req(event["complete"] is ref["response_complete"] and event["truncated"] is ref["response_truncated"], "report_consistency_violation", "authorized HTTP completeness differs from frozen #169 reference")
        _req(event["body_bytes"] == ref["body_bytes"], "report_consistency_violation", "authorized HTTP body_bytes differs from frozen #169 per-slot reference")
        _req(event["result_count"] == ref["result_count"], "report_consistency_violation", "authorized HTTP result count differs from frozen #169 reference")
        _req(counts["candidate_files"] == ref["candidate_files"], "report_consistency_violation", "authorized HTTP candidate_files differs from frozen #169 reference")
        _req(counts["scanned_files"] == ref["scanned_files"], "report_consistency_violation", "authorized HTTP scanned_files differs from frozen #169 reference")
        _req(counts["full_scan"] is ref["full_scan"], "report_consistency_violation", "authorized HTTP full_scan differs from frozen #169 reference")
        _req(counts["full_scan"] is False, "report_consistency_violation", "authorized frozen HTTP search must not be full_scan")
        _req(counts["candidate_files"] > 0, "report_consistency_violation", "authorized frozen HTTP search candidate_files must be positive")
        _req(counts["scanned_files"] == counts["candidate_files"], "report_consistency_violation", "authorized frozen HTTP search scanned_files must equal candidate_files")
        _req(counts["candidate_files"] <= snapshot_aggregate["files"], "report_consistency_violation", "authorized HTTP candidate_files exceeds snapshot files")
        _req(event["result_count"] == (1 if cls == "search_unique" else 0), "report_consistency_violation", "authorized frozen HTTP result_count constraint failed")
    else:
        assert synthetic_http_map is not None
        expected = synthetic_http_map[(cls, slot)]
        _req(event["outcome"] == expected["outcome"], "report_consistency_violation", "synthetic HTTP outcome differs from independent raw Git oracle")
        _req(event["complete"] is expected["complete"] and event["truncated"] is expected["truncated"], "report_consistency_violation", "synthetic HTTP completeness differs from independent raw Git oracle")
        _req(event["result_count"] == expected["result_count"], "report_consistency_violation", "synthetic HTTP result_count differs from independent raw Git oracle")
        _req(counts["candidate_files"] == expected["candidate_files"], "report_consistency_violation", "synthetic HTTP candidate_files differs from independent raw Git oracle")
        _req(counts["scanned_files"] == expected["scanned_files"], "report_consistency_violation", "synthetic HTTP scanned_files differs from independent raw Git oracle")
        _req(counts["full_scan"] is expected["full_scan"], "report_consistency_violation", "synthetic HTTP full_scan differs from independent raw Git oracle")


def _check_probe_event(
    event: Any,
    index: int,
    fixture_kind: str,
    *,
    snapshot_aggregate: dict[str, Any] | None,
    reference_counts: dict[tuple[str, str, int], dict[str, Any]] | None,
    probe_reference_counts: dict[tuple[str, int], dict[str, Any]] | None,
    synthetic_probe_map: dict[tuple[str, int], dict[str, Any]] | None,
) -> None:
    _exact_keys(event, PROBE_EVENT_KEYS, f"probe.events[{index}]")
    _nonneg_int_verify(event["wall_ns"], f"probe.events[{index}].wall_ns", maximum=MAX_DURATION_NS)
    _nonneg_int_verify(event["normal_wall_ns"], f"probe.events[{index}].normal_wall_ns", maximum=MAX_DURATION_NS)
    phase = event["phase_ns"]
    _exact_keys(phase, set(PHASE_FIELDS), f"probe.events[{index}].phase_ns")
    for field in PHASE_FIELDS:
        _nonneg_int_verify(phase[field], f"probe.events[{index}].phase_ns.{field}", maximum=MAX_DURATION_NS)
    _nonneg_int_verify(event["phase_sum_ns"], f"probe.events[{index}].phase_sum_ns", maximum=MAX_DURATION_NS * 2)
    _nonneg_int_verify(event["residual_ns"], f"probe.events[{index}].residual_ns", maximum=MAX_DURATION_NS * 2, allow_negative=True)
    total = sum(int(phase[field]) for field in PHASE_FIELDS)
    wall = int(event["wall_ns"])
    _req(event["phase_sum_ns"] == total, "report_consistency_violation", f"probe.events[{index}] phase_sum_ns mismatch")
    _req(event["residual_ns"] == wall - total, "report_consistency_violation", f"probe.events[{index}] residual_ns mismatch")
    _req(total <= wall + phase_tolerance_ns(wall), "report_consistency_violation", f"probe.events[{index}] phase sum exceeds wall + tolerance")
    counts = event["counts"]
    _exact_keys(counts, set(COUNTER_FIELDS), f"probe.events[{index}].counts")
    for field in NUMERIC_COUNTER_FIELDS:
        _nonneg_int_verify(counts[field], f"probe.events[{index}].counts.{field}", maximum=MAX_COUNT_VALUE)
    for field in FLAG_COUNTER_FIELDS:
        _req(isinstance(counts[field], bool), "report_schema_invalid", f"probe.events[{index}].counts.{field} must be bool")
    _req(counts["scanned_files"] <= counts["candidate_files"], "report_consistency_violation", f"probe.events[{index}] scanned_files exceeds candidate_files")
    _req(counts["content_read_files"] <= counts["scanned_files"], "report_consistency_violation", f"probe.events[{index}] content_read_files exceeds scanned_files")
    if counts["content_read_files"] == 0:
        _req(counts["content_read_bytes"] == 0, "report_consistency_violation", f"probe.events[{index}] zero content_read_files with non-zero content_read_bytes")
    _req(counts["files_matched"] <= counts["scanned_files"], "report_consistency_violation", f"probe.events[{index}] files_matched exceeds scanned_files")
    outcome = event["outcome"]
    _exact_keys(outcome, PROBE_OUTCOME_KEYS, f"probe.events[{index}].outcome")
    for field in ("complete", "truncated", "degraded", "full_scan"):
        _req(isinstance(outcome[field], bool), "report_schema_invalid", f"probe.events[{index}].outcome.{field} must be bool")
    _nonneg_int_verify(outcome["hits_returned"], f"probe.events[{index}].outcome.hits_returned", maximum=MAX_COUNT_VALUE)
    _req(outcome["truncated"] is counts["truncated"], "report_consistency_violation", f"probe.events[{index}] outcome.truncated disagrees with counts")
    _req(outcome["full_scan"] is counts["full_scan"], "report_consistency_violation", f"probe.events[{index}] outcome.full_scan disagrees with counts")
    _req(outcome["hits_returned"] == counts["hits_returned"], "report_consistency_violation", f"probe.events[{index}] outcome.hits_returned disagrees with counts")
    _req(outcome["complete"] is (not outcome["truncated"]), "report_consistency_violation", f"probe.events[{index}] outcome.complete must equal not truncated")
    _req(outcome["degraded"] is False, "report_consistency_violation", f"probe.events[{index}] degraded must be false")
    work = event["line_table_work"]
    _exact_keys(work, LINE_TABLE_WORK_KEYS, f"probe.events[{index}].line_table_work")
    _nonneg_int_verify(work["line_table_builds"], f"probe.events[{index}].line_table_work.line_table_builds", maximum=MAX_COUNT_VALUE)
    if event["side"] == "baseline":
        _req(work["source"] == LEGACY_LINE_TABLE_SOURCE, "report_consistency_violation", f"probe.events[{index}] baseline line_table_work source mismatch")
        _req(work["line_table_builds"] == counts["content_read_files"], "report_consistency_violation", f"probe.events[{index}] baseline legacy line table builds must equal content_read_files")
    else:
        _req(work["source"] == ACTUAL_LINE_TABLE_SOURCE, "report_consistency_violation", f"probe.events[{index}] candidate line_table_work source mismatch")
        _req(work["line_table_builds"] == counts["files_matched"], "report_consistency_violation", f"probe.events[{index}] candidate actual line_table_builds must equal files_matched")
    _req(
        isinstance(event["oracle_ok"], bool)
        and isinstance(event["normal_instrumented_parity_ok"], bool)
        and isinstance(event["parity_ok"], bool),
        "report_schema_invalid",
        f"probe.events[{index}] booleans invalid",
    )
    cls = event["class"]
    slot = int(event["slot"])
    if fixture_kind == "authorized_existing_fixed_snapshot":
        assert (
            reference_counts is not None
            and snapshot_aggregate is not None
            and probe_reference_counts is not None
        )
        ref = reference_counts[(event["side"], cls, slot)]
        probe_ref = probe_reference_counts[(cls, slot)]
        # Immutable per-slot search evidence is bound absolutely to the frozen
        # #171 archive bytes (not merely symmetric between baseline/candidate).
        # Optimizable line_table_work builds and wall/phase timings are kept
        # separate and recomputed/validated by their own rules below.
        _req(
            counts == probe_ref["counts"],
            "report_consistency_violation",
            "authorized probe counts differ from frozen #171 per-slot evidence",
        )
        _req(
            outcome == probe_ref["outcome"],
            "report_consistency_violation",
            "authorized probe outcome differs from frozen #171 per-slot evidence",
        )
        _req(outcome["complete"] is True and outcome["truncated"] is False and outcome["full_scan"] is False, "report_consistency_violation", "authorized frozen probe event must be complete success not truncated/full_scan")
        _req(counts["full_scan"] is ref["full_scan"] is False and counts["truncated"] is ref["response_truncated"] is False, "report_consistency_violation", "authorized probe full_scan/truncated differs from frozen #169 reference")
        _req(counts["candidate_files"] == ref["candidate_files"], "report_consistency_violation", "authorized probe candidate_files differs from frozen #169 reference")
        _req(counts["scanned_files"] == ref["scanned_files"], "report_consistency_violation", "authorized probe scanned_files differs from frozen #169 reference")
        _req(outcome["hits_returned"] == ref["result_count"] and counts["hits_returned"] == ref["result_count"], "report_consistency_violation", "authorized probe hits_returned differs from frozen #169 reference")
        _req(counts["candidate_files"] > 0 and counts["scanned_files"] == counts["candidate_files"], "report_consistency_violation", "authorized frozen probe candidate/scanned constraint failed")
        _req(counts["candidate_files"] <= snapshot_aggregate["files"], "report_consistency_violation", "authorized probe candidate_files exceeds snapshot files")
        _req(counts["content_read_files"] == counts["scanned_files"] == ref["scanned_files"], "report_consistency_violation", "authorized probe content_read_files must equal scanned/candidate counts")
        _req(counts["content_read_files"] > 0 and counts["content_read_bytes"] > 0, "report_consistency_violation", "authorized probe content_read_files/bytes must be positive")
        _req(counts["non_ascii_files"] == probe_ref["counts"]["non_ascii_files"], "report_consistency_violation", "authorized probe non_ascii_files differs from frozen #171 per-slot evidence")
        _req(counts["non_ascii_files"] <= snapshot_aggregate["files"], "report_consistency_violation", "authorized probe non_ascii_files exceeds snapshot files")
        _req(counts["non_ascii_superset_applied"] is True, "report_consistency_violation", "authorized frozen probe must apply non-ASCII superset")
        expected_files_matched = 1 if cls == "search_unique" else 0
        _req(counts["files_matched"] == expected_files_matched, "report_consistency_violation", "authorized probe files_matched constraint failed")
        _req(outcome["hits_returned"] == (1 if cls == "search_unique" else 0), "report_consistency_violation", "authorized probe result_count constraint failed")
    else:
        assert synthetic_probe_map is not None
        expected = synthetic_probe_map[(cls, slot)]
        expected_counts = {
            "candidate_files": expected["candidate_files"],
            "scanned_files": expected["scanned_files"],
            "content_read_files": expected["content_read_files"],
            "content_read_bytes": expected["content_read_bytes"],
            "files_matched": expected["files_matched"],
            "hits_returned": expected["hit_count"],
            "non_ascii_files": expected["non_ascii_files"],
            "non_ascii_superset_applied": expected["non_ascii_superset_applied"],
            "full_scan": expected["full_scan"],
            "truncated": expected["truncated"],
        }
        _req(counts == expected_counts, "report_consistency_violation", "synthetic probe counts differ from independent raw Git oracle")
        expected_outcome = {
            "complete": (not expected["truncated"]),
            "truncated": bool(expected["truncated"]),
            "degraded": False,
            "full_scan": bool(expected["full_scan"]),
            "hits_returned": int(expected["hit_count"]),
        }
        _req(outcome == expected_outcome, "report_consistency_violation", "synthetic probe outcome differs from independent raw Git oracle")


def validate_authorized_public_report(
    report: Any,
    reference_report_path: str | Path,
    probe_reference_report_path: str | Path | None = None,
) -> None:
    """Validate a freshly produced authorized report against the supplied
    frozen #169 and #171 reference files (never a script-relative fallback
    path when explicitly supplied).

    The benchmark tool may live outside the repository (e.g. a private
    authorized work directory), while the reference archives are supplied via
    ``--reference-report`` / ``--probe-reference-report``. Offline
    verification keeps the repo-relative fallback only when the caller does
    not supply a path.
    """
    validate_public_report(
        report,
        require_passed=True,
        reference_report_path=reference_report_path,
        probe_reference_report_path=probe_reference_report_path,
    )


def validate_public_report(
    report: Any,
    *,
    require_passed: bool = True,
    raw_bytes: bytes | None = None,
    reference_report_path: str | Path | None = None,
    probe_reference_report_path: str | Path | None = None,
    expected_baseline_binary_sha256: str | None = None,
    expected_candidate_binary_sha256: str | None = None,
    expected_baseline_probe_sha256: str | None = None,
    expected_candidate_probe_sha256: str | None = None,
) -> None:
    if not isinstance(report, dict):
        _verify_fail("report_schema_invalid", "report must be an object")
    _check_forbidden_public_keys(report)
    _req(report.get("schema") == SCHEMA, "report_schema_invalid", "schema mismatch")
    fixture_kind = report.get("fixture_kind")
    _req(fixture_kind in FIXTURE_KINDS, "report_schema_invalid", "fixture_kind invalid")
    top_keys = set(TOP_KEYS)
    if fixture_kind == "authorized_existing_fixed_snapshot":
        top_keys |= AUTHORIZED_EXTRA_KEYS
    else:
        top_keys |= SYNTHETIC_EXTRA_KEYS
    _exact_keys(report, top_keys, "report")
    _req(
        report["schema_version"] == SCHEMA_VERSION and _is_int(report["schema_version"]),
        "report_schema_invalid",
        "schema_version mismatch",
    )
    _req(report["tool"] == TOOL, "report_schema_invalid", "tool mismatch")
    _hex64_verify(report["tool_sha256"], "report.tool_sha256")
    current_sha256 = current_tool_sha256()
    legacy_archived_digest_ok = bool(
        fixture_kind == "authorized_existing_fixed_snapshot"
        and report["tool_sha256"] == LEGACY_ARCHIVED_TOOL_SHA256
        and raw_bytes is not None
        and hashlib.sha256(raw_bytes).hexdigest() == LEGACY_ARCHIVED_REPORT_SHA256
    )
    _req(
        report["tool_sha256"] == current_sha256 or legacy_archived_digest_ok,
        "report_consistency_violation",
        "tool_sha256 does not match current script digest or exact archived report digest binding",
    )
    _req(report["kind"] == KIND, "report_schema_invalid", "kind mismatch")
    _req(report["status"] in ("passed", "failed"), "report_schema_invalid", "status invalid")
    _check_identity(report["baseline"], "baseline", fixture_kind)
    _check_identity(report["candidate"], "candidate", fixture_kind)
    for expected_sha, actual_sha, context in (
        (expected_baseline_binary_sha256, report["baseline"]["binary_sha256"], "baseline binary"),
        (expected_candidate_binary_sha256, report["candidate"]["binary_sha256"], "candidate binary"),
        (expected_baseline_probe_sha256, report["baseline"]["probe_binary_sha256"], "baseline probe"),
        (expected_candidate_probe_sha256, report["candidate"]["probe_binary_sha256"], "candidate probe"),
    ):
        if expected_sha is not None:
            _hex64_verify(expected_sha, f"expected {context} sha256")
            _req(
                actual_sha == expected_sha,
                "report_consistency_violation",
                f"{context} sha256 does not match explicit expected digest",
            )
    env = report["environment"]
    _exact_keys(env, ENVIRONMENT_KEYS, "environment")
    _req(env["os_family"] in ("Linux", "Windows", "Darwin"), "report_schema_invalid", "environment.os_family invalid")
    _req(
        isinstance(env["os_arch"], str) and env["os_arch"] in ("x86_64", "AMD64", "aarch64", "arm64"),
        "report_schema_invalid",
        "environment.os_arch invalid",
    )
    _req(
        isinstance(env["python"], str)
        and re.fullmatch(r"[0-9]+\.[0-9]+(\.[0-9]+)?", env["python"]) is not None,
        "report_schema_invalid",
        "environment.python invalid",
    )
    _req(_is_int(env["cpu_logical"]) and env["cpu_logical"] >= 1, "report_schema_invalid", "environment.cpu_logical invalid")

    workload = report["workload"]
    _exact_keys(workload, WORKLOAD_KEYS, "workload")
    labels = EXPECTED_LABELS[fixture_kind]
    _req(workload["public_workload_id"] == labels["public_workload_id"], "report_consistency_violation", "workload public_workload_id mismatch")
    _req(workload["pin_alias"] == labels["pin_alias"], "report_consistency_violation", "workload pin_alias mismatch")
    _req(workload["mount_aliases"] == labels["mount_aliases"], "report_consistency_violation", "workload mount_aliases mismatch")
    _req(workload["selected_classes"] == sorted(SELECTED_CLASSES), "report_consistency_violation", "workload selected_classes mismatch")
    _exact_keys(workload["class_counts"], set(CLASS_COUNTS), "workload.class_counts")
    for cls in SELECTED_CLASSES:
        _req(
            _is_int(workload["class_counts"][cls]) and workload["class_counts"][cls] == CLASS_COUNTS[cls],
            "report_consistency_violation",
            f"workload class count mismatch for {cls}",
        )
    query_order = workload["query_order"]
    _req(isinstance(query_order, list), "report_schema_invalid", "workload.query_order invalid")
    expected_order = [{"class": cls, "slot": slot} for cls, slot in QUERY_ORDER]
    _req(query_order == expected_order, "report_consistency_violation", "workload.query_order must equal fixed frozen order")
    _req(workload["groups"] == GROUPS and _is_int(workload["groups"]), "report_consistency_violation", "workload.groups mismatch")
    _req(
        workload["http_warmup_passes"] == HTTP_WARMUP_PASSES and _is_int(workload["http_warmup_passes"]),
        "report_consistency_violation",
        "workload.http_warmup_passes mismatch",
    )
    _req(
        workload["http_repeats_per_query_per_side"] == HTTP_REPEATS
        and _is_int(workload["http_repeats_per_query_per_side"]),
        "report_consistency_violation",
        "workload.http_repeats mismatch",
    )
    _req(
        workload["probe_warmup_runs"] == PROBE_WARMUP and _is_int(workload["probe_warmup_runs"]),
        "report_consistency_violation",
        "workload.probe_warmup_runs mismatch",
    )
    _req(
        workload["probe_repeats_per_probe"] == PROBE_REPEATS
        and _is_int(workload["probe_repeats_per_probe"]),
        "report_consistency_violation",
        "workload.probe_repeats mismatch",
    )
    _req(workload["schedule"] == [list(row) for row in SCHEDULE], "report_consistency_violation", "workload.schedule must be fixed AB/BA/AB")
    _req(workload["measurement_order"] == MEASUREMENT_ORDER, "report_consistency_violation", "workload.measurement_order mismatch")
    _req(workload["probe_timeout_s"] == PROBE_TIMEOUT_S and _is_int(workload["probe_timeout_s"]), "report_consistency_violation", "workload.probe_timeout_s mismatch")
    _req(workload["single_read"] is True and workload["mixed_heavy_included"] is False, "report_consistency_violation", "workload must be single-read only")
    for key in ("http_timeout_s", "phase_timeout_s"):
        value = workload[key]
        _req(
            _is_finite_number(value) and BOUNDS["timeout_min"] <= float(value) <= BOUNDS["timeout_max"],
            "report_consistency_violation",
            f"workload.{key} outside bounded range",
        )

    reference_counts: dict[tuple[str, str, int], dict[str, Any]] | None = None
    probe_reference_counts: dict[tuple[str, int], dict[str, Any]] | None = None
    snapshot_aggregate: dict[str, Any] | None = None
    synthetic_http_map: dict[tuple[str, int], dict[str, Any]] | None = None
    synthetic_probe_map: dict[tuple[str, int], dict[str, Any]] | None = None
    if fixture_kind == "authorized_existing_fixed_snapshot":
        artifact = report["artifact"]
        _exact_keys(artifact, AUTHORIZED_ARTIFACT_KEYS, "artifact")
        expected_artifact = {
            "reused_existing_immutable_artifact": True,
            "index_rebuilt": False,
            "capture_performed": False,
            "read_only_reader_started": True,
            "probe_immutable_read_only": True,
            "reader_used_temporary_copy": True,
            "reader_copies_independent": True,
            "reader_copies_realpath_distinct": True,
            "reader_no_shared_hardlinks": True,
            "reader_matches_source_artifact": True,
            "artifact_identity_unchanged": True,
            "full_tree_fingerprint_unchanged": True,
            "no_wal_or_current_changed": True,
            "reader_operational_sidecars_only": True,
            "stats_identity_bound": True,
            "manifest_mounts_verified": True,
            "reference_report_validated": True,
            "reference_counts_matched": True,
        }
        _req(artifact == expected_artifact, "report_consistency_violation", "artifact flags mismatch")
        aggregate = report["snapshot_aggregate"]
        _exact_keys(aggregate, SNAPSHOT_KEYS, "snapshot_aggregate")
        for key in SNAPSHOT_KEYS:
            _req(_is_int(aggregate[key]) and aggregate[key] > 0, "report_schema_invalid", f"snapshot_aggregate.{key} invalid")
        _req(
            {k: aggregate[k] for k in AUTHORIZED_SNAPSHOT_FIXED_SCALE} == AUTHORIZED_SNAPSHOT_FIXED_SCALE,
            "report_consistency_violation",
            "snapshot_aggregate scale mismatch",
        )
        _req(
            aggregate["mounts"] == len(workload["mount_aliases"]) == int(AUTHORIZED_SNAPSHOT_AGGREGATE["mounts"]),
            "report_consistency_violation",
            "snapshot_aggregate.mounts must match frozen mount aliases",
        )
        snapshot_aggregate = aggregate
        ref_path = (
            Path(reference_report_path)
            if reference_report_path is not None
            else FROZEN_REFERENCE_169_PATH
        )
        _req(ref_path.is_file(), "reference_report_missing", "#169 reference report file missing")
        try:
            ref_bytes = ref_path.read_bytes()
        except OSError:
            _verify_fail("reference_report_missing", "#169 reference report file missing")
        _req(
            hashlib.sha256(ref_bytes).hexdigest() == REFERENCE_169_SHA256,
            "reference_report_invalid",
            "#169 reference report SHA-256 does not match frozen archive hash",
        )
        try:
            ref_report = json.loads(ref_bytes.decode("utf-8"))
        except Exception:
            _verify_fail("reference_report_invalid", "#169 reference report is not valid JSON")
        try:
            B169.validate_public_report(ref_report, require_passed=True)
        except BenchError as exc:
            _verify_fail("reference_report_invalid", f"#169 reference report failed validation ({exc.code})")
        _req(
            ref_report.get("fixture_kind") == "authorized_existing_fixed_snapshot",
            "reference_report_invalid",
            "#169 reference report fixture kind mismatch",
        )
        ref_workload = ref_report.get("workload", {})
        for key in ("public_workload_id", "pin_alias", "mount_aliases"):
            _req(
                ref_workload.get(key) == labels[key],
                "reference_report_invalid",
                "#169 reference report workload labels mismatch",
            )
        reference_counts = load_reference_169_counts(str(ref_path))
        probe_ref_path = (
            Path(probe_reference_report_path)
            if probe_reference_report_path is not None
            else FROZEN_REFERENCE_171_PATH
        )
        probe_reference_counts = load_reference_171_counts(probe_ref_path)
        for cls in SELECTED_CLASSES:
            for slot in range(CLASS_COUNTS[cls]):
                probe_ref = probe_reference_counts[(cls, slot)]
                for side in ("baseline", "candidate"):
                    ref = reference_counts[(side, cls, slot)]
                    _req(
                        probe_ref["counts"]["candidate_files"] == ref["candidate_files"]
                        and probe_ref["counts"]["scanned_files"] == ref["scanned_files"]
                        and probe_ref["counts"]["files_matched"] == ref["result_count"]
                        and probe_ref["counts"]["hits_returned"] == ref["result_count"]
                        and probe_ref["counts"]["full_scan"] is ref["full_scan"]
                        and probe_ref["counts"]["truncated"] is ref["response_truncated"]
                        and probe_ref["outcome"]["complete"] is ref["response_complete"]
                        and probe_ref["outcome"]["truncated"] is ref["response_truncated"]
                        and probe_ref["outcome"]["degraded"] is False
                        and probe_ref["outcome"]["full_scan"] is ref["full_scan"]
                        and probe_ref["outcome"]["hits_returned"] == ref["result_count"],
                        "reference_report_invalid",
                        "frozen #171 and #169 per-slot probe/HTTP counts disagree",
                    )
    else:
        fixture = report["fixture"]
        _exact_keys(fixture, SYNTHETIC_FIXTURE_KEYS, "fixture")
        files = fixture["files"]
        _req(
            _is_int(files) and MIN_SYNTHETIC_FILES <= files <= MAX_SYNTHETIC_FILES,
            "report_consistency_violation",
            "fixture.files out of supported synthetic range",
        )
        _req(_is_int(fixture["seed"]) and fixture["seed"] == DEFAULT_SEED, "report_consistency_violation", "fixture.seed mismatch")
        _req(
            _is_finite_number(fixture["non_ascii_ratio"])
            and float(fixture["non_ascii_ratio"]) == DEFAULT_NON_ASCII_RATIO,
            "report_consistency_violation",
            "fixture.non_ascii_ratio mismatch",
        )
        _hex64_verify(fixture["manifest_sha256"], "fixture.manifest_sha256")
        manifest_sha, total_bytes, non_ascii = B166.fixture_manifest_from_params(
            int(files), DEFAULT_SEED, DEFAULT_NON_ASCII_RATIO
        )
        _req(fixture["bytes"] == total_bytes and _is_int(fixture["bytes"]), "report_consistency_violation", "fixture.bytes mismatch")
        _req(fixture["non_ascii_files"] == non_ascii and _is_int(fixture["non_ascii_files"]), "report_consistency_violation", "fixture.non_ascii_files mismatch")
        _req(fixture["manifest_sha256"] == manifest_sha, "report_consistency_violation", "fixture.manifest_sha256 mismatch")
        _req(fixture["synthetic_public"] is True and fixture["git_generations"] == 2, "report_consistency_violation", "fixture metadata mismatch")
        for key in (
            "generations_distinct",
            "cross_generation_content_differs",
            "wrong_pin_cross_generation_409",
            "dirty_c_present",
            "dirty_c_invisible",
            "old_generation_readable",
            "current_pin_unchanged",
            "original_repo_unchanged",
            "git_index_unchanged",
            "index_tree_unchanged",
            "reader_operational_sidecars_only",
            "no_wal_or_current_changed",
            "post_limit_semantics_ok",
        ):
            _req(fixture[key] is True, "report_consistency_violation", f"fixture.{key} must be true")
        blobs = B166.fixture_blobs_from_params(
            int(files), DEFAULT_SEED, DEFAULT_NON_ASCII_RATIO
        )
        synthetic_http_map = {}
        synthetic_probe_map = {}
        for spec in SYNTHETIC_SPECS:
            full = _synthetic_spec(spec)
            key = (spec["class"], int(spec["slot"]))
            synthetic_http_map[key] = synthetic_http_expected(full, blobs)
            synthetic_probe_map[key] = B166.build_oracle(full, blobs)

    http_section = report["http"]
    _exact_keys(http_section, HTTP_KEYS, "http")
    http_events = http_section["events"]
    _req(isinstance(http_events, list) and bool(http_events), "report_schema_invalid", "http.events must be a non-empty list")
    expected_total = GROUPS * 2 * len(QUERY_ORDER) * HTTP_REPEATS
    _req(len(http_events) == expected_total, "report_consistency_violation", "http.events count mismatch")
    cursor = 0
    for group in range(GROUPS):
        for side in SCHEDULE[group]:
            for cls, slot in QUERY_ORDER:
                for repeat in range(HTTP_REPEATS):
                    event = http_events[cursor]
                    _check_http_event(
                        event,
                        cursor,
                        fixture_kind,
                        snapshot_aggregate=snapshot_aggregate,
                        reference_counts=reference_counts,
                        synthetic_http_map=synthetic_http_map,
                    )
                    _req(event.get("sequence") == cursor and _is_int(event.get("sequence")), "report_consistency_violation", f"http.events[{cursor}].sequence mismatch")
                    _req(event.get("group") == group and _is_int(event.get("group")), "report_consistency_violation", "http event group/order mismatch")
                    _req(event.get("side") == side, "report_consistency_violation", "http event side/order mismatch")
                    _req(event.get("class") == cls and event.get("slot") == slot, "report_consistency_violation", "http event query_order mismatch")
                    _req(event.get("repeat") == repeat and _is_int(event.get("repeat")), "report_consistency_violation", "http event repeat order mismatch")
                    cursor += 1
    _req(cursor == len(http_events), "report_consistency_violation", "http events cursor mismatch")
    # Per side/class/slot deterministic public fields.
    for side in ("baseline", "candidate"):
        for cls, slot in QUERY_ORDER:
            rows = [
                e
                for e in http_events
                if e["side"] == side and e["class"] == cls and e["slot"] == slot
            ]
            first = (
                rows[0]["outcome"],
                rows[0]["http_status"],
                rows[0]["error_class"],
                rows[0]["complete"],
                rows[0]["truncated"],
                rows[0]["result_count"],
                rows[0]["counts"],
            )
            _req(all((r["outcome"], r["http_status"], r["error_class"], r["complete"], r["truncated"], r["result_count"], r["counts"]) == first for r in rows), "report_consistency_violation", "http results not deterministic across groups/repeats")
    http_by_key = {
        (e["group"], e["side"], e["class"], e["slot"], e["repeat"]): e for e in http_events
    }
    for group in range(GROUPS):
        for cls, slot in QUERY_ORDER:
            for repeat in range(HTTP_REPEATS):
                b = http_by_key[(group, "baseline", cls, slot, repeat)]
                c = http_by_key[(group, "candidate", cls, slot, repeat)]
                expected_parity = bool(
                    b["oracle_ok"] is True
                    and c["oracle_ok"] is True
                    and b["outcome"] in ("success", "partial")
                    and c["outcome"] in ("success", "partial")
                    and b["outcome"] == c["outcome"]
                    and b["http_status"] == c["http_status"]
                    and b["error_class"] == c["error_class"]
                    and b["complete"] == c["complete"]
                    and b["truncated"] == c["truncated"]
                    and b["result_count"] == c["result_count"]
                    and b["counts"] == c["counts"]
                )
                _req(
                    b["parity_ok"] == expected_parity and c["parity_ok"] == expected_parity,
                    "report_consistency_violation",
                    "http event parity_ok differs from recomputed parity",
                )
    _check_http_summary_shape(http_section["summary"])
    expected_http_summary = build_http_summary(http_events)
    _req(
        http_section["summary"] == expected_http_summary,
        "report_consistency_violation",
        "http.summary does not match recomputed events",
    )

    probe_section = report["probe"]
    _exact_keys(probe_section, PROBE_KEYS, "probe")
    probe_events = probe_section["events"]
    _req(isinstance(probe_events, list) and bool(probe_events), "report_schema_invalid", "probe.events must be a non-empty list")
    _req(len(probe_events) == expected_total, "report_consistency_violation", "probe.events count mismatch")
    cursor = 0
    for group in range(GROUPS):
        for side in SCHEDULE[group]:
            for cls, slot in QUERY_ORDER:
                for repeat in range(PROBE_REPEATS):
                    event = probe_events[cursor]
                    _check_probe_event(
                        event,
                        cursor,
                        fixture_kind,
                        snapshot_aggregate=snapshot_aggregate,
                        reference_counts=reference_counts,
                        probe_reference_counts=probe_reference_counts,
                        synthetic_probe_map=synthetic_probe_map,
                    )
                    _req(event.get("sequence") == cursor and _is_int(event.get("sequence")), "report_consistency_violation", f"probe.events[{cursor}].sequence mismatch")
                    _req(event.get("group") == group and _is_int(event.get("group")), "report_consistency_violation", "probe event group/order mismatch")
                    _req(event.get("side") == side, "report_consistency_violation", "probe event side/order mismatch")
                    _req(event.get("class") == cls and event.get("slot") == slot, "report_consistency_violation", "probe event query_order mismatch")
                    _req(event.get("repeat") == repeat and _is_int(event.get("repeat")), "report_consistency_violation", "probe event repeat order mismatch")
                    cursor += 1
    _req(cursor == len(probe_events), "report_consistency_violation", "probe events cursor mismatch")
    for side in ("baseline", "candidate"):
        for cls, slot in QUERY_ORDER:
            rows = [
                e
                for e in probe_events
                if e["side"] == side and e["class"] == cls and e["slot"] == slot
            ]
            first = (rows[0]["counts"], rows[0]["outcome"])
            _req(all((r["counts"], r["outcome"]) == first for r in rows), "report_consistency_violation", "probe results not deterministic across groups/repeats")
    probe_by_key = {
        (e["group"], e["side"], e["class"], e["slot"], e["repeat"]): e for e in probe_events
    }
    for group in range(GROUPS):
        for cls, slot in QUERY_ORDER:
            for repeat in range(PROBE_REPEATS):
                b = probe_by_key[(group, "baseline", cls, slot, repeat)]
                c = probe_by_key[(group, "candidate", cls, slot, repeat)]
                expected_parity = bool(
                    b["oracle_ok"] is True
                    and c["oracle_ok"] is True
                    and b["normal_instrumented_parity_ok"] is True
                    and c["normal_instrumented_parity_ok"] is True
                    and b["counts"] == c["counts"]
                    and b["outcome"] == c["outcome"]
                )
                _req(
                    b["parity_ok"] == expected_parity and c["parity_ok"] == expected_parity,
                    "report_consistency_violation",
                    "probe event parity_ok differs from recomputed parity",
                )
    _check_probe_summary_shape(probe_section["summary"])
    expected_probe_summary = build_probe_summary(probe_events)
    _req(
        probe_section["summary"] == expected_probe_summary,
        "report_consistency_violation",
        "probe.summary does not match recomputed events",
    )

    controls = report["controls"]
    _exact_keys(controls, CONTROL_KEYS, "controls")
    for key in CONTROL_KEYS:
        _req(isinstance(controls[key], bool), "report_schema_invalid", f"controls.{key} must be bool")
    expected_controls = {
        "binary_identity_ok": _binary_identity_ok(report["baseline"], report["candidate"], fixture_kind),
        "binary_probe_identity_bound": True,
        "probe_schema_expected_ok": bool(
            report["baseline"]["probe_schema"] == BASELINE_PROBE_SCHEMA
            and report["baseline"]["probe_schema_version"] == BASELINE_PROBE_SCHEMA_VERSION
            and report["candidate"]["probe_schema"] == CANDIDATE_PROBE_SCHEMA
            and report["candidate"]["probe_schema_version"] == CANDIDATE_PROBE_SCHEMA_VERSION
        ),
        "normal_instrumented_parity_ok": all(e["normal_instrumented_parity_ok"] is True for e in probe_events),
        "oracle_all_ok": all(e["oracle_ok"] is True for e in http_events)
        and all(e["oracle_ok"] is True for e in probe_events),
        "result_parity_ok": all(e["parity_ok"] is True for e in http_events)
        and all(e["parity_ok"] is True for e in probe_events),
        "schedule_interleaved_ok": True,
        "all_events_bounded": _events_bounded(http_events, probe_events, workload),
        "phase_sum_within_tolerance_ok": _phase_sums_within_tolerance(probe_events),
        "wrong_pin_rejected": True,
        "probe_immutable_read_only": True,
        "artifact_identity_unchanged": True,
        "reader_matches_source_artifact": True,
        "line_table_work_verified": _line_table_work_verified(probe_events),
        "redaction_self_check_ok": True,
    }
    for key, expected in expected_controls.items():
        _req(controls[key] == expected, "report_consistency_violation", f"controls.{key} mismatch")
    redaction = report["redaction"]
    _exact_keys(redaction, REDACTION_KEYS, "redaction")
    _req(redaction["self_check_ok"] is True, "report_consistency_violation", "redaction self_check_ok must be true")
    _req(
        _is_int(redaction["private_markers_checked"]) and redaction["private_markers_checked"] >= 1,
        "report_schema_invalid",
        "private_markers_checked invalid",
    )
    _req(report["limitations"] == PUBLIC_LIMITATIONS, "report_consistency_violation", "limitations must equal fixed public text")
    verdict = report["verdict"]
    _exact_keys(verdict, VERDICT_KEYS, "verdict")
    _req(
        isinstance(verdict["line_table_work_reduced_by_class"], dict)
        and set(verdict["line_table_work_reduced_by_class"].keys()) == set(SELECTED_CLASSES)
        and all(isinstance(v, bool) for v in verdict["line_table_work_reduced_by_class"].values()),
        "report_schema_invalid",
        "verdict.line_table_work_reduced_by_class invalid",
    )
    expected_verdict = build_verdict(
        fixture_kind=fixture_kind,
        baseline=report["baseline"],
        candidate=report["candidate"],
        http_summary=http_section["summary"],
        probe_summary=probe_section["summary"],
        http_events=http_events,
        probe_events=probe_events,
        controls=controls,
        redaction_ok=redaction["self_check_ok"] is True,
    )
    _req(verdict == expected_verdict, "report_consistency_violation", "verdict differs from recomputed events/controls")
    measurement_valid = bool(expected_verdict["measurement_valid"])
    _req(
        report["status"] == ("passed" if measurement_valid else "failed"),
        "report_consistency_violation",
        "report status differs from measurement validity",
    )
    if require_passed:
        _req(measurement_valid is True and report["status"] == "passed", "report_not_passed", "report status is not passed")


# ---------------------------------------------------------------------------
# CLI.
# ---------------------------------------------------------------------------


def run_benchmark(args: argparse.Namespace) -> tuple[dict[str, Any], dict[str, Any]]:
    if not args.out:
        fail("bad_arguments", "--out is required")
    tool_sha = current_tool_sha256()
    if args.fixture == "authorized":
        return _run_authorized(args, tool_sha)
    return _run_synthetic(args, tool_sha)


class JsonArgumentParser(argparse.ArgumentParser):
    def error(self, message: str):  # type: ignore[override]
        fail("bad_arguments", message)


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = JsonArgumentParser(description=__doc__)
    parser.add_argument("--fixture", choices=("synthetic", "authorized"), default="synthetic")
    parser.add_argument("--baseline-binary", default="")
    parser.add_argument("--candidate-binary", default="")
    parser.add_argument("--binary", default="")
    parser.add_argument("--baseline-probe", default="")
    parser.add_argument("--candidate-probe", default="")
    parser.add_argument("--baseline-provenance", default="")
    parser.add_argument("--candidate-provenance", default="")
    parser.add_argument("--baseline-probe-provenance", default="")
    parser.add_argument("--candidate-probe-provenance", default="")
    parser.add_argument("--baseline-index", default="")
    parser.add_argument("--candidate-index", default="")
    parser.add_argument("--identity-index", default="")
    parser.add_argument("--root", default="")
    parser.add_argument("--snapshot", default="")
    parser.add_argument("--config", default="")
    parser.add_argument("--reference-report", default="")
    parser.add_argument("--probe-reference-report", default="")
    parser.add_argument("--work-dir", default="")
    parser.add_argument("--out", default="")
    parser.add_argument("--private-out", default="")
    parser.add_argument("--expect-baseline-sha256", default=None)
    parser.add_argument("--expect-candidate-sha256", default=None)
    parser.add_argument("--expect-baseline-probe-sha256", default=None)
    parser.add_argument("--expect-candidate-probe-sha256", default=None)
    parser.add_argument("--synthetic-size", type=int, default=DEFAULT_SYNTHETIC_FILES)
    parser.add_argument("--verify-report", default="")
    return parser.parse_args(argv)


TYPED_EXIT_2_CODES = {
    "bad_arguments",
    "output_exists",
    "output_symlink",
    "output_reserved_name",
    "output_parent_missing",
    "output_path_unsafe",
    "output_inside_protected_tree",
    "binary_not_found",
    "binary_identity_mismatch",
    "probe_identity_mismatch",
    "build_provenance_missing",
    "build_provenance_invalid",
    "config_invalid",
    "probe_unsupported_parameter",
    "pin_mismatch",
    "reference_report_missing",
    "reference_report_invalid",
    "artifact_invalid",
    "artifact_pin_mismatch",
    "artifact_aggregate_mismatch",
    "reader_artifact_mismatch",
    "reader_not_independent",
    "reader_shared_hardlink",
    "resource_blocker",
    "workdir_missing",
    "stats_identity_mismatch",
    "warmup_failed",
    "phase_timeout_incomplete",
    "probe_timeout",
    "probe_failed",
    "wrong_pin_control_failed",
    "fixture_failed",
    "fixture_index_failed",
    "fixture_pin_collision",
    "fixture_cross_generation_failed",
    "dirty_c_leak",
    "oracle_mismatch",
    "result_parity_failed",
    "artifact_identity_changed",
    "redaction_self_check_failed",
    "report_schema_invalid",
    "report_allowlist_violation",
    "report_consistency_violation",
}


def main(argv: list[str] | None = None) -> int:
    try:
        args = parse_args(argv)
        if args.verify_report:
            path = Path(args.verify_report)
            try:
                raw_bytes = path.read_bytes()
                report = json.loads(raw_bytes.decode("utf-8"))
            except Exception:
                fail("report_schema_invalid", "report is not valid JSON")
            validate_public_report(
                report,
                require_passed=True,
                raw_bytes=raw_bytes,
                reference_report_path=(args.reference_report or None),
                probe_reference_report_path=(args.probe_reference_report or None),
                expected_baseline_binary_sha256=args.expect_baseline_sha256,
                expected_candidate_binary_sha256=args.expect_candidate_sha256,
                expected_baseline_probe_sha256=args.expect_baseline_probe_sha256,
                expected_candidate_probe_sha256=args.expect_candidate_probe_sha256,
            )
            payload = {
                "ok": True,
                "schema": report["schema"],
                "fixture_kind": report["fixture_kind"],
                "status": report["status"],
                "http_events": len(report["http"]["events"]),
                "probe_events": len(report["probe"]["events"]),
                "tool_sha256": report["tool_sha256"],
                "baseline_commit": report["baseline"]["code_commit"],
                "candidate_commit": report["candidate"]["code_commit"],
                "identity_digests_bound": bool(
                    args.expect_baseline_sha256
                    or args.expect_candidate_sha256
                    or args.expect_baseline_probe_sha256
                    or args.expect_candidate_probe_sha256
                ),
            }
            sys.stdout.write(json.dumps(payload, ensure_ascii=True, indent=2) + "\n")
            return 0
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
        if exc.code == "report_not_passed":
            return 1
        return 2 if exc.code in TYPED_EXIT_2_CODES else 1
    except Exception as exc:
        payload = {
            "ok": False,
            "status": "failed",
            "schema": SCHEMA,
            "error": {"code": "internal_error", "message": type(exc).__name__},
        }
        sys.stdout.write(json.dumps(payload, ensure_ascii=True, indent=2) + "\n")
        sys.stdout.flush()
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
