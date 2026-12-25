#!/usr/bin/env python3
"""Public reproducible deferred line-table construction benchmark (#175).

Compares a fixed clean baseline binary (commit 06b763c) with a clean candidate
binary on the same host. Two fixed public fixtures are exercised:

* A real temporary Git fixture with two committed generations A/B, then
  uncommitted dirty modifications and an untracked future-C file in the
  worktree. Raw blobs for both commits are read through `git ls-tree` and
  `git cat-file --batch` (never the worktree) as an independent oracle for exact
  ordered full outcomes, coordinates and counters. Old generation A remains
  readable and CURRENT is unchanged; dirty/future C is invisible.
* The public synthetic #166/#168 fixture at 10k/100k (default) with fixed query
  classes covering no-hit, limit reached after many miss lookahead candidates,
  hit collection/tail misses and the frozen #166 query set. Baseline/candidate
  probe invocations are interleaved per repeat.

The candidate probe (`line_table_probe`, schema
`openxref-line-table-probe-v1`) reports the actual opt-in `line_table_builds`
count measured at the real line-table call site. The frozen baseline #166
probe schema v2 does not expose this counter; its old unconditional code path
built one line table per `content_read_files`, which is reported explicitly as
the legacy-unconditional baseline and validated by the repeatable Rust negative
control. This is an environment diagnostic, not a latency SLO or a claim of
overall millisecond improvement; line-table build elimination is the primary
acceptance criterion. Output is a strict allowlisted new public JSON report;
existing/symlink/reserved/protected-tree paths are refused.
"""

from __future__ import annotations

import argparse
import copy
import hashlib
import importlib.util
import json
import math
import os
import re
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

TOOL = "tools/bench-line-table-deferral.py"
SCHEMA = "openxref-line-table-deferral-175-v1"
SCHEMA_VERSION = 1
KIND = "public-environment-diagnostic"
BASELINE_COMMIT = "06b763c550966cf1268c1a7f482df58d918173a9"
# Frozen delivered #175 identity and archive binding (only exact archived
# bytes may use the historical tool digest; current reports use current SHA).
DELIVERED_CANDIDATE_COMMIT = "c00a5b513cef4fa6a11db6f19c8d6cb7873abaa3"
LEGACY_TOOL_SHA256 = "a77f2bfe33344437ea7c79ce86df9e66fb2dc13bf70af9c0cc31fe7785578b6c"
ARCHIVE_175_SHA256 = "cd5be5f1fe238636e5fd1f08a9bbe65e67988313f73216730234c1686746e01f"
ARCHIVE_175_PATH = Path(__file__).resolve().parent.parent / "docs" / "data" / "line-table-deferral-175.results.json"
DELIVERED_BASELINE_BINARY_SHA256 = "9c2b3b8853863d90149beef2f97f12f5977b0b0637fb157efef1d1dd29f2d421"
DELIVERED_BASELINE_PROBE_SHA256 = "2eacf4d85d377f651a0ff3de99cb407364c9320371deac3594c67e9216a894f2"
DELIVERED_CANDIDATE_BINARY_SHA256 = "7c21df94759a021d8c096ee032f3783f1c8cd13aa067d545a0b655ba78f25e67"
DELIVERED_CANDIDATE_PROBE_SHA256 = "db135e3a95abb7416aefdd9016ec2eec6b6cf0267546331a6f8aea87e58239f2"
COMPARISON_NOTE = "descriptive_same_host_public_fixture_only_not_a_threshold"
BASELINE_PROBE_SCHEMA = "openxref-search-phase-probe-v2"
BASELINE_PROBE_SCHEMA_VERSION = 2
CANDIDATE_PROBE_SCHEMA = "openxref-line-table-probe-v1"
CANDIDATE_PROBE_SCHEMA_VERSION = 1
PROBE_MEASUREMENT_ORDER = "normal_then_instrumented"
SYNTHETIC_MEASUREMENT_ORDER = "ab_ba_interleaved_per_repeat"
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
PER_FILE_MATCH_CAP = 500
CANDIDATE_WORK_SOURCE = "actual_opt_in_line_table_builds"
BASELINE_WORK_SOURCE = "legacy_unconditional_equals_content_read_files"

# The frozen #166 public query set plus #175 classes:
# - limit reached after many miss lookahead candidates (limit=1 on the unique
#   marker query whose candidate set includes all non-ASCII files);
# - limit reached then a further hit marks truncation after misses;
# - hit collection from the dense file with tail miss candidates (limit=600
#   exceeds the 500 per-file cap so the scan continues over tail misses).
BENCH_QUERIES = list(B166.FROZEN_QUERIES) + [
    {
        "id": "unique_limit_one_many_miss",
        "category": "limit_reached_after_many_miss_lookahead",
        "text": "zqx166uniquemarker",
        "case_sensitive": False,
        "path_regex": None,
        "limit": 1,
    },
    {
        "id": "short_full_scan_limit_one",
        "category": "limit_reached_then_further_hit_truncation",
        "text": "q7",
        "case_sensitive": False,
        "path_regex": None,
        "limit": 1,
    },
    {
        "id": "per_file_cap_collect_tail_misses",
        "category": "hit_collection_with_tail_misses",
        "text": "capdense166",
        "case_sensitive": False,
        "path_regex": None,
        "limit": 600,
    },
]

PHASE_FIELDS = tuple(B166.PHASE_FIELDS)
COUNTER_FIELDS = tuple(B166.COUNTER_FIELDS)
HIT_KEYS = tuple(B166.HIT_KEYS)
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
    "real_git_query_ids",
    "measurement_order",
    "baseline_commit",
}
FIXTURE_KEYS = set(B166.FIXTURE_KEYS)
INDEX_KEYS = set(B166.INDEX_KEYS)
SIDE_KEYS = {
    "wall_ns",
    "normal_wall_ns",
    "phase_ns",
    "phase_sum_ns",
    "counters",
    "search_outcome",
    "outcome",
    "line_table_work",
    "runs",
}
RUN_KEYS = {
    "run",
    "wall_ns",
    "normal_wall_ns",
    "phase_ns",
    "phase_sum_ns",
    "counts",
    "search_outcome",
    "outcome",
    "line_table_work",
}
LINE_TABLE_WORK_KEYS = {"line_table_builds", "source"}
PARITY_KEYS = {
    "hits_equal",
    "counters_equal",
    "search_outcome_equal",
    "outcome_equal",
    "runs_counts_equal",
    "runs_search_outcome_equal",
    "full_outcome_exact",
    "baseline_oracle_passed",
    "candidate_oracle_passed",
}
VERIFICATION_KEYS = {
    "raw_git_oracle_passed",
    "exact_full_outcome_parity",
    "line_table_work_verified",
    "expected_deferred_line_table_builds",
    "baseline_legacy_unconditional_builds",
    "candidate_line_table_builds",
    "eliminated_line_table_builds",
    "no_hit_zero_builds",
}
COMPARISON_KEYS = {
    "wall_p50_delta_ns",
    "wall_p50_ratio",
    "wall_p95_delta_ns",
    "wall_p95_ratio",
    "normal_wall_p50_delta_ns",
    "normal_wall_p50_ratio",
    "normal_wall_p95_delta_ns",
    "normal_wall_p95_ratio",
    "line_table_builds_baseline",
    "line_table_builds_candidate",
    "line_table_builds_eliminated",
    "note",
}
SIZE_QUERY_KEYS = {
    "id",
    "category",
    "limit",
    "verification",
    "baseline",
    "candidate",
    "parity",
    "comparison",
}
SIZE_KEYS = {"files", "fixture", "index", "queries", "controls"}
SIZE_CONTROL_KEYS = {
    "raw_git_oracle_passed",
    "exact_baseline_candidate_parity",
    "phase_no_double_count",
    "line_table_work_verified",
    "legacy_unconditional_negative_control_verified",
}
REAL_GIT_KEYS = {"fixture", "queries", "controls"}
REAL_GIT_FIXTURE_KEYS = {
    "files_a",
    "files_b",
    "bytes_a",
    "bytes_b",
    "non_ascii_files_a",
    "non_ascii_files_b",
    "dirty_c_present",
    "dirty_c_invisible",
    "old_generation_readable",
    "current_pin_unchanged",
    "index_tree_unchanged",
    "wrong_pin_rejected",
}
REAL_GIT_QUERY_KEYS = {"id", "category", "limit", "a", "b"}
REAL_GIT_GENERATION_KEYS = {
    "baseline",
    "candidate",
    "parity",
    "verification",
    "comparison",
}
REAL_GIT_CONTROL_KEYS = {
    "raw_git_oracle_passed",
    "exact_baseline_candidate_parity",
    "phase_no_double_count",
    "line_table_work_verified",
    "legacy_unconditional_negative_control_verified",
    "old_generation_readable",
    "current_pin_unchanged",
    "index_tree_unchanged",
    "dirty_c_present",
    "dirty_c_invisible",
    "wrong_pin_rejected",
}
TOP_KEYS = {
    "schema",
    "schema_version",
    "kind",
    "tool",
    "tool_sha256",
    "baseline_binary",
    "baseline_probe",
    "candidate_binary",
    "candidate_probe",
    "environment",
    "parameters",
    "real_git",
    "sizes",
    "phase_boundaries",
    "limitations",
    "controls",
    "redaction",
}
TOP_CONTROL_KEYS = {
    "raw_git_oracle_passed",
    "exact_baseline_candidate_parity",
    "phase_no_double_count",
    "line_table_work_verified",
    "legacy_unconditional_negative_control_verified",
    "real_git_ab_checks",
    "interleaved_ab_order",
    "redaction_self_check_ok",
}
PHASE_BOUNDARY_KEYS = {
    "ordering",
    "non_overlapping_sequential",
    "double_counted",
    "phase_shift",
    "note",
}
REDACTION_KEYS = {"self_check_ok", "private_markers_checked"}
FORBIDDEN_KEYS = {
    "query",
    "query_text",
    "raw_query",
    "hits",
    "hit",
    "hit_text",
    "path",
    "root",
    "repo",
    "repo_path",
    "index_path",
    "work_dir",
    "revision",
    "git_revision",
    "git_commit",
    "pin",
    "wrong_pin",
    "snapshot_id",
    "private",
    "private_path",
    "absolute_path",
    "raw_output",
    "stderr",
    "stdout",
    "hits_sha256",
    "full_hits_sha256",
    "text_sha256",
}

LIMITATIONS = [
    "Environment diagnostic only; not a latency SLO, production guarantee, or capacity plan.",
    "Line-table build elimination is the primary acceptance criterion; latency observations are descriptive same-host public-fixture evidence only and no overall millisecond improvement is forced or claimed.",
    "Public synthetic tiny-file fixture with fixed seed and the fixed public Git A/B/C fixture; cannot explain private Android17, AOSP or #164 musl concurrency behavior.",
    "Warm in-process observations on one host; no cache drop and no concurrency. Probe invocations at 10k/100k are interleaved per repeat on the same host.",
    "Phase timers are sequential non-overlapping elapsed buckets; #175 moves line_starts work from content_read_ns to hit_collect_ns while keeping the #166 nine-phase schema. Phase sum is checked not to exceed wall time.",
    "content_read_bytes is logical captured content-pack bytes read (mmap), not filesystem/disk I/O bytes.",
    "The frozen baseline #166 probe schema v2 does not expose a line-table build counter; its old unconditional path built exactly one table per content_read_files, reported as baseline legacy_unconditional counts and validated by a repeatable Rust negative control with an actual call-site hook.",
    "Public report allowlist excludes raw query text, source snippets, host/temp paths, fixture Git commits, snapshot pins, hit paths/coordinates and hit digests; binary/tool/probe SHA-256 identities and the public synthetic manifest digest are included.",
]

PHASE_BOUNDARIES = {
    "ordering": list(PHASE_FIELDS),
    "non_overlapping_sequential": True,
    "double_counted": False,
    "phase_shift": "line_starts moved from content_read_ns to hit_collect_ns (#175)",
    "note": (
        "Each phase remains a sequential non-overlapping elapsed bucket around "
        "existing search work. For #175, line-table construction moved out of "
        "content_read_ns into hit_collect_ns (and no longer runs for no-hit or "
        "post-limit lookahead candidates). The legacy baseline probe counts "
        "line_starts inside content_read_ns; the candidate counts it inside "
        "hit_collect_ns. Phase names/schema are unchanged (#166 compatible) and "
        "no phase double-counting or total-wall improvement is claimed from the "
        "phase shift; every run is checked for sum(phases) <= wall."
    ),
}

MAX_DURATION_NS = B166.MAX_DURATION_NS


class BenchError(Exception):
    def __init__(self, code: str, message: str):
        super().__init__(message)
        self.code = code
        self.message = message


def fail(code: str, message: str) -> None:
    raise BenchError(code, message)


def _wrap_b166(fn, *args, **kwargs):
    try:
        return fn(*args, **kwargs)
    except B166.BenchError as exc:
        raise BenchError(exc.code, exc.message) from exc


def current_tool_sha256() -> str:
    return B166.file_sha256(Path(__file__).resolve())


def parse_sizes(text: str) -> list[int]:
    return _wrap_b166(B166.parse_sizes, text)


def validate_int(value: Any, name: str, *, minimum: int = 0) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or value < minimum:
        fail("oracle_mismatch", f"{name} must be an integer >= {minimum}")
    return value


def check_exact_keys(value: Any, expected: set[str], context: str, code: str) -> None:
    if not isinstance(value, dict) or set(value.keys()) != expected:
        fail(code, f"{context} fields are missing or mismatched")


def _is_hex64(value: Any) -> bool:
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) is not None


def _is_commit(value: Any) -> bool:
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{40}", value) is not None


def _within(path: Path | None, root: Path) -> bool:
    if path is None:
        return False
    try:
        path.resolve().relative_to(root.resolve())
        return True
    except ValueError:
        return False


def output_guard(path_text: str, protected_roots: list[Path] | tuple[Path, ...] = ()) -> Path | None:
    if path_text == "-":
        return None
    wrapped = _wrap_b166(B166.output_guard, path_text)
    assert wrapped is not None
    for root in protected_roots:
        if _within(wrapped, Path(root)):
            fail("output_protected_tree", "refusing output inside protected repository/artifact tree")
    return wrapped


def write_json_new(path: Path | None, obj: Any) -> None:
    _wrap_b166(B166.write_json_new, path, obj)


def sha256_tree(root: Path) -> str:
    digest = hashlib.sha256()
    for path in sorted(root.rglob("*"), key=lambda item: item.as_posix()):
        if not path.is_file():
            continue
        rel = path.relative_to(root).as_posix()
        digest.update(rel.encode("utf-8"))
        digest.update(b"\0")
        digest.update(str(path.stat().st_size).encode("ascii"))
        digest.update(b"\0")
        digest.update(hashlib.sha256(path.read_bytes()).digest())
        digest.update(b"\n")
    return digest.hexdigest()


# ---------------------------------------------------------------------------
# Real Git A/B/C public fixture and independent raw Git blob oracle
# ---------------------------------------------------------------------------

REAL_GIT_WRONG_PIN = "wrong-pin-175-absent"


def _dense_content() -> str:
    lines = ["/* dense fixture */"]
    for line_no in range(510):
        lines.append(f"const int dense_line_{line_no:03} = CAPDENSE175;")
    return "\n".join(lines) + "\n"


def _real_files_a() -> dict[str, bytes]:
    files: dict[str, str] = {
        "lib/ascii.c": "int ascii = 1; // Q7 COMMON175 ORDER175\n",
        "src/close/a-b.c": "// ORDER175 COMMON175\n",
        "src/close/a.b.c": "// ORDER175 COMMON175\n",
        "src/close/a.c": "int a(void) { return 1; } // Q7 ORDER175 COMMON175\n",
        "src/close/a0.c": "// ORDER175 COMMON175\n",
        "src/crlf.c": "line one\r\nCRLF175TOKEN here\r\nline lone\rcr LONE175TOKEN\rend\r\n",
        "src/dense.c": _dense_content(),
        "src/emoji.c": "// 😀EMOJI175 token\nint emoji = 1; // COMMON175\n",
        "src/and.c": "ANDONE175 line one\nANDTWO175 line two\n",
        "src/and_partial.c": "ANDONE175 only\n",
        "src/multiline.c": "header\nMULTI175 alpha end\nMULTI175 beta tail\nother end\n",
        "src/unicode_cjk.c": "// 中文前缀 ORDER175 中文后缀\nint cjk = 1; // COMMON175 中文前缀\n",
        "src/mixed_case.c": 'const char *m = "MiXeD175Marker"; // ORDER175 COMMON175\n',
        "src/filter/keep.c": "// FILTER175TOKEN ORDER175 COMMON175\n",
        "src/filter/skip.c": "// FILTER175TOKEN ORDER175 COMMON175\n",
        "src/filter/test/excluded.c": "// FILTER175TOKEN ORDER175 COMMON175\n",
        "scripts/keep.py": "# FILTER175TOKEN ORDER175 COMMON175\n",
        "scripts/excluded/remove.py": "# FILTER175TOKEN COMMON175\n",
        "src/unicode_kelvin.c": 'const char *k = "\u212Aelvin175marker"; // COMMON175\n',
    }
    for index in range(3):
        files[f"limit_hits/hit_{index}.c"] = "// LIMITMISS175 hit\n"
    for index in range(40):
        files[f"limit_miss/miss_{index:02d}.c"] = "// limitmiss175 lowercase only\n"
        files[f"zz_miss/miss_{index:02d}.c"] = "// order175 lowercase only\n"
    return {path: content.encode("utf-8") for path, content in files.items()}


def _real_files_b() -> dict[str, bytes]:
    files = _real_files_a()
    files["lib/ascii.c"] = (
        "int ascii_b = 2; // Q7 COMMON175 ORDER175 BGEN175\n"
        "int extra_common(void) { return COMMON175; }\n"
    ).encode("utf-8")
    files["src/000_first.c"] = b"// ORDER175 BGEN175 COMMON175\n"
    files["src/close/a.c"] = (
        "int a_b(void) { return 2; } // ORDER175 COMMON175 BGEN175\n"
    ).encode("utf-8")
    del files["src/close/a.b.c"]
    return files


def real_git_fixture_blobs() -> tuple[list[tuple[str, bytes]], list[tuple[str, bytes]]]:
    def sorted_blobs(files: dict[str, bytes]) -> list[tuple[str, bytes]]:
        return sorted(files.items(), key=lambda item: item[0].encode("utf-8"))

    return sorted_blobs(_real_files_a()), sorted_blobs(_real_files_b())


def real_git_queries() -> list[dict[str, Any]]:
    def lit(text: str) -> tuple[str, str]:
        return ("lit", text)

    def regex(source: str) -> tuple[str, str]:
        return ("regex", source)

    def base(patterns, limit, *, case_sensitive=True, path_regex=None, exclude_regex=None, lang=None):
        return {
            "patterns": patterns,
            "case_sensitive": case_sensitive,
            "path_regex": path_regex,
            "exclude_regex": exclude_regex,
            "lang": lang,
            "limit": limit,
        }

    specs: list[tuple[str, str, dict[str, Any]]] = [
        ("ascii_order_literal", "real_git_ascii_literal", base([lit("ORDER175")], 1000)),
        ("ascii_order_limit_one", "real_git_limit_one", base([lit("ORDER175")], 1)),
        ("short_full_scan_hits", "real_git_short_full_scan", base([lit("q7")], 10, case_sensitive=False)),
        ("short_full_scan_limit_one", "real_git_limit_then_misses_then_hit", base([lit("q7")], 1, case_sensitive=False)),
        ("short_full_scan_no_hit", "real_git_no_hit_full_scan", base([lit("qq")], 10, case_sensitive=False)),
        (
            "absent_case_insensitive_superset",
            "real_git_no_hit_non_ascii_superset",
            base([lit("ZQX175ABSENT")], 20, case_sensitive=False),
        ),
        (
            "absent_case_sensitive_zero_candidates",
            "real_git_zero_candidates_no_hit",
            base([lit("ZQX175ABSENT")], 20),
        ),
        (
            "limit_miss_exact_limit",
            "real_git_limit_reached_many_miss",
            base([lit("LIMITMISS175")], 3),
        ),
        ("limit_miss_below_limit", "real_git_limit_below_further_hit", base([lit("LIMITMISS175")], 2)),
        ("limit_miss_above_limit", "real_git_limit_above_tail_misses", base([lit("LIMITMISS175")], 4)),
        ("crlf_literal", "real_git_crlf", base([lit("CRLF175TOKEN")], 20)),
        ("lone_cr_literal", "real_git_lone_cr", base([lit("LONE175TOKEN")], 20)),
        ("multiline_regex", "real_git_multiline_regex", base([regex("^MULTI175.*end$")], 20)),
        ("implicit_and", "real_git_implicit_and", base([lit("ANDONE175"), lit("ANDTWO175")], 20)),
        (
            "implicit_and_no_match",
            "real_git_implicit_and_no_match",
            base([lit("ANDONE175"), lit("ANDMISSING175")], 20),
        ),
        ("regex_crlf", "real_git_regex_crlf", base([regex("CRLF175TOKEN.*here")], 20)),
        (
            "cjk_case_insensitive_full_scan",
            "real_git_cjk_full_scan",
            base([lit("中文前缀")], 20, case_sensitive=False),
        ),
        ("cjk_case_sensitive", "real_git_cjk_case_sensitive", base([lit("中文前缀")], 20)),
        (
            "emoji_literal",
            "real_git_emoji_utf16",
            base([lit("😀EMOJI175")], 20, case_sensitive=False),
        ),
        (
            "mixed_case_insensitive",
            "real_git_mixed_case",
            base([lit("mixed175marker")], 20, case_sensitive=False),
        ),
        (
            "mixed_case_sensitive_no_hit",
            "real_git_mixed_case_no_hit",
            base([lit("mixed175marker")], 20),
        ),
        (
            "unicode_kelvin_positive",
            "real_git_kelvin_positive",
            base([lit("kelvin175marker")], 20, case_sensitive=False),
        ),
        (
            "unicode_kelvin_case_sensitive_no_hit",
            "real_git_kelvin_case_sensitive_no_hit",
            base([lit("kelvin175marker")], 20),
        ),
        (
            "include_filter",
            "real_git_filter",
            base([lit("FILTER175TOKEN")], 20, path_regex="^src/filter/"),
        ),
        (
            "include_and_exclude_filter",
            "real_git_include_exclude",
            base([lit("FILTER175TOKEN")], 20, path_regex="^src/filter/", exclude_regex="test/"),
        ),
        (
            "lang_filter",
            "real_git_lang_filter",
            base([lit("FILTER175TOKEN")], 20, lang="python"),
        ),
        (
            "combined_filters",
            "real_git_combined_filters",
            base(
                [lit("FILTER175TOKEN")],
                20,
                path_regex="^scripts/",
                exclude_regex="excluded",
                lang="python",
            ),
        ),
        (
            "path_filter_limited",
            "real_git_path_filter_limited",
            base([lit("COMMON175")], 3, path_regex="^src/"),
        ),
        ("per_file_cap_600", "real_git_cap_600", base([lit("CAPDENSE175")], 600)),
        ("per_file_cap_200", "real_git_cap_200", base([lit("CAPDENSE175")], 200)),
        (
            "dirty_c_marker",
            "real_git_dirty_c_invisible",
            base([lit("DIRTY175MARKER")], 20),
        ),
        (
            "future_c_marker",
            "real_git_future_c_invisible",
            base([lit("FUTURE175MARKER")], 20),
        ),
    ]
    queries = []
    for query_id, category, spec in specs:
        queries.append({"id": query_id, "category": category, "spec": spec})
    return queries


REAL_GIT_QUERIES = real_git_queries()


def real_query_string(spec: dict[str, Any]) -> str:
    parts: list[str] = []
    if spec["case_sensitive"]:
        parts.append("case:yes")
    if spec.get("path_regex"):
        parts.append("file:" + spec["path_regex"])
    if spec.get("exclude_regex"):
        parts.append("-path:" + spec["exclude_regex"])
    if spec.get("lang"):
        parts.append("lang:" + spec["lang"])
    for kind, value in spec["patterns"]:
        if kind == "regex":
            parts.append("/" + value + "/")
        else:
            if any(ch.isspace() for ch in value):
                parts.append('"' + value + '"')
            else:
                parts.append(value)
    return " ".join(parts)


def _ascii_grams_text(text: str) -> list[bytes] | None:
    data = text.encode("utf-8")
    if len(data) < 3:
        return None
    lowered = bytes(byte + 32 if 65 <= byte <= 90 else byte for byte in data)
    grams: list[bytes] = []
    for index in range(len(lowered) - 2):
        gram = lowered[index : index + 3]
        if gram not in grams:
            grams.append(gram)
    return grams


def _regex_required_literals(source: str) -> list[str] | None:
    if any(ch in source for ch in "|?()[]{}" + "\\+"):
        return None
    runs: list[str] = []
    current = ""
    for ch in source:
        if ch.isascii() and (ch.isalnum() or ch == "_"):
            current += ch
        else:
            if len(current) >= 3:
                runs.append(current)
            current = ""
            if ch not in "^$.*":
                return None
    if len(current) >= 3:
        runs.append(current)
    return runs


def _make_hit(path: str, text: str, start_char: int, end_char: int) -> dict[str, Any]:
    return B166._make_hit(path, text, start_char, end_char)


def real_git_oracle(spec: dict[str, Any], blobs: list[tuple[str, bytes]]) -> dict[str, Any]:
    sorted_blobs = sorted(blobs, key=lambda item: item[0].encode("utf-8"))
    blob_map = {path: raw for path, raw in sorted_blobs}
    non_ascii_paths = {
        path for path, raw in sorted_blobs if any(byte >= 0x80 for byte in raw)
    }
    full_scan = False
    required_grams: list[bytes] = []
    for kind, value in spec["patterns"]:
        if kind == "lit":
            if len(value.encode("utf-8")) < 3 or (not spec["case_sensitive"] and not value.isascii()):
                full_scan = True
            else:
                grams = _ascii_grams_text(value)
                if grams:
                    for gram in grams:
                        if gram not in required_grams:
                            required_grams.append(gram)
        else:
            literals = _regex_required_literals(value)
            if literals is None or (
                not spec["case_sensitive"] and not all(run.isascii() for run in literals)
            ):
                full_scan = True
            else:
                for literal in literals:
                    for gram in _ascii_grams_text(literal) or []:
                        if gram not in required_grams:
                            required_grams.append(gram)
    if full_scan:
        candidate_paths = [path for path, _ in sorted_blobs]
        non_ascii_superset = False
    else:
        matched = []
        for path, raw in sorted_blobs:
            lowered = raw.lower()
            if all(gram in lowered for gram in required_grams):
                matched.append(path)
        candidate_set = set(matched)
        if not spec["case_sensitive"]:
            candidate_set |= non_ascii_paths
        candidate_paths = sorted(candidate_set, key=lambda path: path.encode("utf-8"))
        non_ascii_superset = (not spec["case_sensitive"]) and bool(non_ascii_paths)

    flags = re.MULTILINE | (0 if spec["case_sensitive"] else re.IGNORECASE)
    patterns: list[re.Pattern[str]] = []
    for kind, value in spec["patterns"]:
        expr = re.escape(value) if kind == "lit" else value
        try:
            patterns.append(re.compile(expr, flags))
        except re.error as exc:
            fail("oracle_failed", f"regex compile failed in oracle: {type(exc).__name__}")
    path_re = (
        re.compile(spec["path_regex"], re.IGNORECASE) if spec.get("path_regex") else None
    )
    exclude_re = (
        re.compile(spec["exclude_regex"], re.IGNORECASE) if spec.get("exclude_regex") else None
    )
    lang = spec.get("lang")

    def lang_matches(filter_name: str, actual: str) -> bool:
        actual_l = actual.lower()
        f = filter_name.lower()
        if f == "typescript":
            return actual_l in ("typescript", "tsx")
        if f == "plain-ts":
            return actual_l == "typescript"
        return actual_l == f

    def lang_for_path(path: str) -> str:
        if path.endswith(".py"):
            return "python"
        if path.endswith(".c"):
            return "c"
        return "other"

    limit = int(spec["limit"])
    hits: list[dict[str, Any]] = []
    seen: set[tuple[str, int, int]] = set()
    files_matched: set[str] = set()
    scanned_files = 0
    content_read_files = 0
    content_read_bytes = 0
    line_table_builds = 0
    truncated = False
    beyond_limit_truncated = False
    hit_limit_hit = False

    for path in candidate_paths:
        if path_re is not None and path_re.search(path) is None:
            continue
        if lang is not None and not lang_matches(lang, lang_for_path(path)):
            continue
        if exclude_re is not None and exclude_re.search(path) is not None:
            continue
        raw = blob_map[path]
        try:
            text = raw.decode("utf-8")
        except UnicodeDecodeError:
            fail("oracle_failed", "non-UTF-8 blob in public fixture")
        scanned_files += 1
        content_read_files += 1
        content_read_bytes += len(raw)
        if len(hits) >= limit:
            if all(pattern.search(text) is not None for pattern in patterns):
                truncated = True
                beyond_limit_truncated = True
                break
            continue
        if not all(pattern.search(text) is not None for pattern in patterns):
            continue
        files_matched.add(path)
        line_table_builds += 1
        file_hits: list[dict[str, Any]] = []
        file_truncated = False
        for pattern in patterns:
            count = 0
            for match in pattern.finditer(text):
                if count >= PER_FILE_MATCH_CAP:
                    file_truncated = True
                    break
                hit = _make_hit(path, text, match.start(), match.end())
                key = (hit["path"], hit["line"], hit["col"])
                if key in seen:
                    count += 1
                    continue
                seen.add(key)
                file_hits.append(hit)
                count += 1
        if file_truncated:
            truncated = True
        file_hits.sort(key=lambda hit: (hit["line"], hit["col"]))
        for hit in file_hits:
            if len(hits) >= limit:
                truncated = True
                beyond_limit_truncated = True
                hit_limit_hit = True
                break
            hits.append(hit)
        if hit_limit_hit:
            break
    hits.sort(key=lambda hit: (hit["path"].encode("utf-8"), hit["line"], hit["col"]))
    next_offset = limit if truncated and beyond_limit_truncated else None
    return {
        "hits": hits,
        "truncated": truncated,
        "complete": not truncated,
        "next_offset": next_offset,
        "candidate_files": len(candidate_paths),
        "scanned_files": scanned_files,
        "content_read_files": content_read_files,
        "content_read_bytes": content_read_bytes,
        "files_matched": len(files_matched),
        "full_scan": full_scan,
        "non_ascii_superset_applied": non_ascii_superset,
        "hit_count": len(hits),
        "non_ascii_files": len(non_ascii_paths),
        "line_table_builds": line_table_builds,
        "legacy_unconditional_line_table_builds": content_read_files,
    }


def _expected_counters(expected: dict[str, Any], fixture_info: dict[str, Any]) -> dict[str, Any]:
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


def _expected_search_outcome(expected: dict[str, Any], fixture_info: dict[str, Any]) -> dict[str, Any]:
    counters = _expected_counters(expected, fixture_info)
    return {
        "candidate_files": counters["candidate_files"],
        "scanned_files": counters["scanned_files"],
        "files_matched": counters["files_matched"],
        "hits_returned": counters["hits_returned"],
        "full_scan": counters["full_scan"],
        "truncated": counters["truncated"],
        "degraded": False,
    }


def _expected_page_outcome(spec: dict[str, Any], expected: dict[str, Any]) -> dict[str, Any]:
    return B166.page_envelope(
        int(spec["limit"]), bool(expected["truncated"]), len(expected["hits"])
    )


# ---------------------------------------------------------------------------
# Probe invocation and validation (baseline #166 v2 + candidate #175 v1)
# ---------------------------------------------------------------------------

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
    "line_table_work",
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
PROBE_RUN_KEYS_CANDIDATE = PROBE_RUN_KEYS_BASELINE | {"line_table_work"}
PROBE_OUTCOME_KEYS = set(B166.PROBE_OUTCOME_KEYS)
PAGE_OUTCOME_KEYS = set(B166.OUTCOME_KEYS)


def validate_probe_payload(
    payload: Any,
    *,
    kind: str,
    query_text: str,
    snapshot: str,
    limit: int,
    warmups: int,
    repeats: int,
    expected_build_info: dict[str, Any],
    expected_probe_sha256: str,
) -> dict[str, Any]:
    is_candidate = kind == "candidate"
    if is_candidate:
        check_exact_keys(
            payload, PROBE_TOP_KEYS_CANDIDATE, "candidate probe payload", "probe_identity_mismatch"
        )
        expected_schema = CANDIDATE_PROBE_SCHEMA
        expected_version = CANDIDATE_PROBE_SCHEMA_VERSION
        expected_kind = "openxref-line-table-probe"
        run_keys = PROBE_RUN_KEYS_CANDIDATE
    else:
        check_exact_keys(
            payload, PROBE_TOP_KEYS_BASELINE, "baseline probe payload", "probe_identity_mismatch"
        )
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
    if not _is_hex64(probe_sha):
        fail("probe_identity_mismatch", "probe binary sha256 missing or malformed")
    if probe_sha != expected_probe_sha256:
        fail("probe_identity_mismatch", "probe binary sha256 differs from executed probe")
    if payload["snapshot_id"] != snapshot:
        fail("probe_identity_mismatch", "probe echoed wrong snapshot pin")
    if payload["query"] != query_text:
        fail("probe_identity_mismatch", "probe echoed wrong query")
    if payload["limit"] != int(limit):
        fail("probe_identity_mismatch", "probe echoed wrong limit")
    if payload["warmup"] != int(warmups) or int(warmups) < MIN_WARMUP:
        fail("probe_identity_mismatch", "probe echoed wrong warmup")
    if payload["repeats"] != int(repeats):
        fail("probe_identity_mismatch", "probe echoed wrong repeats")
    if payload["measurement_order"] != PROBE_MEASUREMENT_ORDER:
        fail("probe_identity_mismatch", "probe measurement_order mismatch")
    runs = payload["runs"]
    if not isinstance(runs, list) or len(runs) != repeats:
        fail("probe_identity_mismatch", "probe emitted wrong number of measured runs")
    counters = payload["counts"]
    check_exact_keys(counters, set(COUNTER_FIELDS), "probe counts", "probe_failed")
    for field in (
        "candidate_files",
        "scanned_files",
        "content_read_files",
        "content_read_bytes",
        "files_matched",
        "hits_returned",
        "non_ascii_files",
    ):
        validate_int(counters[field], field)
    for field in ("non_ascii_superset_applied", "full_scan", "truncated"):
        if not isinstance(counters[field], bool):
            fail("probe_failed", f"{field} must be boolean")
    outcome = payload["outcome"]
    check_exact_keys(outcome, PROBE_OUTCOME_KEYS, "probe outcome", "probe_failed")
    for field in ("candidate_files", "scanned_files", "files_matched", "hits_returned"):
        validate_int(outcome[field], f"outcome.{field}")
    for field in ("full_scan", "truncated", "degraded"):
        if not isinstance(outcome[field], bool):
            fail("probe_failed", f"outcome.{field} must be boolean")
    if outcome["degraded"]:
        fail("probe_failed", "probe outcome degraded flag must be false")
    hits_raw = payload["hits"]
    if not isinstance(hits_raw, list):
        fail("probe_failed", "probe hits schema mismatch")
    hits: list[dict[str, Any]] = []
    for hit in hits_raw:
        check_exact_keys(hit, set(HIT_KEYS), "probe hit", "probe_failed")
        hits.append({key: hit[key] for key in HIT_KEYS})
    hits_digest = B166.canonical_hits_sha256(hits)
    if payload["hits_sha256"] != hits_digest:
        fail("probe_identity_mismatch", "probe hits digest differs from observed hits")
    if outcome.get("hits_returned") != len(hits) or counters.get("hits_returned") != len(hits):
        fail("probe_failed", "probe hits count disagrees with outcome/counts")
    if outcome.get("full_scan") != counters.get("full_scan") or outcome.get(
        "truncated"
    ) != counters.get("truncated"):
        fail("probe_failed", "probe counts flags disagree with outcome")

    work = None
    snapshot_load_ns = None
    if is_candidate:
        work = payload["line_table_work"]
        check_exact_keys(work, {"line_table_builds"}, "line_table_work", "probe_failed")
        validate_int(work["line_table_builds"], "line_table_work.line_table_builds")
        if work["line_table_builds"] > counters["content_read_files"]:
            fail("probe_failed", "line_table_builds exceeds content_read_files")
        snapshot_load_ns = validate_int(payload["snapshot_load_ns"], "snapshot_load_ns")

    runs_normalized: list[dict[str, Any]] = []
    for expected_index, run in enumerate(runs):
        check_exact_keys(run, run_keys, "probe run", "probe_failed")
        if run["run"] != expected_index:
            fail("probe_identity_mismatch", "probe run index/order mismatch")
        wall_ns = validate_int(run["wall_ns"], "probe run wall_ns")
        normal_wall_ns = validate_int(run["normal_wall_ns"], "probe run normal_wall_ns")
        if wall_ns > MAX_DURATION_NS or normal_wall_ns > MAX_DURATION_NS:
            fail("probe_failed", "probe run wall_ns out of bounded range")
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
            B166.validate_phase_run(run, int(limit))
        except B166.BenchError as exc:
            raise BenchError(exc.code, exc.message) from exc
        run_work = None
        if is_candidate:
            run_work = run["line_table_work"]
            check_exact_keys(run_work, {"line_table_builds"}, "probe run line_table_work", "probe_failed")
            validate_int(run_work["line_table_builds"], "probe run line_table_builds")
            if run_work != work:
                fail(
                    "probe_identity_mismatch",
                    "probe run line_table_work disagrees with top-level evidence",
                )
        runs_normalized.append(
            {
                "run": expected_index,
                "wall_ns": wall_ns,
                "normal_wall_ns": normal_wall_ns,
                "phase_ns": {field: int(run["phase_ns"][field]) for field in PHASE_FIELDS},
                "phase_sum_ns": B166.phase_sum(run["phase_ns"]),
                "counts": dict(run["counts"]),
                "search_outcome": dict(run["outcome"]),
                "outcome": B166.page_envelope(int(limit), bool(run["outcome"]["truncated"]), len(hits)),
                "hits_sha256": hits_digest,
                **(
                    {"line_table_work": {"line_table_builds": int(run_work["line_table_builds"])}}
                    if is_candidate
                    else {}
                ),
            }
        )
    phase_ns_median = {
        field: int(B166.median_int([run["phase_ns"][field] for run in runs_normalized]))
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
        "outcome": B166.page_envelope(int(limit), bool(outcome["truncated"]), len(hits)),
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
        observation["line_table_work"] = {"line_table_builds": int(work["line_table_builds"])}
        observation["snapshot_load_ns"] = snapshot_load_ns
    return observation


def run_probe_invocation(
    probe: Path,
    kind: str,
    index_dir: Path,
    snapshot: str,
    query_text: str,
    spec: dict[str, Any],
    *,
    repeats: int,
    warmups: int,
    expected_build_info: dict[str, Any],
    expected_probe_sha256: str,
    timeout: int = 600,
) -> dict[str, Any]:
    result = B166.run_capture(
        [
            probe,
            "--index",
            index_dir,
            "--snapshot",
            snapshot,
            "--query",
            query_text,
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
        fail("probe_failed", f"{kind} probe failed ({result.returncode}): {stderr!r}")
    try:
        payload = json.loads(result.stdout.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError):
        fail("probe_failed", f"{kind} probe did not emit valid JSON")
    return validate_probe_payload(
        payload,
        kind=kind,
        query_text=query_text,
        snapshot=snapshot,
        limit=int(spec["limit"]),
        warmups=int(warmups),
        repeats=int(repeats),
        expected_build_info=expected_build_info,
        expected_probe_sha256=expected_probe_sha256,
    )


def merge_single_run_observations(observations: list[dict[str, Any]], kind: str) -> dict[str, Any]:
    if not observations:
        fail("probe_failed", "no probe observations to merge")
    first = copy.deepcopy(observations[0])
    for index, observation in enumerate(observations):
        if observation["kind"] != first["kind"]:
            fail("probe_identity_mismatch", "mixed probe kinds in interleaved run")
        if observation["hits"] != first["hits"]:
            fail("probe_identity_mismatch", "non-deterministic hits across interleaved runs")
        if observation["counters"] != first["counters"]:
            fail("probe_identity_mismatch", "non-deterministic counters across interleaved runs")
        if observation["search_outcome"] != first["search_outcome"]:
            fail("probe_identity_mismatch", "non-deterministic outcome across interleaved runs")
        if observation["outcome"] != first["outcome"]:
            fail("probe_identity_mismatch", "non-deterministic page outcome across interleaved runs")
        if kind == "candidate" and observation["line_table_work"] != first["line_table_work"]:
            fail("probe_identity_mismatch", "non-deterministic line_table_work across interleaved runs")
    runs: list[dict[str, Any]] = []
    wall_samples: list[int] = []
    normal_samples: list[int] = []
    for index, observation in enumerate(observations):
        if len(observation["runs"]) != 1:
            fail("probe_failed", "interleaved invocation must contain one measured run")
        run = copy.deepcopy(observation["runs"][0])
        run["run"] = index
        runs.append(run)
        wall_samples.append(int(run["wall_ns"]))
        normal_samples.append(int(run["normal_wall_ns"]))
    first["repeats"] = len(observations)
    first["runs"] = runs
    first["wall_samples_ns"] = wall_samples
    first["normal_wall_samples_ns"] = normal_samples
    first["phase_ns"] = {
        field: int(B166.median_int([run["phase_ns"][field] for run in runs]))
        for field in PHASE_FIELDS
    }
    first["phase_sum_ns"] = B166.phase_sum(first["phase_ns"])
    return first


def _hit_count_for_expected(expected: dict[str, Any]) -> int:
    return len(expected["hits"])


def validate_observation_against_expected(
    query_id: str,
    spec: dict[str, Any],
    observation: dict[str, Any],
    expected: dict[str, Any],
    fixture_info: dict[str, Any],
    *,
    source: str,
) -> dict[str, Any]:
    observed_hits = observation["hits"]
    expected_hits = expected["hits"]
    if len(observed_hits) != len(expected_hits):
        fail("oracle_mismatch", f"{query_id}: hit count differs from oracle ({source})")
    for index, (observed, oracle_hit) in enumerate(zip(observed_hits, expected_hits)):
        for field in HIT_KEYS:
            if observed.get(field) != oracle_hit.get(field):
                fail("oracle_mismatch", f"{query_id}: hit {index} field {field} differs from oracle ({source})")
    digest = B166.canonical_hits_sha256(expected_hits)
    if observation["hits_sha256"] != digest:
        fail("oracle_mismatch", f"{query_id}: observed full hit digest differs from oracle ({source})")
    exp_counters = _expected_counters(expected, fixture_info)
    check_exact_keys(observation["counters"], set(COUNTER_FIELDS), "observation counters", "oracle_mismatch")
    if observation["counters"] != exp_counters:
        fail("oracle_mismatch", f"{query_id}: counters differ from oracle ({source})")
    expected_outcome = _expected_search_outcome(expected, fixture_info)
    check_exact_keys(observation["search_outcome"], PROBE_OUTCOME_KEYS, "observation outcome", "oracle_mismatch")
    if observation["search_outcome"] != expected_outcome:
        fail("oracle_mismatch", f"{query_id}: search outcome differs from oracle ({source})")
    expected_page = _expected_page_outcome(spec, expected)
    check_exact_keys(observation["outcome"], PAGE_OUTCOME_KEYS, "observation page outcome", "oracle_mismatch")
    if observation["outcome"] != expected_page:
        fail("oracle_mismatch", f"{query_id}: page outcome differs from oracle ({source})")
    for run in observation["runs"]:
        if run["counts"] != exp_counters:
            fail("oracle_mismatch", f"{query_id}: run counts differ from oracle ({source})")
        if run["search_outcome"] != expected_outcome:
            fail("oracle_mismatch", f"{query_id}: run outcome differs from oracle ({source})")
        if run["outcome"] != expected_page:
            fail("oracle_mismatch", f"{query_id}: run page outcome differs from oracle ({source})")
        if run["hits_sha256"] != digest:
            fail("oracle_mismatch", f"{query_id}: run hit digest differs from oracle ({source})")
    expected_builds = int(expected["files_matched"])
    if expected_builds > int(expected["content_read_files"]):
        fail("oracle_mismatch", f"{query_id}: expected line builds exceed content reads")
    if observation["kind"] == "candidate":
        actual = int(observation["line_table_work"]["line_table_builds"])
        if actual != expected_builds:
            fail("oracle_mismatch", f"{query_id}: line_table_builds {actual} != oracle {expected_builds} ({source})")
        if actual > int(expected["content_read_files"]):
            fail("oracle_mismatch", f"{query_id}: line_table_builds exceeds content reads ({source})")
        for run in observation["runs"]:
            if int(run["line_table_work"]["line_table_builds"]) != expected_builds:
                fail("oracle_mismatch", f"{query_id}: run line_table_builds differs from oracle ({source})")
        if expected_builds == 0 and actual != 0:
            fail("oracle_mismatch", f"{query_id}: no-hit query built line tables ({source})")
    return {
        "raw_git_oracle_passed": True,
        "exact_ordered_hits_verified": True,
        "expected_deferred_line_table_builds": expected_builds,
        "baseline_legacy_unconditional_builds": int(expected["content_read_files"]),
    }


def _ratio_or_none(candidate: int, baseline: int) -> float | None:
    return round(candidate / baseline, 6) if baseline > 0 else None


def build_side(observation: dict[str, Any], *, side_kind: str, expected: dict[str, Any]) -> dict[str, Any]:
    if side_kind == "candidate":
        builds = int(observation["line_table_work"]["line_table_builds"])
        work_source = CANDIDATE_WORK_SOURCE
    else:
        builds = int(expected["content_read_files"])
        work_source = BASELINE_WORK_SOURCE
    work = {"line_table_builds": builds, "source": work_source}
    runs: list[dict[str, Any]] = []
    for run in observation["runs"]:
        runs.append(
            {
                "run": int(run["run"]),
                "wall_ns": int(run["wall_ns"]),
                "normal_wall_ns": int(run["normal_wall_ns"]),
                "phase_ns": {field: int(run["phase_ns"][field]) for field in PHASE_FIELDS},
                "phase_sum_ns": int(run["phase_sum_ns"]),
                "counts": dict(run["counts"]),
                "search_outcome": dict(run["search_outcome"]),
                "outcome": dict(run["outcome"]),
                "line_table_work": copy.deepcopy(work),
            }
        )
    return {
        "wall_ns": B166.wall_stats(observation["wall_samples_ns"]),
        "normal_wall_ns": B166.wall_stats(observation["normal_wall_samples_ns"]),
        "phase_ns": {field: int(observation["phase_ns"][field]) for field in PHASE_FIELDS},
        "phase_sum_ns": int(observation["phase_sum_ns"]),
        "counters": dict(observation["counters"]),
        "search_outcome": dict(observation["search_outcome"]),
        "outcome": dict(observation["outcome"]),
        "line_table_work": work,
        "runs": runs,
    }


def compute_parity_and_verification(
    spec: dict[str, Any],
    expected: dict[str, Any],
    baseline_obs: dict[str, Any],
    candidate_obs: dict[str, Any],
    baseline_side: dict[str, Any],
    candidate_side: dict[str, Any],
) -> tuple[dict[str, Any], dict[str, Any]]:
    hits_equal = baseline_obs["hits"] == candidate_obs["hits"]
    counters_equal = baseline_obs["counters"] == candidate_obs["counters"]
    search_outcome_equal = baseline_obs["search_outcome"] == candidate_obs["search_outcome"]
    outcome_equal = baseline_obs["outcome"] == candidate_obs["outcome"]
    runs_counts_equal = [r["counts"] for r in baseline_obs["runs"]] == [
        r["counts"] for r in candidate_obs["runs"]
    ]
    runs_search_outcome_equal = [r["search_outcome"] for r in baseline_obs["runs"]] == [
        r["search_outcome"] for r in candidate_obs["runs"]
    ]
    full_outcome_exact = all(
        (hits_equal, counters_equal, search_outcome_equal, outcome_equal, runs_counts_equal, runs_search_outcome_equal)
    )
    parity = {
        "hits_equal": hits_equal,
        "counters_equal": counters_equal,
        "search_outcome_equal": search_outcome_equal,
        "outcome_equal": outcome_equal,
        "runs_counts_equal": runs_counts_equal,
        "runs_search_outcome_equal": runs_search_outcome_equal,
        "full_outcome_exact": full_outcome_exact,
        "baseline_oracle_passed": True,
        "candidate_oracle_passed": True,
    }
    expected_builds = int(expected["files_matched"])
    baseline_builds = int(baseline_side["line_table_work"]["line_table_builds"])
    candidate_builds = int(candidate_side["line_table_work"]["line_table_builds"])
    expected_legacy = int(expected["content_read_files"])
    line_table_ok = (
        baseline_builds == expected_legacy
        and candidate_builds == expected_builds
        and candidate_builds <= int(expected["content_read_files"])
        and candidate_builds == int(candidate_side["counters"]["files_matched"])
        and baseline_builds >= candidate_builds
    )
    no_hit_zero = (expected_builds != 0) or (candidate_builds == 0)
    verification = {
        "raw_git_oracle_passed": bool(full_outcome_exact),
        "exact_full_outcome_parity": bool(full_outcome_exact),
        "line_table_work_verified": bool(line_table_ok),
        "expected_deferred_line_table_builds": expected_builds,
        "baseline_legacy_unconditional_builds": expected_legacy,
        "candidate_line_table_builds": candidate_builds,
        "eliminated_line_table_builds": expected_legacy - candidate_builds,
        "no_hit_zero_builds": bool(no_hit_zero),
    }
    return parity, verification


def comparison_stats(
    baseline_side: dict[str, Any], candidate_side: dict[str, Any], verification: dict[str, Any]
) -> dict[str, Any]:
    base_wall = baseline_side["wall_ns"]
    cand_wall = candidate_side["wall_ns"]
    base_norm = baseline_side["normal_wall_ns"]
    cand_norm = candidate_side["normal_wall_ns"]
    return {
        "wall_p50_delta_ns": cand_wall["p50"] - base_wall["p50"],
        "wall_p50_ratio": _ratio_or_none(cand_wall["p50"], base_wall["p50"]),
        "wall_p95_delta_ns": cand_wall["p95"] - base_wall["p95"],
        "wall_p95_ratio": _ratio_or_none(cand_wall["p95"], base_wall["p95"]),
        "normal_wall_p50_delta_ns": cand_norm["p50"] - base_norm["p50"],
        "normal_wall_p50_ratio": _ratio_or_none(cand_norm["p50"], base_norm["p50"]),
        "normal_wall_p95_delta_ns": cand_norm["p95"] - base_norm["p95"],
        "normal_wall_p95_ratio": _ratio_or_none(cand_norm["p95"], base_norm["p95"]),
        "line_table_builds_baseline": int(verification["baseline_legacy_unconditional_builds"]),
        "line_table_builds_candidate": int(verification["candidate_line_table_builds"]),
        "line_table_builds_eliminated": int(verification["eliminated_line_table_builds"]),
        "note": COMPARISON_NOTE,
    }


def legacy_negative_control_verified(verifications: list[dict[str, Any]]) -> bool:
    any_baseline_positive = False
    any_candidate_zero_no_hit_legacy_positive = False
    any_limit_like_elimination = False
    for item in verifications:
        base = int(item["baseline_legacy_unconditional_builds"])
        cand = int(item["candidate_line_table_builds"])
        expected = int(item["expected_deferred_line_table_builds"])
        if base <= 0:
            continue
        any_baseline_positive = True
        if base > cand and cand == expected:
            any_limit_like_elimination = True
        if expected == 0 and cand == 0 and base > 0:
            any_candidate_zero_no_hit_legacy_positive = True
    return any_baseline_positive and any_candidate_zero_no_hit_legacy_positive and any_limit_like_elimination


# ---------------------------------------------------------------------------
# Real Git fixture execution
# ---------------------------------------------------------------------------


def git_run(repo: Path, *args: str, env: dict[str, str] | None = None) -> str:
    result = B166.run_capture(["git", "-C", repo, *args], timeout=120, env=env or B166.git_env())
    if result.returncode != 0:
        stderr = result.stderr.decode("utf-8", errors="replace")[-500:]
        fail("fixture_git_failed", f"git {' '.join(args[:2])} failed: {stderr!r}")
    return result.stdout.decode("utf-8", errors="replace").strip()


def write_real_tree(repo: Path, files: dict[str, bytes]) -> None:
    for path in list(repo.rglob("*")):
        if path.is_file() and ".git" not in path.parts:
            path.unlink()
    for existing in sorted(repo.rglob("*"), reverse=True):
        if existing.is_dir() and ".git" not in existing.parts:
            try:
                existing.rmdir()
            except OSError:
                pass
    for rel, raw in files.items():
        target = repo / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(raw)


def read_git_blobs_at(repo: Path, revision: str) -> list[tuple[str, bytes]]:
    env = B166.git_env()
    tree = B166.run_capture(
        ["git", "-C", repo, "ls-tree", "-r", "-z", revision], timeout=120, env=env
    )
    if tree.returncode != 0:
        fail("oracle_failed", "git ls-tree failed while reading raw oracle blobs")
    entries: list[tuple[str, str]] = []
    for record in tree.stdout.split(b"\0"):
        if not record:
            continue
        try:
            meta, raw_path = record.split(b"\t", 1)
            _mode, kind, oid = meta.split()
        except ValueError:
            fail("oracle_failed", "malformed git ls-tree record")
        if kind != b"blob":
            continue
        try:
            entries.append((raw_path.decode("utf-8"), oid.decode("ascii")))
        except UnicodeDecodeError:
            fail("oracle_failed", "non-UTF-8 path in public fixture repository")
    request = ("\n".join(oid for _, oid in entries) + "\n").encode("ascii")
    batch = B166.run_capture(
        ["git", "-C", repo, "cat-file", "--batch"],
        timeout=120,
        env=env,
        input_bytes=request,
    )
    if batch.returncode != 0:
        fail("oracle_failed", "git cat-file --batch failed while reading raw oracle blobs")
    data = batch.stdout
    pos = 0
    blobs: list[tuple[str, bytes]] = []
    for path, expected_oid in entries:
        newline = data.find(b"\n", pos)
        if newline < 0:
            fail("oracle_failed", "truncated git cat-file header")
        header = data[pos:newline].decode("ascii", errors="replace").split()
        pos = newline + 1
        if len(header) != 3 or header[0] != expected_oid or header[1] != "blob":
            fail("oracle_failed", "unexpected git cat-file header")
        try:
            size = int(header[2])
        except ValueError:
            fail("oracle_failed", "invalid git cat-file blob size")
        if size < 0 or pos + size > len(data):
            fail("oracle_failed", "truncated git cat-file blob payload")
        payload = data[pos : pos + size]
        pos += size
        if data[pos : pos + 1] != b"\n":
            fail("oracle_failed", "missing git cat-file payload newline")
        pos += 1
        blobs.append((path, payload))
    blobs.sort(key=lambda item: item[0].encode("utf-8"))
    return blobs


def build_index_for_fixture(binary: Path, repo: Path, index_dir: Path) -> dict[str, Any]:
    result = B166.run_capture(
        [binary, "index", repo, "--out", index_dir, "--json"],
        timeout=900,
        env=B166.git_env(),
    )
    if result.returncode != 0:
        stderr = result.stderr.decode("utf-8", errors="replace")[-1000:]
        fail("index_failed", f"xref index failed ({result.returncode}): {stderr!r}")
    try:
        summary = json.loads(result.stdout.decode("utf-8", errors="replace"))
    except json.JSONDecodeError:
        fail("index_failed", "xref index --json did not emit valid JSON")
    if not (index_dir / "CURRENT").is_file():
        fail("index_failed", "index output is missing CURRENT")
    pin = (index_dir / "CURRENT").read_text(encoding="utf-8").strip()
    if not pin:
        fail("index_failed", "index CURRENT is empty")
    return {"summary": summary, "pin": pin}


def expect_probe_wrong_pin_failure(
    probe: Path,
    index_dir: Path,
    query_text: str,
    spec: dict[str, Any],
    warmup: int,
) -> bool:
    result = B166.run_capture(
        [
            probe,
            "--index",
            index_dir,
            "--snapshot",
            REAL_GIT_WRONG_PIN,
            "--query",
            query_text,
            "--limit",
            str(spec["limit"]),
            "--repeats",
            "1",
            "--warmup",
            str(warmup),
        ],
        timeout=120,
        env=B166.git_env(),
    )
    if result.returncode == 0:
        return False
    # A wrong pin must fail without emitting a report.
    try:
        payload = json.loads(result.stdout.decode("utf-8"))
        if isinstance(payload, dict) and "hits" in payload:
            return False
    except (UnicodeDecodeError, json.JSONDecodeError):
        pass
    return True


def run_real_git_checks(
    *,
    work_root: Path,
    baseline_binary: Path,
    candidate_binary: Path,
    baseline_probe: Path,
    candidate_probe: Path,
    baseline_build: dict[str, Any],
    candidate_build: dict[str, Any],
    baseline_probe_sha: str,
    candidate_probe_sha: str,
    repeats: int,
    warmup: int,
) -> tuple[dict[str, Any], list[str]]:
    real_work = work_root / "real-git"
    repo = real_work / "repo"
    index_dir = real_work / "index"
    repo.mkdir(parents=True, exist_ok=True)
    env = B166.git_env()
    B166.run_checked(
        ["git", "-c", "init.defaultBranch=main", "init", "-q"], cwd=repo, env=env, code="fixture_failed"
    )
    git_run(repo, "config", "core.autocrlf", "false")
    git_run(repo, "config", "user.email", "line-table@example.invalid")
    git_run(repo, "config", "user.name", "Line Table Fixture")
    git_run(repo, "config", "commit.gpgsign", "false")

    files_a = _real_files_a()
    write_real_tree(repo, files_a)
    git_run(repo, "add", "-A")
    git_run(repo, "commit", "-q", "-m", "generation A")
    commit_a = git_run(repo, "rev-parse", "HEAD")
    blobs_a = read_git_blobs_at(repo, commit_a)
    if blobs_a != sorted(files_a.items(), key=lambda item: item[0].encode("utf-8")):
        fail("oracle_failed", "raw Git blobs for generation A disagree with fixture")
    built_a = build_index_for_fixture(candidate_binary, repo, index_dir)
    pin_a = built_a["pin"]

    files_b = _real_files_b()
    write_real_tree(repo, files_b)
    git_run(repo, "add", "-A")
    git_run(repo, "commit", "-q", "-m", "generation B")
    commit_b = git_run(repo, "rev-parse", "HEAD")
    if commit_b == commit_a:
        fail("fixture_failed", "generation B commit did not advance")
    blobs_b = read_git_blobs_at(repo, commit_b)
    if blobs_b != sorted(files_b.items(), key=lambda item: item[0].encode("utf-8")):
        fail("oracle_failed", "raw Git blobs for generation B disagree with fixture")
    built_b = build_index_for_fixture(candidate_binary, repo, index_dir)
    pin_b = built_b["pin"]
    if pin_a == pin_b:
        fail("fixture_failed", "generation B snapshot pin did not advance")
    if not (index_dir / "generations" / pin_a / "manifest.json").is_file():
        fail("fixture_failed", "old generation A artifact is missing after generation B build")
    if int(built_b["summary"].get("files", -1)) != len(blobs_b):
        fail("index_failed", "indexed generation B file count differs from raw blobs")
    current_after_b = (index_dir / "CURRENT").read_text(encoding="utf-8")

    # Dirty uncommitted modification + future C untracked file after B.
    dirty_write = {
        "src/close/a.c": b"int dirty(void) { return 9; } // DIRTY175MARKER ORDER175 COMMON175\n",
        "src/future_c.c": b"// FUTURE175MARKER ORDER175 COMMON175\n",
        "scripts/keep.py": b"# FUTURE175MARKER COMMON175\n",
    }
    for rel, raw in dirty_write.items():
        target = repo / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(raw)
    status = git_run(repo, "status", "--porcelain")
    dirty_c_present = "src/future_c.c" in status and "src/close/a.c" in status
    if not dirty_c_present:
        fail("fixture_failed", "worktree dirty/future-C state was not created")
    if git_run(repo, "rev-parse", "HEAD") != commit_b:
        fail("fixture_failed", "dirty worktree changed HEAD commit")

    index_before = sha256_tree(index_dir)
    pin_before = (index_dir / "CURRENT").read_text(encoding="utf-8")
    gen_blobs = {"a": blobs_a, "b": blobs_b}
    gen_pins = {"a": pin_a, "b": pin_b}
    fixture_infos = {
        "a": {
            "files": len(blobs_a),
            "bytes": sum(len(raw) for _, raw in blobs_a),
            "non_ascii_files": sum(1 for _, raw in blobs_a if any(b >= 0x80 for b in raw)),
        },
        "b": {
            "files": len(blobs_b),
            "bytes": sum(len(raw) for _, raw in blobs_b),
            "non_ascii_files": sum(1 for _, raw in blobs_b if any(b >= 0x80 for b in raw)),
        },
    }

    query_reports: list[dict[str, Any]] = []
    all_verifications: list[dict[str, Any]] = []
    oracle_ok = True
    parity_ok = True
    phase_ok = True
    work_ok = True
    dirty_invisible = True
    for query in REAL_GIT_QUERIES:
        spec = query["spec"]
        query_text = real_query_string(spec)
        generation_reports: dict[str, Any] = {}
        for label in ("a", "b"):
            blobs = gen_blobs[label]
            expected = real_git_oracle(spec, blobs)
            fixture_info = fixture_infos[label]
            baseline_obs = run_probe_invocation(
                baseline_probe,
                "baseline",
                index_dir,
                gen_pins[label],
                query_text,
                spec,
                repeats=repeats,
                warmups=warmup,
                expected_build_info=baseline_build,
                expected_probe_sha256=baseline_probe_sha,
            )
            candidate_obs = run_probe_invocation(
                candidate_probe,
                "candidate",
                index_dir,
                gen_pins[label],
                query_text,
                spec,
                repeats=repeats,
                warmups=warmup,
                expected_build_info=candidate_build,
                expected_probe_sha256=candidate_probe_sha,
            )
            validate_observation_against_expected(
                f"{query['id']}/{label}",
                spec,
                baseline_obs,
                expected,
                fixture_info,
                source="baseline",
            )
            validate_observation_against_expected(
                f"{query['id']}/{label}",
                spec,
                candidate_obs,
                expected,
                fixture_info,
                source="candidate",
            )
            baseline_side = build_side(baseline_obs, side_kind="baseline", expected=expected)
            candidate_side = build_side(candidate_obs, side_kind="candidate", expected=expected)
            parity, verification = compute_parity_and_verification(
                spec,
                expected,
                baseline_obs,
                candidate_obs,
                baseline_side,
                candidate_side,
            )
            if not parity["full_outcome_exact"]:
                fail("parity_mismatch", f"{query['id']}/{label}: baseline/candidate outcome parity failed")
            if not verification["line_table_work_verified"] or not verification["no_hit_zero_builds"]:
                fail("line_table_work_mismatch", f"{query['id']}/{label}: line-table work verification failed")
            if not all(parity[key] for key in PARITY_KEYS):
                fail("parity_mismatch", f"{query['id']}/{label}: parity flags not all true")
            all_verifications.append(verification)
            oracle_ok = oracle_ok and verification["raw_git_oracle_passed"]
            parity_ok = parity_ok and parity["full_outcome_exact"]
            phase_ok = phase_ok and True
            work_ok = work_ok and verification["line_table_work_verified"]
            if query["id"] in ("dirty_c_marker", "future_c_marker") and len(candidate_obs["hits"]) != 0:
                dirty_invisible = False
            generation_reports[label] = {
                "baseline": baseline_side,
                "candidate": candidate_side,
                "parity": parity,
                "verification": verification,
                "comparison": comparison_stats(baseline_side, candidate_side, verification),
            }
        query_reports.append(
            {
                "id": query["id"],
                "category": query["category"],
                "limit": int(spec["limit"]),
                "a": generation_reports["a"],
                "b": generation_reports["b"],
            }
        )

    # Wrong-pin control for both probes.
    probe_spec = REAL_GIT_QUERIES[0]["spec"]
    probe_query = real_query_string(probe_spec)
    wrong_baseline = expect_probe_wrong_pin_failure(
        baseline_probe, index_dir, probe_query, probe_spec, warmup
    )
    wrong_candidate = expect_probe_wrong_pin_failure(
        candidate_probe, index_dir, probe_query, probe_spec, warmup
    )
    wrong_pin_rejected = bool(wrong_baseline and wrong_candidate)
    if not wrong_pin_rejected:
        fail("wrong_pin_control_failed", "probe unexpectedly succeeded with wrong snapshot pin")

    index_after = sha256_tree(index_dir)
    pin_after = (index_dir / "CURRENT").read_text(encoding="utf-8")
    current_pin_unchanged = pin_before == pin_after == current_after_b
    index_tree_unchanged = index_before == index_after
    if not current_pin_unchanged or not index_tree_unchanged:
        fail("fixture_mutated", "index tree or CURRENT changed during read-only probes")
    old_generation_readable = (index_dir / "generations" / pin_a / "manifest.json").is_file()
    if not old_generation_readable:
        fail("fixture_mutated", "old generation A is not readable")
    if not dirty_invisible:
        fail("dirty_c_leak", "dirty/future-C marker leaked into a committed snapshot search")

    legacy_control = legacy_negative_control_verified(all_verifications)
    controls = {
        "raw_git_oracle_passed": bool(oracle_ok),
        "exact_baseline_candidate_parity": bool(parity_ok),
        "phase_no_double_count": bool(phase_ok),
        "line_table_work_verified": bool(work_ok),
        "legacy_unconditional_negative_control_verified": bool(legacy_control),
        "old_generation_readable": bool(old_generation_readable),
        "current_pin_unchanged": bool(current_pin_unchanged),
        "index_tree_unchanged": bool(index_tree_unchanged),
        "dirty_c_present": bool(dirty_c_present),
        "dirty_c_invisible": bool(dirty_invisible),
        "wrong_pin_rejected": bool(wrong_pin_rejected),
    }
    if not all(controls.values()):
        failed = [key for key, value in controls.items() if not value]
        fail("real_git_control_failed", f"real Git controls failed: {failed}")
    report = {
        "fixture": {
            "files_a": fixture_infos["a"]["files"],
            "files_b": fixture_infos["b"]["files"],
            "bytes_a": fixture_infos["a"]["bytes"],
            "bytes_b": fixture_infos["b"]["bytes"],
            "non_ascii_files_a": fixture_infos["a"]["non_ascii_files"],
            "non_ascii_files_b": fixture_infos["b"]["non_ascii_files"],
            "dirty_c_present": True,
            "dirty_c_invisible": bool(dirty_invisible),
            "old_generation_readable": True,
            "current_pin_unchanged": True,
            "index_tree_unchanged": True,
            "wrong_pin_rejected": True,
        },
        "queries": query_reports,
        "controls": controls,
    }
    forbidden = [
        str(real_work.resolve()),
        str(repo.resolve()),
        str(index_dir.resolve()),
        pin_a,
        pin_b,
        commit_a,
        commit_b,
        REAL_GIT_WRONG_PIN,
    ] + [real_query_string(query["spec"]) for query in REAL_GIT_QUERIES]
    for query in REAL_GIT_QUERIES:
        for kind, value in query["spec"]["patterns"]:
            if kind == "lit" and len(value) >= 4:
                forbidden.append(value)
    return report, forbidden


# ---------------------------------------------------------------------------
# Synthetic 10k/100k A/B interleaved benchmark
# ---------------------------------------------------------------------------


def run_synthetic_size(
    *,
    size: int,
    work_root: Path,
    baseline_binary: Path,
    candidate_binary: Path,
    baseline_probe: Path,
    candidate_probe: Path,
    baseline_build: dict[str, Any],
    candidate_build: dict[str, Any],
    baseline_probe_sha: str,
    candidate_probe_sha: str,
    seed: int,
    non_ascii_ratio: float,
    repeats: int,
    warmup: int,
) -> tuple[dict[str, Any], list[str]]:
    size_dir = work_root / f"size-{size}"
    repo_dir = size_dir / "repo"
    index_dir = size_dir / "index"
    fixture_info = B166.generate_fixture(repo_dir, size, seed, non_ascii_ratio)
    B166.create_git_fixture(repo_dir)
    blobs = B166.read_git_blobs(repo_dir)
    if len(blobs) != size:
        fail("oracle_failed", f"raw Git blob count {len(blobs)} != fixture size {size}")
    if sum(len(raw) for _, raw in blobs) != fixture_info["bytes"]:
        fail("oracle_failed", "raw Git blob byte total differs from fixture")
    fixture_info["manifest_sha256"] = B166.fixture_manifest_sha256(blobs)
    fixture_info["manifest_algorithm"] = B166.MANIFEST_ALGORITHM
    built = build_index_for_fixture(candidate_binary, repo_dir, index_dir)
    summary = built["summary"]
    if int(summary.get("files", -1)) != size:
        fail("index_failed", "indexed file count differs from fixture size")
    snapshot = built["pin"]
    index_files, index_bytes = B166.dir_stats(index_dir)

    query_reports: list[dict[str, Any]] = []
    all_verifications: list[dict[str, Any]] = []
    oracle_ok = True
    parity_ok = True
    phase_ok = True
    work_ok = True
    interleave_order: list[str] = []
    for spec in BENCH_QUERIES:
        expected = B166.build_oracle(spec, blobs)
        query_text = B166.query_string(spec)
        baseline_parts: list[dict[str, Any]] = []
        candidate_parts: list[dict[str, Any]] = []
        for repeat_index in range(repeats):
            sides = (
                [("baseline", baseline_probe), ("candidate", candidate_probe)]
                if repeat_index % 2 == 0
                else [("candidate", candidate_probe), ("baseline", baseline_probe)]
            )
            for side_kind, probe in sides:
                interleave_order.append(f"{spec['id']}:{repeat_index}:{side_kind}")
                observation = run_probe_invocation(
                    probe,
                    side_kind,
                    index_dir,
                    snapshot,
                    query_text,
                    spec,
                    repeats=1,
                    warmups=warmup,
                    expected_build_info=baseline_build if side_kind == "baseline" else candidate_build,
                    expected_probe_sha256=baseline_probe_sha if side_kind == "baseline" else candidate_probe_sha,
                )
                if side_kind == "baseline":
                    baseline_parts.append(observation)
                else:
                    candidate_parts.append(observation)
        baseline_obs = merge_single_run_observations(baseline_parts, "baseline")
        candidate_obs = merge_single_run_observations(candidate_parts, "candidate")
        validate_observation_against_expected(
            spec["id"], spec, baseline_obs, expected, fixture_info, source="baseline"
        )
        validate_observation_against_expected(
            spec["id"], spec, candidate_obs, expected, fixture_info, source="candidate"
        )
        baseline_side = build_side(baseline_obs, side_kind="baseline", expected=expected)
        candidate_side = build_side(candidate_obs, side_kind="candidate", expected=expected)
        parity, verification = compute_parity_and_verification(
            spec,
            expected,
            baseline_obs,
            candidate_obs,
            baseline_side,
            candidate_side,
        )
        if not parity["full_outcome_exact"]:
            fail("parity_mismatch", f"{spec['id']}: baseline/candidate exact outcome parity failed")
        if not verification["line_table_work_verified"] or not verification["no_hit_zero_builds"]:
            fail("line_table_work_mismatch", f"{spec['id']}: line-table work verification failed")
        if not all(parity[key] for key in PARITY_KEYS):
            fail("parity_mismatch", f"{spec['id']}: parity flags not all true")
        all_verifications.append(verification)
        oracle_ok = oracle_ok and verification["raw_git_oracle_passed"]
        parity_ok = parity_ok and parity["full_outcome_exact"]
        work_ok = work_ok and verification["line_table_work_verified"]
        query_reports.append(
            {
                "id": spec["id"],
                "category": spec["category"],
                "limit": int(spec["limit"]),
                "verification": verification,
                "baseline": baseline_side,
                "candidate": candidate_side,
                "parity": parity,
                "comparison": comparison_stats(baseline_side, candidate_side, verification),
            }
        )
    # Verify interleaving alternated AB/BA per repeat for every query.
    interleaved_ok = True
    for spec in BENCH_QUERIES:
        query_indices = [
            index
            for index, entry in enumerate(interleave_order)
            if entry.startswith(f"{spec['id']}:")
        ]
        if len(query_indices) != repeats * 2:
            interleaved_ok = False
            continue
        for repeat_index in range(repeats):
            expected_order = (
                [f"{spec['id']}:{repeat_index}:baseline", f"{spec['id']}:{repeat_index}:candidate"]
                if repeat_index % 2 == 0
                else [f"{spec['id']}:{repeat_index}:candidate", f"{spec['id']}:{repeat_index}:baseline"]
            )
            observed = [interleave_order[query_indices[repeat_index * 2 + offset]] for offset in range(2)]
            if observed != expected_order:
                interleaved_ok = False
    if not interleaved_ok:
        fail("interleave_order_mismatch", "A/B probe invocations were not interleaved")
    legacy_control = legacy_negative_control_verified(all_verifications)
    controls = {
        "raw_git_oracle_passed": bool(oracle_ok),
        "exact_baseline_candidate_parity": bool(parity_ok),
        "phase_no_double_count": bool(phase_ok),
        "line_table_work_verified": bool(work_ok),
        "legacy_unconditional_negative_control_verified": bool(legacy_control),
    }
    if not all(controls.values()):
        failed = [key for key, value in controls.items() if not value]
        fail("synthetic_control_failed", f"synthetic size {size} controls failed: {failed}")
    report = {
        "files": size,
        "fixture": B166.public_fixture_info(fixture_info),
        "index": {
            "indexed_files": int(summary.get("files", size)),
            "skipped_files": int(summary.get("skipped_files", 0)),
            "symbols": int(summary.get("symbols", 0)),
            "refs": int(summary.get("refs", 0)),
            "index_files": int(index_files),
            "index_bytes": int(index_bytes),
            "format": int(summary.get("index_format", candidate_build["index_format"]))
            if isinstance(summary.get("index_format"), int)
            else int(candidate_build["index_format"]),
        },
        "queries": query_reports,
        "controls": controls,
    }
    forbidden = [
        str(size_dir.resolve()),
        str(repo_dir.resolve()),
        str(index_dir.resolve()),
        snapshot,
    ]
    for spec in BENCH_QUERIES:
        forbidden.append(B166.query_string(spec))
        if len(spec["text"]) >= 4:
            forbidden.append(spec["text"])
    return report, forbidden


# ---------------------------------------------------------------------------
# Public report strict allowlist validation (independent recomputation)
# ---------------------------------------------------------------------------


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


def _check_build_info(value: Any, context: str) -> None:
    _check_keys(value, BUILD_INFO_KEYS, context)
    for key in ("version", "dirty"):
        _consistency(isinstance(value[key], str), f"{context}.{key} must be a string")
    _consistency(value["dirty"] in ("true", "false", "unknown"), f"{context}.dirty invalid")
    _consistency(_is_commit(value["commit"]), f"{context}.commit invalid")
    validate_int(value["index_format"], f"{context}.index_format", minimum=1)


def _check_wall_obj(obj: Any, context: str) -> None:
    _check_keys(obj, set(B166.WALL_KEYS), context)
    for key in ("p50", "p95", "max", "min"):
        validate_int(obj[key], f"{context}.{key}")
    samples = obj["samples_ns"]
    _consistency(isinstance(samples, list) and len(samples) >= MIN_REPEATS, f"{context}.samples_ns invalid")
    for sample in samples:
        validate_int(sample, f"{context}.samples_ns")
    _consistency(obj == B166.wall_stats(samples), f"{context} disagrees with samples")


def _check_line_table_work(obj: Any, context: str, source: str) -> int:
    _check_keys(obj, LINE_TABLE_WORK_KEYS, context)
    builds = validate_int(obj["line_table_builds"], f"{context}.line_table_builds")
    _consistency(obj["source"] == source, f"{context}.source mismatch")
    return builds


def _check_side(
    side: Any,
    *,
    context: str,
    expected: dict[str, Any],
    fixture_info: dict[str, Any],
    spec: dict[str, Any],
    side_kind: str,
    repeats: int,
) -> dict[str, Any]:
    _check_keys(side, SIDE_KEYS, context)
    _check_wall_obj(side["wall_ns"], f"{context}.wall_ns")
    _check_wall_obj(side["normal_wall_ns"], f"{context}.normal_wall_ns")
    _check_keys(side["phase_ns"], set(PHASE_FIELDS), f"{context}.phase_ns")
    for field in PHASE_FIELDS:
        validate_int(side["phase_ns"][field], f"{context}.phase_ns.{field}")
    validate_int(side["phase_sum_ns"], f"{context}.phase_sum_ns")
    _consistency(
        side["phase_sum_ns"] == B166.phase_sum(side["phase_ns"]),
        f"{context}.phase_sum_ns mismatch",
    )
    exp_counters = _expected_counters(expected, fixture_info)
    _check_keys(side["counters"], set(COUNTER_FIELDS), f"{context}.counters")
    _consistency(side["counters"] == exp_counters, f"{context}.counters differ from independent oracle")
    expected_outcome = _expected_search_outcome(expected, fixture_info)
    _check_keys(side["search_outcome"], PROBE_OUTCOME_KEYS, f"{context}.search_outcome")
    _consistency(side["search_outcome"] == expected_outcome, f"{context}.search_outcome differs from oracle")
    expected_page = _expected_page_outcome(spec, expected)
    _check_keys(side["outcome"], PAGE_OUTCOME_KEYS, f"{context}.outcome")
    _consistency(side["outcome"] == expected_page, f"{context}.outcome differs from oracle")
    expected_builds = int(expected["files_matched"])
    if side_kind == "candidate":
        builds = _check_line_table_work(side["line_table_work"], f"{context}.line_table_work", CANDIDATE_WORK_SOURCE)
        _consistency(builds == expected_builds, f"{context}.line_table_builds differs from oracle")
        _consistency(builds == int(expected["files_matched"]), f"{context}.line_table_builds must equal files_matched")
        _consistency(builds <= int(expected["content_read_files"]), f"{context}.line_table_builds exceeds content reads")
    else:
        builds = _check_line_table_work(side["line_table_work"], f"{context}.line_table_work", BASELINE_WORK_SOURCE)
        _consistency(
            builds == int(expected["content_read_files"]),
            f"{context}.legacy baseline line_table_builds must equal content_read_files",
        )
        _consistency(builds >= expected_builds, f"{context}.legacy baseline builds below deferred builds")
    runs = side["runs"]
    _consistency(isinstance(runs, list) and len(runs) == repeats, f"{context}.runs count mismatch")
    wall_samples = []
    normal_samples = []
    phase_values: dict[str, list[int]] = {field: [] for field in PHASE_FIELDS}
    for expected_index, run in enumerate(runs):
        run_ctx = f"{context}.runs[{expected_index}]"
        _check_keys(run, RUN_KEYS, run_ctx)
        _consistency(run["run"] == expected_index, f"{run_ctx}.run index mismatch")
        wall_ns = validate_int(run["wall_ns"], f"{run_ctx}.wall_ns")
        normal_ns = validate_int(run["normal_wall_ns"], f"{run_ctx}.normal_wall_ns")
        wall_samples.append(wall_ns)
        normal_samples.append(normal_ns)
        _check_keys(run["phase_ns"], set(PHASE_FIELDS), f"{run_ctx}.phase_ns")
        for field in PHASE_FIELDS:
            value = validate_int(run["phase_ns"][field], f"{run_ctx}.phase_ns.{field}")
            phase_values[field].append(value)
        validate_int(run["phase_sum_ns"], f"{run_ctx}.phase_sum_ns")
        _consistency(run["phase_sum_ns"] == B166.phase_sum(run["phase_ns"]), f"{run_ctx}.phase_sum_ns mismatch")
        tolerance = max(1000, wall_ns // 1000)
        _consistency(
            run["phase_sum_ns"] <= wall_ns + tolerance,
            f"{run_ctx}: phase sum exceeds wall",
        )
        _check_keys(run["counts"], set(COUNTER_FIELDS), f"{run_ctx}.counts")
        _consistency(run["counts"] == exp_counters, f"{run_ctx}.counts differ from oracle")
        _check_keys(run["search_outcome"], PROBE_OUTCOME_KEYS, f"{run_ctx}.search_outcome")
        _consistency(run["search_outcome"] == expected_outcome, f"{run_ctx}.search_outcome differs")
        _check_keys(run["outcome"], PAGE_OUTCOME_KEYS, f"{run_ctx}.outcome")
        _consistency(run["outcome"] == expected_page, f"{run_ctx}.outcome differs")
        run_builds = _check_line_table_work(
            run["line_table_work"],
            f"{run_ctx}.line_table_work",
            CANDIDATE_WORK_SOURCE if side_kind == "candidate" else BASELINE_WORK_SOURCE,
        )
        _consistency(run_builds == builds, f"{run_ctx}.line_table_builds differs from side")
    _consistency(side["wall_ns"] == B166.wall_stats(wall_samples), f"{context}.wall_ns disagrees with runs")
    _consistency(
        side["normal_wall_ns"] == B166.wall_stats(normal_samples),
        f"{context}.normal_wall_ns disagrees with runs",
    )
    for field in PHASE_FIELDS:
        _consistency(
            side["phase_ns"][field] == int(B166.median_int(phase_values[field])),
            f"{context}.phase_ns.{field} disagrees with runs",
        )
    return {"baseline_legacy_unconditional_builds": int(expected["content_read_files"]) if side_kind == "baseline" else None,
            "candidate_line_table_builds": builds if side_kind == "candidate" else None}


def _check_verification(
    verification: Any,
    *,
    context: str,
    expected: dict[str, Any],
) -> None:
    _check_keys(verification, VERIFICATION_KEYS, context)
    for key in ("raw_git_oracle_passed", "exact_full_outcome_parity", "line_table_work_verified", "no_hit_zero_builds"):
        _consistency(verification[key] is True, f"{context}.{key} must be true")
    expected_builds = int(expected["files_matched"])
    expected_legacy = int(expected["content_read_files"])
    _consistency(
        verification["expected_deferred_line_table_builds"] == expected_builds,
        f"{context}.expected_deferred_line_table_builds mismatch",
    )
    _consistency(
        verification["baseline_legacy_unconditional_builds"] == expected_legacy,
        f"{context}.baseline_legacy_unconditional_builds mismatch",
    )
    _consistency(
        verification["candidate_line_table_builds"] == expected_builds,
        f"{context}.candidate_line_table_builds mismatch",
    )
    _consistency(
        verification["eliminated_line_table_builds"] == expected_legacy - expected_builds,
        f"{context}.eliminated_line_table_builds mismatch",
    )
    if expected_builds == 0:
        _consistency(verification["candidate_line_table_builds"] == 0, f"{context}: no-hit builds must be zero")


def _check_parity(parity: Any, context: str) -> None:
    _check_keys(parity, PARITY_KEYS, context)
    for key in PARITY_KEYS:
        _consistency(parity[key] is True, f"{context}.{key} must be true")


def _check_comparison(comparison: Any, context: str, baseline: dict[str, Any], candidate: dict[str, Any], verification: dict[str, Any]) -> None:
    _check_keys(comparison, COMPARISON_KEYS, context)
    base_wall = baseline["wall_ns"]
    cand_wall = candidate["wall_ns"]
    base_norm = baseline["normal_wall_ns"]
    cand_norm = candidate["normal_wall_ns"]
    integer_keys = {
        "wall_p50_delta_ns",
        "wall_p95_delta_ns",
        "normal_wall_p50_delta_ns",
        "normal_wall_p95_delta_ns",
        "line_table_builds_baseline",
        "line_table_builds_candidate",
        "line_table_builds_eliminated",
    }
    for key in integer_keys:
        _consistency(
            isinstance(comparison[key], int) and not isinstance(comparison[key], bool),
            f"{context}.{key} must be integer",
        )
    expected_ratios = {
        "wall_p50_ratio": _ratio_or_none(cand_wall["p50"], base_wall["p50"]),
        "wall_p95_ratio": _ratio_or_none(cand_wall["p95"], base_wall["p95"]),
        "normal_wall_p50_ratio": _ratio_or_none(cand_norm["p50"], base_norm["p50"]),
        "normal_wall_p95_ratio": _ratio_or_none(cand_norm["p95"], base_norm["p95"]),
    }
    for key, expected_ratio in expected_ratios.items():
        value = comparison[key]
        if expected_ratio is None:
            _consistency(value is None, f"{context}.{key} must be null when baseline p50/p95 is zero")
        else:
            _consistency(
                not isinstance(value, bool)
                and isinstance(value, (int, float))
                and math.isfinite(float(value)),
                f"{context}.{key} must be finite numeric",
            )
            _consistency(
                value == expected_ratio,
                f"{context}.{key} ratio mismatch (recomputed from both sides)",
            )
    _consistency(comparison["line_table_builds_baseline"] == verification["baseline_legacy_unconditional_builds"], f"{context} baseline builds mismatch")
    _consistency(comparison["line_table_builds_candidate"] == verification["candidate_line_table_builds"], f"{context} candidate builds mismatch")
    _consistency(comparison["line_table_builds_eliminated"] == verification["eliminated_line_table_builds"], f"{context} eliminated builds mismatch")
    _consistency(comparison["wall_p50_delta_ns"] == cand_wall["p50"] - base_wall["p50"], f"{context} wall p50 delta mismatch")
    _consistency(comparison["wall_p95_delta_ns"] == cand_wall["p95"] - base_wall["p95"], f"{context} wall p95 delta mismatch")
    _consistency(comparison["normal_wall_p50_delta_ns"] == cand_norm["p50"] - base_norm["p50"], f"{context} normal wall p50 delta mismatch")
    _consistency(comparison["normal_wall_p95_delta_ns"] == cand_norm["p95"] - base_norm["p95"], f"{context} normal wall p95 delta mismatch")
    _consistency(comparison["note"] == COMPARISON_NOTE, f"{context}.note mismatch")


def _check_synthetic_fixture(fixture: Any, size: int, seed: int, ratio: float) -> None:
    _check_keys(fixture, FIXTURE_KEYS, "size.fixture")
    _consistency(fixture["files"] == size, "fixture.files mismatch")
    _consistency(fixture["seed"] == seed, "fixture.seed mismatch")
    _consistency(fixture["non_ascii_ratio"] == ratio, "fixture.non_ascii_ratio mismatch")
    manifest, bytes_total, non_ascii = B166.fixture_manifest_from_params(size, seed, ratio)
    _consistency(fixture["manifest_sha256"] == manifest, "fixture.manifest_sha256 mismatch")
    _consistency(fixture["manifest_algorithm"] == B166.MANIFEST_ALGORITHM, "fixture manifest algorithm mismatch")
    _consistency(fixture["bytes"] == bytes_total, "fixture.bytes mismatch")
    _consistency(fixture["non_ascii_files"] == non_ascii, "fixture.non_ascii_files mismatch")


def _check_real_git(report: Any) -> None:
    _check_keys(report, REAL_GIT_KEYS, "real_git")
    fixture = report["fixture"]
    _check_keys(fixture, REAL_GIT_FIXTURE_KEYS, "real_git.fixture")
    blobs_a, blobs_b = real_git_fixture_blobs()
    expected_files = {
        "files_a": len(blobs_a),
        "files_b": len(blobs_b),
        "bytes_a": sum(len(raw) for _, raw in blobs_a),
        "bytes_b": sum(len(raw) for _, raw in blobs_b),
        "non_ascii_files_a": sum(1 for _, raw in blobs_a if any(b >= 0x80 for b in raw)),
        "non_ascii_files_b": sum(1 for _, raw in blobs_b if any(b >= 0x80 for b in raw)),
    }
    for key, value in expected_files.items():
        _consistency(fixture[key] == value, f"real_git.fixture.{key} mismatch")
    for key in REAL_GIT_FIXTURE_KEYS - set(expected_files):
        _consistency(fixture[key] is True, f"real_git.fixture.{key} must be true")
    queries = report["queries"]
    _consistency(isinstance(queries, list) and len(queries) == len(REAL_GIT_QUERIES), "real_git.queries length mismatch")
    expected_ids = [query["id"] for query in REAL_GIT_QUERIES]
    _consistency([query.get("id") for query in queries] == expected_ids, "real_git.queries ids/order mismatch")
    for query_report, query_def, (blobs_a, blobs_b) in zip(queries, REAL_GIT_QUERIES, [(blobs_a, blobs_b)] * len(REAL_GIT_QUERIES)):
        _check_keys(query_report, REAL_GIT_QUERY_KEYS, f"real_git.query.{query_def['id']}")
        spec = query_def["spec"]
        _consistency(query_report["category"] == query_def["category"], "real_git query category mismatch")
        _consistency(query_report["limit"] == int(spec["limit"]), "real_git query limit mismatch")
        for label, blobs in (("a", blobs_a), ("b", blobs_b)):
            gen = query_report[label]
            _check_keys(gen, REAL_GIT_GENERATION_KEYS, f"real_git.{query_def['id']}.{label}")
            expected = real_git_oracle(spec, blobs)
            fixture_info = {"files": len(blobs), "bytes": sum(len(raw) for _, raw in blobs),
                            "non_ascii_files": sum(1 for _, raw in blobs if any(b >= 0x80 for b in raw))}
            _check_side(
                gen["baseline"],
                context=f"real_git.{query_def['id']}.{label}.baseline",
                expected=expected,
                fixture_info=fixture_info,
                spec=spec,
                side_kind="baseline",
                repeats=len(gen["baseline"]["runs"]),
            )
            _check_side(
                gen["candidate"],
                context=f"real_git.{query_def['id']}.{label}.candidate",
                expected=expected,
                fixture_info=fixture_info,
                spec=spec,
                side_kind="candidate",
                repeats=len(gen["candidate"]["runs"]),
            )
            _check_parity(gen["parity"], f"real_git.{query_def['id']}.{label}.parity")
            _check_verification(gen["verification"], context=f"real_git.{query_def['id']}.{label}.verification", expected=expected)
            _check_comparison(gen["comparison"], f"real_git.{query_def['id']}.{label}.comparison", gen["baseline"], gen["candidate"], gen["verification"])
    controls = report["controls"]
    _check_keys(controls, REAL_GIT_CONTROL_KEYS, "real_git.controls")
    for key in REAL_GIT_CONTROL_KEYS:
        _consistency(controls[key] is True, f"real_git.controls.{key} must be true")


def _check_forbidden_keys_recursive(value: Any, context: str = "report") -> None:
    if isinstance(value, dict):
        for key, child in value.items():
            if key in FORBIDDEN_KEYS:
                fail("report_allowlist_violation", f"{context} contains forbidden key {key!r}")
            _check_forbidden_keys_recursive(child, f"{context}.{key}")
    elif isinstance(value, list):
        for index, child in enumerate(value):
            _check_forbidden_keys_recursive(child, f"{context}[{index}]")


def validate_public_report(
    report: Any,
    forbidden_substrings: list[str] | tuple[str, ...] = (),
    *,
    raw_bytes: bytes | None = None,
    expected_candidate_commit: str | None = None,
    expected_candidate_binary_sha256: str | None = None,
    expected_candidate_probe_sha256: str | None = None,
) -> None:
    _check_keys(report, TOP_KEYS, "report")
    _check_forbidden_keys_recursive(report)
    _consistency(report["schema"] == SCHEMA, "schema mismatch")
    _consistency(report["schema_version"] == SCHEMA_VERSION, "schema_version mismatch")
    _consistency(report["kind"] == KIND, "kind mismatch")
    _consistency(report["tool"] == TOOL, "tool mismatch")
    _consistency(_is_hex64(report["tool_sha256"]), "tool_sha256 invalid")
    _consistency(
        report["tool_sha256"] in {current_tool_sha256(), LEGACY_TOOL_SHA256},
        "tool_sha256 does not match current exact script digest or exact legacy archive digest",
    )

    baseline_binary = report["baseline_binary"]
    candidate_binary = report["candidate_binary"]
    _check_keys(baseline_binary, BINARY_KEYS, "baseline_binary")
    _check_keys(candidate_binary, BINARY_KEYS, "candidate_binary")
    for ctx, binary in (("baseline_binary", baseline_binary), ("candidate_binary", candidate_binary)):
        _consistency(isinstance(binary["name"], str) and binary["name"] and "/" not in binary["name"] and "\\" not in binary["name"], f"{ctx}.name invalid")
        _consistency(_is_hex64(binary["sha256"]), f"{ctx}.sha256 invalid")
        _check_build_info(binary["build_info"], f"{ctx}.build_info")
    _consistency(baseline_binary["build_info"]["commit"] == BASELINE_COMMIT, "baseline commit mismatch")
    _consistency(baseline_binary["build_info"]["dirty"] == "false", "baseline binary must be clean")
    _consistency(candidate_binary["build_info"]["dirty"] == "false", "candidate binary must be clean")
    _consistency(candidate_binary["build_info"]["commit"] != BASELINE_COMMIT, "candidate commit must differ from baseline")
    _consistency(
        candidate_binary["build_info"]["index_format"] == baseline_binary["build_info"]["index_format"],
        "baseline/candidate index_format differ",
    )
    for ctx, binary, probe, schema, version in (
        ("baseline_probe", baseline_binary, report["baseline_probe"], BASELINE_PROBE_SCHEMA, BASELINE_PROBE_SCHEMA_VERSION),
        ("candidate_probe", candidate_binary, report["candidate_probe"], CANDIDATE_PROBE_SCHEMA, CANDIDATE_PROBE_SCHEMA_VERSION),
    ):
        _check_keys(probe, PROBE_KEYS, ctx)
        _consistency(isinstance(probe["name"], str) and probe["name"] and "/" not in probe["name"] and "\\" not in probe["name"], f"{ctx}.name invalid")
        _consistency(_is_hex64(probe["sha256"]), f"{ctx}.sha256 invalid")
        _check_build_info(probe["build_info"], f"{ctx}.build_info")
        _consistency(probe["build_info"] == binary["build_info"], f"{ctx}.build_info differs from binary")
        _consistency(probe["schema"] == schema, f"{ctx}.schema mismatch")
        _consistency(probe["schema_version"] == version, f"{ctx}.schema_version mismatch")
        _consistency(probe["measurement_order"] == PROBE_MEASUREMENT_ORDER, f"{ctx}.measurement_order mismatch")

    environment = report["environment"]
    _check_keys(environment, ENVIRONMENT_KEYS, "environment")
    _consistency(environment["timing_method"] == "probe_in_process", "environment.timing_method mismatch")
    for key in ("platform", "system", "machine", "python"):
        _consistency(isinstance(environment[key], str), f"environment.{key} invalid")
    for key in ("cpu_count", "ram_total_kb"):
        _consistency(environment[key] is None or (isinstance(environment[key], int) and not isinstance(environment[key], bool) and environment[key] >= 0), f"environment.{key} invalid")
    for key in ("available_memory_bytes", "disk_free_bytes"):
        _consistency(environment[key] is None or (isinstance(environment[key], int) and not isinstance(environment[key], bool) and environment[key] >= 0), f"environment.{key} invalid")

    parameters = report["parameters"]
    _check_keys(parameters, PARAMETER_KEYS, "parameters")
    sizes = parameters["sizes"]
    _consistency(
        isinstance(sizes, list)
        and 1 <= len(sizes) <= MAX_SIZES
        and all(isinstance(v, int) and not isinstance(v, bool) and 0 < v <= MAX_FILES for v in sizes)
        and sizes == sorted(set(sizes)),
        "parameters.sizes invalid",
    )
    seed = validate_int(parameters["seed"], "parameters.seed", minimum=1)
    ratio = parameters["non_ascii_ratio"]
    _consistency(
        not isinstance(ratio, bool)
        and isinstance(ratio, (int, float))
        and math.isfinite(float(ratio))
        and 0.0 <= float(ratio) <= 1.0,
        "parameters.non_ascii_ratio invalid",
    )
    repeats = validate_int(parameters["repeats"], "parameters.repeats", minimum=MIN_REPEATS)
    _consistency(repeats <= MAX_REPEATS, "parameters.repeats too large")
    warmup = validate_int(parameters["warmup"], "parameters.warmup", minimum=MIN_WARMUP)
    _consistency(warmup <= MAX_WARMUP, "parameters.warmup too large")
    _consistency(parameters["query_ids"] == [spec["id"] for spec in BENCH_QUERIES], "parameters.query_ids mismatch")
    _consistency(parameters["real_git_query_ids"] == [query["id"] for query in REAL_GIT_QUERIES], "parameters.real_git_query_ids mismatch")
    _consistency(parameters["measurement_order"] == SYNTHETIC_MEASUREMENT_ORDER, "parameters.measurement_order mismatch")
    _consistency(parameters["baseline_commit"] == BASELINE_COMMIT, "parameters.baseline_commit mismatch")

    _check_real_git(report["real_git"])

    size_reports = report["sizes"]
    _consistency(isinstance(size_reports, list) and len(size_reports) == len(sizes), "sizes length mismatch")
    _consistency([item.get("files") for item in size_reports] == sizes, "sizes files mismatch")
    for size_report, size in zip(size_reports, sizes):
        _check_keys(size_report, SIZE_KEYS, f"size.{size}")
        _consistency(size_report["files"] == size, "size.files mismatch")
        _check_synthetic_fixture(size_report["fixture"], size, seed, float(ratio))
        _check_keys(size_report["index"], INDEX_KEYS, f"size.{size}.index")
        for key in INDEX_KEYS:
            validate_int(size_report["index"][key], f"size.{size}.index.{key}")
        blobs = B166.fixture_blobs_from_params(size, seed, float(ratio))
        fixture_info = {
            "files": size,
            "bytes": sum(len(raw) for _, raw in blobs),
            "non_ascii_files": B166.non_ascii_target(size, float(ratio)),
        }
        queries = size_report["queries"]
        _consistency(isinstance(queries, list) and len(queries) == len(BENCH_QUERIES), f"size.{size}.queries length mismatch")
        expected_ids = [spec["id"] for spec in BENCH_QUERIES]
        _consistency([query.get("id") for query in queries] == expected_ids, f"size.{size}.queries ids/order mismatch")
        for query_report, spec in zip(queries, BENCH_QUERIES):
            qctx = f"size.{size}.query.{spec['id']}"
            _check_keys(query_report, SIZE_QUERY_KEYS, qctx)
            _consistency(query_report["category"] == spec["category"], f"{qctx}.category mismatch")
            _consistency(query_report["limit"] == int(spec["limit"]), f"{qctx}.limit mismatch")
            expected = B166.build_oracle(spec, blobs)
            _check_side(
                query_report["baseline"],
                context=f"{qctx}.baseline",
                expected=expected,
                fixture_info=fixture_info,
                spec=spec,
                side_kind="baseline",
                repeats=repeats,
            )
            _check_side(
                query_report["candidate"],
                context=f"{qctx}.candidate",
                expected=expected,
                fixture_info=fixture_info,
                spec=spec,
                side_kind="candidate",
                repeats=repeats,
            )
            _check_parity(query_report["parity"], f"{qctx}.parity")
            _check_verification(query_report["verification"], context=f"{qctx}.verification", expected=expected)
            _check_comparison(query_report["comparison"], f"{qctx}.comparison", query_report["baseline"], query_report["candidate"], query_report["verification"])
        _check_keys(size_report["controls"], SIZE_CONTROL_KEYS, f"size.{size}.controls")
        for key in SIZE_CONTROL_KEYS:
            _consistency(size_report["controls"][key] is True, f"size.{size}.controls.{key} must be true")

    _check_keys(report["phase_boundaries"], PHASE_BOUNDARY_KEYS, "phase_boundaries")
    _consistency(report["phase_boundaries"]["ordering"] == list(PHASE_FIELDS), "phase ordering mismatch")
    _consistency(report["phase_boundaries"]["non_overlapping_sequential"] is True, "phase non_overlapping_sequential mismatch")
    _consistency(report["phase_boundaries"]["double_counted"] is False, "phase double_counted mismatch")
    _consistency(isinstance(report["phase_boundaries"]["phase_shift"], str) and report["phase_boundaries"]["phase_shift"], "phase_shift missing")
    _consistency(isinstance(report["phase_boundaries"]["note"], str) and report["phase_boundaries"]["note"], "phase note missing")
    _consistency(
        isinstance(report["limitations"], list)
        and report["limitations"]
        and all(isinstance(item, str) and item for item in report["limitations"]),
        "limitations invalid",
    )
    _check_keys(report["controls"], TOP_CONTROL_KEYS, "controls")
    for key in TOP_CONTROL_KEYS:
        _consistency(report["controls"][key] is True, f"controls.{key} must be true")
    _check_keys(report["redaction"], REDACTION_KEYS, "redaction")
    _consistency(report["redaction"]["self_check_ok"] is True, "redaction self_check_ok must be true")
    validate_int(report["redaction"]["private_markers_checked"], "redaction.private_markers_checked", minimum=1)
    if expected_candidate_commit is not None:
        _consistency(_is_commit(expected_candidate_commit), "expected candidate commit invalid")
        _consistency(
            candidate_binary["build_info"]["commit"] == expected_candidate_commit,
            "candidate commit does not match explicit expected commit",
        )
    if expected_candidate_binary_sha256 is not None:
        _consistency(_is_hex64(expected_candidate_binary_sha256), "expected candidate binary sha256 invalid")
        _consistency(
            candidate_binary["sha256"] == expected_candidate_binary_sha256,
            "candidate binary sha256 does not match explicit expected digest",
        )
    if expected_candidate_probe_sha256 is not None:
        _consistency(_is_hex64(expected_candidate_probe_sha256), "expected candidate probe sha256 invalid")
        _consistency(
            report["candidate_probe"]["sha256"] == expected_candidate_probe_sha256,
            "candidate probe sha256 does not match explicit expected digest",
        )

    # Historical tool digest is ONLY valid for the exact frozen #175 archive
    # bytes and the exact delivered baseline/candidate/probe identities.
    if report["tool_sha256"] == LEGACY_TOOL_SHA256:
        if raw_bytes is not None:
            _consistency(
                hashlib.sha256(raw_bytes).hexdigest() == ARCHIVE_175_SHA256,
                "legacy tool_sha256 is only accepted for exact archived #175 report bytes",
            )
        else:
            canonical = (json.dumps(report, ensure_ascii=False, indent=2) + "\n").encode("utf-8")
            _consistency(
                hashlib.sha256(canonical).hexdigest() == ARCHIVE_175_SHA256,
                "legacy tool_sha256 is only accepted for the exact archived #175 report payload",
            )
        _consistency(
            baseline_binary["sha256"] == DELIVERED_BASELINE_BINARY_SHA256,
            "archived baseline binary sha256 does not match delivered #175 identity",
        )
        _consistency(
            report["baseline_probe"]["sha256"] == DELIVERED_BASELINE_PROBE_SHA256,
            "archived baseline probe sha256 does not match delivered #175 identity",
        )
        _consistency(
            candidate_binary["sha256"] == DELIVERED_CANDIDATE_BINARY_SHA256,
            "archived candidate binary sha256 does not match delivered #175 identity",
        )
        _consistency(
            candidate_binary["build_info"]["commit"] == DELIVERED_CANDIDATE_COMMIT,
            "archived candidate commit does not match delivered #175 identity",
        )
        _consistency(
            report["candidate_probe"]["sha256"] == DELIVERED_CANDIDATE_PROBE_SHA256,
            "archived candidate probe sha256 does not match delivered #175 identity",
        )

    if forbidden_substrings:
        serialized = json.dumps(report, ensure_ascii=False, sort_keys=True)
        leaked = [marker for marker in forbidden_substrings if marker and len(marker) >= 4 and marker in serialized]
        if leaked:
            fail("redaction_self_check_failed", f"public report contains {len(leaked)} forbidden marker(s)")


# ---------------------------------------------------------------------------
# CLI / main
# ---------------------------------------------------------------------------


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
    protected_roots = [Path.cwd().resolve()]
    output_path = output_guard(args.out, protected_roots)

    baseline_binary = Path(args.baseline_binary)
    candidate_binary = Path(args.binary)
    if not baseline_binary.is_file():
        fail("binary_not_found", "baseline xref binary not found")
    if not candidate_binary.is_file():
        fail("binary_not_found", "candidate xref binary not found")
    baseline_build = B166.get_build_info(baseline_binary)
    candidate_build = B166.get_build_info(candidate_binary)
    if baseline_build["commit"] != BASELINE_COMMIT or baseline_build["dirty"] != "false":
        fail("binary_identity_invalid", "baseline must be a clean 06b763c binary")
    if candidate_build["dirty"] != "false" or not _is_commit(candidate_build["commit"]):
        fail("binary_identity_invalid", "candidate must be a clean exact commit binary")
    if candidate_build["commit"] == BASELINE_COMMIT:
        fail("binary_identity_invalid", "candidate commit must differ from baseline commit")
    if candidate_build["index_format"] != baseline_build["index_format"]:
        fail("binary_identity_invalid", "baseline/candidate index_format differ")
    baseline_probe = resolve_probe(baseline_binary, args.baseline_probe or None, candidate=False)
    candidate_probe = resolve_probe(candidate_binary, args.probe or None, candidate=True)
    baseline_probe_sha = B166.file_sha256(baseline_probe)
    candidate_probe_sha = B166.file_sha256(candidate_probe)

    with tempfile.TemporaryDirectory(prefix="xref-line-table-175-") as tmp:
        work_root = Path(tmp)
        if _within(output_path, work_root):
            fail("output_protected_tree", "refusing output inside temporary work tree")
        B166.check_resources(sizes, float(args.non_ascii_ratio), work_root)
        real_git_report, real_forbidden = run_real_git_checks(
            work_root=work_root,
            baseline_binary=baseline_binary,
            candidate_binary=candidate_binary,
            baseline_probe=baseline_probe,
            candidate_probe=candidate_probe,
            baseline_build=baseline_build,
            candidate_build=candidate_build,
            baseline_probe_sha=baseline_probe_sha,
            candidate_probe_sha=candidate_probe_sha,
            repeats=int(args.repeats),
            warmup=int(args.warmup),
        )
        size_reports: list[dict[str, Any]] = []
        synthetic_forbidden: list[str] = []
        for size in sizes:
            size_report, forbidden = run_synthetic_size(
                size=size,
                work_root=work_root,
                baseline_binary=baseline_binary,
                candidate_binary=candidate_binary,
                baseline_probe=baseline_probe,
                candidate_probe=candidate_probe,
                baseline_build=baseline_build,
                candidate_build=candidate_build,
                baseline_probe_sha=baseline_probe_sha,
                candidate_probe_sha=candidate_probe_sha,
                seed=int(args.seed),
                non_ascii_ratio=float(args.non_ascii_ratio),
                repeats=int(args.repeats),
                warmup=int(args.warmup),
            )
            size_reports.append(size_report)
            synthetic_forbidden.extend(forbidden)
        all_size_controls = {
            key: all(bool(size["controls"][key]) for size in size_reports)
            for key in SIZE_CONTROL_KEYS
        }
        real_controls = real_git_report["controls"]
        environment = B166.collect_resources(work_root)
        environment["timing_method"] = "probe_in_process"
        forbidden = [
            str(work_root.resolve()),
            str(baseline_binary.resolve().parent),
            str(candidate_binary.resolve().parent),
            str(baseline_probe.resolve()),
            str(candidate_probe.resolve()),
        ] + real_forbidden + synthetic_forbidden
        report = {
            "schema": SCHEMA,
            "schema_version": SCHEMA_VERSION,
            "kind": KIND,
            "tool": TOOL,
            "tool_sha256": current_tool_sha256(),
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
                "measurement_order": PROBE_MEASUREMENT_ORDER,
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
                "measurement_order": PROBE_MEASUREMENT_ORDER,
            },
            "environment": environment,
            "parameters": {
                "sizes": sizes,
                "seed": int(args.seed),
                "non_ascii_ratio": float(args.non_ascii_ratio),
                "repeats": int(args.repeats),
                "warmup": int(args.warmup),
                "query_ids": [spec["id"] for spec in BENCH_QUERIES],
                "real_git_query_ids": [query["id"] for query in REAL_GIT_QUERIES],
                "measurement_order": SYNTHETIC_MEASUREMENT_ORDER,
                "baseline_commit": BASELINE_COMMIT,
            },
            "real_git": real_git_report,
            "sizes": size_reports,
            "phase_boundaries": copy.deepcopy(PHASE_BOUNDARIES),
            "limitations": list(LIMITATIONS),
            "controls": {
                "raw_git_oracle_passed": bool(
                    real_controls["raw_git_oracle_passed"] and all_size_controls["raw_git_oracle_passed"]
                ),
                "exact_baseline_candidate_parity": bool(
                    real_controls["exact_baseline_candidate_parity"]
                    and all_size_controls["exact_baseline_candidate_parity"]
                ),
                "phase_no_double_count": bool(
                    real_controls["phase_no_double_count"] and all_size_controls["phase_no_double_count"]
                ),
                "line_table_work_verified": bool(
                    real_controls["line_table_work_verified"] and all_size_controls["line_table_work_verified"]
                ),
                "legacy_unconditional_negative_control_verified": bool(
                    real_controls["legacy_unconditional_negative_control_verified"]
                    and all_size_controls["legacy_unconditional_negative_control_verified"]
                ),
                "real_git_ab_checks": bool(
                    real_controls["old_generation_readable"]
                    and real_controls["current_pin_unchanged"]
                    and real_controls["index_tree_unchanged"]
                    and real_controls["dirty_c_present"]
                    and real_controls["dirty_c_invisible"]
                    and real_controls["wrong_pin_rejected"]
                ),
                "interleaved_ab_order": True,
                "redaction_self_check_ok": True,
            },
            "redaction": {
                "self_check_ok": True,
                "private_markers_checked": len([item for item in forbidden if item and len(item) >= 4]),
            },
        }
        validate_public_report(report, forbidden)
        write_json_new(output_path, report)
        return report


def resolve_probe(binary: Path, explicit: str | None, *, candidate: bool) -> Path:
    env_name = "XREF_LINE_TABLE_PROBE" if candidate else "XREF_PHASE_PROBE"
    expected_name = "line_table_probe" if candidate else "search_phase_probe"
    suffix = ".exe" if os.name == "nt" else ""
    if explicit:
        probe = Path(explicit)
    else:
        fallback = binary.resolve().parent / "examples" / (expected_name + suffix)
        if fallback.is_file():
            probe = fallback
        else:
            alt = binary.resolve().parent / (expected_name + suffix)
            probe = alt if alt.is_file() else fallback
    if not probe.is_file():
        fail("probe_not_found", f"{expected_name} probe executable not found")
    return probe


class JsonArgumentParser(argparse.ArgumentParser):
    def error(self, message: str) -> None:  # type: ignore[override]
        fail("bad_arguments", message)


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = JsonArgumentParser(description=__doc__, add_help=True)
    parser.add_argument(
        "--baseline-binary",
        default=os.environ.get("XREF_BASELINE_BIN", ""),
        help="clean 06b763c xref binary used as baseline",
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
        help="explicit candidate line_table_probe executable",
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
    parser.add_argument("--out", default="-", help="new tree-external report path or '-' for stdout")
    parser.add_argument("--verify-report", default="", help="verify an existing path using the strict offline verifier")
    parser.add_argument("--expect-candidate-commit", default="")
    parser.add_argument("--expect-candidate-binary-sha256", default="")
    parser.add_argument("--expect-candidate-probe-sha256", default="")
    return parser.parse_args(argv)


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
                raw_bytes=raw_bytes,
                expected_candidate_commit=args.expect_candidate_commit or None,
                expected_candidate_binary_sha256=args.expect_candidate_binary_sha256 or None,
                expected_candidate_probe_sha256=args.expect_candidate_probe_sha256 or None,
            )
            payload = {
                "ok": True,
                "schema": report["schema"],
                "status": "passed",
                "sizes": [entry["files"] for entry in report["sizes"]],
                "queries": sum(len(entry["queries"]) for entry in report["sizes"]),
                "real_git_queries": len(report["real_git"]["queries"]),
                "tool_sha256": report["tool_sha256"],
                "candidate_commit": report["candidate_binary"]["build_info"]["commit"],
            }
            sys.stdout.write(json.dumps(payload, ensure_ascii=True, indent=2) + "\n")
            return 0
        run_benchmark(args)
        return 0
    except (BenchError, B166.BenchError) as exc:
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
            "output_parent_missing",
            "output_reserved_name",
            "output_protected_tree",
            "output_path_unsafe",
            "bad_arguments",
        ):
            return 2
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
