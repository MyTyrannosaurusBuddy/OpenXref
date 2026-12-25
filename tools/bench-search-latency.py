#!/usr/bin/env python3
"""Public reproducible full-text search single-query latency attribution (#166).

This is an opt-in environment diagnostic harness. It builds a deterministic
public synthetic Git fixture with a fixed seed and controllable ASCII/non-ASCII
ratio (including Kelvin U+212A), indexes it with a clean `xref index` run, runs
a frozen small query set with >=3 measured repeats after warmup, gathers the
in-process opt-in phase breakdown through `search_phase_probe` when available,
and validates every observed hit/order/coordinate/completeness/counter against
an independent raw Git blob oracle.

It does not modify production search/HTTP/index semantics or budgets, does not
read private corpora or #164 artifacts, and never overwrites an output file.
The public JSON report is strict allowlisted; it contains no private paths,
revisions or queries. It is an environment diagnostic, not an SLO and cannot
explain #164, private corpora or AOSP behavior.
"""

from __future__ import annotations

import argparse
import copy
import ctypes
import hashlib
import json
import math
import os
import platform
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

TOOL = "tools/bench-search-latency.py"
SCHEMA = "openxref-search-latency-attribution-v2"
SCHEMA_VERSION = 2
PROBE_SCHEMA = "openxref-search-phase-probe-v2"
PROBE_SCHEMA_VERSION = 2
MEASUREMENT_ORDER = "normal_then_instrumented"
CLI_MEASUREMENT_ORDER = "cli_process_wall_only"
MANIFEST_ALGORITHM = (
    "sha256 over sorted paths of: path_utf8 + NUL + size_decimal + NUL + "
    "sha256(raw_bytes).digest() + LF"
)
DEFAULT_SEED = 166166
DEFAULT_NON_ASCII_RATIO = 0.25
DEFAULT_SIZES = (10000, 100000)
DEFAULT_REPEATS = 5
DEFAULT_WARMUP = 1
MIN_REPEATS = 3
MAX_REPEATS = 50
MIN_WARMUP = 1
MAX_WARMUP = 10
MAX_FILES = 200000
PER_FILE_MATCH_CAP = 500
MAX_SIZES = 4
EST_BYTES_PER_FILE = 512
EST_MEMORY_PER_FILE = 2048
MIN_FREE_DISK_BYTES = 64 * 1024 * 1024
MIN_FREE_MEMORY_BYTES = 64 * 1024 * 1024
KELVIN_SIGN = "\u212a"

COMMON_MARKER = "COMMON166TOKEN"
UNIQUE_MARKER = "ZQX166UNIQUEMARKER"
LITERAL_DOT_MARKER = "LIT166A.B"
LITERAL_AXB_MARKER = "LIT166AXB"
SHORT_MARKER = "Q7"
DENSE_MARKER = "CAPDENSE166"
KELVIN_MARKER = "\u212a" + "elvin166marker"

PHASE_FIELDS = (
    "regex_compile_ns",
    "candidate_trigram_eval_ns",
    "non_ascii_superset_ns",
    "candidate_order_ns",
    "candidate_filter_ns",
    "content_read_ns",
    "verify_match_ns",
    "hit_collect_ns",
    "final_sort_ns",
)

COUNTER_FIELDS = (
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

# Frozen small query set. `text` is a literal substring pattern (the oracle
# uses the literal itself, escaping regex metacharacters, matching the search
# parser). Query strings in the report are represented only by stable id and
# category, never by raw text.
FROZEN_QUERIES: list[dict[str, Any]] = [
    {
        "id": "unique_case_insensitive",
        "category": "unique_hit_case_insensitive",
        "text": "zqx166uniquemarker",
        "case_sensitive": False,
        "path_regex": None,
        "limit": 20,
    },
    {
        "id": "unique_case_sensitive",
        "category": "unique_hit_case_sensitive",
        "text": UNIQUE_MARKER,
        "case_sensitive": True,
        "path_regex": None,
        "limit": 20,
    },
    {
        "id": "case_sensitive_no_hit",
        "category": "case_sensitive_no_hit",
        "text": "zqx166uniquemarker",
        "case_sensitive": True,
        "path_regex": None,
        "limit": 20,
    },
    {
        "id": "absent_no_hit",
        "category": "absent_no_hit",
        "text": "no_such_166token",
        "case_sensitive": False,
        "path_regex": None,
        "limit": 20,
    },
    {
        "id": "short_full_scan",
        "category": "short_full_scan",
        "text": "q7",
        "case_sensitive": False,
        "path_regex": None,
        "limit": 20,
    },
    {
        "id": "high_frequency_limit",
        "category": "high_frequency_limited",
        "text": "common166token",
        "case_sensitive": False,
        "path_regex": None,
        "limit": 20,
    },
    {
        "id": "per_file_cap",
        "category": "per_file_cap_partial",
        "text": "capdense166",
        "case_sensitive": False,
        "path_regex": None,
        # The CLI JSON route caps limit at 200; the fixture still has >500
        # matches in one file, so this query exercises per-file cap + partial
        # paging in both probe and CLI-fallback modes.
        "limit": 200,
    },
    {
        "id": "path_filter",
        "category": "optional_path_filter",
        "text": "common166token",
        "case_sensitive": False,
        "path_regex": "^src/alpha/",
        "limit": 7,
    },
    {
        "id": "unicode_kelvin_positive",
        "category": "unicode_casefold_kelvin_positive",
        "text": "kelvin166marker",
        "case_sensitive": False,
        "path_regex": None,
        "limit": 20,
    },
    {
        "id": "unicode_kelvin_case_sensitive_no_hit",
        "category": "unicode_casefold_kelvin_case_sensitive_no_hit",
        "text": "kelvin166marker",
        "case_sensitive": True,
        "path_regex": None,
        "limit": 20,
    },
    {
        "id": "literal_dot_negative_control",
        "category": "literal_dot_specificity_control",
        "text": "lit166a.b",
        "case_sensitive": False,
        "path_regex": None,
        "limit": 20,
    },
]

LIMITATIONS = [
    "Environment diagnostic only; not a latency SLO, production guarantee, or capacity plan.",
    "Public synthetic fixture with fixed seed; cannot explain or attribute the #164 musl aggregate, private corpora, or AOSP/Android17 production behavior.",
    "Warm in-process observations on one host; no cache drop, no concurrency, and phase breakdown depends on the opt-in probe example being available. Normal-vs-instrumented same-library wall observations are descriptive observer-overhead evidence only, never a pass threshold.",
    "Phase timers are sequential non-overlapping elapsed buckets around existing search work; the sum may be below outer wall time due to untimed checkpoints/observer overhead and is checked not to exceed wall time (never double-counted).",
    "content_read_bytes is logical captured content-pack bytes read (mmap), not filesystem/disk I/O bytes; on the readable public fixture content_read_files equals scanned_files and content_read_bytes equals the exact sum of scanned file byte sizes.",
    "CLI fallback wall time includes per-invocation process startup and snapshot load; it has no in-process phase/counter breakdown or normal-path paired timing and is not comparable to in-process probe phase breakdown.",
    "Public report allowlist contains only public synthetic identifiers, per-run raw wall/phase/counter/outcome/hit-digest/oracle evidence, aggregate counts/bytes/timings, fixed query classes and synthetic hit coordinates; no private paths, revisions, queries or source snippets are included.",
    "Attribution status is insufficient_to_attribute unless all oracle/counter/phase/no-double-count checks pass with probe phase counters; even then it describes only this public synthetic environment diagnostic.",
]

PHASE_BOUNDARIES = {
    "ordering": list(PHASE_FIELDS),
    "non_overlapping_sequential": True,
    "double_counted": False,
    "note": (
        "Each phase is a sequential non-overlapping elapsed bucket around "
        "existing search work: regex_compile -> candidate_trigram_eval "
        "(constraint build + trigram candidate evaluation) -> "
        "non_ascii_superset (only actual cached non-ASCII superset extension "
        "for constrained case-insensitive candidates when non-ASCII files "
        "exist; zero otherwise) -> candidate_order (filter compile + "
        "deterministic id order) -> per-candidate candidate_filter -> "
        "content_read -> verify -> hit_collect -> final_sort. The snapshot "
        "non-ASCII count/list is precomputed once at load, never scanned or "
        "fabricated inside a query phase. Counters are semantic counts, not "
        "time. Untimed checkpoints/observer overhead can make the phase sum "
        "smaller than outer wall time; every measured run is checked for "
        "sum(phases) <= wall."
    ),
}

# Strict public report structural allowlist.
TOP_KEYS = {
    "schema",
    "schema_version",
    "kind",
    "binary",
    "probe",
    "environment",
    "parameters",
    "sizes",
    "attribution",
    "phase_boundaries",
    "limitations",
    "controls",
}
BINARY_KEYS = {"name", "sha256", "build_info"}
BUILD_INFO_KEYS = {"version", "commit", "dirty", "index_format"}
PROBE_KEYS = {
    "used",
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
    "probe_available",
    "query_ids",
}
SIZE_KEYS = {"files", "fixture", "index", "queries", "controls"}
FIXTURE_KEYS = {
    "files",
    "bytes",
    "non_ascii_files",
    "seed",
    "non_ascii_ratio",
    "manifest_sha256",
    "manifest_algorithm",
}
INDEX_KEYS = {
    "indexed_files",
    "skipped_files",
    "symbols",
    "refs",
    "index_files",
    "index_bytes",
    "format",
}
SIZE_CONTROL_KEYS = {
    "oracle_passed",
    "phase_no_double_count",
    "counters_consistent",
}
QUERY_KEYS = {
    "id",
    "category",
    "limit",
    "timing_method",
    "measurement_order",
    "repeats",
    "warmup",
    "wall_ns",
    "normal_wall_ns",
    "observer_overhead",
    "phase_ns",
    "phase_sum_ns",
    "counters",
    "outcome",
    "oracle",
    "full_hits_sha256",
    "hits",
    "runs",
}
WALL_KEYS = {"p50", "p95", "max", "min", "samples_ns"}
OBSERVER_OVERHEAD_KEYS = {
    "normal_p50_ns",
    "instrumented_p50_ns",
    "delta_p50_ns",
    "ratio_p50",
}
COUNTER_KEYS = set(COUNTER_FIELDS)
OUTCOME_KEYS = {"complete", "truncated", "next_offset", "hits_returned"}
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
}
RUN_KEYS = {
    "run",
    "wall_ns",
    "normal_wall_ns",
    "phase_ns",
    "phase_sum_ns",
    "counts",
    "outcome",
    "hits_sha256",
    "oracle",
}
HIT_KEYS = {
    "path",
    "line",
    "col",
    "start_byte",
    "end_byte",
    "start_line",
    "start_character",
    "end_line",
    "end_character",
    "text",
    "kind",
    "highlight_start",
    "highlight_end",
}
# Free-form snippet text is validated internally against the oracle but not
# copied into the public report (report uses a strict coordinate allowlist).
PUBLIC_HIT_KEYS = HIT_KEYS - {"text"}
ATTRIBUTION_KEYS = {"status", "reasons", "explains_164", "scope"}
PHASE_BOUNDARY_KEYS = {
    "ordering",
    "non_overlapping_sequential",
    "double_counted",
    "note",
}
TOP_CONTROL_KEYS = {
    "oracle_passed",
    "phase_no_double_count",
    "counters_consistent",
}
FORBIDDEN_KEYS = {
    "query",
    "query_text",
    "raw_query",
    "root",
    "repo",
    "repo_path",
    "index_path",
    "work_dir",
    "revision",
    "git_revision",
    "git_commit",
    "private",
    "private_path",
    "absolute_path",
    "raw_output",
    "stderr",
    "stdout",
}


class BenchError(Exception):
    """Typed harness failure with a stable code."""

    def __init__(self, code: str, message: str):
        super().__init__(message)
        self.code = code
        self.message = message


# Backward-friendly alias used by some harness tests.
HarnessError = BenchError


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
            fail(
                "insufficient_resources",
                f"size {value} exceeds supported maximum {MAX_FILES}",
            )
        if value in sizes:
            fail("bad_arguments", "--sizes entries must be distinct")
        sizes.append(value)
    if not (1 <= len(sizes) <= MAX_SIZES):
        fail("bad_arguments", f"--sizes supports 1..={MAX_SIZES} entries")
    sizes.sort()
    return sizes


def query_string(spec: dict[str, Any]) -> str:
    parts: list[str] = []
    if spec["case_sensitive"]:
        parts.append("case:yes")
    if spec.get("path_regex"):
        parts.append("file:" + spec["path_regex"])
    parts.append(spec["text"])
    return " ".join(parts)


def fixture_path(index: int) -> str:
    bucket = ("alpha", "beta", "gamma")[index % 3]
    return f"src/{bucket}/file_{index:06d}.c"


def non_ascii_target(size: int, ratio: float) -> int:
    if not math.isfinite(ratio) or ratio < 0.0 or ratio > 1.0:
        fail("bad_arguments", "--non-ascii-ratio must be in [0, 1]")
    return max(0, min(size, int(round(size * ratio))))


def fixture_file_content(index: int, size: int, seed: int, kelvin_index: int, non_ascii: bool) -> str:
    path = fixture_path(index)
    digest = hashlib.sha256(f"{seed}:{size}:{path}".encode("utf-8")).hexdigest()
    lines = [
        f"/* public synthetic fixture {path} seed {seed} */",
        f"const int common_marker_166 = {COMMON_MARKER};",
        f"static int value_{index}(void) {{",
        f"    return 0x{digest[:8]}; /* {digest[8:24]} */",
        "}",
    ]
    if index == 0:
        lines.append(f'const char *unique_166 = "{UNIQUE_MARKER}";')
    if index == 1:
        lines.append(f'const char *literal_dot = "{LITERAL_DOT_MARKER}";')
    if index == 2:
        lines.append(f'const char *literal_axb = "{LITERAL_AXB_MARKER}";')
    if index % 5 == 0:
        lines.append(f"const int short_marker_{SHORT_MARKER} = {index};")
    if non_ascii:
        lines.append(f'const char *unicode_note_{index} = "公开合成非ASCII";')
    if index == kelvin_index:
        lines.append(f'const char *kelvin_marker = "{KELVIN_MARKER}";')
    if index == size - 1:
        for line_no in range(510):
            lines.append(
                f"const int dense_line_{line_no:03d} = {DENSE_MARKER};"
            )
    return "\n".join(lines) + "\n"


def generate_fixture(root: Path, size: int, seed: int, non_ascii_ratio: float) -> dict[str, Any]:
    """Create deterministic fixture files and return public aggregate metadata."""
    root = Path(root)
    root.mkdir(parents=True, exist_ok=True)
    n_non_ascii = non_ascii_target(size, non_ascii_ratio)
    kelvin_index = n_non_ascii - 1 if n_non_ascii > 0 else -1
    total_bytes = 0
    digest = hashlib.sha256()
    for index in range(size):
        rel = fixture_path(index)
        content = fixture_file_content(
            index,
            size,
            seed,
            kelvin_index,
            index < n_non_ascii,
        )
        data = content.encode("utf-8")
        total_bytes += len(data)
        digest.update(rel.encode("utf-8") + b"\0" + hashlib.sha256(data).digest())
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
    return {
        "root": str(root),
        "files": size,
        "bytes": total_bytes,
        "non_ascii_files": n_non_ascii,
        "seed": seed,
        "non_ascii_ratio": non_ascii_ratio,
        "content_digest_sha256": digest.hexdigest(),
    }


def public_fixture_info(info: dict[str, Any]) -> dict[str, Any]:
    return {
        "files": int(info["files"]),
        "bytes": int(info["bytes"]),
        "non_ascii_files": int(info["non_ascii_files"]),
        "seed": int(info["seed"]),
        "non_ascii_ratio": float(info["non_ascii_ratio"]),
        "manifest_sha256": str(info["manifest_sha256"]),
        "manifest_algorithm": MANIFEST_ALGORITHM,
    }


def run_capture(
    cmd: list[Any],
    *,
    cwd: Path | str | None = None,
    timeout: int = 120,
    env: dict[str, str] | None = None,
    input_bytes: bytes | None = None,
) -> subprocess.CompletedProcess[bytes]:
    try:
        return subprocess.run(
            [str(part) for part in cmd],
            cwd=str(cwd) if cwd is not None else None,
            env=env,
            input=input_bytes,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=timeout,
            check=False,
        )
    except subprocess.TimeoutExpired:
        fail("command_timeout", f"command timed out after {timeout}s")
    except OSError as exc:
        fail("command_failed", f"failed to execute command: {type(exc).__name__}")


def run_checked(
    cmd: list[Any],
    *,
    cwd: Path | str | None = None,
    timeout: int = 120,
    env: dict[str, str] | None = None,
    input_bytes: bytes | None = None,
    code: str = "command_failed",
) -> subprocess.CompletedProcess[bytes]:
    result = run_capture(cmd, cwd=cwd, timeout=timeout, env=env, input_bytes=input_bytes)
    if result.returncode != 0:
        stderr = result.stderr.decode("utf-8", errors="replace")[-1000:]
        stdout = result.stdout.decode("utf-8", errors="replace")[-1000:]
        fail(
            code,
            f"command failed ({result.returncode}): {Path(str(cmd[0])).name}; "
            f"stdout={stdout!r} stderr={stderr!r}",
        )
    return result


def git_env() -> dict[str, str]:
    env = dict(os.environ)
    env.setdefault("GIT_TERMINAL_PROMPT", "0")
    env["LC_ALL"] = "C"
    env["GIT_AUTHOR_DATE"] = "2000-01-01T00:00:00+0000"
    env["GIT_COMMITTER_DATE"] = "2000-01-01T00:00:00+0000"
    return env


def create_git_fixture(root: Path) -> None:
    root = Path(root)
    env = git_env()
    run_checked(["git", "-c", "init.defaultBranch=main", "init", "-q"], cwd=root, env=env, code="fixture_failed")
    run_checked(["git", "-C", root, "config", "core.autocrlf", "false"], env=env, code="fixture_failed")
    # Use one deterministic fast-import stream instead of per-file `git add`
    # (hundreds of seconds at 100k files on Windows). Raw bytes are stored
    # exactly as generated, so raw Git blobs match the public manifest digest.
    entries: list[tuple[str, bytes]] = []
    for path in root.rglob("*"):
        if not path.is_file() or ".git" in path.parts:
            continue
        rel = path.relative_to(root).as_posix()
        entries.append((rel, path.read_bytes()))
    entries.sort(key=lambda item: item[0].encode("utf-8"))
    parts = bytearray()
    for mark, (rel, data) in enumerate(entries, start=1):
        parts += f"blob\nmark :{mark}\ndata {len(data)}\n".encode("ascii")
        parts += data
        parts += b"\n"
    commit_mark = len(entries) + 1
    message = b"public synthetic search latency fixture\n"
    parts += (
        b"commit refs/heads/main\n"
        + f"mark :{commit_mark}\n".encode("ascii")
        + b"author public-fixture <fixture@example.invalid> 946684800 +0000\n"
        + b"committer public-fixture <fixture@example.invalid> 946684800 +0000\n"
    )
    parts += f"data {len(message)}\n".encode("ascii") + message
    parts += b"deleteall\n"
    for mark, (rel, _) in enumerate(entries, start=1):
        parts += f"M 100644 :{mark} {rel}\n".encode("utf-8")
    result = run_capture(
        ["git", "-C", root, "fast-import", "--quiet"],
        timeout=300,
        env=env,
        input_bytes=bytes(parts),
    )
    if result.returncode != 0:
        stderr = result.stderr.decode("utf-8", errors="replace")[-1000:]
        fail("fixture_failed", f"git fast-import failed: {stderr!r}")
    run_checked(["git", "-C", root, "read-tree", "HEAD"], env=env, code="fixture_failed")


def read_git_blobs(repo: Path) -> list[tuple[str, bytes]]:
    """Read raw blob bytes from Git objects (never the working tree)."""
    repo = Path(repo)
    tree = run_capture(
        ["git", "-C", repo, "ls-tree", "-r", "-z", "HEAD"],
        timeout=300,
        env=git_env(),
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
            path = raw_path.decode("utf-8")
            entries.append((path, oid.decode("ascii")))
        except UnicodeDecodeError:
            fail("oracle_failed", "non-UTF-8 path in synthetic fixture repository")
    if not entries:
        fail("oracle_failed", "synthetic fixture repository has no blobs")
    request = ("\n".join(oid for _, oid in entries) + "\n").encode("ascii")
    batch = run_capture(
        ["git", "-C", repo, "cat-file", "--batch"],
        timeout=600,
        env=git_env(),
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


def fixture_manifest_sha256(blobs: list[tuple[str, bytes]]) -> str:
    """Digest the public synthetic manifest (sorted path, size, raw hash)."""
    digest = hashlib.sha256()
    for path, raw in sorted(blobs, key=lambda item: item[0].encode("utf-8")):
        digest.update(path.encode("utf-8"))
        digest.update(b"\0")
        digest.update(str(len(raw)).encode("ascii"))
        digest.update(b"\0")
        digest.update(hashlib.sha256(raw).digest())
        digest.update(b"\n")
    return digest.hexdigest()


def fixture_manifest_from_params(
    size: int, seed: int, non_ascii_ratio: float
) -> tuple[str, int, int]:
    """Deterministically recompute manifest digest/bytes/non-ASCII count."""
    if size <= 0 or size > MAX_FILES:
        fail("insufficient_resources", f"size {size} outside supported 1..={MAX_FILES}")
    n_non_ascii = non_ascii_target(size, non_ascii_ratio)
    kelvin_index = n_non_ascii - 1 if n_non_ascii > 0 else -1
    digest = hashlib.sha256()
    total_bytes = 0
    # Sorted path order: src/alpha/*, src/beta/*, src/gamma/* (indices by
    # bucket modulo 3), matching fixture_manifest_sha256(blobs).
    for bucket_offset in range(3):
        for index in range(bucket_offset, size, 3):
            path = fixture_path(index)
            raw = fixture_file_content(
                index,
                size,
                seed,
                kelvin_index,
                index < n_non_ascii,
            ).encode("utf-8")
            total_bytes += len(raw)
            digest.update(path.encode("utf-8"))
            digest.update(b"\0")
            digest.update(str(len(raw)).encode("ascii"))
            digest.update(b"\0")
            digest.update(hashlib.sha256(raw).digest())
            digest.update(b"\n")
    return digest.hexdigest(), total_bytes, n_non_ascii


def fixture_blobs_from_params(
    size: int, seed: int, non_ascii_ratio: float
) -> list[tuple[str, bytes]]:
    """Deterministically rebuild public synthetic blobs in sorted path order."""
    if size <= 0 or size > MAX_FILES:
        fail("insufficient_resources", f"size {size} outside supported 1..={MAX_FILES}")
    n_non_ascii = non_ascii_target(size, non_ascii_ratio)
    kelvin_index = n_non_ascii - 1 if n_non_ascii > 0 else -1
    blobs: list[tuple[str, bytes]] = []
    for bucket_offset in range(3):
        for index in range(bucket_offset, size, 3):
            path = fixture_path(index)
            raw = fixture_file_content(
                index,
                size,
                seed,
                kelvin_index,
                index < n_non_ascii,
            ).encode("utf-8")
            blobs.append((path, raw))
    return blobs


def canonical_hits_sha256(hits: list[dict[str, Any]]) -> str:
    """Deterministic SHA-256 over the full normalized hit objects."""
    payload = json.dumps(
        hits, ensure_ascii=False, sort_keys=True, separators=(",", ":")
    ).encode("utf-8")
    return hashlib.sha256(payload).hexdigest()


def page_envelope(limit: int, truncated: bool, hits_len: int, retained_total: int | None = None) -> dict[str, Any]:
    """Derive complete/truncated/next_offset for a single search(limit) call."""
    complete = not truncated
    if truncated and retained_total is not None:
        next_offset = hits_len if retained_total > limit and hits_len == limit else None
    else:
        next_offset = hits_len if truncated and hits_len == limit else None
    return {
        "complete": complete,
        "truncated": truncated,
        "next_offset": next_offset,
        "hits_returned": hits_len,
    }


def utf16_len(text: str) -> int:
    return len(text.encode("utf-16-le")) // 2


def _literal_grams(text: str) -> set[bytes] | None:
    """ASCII-lowercased distinct trigrams for a literal, or None for All."""
    data = text.encode("utf-8")
    if len(data) < 3:
        return None
    lowered = bytes(byte + 32 if 65 <= byte <= 90 else byte for byte in data)
    return {lowered[index : index + 3] for index in range(len(lowered) - 2)}


def _make_hit(path: str, text: str, start_char: int, end_char: int) -> dict[str, Any]:
    prefix = text[:start_char]
    line0 = prefix.count("\n")
    line_start_char = prefix.rfind("\n") + 1
    start_byte = len(prefix.encode("utf-8"))
    line_start_byte = len(text[:line_start_char].encode("utf-8"))
    end_byte = len(text[:end_char].encode("utf-8"))
    line_end_char = text.find("\n", start_char)
    if line_end_char < 0:
        line_end_char = len(text)
    line_text = text[line_start_char:line_end_char].rstrip("\r\n")
    line_end_byte = line_start_byte + len(line_text.encode("utf-8"))
    match_end_in_line = min(end_byte, line_end_byte) - line_start_byte
    match_end_in_line = max(0, min(match_end_in_line, len(line_text.encode("utf-8"))))
    line_bytes = line_text.encode("utf-8")
    try:
        line_prefix = line_bytes[:match_end_in_line].decode("utf-8")
    except UnicodeDecodeError:
        line_prefix = line_text
    end_prefix = text[:end_char]
    end_line0 = end_prefix.count("\n")
    end_line_start_char = end_prefix.rfind("\n") + 1
    return {
        "path": path,
        "line": line0 + 1,
        "col": start_byte - line_start_byte + 1,
        "start_byte": start_byte,
        "end_byte": end_byte,
        "start_line": line0,
        "start_character": utf16_len(text[line_start_char:start_char]),
        "end_line": end_line0,
        "end_character": utf16_len(text[end_line_start_char:end_char]),
        "text": line_text,
        "kind": "match",
        "highlight_start": utf16_len(text[line_start_char:start_char]),
        "highlight_end": utf16_len(line_prefix),
    }


def build_oracle(spec: dict[str, Any], blobs: list[tuple[str, bytes]]) -> dict[str, Any]:
    """Independent raw Git blob oracle + exact search-world simulation.

    Computes candidate files from ASCII-lowercased trigrams, non-ASCII
    superset, path filter, scan order/stop behavior, exact hit order and
    coordinates, partial/cap semantics, and exact content-read counters
    (scanned files, logical bytes read, files matched). This is an oracle for
    the frozen literal queries and never reads the worktree or private data.
    """
    flags = 0 if spec["case_sensitive"] else re.IGNORECASE
    pattern = re.compile(re.escape(spec["text"]), flags)
    path_re = (
        re.compile(spec["path_regex"], re.IGNORECASE)
        if spec.get("path_regex")
        else None
    )
    blob_map = {path: raw for path, raw in blobs}
    sorted_blobs = sorted(blobs, key=lambda item: item[0].encode("utf-8"))
    non_ascii_paths = {
        path for path, raw in sorted_blobs if any(byte >= 0x80 for byte in raw)
    }
    literal_bytes = spec["text"].encode("utf-8")
    full_scan = len(literal_bytes) < 3 or (
        not spec["case_sensitive"] and not spec["text"].isascii()
    )
    if full_scan:
        candidate_paths = [path for path, _ in sorted_blobs]
        non_ascii_superset = False
    else:
        grams = _literal_grams(spec["text"]) or set()
        matched = []
        for path, raw in sorted_blobs:
            lowered = raw.lower()
            if all(gram in lowered for gram in grams):
                matched.append(path)
        candidate_set = set(matched)
        if not spec["case_sensitive"]:
            candidate_set |= non_ascii_paths
        candidate_paths = sorted(candidate_set, key=lambda path: path.encode("utf-8"))
        non_ascii_superset = (not spec["case_sensitive"]) and bool(non_ascii_paths)

    limit = int(spec["limit"])
    hits: list[dict[str, Any]] = []
    seen: set[tuple[str, int, int]] = set()
    files_matched: set[str] = set()
    scanned_files = 0
    content_read_files = 0
    content_read_bytes = 0
    scanned_paths: list[str] = []
    truncated = False
    cap_truncated = False
    beyond_limit_truncated = False
    hit_limit_hit = False

    for path in candidate_paths:
        if path_re is not None and path_re.search(path) is None:
            continue
        raw = blob_map[path]
        try:
            text = raw.decode("utf-8")
        except UnicodeDecodeError:
            fail("oracle_failed", "non-UTF-8 blob in synthetic fixture")
        scanned_files += 1
        content_read_files += 1
        content_read_bytes += len(raw)
        scanned_paths.append(path)
        if len(hits) >= limit:
            if pattern.search(text) is not None:
                truncated = True
                beyond_limit_truncated = True
                break
            continue
        if pattern.search(text) is None:
            continue
        files_matched.add(path)
        char_matches: list[tuple[int, int]] = []
        file_truncated = False
        for match in pattern.finditer(text):
            if len(char_matches) >= PER_FILE_MATCH_CAP:
                file_truncated = True
                cap_truncated = True
                break
            char_matches.append((match.start(), match.end()))
        file_hits: list[dict[str, Any]] = []
        for start_char, end_char in char_matches:
            hit = _make_hit(path, text, start_char, end_char)
            key = (hit["path"], hit["line"], hit["col"])
            if key in seen:
                continue
            seen.add(key)
            file_hits.append(hit)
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
    complete = not truncated
    return {
        "hits": hits,
        "cap_truncated": cap_truncated,
        "truncated": truncated,
        "complete": complete,
        "next_offset": next_offset,
        "candidate_files": len(candidate_paths),
        "scanned_files": scanned_files,
        "content_read_files": content_read_files,
        "content_read_bytes": content_read_bytes,
        "scanned_paths": scanned_paths,
        "files_matched": len(files_matched),
        "full_scan": full_scan,
        "non_ascii_superset_applied": non_ascii_superset,
        "hit_count": len(hits),
        "non_ascii_files": len(non_ascii_paths),
    }


def build_cli_oracle_page(
    spec: dict[str, Any], blobs: list[tuple[str, bytes]]
) -> dict[str, Any]:
    """Model CLI/HTTP page semantics: search(limit+1), return first limit hits.

    `full_search_json` asks search for `limit + offset + 1` hits to distinguish
    exact-limit from truncated, then returns the first `limit` hits. The CLI
    fallback therefore sees scanned/candidate counters from that `limit+1`
    search and `complete=false` when `has_more` even if `SearchOutcome.truncated`
    itself was false.
    """
    limit = int(spec["limit"])
    search_spec = dict(spec)
    search_spec["limit"] = limit + 1
    full = build_oracle(search_spec, blobs)
    page_hits = full["hits"][:limit]
    has_more = len(full["hits"]) > limit
    complete = (not full["truncated"]) and not has_more
    truncated = not complete
    next_offset = limit if (has_more and len(page_hits) > 0 and limit <= 10000) else None
    expected = dict(full)
    expected.update(
        {
            "hits": page_hits,
            "hit_count": len(page_hits),
            "complete": complete,
            "truncated": truncated,
            "next_offset": next_offset,
        }
    )
    return expected


def phase_sum(phase_ns: dict[str, int]) -> int:
    return sum(int(phase_ns[field]) for field in PHASE_FIELDS)


def validate_int(value: Any, name: str, *, minimum: int = 0) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or value < minimum:
        fail("oracle_mismatch", f"{name} must be an integer >= {minimum}")
    return value


def validate_phase_run(run: dict[str, Any], limit: int) -> None:
    """Validate one probe run's phase/counter invariants and no double counting."""
    if not isinstance(run, dict):
        fail("oracle_mismatch", "probe run must be an object")
    wall_ns = validate_int(run.get("wall_ns"), "wall_ns")
    phase = run.get("phase_ns")
    if not isinstance(phase, dict) or set(phase.keys()) != set(PHASE_FIELDS):
        fail("oracle_mismatch", "phase_ns must contain exactly the nine phase fields")
    for field in PHASE_FIELDS:
        validate_int(phase[field], field)
    total_phase = phase_sum(phase)
    # Timers are sequential and nested inside outer wall; allow tiny timer
    # rounding/jitter, but reject overlapping/double-counted phase sums.
    tolerance = max(1_000, wall_ns // 1000)
    if total_phase > wall_ns + tolerance:
        fail(
            "phase_counters_inconsistent",
            f"phase sum {total_phase} ns exceeds wall {wall_ns} ns",
        )
    counts = run.get("counts")
    if not isinstance(counts, dict) or set(counts.keys()) != set(COUNTER_FIELDS):
        fail("oracle_mismatch", "counts must contain exactly the counter fields")
    for field in (
        "candidate_files",
        "scanned_files",
        "content_read_files",
        "content_read_bytes",
        "files_matched",
        "hits_returned",
        "non_ascii_files",
    ):
        validate_int(counts[field], field)
    for field in (
        "non_ascii_superset_applied",
        "full_scan",
        "truncated",
    ):
        if not isinstance(counts[field], bool):
            fail("oracle_mismatch", f"{field} must be boolean")
    if counts["scanned_files"] > counts["candidate_files"]:
        fail("phase_counters_inconsistent", "scanned_files exceeds candidate_files")
    if counts["content_read_files"] > counts["scanned_files"]:
        fail("phase_counters_inconsistent", "content_read_files exceeds scanned_files")
    if counts["content_read_files"] == 0 and counts["content_read_bytes"] != 0:
        fail(
            "phase_counters_inconsistent",
            "content_read_files is zero but content_read_bytes is non-zero",
        )
    if counts["files_matched"] > counts["scanned_files"]:
        fail("phase_counters_inconsistent", "files_matched exceeds scanned_files")
    if counts["hits_returned"] > limit and counts["truncated"] is False:
        fail("phase_counters_inconsistent", "hits_returned exceeds limit without truncation")
    outcome = run.get("outcome")
    if not isinstance(outcome, dict):
        fail("oracle_mismatch", "probe run outcome must be an object")
    for field in ("candidate_files", "scanned_files", "files_matched", "hits_returned"):
        if field in outcome and outcome[field] != counts[field]:
            fail("phase_counters_inconsistent", f"outcome {field} disagrees with counts")
    for field in ("full_scan", "truncated"):
        if field in outcome and outcome[field] != counts[field]:
            fail("phase_counters_inconsistent", f"outcome {field} disagrees with counts")


def validate_probe_phase_counters(observation: dict[str, Any], limit: int) -> bool:
    runs = observation.get("runs")
    if not isinstance(runs, list) or not runs:
        fail("oracle_mismatch", "probe observation has no measured runs")
    for run in runs:
        validate_phase_run(run, limit)
    return True


def normalize_probe_hit(hit: dict[str, Any]) -> dict[str, Any]:
    out = {}
    for key in HIT_KEYS:
        out[key] = hit.get(key)
    return out


def normalize_cli_hit(hit: dict[str, Any]) -> dict[str, Any]:
    out = {}
    for key in HIT_KEYS:
        out[key] = hit.get(key)
    for key in ("line", "col"):
        if key not in hit:
            out[key] = None
    return out


PROBE_TOP_KEYS = {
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
PROBE_RUN_KEYS = {
    "run",
    "wall_ns",
    "normal_wall_ns",
    "phase_ns",
    "counts",
    "outcome",
    "hits_sha256",
}
PROBE_OUTCOME_KEYS = {
    "candidate_files",
    "scanned_files",
    "files_matched",
    "hits_returned",
    "full_scan",
    "truncated",
    "degraded",
}


def check_exact_keys(value: Any, expected: set[str], context: str, code: str) -> None:
    if not isinstance(value, dict) or set(value.keys()) != expected:
        fail(code, f"{context} fields are missing or mismatched")


def run_probe_query(
    probe: Path,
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
    if warmups < MIN_WARMUP:
        fail("probe_identity_mismatch", "warmup must be >= 1")
    result = run_capture(
        [
            probe,
            "--index",
            index_dir,
            "--snapshot",
            snapshot,
            "--query",
            query_string(spec),
            "--limit",
            str(spec["limit"]),
            "--repeats",
            str(repeats),
            "--warmup",
            str(warmups),
        ],
        timeout=timeout,
        env=git_env(),
    )
    if result.returncode != 0:
        stderr = result.stderr.decode("utf-8", errors="replace")[-500:]
        fail("probe_failed", f"search_phase_probe failed ({result.returncode}): {stderr!r}")
    try:
        payload = json.loads(result.stdout.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError):
        fail("probe_failed", "search_phase_probe did not emit valid JSON")
    check_exact_keys(payload, PROBE_TOP_KEYS, "probe payload", "probe_identity_mismatch")
    if payload["schema"] != PROBE_SCHEMA or payload["schema_version"] != PROBE_SCHEMA_VERSION:
        fail("probe_identity_mismatch", "probe schema/version mismatch")
    if payload["kind"] != "openxref-search-phase-probe":
        fail("probe_identity_mismatch", "unexpected probe kind")
    check_exact_keys(
        payload["tool"], BUILD_INFO_KEYS, "probe tool identity", "probe_identity_mismatch"
    )
    if payload["tool"] != expected_build_info:
        fail("probe_identity_mismatch", "probe build identity differs from CLI identity")
    probe_sha = payload["probe_binary_sha256"]
    if not isinstance(probe_sha, str) or not re.fullmatch(r"[0-9a-f]{64}", probe_sha):
        fail("probe_identity_mismatch", "probe binary sha256 missing or malformed")
    if probe_sha != expected_probe_sha256:
        fail("probe_identity_mismatch", "probe binary sha256 differs from executed probe")
    if payload["snapshot_id"] != snapshot:
        fail("probe_identity_mismatch", "probe echoed wrong snapshot pin")
    if payload["query"] != query_string(spec):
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
    hits_digest = canonical_hits_sha256(hits)
    payload_digest = payload["hits_sha256"]
    if payload_digest != hits_digest:
        fail("probe_identity_mismatch", "probe hits digest differs from observed full hits")
    runs_normalized: list[dict[str, Any]] = []
    for expected_index, run in enumerate(runs):
        check_exact_keys(run, PROBE_RUN_KEYS, "probe run", "probe_failed")
        if run["run"] != expected_index:
            fail("probe_identity_mismatch", "probe run index/order mismatch")
        if isinstance(run["wall_ns"], bool) or not isinstance(run["wall_ns"], int) or run["wall_ns"] < 0:
            fail("probe_failed", "probe run wall_ns invalid")
        if (
            isinstance(run["normal_wall_ns"], bool)
            or not isinstance(run["normal_wall_ns"], int)
            or run["normal_wall_ns"] < 0
        ):
            fail("probe_failed", "probe run normal_wall_ns invalid")
        if run["hits_sha256"] != hits_digest:
            fail("probe_identity_mismatch", "probe run hits digest mismatch")
        check_exact_keys(run["counts"], set(COUNTER_FIELDS), "probe run counts", "probe_failed")
        check_exact_keys(run["outcome"], PROBE_OUTCOME_KEYS, "probe run outcome", "probe_failed")
        if run["counts"] != counters or run["outcome"] != outcome:
            fail("probe_identity_mismatch", "probe run evidence disagrees with top-level evidence")
        validate_phase_run(run, int(spec["limit"]))
        run_truncated = bool(run["outcome"]["truncated"])
        runs_normalized.append(
            {
                "run": expected_index,
                "wall_ns": int(run["wall_ns"]),
                "normal_wall_ns": int(run["normal_wall_ns"]),
                "phase_ns": {field: int(run["phase_ns"][field]) for field in PHASE_FIELDS},
                "phase_sum_ns": phase_sum(run["phase_ns"]),
                "counts": dict(run["counts"]),
                "outcome": page_envelope(int(spec["limit"]), run_truncated, len(hits)),
                "hits_sha256": hits_digest,
            }
        )
    if (
        outcome.get("hits_returned") != len(hits)
        or counters.get("hits_returned") != len(hits)
    ):
        fail("probe_failed", "probe hits count disagrees with outcome/counts")
    if counters.get("full_scan") != outcome.get("full_scan") or counters.get(
        "truncated"
    ) != outcome.get("truncated"):
        fail("probe_failed", "probe counts flags disagree with outcome")
    if not isinstance(payload["outcome"].get("degraded"), bool):
        fail("probe_failed", "probe degraded flag invalid")
    phase_ns_median = {
        field: int(median_int([run["phase_ns"][field] for run in runs_normalized]))
        for field in PHASE_FIELDS
    }
    wall_samples = [run["wall_ns"] for run in runs_normalized]
    normal_wall_samples = [run["normal_wall_ns"] for run in runs_normalized]
    observation = {
        "timing_method": "probe_in_process",
        "measurement_order": payload["measurement_order"],
        "repeats": int(repeats),
        "warmup": int(warmups),
        "phase_ns": phase_ns_median,
        "phase_sum_ns": phase_sum(phase_ns_median),
        "wall_samples_ns": wall_samples,
        "normal_wall_samples_ns": normal_wall_samples,
        "runs": runs_normalized,
        "counters": dict(counters),
        "outcome": page_envelope(
            int(spec["limit"]),
            bool(outcome["truncated"]),
            len(hits),
        ),
        "hits": hits,
        "hits_sha256": hits_digest,
        "probe_outcome": outcome,
        "probe_identity": {
            "schema": payload["schema"],
            "schema_version": payload["schema_version"],
            "probe_binary_sha256": probe_sha,
            "build_info": expected_build_info,
            "measurement_order": payload["measurement_order"],
        },
    }
    validate_probe_phase_counters(observation, int(spec["limit"]))
    return observation


def parse_cli_search_json(stdout: bytes) -> dict[str, Any]:
    text = stdout.decode("utf-8", errors="replace").strip()
    if not text:
        fail("cli_failed", "CLI search emitted empty JSON")
    try:
        payload = json.loads(text)
    except json.JSONDecodeError:
        try:
            payload = json.loads(text.splitlines()[-1])
        except (ValueError, json.JSONDecodeError):
            fail("cli_failed", "CLI search did not emit valid JSON")
    if not isinstance(payload, dict) or "hits" not in payload:
        fail("cli_failed", "CLI search JSON missing hits")
    return payload


def run_cli_query(
    binary: Path,
    index_dir: Path,
    snapshot: str,
    spec: dict[str, Any],
    *,
    repeats: int,
    warmups: int,
    timeout: int = 120,
) -> dict[str, Any]:
    query = query_string(spec)
    # The CLI takes query as positional words; pass the frozen query string as
    # one positional argument after `--` so no token is parsed as an option.
    base_cmd = [
        binary,
        "search",
        "--json",
        "--index",
        index_dir,
        "--snapshot",
        snapshot,
        "--limit",
        str(spec["limit"]),
        "--offset",
        "0",
        "--",
        query,
    ]

    def one_call() -> tuple[dict[str, Any], int]:
        started = time.perf_counter_ns()
        result = run_capture(base_cmd, timeout=timeout, env=git_env())
        elapsed = time.perf_counter_ns() - started
        if result.returncode != 0:
            stderr = result.stderr.decode("utf-8", errors="replace")[-500:]
            fail("cli_failed", f"CLI search failed ({result.returncode}): {stderr!r}")
        return parse_cli_search_json(result.stdout), elapsed

    for _ in range(warmups):
        one_call()
    payloads: list[dict[str, Any]] = []
    wall_samples: list[int] = []
    for _ in range(repeats):
        payload, elapsed = one_call()
        payloads.append(payload)
        wall_samples.append(int(elapsed))
    first = payloads[0]
    canonical_hits = first["hits"]
    for payload in payloads[1:]:
        if payload["hits"] != canonical_hits:
            fail("cli_failed", "CLI search returned non-deterministic hits across repeats")
        if payload.get("complete") != first.get("complete"):
            fail("cli_failed", "CLI search returned non-deterministic completeness")
        if payload.get("next_offset") != first.get("next_offset"):
            fail("cli_failed", "CLI search returned non-deterministic next_offset")
        for field in ("candidate_files", "scanned_files", "full_scan"):
            if payload.get(field) != first.get(field):
                fail("cli_failed", "CLI search returned non-deterministic counters")
    complete = bool(first.get("complete"))
    truncated = not complete
    hits = [normalize_cli_hit(hit) for hit in canonical_hits]
    hits_digest = canonical_hits_sha256(hits)
    counters = {
        "candidate_files": first.get("candidate_files"),
        "scanned_files": first.get("scanned_files"),
        "content_read_files": None,
        "content_read_bytes": None,
        "files_matched": None,
        "hits_returned": len(hits),
        "non_ascii_files": None,
        "non_ascii_superset_applied": None,
        "full_scan": bool(first.get("full_scan")),
        "truncated": truncated,
    }
    outcome = {
        "complete": complete,
        "truncated": truncated,
        "next_offset": first.get("next_offset"),
        "hits_returned": len(hits),
    }
    runs = [
        {
            "run": index,
            "wall_ns": int(wall_ns),
            "normal_wall_ns": None,
            "phase_ns": None,
            "phase_sum_ns": None,
            "counts": dict(counters),
            "outcome": dict(outcome),
            "hits_sha256": hits_digest,
        }
        for index, wall_ns in enumerate(wall_samples)
    ]
    return {
        "timing_method": "cli_process_wall",
        "measurement_order": CLI_MEASUREMENT_ORDER,
        "repeats": int(repeats),
        "warmup": int(warmups),
        "phase_ns": None,
        "phase_sum_ns": None,
        "wall_samples_ns": wall_samples,
        "normal_wall_samples_ns": None,
        "runs": runs,
        "counters": counters,
        "outcome": outcome,
        "hits": hits,
        "hits_sha256": hits_digest,
    }


HIT_COMPARE_FIELDS = (
    "path",
    "start_byte",
    "end_byte",
    "start_line",
    "start_character",
    "end_line",
    "end_character",
    "text",
    "kind",
    "highlight_start",
    "highlight_end",
)


def _validate_counts_exact(
    spec_id: str,
    counters: dict[str, Any],
    expected: dict[str, Any],
    fixture_info: dict[str, Any],
    timing_method: str,
    source: str,
) -> None:
    required = set(COUNTER_FIELDS)
    if timing_method == "probe_in_process":
        if set(counters.keys()) != required:
            fail("phase_counters_inconsistent", f"{spec_id}: {source} counter fields incomplete")
        if any(counters.get(field) is None for field in COUNTER_FIELDS):
            fail("phase_counters_inconsistent", f"{spec_id}: {source} has null counters")
    else:
        if not isinstance(counters, dict) or not set(counters.keys()).issubset(required):
            fail("oracle_mismatch", f"{spec_id}: {source} counter fields invalid")
    file_count = int(fixture_info["files"])
    total_bytes = int(fixture_info["bytes"])
    expected_values = {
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
    for field in (
        "candidate_files",
        "scanned_files",
        "content_read_files",
        "content_read_bytes",
        "files_matched",
        "hits_returned",
        "non_ascii_files",
    ):
        if counters.get(field) is not None:
            validate_int(counters[field], f"{spec_id}: {source} {field}")
    for field in ("non_ascii_superset_applied", "full_scan", "truncated"):
        if counters.get(field) is not None and not isinstance(counters[field], bool):
            fail("oracle_mismatch", f"{spec_id}: {source} {field} must be boolean")
    for field, value in expected_values.items():
        observed = counters.get(field)
        if observed is None:
            if timing_method == "probe_in_process":
                fail("oracle_mismatch", f"{spec_id}: {source} missing {field}")
            continue
        if observed != value:
            fail(
                "oracle_mismatch",
                f"{spec_id}: {source} {field} observed {observed!r} != oracle {value!r}",
            )
    candidate = counters.get("candidate_files")
    scanned = counters.get("scanned_files")
    content_files = counters.get("content_read_files")
    content_bytes = counters.get("content_read_bytes")
    if candidate is not None and candidate > file_count:
        fail("oracle_mismatch", f"{spec_id}: {source} candidate_files exceeds fixture files")
    if scanned is not None:
        if candidate is not None and scanned > candidate:
            fail("phase_counters_inconsistent", f"{spec_id}: {source} scanned > candidate")
        if scanned > file_count:
            fail("oracle_mismatch", f"{spec_id}: {source} scanned_files exceeds fixture files")
    if content_files is not None:
        if scanned is not None and content_files > scanned:
            fail("phase_counters_inconsistent", f"{spec_id}: {source} content_read_files > scanned")
        if content_files > file_count:
            fail("oracle_mismatch", f"{spec_id}: {source} content_read_files exceeds fixture files")
    if content_bytes is not None:
        if content_bytes > total_bytes:
            fail("oracle_mismatch", f"{spec_id}: {source} content_read_bytes exceeds fixture bytes")
        if content_files is not None and content_files == 0 and content_bytes != 0:
            fail(
                "phase_counters_inconsistent",
                f"{spec_id}: {source} zero content_read_files with non-zero bytes",
            )
        if content_files is not None and content_bytes < 0:
            fail("oracle_mismatch", f"{spec_id}: {source} negative content_read_bytes")
    if timing_method == "probe_in_process" and content_files is not None and scanned is not None:
        if content_files != scanned:
            fail(
                "phase_counters_inconsistent",
                f"{spec_id}: {source} readable fixture requires content_read_files == scanned_files",
            )
    if counters.get("files_matched") is not None and scanned is not None:
        if counters["files_matched"] > scanned:
            fail("phase_counters_inconsistent", f"{spec_id}: {source} files_matched > scanned")


def validate_query_observation(
    spec: dict[str, Any],
    observation: dict[str, Any],
    expected: dict[str, Any],
    fixture_info: dict[str, Any],
    blobs: list[tuple[str, bytes]],
) -> dict[str, Any]:
    """Validate one observation exactly against the independent raw Git oracle."""
    limit = int(spec["limit"])
    file_count = int(fixture_info["files"])
    total_bytes = int(fixture_info["bytes"])
    timing_method = observation.get("timing_method")
    if timing_method not in ("probe_in_process", "cli_process_wall"):
        fail("oracle_mismatch", f"{spec['id']}: invalid timing_method")
    if "manifest_sha256" in fixture_info:
        if fixture_info["manifest_sha256"] != fixture_manifest_sha256(blobs):
            fail("oracle_mismatch", f"{spec['id']}: fixture manifest digest mismatch")
    blob_map = {path: raw for path, raw in blobs}
    manifest_selected_bytes = sum(
        len(blob_map.get(path, b"")) for path in set(expected.get("scanned_paths", []))
    )
    if manifest_selected_bytes != expected["content_read_bytes"]:
        fail("oracle_failed", f"{spec['id']}: oracle scanned bytes disagree with manifest")

    observed_hits = observation["hits"]
    expected_hits = expected["hits"]
    if not isinstance(observed_hits, list):
        fail("oracle_mismatch", f"{spec['id']}: hits must be a list")
    if len(observed_hits) != len(expected_hits):
        fail(
            "oracle_mismatch",
            f"{spec['id']}: hit count {len(observed_hits)} != oracle {len(expected_hits)}",
        )
    if observation["outcome"]["hits_returned"] != len(observed_hits):
        fail("oracle_mismatch", f"{spec['id']}: outcome hits_returned mismatch")
    for index, (observed, oracle_hit) in enumerate(zip(observed_hits, expected_hits)):
        for field in HIT_COMPARE_FIELDS:
            if observed.get(field) != oracle_hit[field]:
                fail(
                    "oracle_mismatch",
                    f"{spec['id']}: hit {index} field {field} differs from oracle",
                )
        for field in ("line", "col"):
            if observed.get(field) is not None and observed.get(field) != oracle_hit[field]:
                fail(
                    "oracle_mismatch",
                    f"{spec['id']}: hit {index} field {field} differs from oracle",
                )
            if timing_method == "probe_in_process" and observed.get(field) is None:
                fail("oracle_mismatch", f"{spec['id']}: probe hit missing {field}")

    outcome = observation["outcome"]
    for field, value in (
        ("complete", expected["complete"]),
        ("truncated", expected["truncated"]),
        ("next_offset", expected["next_offset"]),
        ("hits_returned", len(expected_hits)),
    ):
        if outcome.get(field) != value:
            fail("oracle_mismatch", f"{spec['id']}: outcome {field} differs from oracle")

    counters = observation["counters"]
    _validate_counts_exact(spec["id"], counters, expected, fixture_info, timing_method, "aggregate")

    hits_digest = canonical_hits_sha256(observed_hits)
    if observation.get("hits_sha256") not in (None, hits_digest):
        fail("oracle_mismatch", f"{spec['id']}: observed full hit digest mismatch")
    oracle_result = {
        "passed": True,
        "hit_count": len(observed_hits),
        "order_and_coords": True,
        "complete_truncated_next_offset": True,
        "counters_and_flags": True,
        "expected_complete": bool(expected["complete"]),
        "expected_truncated": bool(expected["truncated"]),
        "expected_next_offset": expected["next_offset"],
        "expected_candidate_files": expected["candidate_files"],
        "expected_scanned_files": expected["scanned_files"],
        "expected_content_read_files": expected["content_read_files"],
        "expected_content_read_bytes": expected["content_read_bytes"],
        "expected_files_matched": expected["files_matched"],
        "expected_hits_returned": expected["hit_count"],
        "expected_non_ascii_files": expected["non_ascii_files"],
        "expected_non_ascii_superset_applied": expected["non_ascii_superset_applied"],
        "expected_full_scan": expected["full_scan"],
    }

    runs = observation.get("runs")
    if not isinstance(runs, list) or not runs:
        fail("oracle_mismatch", f"{spec['id']}: per-run evidence missing")
    repeats = observation.get("repeats")
    if repeats is not None and len(runs) != repeats:
        fail("oracle_mismatch", f"{spec['id']}: per-run count differs from repeats")
    for expected_run_index, run in enumerate(runs):
        if not isinstance(run, dict):
            fail("oracle_mismatch", f"{spec['id']}: run {expected_run_index} must be an object")
        if run.get("run") != expected_run_index:
            fail("oracle_mismatch", f"{spec['id']}: run order/index mismatch")
        wall_ns = validate_int(run.get("wall_ns"), f"{spec['id']}: run wall_ns")
        if timing_method == "probe_in_process":
            validate_int(
                run.get("normal_wall_ns"), f"{spec['id']}: run normal_wall_ns"
            )
            validate_phase_run(run, limit)
            if run.get("phase_sum_ns") != phase_sum(run["phase_ns"]):
                fail("oracle_mismatch", f"{spec['id']}: run phase_sum_ns mismatch")
        else:
            if run.get("normal_wall_ns") is not None:
                fail("oracle_mismatch", f"{spec['id']}: CLI fallback run has normal_wall_ns")
            if run.get("phase_ns") is not None or run.get("phase_sum_ns") is not None:
                fail("oracle_mismatch", f"{spec['id']}: CLI fallback run has phase_ns")
        run_counts = run.get("counts")
        _validate_counts_exact(
            spec["id"], run_counts, expected, fixture_info, timing_method, f"run[{expected_run_index}]"
        )
        if run_counts != counters:
            fail("oracle_mismatch", f"{spec['id']}: run counters differ from aggregate")
        run_outcome = run.get("outcome")
        for field, value in (
            ("complete", expected["complete"]),
            ("truncated", expected["truncated"]),
            ("next_offset", expected["next_offset"]),
            ("hits_returned", len(expected_hits)),
        ):
            if not isinstance(run_outcome, dict) or run_outcome.get(field) != value:
                fail(
                    "oracle_mismatch",
                    f"{spec['id']}: run[{expected_run_index}] outcome {field} differs from oracle",
                )
        if run_outcome != outcome:
            fail("oracle_mismatch", f"{spec['id']}: run outcome differs from aggregate")
        if run.get("hits_sha256") != hits_digest:
            fail("oracle_mismatch", f"{spec['id']}: run full hit digest mismatch")
        run["oracle"] = copy.deepcopy(oracle_result)

    wall_samples = [int(run["wall_ns"]) for run in runs]
    if observation.get("wall_samples_ns") is not None and observation["wall_samples_ns"] != wall_samples:
        fail("oracle_mismatch", f"{spec['id']}: wall samples disagree with per-run wall_ns")
    if timing_method == "probe_in_process":
        normal_samples = [int(run["normal_wall_ns"]) for run in runs]
        if (
            observation.get("normal_wall_samples_ns") is not None
            and observation["normal_wall_samples_ns"] != normal_samples
        ):
            fail("oracle_mismatch", f"{spec['id']}: normal wall samples disagree with runs")
        for field in PHASE_FIELDS:
            med = int(median_int([run["phase_ns"][field] for run in runs]))
            if observation.get("phase_ns") is None or observation["phase_ns"].get(field) != med:
                fail("oracle_mismatch", f"{spec['id']}: aggregate phase {field} disagrees with runs")
        if observation.get("phase_sum_ns") != phase_sum(observation["phase_ns"]):
            fail("oracle_mismatch", f"{spec['id']}: aggregate phase_sum_ns mismatch")
    observation["hits_sha256"] = hits_digest
    observation["full_hits_sha256"] = hits_digest
    observation["oracle"] = oracle_result
    return oracle_result


def median_int(values: list[int]) -> int:
    ordered = sorted(int(value) for value in values)
    middle = len(ordered) // 2
    if len(ordered) % 2:
        return ordered[middle]
    return (ordered[middle - 1] + ordered[middle]) // 2


def percentile_nearest_rank(values: list[int], percent: int) -> int:
    ordered = sorted(int(value) for value in values)
    if not ordered:
        fail("oracle_mismatch", "no wall samples")
    rank = max(1, math.ceil(percent / 100.0 * len(ordered)))
    return ordered[min(rank, len(ordered)) - 1]


def wall_stats(samples: list[int]) -> dict[str, Any]:
    if len(samples) < MIN_REPEATS:
        fail("oracle_mismatch", "fewer than three measured wall samples")
    for sample in samples:
        validate_bounded_ns(sample, "wall_sample_ns")
    return {
        "p50": median_int(samples),
        "p95": percentile_nearest_rank(samples, 95),
        "max": max(int(value) for value in samples),
        "min": min(int(value) for value in samples),
        "samples_ns": [int(value) for value in samples],
    }


MAX_DURATION_NS = 24 * 60 * 60 * 1_000_000_000


def validate_bounded_ns(value: Any, name: str) -> int:
    parsed = validate_int(value, name)
    if parsed > MAX_DURATION_NS:
        fail("oracle_mismatch", f"{name} exceeds bounded diagnostic range")
    return parsed


def observer_overhead_stats(normal_samples: list[int], instrumented_samples: list[int]) -> dict[str, Any]:
    normal = wall_stats(normal_samples)
    instrumented = wall_stats(instrumented_samples)
    delta = instrumented["p50"] - normal["p50"]
    ratio = (
        round(instrumented["p50"] / normal["p50"], 6)
        if normal["p50"] > 0
        else None
    )
    return {
        "normal_p50_ns": normal["p50"],
        "instrumented_p50_ns": instrumented["p50"],
        "delta_p50_ns": delta,
        "ratio_p50": ratio,
    }


def file_sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def dir_stats(path: Path) -> tuple[int, int]:
    files = 0
    total = 0
    for entry in Path(path).rglob("*"):
        if entry.is_file():
            files += 1
            try:
                total += entry.stat().st_size
            except OSError:
                pass
    return files, total


def get_build_info(binary: Path) -> dict[str, Any]:
    result = run_capture([binary, "build-info"], timeout=30, env=git_env())
    if result.returncode != 0:
        fail("binary_invalid", "xref build-info failed")
    info: dict[str, str] = {}
    text = result.stdout.decode("utf-8", errors="replace")
    for line in text.splitlines():
        if ": " in line:
            key, value = line.split(": ", 1)
            info[key] = value.strip()
    for key in ("version", "commit", "dirty", "index_format"):
        if key not in info or not info[key]:
            fail("binary_invalid", f"xref build-info missing {key!r}")
    try:
        index_format = int(info["index_format"])
    except ValueError:
        fail("binary_invalid", "xref build-info index_format is not an integer")
    return {
        "version": info["version"],
        "commit": info["commit"],
        "dirty": info["dirty"],
        "index_format": index_format,
    }


def available_memory_bytes() -> int | None:
    try:
        if platform.system() == "Linux":
            for line in Path("/proc/meminfo").read_text(encoding="utf-8", errors="replace").splitlines():
                if line.startswith("MemAvailable:"):
                    return int(line.split()[1]) * 1024
        if platform.system() == "Windows":
            class MEMORYSTATUSEX(ctypes.Structure):
                _fields_ = [
                    ("dwLength", ctypes.c_ulong),
                    ("dwMemoryLoad", ctypes.c_ulong),
                    ("ullTotalPhys", ctypes.c_ulonglong),
                    ("ullAvailPhys", ctypes.c_ulonglong),
                    ("ullTotalPageFile", ctypes.c_ulonglong),
                    ("ullAvailPageFile", ctypes.c_ulonglong),
                    ("ullTotalVirtual", ctypes.c_ulonglong),
                    ("ullAvailVirtual", ctypes.c_ulonglong),
                    ("ullAvailExtendedVirtual", ctypes.c_ulonglong),
                ]

            status = MEMORYSTATUSEX()
            status.dwLength = ctypes.sizeof(MEMORYSTATUSEX)
            if ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status)):
                return int(status.ullAvailPhys)
        if hasattr(os, "sysconf"):
            pages = os.sysconf("SC_AVPHYS_PAGES")
            page_size = os.sysconf("SC_PAGE_SIZE")
            if pages > 0 and page_size > 0:
                return int(pages * page_size)
    except (OSError, ValueError, AttributeError, ctypes.ArgumentError):
        return None
    return None


def ram_total_kb() -> int | None:
    try:
        if platform.system() == "Linux":
            for line in Path("/proc/meminfo").read_text(encoding="utf-8", errors="replace").splitlines():
                if line.startswith("MemTotal:"):
                    return int(line.split()[1])
        if platform.system() == "Windows":
            class MEMORYSTATUSEX(ctypes.Structure):
                _fields_ = [
                    ("dwLength", ctypes.c_ulong),
                    ("dwMemoryLoad", ctypes.c_ulong),
                    ("ullTotalPhys", ctypes.c_ulonglong),
                    ("ullAvailPhys", ctypes.c_ulonglong),
                    ("ullTotalPageFile", ctypes.c_ulonglong),
                    ("ullAvailPageFile", ctypes.c_ulonglong),
                    ("ullTotalVirtual", ctypes.c_ulonglong),
                    ("ullAvailVirtual", ctypes.c_ulonglong),
                    ("ullAvailExtendedVirtual", ctypes.c_ulonglong),
                ]

            status = MEMORYSTATUSEX()
            status.dwLength = ctypes.sizeof(MEMORYSTATUSEX)
            if ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status)):
                return int(status.ullTotalPhys // 1024)
    except (OSError, ValueError, AttributeError):
        return None
    return None


def estimate_required_disk_bytes(sizes: list[int], non_ascii_ratio: float) -> int:
    per_file = EST_BYTES_PER_FILE + int(EST_BYTES_PER_FILE * non_ascii_ratio)
    raw = sum(size * per_file + PER_FILE_MATCH_CAP * 40 for size in sizes)
    return max(MIN_FREE_DISK_BYTES, raw * 4 + 32 * 1024 * 1024)


def estimate_required_memory_bytes(sizes: list[int]) -> int:
    return max(MIN_FREE_MEMORY_BYTES, max(sizes) * EST_MEMORY_PER_FILE + 64 * 1024 * 1024)


def check_resources(sizes: list[int], non_ascii_ratio: float, path: Path | str, *, available_memory: int | None = None, disk_free: int | None = None) -> dict[str, Any]:
    for size in sizes:
        if size <= 0 or size > MAX_FILES:
            fail("insufficient_resources", f"size {size} outside supported 1..={MAX_FILES}")
    required_disk = estimate_required_disk_bytes(sizes, non_ascii_ratio)
    required_mem = estimate_required_memory_bytes(sizes)
    if disk_free is None:
        try:
            usage = shutil.disk_usage(str(path))
            disk_free = usage.free
        except OSError:
            fail("insufficient_disk", "unable to inspect free disk space for fixture/index")
    if disk_free < required_disk:
        fail(
            "insufficient_disk",
            f"free disk {disk_free} bytes below required estimate {required_disk} bytes",
        )
    if available_memory is None:
        available_memory = available_memory_bytes()
    if available_memory is not None and available_memory < required_mem:
        fail(
            "insufficient_memory",
            f"available memory {available_memory} bytes below required estimate {required_mem} bytes",
        )
    return {
        "required_disk_bytes": required_disk,
        "disk_free_bytes": int(disk_free),
        "required_memory_bytes": required_mem,
        "available_memory_bytes": available_memory,
    }


def is_windows_reserved_name(name: str) -> bool:
    if not name:
        return True
    trimmed = name.rstrip(" .")
    if not trimmed:
        return True
    stem = trimmed.split(".", 1)[0].upper()
    if stem in {"CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"}:
        return True
    if re.fullmatch(r"COM[1-9]", stem) or re.fullmatch(r"LPT[1-9]", stem):
        return True
    # Superscript digit variants are also reserved on Windows.
    if re.fullmatch(r"COM[¹²³]", stem) or re.fullmatch(r"LPT[¹²³]", stem):
        return True
    return False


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
    # Reserved Windows device names are rejected even on non-Windows hosts.
    for part in raw_path.parts:
        if part not in ("/", "\\") and is_windows_reserved_name(part):
            fail("output_reserved_name", "refusing reserved Windows device file name")
    # Refuse an existing leaf (file, directory, symlink or dangling symlink)
    # and any symlink in an existing ancestor path.
    try:
        if os.path.lexists(str(raw_path)):
            if os.path.islink(str(raw_path)):
                fail("output_symlink", "refusing symlink output path (including dangling symlink)")
            fail("output_exists", "refusing to overwrite an existing output path")
    except OSError:
        fail("output_path_unsafe", "unable to inspect output path")
    if raw_path.is_symlink():
        fail("output_symlink", "refusing symlink output path (including dangling symlink)")
    # Walk existing ancestors; reject symlink components.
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


def _check_keys(value: Any, expected: set[str], context: str) -> None:
    if not isinstance(value, dict):
        fail("report_allowlist_violation", f"{context} must be an object")
    keys = set(value.keys())
    if keys != expected:
        extra = sorted(keys - expected)
        missing = sorted(expected - keys)
        fail(
            "report_allowlist_violation",
            f"{context} keys mismatch (extra={extra}, missing={missing})",
        )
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


def _check_wall_obj(obj: Any, context: str) -> None:
    _check_keys(obj, WALL_KEYS, context)
    samples = obj["samples_ns"]
    _consistency(
        isinstance(samples, list) and len(samples) >= MIN_REPEATS,
        f"{context} samples must have >= {MIN_REPEATS} runs",
    )
    for key in ("p50", "p95", "max", "min"):
        validate_bounded_ns(obj[key], f"{context}.{key}")
    for sample in samples:
        validate_bounded_ns(sample, f"{context}.samples_ns[]")
    expected = wall_stats([int(sample) for sample in samples])
    _consistency(obj == expected, f"{context} does not match recomputed stats")


def _check_counters_obj(counters: Any, context: str, allow_null: bool, file_count: int, total_bytes: int) -> None:
    _check_keys(counters, COUNTER_KEYS, context)
    int_fields = (
        "candidate_files",
        "scanned_files",
        "content_read_files",
        "content_read_bytes",
        "files_matched",
        "hits_returned",
        "non_ascii_files",
    )
    bool_fields = ("non_ascii_superset_applied", "full_scan", "truncated")
    for field in int_fields:
        value = counters[field]
        if value is None:
            _consistency(allow_null, f"{context}.{field} null not allowed")
            continue
        validate_bounded_ns(value, f"{context}.{field}")
        if field in ("candidate_files", "scanned_files", "content_read_files", "files_matched", "non_ascii_files"):
            _consistency(value <= file_count, f"{context}.{field} exceeds fixture files")
        if field == "content_read_bytes":
            _consistency(value <= total_bytes, f"{context}.content_read_bytes exceeds fixture bytes")
    for field in bool_fields:
        value = counters[field]
        if value is None:
            _consistency(allow_null, f"{context}.{field} null not allowed")
            continue
        _consistency(isinstance(value, bool), f"{context}.{field} must be boolean")
    candidate = counters["candidate_files"]
    scanned = counters["scanned_files"]
    content_files = counters["content_read_files"]
    content_bytes = counters["content_read_bytes"]
    files_matched = counters["files_matched"]
    if candidate is not None and scanned is not None:
        _consistency(scanned <= candidate, f"{context} scanned_files exceeds candidate_files")
    if scanned is not None and content_files is not None:
        _consistency(content_files <= scanned, f"{context} content_read_files exceeds scanned_files")
    if scanned is not None and files_matched is not None:
        _consistency(files_matched <= scanned, f"{context} files_matched exceeds scanned_files")
    if content_files is not None and content_bytes is not None:
        if content_files == 0:
            _consistency(content_bytes == 0, f"{context} zero content_read_files with non-zero bytes")
        _consistency(content_bytes >= 0, f"{context} negative content_read_bytes")
    if files_matched is not None and scanned is not None:
        _consistency(files_matched <= scanned, f"{context} files_matched exceeds scanned_files")


def _check_run_oracle_matches(
    oracle: Any,
    counts: dict[str, Any],
    outcome: dict[str, Any],
    context: str,
) -> None:
    _check_keys(oracle, ORACLE_KEYS, f"{context}.oracle")
    _consistency(oracle["passed"] is True, f"{context} oracle not passed")
    for key in ("order_and_coords", "complete_truncated_next_offset", "counters_and_flags"):
        _consistency(oracle[key] is True, f"{context} oracle {key} not true")
    _consistency(oracle["hit_count"] == outcome["hits_returned"], f"{context} oracle hit_count mismatch")
    _consistency(oracle["expected_complete"] == outcome["complete"], f"{context} oracle expected_complete mismatch")
    _consistency(oracle["expected_truncated"] == outcome["truncated"], f"{context} oracle expected_truncated mismatch")
    _consistency(oracle["expected_next_offset"] == outcome["next_offset"], f"{context} oracle expected_next_offset mismatch")
    mapping = {
        "expected_candidate_files": "candidate_files",
        "expected_scanned_files": "scanned_files",
        "expected_content_read_files": "content_read_files",
        "expected_content_read_bytes": "content_read_bytes",
        "expected_files_matched": "files_matched",
        "expected_hits_returned": "hits_returned",
        "expected_non_ascii_files": "non_ascii_files",
        "expected_non_ascii_superset_applied": "non_ascii_superset_applied",
        "expected_full_scan": "full_scan",
    }
    for oracle_key, counter_key in mapping.items():
        expected = oracle[oracle_key]
        observed = counts.get(counter_key)
        if observed is None:
            continue
        _consistency(observed == expected, f"{context} {counter_key} != oracle {oracle_key}")
    _consistency(
        oracle["expected_content_read_files"] == oracle["expected_scanned_files"],
        f"{context} oracle readable-fixture files mismatch",
    )
    _consistency(
        oracle["expected_content_read_files"] <= int(counts.get("candidate_files") or oracle["expected_candidate_files"]),
        f"{context} oracle content files exceeds candidates",
    )


def _check_public_hits(hits: Any, hit_count: int, fixture_bytes: int, probe_used: bool, context: str) -> None:
    _consistency(isinstance(hits, list), f"{context}.hits must be a list")
    _consistency(len(hits) == hit_count, f"{context} public hit count mismatch")
    for index, hit in enumerate(hits):
        _check_keys(hit, PUBLIC_HIT_KEYS, f"{context}.hits[{index}]")
        _consistency(
            isinstance(hit["path"], str)
            and hit["path"]
            and not hit["path"].startswith("/")
            and not hit["path"].startswith("\\")
            and ".." not in hit["path"].split("/"),
            f"{context}.hits[{index}].path invalid",
        )
        _consistency(isinstance(hit["kind"], str), f"{context}.hits[{index}].kind invalid")
        for key in ("line", "col"):
            if hit[key] is None:
                _consistency(not probe_used, f"{context}.hits[{index}].{key} missing for probe")
            else:
                _consistency(_is_int(hit[key]) and hit[key] >= 1, f"{context}.hits[{index}].{key} invalid")
        for key in ("start_byte", "end_byte"):
            _consistency(_is_int(hit[key]) and 0 <= hit[key] <= fixture_bytes, f"{context}.hits[{index}].{key} invalid")
        _consistency(hit["start_byte"] <= hit["end_byte"], f"{context}.hits[{index}] range invalid")
        for key in ("start_line", "end_line", "start_character", "end_character"):
            _consistency(_is_int(hit[key]) and hit[key] >= 0, f"{context}.hits[{index}].{key} invalid")
        for key in ("highlight_start", "highlight_end"):
            _consistency(
                hit[key] is None or (_is_int(hit[key]) and hit[key] >= 0),
                f"{context}.hits[{index}].{key} invalid",
            )


def validate_public_report(report: Any, forbidden_substrings: list[str] | tuple[str, ...] = ()) -> None:
    """Strict recursive allowlist, leak and per-run/aggregate consistency check."""
    _check_keys(report, TOP_KEYS, "report")
    if report["schema"] != SCHEMA or report["schema_version"] != SCHEMA_VERSION:
        fail("report_allowlist_violation", "report schema identity mismatch")
    if report["kind"] != "public-environment-diagnostic":
        fail("report_allowlist_violation", "report kind mismatch")
    _check_keys(report["binary"], BINARY_KEYS, "binary")
    _check_keys(report["binary"]["build_info"], BUILD_INFO_KEYS, "binary.build_info")
    _check_hex64(report["binary"]["sha256"], "binary.sha256")
    _check_keys(report["probe"], PROBE_KEYS, "probe")
    probe_used = report["probe"]["used"]
    _consistency(isinstance(probe_used, bool), "probe.used must be boolean")
    if probe_used:
        _consistency(
            isinstance(report["probe"]["name"], str)
            and report["probe"]["name"]
            and "/" not in report["probe"]["name"]
            and "\\" not in report["probe"]["name"],
            "probe.name invalid",
        )
        _check_hex64(report["probe"]["sha256"], "probe.sha256")
        _check_keys(report["probe"]["build_info"], BUILD_INFO_KEYS, "probe.build_info")
        _consistency(report["probe"]["build_info"] == report["binary"]["build_info"], "probe build_info differs from CLI")
        _consistency(report["probe"]["schema"] == PROBE_SCHEMA, "probe schema mismatch")
        _consistency(report["probe"]["schema_version"] == PROBE_SCHEMA_VERSION, "probe schema_version mismatch")
        _consistency(report["probe"]["measurement_order"] == MEASUREMENT_ORDER, "probe measurement_order mismatch")
    else:
        for key in ("name", "sha256", "build_info", "schema", "schema_version", "measurement_order"):
            _consistency(report["probe"][key] is None, f"probe.{key} must be null when unused")
    _check_keys(report["environment"], ENVIRONMENT_KEYS, "environment")
    _check_keys(report["parameters"], PARAMETER_KEYS, "parameters")
    params = report["parameters"]
    _consistency(params["probe_available"] is probe_used, "parameters.probe_available mismatch")
    _consistency(_is_int(params["repeats"]) and params["repeats"] >= MIN_REPEATS, "parameters.repeats invalid")
    _consistency(_is_int(params["warmup"]) and params["warmup"] >= MIN_WARMUP, "parameters.warmup invalid")
    expected_ids = [spec["id"] for spec in FROZEN_QUERIES]
    _consistency(params["query_ids"] == expected_ids, "parameters.query_ids mismatch")
    params_sizes = params.get("sizes")
    _consistency(
        isinstance(params_sizes, list)
        and bool(params_sizes)
        and all(_is_int(value) and 0 < value <= MAX_FILES for value in params_sizes),
        "parameters.sizes must be a non-empty list of positive bounded integers",
    )
    _check_keys(report["attribution"], ATTRIBUTION_KEYS, "attribution")
    _check_keys(report["phase_boundaries"], PHASE_BOUNDARY_KEYS, "phase_boundaries")
    _check_keys(report["controls"], TOP_CONTROL_KEYS, "controls")
    if report["attribution"]["status"] not in (
        "insufficient_to_attribute",
        "counters_support_environment_diagnostic_attribution",
    ):
        fail("report_allowlist_violation", "invalid attribution status")
    if report["attribution"]["explains_164"] is not False:
        fail("report_allowlist_violation", "attribution must not claim to explain #164")
    if not isinstance(report["limitations"], list) or not report["limitations"]:
        fail("report_allowlist_violation", "limitations must be a non-empty list")
    if not all(isinstance(item, str) for item in report["limitations"]):
        fail("report_allowlist_violation", "limitations entries must be strings")
    if report["phase_boundaries"]["double_counted"] is not False:
        fail("report_allowlist_violation", "phase boundaries must state no double counting")
    if report["phase_boundaries"]["non_overlapping_sequential"] is not True:
        fail("report_allowlist_violation", "phase boundaries must state sequential non-overlap")
    if list(report["phase_boundaries"]["ordering"]) != list(PHASE_FIELDS):
        fail("report_allowlist_violation", "phase boundary ordering mismatch")
    if not isinstance(report["sizes"], list) or not report["sizes"]:
        fail("report_allowlist_violation", "sizes must be a non-empty list")
    report_sizes = [
        entry.get("files") if isinstance(entry, dict) else None for entry in report["sizes"]
    ]
    _consistency(
        params_sizes == report_sizes,
        "parameters.sizes must equal the report's unique ordered sizes",
    )
    spec_by_id = {spec["id"]: spec for spec in FROZEN_QUERIES}
    previous_size: int | None = None
    for size_entry in report["sizes"]:
        _check_keys(size_entry, SIZE_KEYS, "size")
        _consistency(_is_int(size_entry["files"]) and size_entry["files"] > 0, "size.files invalid")
        _consistency(
            previous_size is None or size_entry["files"] > previous_size,
            "sizes must be unique and strictly ordered",
        )
        previous_size = int(size_entry["files"])
        fixture = size_entry["fixture"]
        _check_keys(fixture, FIXTURE_KEYS, "size.fixture")
        _check_hex64(fixture["manifest_sha256"], "fixture.manifest_sha256")
        _consistency(fixture["manifest_algorithm"] == MANIFEST_ALGORITHM, "fixture manifest algorithm mismatch")
        _consistency(fixture["files"] == size_entry["files"], "fixture files mismatch")
        _consistency(_is_int(fixture["bytes"]) and fixture["bytes"] > 0, "fixture bytes invalid")
        _consistency(_is_int(fixture["non_ascii_files"]) and 0 <= fixture["non_ascii_files"] <= fixture["files"], "fixture non_ascii invalid")
        _consistency(fixture["seed"] == params["seed"], "fixture seed mismatch")
        _consistency(fixture["non_ascii_ratio"] == params["non_ascii_ratio"], "fixture ratio mismatch")
        recomputed_blobs = fixture_blobs_from_params(
            int(size_entry["files"]), int(params["seed"]), float(params["non_ascii_ratio"])
        )
        recomputed_manifest = fixture_manifest_sha256(recomputed_blobs)
        recomputed_bytes = sum(len(raw) for _, raw in recomputed_blobs)
        recomputed_non_ascii = non_ascii_target(
            int(size_entry["files"]), float(params["non_ascii_ratio"])
        )
        _consistency(fixture["manifest_sha256"] == recomputed_manifest, "fixture manifest digest mismatch")
        _consistency(fixture["bytes"] == recomputed_bytes, "fixture bytes differ from manifest")
        _consistency(fixture["non_ascii_files"] == recomputed_non_ascii, "fixture non_ascii count differs from manifest")
        _check_keys(size_entry["index"], INDEX_KEYS, "size.index")
        _consistency(size_entry["index"]["format"] == report["binary"]["build_info"]["index_format"], "index format mismatch")
        _consistency(size_entry["index"]["indexed_files"] == size_entry["files"], "indexed file count mismatch")
        _check_keys(size_entry["controls"], SIZE_CONTROL_KEYS, "size.controls")
        _consistency(bool(size_entry["controls"]["oracle_passed"]) is True, "size oracle_passed false")
        if probe_used:
            _consistency(size_entry["controls"]["phase_no_double_count"] is True, "size phase_no_double_count false")
            _consistency(size_entry["controls"]["counters_consistent"] is True, "size counters_consistent false")
        if not isinstance(size_entry["queries"], list) or len(size_entry["queries"]) != len(FROZEN_QUERIES):
            fail("report_allowlist_violation", "size.queries must contain the frozen query set")
        _consistency(
            [item.get("id") if isinstance(item, dict) else None for item in size_entry["queries"]]
            == expected_ids,
            "size.queries must be the frozen query ids in exact order",
        )
        file_count = int(fixture["files"])
        total_bytes = int(fixture["bytes"])
        for query in size_entry["queries"]:
            _check_keys(query, QUERY_KEYS, "query")
            _consistency(query["id"] in spec_by_id, "unknown query id in report")
            spec = spec_by_id[query["id"]]
            _consistency(query["category"] == spec["category"], "query category mismatch")
            _consistency(query["limit"] == int(spec["limit"]), "query limit mismatch")
            _consistency(query["timing_method"] == ("probe_in_process" if probe_used else "cli_process_wall"), "query timing_method mismatch")
            _consistency(query["measurement_order"] == (MEASUREMENT_ORDER if probe_used else CLI_MEASUREMENT_ORDER), "query measurement_order mismatch")
            _consistency(query["repeats"] == params["repeats"], "query repeats mismatch")
            _consistency(query["warmup"] == params["warmup"], "query warmup mismatch")
            _check_wall_obj(query["wall_ns"], f"{query['id']}.wall_ns")
            if probe_used:
                _check_wall_obj(query["normal_wall_ns"], f"{query['id']}.normal_wall_ns")
                _check_keys(query["observer_overhead"], OBSERVER_OVERHEAD_KEYS, "query.observer_overhead")
                _check_keys(query["phase_ns"], set(PHASE_FIELDS), "query.phase_ns")
                query_phase_sum = sum(validate_bounded_ns(query["phase_ns"][f], f) for f in PHASE_FIELDS)
                _consistency(query["phase_sum_ns"] == query_phase_sum, "query phase_sum_ns mismatch")
            else:
                _consistency(query["normal_wall_ns"] is None, "CLI fallback normal_wall_ns must be null")
                _consistency(query["observer_overhead"] is None, "CLI fallback observer_overhead must be null")
                _consistency(query["phase_ns"] is None and query["phase_sum_ns"] is None, "CLI fallback phase must be null")
            _check_counters_obj(
                query["counters"], f"{query['id']}.counters", not probe_used, file_count, total_bytes
            )
            _check_keys(query["outcome"], OUTCOME_KEYS, "query.outcome")
            outcome = query["outcome"]
            _consistency(outcome["complete"] == (not outcome["truncated"]), "outcome complete/truncated mismatch")
            _consistency(outcome["truncated"] == query["counters"]["truncated"], "outcome/counters truncated mismatch")
            _consistency(outcome["hits_returned"] == query["counters"]["hits_returned"], "outcome/counters hits_returned mismatch")
            _consistency(_is_int(outcome["hits_returned"]) and outcome["hits_returned"] <= int(spec["limit"]), "outcome hits_returned out of bounds")
            if outcome["next_offset"] is not None:
                _consistency(_is_int(outcome["next_offset"]) and 0 <= outcome["next_offset"] <= int(spec["limit"]), "outcome next_offset out of bounds")
            _check_run_oracle_matches(query["oracle"], query["counters"], outcome, query["id"])
            _consistency(query["oracle"]["passed"] is True, "query oracle not passed")
            _check_hex64(query["full_hits_sha256"], "query.full_hits_sha256")
            _check_public_hits(
                query["hits"], outcome["hits_returned"], total_bytes, probe_used, query["id"]
            )
            # Offline verifier independently rebuilds the deterministic public
            # fixture blobs and oracle; it never trusts report self-attested
            # hits/digest/oracle/counters/outcome.
            expected_oracle = (
                build_oracle(spec, recomputed_blobs)
                if probe_used
                else build_cli_oracle_page(spec, recomputed_blobs)
            )
            expected_full_hits = expected_oracle["hits"]
            if probe_used:
                expected_digest_hits = expected_full_hits
            else:
                expected_digest_hits = [
                    {**hit, "line": None, "col": None} for hit in expected_full_hits
                ]
            expected_public_hits = [
                {key: hit.get(key) for key in PUBLIC_HIT_KEYS}
                for hit in expected_digest_hits
            ]
            _consistency(
                query["hits"] == expected_public_hits,
                f"{query['id']} public hits differ from recomputed raw Git blob oracle",
            )
            _consistency(
                query["full_hits_sha256"] == canonical_hits_sha256(expected_digest_hits),
                f"{query['id']} full_hits_sha256 differs from recomputed oracle",
            )
            expected_oracle_fields = {
                "hit_count": len(expected_full_hits),
                "expected_complete": bool(expected_oracle["complete"]),
                "expected_truncated": bool(expected_oracle["truncated"]),
                "expected_next_offset": expected_oracle["next_offset"],
                "expected_candidate_files": expected_oracle["candidate_files"],
                "expected_scanned_files": expected_oracle["scanned_files"],
                "expected_content_read_files": expected_oracle["content_read_files"],
                "expected_content_read_bytes": expected_oracle["content_read_bytes"],
                "expected_files_matched": expected_oracle["files_matched"],
                "expected_hits_returned": expected_oracle["hit_count"],
                "expected_non_ascii_files": expected_oracle["non_ascii_files"],
                "expected_non_ascii_superset_applied": expected_oracle[
                    "non_ascii_superset_applied"
                ],
                "expected_full_scan": expected_oracle["full_scan"],
            }
            for field, expected_value in expected_oracle_fields.items():
                _consistency(
                    query["oracle"].get(field) == expected_value,
                    f"{query['id']} oracle.{field} differs from recomputed oracle",
                )
            expected_outcome = {
                "complete": bool(expected_oracle["complete"]),
                "truncated": bool(expected_oracle["truncated"]),
                "next_offset": expected_oracle["next_offset"],
                "hits_returned": len(expected_full_hits),
            }
            _consistency(
                outcome == expected_outcome,
                f"{query['id']} outcome differs from recomputed oracle",
            )
            expected_counters = {
                "candidate_files": expected_oracle["candidate_files"],
                "scanned_files": expected_oracle["scanned_files"],
                "content_read_files": expected_oracle["content_read_files"],
                "content_read_bytes": expected_oracle["content_read_bytes"],
                "files_matched": expected_oracle["files_matched"],
                "hits_returned": len(expected_full_hits),
                "non_ascii_files": expected_oracle["non_ascii_files"],
                "non_ascii_superset_applied": expected_oracle[
                    "non_ascii_superset_applied"
                ],
                "full_scan": expected_oracle["full_scan"],
                "truncated": expected_oracle["truncated"],
            }
            for field, expected_value in expected_counters.items():
                observed = query["counters"].get(field)
                if observed is None:
                    _consistency(
                        not probe_used,
                        f"{query['id']} counters.{field} missing for probe report",
                    )
                else:
                    _consistency(
                        observed == expected_value,
                        f"{query['id']} counters.{field} differs from recomputed oracle",
                    )
            runs = query["runs"]
            _consistency(isinstance(runs, list) and len(runs) == query["repeats"], "query runs count mismatch")
            for expected_run_index, run in enumerate(runs):
                _check_keys(run, RUN_KEYS, "query.runs[]")
                _consistency(run["run"] == expected_run_index, "run index/order mismatch")
                validate_bounded_ns(run["wall_ns"], "run.wall_ns")
                if probe_used:
                    validate_bounded_ns(run["normal_wall_ns"], "run.normal_wall_ns")
                    _check_keys(run["phase_ns"], set(PHASE_FIELDS), "run.phase_ns")
                    for field in PHASE_FIELDS:
                        validate_bounded_ns(run["phase_ns"][field], f"run.phase_ns.{field}")
                    _consistency(run["phase_sum_ns"] == phase_sum(run["phase_ns"]), "run phase_sum_ns mismatch")
                    check_run = {
                        "wall_ns": run["wall_ns"],
                        "phase_ns": run["phase_ns"],
                        "counts": run["counts"],
                        "outcome": query["counters"],
                    }
                    validate_phase_run(check_run, int(spec["limit"]))
                else:
                    _consistency(run["normal_wall_ns"] is None, "CLI fallback run normal_wall_ns must be null")
                    _consistency(run["phase_ns"] is None and run["phase_sum_ns"] is None, "CLI fallback run phase must be null")
                _check_counters_obj(
                    run["counts"], f"{query['id']}.runs[{expected_run_index}].counts", not probe_used, file_count, total_bytes
                )
                _check_keys(run["outcome"], OUTCOME_KEYS, "run.outcome")
                _consistency(run["outcome"] == outcome, "run outcome differs from aggregate")
                _check_hex64(run["hits_sha256"], "run.hits_sha256")
                _consistency(run["hits_sha256"] == query["full_hits_sha256"], "run full hit digest differs from query")
                _check_keys(run["oracle"], ORACLE_KEYS, "run.oracle")
                _check_run_oracle_matches(run["oracle"], run["counts"], run["outcome"], f"{query['id']}.run[{expected_run_index}]")
                _consistency(run["oracle"] == query["oracle"], "run oracle differs from query oracle")
                _consistency(run["counts"] == query["counters"], "run counters differ from aggregate")
                if probe_used:
                    _consistency(
                        run["counts"]["content_read_files"] == run["counts"]["scanned_files"],
                        "readable fixture requires content_read_files == scanned_files per run",
                    )
                    _consistency(
                        run["counts"]["content_read_files"] == run["oracle"]["expected_content_read_files"],
                        "run content_read_files differs from oracle expected",
                    )
                    _consistency(
                        run["counts"]["content_read_bytes"] == run["oracle"]["expected_content_read_bytes"],
                        "run content_read_bytes differs from oracle expected",
                    )
                summary_expected = wall_stats([int(r["wall_ns"]) for r in runs])
                _consistency(query["wall_ns"] == summary_expected, "aggregate wall_ns mismatch")
                if probe_used:
                    normal_expected = wall_stats([int(r["normal_wall_ns"]) for r in runs])
                    _consistency(query["normal_wall_ns"] == normal_expected, "aggregate normal_wall_ns mismatch")
                    overhead_expected = observer_overhead_stats(
                        [int(r["normal_wall_ns"]) for r in runs],
                        [int(r["wall_ns"]) for r in runs],
                    )
                    _consistency(query["observer_overhead"] == overhead_expected, "observer_overhead mismatch")
                    for field in PHASE_FIELDS:
                        med = median_int([int(r["phase_ns"][field]) for r in runs])
                        _consistency(query["phase_ns"][field] == med, "aggregate phase_ns mismatch")
            if probe_used:
                _consistency(query["counters"]["content_read_files"] == query["counters"]["scanned_files"], "readable fixture aggregate files mismatch")
                _consistency(query["counters"]["content_read_files"] == query["oracle"]["expected_content_read_files"], "aggregate content_read_files differs from oracle")
                _consistency(query["counters"]["content_read_bytes"] == query["oracle"]["expected_content_read_bytes"], "aggregate content_read_bytes differs from oracle")
                _consistency(
                    not (query["counters"]["content_read_files"] == 0 and query["counters"]["content_read_bytes"] != 0),
                    "zero content_read_files with non-zero bytes",
                )
    # Recursively reject forbidden keys anywhere (including nested objects
    # that are not specifically schema-checked above).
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
            fail(
                "report_allowlist_violation",
                f"public report contains {len(leaked)} forbidden path/private marker(s)",
            )


def resolve_probe(binary: Path, explicit: str | None) -> Path | None:
    if explicit:
        candidate = Path(explicit)
        if not candidate.is_file():
            fail("probe_failed", "explicit --probe path does not exist")
        return candidate
    if os.environ.get("XREF_DISABLE_PHASE_PROBE") == "1":
        return None
    env_probe = os.environ.get("XREF_PHASE_PROBE", "")
    if env_probe:
        candidate = Path(env_probe)
        if not candidate.is_file():
            fail("probe_failed", "XREF_PHASE_PROBE path does not exist")
        return candidate
    suffix = ".exe" if os.name == "nt" else ""
    candidates = [
        binary.resolve().parent / "examples" / f"search_phase_probe{suffix}",
        binary.resolve().parent / "examples" / "search_phase_probe",
    ]
    repo_root = Path(__file__).resolve().parent.parent
    for profile in ("release", "debug"):
        candidates.append(
            repo_root / "target" / profile / "examples" / f"search_phase_probe{suffix}"
        )
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    return None


def collect_resources(path: Path) -> dict[str, Any]:
    memory = available_memory_bytes()
    try:
        disk_free = shutil.disk_usage(str(path)).free
    except OSError:
        disk_free = None
    return {
        "platform": platform.platform(),
        "system": platform.system(),
        "machine": platform.machine(),
        "cpu_count": os.cpu_count(),
        "ram_total_kb": ram_total_kb(),
        "available_memory_bytes": memory,
        "disk_free_bytes": disk_free,
        "python": sys.version.split()[0],
    }


def run_benchmark(args: argparse.Namespace) -> dict[str, Any]:
    sizes = (
        parse_sizes(args.sizes)
        if isinstance(args.sizes, str)
        else sorted(int(value) for value in args.sizes)
    )
    if not sizes or len(set(sizes)) != len(sizes):
        fail("bad_arguments", "sizes must be non-empty distinct positive integers")
    # Validate parameters before any filesystem work.
    if not isinstance(args.seed, int) or args.seed <= 0:
        fail("bad_arguments", "--seed must be a positive integer")
    if (
        not isinstance(args.non_ascii_ratio, (int, float))
        or isinstance(args.non_ascii_ratio, bool)
        or not math.isfinite(float(args.non_ascii_ratio))
        or not (0.0 <= float(args.non_ascii_ratio) <= 1.0)
    ):
        fail("bad_arguments", "--non-ascii-ratio must be in [0, 1]")
    if not isinstance(args.repeats, int) or not (MIN_REPEATS <= args.repeats <= MAX_REPEATS):
        fail("bad_arguments", f"--repeats must be in {MIN_REPEATS}..={MAX_REPEATS}")
    if not isinstance(args.warmup, int) or not (MIN_WARMUP <= args.warmup <= MAX_WARMUP):
        fail("bad_arguments", f"--warmup must be in {MIN_WARMUP}..={MAX_WARMUP}")
    output_path = output_guard(args.out)

    binary = Path(args.binary)
    if not binary.is_file():
        fail("binary_not_found", "xref binary not found")
    build_info = get_build_info(binary)
    binary_sha256 = file_sha256(binary)
    probe = resolve_probe(binary, args.probe or None)
    probe_sha256 = file_sha256(probe) if probe is not None else None

    with tempfile.TemporaryDirectory(prefix="xref-search-latency-") as tmp:
        work_root = Path(tmp)
        resources = check_resources(sizes, float(args.non_ascii_ratio), work_root)
        size_reports: list[dict[str, Any]] = []
        all_oracle_ok = True
        all_counters_ok = True
        phase_no_double_count: bool | None = True if probe is not None else None

        for size in sizes:
            size_dir = work_root / f"size-{size}"
            repo_dir = size_dir / "repo"
            index_dir = size_dir / "index"
            fixture_info = generate_fixture(
                repo_dir, size, int(args.seed), float(args.non_ascii_ratio)
            )
            create_git_fixture(repo_dir)
            blobs = read_git_blobs(repo_dir)
            if len(blobs) != size:
                fail(
                    "oracle_failed",
                    f"raw Git blob count {len(blobs)} != fixture size {size}",
                )
            if sum(len(raw) for _, raw in blobs) != fixture_info["bytes"]:
                fail("oracle_failed", "raw Git blob byte total differs from fixture")
            fixture_info["manifest_sha256"] = fixture_manifest_sha256(blobs)
            fixture_info["manifest_algorithm"] = MANIFEST_ALGORITHM
            index_result = run_capture(
                [
                    binary,
                    "index",
                    repo_dir,
                    "--out",
                    index_dir,
                    "--json",
                ],
                timeout=900,
                env=git_env(),
            )
            if index_result.returncode != 0:
                stderr = index_result.stderr.decode("utf-8", errors="replace")[-1000:]
                stdout = index_result.stdout.decode("utf-8", errors="replace")[-1000:]
                fail(
                    "index_failed",
                    f"xref index failed ({index_result.returncode}): {stderr!r} {stdout!r}",
                )
            try:
                index_summary = json.loads(index_result.stdout.decode("utf-8", errors="replace"))
            except json.JSONDecodeError:
                fail("index_failed", "xref index --json did not emit valid JSON")
            if int(index_summary.get("files", -1)) != size:
                fail("index_failed", "indexed file count differs from fixture size")
            if (index_dir / "CURRENT").is_file():
                snapshot = (index_dir / "CURRENT").read_text(encoding="utf-8").strip()
            else:
                fail("index_failed", "index output is missing CURRENT")
            if not snapshot:
                fail("index_failed", "index CURRENT is empty")
            index_files, index_bytes = dir_stats(index_dir)

            query_reports: list[dict[str, Any]] = []
            size_oracle_ok = True
            size_counters_ok = True
            size_phase_ok = True if probe is not None else None
            for spec in FROZEN_QUERIES:
                if probe is not None:
                    observation = run_probe_query(
                        probe,
                        index_dir,
                        snapshot,
                        spec,
                        repeats=int(args.repeats),
                        warmups=int(args.warmup),
                        expected_build_info=build_info,
                        expected_probe_sha256=probe_sha256,
                    )
                else:
                    observation = run_cli_query(
                        binary,
                        index_dir,
                        snapshot,
                        spec,
                        repeats=int(args.repeats),
                        warmups=int(args.warmup),
                    )
                expected = (
                    build_oracle(spec, blobs)
                    if probe is not None
                    else build_cli_oracle_page(spec, blobs)
                )
                oracle_result = validate_query_observation(
                    spec,
                    observation,
                    expected,
                    fixture_info,
                    blobs,
                )
                wall = wall_stats(observation["wall_samples_ns"])
                counters = dict(observation["counters"])
                # Ensure uniform counter keys with null for unavailable CLI fields.
                for key in COUNTER_FIELDS:
                    counters.setdefault(key, None)
                counters["hits_returned"] = len(observation["hits"])
                phase_ns = observation["phase_ns"]
                normal_wall = (
                    wall_stats(observation["normal_wall_samples_ns"])
                    if probe is not None
                    else None
                )
                overhead = (
                    observer_overhead_stats(
                        observation["normal_wall_samples_ns"],
                        observation["wall_samples_ns"],
                    )
                    if probe is not None
                    else None
                )
                public_runs = []
                for raw_run in observation["runs"]:
                    public_runs.append(
                        {
                            "run": raw_run["run"],
                            "wall_ns": raw_run["wall_ns"],
                            "normal_wall_ns": raw_run["normal_wall_ns"],
                            "phase_ns": raw_run["phase_ns"],
                            "phase_sum_ns": raw_run["phase_sum_ns"],
                            "counts": raw_run["counts"],
                            "outcome": raw_run["outcome"],
                            "hits_sha256": raw_run["hits_sha256"],
                            "oracle": raw_run["oracle"],
                        }
                    )
                query_report = {
                    "id": spec["id"],
                    "category": spec["category"],
                    "limit": int(spec["limit"]),
                    "timing_method": observation["timing_method"],
                    "measurement_order": observation["measurement_order"],
                    "repeats": int(args.repeats),
                    "warmup": int(args.warmup),
                    "wall_ns": wall,
                    "normal_wall_ns": normal_wall,
                    "observer_overhead": overhead,
                    "phase_ns": phase_ns,
                    "phase_sum_ns": observation["phase_sum_ns"],
                    "counters": counters,
                    "outcome": observation["outcome"],
                    "oracle": oracle_result,
                    "full_hits_sha256": observation["full_hits_sha256"],
                    "hits": [
                        {key: hit.get(key) for key in PUBLIC_HIT_KEYS}
                        for hit in observation["hits"]
                    ],
                    "runs": public_runs,
                }
                query_reports.append(query_report)
                if not oracle_result["passed"]:
                    size_oracle_ok = False
                if any(counters.get(key) is None for key in ("content_read_files", "content_read_bytes", "files_matched", "non_ascii_files", "non_ascii_superset_applied")):
                    size_counters_ok = False
                if phase_ns is None:
                    size_phase_ok = False
            size_report = {
                "files": size,
                "fixture": public_fixture_info(fixture_info),
                "index": {
                    "indexed_files": int(index_summary.get("files", size)),
                    "skipped_files": int(index_summary.get("skipped_files", 0)),
                    "symbols": int(index_summary.get("symbols", 0)),
                    "refs": int(index_summary.get("refs", 0)),
                    "index_files": int(index_files),
                    "index_bytes": int(index_bytes),
                    "format": int(index_summary.get("index_format", build_info["index_format"]))
                    if isinstance(index_summary.get("index_format"), int)
                    else int(build_info["index_format"]),
                },
                "queries": query_reports,
                "controls": {
                    "oracle_passed": bool(size_oracle_ok),
                    "phase_no_double_count": size_phase_ok,
                    "counters_consistent": bool(size_counters_ok),
                },
            }
            size_reports.append(size_report)
            all_oracle_ok = all_oracle_ok and size_oracle_ok
            all_counters_ok = all_counters_ok and size_counters_ok
            if probe is not None:
                phase_no_double_count = phase_no_double_count and bool(size_phase_ok)

        environment = collect_resources(work_root)
        environment["timing_method"] = (
            "probe_in_process" if probe is not None else "cli_process_wall"
        )
        reasons: list[str] = []
        if probe is None:
            reasons.append("phase_breakdown_unavailable")
            reasons.append("cli_fallback_includes_process_startup_wall")
        if not all_counters_ok:
            reasons.append("phase_counters_unavailable_in_cli_fallback")
        if not all_oracle_ok:
            reasons.append("oracle_failed")
        if probe is not None and phase_no_double_count is not True:
            reasons.append("phase_no_double_count_unverified")
        supported = (
            probe is not None
            and all_oracle_ok
            and all_counters_ok
            and phase_no_double_count is True
        )
        if not supported and not reasons:
            reasons.append("phase_counters_insufficient")
        attribution_status = (
            "counters_support_environment_diagnostic_attribution"
            if supported
            else "insufficient_to_attribute"
        )
        probe_report = {
            "used": probe is not None,
            "name": probe.name if probe is not None else None,
            "sha256": probe_sha256 if probe is not None else None,
            "build_info": copy.deepcopy(build_info) if probe is not None else None,
            "schema": PROBE_SCHEMA if probe is not None else None,
            "schema_version": PROBE_SCHEMA_VERSION if probe is not None else None,
            "measurement_order": MEASUREMENT_ORDER if probe is not None else None,
        }
        report = {
            "schema": SCHEMA,
            "schema_version": SCHEMA_VERSION,
            "kind": "public-environment-diagnostic",
            "binary": {
                "name": binary.name,
                "sha256": binary_sha256,
                "build_info": build_info,
            },
            "probe": probe_report,
            "environment": environment,
            "parameters": {
                "sizes": sizes,
                "seed": int(args.seed),
                "non_ascii_ratio": float(args.non_ascii_ratio),
                "repeats": int(args.repeats),
                "warmup": int(args.warmup),
                "probe_available": probe is not None,
                "query_ids": [spec["id"] for spec in FROZEN_QUERIES],
            },
            "sizes": size_reports,
            "attribution": {
                "status": attribution_status,
                "reasons": reasons,
                "explains_164": False,
                "scope": "public_synthetic_environment_diagnostic_only",
            },
            "phase_boundaries": copy.deepcopy(PHASE_BOUNDARIES),
            "limitations": list(LIMITATIONS),
            "controls": {
                "oracle_passed": bool(all_oracle_ok),
                "phase_no_double_count": phase_no_double_count,
                "counters_consistent": bool(all_counters_ok),
            },
        }
        forbidden = [
            str(work_root),
            str(repo_dir) if "repo_dir" in locals() else "",
            str(index_dir) if "index_dir" in locals() else "",
            str(binary.resolve().parent),
            str(probe.resolve()) if probe is not None else "",
        ] + [query_string(spec) for spec in FROZEN_QUERIES] + [
            spec["text"] for spec in FROZEN_QUERIES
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
        "--binary",
        default=os.environ.get("XREF_BIN", "target/release/xref"),
        help="xref binary built with `xref index` and `xref search` subcommands",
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
    parser.add_argument(
        "--probe",
        default="",
        help="explicit search_phase_probe executable (defaults to auto-discovery)",
    )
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
    except Exception as exc:  # pragma: no cover - defensive boundary
        payload = {
            "ok": False,
            "status": "failed",
            "schema": SCHEMA,
            "error": {"code": "internal_error", "message": type(exc).__name__},
        }
        sys.stdout.write(json.dumps(payload, ensure_ascii=True, indent=2) + "\n")
        return 1


if __name__ == "__main__":
    sys.exit(main())
