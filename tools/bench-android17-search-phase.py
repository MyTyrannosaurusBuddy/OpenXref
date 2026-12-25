#!/usr/bin/env python3
"""Public reproducible Android17 fixed-snapshot search phase attribution (#171).

Two modes:
- `synthetic`: public deterministic Git fixture (small fixed size, Unicode
  Kelvin marker, unique/no-hit queries), indexed with a clean local xref
  binary, then measured with clean opt-in `search_phase_probe` binaries.
- `authorized`: reuses an existing immutable format22 Android17 three-repo
  musl snapshot (read-only source + existing read-only copies) and the frozen
  #164 private workload's 2 `search_unique` + 1 `search_no_hit` queries,
  comparing exact clean baseline/candidate probe builds with build provenance
  and the #169 public reference counts. No capture/index/re-deploy/HTTP server
  is performed; the probe opens the pinned generation via immutable read-only
  SQLite and must not create WAL/SHM or change CURRENT.

Public output is a strict allowlisted, redacted JSON report. Raw probe stdout
(hits/query), pins, private paths/config/oracles are only written to an
optional 0600 private evidence file. `--verify-report PATH` independently
recomputes every summary/comparison/control from public events.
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


B164 = _load_module("bench_musl_mixed_workload_171", "bench-musl-mixed-workload.py")
B166 = _load_module("bench_search_latency_171", "bench-search-latency.py")
B169 = _load_module("bench_android17_search_ab_171", "bench-android17-search-ab.py")


class BenchError(Exception):
    """Typed harness failure with a stable code."""

    def __init__(self, code: str, message: str):
        super().__init__(message)
        self.code = code
        self.message = message


HarnessError = BenchError


def fail(code: str, message: str) -> None:
    raise BenchError(code, message)


# Unify the loaded siblings' typed error class so B164/B166/B169 helpers raise
# our typed exceptions and catch each other consistently.
for _mod in (B164, B166, B169, B169.B164):
    if _mod is not None and hasattr(_mod, "BenchError"):
        _mod.BenchError = BenchError
    if _mod is not None and hasattr(_mod, "fail"):
        _mod.fail = fail

TOOL = "tools/bench-android17-search-phase.py"
SCHEMA = "openxref-android17-search-phase-attribution-v1"
SCHEMA_VERSION = 1
KIND = "public-environment-diagnostic"
PRIVATE_SCHEMA = "openxref-android17-search-phase-attribution-private-evidence-v1"

# Exact historical digest of the archived #171 report's generating script
# (LF-normalized). Accepted only for the legacy authorized archived report;
# all other reports must bind the current LF-normalized script SHA-256.
LEGACY_TOOL_SHA256 = "60ed731249796029c8572a1e9e1cc70c4247476b269bf356f59d74a3903b220f"
REFERENCE_169_RELATIVE = "docs/data/android17-search-ab-169.results.json"
REFERENCE_169_SHA256 = "feb24f8795ab00e6c704a85c607e4d9eef04e641fa5d8824c5c009877124ea6b"
SOURCE_171_RELATIVE = "docs/data/android17-search-phase-attribution-171.results.json"
SOURCE_171_SHA256 = "39bb192148854c023b05d7a6ff6b3c7ee9c4ee0d989581a668acc0a905af3f5c"
FROZEN_REFERENCE_169_PATH = HERE.parent / "docs" / "data" / "android17-search-ab-169.results.json"
FROZEN_SOURCE_171_PATH = HERE.parent / "docs" / "data" / "android17-search-phase-attribution-171.results.json"

GROUP_DELTAS_SCHEMA = "openxref-android17-search-phase-attribution-group-deltas-v1"
GROUP_DELTAS_SCHEMA_VERSION = 1
GROUP_DELTAS_KIND = "public-derived-diagnostic"
GROUP_DELTAS_RELATIVE = "docs/data/android17-search-phase-attribution-171.group-deltas.json"
GROUP_DELTAS_METHOD = (
    "Matched baseline/candidate events from the archived #171 public report on "
    "(class, group, slot, repeat); delta = candidate - baseline in nanoseconds. "
    "baseline_p50_ns/candidate_p50_ns use the archived summary integer median "
    "convention; paired_median_delta_ns is the exact median of pair deltas "
    "(arithmetic mean of the two middle values for even pair counts, which may "
    "be a half-nanosecond .5 value); positive delta means candidate is higher "
    "(slower/larger). Descriptive matched-pair observations only, not an "
    "independent-sample significance test."
)
GROUP_DELTAS_LIMITATIONS = [
    "Derived public report computed only from the archived #171 public report events; the original archived report/events and frozen #169 archive are not rewritten and no private workload was rerun.",
    "Matched pairs are keyed by (class, group, slot, repeat) with delta = candidate - baseline nanoseconds; positive delta means the candidate value is higher (slower/larger).",
    "Per-group paired medians, p50s and direction counts are descriptive same-host warm single-process diagnostic observations only; no independent-sample significance, causal, cross-host or SLO claim is made.",
    "This derived report contains only public anonymous classes/groups/slots, aggregate timings/deltas, public file SHA-256 bindings and fixed text; no private query/source/path/pin/digest/URL/IP/raw-error data is included.",
]

PROBE_SCHEMA = B166.PROBE_SCHEMA
PROBE_SCHEMA_VERSION = B166.PROBE_SCHEMA_VERSION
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

BASELINE_COMMIT = B169.BASELINE_COMMIT
CANDIDATE_COMMIT = B169.CANDIDATE_COMMIT
AUTHORIZED_VERSION = B169.AUTHORIZED_VERSION
AUTHORIZED_INDEX_FORMAT = B169.AUTHORIZED_INDEX_FORMAT
AUTHORIZED_SNAPSHOT_AGGREGATE = dict(B169.AUTHORIZED_SNAPSHOT_AGGREGATE)
AUTHORIZED_SNAPSHOT_FIXED_SCALE = dict(B169.AUTHORIZED_SNAPSHOT_FIXED_SCALE)
AUTHORIZED_MUSL_TARGET = B169.AUTHORIZED_MUSL_TARGET
AUTHORIZED_PROFILE = B169.AUTHORIZED_PROFILE
PROVENANCE_SCHEMA = B169.PROVENANCE_SCHEMA

FIXTURE_KINDS = ("authorized_existing_fixed_snapshot", "public_synthetic_git_ab")
SELECTED_CLASSES = ("search_no_hit", "search_unique")
CLASS_COUNTS = {"search_no_hit": 1, "search_unique": 2}
EXPECTED_LABELS = {
    "authorized_existing_fixed_snapshot": {
        "public_workload_id": "musl-146-fixed-3mount-mixed-v1",
        "pin_alias": "pin-current",
        "mount_aliases": ["repo-a", "repo-b", "repo-c"],
    },
    "public_synthetic_git_ab": {
        "public_workload_id": "public-synthetic-git-phase-v1",
        "pin_alias": "pin-a",
        "mount_aliases": ["fixture-mount-a"],
    },
}

DEFAULT_SEED = 171171
DEFAULT_NON_ASCII_RATIO = 0.25
DEFAULT_SYNTHETIC_FILES = 12
MIN_SYNTHETIC_FILES = 4
MAX_SYNTHETIC_FILES = 200
GROUPS = 3
MEASURED_REPEATS = 3
WARMUP_RUNS = 1
PROBE_TIMEOUT_S = 180
MAX_RUN_NS = PROBE_TIMEOUT_S * 1_000_000_000
MAX_DURATION_NS = B166.MAX_DURATION_NS
SCHEDULE = (
    ("baseline", "candidate"),
    ("candidate", "baseline"),
    ("baseline", "candidate"),
)
SYNTHETIC_SPECS = (
    {
        "id": "unique_case_sensitive",
        "category": "unique_hit_case_sensitive",
        "class": "search_unique",
        "slot": 0,
        "text": B166.UNIQUE_MARKER,
        "case_sensitive": True,
        "path_regex": None,
        "limit": 20,
    },
    {
        "id": "unicode_kelvin_positive",
        "category": "unicode_casefold_kelvin_positive",
        "class": "search_unique",
        "slot": 1,
        "text": "kelvin166marker",
        "case_sensitive": False,
        "path_regex": None,
        "limit": 20,
    },
    {
        "id": "case_sensitive_absent_no_hit",
        "category": "case_sensitive_absent_no_hit",
        "class": "search_no_hit",
        "slot": 0,
        "text": "no_such_171token",
        "case_sensitive": True,
        "path_regex": None,
        "limit": 20,
    },
)

PUBLIC_LIMITATIONS = [
    "Fixed existing Android17 three-repo musl snapshot single-read in-process phase attribution only; not a full-tree/Soong/deployment validation, mixed-read isolation test, or production SLO.",
    "Measurements are same-host warm single-process probe diagnostic observations; no cache drop, concurrency, cross-host or causal claims are made.",
    "Baseline and candidate probes are exact clean public commits 85401c0 and 976ccb6 built for x86_64-unknown-linux-musl with locked release provenance; no floating main or historical #164 reader binary is substituted.",
    "HTTP #169 end-to-end wall latency and the in-process probe wall latency are measured separately; their difference cannot be attributed to any single search phase.",
    "Phase timers are sequential non-overlapping elapsed buckets around existing search work; sum(phases) is checked to be <= metric wall + small tolerance, and residual_ns (wall - phase_sum) is reported separately rather than double-counted.",
    "content_read_bytes is logical captured content-pack bytes read via mmap, not filesystem or disk I/O bytes.",
    "The #166 probe schema v2 does not emit #168 candidate_order-specific work fields (candidate_order_full_scan_direct/rank_lookups/sorted_files); no such fields are fabricated or reported for either side, and candidate_order_ns is the only ordering phase evidence.",
    "The public synthetic fixture scale (when fixture_kind is public_synthetic_git_ab) is not the authorized Android17 snapshot or private AOSP; authorized mode scale is the fixed #146 public aggregate only.",
    "Paired normal-vs-instrumented wall observations are descriptive observer-overhead evidence only, never a pass threshold.",
    "In authorized mode the immutable format22 artifact, existing read-only copies and frozen #164 query/oracle/reference counts are reused without capture, index rebuild, HTTP server start, deployment or private repo access; private query/path/source/coordinate/pin/digest/URL/IP/raw-error data never enters this public report.",
    "Public report contains only public code/tool SHA-256 values, anonymous classes/slots, aggregate counts/scale, timings, status/identity/oracle/parity booleans and fixed text.",
]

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
    "events",
    "summary",
    "controls",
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
    "probe_binary_sha256",
    "static_elf",
    "musl_release",
    "probe_schema",
    "probe_schema_version",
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
    "measured_repeats_per_probe",
    "warmup_runs_per_probe",
    "schedule",
    "measurement_order",
    "probe_timeout_s",
    "single_read",
    "mixed_heavy_included",
}
QUERY_ORDER_ITEM_KEYS = {"class", "slot"}
EVENT_KEYS = {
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
    "oracle_ok",
    "normal_instrumented_parity_ok",
    "parity_ok",
}
EVENT_OUTCOME_KEYS = {
    "complete",
    "truncated",
    "degraded",
    "full_scan",
    "hits_returned",
}
SUMMARY_KEYS = {"baseline", "candidate", "by_group", "comparison", "parity"}
SUMMARY_SIDE_CLASS_KEYS = {
    "samples",
    "wall_ns",
    "normal_wall_ns",
    "residual_ns",
    "phase_sum_ns",
    "phase_ns",
    "observer_overhead",
    "counts",
    "outcome",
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
NS_STATS_KEYS = {"p50", "p95", "min", "max"}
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
CLASS_COMPARISON_KEYS = {
    "wall_ns",
    "normal_wall_ns",
    "residual_ns",
    "phase_sum_ns",
    "phase_ns",
}
PARITY_KEYS = {"all_classes_parity_ok", "by_class"}
CONTROL_KEYS = {
    "binary_identity_ok",
    "probe_identity_bound",
    "probe_schema_v2_ok",
    "normal_instrumented_parity_ok",
    "oracle_all_ok",
    "result_parity_ok",
    "schedule_interleaved_ok",
    "all_runs_bounded",
    "phase_sum_within_tolerance_ok",
    "wrong_pin_rejected",
    "probe_immutable_read_only",
    "redaction_self_check_ok",
}
REDACTION_KEYS = {"self_check_ok", "private_markers_checked"}
AUTHORIZED_ARTIFACT_KEYS = {
    "reused_existing_immutable_artifact",
    "index_rebuilt",
    "capture_performed",
    "probe_immutable_read_only",
    "reader_used_temporary_copy",
    "reader_copies_independent",
    "reader_copies_realpath_distinct",
    "reader_no_shared_hardlinks",
    "reader_matches_source_artifact",
    "artifact_identity_unchanged",
    "full_tree_fingerprint_unchanged",
    "no_wal_shm_current_created",
    "manifest_mounts_verified",
    "reference_report_validated",
    "reference_counts_matched",
}
SNAPSHOT_KEYS = {"files", "symbols", "refs", "mounts"}
GROUP_DELTAS_TOP_KEYS = {
    "schema",
    "schema_version",
    "tool",
    "tool_sha256",
    "kind",
    "source_report",
    "reference_report",
    "method",
    "descriptive_only",
    "unit",
    "by_class",
    "limitations",
}
GROUP_DELTA_SOURCE_KEYS = {
    "file",
    "sha256",
    "schema",
    "schema_version",
    "events",
    "tool_sha256",
}
GROUP_DELTA_REFERENCE_KEYS = {"file", "sha256"}
GROUP_DELTA_CLASS_KEYS = {"pairs_total", "groups"}
GROUP_DELTA_GROUP_KEYS = {"pairs", "metrics"}
GROUP_DELTA_METRICS_KEYS = {
    "wall_ns",
    "normal_wall_ns",
    "residual_ns",
    "phase_sum_ns",
    "phase_ns",
}
GROUP_DELTA_METRIC_NAMES = ("wall_ns", "normal_wall_ns", "residual_ns", "phase_sum_ns")
GROUP_DELTA_PAIR_METRIC_KEYS = {
    "baseline_p50_ns",
    "candidate_p50_ns",
    "delta_p50_ns",
    "ratio_p50",
    "paired_median_delta_ns",
    "min_pair_delta_ns",
    "max_pair_delta_ns",
    "delta_positive_pairs",
    "delta_negative_pairs",
    "delta_zero_pairs",
}
SYNTHETIC_FIXTURE_KEYS = {
    "synthetic_public",
    "files",
    "bytes",
    "non_ascii_files",
    "seed",
    "non_ascii_ratio",
    "manifest_sha256",
    "single_generation",
    "original_repo_unchanged",
    "git_index_unchanged",
    "index_tree_unchanged",
    "no_wal_shm_current_created",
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


def is_windows_reserved_name(name: str) -> bool:
    base = name.rstrip(" .").split(".", 1)[0].upper()
    if base in {"CON", "PRN", "AUX", "NUL"}:
        return True
    return re.fullmatch(r"(COM|LPT)[1-9]", base) is not None


def current_tool_sha256() -> str:
    data = Path(__file__).resolve().read_bytes().replace(b"\r\n", b"\n")
    return hashlib.sha256(data).hexdigest()


def _path_is_within(child: Path, parent: Path) -> bool:
    try:
        child.resolve().relative_to(parent.resolve())
        return True
    except (ValueError, OSError):
        return False


def _repo_root_if_present() -> Path | None:
    root = HERE.parent
    return root if (root / ".git").exists() else None


def output_guard(path_text: str, forbidden_roots: list[Path] | tuple[Path, ...] = ()) -> Path:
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
        return _create_temp_work_dir("openxref-171-work-", forbidden_roots), True
    path = Path(path_text)
    if not path.is_dir() or path.is_symlink():
        fail("workdir_missing", "private work directory missing or symlink")
    if any(_path_is_within(path.resolve(), Path(root)) for root in forbidden_roots):
        fail("output_inside_protected_tree", "refusing private work directory inside protected artifact/source/repo tree")
    return path.resolve(), False


def _reject_path_inside_roots(path: Path | None, roots: list[Path], context: str) -> None:
    if path is None:
        return
    resolved = path.absolute().resolve()
    for root in roots:
        if _path_is_within(resolved, root):
            fail("output_inside_protected_tree", f"refusing {context} path inside protected artifact/source/repo tree")


def _ensure_hex64(value: Any, context: str) -> str:
    if not isinstance(value, str) or re.fullmatch(r"[0-9a-f]{64}", value) is None:
        fail("binary_identity_mismatch", f"{context} must be lowercase hex64")
    return value


def _is_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _nonneg_int(value: Any, context: str, *, minimum: int = 0, maximum: int | None = None) -> int:
    if not _is_int(value) or value < minimum or (maximum is not None and value > maximum):
        fail("report_schema_invalid", f"{context} must be an integer in range")
    return int(value)


def _bounded_int(value: Any, context: str, *, maximum: int = MAX_DURATION_NS) -> int:
    return _nonneg_int(value, context, minimum=0, maximum=maximum)


def _probe_musl_markers(data: bytes) -> bool:
    lowered = data.lower()
    return (
        b"musl" in lowered
        or b"libc_start_main_stage2" in lowered
        or b"__libc_start_init" in lowered
    )


def inspect_probe_elf(path: Path) -> dict[str, Any]:
    elf = B169.inspect_elf_binary(path)
    try:
        data = path.read_bytes()
    except OSError:
        data = b""
    static_elf = bool(elf.get("elf64_x86_64") and elf.get("static_elf"))
    glibc_markers = bool(elf.get("glibc_markers"))
    musl_release = bool(
        static_elf
        and not glibc_markers
        and _probe_musl_markers(data)
    )
    return {
        "elf64_x86_64": bool(elf.get("elf64_x86_64")),
        "static_elf": static_elf,
        "glibc_markers": glibc_markers,
        "probe_musl_markers": bool(_probe_musl_markers(data)),
        "musl_release": musl_release,
    }


def probe_musl_release_ok(path: Path) -> bool:
    return bool(inspect_probe_elf(path)["musl_release"])


def full_tree_fingerprint(root: Path) -> dict[str, Any]:
    """Full-tree relative path + size + sha256 fingerprint (all files)."""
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


def _fingerprint_digest(fp: dict[str, Any]) -> str:
    return B164.canonical_digest(fp)


def _sidecar_or_current_changed(before: dict[str, Any], after: dict[str, Any]) -> bool:
    before_map = {item["rel"]: item for item in before["entries"]}
    after_map = {item["rel"]: item for item in after["entries"]}
    if set(before_map) != set(after_map):
        return True
    for rel, b in before_map.items():
        a = after_map[rel]
        if b != a:
            return True
        base = rel.rsplit("/", 1)[-1]
        if base in ("CURRENT", "index.sqlite", "index.sqlite-wal", "index.sqlite-shm"):
            if a["sha256"] != b["sha256"] or a["size"] != b["size"]:
                return True
    return False


# ---------------------------------------------------------------------------
# Probe payload validation / execution.
# ---------------------------------------------------------------------------


def _validate_probe_tool(tool: Any, *, expected_build_info: dict[str, Any] | None) -> dict[str, Any]:
    B166.check_exact_keys(tool, set(B166.BUILD_INFO_KEYS), "probe tool identity", "probe_identity_mismatch")
    if not isinstance(tool["version"], str) or not tool["version"]:
        fail("probe_identity_mismatch", "probe tool version invalid")
    if not isinstance(tool["commit"], str) or re.fullmatch(r"[0-9a-f]{40}", tool["commit"]) is None:
        fail("probe_identity_mismatch", "probe tool commit invalid")
    if tool["dirty"] != "false":
        fail("probe_identity_mismatch", "probe tool dirty must be false")
    if not _is_int(tool["index_format"]) or tool["index_format"] != AUTHORIZED_INDEX_FORMAT:
        fail("probe_identity_mismatch", "probe tool index_format must be 22")
    if expected_build_info is not None:
        if tool != expected_build_info:
            fail("probe_identity_mismatch", "probe tool build identity differs from exact expected identity")
    return dict(tool)


def validate_probe_payload(
    payload: Any,
    *,
    probe_sha256: str,
    snapshot: str,
    query: str,
    limit: int,
    repeats: int,
    warmup: int,
    expected_build_info: dict[str, Any] | None,
) -> tuple[dict[str, Any], dict[str, Any]]:
    """Validate probe JSON identity/schema/runs and return (normalized, meta)."""
    B166.check_exact_keys(payload, set(B166.PROBE_TOP_KEYS), "probe payload", "probe_identity_mismatch")
    if payload["schema"] != PROBE_SCHEMA or payload["schema_version"] != PROBE_SCHEMA_VERSION:
        fail("probe_identity_mismatch", "probe schema/version mismatch")
    if payload["kind"] != "openxref-search-phase-probe":
        fail("probe_identity_mismatch", "unexpected probe kind")
    tool = _validate_probe_tool(payload["tool"], expected_build_info=expected_build_info)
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
    if not _is_int(payload["warmup"]) or payload["warmup"] != int(warmup) or int(warmup) < B166.MIN_WARMUP:
        fail("probe_identity_mismatch", "probe echoed wrong warmup")
    if not _is_int(payload["repeats"]) or payload["repeats"] != int(repeats):
        fail("probe_identity_mismatch", "probe echoed wrong repeats")
    if payload["measurement_order"] != B166.MEASUREMENT_ORDER:
        fail("probe_identity_mismatch", "probe measurement_order mismatch")
    runs = payload["runs"]
    if not isinstance(runs, list) or len(runs) != int(repeats):
        fail("probe_identity_mismatch", "probe emitted wrong number of measured runs")
    counters = payload["counts"]
    B166.check_exact_keys(counters, set(COUNTER_FIELDS), "probe counts", "probe_failed")
    outcome = payload["outcome"]
    B166.check_exact_keys(outcome, set(B166.PROBE_OUTCOME_KEYS), "probe outcome", "probe_failed")
    if not isinstance(outcome.get("degraded"), bool):
        fail("probe_failed", "probe degraded flag invalid")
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
    normalized_runs: list[dict[str, Any]] = []
    for expected_index, run in enumerate(runs):
        B166.check_exact_keys(run, set(B166.PROBE_RUN_KEYS), "probe run", "probe_failed")
        if not _is_int(run["run"]) or run["run"] != expected_index:
            fail("probe_identity_mismatch", "probe run index/order mismatch")
        if not _is_int(run["wall_ns"]) or run["wall_ns"] < 0 or run["wall_ns"] > MAX_RUN_NS:
            fail("probe_failed", "probe run wall_ns invalid or out of bounded range")
        if not _is_int(run["normal_wall_ns"]) or run["normal_wall_ns"] < 0 or run["normal_wall_ns"] > MAX_RUN_NS:
            fail("probe_failed", "probe run normal_wall_ns invalid or out of bounded range")
        if run["hits_sha256"] != hits_digest:
            fail("probe_identity_mismatch", "probe run hits digest mismatch")
        B166.check_exact_keys(run["counts"], set(COUNTER_FIELDS), "probe run counts", "probe_failed")
        B166.check_exact_keys(run["outcome"], set(B166.PROBE_OUTCOME_KEYS), "probe run outcome", "probe_failed")
        if run["counts"] != counters or run["outcome"] != outcome:
            fail("probe_identity_mismatch", "probe run evidence disagrees with top-level evidence")
        B166.validate_phase_run(run, int(limit))
        for field in PHASE_FIELDS:
            if not _is_int(run["phase_ns"][field]) or run["phase_ns"][field] > MAX_RUN_NS:
                fail("probe_failed", "probe phase value out of bounded range")
        run_truncated = bool(run["outcome"]["truncated"])
        normalized_runs.append(
            {
                "run": expected_index,
                "wall_ns": int(run["wall_ns"]),
                "normal_wall_ns": int(run["normal_wall_ns"]),
                "phase_ns": {field: int(run["phase_ns"][field]) for field in PHASE_FIELDS},
                "phase_sum_ns": B166.phase_sum(run["phase_ns"]),
                "counts": dict(run["counts"]),
                "outcome": B166.page_envelope(int(limit), run_truncated, len(hits)),
                "hits_sha256": hits_digest,
            }
        )
    if outcome.get("hits_returned") != len(hits) or counters.get("hits_returned") != len(hits):
        fail("probe_failed", "probe hits count disagrees with outcome/counts")
    if counters.get("full_scan") != outcome.get("full_scan") or counters.get("truncated") != outcome.get("truncated"):
        fail("probe_failed", "probe counts flags disagree with outcome")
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
        "probe_outcome": dict(outcome),
        "probe_identity": {
            "schema": payload["schema"],
            "schema_version": payload["schema_version"],
            "probe_binary_sha256": probe_sha,
            "build_info": tool,
            "measurement_order": payload["measurement_order"],
        },
    }
    B166.validate_probe_phase_counters(observation, int(limit))
    meta = {
        "tool": tool,
        "probe_binary_sha256": probe_sha,
        "hits": hits,
        "hits_sha256": hits_digest,
        "counts": dict(counters),
        "outcome": dict(outcome),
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
        fail("probe_timeout", "search_phase_probe timed out")
    except OSError:
        fail("probe_failed", "failed to execute search_phase_probe")


def run_probe_measured(
    probe: Path,
    probe_sha256: str,
    index_dir: Path,
    snapshot: str,
    query: str,
    limit: int,
    *,
    expected_build_info: dict[str, Any] | None,
    repeats: int = MEASURED_REPEATS,
    warmup: int = WARMUP_RUNS,
    timeout: int = PROBE_TIMEOUT_S,
) -> tuple[dict[str, Any], dict[str, Any], str]:
    result = _run_probe_process(
        probe, index_dir, snapshot, query, limit, repeats, warmup, timeout=timeout
    )
    if result.returncode != 0:
        fail("probe_failed", f"search_phase_probe exited with status {result.returncode}")
    try:
        raw_text = result.stdout.decode("utf-8")
    except UnicodeDecodeError:
        fail("probe_failed", "search_phase_probe output was not valid UTF-8")
    try:
        payload = json.loads(raw_text)
    except json.JSONDecodeError:
        fail("probe_failed", "search_phase_probe did not emit valid JSON")
    observation, meta = validate_probe_payload(
        payload,
        probe_sha256=probe_sha256,
        snapshot=snapshot,
        query=query,
        limit=limit,
        repeats=repeats,
        warmup=warmup,
        expected_build_info=expected_build_info,
    )
    return payload, {"observation": observation, **meta}, raw_text


def run_probe_expect_wrong_pin_failure(
    probe: Path,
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
    valid_probe_json = False
    try:
        parsed = json.loads(result.stdout.decode("utf-8"))
        if isinstance(parsed, dict) and parsed.get("schema") == PROBE_SCHEMA:
            valid_probe_json = True
    except Exception:
        valid_probe_json = False
    if valid_probe_json:
        fail("wrong_pin_control_failed", "probe emitted a report for wrong snapshot pin")
    return True


# ---------------------------------------------------------------------------
# Synthetic fixture helpers.
# ---------------------------------------------------------------------------


def default_probe_path() -> Path:
    env = os.environ.get("XREF_PROBE_BIN", "")
    candidates: list[Path] = []
    if env:
        candidates.append(Path(env))
    candidates.extend(
        [
            HERE.parent / "target" / "release" / "examples" / "search_phase_probe.exe",
            HERE.parent / "target" / "release" / "examples" / "search_phase_probe",
        ]
    )
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    return candidates[0]


def default_xref_binary(args: argparse.Namespace) -> Path:
    explicit = getattr(args, "binary", "") or getattr(args, "baseline_binary", "")
    if explicit:
        return Path(explicit)
    env = os.environ.get("XREF_BIN", "")
    if env:
        return Path(env)
    for candidate in (
        HERE.parent / "target" / "release" / "xref.exe",
        HERE.parent / "target" / "release" / "xref",
    ):
        if candidate.is_file():
            return candidate
    return HERE.parent / "target" / "release" / "xref.exe"


def read_indexer_identity(binary: Path) -> dict[str, Any]:
    if not binary.is_file():
        fail("binary_not_found", "xref index binary not found")
    try:
        info = B164.read_build_info(str(binary))
    except BenchError:
        fail("binary_identity_mismatch", "xref index binary build-info failed")
    if info.get("dirty") != "false":
        fail("binary_identity_mismatch", "xref index binary is not clean")
    if info.get("index_format") != AUTHORIZED_INDEX_FORMAT:
        fail("binary_identity_mismatch", "xref index binary index_format must be 22")
    if re.fullmatch(r"[0-9a-f]{40}", str(info.get("commit", ""))) is None:
        fail("binary_identity_mismatch", "xref index binary commit invalid")
    return info


def read_synthetic_probe_identity(path: Path, side: str) -> dict[str, Any]:
    if not path.is_file():
        fail("binary_not_found", f"{side} probe binary not found")
    path = path.resolve()
    sha256 = B164.sha256_file(path)
    elf = inspect_probe_elf(path)
    return {
        "path": path,
        "sha256": sha256,
        "static_elf": bool(elf["static_elf"]),
        "musl_release": bool(elf["musl_release"]),
    }


def validate_authorized_provenance_data(
    data: Any, actual_sha256: str, side: str
) -> dict[str, Any]:
    expected_commit = BASELINE_COMMIT if side == "baseline" else CANDIDATE_COMMIT
    expected_info = {
        "code_commit": expected_commit,
        "version": AUTHORIZED_VERSION,
        "binary_sha256": actual_sha256,
    }
    return B169.validate_provenance_data(data, expected_info, side)


def read_authorized_probe_identity(
    path_text: str,
    side: str,
    provenance_text: str,
    expected_sha: str | None,
) -> dict[str, Any]:
    if not path_text:
        fail("binary_not_found", f"{side} probe binary path missing")
    path = Path(path_text)
    if not path.is_file():
        fail("binary_not_found", f"{side} probe binary not found")
    path = path.resolve()
    actual_sha = B164.sha256_file(path)
    if expected_sha is not None:
        if not isinstance(expected_sha, str) or re.fullmatch(r"[0-9a-f]{64}", expected_sha) is None:
            fail("binary_identity_mismatch", f"{side} expected probe sha256 malformed")
        if actual_sha != expected_sha:
            fail("binary_identity_mismatch", f"{side} probe binary sha256 does not match explicit expected digest")
    elf = inspect_probe_elf(path)
    if not elf["static_elf"] or not elf["musl_release"]:
        fail(
            "binary_identity_mismatch",
            f"authorized {side} probe must be static ELF x86_64 with probe musl markers and no glibc markers",
        )
    if not provenance_text:
        fail("build_provenance_missing", f"authorized mode requires --{side}-provenance")
    provenance_path = Path(provenance_text)
    if not provenance_path.is_file():
        fail("build_provenance_missing", f"{side} build provenance file missing")
    try:
        data = json.loads(provenance_path.read_text(encoding="utf-8"))
    except Exception:
        fail("build_provenance_invalid", f"{side} build provenance is not valid JSON")
    provenance = validate_authorized_provenance_data(data, actual_sha, side)
    expected_build_info = {
        "version": provenance["version"],
        "commit": provenance["code_commit"],
        "dirty": provenance["dirty"],
        "index_format": int(provenance["index_format"]),
    }
    return {
        "path": path,
        "sha256": actual_sha,
        "static_elf": bool(elf["static_elf"]),
        "musl_release": bool(elf["musl_release"]),
        "provenance": provenance,
        "expected_build_info": expected_build_info,
    }


def create_synthetic_fixture_and_index(
    index_binary: Path, work_dir: Path, size: int
) -> dict[str, Any]:
    if not _is_int(size) or not (MIN_SYNTHETIC_FILES <= size <= MAX_SYNTHETIC_FILES):
        fail(
            "bad_arguments",
            f"--synthetic-size must be in {MIN_SYNTHETIC_FILES}..={MAX_SYNTHETIC_FILES}",
        )
    read_indexer_identity(index_binary)
    repo = work_dir / "repo"
    repo.mkdir(parents=True, exist_ok=False)
    info = B166.generate_fixture(repo, size, DEFAULT_SEED, DEFAULT_NON_ASCII_RATIO)
    B166.create_git_fixture(repo)
    blobs = B166.read_git_blobs(repo)
    manifest_sha256 = B166.fixture_manifest_sha256(blobs)
    manifest_expected, bytes_expected, non_ascii_expected = B166.fixture_manifest_from_params(
        size, DEFAULT_SEED, DEFAULT_NON_ASCII_RATIO
    )
    if manifest_sha256 != manifest_expected or int(info["bytes"]) != bytes_expected or int(info["non_ascii_files"]) != non_ascii_expected:
        fail("fixture_failed", "synthetic fixture manifest/scale mismatch")
    repo_before = full_tree_fingerprint(repo)
    git_index_path = repo / ".git" / "index"
    git_index_before = B164.sha256_file(git_index_path) if git_index_path.is_file() else None
    index_dir = work_dir / "index"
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
        pin = (index_dir / "CURRENT").read_text(encoding="utf-8").strip()
    except OSError:
        fail("fixture_index_failed", "synthetic fixture CURRENT missing")
    if not pin:
        fail("fixture_index_failed", "synthetic fixture CURRENT is empty")
    public_info = B166.public_fixture_info({**info, "manifest_sha256": manifest_sha256})
    return {
        "repo": repo,
        "index_dir": index_dir,
        "pin": pin,
        "wrong_pin": "wrong-pin-171-synthetic-absent",
        "pin_a": pin,
        "blobs": blobs,
        "public_fixture": {
            "synthetic_public": True,
            "files": int(public_info["files"]),
            "bytes": int(public_info["bytes"]),
            "non_ascii_files": int(public_info["non_ascii_files"]),
            "seed": int(public_info["seed"]),
            "non_ascii_ratio": float(public_info["non_ascii_ratio"]),
            "manifest_sha256": str(public_info["manifest_sha256"]),
            "single_generation": True,
            "original_repo_unchanged": True,
            "git_index_unchanged": True,
            "index_tree_unchanged": True,
            "no_wal_shm_current_created": True,
        },
        "fixture_info": public_info,
        "repo_before": repo_before,
        "git_index_before": git_index_before,
        "index_before": full_tree_fingerprint(index_dir),
    }


def _synthetic_queries(fixture: dict[str, Any]) -> list[dict[str, Any]]:
    queries: list[dict[str, Any]] = []
    for spec in SYNTHETIC_SPECS:
        expected = B166.build_oracle(spec, fixture["blobs"])
        queries.append(
            {
                "class": spec["class"],
                "slot": int(spec["slot"]),
                "query": B166.query_string(spec),
                "limit": int(spec["limit"]),
                "spec": copy.deepcopy(spec),
                "oracle": expected,
            }
        )
    return queries


# ---------------------------------------------------------------------------
# Authorized workload/reference validation.
# ---------------------------------------------------------------------------


def validate_authorized_workload(config: Any, snapshot: str) -> list[dict[str, Any]]:
    if not isinstance(config, dict) or config.get("schema") != B164.CONFIG_SCHEMA:
        fail("config_invalid", "private workload config schema mismatch")
    selected_all = B169.validate_workload(config, "authorized_existing_fixed_snapshot")
    if not isinstance(snapshot, str) or not snapshot:
        fail("config_invalid", "authorized mode requires explicit non-empty --snapshot")
    if config.get("pin") != snapshot:
        fail("pin_mismatch", "private config pin does not match explicit --snapshot")
    search_queries = [q for q in selected_all if q["opcode"] in ("search_unique", "search_no_hit")]
    counts = {
        cls: sum(1 for q in search_queries if q["opcode"] == cls)
        for cls in ("search_unique", "search_no_hit")
    }
    if counts != CLASS_COUNTS:
        fail("config_invalid", "frozen workload must select exactly two search_unique and one search_no_hit queries")
    result: list[dict[str, Any]] = []
    class_slot = {"search_unique": 0, "search_no_hit": 0}
    for query in search_queries:
        opcode = query["opcode"]
        slot = class_slot[opcode]
        class_slot[opcode] += 1
        params = query["params"]
        if not isinstance(params, dict):
            fail("config_invalid", "selected search query params invalid")
        if "snapshot_id" in params:
            fail("config_invalid", "selected search query params must not embed snapshot_id")
        extra_keys = set(params.keys()) - {"q", "limit"}
        if extra_keys:
            fail(
                "probe_unsupported_parameter",
                "frozen search query uses params unsupported by search_phase_probe",
            )
        q_value = params.get("q")
        if not isinstance(q_value, str) or not q_value.strip():
            fail("config_invalid", "selected search query q must be a non-empty string")
        limit = params.get("limit")
        if not _is_int(limit) or not (1 <= limit <= 1000):
            fail("config_invalid", "selected search query limit must be in 1..=1000")
        oracle = query["oracle"]
        if not isinstance(oracle, dict) or oracle.get("kind") != opcode:
            fail("config_invalid", "selected search query oracle kind mismatch")
        if opcode == "search_unique":
            if oracle.get("expected_hits") != 1:
                fail("config_invalid", "search_unique oracle expected_hits must be 1")
            if not isinstance(oracle.get("path"), str) or not oracle["path"]:
                fail("config_invalid", "search_unique oracle path invalid")
            if not _is_int(oracle.get("start_line")) or oracle["start_line"] < 0:
                fail("config_invalid", "search_unique oracle start_line invalid")
            sha = oracle.get("text_sha256")
            if not isinstance(sha, str) or re.fullmatch(r"[0-9a-f]{64}", sha) is None:
                fail("config_invalid", "search_unique oracle text_sha256 invalid")
            if oracle.get("expected_complete", True) is not True or oracle.get("expected_truncated", False) is not False:
                fail("config_invalid", "search_unique oracle completeness must be complete=true/truncated=false")
        else:
            if "expected_hits" in oracle and oracle.get("expected_hits") != 0:
                fail("config_invalid", "search_no_hit oracle expected_hits must be 0")
            if oracle.get("expected_complete", True) is not True or oracle.get("expected_truncated", False) is not False:
                fail("config_invalid", "search_no_hit oracle completeness must be complete=true/truncated=false")
        if oracle.get("expected_outcome", "success") != "success":
            fail("config_invalid", "selected search oracle expected_outcome must be success")
        result.append(
            {
                "class": opcode,
                "slot": slot,
                "query": q_value,
                "limit": int(limit),
                "oracle": copy.deepcopy(oracle),
                "alias": query.get("alias"),
            }
        )
    return result


def _load_verified_reference_169(reference_path: str | Path) -> dict[str, Any]:
    path = Path(reference_path)
    if not path.is_file():
        fail("reference_report_missing", "#169 reference report file missing")
    try:
        data = path.read_bytes()
    except OSError:
        fail("reference_report_missing", "#169 reference report file missing")
    actual_sha = hashlib.sha256(data).hexdigest()
    if actual_sha != REFERENCE_169_SHA256:
        fail("reference_report_invalid", "#169 reference report SHA-256 does not match frozen archive hash")
    try:
        reference = json.loads(data.decode("utf-8"))
    except Exception:
        fail("reference_report_invalid", "#169 reference report is not valid JSON")
    try:
        B169.validate_public_report(reference, require_passed=True)
    except BenchError as exc:
        fail("reference_report_invalid", f"#169 reference report failed validation ({exc.code})")
    if reference.get("fixture_kind") != "authorized_existing_fixed_snapshot":
        fail("reference_report_invalid", "#169 reference report fixture kind mismatch")
    workload = reference.get("workload", {})
    labels = EXPECTED_LABELS["authorized_existing_fixed_snapshot"]
    for key in ("public_workload_id", "pin_alias", "mount_aliases"):
        if workload.get(key) != labels[key]:
            fail("reference_report_invalid", "#169 reference report workload labels mismatch")
    return reference


def load_reference_counts(reference_path: str) -> dict[tuple[str, str, int], dict[str, Any]]:
    if not reference_path:
        fail("reference_report_missing", "authorized mode requires --reference-report")
    reference = _load_verified_reference_169(reference_path)
    events = reference.get("events", [])
    expected: dict[tuple[str, str, int], dict[str, Any]] = {}
    fields = (
        "candidate_files",
        "scanned_files",
        "full_scan",
        "result_count",
        "response_complete",
        "response_truncated",
    )
    for cls in ("search_unique", "search_no_hit"):
        for side in ("baseline", "candidate"):
            for slot in range(CLASS_COUNTS[cls]):
                rows = [
                    e
                    for e in events
                    if e.get("side") == side and e.get("class") == cls and e.get("slot") == slot
                ]
                if not rows:
                    fail("reference_report_invalid", "#169 reference report missing frozen search events")
                first = {field: rows[0][field] for field in fields}
                if any({field: row[field] for field in fields} != first for row in rows):
                    fail("reference_report_invalid", "#169 reference report search counts not deterministic")
                expected[(side, cls, slot)] = first
    return expected


# ---------------------------------------------------------------------------
# Observation judges (oracle / reference).
# ---------------------------------------------------------------------------


def _judge_synthetic(
    q: dict[str, Any],
    observation: dict[str, Any],
    fixture: dict[str, Any],
) -> dict[str, Any]:
    spec = {
        "id": q["spec"]["id"],
        "category": q["spec"]["category"],
        "text": q["spec"]["text"],
        "case_sensitive": bool(q["spec"]["case_sensitive"]),
        "path_regex": q["spec"]["path_regex"],
        "limit": int(q["spec"]["limit"]),
    }
    oracle_result = B166.validate_query_observation(
        spec,
        observation,
        q["oracle"],
        fixture["fixture_info"],
        fixture["blobs"],
    )
    if oracle_result.get("passed") is not True:
        fail("oracle_mismatch", "synthetic probe observation failed oracle validation")
    return oracle_result


def _authorized_oracle_check(
    q: dict[str, Any],
    observation: dict[str, Any],
    payload: dict[str, Any],
    *,
    side: str,
    reference_counts: dict[tuple[str, str, int], dict[str, Any]],
    snapshot_aggregate: dict[str, Any],
) -> bool:
    cls = q["class"]
    slot = int(q["slot"])
    oracle = q["oracle"]
    hits = observation["hits"]
    counters = observation["counters"]
    raw_outcome = payload["outcome"]
    page_outcome = observation["outcome"]
    if raw_outcome["degraded"] is not False:
        fail("oracle_mismatch", "authorized probe outcome degraded must be false")
    if page_outcome["complete"] is not True or page_outcome["truncated"] is not False:
        fail("oracle_mismatch", "authorized frozen search must be complete and not truncated")
    if raw_outcome["candidate_files"] != counters["candidate_files"] or raw_outcome["scanned_files"] != counters["scanned_files"]:
        fail("oracle_mismatch", "authorized probe counts/outcome disagree")
    if raw_outcome["files_matched"] != counters["files_matched"] or raw_outcome["hits_returned"] != counters["hits_returned"]:
        fail("oracle_mismatch", "authorized probe counts/outcome disagree")
    if raw_outcome["full_scan"] is not counters["full_scan"] or raw_outcome["truncated"] is not counters["truncated"]:
        fail("oracle_mismatch", "authorized probe flags disagree")
    ref = reference_counts[(side, cls, slot)]
    if counters["candidate_files"] != ref["candidate_files"]:
        fail("reference_counts_mismatch", "probe candidate_files differs from #169 frozen reference")
    if counters["scanned_files"] != ref["scanned_files"]:
        fail("reference_counts_mismatch", "probe scanned_files differs from #169 frozen reference")
    if counters["full_scan"] is not ref["full_scan"]:
        fail("reference_counts_mismatch", "probe full_scan differs from #169 frozen reference")
    if counters["truncated"] is not ref["response_truncated"]:
        fail("reference_counts_mismatch", "probe truncated differs from #169 frozen reference")
    if raw_outcome["hits_returned"] != ref["result_count"]:
        fail("reference_counts_mismatch", "probe result count differs from #169 frozen reference")
    if page_outcome["complete"] is not ref["response_complete"]:
        fail("reference_counts_mismatch", "probe completeness differs from #169 frozen reference")
    if cls == "search_unique":
        expected_hits = int(oracle.get("expected_hits", 1))
        if expected_hits != 1 or len(hits) != 1:
            fail("oracle_mismatch", "authorized search_unique hit count differs from frozen oracle")
        hit = hits[0]
        if hit.get("path") != oracle.get("path"):
            fail("oracle_mismatch", "authorized search_unique hit path differs from frozen oracle")
        if hit.get("start_line") != oracle.get("start_line"):
            fail("oracle_mismatch", "authorized search_unique hit start_line differs from frozen oracle")
        text = hit.get("text")
        if not isinstance(text, str):
            fail("oracle_mismatch", "authorized search_unique hit text invalid")
        if hashlib.sha256(text.encode("utf-8")).hexdigest() != oracle.get("text_sha256"):
            fail("oracle_mismatch", "authorized search_unique hit text digest differs from frozen oracle")
        if counters["hits_returned"] != 1 or raw_outcome["hits_returned"] != 1 or counters["files_matched"] != 1:
            fail("oracle_mismatch", "authorized search_unique result count constraint failed")
        if ref["result_count"] != 1:
            fail("reference_counts_mismatch", "reference search_unique result_count must be 1")
    else:
        if hits != []:
            fail("oracle_mismatch", "authorized search_no_hit returned hits")
        if counters["hits_returned"] != 0 or raw_outcome["hits_returned"] != 0 or counters["files_matched"] != 0:
            fail("oracle_mismatch", "authorized search_no_hit result count constraint failed")
        if ref["result_count"] != 0:
            fail("reference_counts_mismatch", "reference search_no_hit result_count must be 0")
    # Authorized frozen finite-candidate constraints.
    if counters["full_scan"] is not False:
        fail("oracle_mismatch", "authorized frozen search must not be full_scan")
    if counters["candidate_files"] <= 0:
        fail("oracle_mismatch", "authorized frozen search candidate_files must be positive")
    if counters["scanned_files"] != counters["candidate_files"]:
        fail("oracle_mismatch", "authorized frozen complete search scanned_files must equal candidate_files")
    if counters["content_read_files"] > counters["scanned_files"]:
        fail("oracle_mismatch", "authorized probe content_read_files exceeds scanned_files")
    if counters["content_read_files"] != counters["scanned_files"]:
        fail("oracle_mismatch", "authorized complete search content_read_files must equal scanned_files")
    if counters["content_read_files"] != ref["scanned_files"]:
        fail("reference_counts_mismatch", "probe content_read_files differs from #169 frozen reference")
    if counters["content_read_files"] == 0 and counters["content_read_bytes"] != 0:
        fail("oracle_mismatch", "authorized probe zero content_read_files with non-zero bytes")
    if counters["content_read_files"] > 0 and counters["content_read_bytes"] <= 0:
        fail("oracle_mismatch", "authorized probe content_read_bytes must be positive for read files")
    if counters["non_ascii_superset_applied"] is not True:
        fail("oracle_mismatch", "authorized frozen search must apply non-ASCII superset")
    if counters["candidate_files"] > int(snapshot_aggregate["files"]):
        fail("oracle_mismatch", "authorized probe candidate_files exceeds snapshot files")
    if counters["non_ascii_files"] > int(snapshot_aggregate["files"]):
        fail("oracle_mismatch", "authorized probe non_ascii_files exceeds snapshot files")
    if ref["response_complete"] is not True or ref["response_truncated"] is not False:
        fail("reference_counts_mismatch", "reference frozen search event must be complete success")
    return True


# ---------------------------------------------------------------------------
# Measurement, events, pairing, summaries.
# ---------------------------------------------------------------------------


def _public_event_outcome(raw_outcome: dict[str, Any]) -> dict[str, Any]:
    return {
        "complete": not bool(raw_outcome["truncated"]),
        "truncated": bool(raw_outcome["truncated"]),
        "degraded": bool(raw_outcome["degraded"]),
        "full_scan": bool(raw_outcome["full_scan"]),
        "hits_returned": int(raw_outcome["hits_returned"]),
    }


def run_measurement(
    *,
    probes: dict[str, dict[str, Any]],
    indexes: dict[str, Path],
    snapshot: str,
    queries: list[dict[str, Any]],
    expected_tool: dict[str, dict[str, Any] | None],
    judge,
) -> tuple[list[dict[str, Any]], dict[str, Any]]:
    events: list[dict[str, Any]] = []
    private_events: list[dict[str, Any]] = []
    private_invocations: list[dict[str, Any]] = []
    hits_hashes: dict[tuple[str, str, int, int, int], str] = {}
    event_by_key: dict[tuple[int, str, str, int, int], dict[str, Any]] = {}
    sequence = 0
    invocation_index = 0
    for group in range(GROUPS):
        for side in SCHEDULE[group]:
            probe = probes[side]
            for q in queries:
                cls = q["class"]
                slot = int(q["slot"])
                payload, meta, raw_stdout = run_probe_measured(
                    probe["path"],
                    probe["sha256"],
                    indexes[side],
                    snapshot,
                    q["query"],
                    int(q["limit"]),
                    expected_build_info=expected_tool[side],
                    repeats=MEASURED_REPEATS,
                    warmup=WARMUP_RUNS,
                )
                if expected_tool[side] is None:
                    expected_tool[side] = dict(meta["tool"])
                elif meta["tool"] != expected_tool[side]:
                    fail("probe_identity_mismatch", "probe tool identity changed between invocations")
                observation = meta["observation"]
                oracle_result = judge(side, q, observation, payload)
                if oracle_result is not True and not (
                    isinstance(oracle_result, dict) and oracle_result.get("passed") is True
                ):
                    fail("oracle_mismatch", "probe observation failed oracle validation")
                public_outcome = _public_event_outcome(payload["outcome"])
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
                        "warmup": WARMUP_RUNS,
                        "repeats": MEASURED_REPEATS,
                        "returncode": 0,
                        "raw_stdout": raw_stdout,
                        "hits": copy.deepcopy(meta["hits"]),
                        "hits_sha256": hits_sha,
                        "counts": copy.deepcopy(meta["counts"]),
                        "outcome": copy.deepcopy(meta["outcome"]),
                    }
                )
                for run in observation["runs"]:
                    repeat = int(run["run"])
                    phase_ns = {field: int(run["phase_ns"][field]) for field in PHASE_FIELDS}
                    phase_total = int(B166.phase_sum(phase_ns))
                    wall_ns = int(run["wall_ns"])
                    residual_ns = wall_ns - phase_total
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
                        "phase_sum_ns": phase_total,
                        "residual_ns": residual_ns,
                        "counts": {field: run["counts"][field] for field in COUNTER_FIELDS},
                        "outcome": copy.deepcopy(public_outcome),
                        "oracle_ok": True,
                        "normal_instrumented_parity_ok": True,
                        "parity_ok": True,
                    }
                    events.append(event)
                    event_by_key[(group, side, cls, slot, repeat)] = event
                    hits_hashes[(side, cls, slot, group, repeat)] = hits_sha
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
                            "oracle": copy.deepcopy(oracle_result) if isinstance(oracle_result, dict) else {"passed": True},
                        }
                    )
                    sequence += 1
                invocation_index += 1

    # Baseline/candidate paired parity per group/class/slot/repeat.
    for group in range(GROUPS):
        for cls in SELECTED_CLASSES:
            for slot in range(CLASS_COUNTS[cls]):
                for repeat in range(MEASURED_REPEATS):
                    b = event_by_key[(group, "baseline", cls, slot, repeat)]
                    c = event_by_key[(group, "candidate", cls, slot, repeat)]
                    b_hits = hits_hashes[("baseline", cls, slot, group, repeat)]
                    c_hits = hits_hashes[("candidate", cls, slot, group, repeat)]
                    expected_parity = bool(
                        b["oracle_ok"] is True
                        and c["oracle_ok"] is True
                        and b["normal_instrumented_parity_ok"] is True
                        and c["normal_instrumented_parity_ok"] is True
                        and b["counts"] == c["counts"]
                        and b["outcome"] == c["outcome"]
                        and b_hits == c_hits
                    )
                    if not expected_parity:
                        fail(
                            "result_parity_failed",
                            f"baseline/candidate parity failed for class {cls} slot {slot}",
                        )
                    b["parity_ok"] = True
                    c["parity_ok"] = True

    # Cross-group determinism per side/class/slot (counts/outcome/hits digest).
    for side in ("baseline", "candidate"):
        for cls in SELECTED_CLASSES:
            for slot in range(CLASS_COUNTS[cls]):
                reference_pair = None
                for group in range(GROUPS):
                    for repeat in range(MEASURED_REPEATS):
                        event = event_by_key[(group, side, cls, slot, repeat)]
                        candidate_pair = (
                            event["counts"],
                            event["outcome"],
                            hits_hashes[(side, cls, slot, group, repeat)],
                        )
                        if reference_pair is None:
                            reference_pair = candidate_pair
                        elif candidate_pair != reference_pair:
                            fail(
                                "result_parity_failed",
                                f"probe results were non-deterministic for {side} class {cls} slot {slot}",
                            )
    private = {
        "events": private_events,
        "invocations": private_invocations,
    }
    return events, private


def _ns_stats(samples: list[int]) -> dict[str, int]:
    values = [int(v) for v in samples]
    if not values:
        fail("report_consistency_violation", "no timing samples")
    return {
        "p50": int(B166.median_int(values)),
        "p95": int(B166.percentile_nearest_rank(values, 95)),
        "min": min(values),
        "max": max(values),
    }


def summary_side_class(events: list[dict[str, Any]]) -> dict[str, Any]:
    if not events:
        fail("report_consistency_violation", "empty summary subset")
    wall_stats = _ns_stats([int(e["wall_ns"]) for e in events])
    normal_stats = _ns_stats([int(e["normal_wall_ns"]) for e in events])
    residual_stats = _ns_stats([int(e["residual_ns"]) for e in events])
    phase_sum_stats = _ns_stats([int(e["phase_sum_ns"]) for e in events])
    phase_stats = {}
    for field in PHASE_FIELDS:
        samples = [int(e["phase_ns"][field]) for e in events]
        phase_stats[field] = {
            "p50": int(B166.median_int(samples)),
            "p95": int(B166.percentile_nearest_rank(samples, 95)),
        }
    normal_p50 = normal_stats["p50"]
    observed_p50 = wall_stats["p50"]
    observer = {
        "normal_p50_ns": normal_p50,
        "instrumented_p50_ns": observed_p50,
        "delta_p50_ns": observed_p50 - normal_p50,
        "ratio_p50": round(observed_p50 / normal_p50, 6) if normal_p50 > 0 else None,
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
    oracle_ok_count = sum(1 for e in events if e["oracle_ok"] is True)
    normal_ok_count = sum(1 for e in events if e["normal_instrumented_parity_ok"] is True)
    parity_ok_count = sum(1 for e in events if e["parity_ok"] is True)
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
        "oracle_ok_count": oracle_ok_count,
        "oracle_fail_count": len(events) - oracle_ok_count,
        "oracle_all_ok": oracle_ok_count == len(events),
        "normal_parity_ok_count": normal_ok_count,
        "normal_parity_fail_count": len(events) - normal_ok_count,
        "normal_parity_all_ok": normal_ok_count == len(events),
        "parity_ok_count": parity_ok_count,
        "parity_fail_count": len(events) - parity_ok_count,
        "parity_all_ok": parity_ok_count == len(events),
    }


def compare_stat_pair(base: dict[str, Any], cand: dict[str, Any]) -> dict[str, Any]:
    def ratio(b: int, c: int) -> float | None:
        return round(c / b, 6) if b > 0 else None

    return {
        "baseline_p50": int(base["p50"]),
        "candidate_p50": int(cand["p50"]),
        "delta_p50": int(cand["p50"]) - int(base["p50"]),
        "ratio_p50": ratio(int(base["p50"]), int(cand["p50"])),
        "baseline_p95": int(base["p95"]),
        "candidate_p95": int(cand["p95"]),
        "delta_p95": int(cand["p95"]) - int(base["p95"]),
        "ratio_p95": ratio(int(base["p95"]), int(cand["p95"])),
    }


def class_comparison(base: dict[str, Any], cand: dict[str, Any]) -> dict[str, Any]:
    return {
        "wall_ns": compare_stat_pair(base["wall_ns"], cand["wall_ns"]),
        "normal_wall_ns": compare_stat_pair(base["normal_wall_ns"], cand["normal_wall_ns"]),
        "residual_ns": compare_stat_pair(base["residual_ns"], cand["residual_ns"]),
        "phase_sum_ns": compare_stat_pair(base["phase_sum_ns"], cand["phase_sum_ns"]),
        "phase_ns": {
            field: compare_stat_pair(base["phase_ns"][field], cand["phase_ns"][field])
            for field in PHASE_FIELDS
        },
    }


def build_summary(events: list[dict[str, Any]]) -> dict[str, Any]:
    summary: dict[str, Any] = {"baseline": {}, "candidate": {}, "by_group": {}, "comparison": {}, "parity": {}}
    for side in ("baseline", "candidate"):
        for cls in SELECTED_CLASSES:
            summary[side][cls] = summary_side_class(
                [e for e in events if e["side"] == side and e["class"] == cls]
            )
    for group in range(GROUPS):
        summary["by_group"][str(group)] = {"baseline": {}, "candidate": {}}
        for side in ("baseline", "candidate"):
            for cls in SELECTED_CLASSES:
                summary["by_group"][str(group)][side][cls] = summary_side_class(
                    [
                        e
                        for e in events
                        if e["group"] == group and e["side"] == side and e["class"] == cls
                    ]
                )
    for cls in SELECTED_CLASSES:
        summary["comparison"][cls] = class_comparison(
            summary["baseline"][cls], summary["candidate"][cls]
        )
    by_class = {}
    for cls in SELECTED_CLASSES:
        subset = [e for e in events if e["class"] == cls]
        by_class[cls] = bool(subset) and all(e["parity_ok"] is True for e in subset)
    summary["parity"] = {
        "all_classes_parity_ok": all(by_class.values()),
        "by_class": by_class,
    }
    return summary


def _exact_median_ns(values: list[int]) -> int | float:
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


def _pair_metric_stats(base_values: list[int], cand_values: list[int]) -> dict[str, Any]:
    if len(base_values) != len(cand_values) or not base_values:
        fail("report_consistency_violation", "matched pair sample counts invalid")
    base_p50 = int(B166.median_int(base_values))
    cand_p50 = int(B166.median_int(cand_values))
    deltas = [int(c) - int(b) for b, c in zip(base_values, cand_values)]
    return {
        "baseline_p50_ns": base_p50,
        "candidate_p50_ns": cand_p50,
        "delta_p50_ns": cand_p50 - base_p50,
        "ratio_p50": round(cand_p50 / base_p50, 6) if base_p50 > 0 else None,
        "paired_median_delta_ns": _exact_median_ns(deltas),
        "min_pair_delta_ns": min(deltas),
        "max_pair_delta_ns": max(deltas),
        "delta_positive_pairs": sum(1 for delta in deltas if delta > 0),
        "delta_negative_pairs": sum(1 for delta in deltas if delta < 0),
        "delta_zero_pairs": sum(1 for delta in deltas if delta == 0),
    }


def build_group_deltas_report(source_report: dict[str, Any]) -> dict[str, Any]:
    events = source_report.get("events") if isinstance(source_report, dict) else None
    if not isinstance(events, list):
        fail("report_consistency_violation", "source report events missing for group matched deltas")
    by_class: dict[str, Any] = {}
    for cls in SELECTED_CLASSES:
        expected_keys = {
            (slot, repeat)
            for slot in range(CLASS_COUNTS[cls])
            for repeat in range(MEASURED_REPEATS)
        }
        groups_obj: dict[str, Any] = {}
        for group in range(GROUPS):
            base_map: dict[tuple[int, int], dict[str, Any]] = {}
            cand_map: dict[tuple[int, int], dict[str, Any]] = {}
            for event in events:
                if event.get("class") != cls or event.get("group") != group:
                    continue
                key = (int(event.get("slot", -1)), int(event.get("repeat", -1)))
                if event.get("side") == "baseline":
                    base_map[key] = event
                elif event.get("side") == "candidate":
                    cand_map[key] = event
            if set(base_map) != expected_keys or set(cand_map) != expected_keys:
                fail("report_consistency_violation", "source report lacks matched baseline/candidate pairs")
            pairs = [(base_map[key], cand_map[key]) for key in sorted(expected_keys)]
            metrics: dict[str, Any] = {}
            for name in GROUP_DELTA_METRIC_NAMES:
                metrics[name] = _pair_metric_stats(
                    [int(b[name]) for b, _ in pairs],
                    [int(c[name]) for _, c in pairs],
                )
            metrics["phase_ns"] = {
                field: _pair_metric_stats(
                    [int(b["phase_ns"][field]) for b, _ in pairs],
                    [int(c["phase_ns"][field]) for _, c in pairs],
                )
                for field in PHASE_FIELDS
            }
            groups_obj[str(group)] = {"pairs": len(pairs), "metrics": metrics}
        by_class[cls] = {
            "pairs_total": CLASS_COUNTS[cls] * MEASURED_REPEATS * GROUPS,
            "groups": groups_obj,
        }
    return {
        "schema": GROUP_DELTAS_SCHEMA,
        "schema_version": GROUP_DELTAS_SCHEMA_VERSION,
        "tool": TOOL,
        "tool_sha256": current_tool_sha256(),
        "kind": GROUP_DELTAS_KIND,
        "source_report": {
            "file": SOURCE_171_RELATIVE,
            "sha256": SOURCE_171_SHA256,
            "schema": source_report.get("schema"),
            "schema_version": source_report.get("schema_version"),
            "events": len(events),
            "tool_sha256": source_report.get("tool_sha256"),
        },
        "reference_report": {"file": REFERENCE_169_RELATIVE, "sha256": REFERENCE_169_SHA256},
        "method": GROUP_DELTAS_METHOD,
        "descriptive_only": True,
        "unit": "nanoseconds",
        "by_class": by_class,
        "limitations": list(GROUP_DELTAS_LIMITATIONS),
    }


def phase_tolerance_ns(wall_ns: int) -> int:
    return max(1000, int(wall_ns) // 1000)


def _all_events_bounded(events: list[dict[str, Any]], probe_timeout_s: int) -> bool:
    bound = int(probe_timeout_s) * 1_000_000_000
    try:
        for e in events:
            if int(e["wall_ns"]) > bound or int(e["normal_wall_ns"]) > bound:
                return False
            if any(int(e["phase_ns"][f]) > bound for f in PHASE_FIELDS):
                return False
        return True
    except Exception:
        return False


def _all_phase_sum_within_tolerance(events: list[dict[str, Any]]) -> bool:
    try:
        for e in events:
            wall = int(e["wall_ns"])
            total = sum(int(e["phase_ns"][f]) for f in PHASE_FIELDS)
            if total > wall + phase_tolerance_ns(wall):
                return False
        return True
    except Exception:
        return False


def _public_binary_info(
    probe: dict[str, Any], tool_info: dict[str, Any], expected_build_info: dict[str, Any] | None
) -> dict[str, Any]:
    tool = dict(tool_info)
    if expected_build_info is not None and tool != expected_build_info:
        fail("probe_identity_mismatch", "probe runtime tool identity differs from pre-run provenance identity")
    return {
        "code_commit": tool["commit"],
        "version": tool["version"],
        "index_format": int(tool["index_format"]),
        "dirty": tool["dirty"],
        "probe_binary_sha256": probe["sha256"],
        "static_elf": bool(probe["static_elf"]),
        "musl_release": bool(probe["musl_release"]),
        "probe_schema": PROBE_SCHEMA,
        "probe_schema_version": PROBE_SCHEMA_VERSION,
    }


def _build_report(
    *,
    fixture_kind: str,
    baseline_info: dict[str, Any],
    candidate_info: dict[str, Any],
    query_order: list[tuple[str, int]],
    events: list[dict[str, Any]],
    controls: dict[str, bool],
    tool_sha256: str,
    extra: dict[str, Any],
) -> dict[str, Any]:
    labels = EXPECTED_LABELS[fixture_kind]
    summary = build_summary(events)
    environment = {
        "os_family": platform.system(),
        "os_arch": platform.machine(),
        "python": sys.version.split()[0],
        "cpu_logical": int(os.cpu_count() or 1),
    }
    workload = {
        "public_workload_id": labels["public_workload_id"],
        "pin_alias": labels["pin_alias"],
        "mount_aliases": list(labels["mount_aliases"]),
        "selected_classes": sorted(SELECTED_CLASSES),
        "class_counts": dict(CLASS_COUNTS),
        "query_order": [{"class": cls, "slot": slot} for cls, slot in query_order],
        "groups": GROUPS,
        "measured_repeats_per_probe": MEASURED_REPEATS,
        "warmup_runs_per_probe": WARMUP_RUNS,
        "schedule": [list(row) for row in SCHEDULE],
        "measurement_order": B166.MEASUREMENT_ORDER,
        "probe_timeout_s": PROBE_TIMEOUT_S,
        "single_read": True,
        "mixed_heavy_included": False,
    }
    controls_all = all(controls.get(k) is True for k in CONTROL_KEYS)
    events_all = all(
        e["oracle_ok"] is True
        and e["normal_instrumented_parity_ok"] is True
        and e["parity_ok"] is True
        for e in events
    )
    status = "passed" if (controls_all and events_all) else "failed"
    report = {
        "schema": SCHEMA,
        "schema_version": SCHEMA_VERSION,
        "tool": TOOL,
        "tool_sha256": tool_sha256,
        "kind": KIND,
        "fixture_kind": fixture_kind,
        "status": status,
        "baseline": baseline_info,
        "candidate": candidate_info,
        "environment": environment,
        "workload": workload,
        "events": events,
        "summary": summary,
        "controls": {key: bool(controls.get(key) is True) for key in sorted(CONTROL_KEYS)},
        "redaction": {"self_check_ok": True, "private_markers_checked": 1},
        "limitations": list(PUBLIC_LIMITATIONS),
    }
    report.update(extra)
    return report


def _compute_controls(
    events: list[dict[str, Any]],
    *,
    binary_identity_ok: bool,
    probe_identity_bound: bool,
    probe_schema_v2_ok: bool,
    wrong_pin_rejected: bool,
    probe_immutable_read_only: bool,
    redaction_self_check_ok: bool = True,
) -> dict[str, bool]:
    return {
        "binary_identity_ok": bool(binary_identity_ok),
        "probe_identity_bound": bool(probe_identity_bound),
        "probe_schema_v2_ok": bool(probe_schema_v2_ok),
        "normal_instrumented_parity_ok": bool(all(e["normal_instrumented_parity_ok"] is True for e in events)),
        "oracle_all_ok": bool(all(e["oracle_ok"] is True for e in events)),
        "result_parity_ok": bool(all(e["parity_ok"] is True for e in events)),
        "schedule_interleaved_ok": True,
        "all_runs_bounded": bool(_all_events_bounded(events, PROBE_TIMEOUT_S)),
        "phase_sum_within_tolerance_ok": bool(_all_phase_sum_within_tolerance(events)),
        "wrong_pin_rejected": bool(wrong_pin_rejected),
        "probe_immutable_read_only": bool(probe_immutable_read_only),
        "redaction_self_check_ok": bool(redaction_self_check_ok),
    }


# ---------------------------------------------------------------------------
# Synthetic / authorized flows.
# ---------------------------------------------------------------------------


def _run_synthetic(args: argparse.Namespace, tool_sha: str) -> tuple[dict[str, Any], dict[str, Any]]:
    repo_root = _repo_root_if_present()
    base_protected = [repo_root] if repo_root is not None else []
    out_path = output_guard(args.out, base_protected)
    private_path = output_guard(args.private_out, base_protected) if args.private_out else None
    if private_path is not None and private_path.resolve() == out_path.resolve():
        fail("output_exists", "public and private output paths must differ")
    baseline_probe_text = args.baseline_probe or args.candidate_probe
    candidate_probe_text = args.candidate_probe or args.baseline_probe
    if not baseline_probe_text or not candidate_probe_text:
        default_probe = default_probe_path()
        baseline_probe_text = baseline_probe_text or str(default_probe)
        candidate_probe_text = candidate_probe_text or str(default_probe)
    xref_binary = default_xref_binary(args)
    baseline_probe = read_synthetic_probe_identity(Path(baseline_probe_text), "baseline")
    candidate_probe = read_synthetic_probe_identity(Path(candidate_probe_text), "candidate")
    size = getattr(args, "synthetic_size", DEFAULT_SYNTHETIC_FILES)
    if not _is_int(size):
        fail("bad_arguments", "--synthetic-size must be an integer")
    work = _create_temp_work_dir("openxref-171-synth-", base_protected)
    try:
        _reject_path_inside_roots(out_path, [work], "public output")
        _reject_path_inside_roots(private_path, [work], "private evidence")
        fixture = create_synthetic_fixture_and_index(xref_binary, work, size)
        queries = _synthetic_queries(fixture)
        expected_tool: dict[str, dict[str, Any] | None] = {"baseline": None, "candidate": None}
        probes = {"baseline": baseline_probe, "candidate": candidate_probe}
        indexes = {"baseline": fixture["index_dir"], "candidate": fixture["index_dir"]}

        def judge(side: str, q: dict[str, Any], observation: dict[str, Any], payload: dict[str, Any]):
            return _judge_synthetic(q, observation, fixture)

        events, private = run_measurement(
            probes=probes,
            indexes=indexes,
            snapshot=fixture["pin"],
            queries=queries,
            expected_tool=expected_tool,
            judge=judge,
        )
        if expected_tool["baseline"] is None or expected_tool["candidate"] is None:
            fail("probe_identity_mismatch", "probe runtime tool identity was not observed")
        wrong_pin_rejected = run_probe_expect_wrong_pin_failure(
            baseline_probe["path"],
            fixture["index_dir"],
            fixture["wrong_pin"],
            queries[0]["query"],
            queries[0]["limit"],
        )
        # Probe binaries and original repo/index must be unchanged.
        for side, probe in probes.items():
            if B164.sha256_file(probe["path"]) != probe["sha256"]:
                fail("binary_identity_mismatch", f"{side} probe binary changed during run")
        index_after = full_tree_fingerprint(fixture["index_dir"])
        repo_after = full_tree_fingerprint(fixture["repo"])
        git_index_after = (
            B164.sha256_file(fixture["repo"] / ".git" / "index")
            if (fixture["repo"] / ".git" / "index").is_file()
            else None
        )
        index_unchanged = _fingerprint_digest(fixture["index_before"]) == _fingerprint_digest(index_after)
        no_sidecar_changes = not _sidecar_or_current_changed(fixture["index_before"], index_after)
        repo_unchanged = _fingerprint_digest(fixture["repo_before"]) == _fingerprint_digest(repo_after)
        git_index_unchanged = fixture["git_index_before"] == git_index_after and git_index_after is not None
        if not (index_unchanged and no_sidecar_changes and repo_unchanged and git_index_unchanged):
            fail("artifact_identity_changed", "synthetic original repo/.git/index or probe index tree changed during run")
        fixture_public = dict(fixture["public_fixture"])
        fixture_public.update(
            {
                "original_repo_unchanged": bool(repo_unchanged),
                "git_index_unchanged": bool(git_index_unchanged),
                "index_tree_unchanged": bool(index_unchanged),
                "no_wal_shm_current_created": bool(no_sidecar_changes),
            }
        )
        baseline_info = _public_binary_info(baseline_probe, expected_tool["baseline"], None)
        candidate_info = _public_binary_info(candidate_probe, expected_tool["candidate"], None)
        query_order = [(q["class"], q["slot"]) for q in queries]
        controls = _compute_controls(
            events,
            binary_identity_ok=True,
            probe_identity_bound=True,
            probe_schema_v2_ok=True,
            wrong_pin_rejected=bool(wrong_pin_rejected),
            probe_immutable_read_only=bool(index_unchanged and no_sidecar_changes),
            redaction_self_check_ok=True,
        )
        report = _build_report(
            fixture_kind="public_synthetic_git_ab",
            baseline_info=baseline_info,
            candidate_info=candidate_info,
            query_order=query_order,
            events=events,
            controls=controls,
            tool_sha256=tool_sha,
            extra={"fixture": fixture_public},
        )
        forbidden: set[str] = {
            fixture["pin"],
            fixture["wrong_pin"],
            str(fixture["repo"]),
            str(fixture["index_dir"]),
            str(work),
            str(Path(baseline_probe_text).resolve()),
            str(Path(candidate_probe_text).resolve()),
            str(xref_binary.resolve()),
            "127.0.0.1",
            "http://",
            "https://",
            "case:yes",
        }
        if args.private_out:
            forbidden.add(str(Path(args.private_out).resolve()))
        for spec in SYNTHETIC_SPECS:
            forbidden.add(spec["text"])
            forbidden.add(spec["category"])
        for q in queries:
            forbidden.add(q["query"])
        forbidden = {m for m in forbidden if isinstance(m, str) and len(m) >= 4}
        redaction = _redaction_check(report, forbidden)
        report["redaction"] = redaction
        report["controls"]["redaction_self_check_ok"] = True
        controls["redaction_self_check_ok"] = True
        report["status"] = "passed" if all(report["controls"].get(k) is True for k in CONTROL_KEYS) else "failed"
        validate_public_report(report, require_passed=True)
        private_evidence = {
            "schema": PRIVATE_SCHEMA,
            "fixture_kind": "public_synthetic_git_ab",
            "tool": TOOL,
            "tool_sha256": tool_sha,
            "pin": fixture["pin"],
            "wrong_pin": fixture["wrong_pin"],
            "workload_selection": {
                "classes": sorted(SELECTED_CLASSES),
                "counts": dict(CLASS_COUNTS),
                "query_order": [{"class": cls, "slot": slot} for cls, slot in query_order],
            },
            "queries": [
                {
                    "class": q["class"],
                    "slot": q["slot"],
                    "query": q["query"],
                    "limit": q["limit"],
                    "spec": q["spec"],
                    "oracle": q["oracle"],
                }
                for q in queries
            ],
            "probe_identities": {
                "baseline": {k: str(v) for k, v in baseline_probe.items()},
                "candidate": {k: str(v) for k, v in candidate_probe.items()},
            },
            "fixture": {**fixture_public, "repo_path": str(fixture["repo"]), "index_path": str(fixture["index_dir"])},
            "wrong_pin_control": {"rejected": True},
            "invocations": private["invocations"],
            "events": private["events"],
        }
        write_json_new(out_path, report)
        if private_path is not None:
            write_json_new(private_path, private_evidence, private=True)
        return report, private_evidence
    finally:
        shutil.rmtree(work, ignore_errors=True)


def _redaction_check(report: dict[str, Any], forbidden: set[str]) -> dict[str, Any]:
    try:
        result = B164.redaction_self_check(report, forbidden)
    except BenchError as exc:
        fail("redaction_self_check_failed", exc.message)
    return {
        "self_check_ok": True,
        "private_markers_checked": max(1, int(result.get("private_markers_checked", len(forbidden)))),
    }


def _run_authorized(args: argparse.Namespace, tool_sha: str) -> tuple[dict[str, Any], dict[str, Any]]:
    for attr in ("config", "baseline_probe", "candidate_probe", "baseline_index", "candidate_index", "identity_index", "snapshot"):
        if not getattr(args, attr, ""):
            fail("config_invalid", f"authorized mode requires --{attr.replace('_', '-')}")
    if not getattr(args, "reference_report", ""):
        fail("reference_report_missing", "authorized mode requires --reference-report")
    config_path = Path(args.config)
    if not config_path.is_file():
        fail("config_invalid", "private workload config file missing")
    try:
        config = json.loads(config_path.read_text(encoding="utf-8"))
    except Exception:
        fail("config_invalid", "private workload config is not valid JSON")
    snapshot = str(args.snapshot)
    queries = validate_authorized_workload(config, snapshot)
    reference_counts = load_reference_counts(args.reference_report)

    source = Path(args.identity_index)
    base_copy = Path(args.baseline_index)
    cand_copy = Path(args.candidate_index)
    for name, path in (("identity", source), ("baseline", base_copy), ("candidate", cand_copy)):
        if not path.is_dir() or path.is_symlink():
            fail("artifact_invalid", f"{name} index path missing or not a real directory")
    repo_root = _repo_root_if_present()
    protected_roots = [source, base_copy, cand_copy]
    if repo_root is not None:
        protected_roots.append(repo_root)
    out_path = output_guard(args.out, protected_roots)
    private_path = output_guard(args.private_out, protected_roots) if args.private_out else None
    if private_path is not None and private_path.resolve() == out_path.resolve():
        fail("output_exists", "public and private output paths must differ")
    work_dir, created_work = ensure_private_work_dir(args.work_dir, protected_roots)
    _reject_path_inside_roots(out_path, [work_dir], "public output")
    _reject_path_inside_roots(private_path, [work_dir], "private evidence")
    try:
        baseline_probe = read_authorized_probe_identity(
            args.baseline_probe,
            "baseline",
            args.baseline_provenance or "",
            args.expect_baseline_probe_sha256,
        )
        candidate_probe = read_authorized_probe_identity(
            args.candidate_probe,
            "candidate",
            args.candidate_provenance or "",
            args.expect_candidate_probe_sha256,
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
            fail("artifact_aggregate_mismatch", "manifest mount count differs from frozen workload mount aliases")
        if {k: manifest_identity[k] for k in ("files", "symbols", "refs")} != AUTHORIZED_SNAPSHOT_FIXED_SCALE or manifest_identity["mounts"] != len(EXPECTED_LABELS["authorized_existing_fixed_snapshot"]["mount_aliases"]):
            fail("artifact_aggregate_mismatch", "manifest scale/mounts differ from fixed #146 public aggregate")
        snapshot_aggregate = dict(manifest_identity)
        source_before = B169._validate_artifact_before(
            source, {"baseline": base_copy, "candidate": cand_copy}
        )
        full_before = {
            "source": full_tree_fingerprint(source),
            "baseline": full_tree_fingerprint(base_copy),
            "candidate": full_tree_fingerprint(cand_copy),
        }
        B169._check_resources_preflight(base_copy, config)
        expected_tool = {
            "baseline": dict(baseline_probe["expected_build_info"]),
            "candidate": dict(candidate_probe["expected_build_info"]),
        }
        probes = {"baseline": baseline_probe, "candidate": candidate_probe}
        indexes = {"baseline": base_copy, "candidate": cand_copy}

        def judge(side: str, q: dict[str, Any], observation: dict[str, Any], payload: dict[str, Any]):
            return _authorized_oracle_check(
                q,
                observation,
                payload,
                side=side,
                reference_counts=reference_counts,
                snapshot_aggregate=snapshot_aggregate,
            )

        events, private = run_measurement(
            probes=probes,
            indexes=indexes,
            snapshot=snapshot,
            queries=queries,
            expected_tool=expected_tool,
            judge=judge,
        )
        # Wrong-pin control on the baseline probe/copy (immutable; produces no report).
        wrong_pin = str(config.get("wrong_pin", ""))
        if not wrong_pin or wrong_pin == snapshot:
            fail("config_invalid", "private workload config wrong_pin invalid")
        wrong_pin_rejected = run_probe_expect_wrong_pin_failure(
            baseline_probe["path"],
            base_copy,
            wrong_pin,
            queries[0]["query"],
            queries[0]["limit"],
        )
        for side, probe in probes.items():
            if B164.sha256_file(probe["path"]) != probe["sha256"]:
                fail("binary_identity_mismatch", f"{side} probe binary changed during run")
        full_after = {
            "source": full_tree_fingerprint(source),
            "baseline": full_tree_fingerprint(base_copy),
            "candidate": full_tree_fingerprint(cand_copy),
        }
        full_unchanged = all(
            _fingerprint_digest(full_before[name]) == _fingerprint_digest(full_after[name])
            for name in ("source", "baseline", "candidate")
        )
        no_sidecar_changes = all(
            not _sidecar_or_current_changed(full_before[name], full_after[name])
            for name in ("source", "baseline", "candidate")
        )
        after = B169._validate_artifact_after(
            source, {"baseline": base_copy, "candidate": cand_copy}, source_before
        )
        if not (
            full_unchanged
            and no_sidecar_changes
            and after["artifact_identity_unchanged"]
            and after["reader_matches_source_artifact"]
        ):
            fail("artifact_identity_changed", "source artifact or reader copy identity changed during run")
        artifact_public = {
            "reused_existing_immutable_artifact": True,
            "index_rebuilt": False,
            "capture_performed": False,
            "probe_immutable_read_only": bool(no_sidecar_changes),
            "reader_used_temporary_copy": bool(reader_layout["reader_copies_realpath_distinct"]),
            "reader_copies_independent": bool(reader_layout["reader_copies_independent"]),
            "reader_copies_realpath_distinct": bool(reader_layout["reader_copies_realpath_distinct"]),
            "reader_no_shared_hardlinks": bool(reader_layout["reader_no_shared_hardlinks"]),
            "reader_matches_source_artifact": bool(after["reader_matches_source_artifact"]),
            "artifact_identity_unchanged": bool(after["artifact_identity_unchanged"]),
            "full_tree_fingerprint_unchanged": bool(full_unchanged),
            "no_wal_shm_current_created": bool(no_sidecar_changes),
            "manifest_mounts_verified": True,
            "reference_report_validated": True,
            "reference_counts_matched": True,
        }
        baseline_info = _public_binary_info(
            baseline_probe, expected_tool["baseline"], baseline_probe["expected_build_info"]
        )
        candidate_info = _public_binary_info(
            candidate_probe, expected_tool["candidate"], candidate_probe["expected_build_info"]
        )
        query_order = [(q["class"], q["slot"]) for q in queries]
        controls = _compute_controls(
            events,
            binary_identity_ok=True,
            probe_identity_bound=True,
            probe_schema_v2_ok=True,
            wrong_pin_rejected=bool(wrong_pin_rejected),
            probe_immutable_read_only=bool(full_unchanged and no_sidecar_changes),
            redaction_self_check_ok=True,
        )
        report = _build_report(
            fixture_kind="authorized_existing_fixed_snapshot",
            baseline_info=baseline_info,
            candidate_info=candidate_info,
            query_order=query_order,
            events=events,
            controls=controls,
            tool_sha256=tool_sha,
            extra={"artifact": artifact_public, "snapshot_aggregate": snapshot_aggregate},
        )
        extras = [
            snapshot,
            wrong_pin,
            str(source),
            str(base_copy),
            str(cand_copy),
            str(config_path),
            str(args.reference_report) if getattr(args, "reference_report", "") else "",
            str(Path(args.baseline_probe).resolve()),
            str(Path(args.candidate_probe).resolve()),
            str(Path(args.baseline_provenance).resolve()) if args.baseline_provenance else "",
            str(Path(args.candidate_provenance).resolve()) if args.candidate_provenance else "",
            str(work_dir),
            *([str(Path(args.private_out).resolve())] if args.private_out else []),
        ]
        # Scan only the private markers belonging to this attribution's
        # selected workload classes (plus pins/paths/binaries/evidence), not
        # unrelated file_window/heavy oracle source lines whose ordinary
        # English words can collide with fixed public schema keys such as
        # "hits_returned"/"workload".
        forbidden_config = {
            key: value
            for key, value in config.items()
            if key not in ("light_queries", "heavy_query")
        }
        forbidden_config["light_queries"] = [
            query
            for query in config.get("light_queries", [])
            if isinstance(query, dict) and query.get("opcode") in SELECTED_CLASSES
        ]
        forbidden = B169._collect_extra_forbidden(forbidden_config, [x for x in extras if x])
        redaction = _redaction_check(report, forbidden)
        report["redaction"] = redaction
        report["controls"]["redaction_self_check_ok"] = True
        controls["redaction_self_check_ok"] = True
        report["status"] = "passed" if all(report["controls"].get(k) is True for k in CONTROL_KEYS) else "failed"
        validate_public_report(report, require_passed=True)
        private_evidence = {
            "schema": PRIVATE_SCHEMA,
            "fixture_kind": "authorized_existing_fixed_snapshot",
            "tool": TOOL,
            "tool_sha256": tool_sha,
            "pin": snapshot,
            "wrong_pin": wrong_pin,
            "workload_selection": {
                "classes": sorted(SELECTED_CLASSES),
                "counts": dict(CLASS_COUNTS),
                "query_order": [{"class": cls, "slot": slot} for cls, slot in query_order],
            },
            "frozen_workload_config": config,
            "queries": [
                {
                    "class": q["class"],
                    "slot": q["slot"],
                    "query": q["query"],
                    "limit": q["limit"],
                    "oracle": q["oracle"],
                }
                for q in queries
            ],
            "oracles": {
                f"{q['class']}:{q['slot']}": q["oracle"] for q in queries
            },
            "reference_counts": {
                f"{side}:{cls}:{slot}": ref
                for (side, cls, slot), ref in reference_counts.items()
            },
            "probe_identities": {
                "baseline": {
                    "path": str(baseline_probe["path"]),
                    "sha256": baseline_probe["sha256"],
                    "provenance": baseline_probe["provenance"],
                },
                "candidate": {
                    "path": str(candidate_probe["path"]),
                    "sha256": candidate_probe["sha256"],
                    "provenance": candidate_probe["provenance"],
                },
            },
            "manifest_identity": manifest_identity,
            "reader_layout": reader_layout,
            "source_copies_fingerprint_digests": {
                "source": _fingerprint_digest(source_before["source"]),
                "baseline": _fingerprint_digest(source_before["copies"]["baseline"]),
                "candidate": _fingerprint_digest(source_before["copies"]["candidate"]),
            },
            "full_tree_fingerprint_digests": {
                name: _fingerprint_digest(fp) for name, fp in full_before.items()
            },
            "wrong_pin_control": {"rejected": True},
            "invocations": private["invocations"],
            "events": private["events"],
        }
        write_json_new(out_path, report)
        if private_path is not None:
            write_json_new(private_path, private_evidence, private=True)
        return report, private_evidence
    finally:
        if created_work:
            shutil.rmtree(work_dir, ignore_errors=True)


# ---------------------------------------------------------------------------
# Strict public verifier.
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


def _hex64(value: Any, context: str) -> None:
    _req(
        isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) is not None,
        "report_schema_invalid",
        f"{context} must be lowercase hex64",
    )


def _hex40(value: Any, context: str) -> None:
    _req(
        isinstance(value, str) and re.fullmatch(r"[0-9a-f]{40}", value) is not None,
        "report_schema_invalid",
        f"{context} must be lowercase hex40",
    )


def _check_stats_obj(obj: Any, keys: set[str], context: str, *, allow_negative: bool = False) -> None:
    _exact_keys(obj, keys, context)
    for key, value in obj.items():
        if allow_negative:
            _req(_is_int(value), "report_schema_invalid", f"{context}.{key} must be integer ns")
        else:
            _nonneg_int(value, f"{context}.{key}", maximum=MAX_DURATION_NS)


def _check_binary(binary: Any, side: str, fixture_kind: str) -> bool:
    _exact_keys(binary, BINARY_KEYS, side)
    _hex40(binary["code_commit"], f"{side}.code_commit")
    _req(
        isinstance(binary["version"], str)
        and re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.-]+)?", binary["version"]) is not None,
        "report_schema_invalid",
        f"{side}.version invalid",
    )
    _req(_is_int(binary["index_format"]) and binary["index_format"] == AUTHORIZED_INDEX_FORMAT, "report_consistency_violation", f"{side}.index_format must be 22")
    _req(binary["dirty"] == "false", "report_consistency_violation", f"{side}.dirty must be 'false'")
    _hex64(binary["probe_binary_sha256"], f"{side}.probe_binary_sha256")
    _req(isinstance(binary["static_elf"], bool) and isinstance(binary["musl_release"], bool), "report_schema_invalid", f"{side} ELF identity flags invalid")
    if binary["musl_release"] is True:
        _req(binary["static_elf"] is True, "report_consistency_violation", f"{side} musl_release requires static_elf")
    _req(binary["probe_schema"] == PROBE_SCHEMA, "report_consistency_violation", f"{side}.probe_schema mismatch")
    _req(binary["probe_schema_version"] == PROBE_SCHEMA_VERSION, "report_consistency_violation", f"{side}.probe_schema_version mismatch")
    identity_ok = bool(binary["dirty"] == "false" and binary["index_format"] == AUTHORIZED_INDEX_FORMAT)
    if fixture_kind == "authorized_existing_fixed_snapshot":
        expected = BASELINE_COMMIT if side == "baseline" else CANDIDATE_COMMIT
        _req(binary["code_commit"] == expected, "report_consistency_violation", f"authorized {side} commit mismatch")
        _req(binary["version"] == AUTHORIZED_VERSION, "report_consistency_violation", f"authorized {side} version mismatch")
        _req(binary["static_elf"] is True and binary["musl_release"] is True, "report_consistency_violation", f"authorized {side} must be verified static ELF with probe musl release markers")
    return identity_ok


def _validate_event_structure(event: Any, index: int) -> None:
    _exact_keys(event, EVENT_KEYS, f"events[{index}]")
    _nonneg_int(event["wall_ns"], f"events[{index}].wall_ns", maximum=MAX_DURATION_NS)
    _nonneg_int(event["normal_wall_ns"], f"events[{index}].normal_wall_ns", maximum=MAX_DURATION_NS)
    _exact_keys(event["phase_ns"], set(PHASE_FIELDS), f"events[{index}].phase_ns")
    for field in PHASE_FIELDS:
        _nonneg_int(event["phase_ns"][field], f"events[{index}].phase_ns.{field}", maximum=MAX_DURATION_NS)
    _nonneg_int(event["phase_sum_ns"], f"events[{index}].phase_sum_ns", maximum=MAX_DURATION_NS * 2)
    _req(_is_int(event["residual_ns"]), "report_schema_invalid", f"events[{index}].residual_ns must be integer")
    total = sum(int(event["phase_ns"][field]) for field in PHASE_FIELDS)
    wall = int(event["wall_ns"])
    _req(event["phase_sum_ns"] == total, "report_consistency_violation", f"events[{index}] phase_sum_ns does not equal sum of phases")
    _req(event["residual_ns"] == wall - total, "report_consistency_violation", f"events[{index}] residual_ns does not equal wall - phase_sum")
    tolerance = phase_tolerance_ns(wall)
    _req(total <= wall + tolerance, "report_consistency_violation", f"events[{index}] phase sum exceeds wall + tolerance")
    counts = event["counts"]
    _exact_keys(counts, set(COUNTER_FIELDS), f"events[{index}].counts")
    for field in NUMERIC_COUNTER_FIELDS:
        _nonneg_int(counts[field], f"events[{index}].counts.{field}", maximum=10**15)
    for field in FLAG_COUNTER_FIELDS:
        _req(isinstance(counts[field], bool), "report_schema_invalid", f"events[{index}].counts.{field} must be bool")
    _req(counts["scanned_files"] <= counts["candidate_files"], "report_consistency_violation", f"events[{index}] scanned_files exceeds candidate_files")
    _req(counts["content_read_files"] <= counts["scanned_files"], "report_consistency_violation", f"events[{index}] content_read_files exceeds scanned_files")
    _req(counts["content_read_files"] <= counts["candidate_files"], "report_consistency_violation", f"events[{index}] content_read_files exceeds candidate_files")
    if counts["content_read_files"] == 0:
        _req(counts["content_read_bytes"] == 0, "report_consistency_violation", f"events[{index}] zero content_read_files with non-zero content_read_bytes")
    _req(counts["files_matched"] <= counts["scanned_files"], "report_consistency_violation", f"events[{index}] files_matched exceeds scanned_files")
    outcome = event["outcome"]
    _exact_keys(outcome, EVENT_OUTCOME_KEYS, f"events[{index}].outcome")
    for field in ("complete", "truncated", "degraded", "full_scan"):
        _req(isinstance(outcome[field], bool), "report_schema_invalid", f"events[{index}].outcome.{field} must be bool")
    _nonneg_int(outcome["hits_returned"], f"events[{index}].outcome.hits_returned")
    _req(outcome["truncated"] is counts["truncated"], "report_consistency_violation", f"events[{index}] outcome.truncated disagrees with counts.truncated")
    _req(outcome["full_scan"] is counts["full_scan"], "report_consistency_violation", f"events[{index}] outcome.full_scan disagrees with counts.full_scan")
    _req(outcome["hits_returned"] == counts["hits_returned"], "report_consistency_violation", f"events[{index}] outcome.hits_returned disagrees with counts")
    _req(outcome["complete"] is (not outcome["truncated"]), "report_consistency_violation", f"events[{index}] outcome.complete must equal not truncated")
    _req(isinstance(event["oracle_ok"], bool) and isinstance(event["normal_instrumented_parity_ok"], bool) and isinstance(event["parity_ok"], bool), "report_schema_invalid", f"events[{index}] boolean flags invalid")


def _check_class_event_constraints(event: dict[str, Any], fixture_kind: str, snapshot_aggregate: dict[str, Any] | None) -> None:
    cls = event["class"]
    counts = event["counts"]
    outcome = event["outcome"]
    if cls == "search_unique":
        _req(counts["hits_returned"] == 1 and outcome["hits_returned"] == 1, "report_consistency_violation", "frozen search_unique result_count must be 1")
        _req(counts["files_matched"] == 1, "report_consistency_violation", "frozen search_unique files_matched must be 1")
    else:
        _req(counts["hits_returned"] == 0 and outcome["hits_returned"] == 0, "report_consistency_violation", "frozen search_no_hit result_count must be 0")
        _req(counts["files_matched"] == 0, "report_consistency_violation", "frozen search_no_hit files_matched must be 0")
    _req(outcome["complete"] is True and outcome["truncated"] is False and counts["truncated"] is False, "report_consistency_violation", "frozen search event must be complete and not truncated")
    _req(outcome["degraded"] is False, "report_consistency_violation", "frozen search event must not be degraded")
    if fixture_kind == "authorized_existing_fixed_snapshot":
        _req(counts["full_scan"] is False, "report_consistency_violation", "frozen finite-candidate search event must not be full_scan")
        _req(counts["candidate_files"] > 0, "report_consistency_violation", "frozen search candidate_files must be positive")
        _req(counts["scanned_files"] == counts["candidate_files"], "report_consistency_violation", "frozen complete search scanned_files must equal candidate_files")
        _req(snapshot_aggregate is not None and counts["candidate_files"] <= snapshot_aggregate["files"], "report_consistency_violation", "frozen search candidate_files exceeds snapshot files")
        _req(snapshot_aggregate is not None and counts["non_ascii_files"] <= snapshot_aggregate["files"], "report_consistency_violation", "frozen search non_ascii_files exceeds snapshot files")


def _check_authorized_reference_event(
    event: dict[str, Any],
    reference_counts: dict[tuple[str, str, int], dict[str, Any]],
    expected_non_ascii_files: int,
) -> None:
    key = (event["side"], event["class"], event["slot"])
    _req(
        key in reference_counts,
        "report_consistency_violation",
        "authorized event side/class/slot missing from frozen #169 reference",
    )
    ref = reference_counts[key]
    counts = event["counts"]
    outcome = event["outcome"]
    _req(
        counts["candidate_files"] == ref["candidate_files"],
        "report_consistency_violation",
        "authorized event candidate_files differs from frozen #169 reference",
    )
    _req(
        counts["scanned_files"] == ref["scanned_files"],
        "report_consistency_violation",
        "authorized event scanned_files differs from frozen #169 reference",
    )
    _req(
        counts["full_scan"] is ref["full_scan"] and outcome["full_scan"] is ref["full_scan"],
        "report_consistency_violation",
        "authorized event full_scan differs from frozen #169 reference",
    )
    _req(
        counts["truncated"] is ref["response_truncated"]
        and outcome["truncated"] is ref["response_truncated"],
        "report_consistency_violation",
        "authorized event truncated differs from frozen #169 reference",
    )
    _req(
        outcome["complete"] is ref["response_complete"],
        "report_consistency_violation",
        "authorized event complete differs from frozen #169 reference",
    )
    _req(
        counts["hits_returned"] == ref["result_count"]
        and outcome["hits_returned"] == ref["result_count"],
        "report_consistency_violation",
        "authorized event result count differs from frozen #169 reference",
    )
    # Probe v2 read_files semantics for the frozen readable complete searches:
    # every candidate file is scanned and its captured content is read; these
    # absolute counts are bound to the frozen #169 per side/class/slot counts
    # (rejecting symmetric/paired forgeries that only preserve side parity).
    _req(
        counts["candidate_files"] == counts["scanned_files"] == counts["content_read_files"],
        "report_consistency_violation",
        "authorized selected-class read_files semantics require candidate_files == scanned_files == content_read_files",
    )
    _req(
        counts["content_read_files"] == ref["scanned_files"] == ref["candidate_files"],
        "report_consistency_violation",
        "authorized content_read_files differs from frozen #169 candidate/scanned counts",
    )
    _req(
        counts["content_read_files"] > 0 and counts["content_read_bytes"] > 0,
        "report_consistency_violation",
        "authorized selected-class read files require positive content_read_files and content_read_bytes",
    )
    _req(
        counts["non_ascii_files"] == expected_non_ascii_files,
        "report_consistency_violation",
        "authorized non_ascii_files differs from frozen #169 observed snapshot count",
    )
    _req(
        counts["non_ascii_superset_applied"] is True,
        "report_consistency_violation",
        "authorized frozen search must apply non-ASCII superset",
    )


def validate_public_report(
    report: Any,
    *,
    require_passed: bool = True,
    reference_report_path: str | Path | None = None,
    raw_bytes: bytes | None = None,
) -> None:
    if not isinstance(report, dict):
        _verify_fail("report_schema_invalid", "report must be an object")
    _req(report.get("schema") == SCHEMA, "report_schema_invalid", "schema mismatch")
    _req(set(report.keys()) - FORBIDDEN_PUBLIC_KEYS == set(report.keys()), "report_allowlist_violation", "forbidden public key present")
    fixture_kind = report.get("fixture_kind")
    _req(fixture_kind in FIXTURE_KINDS, "report_schema_invalid", "fixture_kind invalid")
    top_keys = set(TOP_KEYS)
    if fixture_kind == "authorized_existing_fixed_snapshot":
        top_keys |= AUTHORIZED_EXTRA_KEYS
    else:
        top_keys |= SYNTHETIC_EXTRA_KEYS
    _exact_keys(report, top_keys, "report")
    _req(report["schema_version"] == SCHEMA_VERSION and _is_int(report["schema_version"]), "report_schema_invalid", "schema_version mismatch")
    _req(report["tool"] == TOOL, "report_schema_invalid", "tool mismatch")
    _hex64(report["tool_sha256"], "report.tool_sha256")
    accepted_tool_shas = {current_tool_sha256()}
    if fixture_kind == "authorized_existing_fixed_snapshot":
        accepted_tool_shas.add(LEGACY_TOOL_SHA256)
    _req(
        report["tool_sha256"] in accepted_tool_shas,
        "report_consistency_violation",
        "tool_sha256 does not match an accepted exact script digest",
    )
    _req(report["kind"] == KIND, "report_schema_invalid", "kind mismatch")
    _req(report["status"] in ("passed", "failed"), "report_schema_invalid", "status invalid")
    baseline_ok = _check_binary(report["baseline"], "baseline", fixture_kind)
    candidate_ok = _check_binary(report["candidate"], "candidate", fixture_kind)
    env = report["environment"]
    _exact_keys(env, ENVIRONMENT_KEYS, "environment")
    _req(env["os_family"] in ("Linux", "Windows", "Darwin"), "report_schema_invalid", "environment.os_family invalid")
    _req(isinstance(env["os_arch"], str) and env["os_arch"] in ("x86_64", "AMD64", "aarch64", "arm64"), "report_schema_invalid", "environment.os_arch invalid")
    _req(isinstance(env["python"], str) and re.fullmatch(r"[0-9]+\.[0-9]+(\.[0-9]+)?", env["python"]) is not None, "report_schema_invalid", "environment.python invalid")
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
        _req(_is_int(workload["class_counts"][cls]) and workload["class_counts"][cls] == CLASS_COUNTS[cls], "report_consistency_violation", f"workload class count mismatch for {cls}")
    query_order = workload["query_order"]
    _req(isinstance(query_order, list), "report_schema_invalid", "workload.query_order invalid")
    seen_slots: set[tuple[str, int]] = set()
    for index, item in enumerate(query_order):
        _exact_keys(item, QUERY_ORDER_ITEM_KEYS, f"workload.query_order[{index}]")
        _req(item["class"] in SELECTED_CLASSES, "report_schema_invalid", "query_order class invalid")
        _req(_is_int(item["slot"]) and 0 <= item["slot"] < CLASS_COUNTS[item["class"]], "report_consistency_violation", "query_order slot invalid")
        key = (item["class"], int(item["slot"]))
        _req(key not in seen_slots, "report_consistency_violation", "duplicate query_order slot")
        seen_slots.add(key)
    _req(len(query_order) == sum(CLASS_COUNTS.values()), "report_consistency_violation", "query_order count mismatch")
    _req(workload["groups"] == GROUPS and _is_int(workload["groups"]), "report_consistency_violation", "workload.groups mismatch")
    _req(workload["measured_repeats_per_probe"] == MEASURED_REPEATS and _is_int(workload["measured_repeats_per_probe"]), "report_consistency_violation", "workload measured_repeats mismatch")
    _req(workload["warmup_runs_per_probe"] == WARMUP_RUNS and _is_int(workload["warmup_runs_per_probe"]), "report_consistency_violation", "workload warmup mismatch")
    _req(workload["schedule"] == [list(row) for row in SCHEDULE], "report_consistency_violation", "workload.schedule must be fixed interleaved AB/BA/AB")
    _req(workload["measurement_order"] == B166.MEASUREMENT_ORDER, "report_consistency_violation", "workload.measurement_order mismatch")
    _req(workload["probe_timeout_s"] == PROBE_TIMEOUT_S and _is_int(workload["probe_timeout_s"]), "report_consistency_violation", "workload probe_timeout_s mismatch")
    _req(workload["single_read"] is True and workload["mixed_heavy_included"] is False, "report_consistency_violation", "workload must be single-read only")

    snapshot_aggregate: dict[str, Any] | None = None
    fixture: dict[str, Any] | None = None
    if fixture_kind == "authorized_existing_fixed_snapshot":
        artifact = report["artifact"]
        _exact_keys(artifact, AUTHORIZED_ARTIFACT_KEYS, "artifact")
        expected_artifact = {
            "reused_existing_immutable_artifact": True,
            "index_rebuilt": False,
            "capture_performed": False,
            "probe_immutable_read_only": True,
            "reader_used_temporary_copy": True,
            "reader_copies_independent": True,
            "reader_copies_realpath_distinct": True,
            "reader_no_shared_hardlinks": True,
            "reader_matches_source_artifact": True,
            "artifact_identity_unchanged": True,
            "full_tree_fingerprint_unchanged": True,
            "no_wal_shm_current_created": True,
            "manifest_mounts_verified": True,
            "reference_report_validated": True,
            "reference_counts_matched": True,
        }
        _req(artifact == expected_artifact, "report_consistency_violation", "artifact flags mismatch")
        aggregate = report["snapshot_aggregate"]
        _exact_keys(aggregate, SNAPSHOT_KEYS, "snapshot_aggregate")
        for key in SNAPSHOT_KEYS:
            _req(_is_int(aggregate[key]) and aggregate[key] > 0, "report_schema_invalid", f"snapshot_aggregate.{key} invalid")
        _req({k: aggregate[k] for k in AUTHORIZED_SNAPSHOT_FIXED_SCALE} == AUTHORIZED_SNAPSHOT_FIXED_SCALE, "report_consistency_violation", "snapshot_aggregate scale mismatch")
        _req(aggregate["mounts"] == len(workload["mount_aliases"]), "report_consistency_violation", "snapshot_aggregate.mounts must match observed frozen mount aliases")
        snapshot_aggregate = aggregate
    else:
        fixture = report["fixture"]
        _exact_keys(fixture, SYNTHETIC_FIXTURE_KEYS, "fixture")
        files = fixture["files"]
        _req(_is_int(files) and MIN_SYNTHETIC_FILES <= files <= MAX_SYNTHETIC_FILES, "report_consistency_violation", "fixture.files out of supported synthetic range")
        _req(_is_int(fixture["seed"]) and fixture["seed"] == DEFAULT_SEED, "report_consistency_violation", "fixture.seed mismatch")
        _req(isinstance(fixture["non_ascii_ratio"], (int, float)) and not isinstance(fixture["non_ascii_ratio"], bool) and float(fixture["non_ascii_ratio"]) == DEFAULT_NON_ASCII_RATIO, "report_consistency_violation", "fixture.non_ascii_ratio mismatch")
        _hex64(fixture["manifest_sha256"], "fixture.manifest_sha256")
        manifest_sha, total_bytes, non_ascii = B166.fixture_manifest_from_params(
            int(files), DEFAULT_SEED, DEFAULT_NON_ASCII_RATIO
        )
        _req(fixture["bytes"] == total_bytes and _is_int(fixture["bytes"]), "report_consistency_violation", "fixture.bytes mismatch")
        _req(fixture["non_ascii_files"] == non_ascii and _is_int(fixture["non_ascii_files"]), "report_consistency_violation", "fixture.non_ascii_files mismatch")
        _req(fixture["manifest_sha256"] == manifest_sha, "report_consistency_violation", "fixture.manifest_sha256 mismatch")
        _req(fixture["synthetic_public"] is True and fixture["single_generation"] is True, "report_consistency_violation", "synthetic fixture metadata mismatch")
        for key in ("original_repo_unchanged", "git_index_unchanged", "index_tree_unchanged", "no_wal_shm_current_created"):
            _req(fixture[key] is True, "report_consistency_violation", f"fixture.{key} must be true")

    events = report["events"]
    _req(isinstance(events, list) and bool(events), "report_schema_invalid", "events must be a non-empty list")
    repeats = workload["measured_repeats_per_probe"]
    groups = workload["groups"]
    expected_total = groups * 2 * sum(CLASS_COUNTS.values()) * repeats
    _req(len(events) == expected_total, "report_consistency_violation", "events count mismatch")
    cursor = 0
    for group in range(groups):
        for side in SCHEDULE[group]:
            for item in query_order:
                for repeat in range(repeats):
                    event = events[cursor]
                    _validate_event_structure(event, cursor)
                    _req(event["sequence"] == cursor, "report_consistency_violation", f"events[{cursor}].sequence mismatch")
                    _req(event["group"] == group and _is_int(event["group"]), "report_consistency_violation", "event order/group does not match interleaved schedule")
                    _req(event["side"] == side, "report_consistency_violation", "event order does not match interleaved schedule")
                    _req(event["class"] == item["class"] and event["slot"] == item["slot"], "report_consistency_violation", "event query_order mismatch")
                    _req(event["repeat"] == repeat and _is_int(event["repeat"]), "report_consistency_violation", "event repeat order mismatch")
                    _check_class_event_constraints(event, fixture_kind, snapshot_aggregate)
                    cursor += 1
    _req(cursor == len(events), "report_consistency_violation", "events cursor mismatch")

    if fixture_kind == "authorized_existing_fixed_snapshot":
        ref_path = reference_report_path if reference_report_path is not None else FROZEN_REFERENCE_169_PATH
        reference_counts = load_reference_counts(str(ref_path))
        # Frozen #169 selected-class observations are case-insensitive superset
        # searches over the same snapshot; the minimum per-slot candidate count
        # (8184) fixes the observed snapshot non-ASCII file count.
        expected_non_ascii_files = min(
            int(ref["candidate_files"]) for ref in reference_counts.values()
        )
        for event in events:
            _check_authorized_reference_event(event, reference_counts, expected_non_ascii_files)

    # Per side/class/slot deterministic counts/outcome and paired parity.
    by_slot: dict[tuple[str, str, int], tuple[dict[str, Any], dict[str, Any]]] = {}
    for event in events:
        key = (event["side"], event["class"], event["slot"])
        pair = (event["counts"], event["outcome"])
        if key not in by_slot:
            by_slot[key] = pair
        else:
            _req(by_slot[key] == pair, "report_consistency_violation", "search counts/outcome not deterministic across groups/repeats")
    seen_event: dict[tuple[int, str, str, int, int], dict[str, Any]] = {}
    for event in events:
        key = (event["group"], event["side"], event["class"], event["slot"], event["repeat"])
        seen_event[key] = event
    for group in range(groups):
        for item in query_order:
            cls = item["class"]
            slot = int(item["slot"])
            for repeat in range(repeats):
                b = seen_event[(group, "baseline", cls, slot, repeat)]
                c = seen_event[(group, "candidate", cls, slot, repeat)]
                expected_parity = bool(
                    b["oracle_ok"] is True
                    and c["oracle_ok"] is True
                    and b["normal_instrumented_parity_ok"] is True
                    and c["normal_instrumented_parity_ok"] is True
                    and b["counts"] == c["counts"]
                    and b["outcome"] == c["outcome"]
                )
                _req(b["parity_ok"] == expected_parity and c["parity_ok"] == expected_parity, "report_consistency_violation", "event parity_ok differs from recomputed parity")

    # Synthetic verifier independently rebuilds the public fixture and oracle counters.
    if fixture_kind == "public_synthetic_git_ab":
        assert fixture is not None
        blobs = B166.fixture_blobs_from_params(
            int(fixture["files"]), DEFAULT_SEED, DEFAULT_NON_ASCII_RATIO
        )
        oracle_by_slot: dict[tuple[str, int], dict[str, Any]] = {}
        for spec in SYNTHETIC_SPECS:
            oracle_by_slot[(spec["class"], int(spec["slot"]))] = B166.build_oracle(spec, blobs)
        for event in events:
            expected = oracle_by_slot[(event["class"], int(event["slot"]))]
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
            _req(event["counts"] == expected_counts, "report_consistency_violation", "synthetic event counts differ from independent oracle")
            expected_outcome = {
                "complete": not expected["truncated"],
                "truncated": expected["truncated"],
                "degraded": False,
                "full_scan": expected["full_scan"],
                "hits_returned": expected["hit_count"],
            }
            _req(event["outcome"] == expected_outcome, "report_consistency_violation", "synthetic event outcome differs from independent oracle")

    summary = report["summary"]
    _exact_keys(summary, SUMMARY_KEYS, "summary")
    expected_summary = build_summary(events)
    for side in ("baseline", "candidate"):
        _exact_keys(summary[side], set(SELECTED_CLASSES), f"summary.{side}")
        for cls in SELECTED_CLASSES:
            _exact_keys(summary[side][cls], SUMMARY_SIDE_CLASS_KEYS, f"summary.{side}.{cls}")
            _req(summary[side][cls] == expected_summary[side][cls], "report_consistency_violation", f"summary.{side}.{cls} does not match events")
    _exact_keys(summary["by_group"], {str(g) for g in range(GROUPS)}, "summary.by_group")
    for group in range(GROUPS):
        group_obj = summary["by_group"][str(group)]
        _exact_keys(group_obj, {"baseline", "candidate"}, f"summary.by_group.{group}")
        for side in ("baseline", "candidate"):
            _exact_keys(group_obj[side], set(SELECTED_CLASSES), f"summary.by_group.{group}.{side}")
            for cls in SELECTED_CLASSES:
                _exact_keys(group_obj[side][cls], SUMMARY_SIDE_CLASS_KEYS, f"summary.by_group.{group}.{side}.{cls}")
                _req(group_obj[side][cls] == expected_summary["by_group"][str(group)][side][cls], "report_consistency_violation", "summary.by_group mismatch")
    _exact_keys(summary["comparison"], set(SELECTED_CLASSES), "summary.comparison")
    for cls in SELECTED_CLASSES:
        _exact_keys(summary["comparison"][cls], CLASS_COMPARISON_KEYS, f"summary.comparison.{cls}")
        _req(summary["comparison"][cls] == expected_summary["comparison"][cls], "report_consistency_violation", f"comparison.{cls} mismatch")
    parity = summary["parity"]
    _exact_keys(parity, PARITY_KEYS, "summary.parity")
    _exact_keys(parity["by_class"], set(SELECTED_CLASSES), "summary.parity.by_class")
    for cls in SELECTED_CLASSES:
        expected_cls_parity = bool([e for e in events if e["class"] == cls]) and all(
            e["parity_ok"] is True for e in events if e["class"] == cls
        )
        _req(parity["by_class"][cls] == expected_cls_parity, "report_consistency_violation", "summary.parity.by_class mismatch")
    _req(parity["all_classes_parity_ok"] == all(parity["by_class"].values()), "report_consistency_violation", "summary.parity.all_classes_parity_ok mismatch")

    controls = report["controls"]
    _exact_keys(controls, CONTROL_KEYS, "controls")
    for key in CONTROL_KEYS:
        _req(isinstance(controls[key], bool), "report_schema_invalid", f"controls.{key} must be bool")
    expected_controls = {
        "binary_identity_ok": bool(baseline_ok and candidate_ok),
        "probe_identity_bound": True,
        "probe_schema_v2_ok": bool(
            report["baseline"]["probe_schema"] == PROBE_SCHEMA
            and report["baseline"]["probe_schema_version"] == PROBE_SCHEMA_VERSION
            and report["candidate"]["probe_schema"] == PROBE_SCHEMA
            and report["candidate"]["probe_schema_version"] == PROBE_SCHEMA_VERSION
        ),
        "normal_instrumented_parity_ok": all(e["normal_instrumented_parity_ok"] is True for e in events),
        "oracle_all_ok": all(e["oracle_ok"] is True for e in events),
        "result_parity_ok": all(e["parity_ok"] is True for e in events),
        "schedule_interleaved_ok": True,
        "all_runs_bounded": _all_events_bounded(events, workload["probe_timeout_s"]),
        "phase_sum_within_tolerance_ok": _all_phase_sum_within_tolerance(events),
        "wrong_pin_rejected": True,
        "probe_immutable_read_only": True,
        "redaction_self_check_ok": True,
    }
    for key, expected in expected_controls.items():
        _req(controls[key] == expected, "report_consistency_violation", f"controls.{key} mismatch")
    redaction = report["redaction"]
    _exact_keys(redaction, REDACTION_KEYS, "redaction")
    _req(redaction["self_check_ok"] is True, "report_consistency_violation", "redaction self_check_ok must be true")
    _req(_is_int(redaction["private_markers_checked"]) and redaction["private_markers_checked"] >= 1, "report_schema_invalid", "private_markers_checked invalid")
    _req(report["limitations"] == PUBLIC_LIMITATIONS, "report_consistency_violation", "limitations must equal fixed public text")

    measurement_valid = bool(
        all(controls[k] is True for k in CONTROL_KEYS)
        and all(
            e["oracle_ok"] is True
            and e["normal_instrumented_parity_ok"] is True
            and e["parity_ok"] is True
            for e in events
        )
    )
    expected_status = "passed" if measurement_valid else "failed"
    _req(report["status"] == expected_status, "report_consistency_violation", "report status differs from measurement validity")
    if require_passed:
        _req(report["status"] == "passed" and measurement_valid, "report_not_passed", "report status is not passed")

    # Exact historical script digest is accepted ONLY for the exact archived
    # #171 report payload (byte-identical file or its exact canonical original
    # serialization); any mutation, reformatting or other authorized report
    # retaining the historical digest is rejected.
    if report["tool_sha256"] == LEGACY_TOOL_SHA256:
        _req(
            fixture_kind == "authorized_existing_fixed_snapshot",
            "report_consistency_violation",
            "legacy tool_sha256 is only accepted for the archived authorized #171 report",
        )
        if raw_bytes is not None:
            _req(
                hashlib.sha256(raw_bytes).hexdigest() == SOURCE_171_SHA256,
                "report_consistency_violation",
                "legacy tool_sha256 is only accepted for exact archived #171 report bytes",
            )
        else:
            canonical = (
                json.dumps(report, ensure_ascii=False, indent=2) + "\n"
            ).encode("utf-8")
            _req(
                hashlib.sha256(canonical).hexdigest() == SOURCE_171_SHA256,
                "report_consistency_violation",
                "legacy tool_sha256 is only accepted for the exact archived #171 report payload",
            )


def _validate_pair_metric_object(obj: Any, context: str) -> None:
    _exact_keys(obj, GROUP_DELTA_PAIR_METRIC_KEYS, context)
    for key in (
        "baseline_p50_ns",
        "candidate_p50_ns",
        "delta_p50_ns",
        "min_pair_delta_ns",
        "max_pair_delta_ns",
    ):
        _req(_is_int(obj[key]), "report_schema_invalid", f"{context}.{key} must be integer ns")
    for key in ("delta_positive_pairs", "delta_negative_pairs", "delta_zero_pairs"):
        _nonneg_int(obj[key], f"{context}.{key}")
    median = obj["paired_median_delta_ns"]
    _req(
        isinstance(median, (int, float))
        and not isinstance(median, bool)
        and math.isfinite(float(median)),
        "report_schema_invalid",
        f"{context}.paired_median_delta_ns invalid",
    )
    ratio = obj["ratio_p50"]
    _req(
        ratio is None
        or (
            isinstance(ratio, (int, float))
            and not isinstance(ratio, bool)
            and math.isfinite(float(ratio))
        ),
        "report_schema_invalid",
        f"{context}.ratio_p50 invalid",
    )


def validate_group_deltas_report(
    report: Any,
    *,
    archive_path: str | Path | None = None,
    reference_report_path: str | Path | None = None,
) -> None:
    if not isinstance(report, dict):
        _verify_fail("report_schema_invalid", "group deltas report must be an object")
    _exact_keys(report, GROUP_DELTAS_TOP_KEYS, "group_deltas")
    _req(report["schema"] == GROUP_DELTAS_SCHEMA, "report_schema_invalid", "group deltas schema mismatch")
    _req(
        report["schema_version"] == GROUP_DELTAS_SCHEMA_VERSION
        and _is_int(report["schema_version"]),
        "report_schema_invalid",
        "group deltas schema_version mismatch",
    )
    _req(report["tool"] == TOOL, "report_schema_invalid", "group deltas tool mismatch")
    _hex64(report["tool_sha256"], "group_deltas.tool_sha256")
    _req(
        report["tool_sha256"] == current_tool_sha256(),
        "report_consistency_violation",
        "group deltas tool_sha256 does not match current script digest",
    )
    _req(report["kind"] == GROUP_DELTAS_KIND, "report_schema_invalid", "group deltas kind mismatch")
    _req(
        report["descriptive_only"] is True and report["unit"] == "nanoseconds",
        "report_consistency_violation",
        "group deltas descriptive_only/unit mismatch",
    )
    _req(report["method"] == GROUP_DELTAS_METHOD, "report_consistency_violation", "group deltas method mismatch")
    _req(report["limitations"] == GROUP_DELTAS_LIMITATIONS, "report_consistency_violation", "group deltas limitations mismatch")

    source_path = Path(archive_path) if archive_path is not None else FROZEN_SOURCE_171_PATH
    if not source_path.is_file():
        fail("reference_report_missing", "archived #171 source report file missing")
    try:
        source_data = source_path.read_bytes()
    except OSError:
        fail("reference_report_missing", "archived #171 source report file missing")
    actual_source_sha = hashlib.sha256(source_data).hexdigest()
    _req(
        actual_source_sha == SOURCE_171_SHA256,
        "report_consistency_violation",
        "archived #171 source report SHA-256 does not match frozen archive hash",
    )
    try:
        source_report = json.loads(source_data.decode("utf-8"))
    except Exception:
        fail("report_schema_invalid", "archived #171 source report is not valid JSON")
    validate_public_report(
        source_report,
        require_passed=True,
        reference_report_path=reference_report_path,
        raw_bytes=source_data,
    )
    _req(
        source_report.get("tool_sha256") == LEGACY_TOOL_SHA256,
        "report_consistency_violation",
        "archived #171 source report legacy tool_sha256 mismatch",
    )

    ref_path = Path(reference_report_path) if reference_report_path is not None else FROZEN_REFERENCE_169_PATH
    if not ref_path.is_file():
        fail("reference_report_missing", "#169 reference report file missing")
    try:
        ref_data = ref_path.read_bytes()
    except OSError:
        fail("reference_report_missing", "#169 reference report file missing")
    _req(
        hashlib.sha256(ref_data).hexdigest() == REFERENCE_169_SHA256,
        "reference_report_invalid",
        "#169 reference report SHA-256 does not match frozen archive hash",
    )
    load_reference_counts(str(ref_path))

    source_binding = report["source_report"]
    _exact_keys(source_binding, GROUP_DELTA_SOURCE_KEYS, "group_deltas.source_report")
    _req(source_binding["file"] == SOURCE_171_RELATIVE, "report_consistency_violation", "source_report.file mismatch")
    _req(source_binding["sha256"] == SOURCE_171_SHA256, "report_consistency_violation", "source_report.sha256 mismatch")
    _req(source_binding["schema"] == SCHEMA, "report_consistency_violation", "source_report.schema mismatch")
    _req(
        source_binding["schema_version"] == SCHEMA_VERSION and _is_int(source_binding["schema_version"]),
        "report_consistency_violation",
        "source_report.schema_version mismatch",
    )
    _req(
        source_binding["events"] == len(source_report["events"]) and _is_int(source_binding["events"]),
        "report_consistency_violation",
        "source_report.events mismatch",
    )
    _req(
        source_binding["tool_sha256"] == LEGACY_TOOL_SHA256,
        "report_consistency_violation",
        "source_report.tool_sha256 mismatch",
    )
    reference_binding = report["reference_report"]
    _exact_keys(reference_binding, GROUP_DELTA_REFERENCE_KEYS, "group_deltas.reference_report")
    _req(reference_binding["file"] == REFERENCE_169_RELATIVE, "report_consistency_violation", "reference_report.file mismatch")
    _req(reference_binding["sha256"] == REFERENCE_169_SHA256, "report_consistency_violation", "reference_report.sha256 mismatch")

    by_class = report["by_class"]
    _exact_keys(by_class, set(SELECTED_CLASSES), "group_deltas.by_class")
    for cls in SELECTED_CLASSES:
        class_obj = by_class[cls]
        _exact_keys(class_obj, GROUP_DELTA_CLASS_KEYS, f"group_deltas.by_class.{cls}")
        _req(_is_int(class_obj["pairs_total"]), "report_schema_invalid", "group deltas pairs_total must be integer")
        groups_obj = class_obj["groups"]
        _exact_keys(groups_obj, {str(g) for g in range(GROUPS)}, f"group_deltas.by_class.{cls}.groups")
        for group in range(GROUPS):
            group_obj = groups_obj[str(group)]
            _exact_keys(group_obj, GROUP_DELTA_GROUP_KEYS, f"group_deltas.by_class.{cls}.groups.{group}")
            _req(_is_int(group_obj["pairs"]), "report_schema_invalid", "group deltas pairs must be integer")
            metrics = group_obj["metrics"]
            _exact_keys(metrics, GROUP_DELTA_METRICS_KEYS, f"group_deltas.by_class.{cls}.groups.{group}.metrics")
            for name in GROUP_DELTA_METRIC_NAMES:
                _validate_pair_metric_object(
                    metrics[name],
                    f"group_deltas.by_class.{cls}.groups.{group}.metrics.{name}",
                )
            phase_metrics = metrics["phase_ns"]
            _exact_keys(
                phase_metrics,
                set(PHASE_FIELDS),
                f"group_deltas.by_class.{cls}.groups.{group}.metrics.phase_ns",
            )
            for field in PHASE_FIELDS:
                _validate_pair_metric_object(
                    phase_metrics[field],
                    f"group_deltas.by_class.{cls}.groups.{group}.metrics.phase_ns.{field}",
                )

    expected = build_group_deltas_report(source_report)
    _req(
        report == expected,
        "report_consistency_violation",
        "group deltas report differs from recomputed archived #171 events",
    )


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
    parser.add_argument("--baseline-probe", default=os.environ.get("XREF_PROBE_BIN", ""))
    parser.add_argument("--candidate-probe", default=os.environ.get("XREF_PROBE_BIN", ""))
    parser.add_argument("--binary", default="")
    parser.add_argument("--baseline-binary", default="")
    parser.add_argument("--baseline-provenance", default="")
    parser.add_argument("--candidate-provenance", default="")
    parser.add_argument("--baseline-index", default="")
    parser.add_argument("--candidate-index", default="")
    parser.add_argument("--identity-index", default="")
    parser.add_argument("--snapshot", default="")
    parser.add_argument("--config", default="")
    parser.add_argument("--reference-report", default="")
    parser.add_argument("--work-dir", default="")
    parser.add_argument("--out", default="")
    parser.add_argument("--private-out", default="")
    parser.add_argument("--expect-baseline-probe-sha256", default=None)
    parser.add_argument("--expect-candidate-probe-sha256", default=None)
    parser.add_argument("--synthetic-size", type=int, default=DEFAULT_SYNTHETIC_FILES)
    parser.add_argument("--verify-report", default="")
    parser.add_argument("--verify-group-deltas", default="")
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
            validate_public_report(report, require_passed=True, raw_bytes=raw_bytes)
            payload = {
                "ok": True,
                "schema": report["schema"],
                "fixture_kind": report["fixture_kind"],
                "status": report["status"],
                "events": len(report["events"]),
            }
            sys.stdout.write(json.dumps(payload, ensure_ascii=True, indent=2) + "\n")
            return 0
        if args.verify_group_deltas:
            path = Path(args.verify_group_deltas)
            try:
                derived = json.loads(path.read_text(encoding="utf-8"))
            except Exception:
                fail("report_schema_invalid", "group deltas report is not valid JSON")
            validate_group_deltas_report(derived)
            payload = {
                "ok": True,
                "schema": derived["schema"],
                "source_report_sha256": derived["source_report"]["sha256"],
                "reference_report_sha256": derived["reference_report"]["sha256"],
                "classes": len(derived["by_class"]),
                "groups": GROUPS,
                "pairs": sum(int(c["pairs_total"]) for c in derived["by_class"].values()),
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
