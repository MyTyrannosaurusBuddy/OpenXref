#!/usr/bin/env python3
"""Fixed-snapshot Android17 mount-owned basename cost A/B harness (#280).

Measurement/evidence only; does not change production routes, APIs, Rust,
Web, CLI, MCP, schema or index format.

Modes:
- `--preflight`: headroom + artifact identity/format/scale/read-only preflight;
  writes a strict allowlisted public preflight report and exits non-zero with a
  typed blocker when the existing authorized artifact is unavailable.
- `--fixture synthetic`: builds a public synthetic multi-mount Git fixture,
  indexes it once with a clean xref binary, runs paired alternating independent
  meter processes (baseline unscoped-only meter vs candidate mount-scoped
  meter), compares library load/query costs against an independent SQLite +
  manifest oracle, and writes a strict allowlisted public report.
- `--fixture authorized`: read-only reuse of the existing fixed Android17
  three-repo immutable format22 artifact (103,033 files / 2,866,954 symbols /
  19,139,032 refs / 3 mounts) with two exact-SHA clean release meter builds.
- `--verify-report PATH`: offline independent verifier for a measurement report
  (recomputes derived summaries/statistics/controls from public raw fields).
- `--verify-preflight-report PATH`: offline verifier for a preflight report.
- `--build-meters`: helper to clone two exact clean commits and build the
  baseline (unscoped-only) and candidate (mount-scoped) release meters.

Public output never contains private paths, repository/project/mount/basename
names, pins, source contents, rows, hosts or coordinates. Private evidence is
kept only outside the repository in the authorized environment.
"""

from __future__ import annotations

import argparse
import copy
import ctypes
import hashlib
import importlib.util
import json
import math
import os
import platform
import random
import re
import shutil
import sqlite3
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import queue
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parent

TOOL = "tools/bench-android17-basename-cost-ab.py"
SCHEMA = "openxref-android17-basename-cost-ab-v1"
SCHEMA_VERSION = 1
PREFLIGHT_SCHEMA = "openxref-android17-basename-cost-ab-preflight-v1"
PREFLIGHT_SCHEMA_VERSION = 1
KIND = "public-environment-diagnostic"
PREFLIGHT_KIND = "public-environment-preflight"
PRIVATE_SCHEMA = "openxref-android17-basename-cost-ab-private-evidence-v1"
METER_SOURCE = "tools/bench-android17-basename-cost-meter"
METER_MAIN = "src/main.rs"
METER_CARGO = "Cargo.toml"
METER_LOCK = "Cargo.lock"

BASELINE_COMMIT = "f5a7ebbc1470a1c96875d220c4167b64d894de9d"
CANDIDATE_COMMIT = "ef6fc9ad2625fa7683bac9f53893f736c8d6f211"
AUTHORIZED_VERSION = "0.1.0"
AUTHORIZED_INDEX_FORMAT = 22
AUTHORIZED_SNAPSHOT_AGGREGATE = {
    "files": 103033,
    "symbols": 2866954,
    "refs": 19139032,
    "mounts": 3,
}
FIXTURE_KINDS = ("public_synthetic_git_ab", "authorized_existing_fixed_snapshot")
MEASUREMENT_MODES = (
    "public_synthetic_method_validation",
    "authorized_existing_fixed_snapshot_measurement",
)
BASELINE_VARIANT = "baseline_unscoped_only"
CANDIDATE_VARIANT = "candidate_mount_scoped"
SIDES = ("baseline", "candidate")
PAIRED_LOAD_PAIRS = 3
QUERY_REPEATS_PER_PROCESS = 20
QUERY_SEED = 280280
FIXED_SYNTHETIC_SEED = 280280
SYNTHETIC_FIXTURE_IDENTITY_SHA256 = "6ce1bee7bf43565e3eae6328d8740088132b680021cd3022ba21ded716a6d067"
SYNTHETIC_FIXTURE_FILE_COUNT = 387
QUERY_CATEGORIES = (
    "cross_mount_high_frequency",
    "cross_mount_low_frequency",
    "single_mount",
    "no_match",
    "exact_k",
    "k_plus_1",
)
SYNTHETIC_REQUIRED_CATEGORIES = tuple(QUERY_CATEGORIES)
LIMIT_VALUES = (1, 20, 100)

MIN_DISK_FREE_BYTES = 1024 * 1024 * 1024
MIN_MEM_AVAILABLE_BYTES = 1024 * 1024 * 1024
MAX_METER_TIMEOUT_S = 600
MAX_XREF_TIMEOUT_S = 300
MAX_BUILD_TIMEOUT_S = 1800

PUBLIC_LIMITATIONS = [
    "Fixed existing Android17 three-repo immutable format22 snapshot (authorized) or public synthetic Git fixture (synthetic) only; not full Android17/Soong/deployment or general SLO evidence.",
    "Load/open and query latency are in-process xref-index library observations; they are not HTTP end-user latency or production SLO measurements.",
    "OS page cache is uncontrolled and not dropped; no cold-disk or controlled-warm-cache claim is made.",
    "DirectoryIndexStats values are in-memory capacity estimates, not process RSS/PSS; RSS/PSS are diagnostic OS observations and PSS may be unavailable on some platforms.",
    "The mount-scoped basename API exists only in the candidate; scoped latency is reported separately and is not compared against a nonexistent baseline scoped API.",
    "No production route/API/index format change, no index rebuild/capture for the authorized artifact, no cache drop or service tuning.",
]
PREFLIGHT_LIMITATIONS = [
    "Preflight only; no measurement was executed and no Android17 performance/memory claim is made.",
    "Only local environment headroom and explicitly provided existing artifact paths were inspected read-only; no new private environment or permission was accessed.",
    "If the existing authorized #146/#254 Android17 immutable artifact is unavailable locally, the real measurement remains blocked and no substitute corpus is used.",
]

STATS_COMMON_FIELDS = (
    "directory_nodes",
    "child_dir_links",
    "file_links",
    "estimated_heap_bytes",
    "basename_keys",
    "basename_file_links",
    "basename_estimated_heap_bytes",
    "basename_sorted_keys_estimated_heap_bytes",
    "directory_paths_sorted_estimated_heap_bytes",
)
STATS_SCOPED_FIELDS = (
    "mount_basename_keys",
    "mount_basename_file_links",
    "mount_basename_estimated_heap_bytes",
)
STATS_FIELDS = STATS_COMMON_FIELDS + STATS_SCOPED_FIELDS
MEMORY_FIELDS = ("rss_bytes", "peak_rss_bytes", "pss_bytes", "private_bytes")
WORK_UNSCOPED_FIELDS = (
    "algorithm",
    "bucket_lookups",
    "candidate_entries_accessed",
    "path_comparisons",
    "entries_returned",
)
WORK_SCOPED_FIELDS = (
    "algorithm",
    "selector_validation_probes",
    "mount_scope_lookups",
    "bucket_lookups",
    "ownership_checks",
    "candidate_entries_accessed",
    "path_comparisons",
    "entries_returned",
)
UNSCOPED_ALGORITHM = "sorted_basename_bucket_lookup"
SCOPED_ALGORITHM = "sorted_basename_mount_bucket_lookup"
SELECTOR_PROPOSAL_RULE = (
    "authorized evidence favors continuing HTTP/Web design only when all measurement controls pass, "
    "every scoped query p95_ns <= 2x the same-query max(unscoped baseline p95_ns, candidate p95_ns), "
    "candidate median load_elapsed_ns <= 1.5x baseline, and scoped mount_basename_estimated_heap_bytes "
    "<= 25% of baseline estimated_heap_bytes; otherwise the evidence does not establish benefit."
)
QUERY_ORDER_POLICY = (
    "outer interleaved orchestrator launches exactly one independent meter process at the real "
    "AB/BA/AB schedule position and waits for its exit before the next launch; each process runs "
    "one discarded warmup round before its own measured queries; measured samples iterate a "
    "deterministic cycle rotated by (pair_index + sample_index) % base_query_count, unscoped "
    "then all scoped mounts per base query; raw samples concatenated in actual launch/process order"
)
WARMUP_SCOPE = "each_independent_meter_process_warmup_before_its_measured_queries"
LAUNCH_TRANSCRIPT_SOURCE = "recorded_at_actual_meter_launch_call_monotonic_execution_index"
LOAD_BOUNDARY = (
    "Searcher::open_generation_immutable + directory_index_stats before the ready line; "
    "process_ready_elapsed_ns measured by the parent from process start to ready line"
)
STATISTICS_BASIS = "nearest-rank p50/p95 over raw ns samples; lower median; no sample filtering"
LAUNCH_TRANSCRIPT_KEYS = (
    "execution_index",
    "pair_index",
    "position_in_pair",
    "side",
    "reader_id",
)
EXTRA_LAUNCH_TRANSCRIPT_KEYS = (
    "execution_index",
    "pair_index",
    "side",
    "stage",
    "reader_id",
)
SCOPED_QUERY_ORDER_POLICY = (
    "candidate-only extra stage after paired common stage completion; each extra process runs "
    "one scoped warmup round before its scoped measured queries and typed controls; measured "
    "scoped queries iterate a deterministic cycle rotated by (pair_index + sample_index) % "
    "base_query_count over scoped mounts only; no unscoped request is mixed into this stage"
)

FORBIDDEN_PUBLIC_KEYS = {
    "path",
    "paths",
    "file_path",
    "repo",
    "repos",
    "project",
    "projects",
    "mount",
    "mount_name",
    "mounts_sorted",
    "basename",
    "query",
    "params",
    "pin",
    "snapshot",
    "snapshot_id",
    "url",
    "uri",
    "host",
    "hostname",
    "ip",
    "user",
    "username",
    "home",
    "root",
    "source",
    "source_root",
    "content",
    "entries",
    "rows",
    "response",
    "payload",
    "log",
    "logs",
    "stderr",
    "stdout",
    "command",
    "cmdline",
    "artifact_path",
    "index_path",
    "work_dir",
    "oracle",
    "oracle_text",
    "baseline_scoped_latency",
    "delta_vs_baseline_scoped",
}
FORBIDDEN_PATH_PATTERNS = (
    "/home/",
    "/users/",
    "/tmp/",
    "/var/",
    "/mnt/",
    "c:\\",
    "c:/",
    "d:\\",
    "d:/",
    "\\\\",
    "file://",
    "http://",
    "https://",
    "localhost",
    "127.0.0.1",
    "@",
)
FORBIDDEN_CACHE_CLAIMS = (
    "cold_disk",
    "cold-cache",
    "cold_cache",
    "controlled_warm",
    "production_slo",
    "slo_met",
)

# ---------------------------------------------------------------- generic helpers


class BenchError(Exception):
    def __init__(self, code: str, message: str):
        super().__init__(f"{code}: {message}")
        self.code = code
        self.message = message


def fail(code: str, message: str) -> None:
    raise BenchError(code, message)


def _is_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _is_number(value: Any) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(float(value))


def _hex64(value: Any) -> bool:
    return isinstance(value, str) and bool(re.fullmatch(r"[0-9a-f]{64}", value))


def _hex40(value: Any) -> bool:
    return isinstance(value, str) and bool(re.fullmatch(r"[0-9a-f]{40}", value))


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as handle:
        while True:
            chunk = handle.read(1024 * 1024)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def current_tool_sha256() -> str:
    data = Path(__file__).resolve().read_bytes().replace(b"\r\n", b"\n")
    return _sha256_bytes(data)


def meter_source_sha256(meter_dir: Path | None = None) -> str:
    base = Path(meter_dir) if meter_dir is not None else HERE / "bench-android17-basename-cost-meter"
    try:
        cargo = (base / METER_CARGO).read_bytes().replace(b"\r\n", b"\n")
        main = (base / METER_MAIN).read_bytes().replace(b"\r\n", b"\n")
    except OSError:
        fail("meter_source_missing", "meter source files are missing")
    return _sha256_bytes(cargo + b"\x00" + main)


def canonical_digest(obj: Any) -> str:
    data = json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=True).encode("utf-8")
    return _sha256_bytes(data)


def rows_digest(entries: list[dict[str, Any]]) -> str:
    rows = [
        {
            "file_id": entry.get("file_id"),
            "path": entry.get("path"),
            "lang": entry.get("lang"),
            "size": entry.get("size"),
            "mtime": entry.get("mtime"),
        }
        for entry in entries
    ]
    return canonical_digest(rows)


def nearest_rank(values: list[int], pct: int) -> int:
    if not values:
        fail("empty_samples", "cannot compute percentile over empty samples")
    ordered = sorted(values)
    rank = int(math.ceil(pct / 100.0 * len(ordered)))
    rank = max(1, min(len(ordered), rank))
    return int(ordered[rank - 1])


def latency_summary(samples: list[int]) -> dict[str, int]:
    return {
        "median_ns": nearest_rank(samples, 50),
        "p95_ns": nearest_rank(samples, 95),
    }


def ratio(num: int, den: int) -> float | None:
    if den <= 0:
        return None
    return round(float(num) / float(den), 6)


def median_int(values: list[int]) -> int:
    if not values:
        fail("empty_samples", "cannot compute median over empty samples")
    return nearest_rank(values, 50)


def _path_is_within(child: Path, parent: Path) -> bool:
    try:
        child.resolve().relative_to(parent.resolve())
        return True
    except (ValueError, OSError):
        return False


def is_windows_reserved_name(name: str) -> bool:
    base = name.rstrip(" .").split(".", 1)[0].upper()
    if base in {"CON", "PRN", "AUX", "NUL"}:
        return True
    return re.fullmatch(r"(COM|LPT)[1-9]", base) is not None


def output_guard(path_text: str, forbidden_roots: list[Path] | tuple[Path, ...] = ()) -> Path:
    if not isinstance(path_text, str) or not path_text or path_text == "-":
        fail("bad_arguments", "output path must be a new external file path")
    raw = Path(path_text)
    if str(raw) in ("", ".") or raw.name in ("", ".", ".."):
        fail("output_path_unsafe", "refusing invalid output path")
    for part in raw.parts:
        if part not in ("/", "\\", raw.anchor) and is_windows_reserved_name(part):
            fail("output_reserved_name", "refusing reserved Windows device file name")
    if os.path.lexists(str(raw)):
        if os.path.islink(str(raw)):
            fail("output_symlink", "refusing symlink output path")
        fail("output_exists", "refusing to overwrite an existing output path")
    if raw.is_symlink():
        fail("output_symlink", "refusing symlink output path")
    probe = raw.absolute()
    current = Path(probe.anchor) if probe.anchor else Path()
    parts = probe.parts[len(current.parts) if current.anchor else 0 :]
    for part in parts:
        current = current / part
        try:
            if os.path.islink(str(current)):
                fail("output_symlink", "refusing output path with symlink component")
            if current.exists() and current != probe and not current.is_dir():
                fail("output_parent_missing", "output ancestor is not a directory")
        except OSError:
            fail("output_path_unsafe", "unable to inspect output path")
    if not raw.parent.is_dir():
        fail("output_parent_missing", "output parent directory does not exist")
    resolved = raw.absolute().resolve()
    for root in forbidden_roots:
        if root is not None and _path_is_within(resolved, Path(root)):
            fail("output_inside_protected_tree", "refusing output inside protected artifact/source tree")
    return raw


def write_json_new(path: Path, obj: Any, *, private: bool = False) -> None:
    data = json.dumps(obj, ensure_ascii=True, indent=2) + "\n"
    mode = 0o600 if private else 0o644
    try:
        fd = os.open(str(path), os.O_WRONLY | os.O_CREAT | os.O_EXCL, mode)
    except FileExistsError:
        fail("output_exists", "refusing to overwrite an existing output path")
    except FileNotFoundError:
        fail("output_parent_missing", "output parent directory does not exist")
    except OSError:
        fail("output_path_unsafe", "unable to create output file")
    with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as handle:
        handle.write(data)


def environment_public() -> dict[str, Any]:
    system = platform.system()
    machine = platform.machine()
    arch_map = {"AMD64": "AMD64", "x86_64": "x86_64", "aarch64": "aarch64", "arm64": "arm64"}
    return {
        "os_family": system if system in ("Windows", "Linux", "Darwin") else system,
        "os_arch": arch_map.get(machine, machine),
        "python": platform.python_version(),
        "cpu_logical": int(os.cpu_count() or 1),
    }


def available_memory_bytes() -> int | None:
    if sys.platform.startswith("linux"):
        try:
            for line in Path("/proc/meminfo").read_text(encoding="utf-8").splitlines():
                if line.startswith("MemAvailable:"):
                    return int(line.split()[1]) * 1024
        except Exception:
            return None
    if sys.platform == "win32":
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

        try:
            status = MEMORYSTATUSEX()
            status.dwLength = ctypes.sizeof(MEMORYSTATUSEX)
            if ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status)) == 0:
                return None
            return int(status.ullAvailPhys)
        except Exception:
            return None
    return None


def disk_free_bytes(path: Path) -> int:
    try:
        return int(shutil.disk_usage(str(path)).free)
    except OSError:
        fail("disk_preflight_failed", "unable to measure free disk space")


def headroom_preflight(path: Path) -> dict[str, Any]:
    disk = disk_free_bytes(path)
    mem = available_memory_bytes()
    ok = disk >= MIN_DISK_FREE_BYTES and mem is not None and mem >= MIN_MEM_AVAILABLE_BYTES
    return {
        "disk_free_bytes": disk,
        "mem_available_bytes": mem,
        "min_disk_free_bytes": MIN_DISK_FREE_BYTES,
        "min_mem_available_bytes": MIN_MEM_AVAILABLE_BYTES,
        "headroom_ok": bool(ok),
        "headroom_basis": "os_host_free_disk_and_available_memory_only_not_artifact_size",
    }


def _validate_no_private_strings(value: Any, context: str = "report") -> None:
    """Structural scan for path/URL/host-like strings in public output."""
    if isinstance(value, dict):
        for key, inner in value.items():
            if not isinstance(key, str):
                fail("report_invalid", "non-string key")
            lowered = key.lower()
            if lowered in FORBIDDEN_PUBLIC_KEYS:
                fail("private_key_leak", f"forbidden public key in {context}: {key}")
            _validate_no_private_strings(inner, f"{context}.{key}")
    elif isinstance(value, list):
        for inner in value:
            _validate_no_private_strings(inner, context)
    elif isinstance(value, str):
        low = value.lower()
        for pattern in FORBIDDEN_PATH_PATTERNS:
            if pattern in low:
                fail("private_value_leak", f"forbidden path/URL-like value in public {context}")
        if re.search(r"[A-Za-z]:[\\/]", value) or value.startswith("/"):
            fail("private_value_leak", f"absolute-path-like value in public {context}")
        if len(value) > 512:
            fail("report_invalid", f"overlong public string in {context}")


def _redaction_scan(report: dict[str, Any], markers: list[str]) -> None:
    text = json.dumps(report, ensure_ascii=True, sort_keys=True)
    low = text.lower()
    for marker in markers:
        marker = str(marker)
        if len(marker) < 3:
            continue
        if marker in text:
            fail("redaction_self_check_failed", "private marker leaked into public report")
        if len(marker) >= 5 and marker.lower() in low:
            fail("redaction_self_check_failed", "private marker leaked into public report")
    for pattern in ("/home/", "/users/", "/tmp/", "/var/", "\\users\\", "c:\\", "c:/"):
        if pattern in low:
            fail("redaction_self_check_failed", "private path pattern in public report")


# ---------------------------------------------------------------- oracle


def validate_mount_path(mount: str) -> None:
    if not isinstance(mount, str) or not mount:
        fail("workspace_catalog_unsupported", "mount path is empty or not a string")
    if len(mount.encode("utf-8")) > 4096:
        fail("workspace_catalog_unsupported", "mount path is too long")
    if any(ord(ch) < 32 or ord(ch) == 127 for ch in mount):
        fail("workspace_catalog_unsupported", "mount path has control character")
    if mount.startswith("/") or mount.endswith("/") or "\\" in mount or ":" in mount:
        fail("workspace_catalog_unsupported", "mount path is not canonical relative")
    for segment in mount.split("/"):
        if segment in ("", ".", ".."):
            fail("workspace_catalog_unsupported", "mount path has empty or dot segment")


def read_index_manifest(index_dir: Path, pin: str | None = None) -> dict[str, Any]:
    index_dir = Path(index_dir)
    try:
        if index_dir.is_symlink() or not index_dir.is_dir():
            fail("artifact_invalid", "index directory missing or symlink")
        current_path = index_dir / "CURRENT"
        current = current_path.read_text(encoding="utf-8").strip()
    except BenchError:
        raise
    except OSError:
        fail("artifact_invalid", "unable to read index CURRENT")
    if not current:
        fail("artifact_invalid", "index CURRENT is empty")
    if pin is not None and current != pin:
        fail("artifact_pin_mismatch", "explicit pin does not equal CURRENT")
    generation = pin if pin is not None else current
    if not re.fullmatch(r"[A-Za-z0-9._-]+", generation) or generation in (".", ".."):
        fail("artifact_invalid", "generation id is not a safe component")
    gen_dir = index_dir / "generations" / generation
    manifest_path = gen_dir / "manifest.json"
    if not manifest_path.is_file() or manifest_path.is_symlink():
        fail("artifact_invalid", "generation manifest missing or symlink")
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except Exception:
        fail("artifact_invalid", "generation manifest is not valid JSON")
    if not isinstance(manifest, dict):
        fail("artifact_invalid", "manifest is not an object")
    if manifest.get("generation") != generation:
        fail("artifact_identity_mismatch", "manifest generation mismatch")
    if manifest.get("format") != AUTHORIZED_INDEX_FORMAT:
        fail("artifact_identity_mismatch", "manifest format is not 22")
    for key in ("files", "symbols", "refs"):
        if not _is_int(manifest.get(key)) or manifest[key] < 0:
            fail("artifact_identity_mismatch", "manifest aggregate counts missing")
    workspace = manifest.get("workspace_repositories")
    if not isinstance(workspace, dict):
        fail("workspace_mount_catalog_unsupported", "workspace_repositories missing")
    if (
        workspace.get("schema_version") != 1
        or workspace.get("kind") != "openxref-workspace-repositories"
        or workspace.get("mode") != "repo_manifest_mounts"
    ):
        fail("workspace_mount_catalog_unsupported", "workspace_repositories schema/kind/mode unsupported")
    repos = workspace.get("repositories")
    if not isinstance(repos, list) or not repos:
        fail("workspace_mount_catalog_unsupported", "workspace_repositories.repositories missing/empty")
    mounts: list[str] = []
    repo_counts: dict[str, int] = {}
    for entry in repos:
        if not isinstance(entry, dict):
            fail("workspace_mount_catalog_unsupported", "repository entry is not an object")
        mount = entry.get("mount")
        validate_mount_path(mount)
        if mount in repo_counts:
            fail("workspace_mount_catalog_unsupported", "duplicate mount")
        files = entry.get("files")
        if not _is_int(files) or files < 0:
            fail("workspace_mount_catalog_unsupported", "repository files count invalid")
        if not isinstance(entry.get("name"), str) or not entry["name"]:
            fail("workspace_mount_catalog_unsupported", "repository name missing")
        if "source_revision" not in entry:
            fail("workspace_mount_catalog_unsupported", "repository provenance missing")
        mounts.append(mount)
        repo_counts[mount] = int(files)
    sorted_mounts = sorted(mounts, key=lambda item: item.encode("utf-8"))
    if sorted_mounts != mounts:
        fail("workspace_mount_catalog_unsupported", "workspace repositories mounts are not sorted")
    selected_mounts: list[str] | None = None
    selection = workspace.get("selection")
    if selection is not None:
        if not isinstance(selection, dict):
            fail("workspace_mount_catalog_unsupported", "selection is not an object")
        if (
            selection.get("schema_version") != 1
            or selection.get("kind") != "openxref-manifest-mount-subset"
            or selection.get("mode") != "explicit_mounts"
        ):
            fail("workspace_mount_catalog_unsupported", "selection schema/kind/mode unsupported")
        raw_selected = selection.get("selected_mounts")
        if not isinstance(raw_selected, list) or not raw_selected:
            fail("workspace_mount_catalog_unsupported", "selection.selected_mounts missing/empty")
        for item in raw_selected:
            validate_mount_path(item)
        if raw_selected != sorted(raw_selected, key=lambda item: item.encode("utf-8")):
            fail("workspace_mount_catalog_unsupported", "selected_mounts not strictly sorted")
        if raw_selected != mounts:
            fail("workspace_mount_catalog_unsupported", "selected_mounts differ from repositories order")
        if selection.get("captured_files") != manifest.get("files"):
            fail("workspace_mount_catalog_unsupported", "selection captured_files mismatch")
        selected_mounts = list(raw_selected)
    sqlite_path = gen_dir / "index.sqlite"
    if not sqlite_path.is_file():
        fail("artifact_invalid", "generation SQLite missing")
    return {
        "generation": generation,
        "dir": index_dir,
        "gen_dir": gen_dir,
        "manifest": manifest,
        "sqlite_path": sqlite_path,
        "mounts": sorted_mounts,
        "repo_counts": repo_counts,
        "selected_mounts": selected_mounts,
        "selection_present": selected_mounts is not None,
        "aggregate": {
            "files": int(manifest["files"]),
            "symbols": int(manifest["symbols"]),
            "refs": int(manifest["refs"]),
            "mounts": len(sorted_mounts),
        },
    }


def longest_mount_owner(path: str, sorted_mounts: list[str]) -> str | None:
    best: str | None = None
    for mount in sorted_mounts:
        if path == mount or path.startswith(mount + "/"):
            if best is None or len(mount) > len(best):
                best = mount
    return best


def binary_search_probes(sorted_values: list[str], target: str) -> tuple[bool, int]:
    encoded = [item.encode("utf-8") for item in sorted_values]
    target_bytes = target.encode("utf-8")
    lo = 0
    hi = len(encoded)
    probes = 0
    while lo < hi:
        mid = lo + (hi - lo) // 2
        probes += 1
        if encoded[mid] < target_bytes:
            lo = mid + 1
        elif encoded[mid] > target_bytes:
            hi = mid
        else:
            return True, probes
    return False, probes


def max_probes_per_search(mount_count: int) -> int:
    if mount_count <= 0:
        return 0
    return int(math.floor(math.log2(mount_count))) + 1


def selector_probes_expected(
    mount: str,
    mounts_sorted: list[str],
    selected_sorted: list[str] | None,
) -> tuple[str | None, int]:
    probes = 0
    if selected_sorted is not None:
        found, count = binary_search_probes(selected_sorted, mount)
        probes += count
        if not found:
            return ("MountNotInCapturedSelection", probes)
    found, count = binary_search_probes(mounts_sorted, mount)
    probes += count
    if not found:
        return ("UnknownMount", probes)
    return (None, probes)


class Oracle:
    def __init__(self, meta: dict[str, Any], file_rows: list[dict[str, Any]]):
        self.meta = meta
        self.pin = meta["generation"]
        self.mounts = list(meta["mounts"])
        self.selected_mounts = meta["selected_mounts"]
        self.selection_present = bool(meta["selection_present"])
        self.file_rows = file_rows
        self.total_files = len(file_rows)
        self.non_empty_path_files = 0
        self.mount_owned_files = 0
        self.basename_map: dict[str, list[dict[str, Any]]] = {}
        self.scoped_map: dict[tuple[str, str], list[dict[str, Any]]] = {}
        mount_counts: dict[str, int] = {mount: 0 for mount in self.mounts}
        for row in file_rows:
            path = row["path"]
            if not isinstance(path, str) or path == "":
                continue
            self.non_empty_path_files += 1
            basename = path.rsplit("/", 1)[-1]
            self.basename_map.setdefault(basename, []).append(row)
            owner = longest_mount_owner(path, self.mounts)
            if owner is not None:
                self.mount_owned_files += 1
                mount_counts[owner] += 1
                self.scoped_map.setdefault((owner, basename), []).append(row)
        for rows in self.basename_map.values():
            rows.sort(key=lambda r: (r["path"].encode("utf-8"), r["file_id"]))
        for rows in self.scoped_map.values():
            rows.sort(key=lambda r: (r["path"].encode("utf-8"), r["file_id"]))
        for mount, expected in meta["repo_counts"].items():
            if mount_counts.get(mount, 0) != expected:
                fail("artifact_identity_mismatch", "manifest mount file count differs from SQLite ownership")
        self.distinct_mount_basename_pairs = len(self.scoped_map)
        self.mount_counts = mount_counts
        self.manifest_aggregate = meta["aggregate"]
        if self.manifest_aggregate["files"] != self.total_files:
            fail("artifact_identity_mismatch", "manifest files count differs from SQLite rows")

    def mount_counts_for_basename(self, basename: str) -> dict[str, int]:
        counts: dict[str, int] = {}
        for mount in self.mounts:
            rows = self.scoped_map.get((mount, basename))
            if rows:
                counts[mount] = len(rows)
        return counts

    def unowned_matches_for_basename(self, basename: str) -> int:
        count = 0
        for row in self.basename_map.get(basename, []):
            if longest_mount_owner(row["path"], self.mounts) is None:
                count += 1
        return count

    def unscoped_expected(self, basename: str, limit: int) -> dict[str, Any]:
        rows = self.basename_map.get(basename, [])
        returned = rows[:limit]
        truncated = len(rows) > limit
        work = {
            "algorithm": UNSCOPED_ALGORITHM,
            "bucket_lookups": 1,
            "candidate_entries_accessed": min(len(rows), limit + 1),
            "path_comparisons": 0,
            "entries_returned": len(returned),
        }
        return {
            "entries": returned,
            "rows_sha256": rows_digest(returned),
            "truncated": truncated,
            "work": work,
            "total": len(rows),
            "mount_spread": len(self.mount_counts_for_basename(basename)),
            "max_mount_matches": max(self.mount_counts_for_basename(basename).values(), default=0),
        }

    def scoped_expected(self, mount: str, basename: str, limit: int) -> dict[str, Any]:
        expected_error, probes = selector_probes_expected(mount, self.mounts, self.selected_mounts)
        if expected_error is not None:
            fail("oracle_invalid_mount", "scoped expected requested an unknown mount")
        rows = self.scoped_map.get((mount, basename), [])
        returned = rows[:limit]
        truncated = len(rows) > limit
        work = {
            "algorithm": SCOPED_ALGORITHM,
            "selector_validation_probes": probes,
            "mount_scope_lookups": 1,
            "bucket_lookups": 1,
            "ownership_checks": 0,
            "candidate_entries_accessed": min(len(rows), limit + 1),
            "path_comparisons": 0,
            "entries_returned": len(returned),
        }
        return {
            "entries": returned,
            "rows_sha256": rows_digest(returned),
            "truncated": truncated,
            "work": work,
            "total": len(rows),
        }

    def oracle_counts(self) -> dict[str, int]:
        return {
            "total_files": self.total_files,
            "non_empty_path_files": self.non_empty_path_files,
            "mount_owned_non_empty_path_files": self.mount_owned_files,
            "distinct_mount_basename_pairs": self.distinct_mount_basename_pairs,
        }

    def public_metadata_digest(self) -> str:
        # Digest binds exact file rows and manifest identity without exposing names.
        public_rows = [
            [row["file_id"], row["path"], row["lang"], row["size"], row["mtime"]]
            for row in self.file_rows
        ]
        return canonical_digest(
            {
                "mounts": self.mounts,
                "selected_mounts": self.selected_mounts,
                "rows": public_rows,
                "aggregate": self.manifest_aggregate,
            }
        )


def load_oracle(index_dir: Path, pin: str | None = None) -> tuple[Oracle, dict[str, Any]]:
    meta = read_index_manifest(index_dir, pin)
    sqlite_path = meta["sqlite_path"]
    uri = "file:" + sqlite_path.resolve().as_posix() + "?mode=ro&immutable=1"
    try:
        conn = sqlite3.connect(uri, uri=True)
    except sqlite3.Error:
        fail("artifact_invalid", "unable to open SQLite read-only immutable")
    try:
        conn.execute("PRAGMA query_only = ON")
        rows = conn.execute(
            "SELECT id, path, lang, size, mtime FROM files ORDER BY id"
        ).fetchall()
    except sqlite3.Error:
        fail("artifact_invalid", "unable to read files table read-only")
    finally:
        conn.close()
    file_rows = [
        {
            "file_id": int(row[0]),
            "path": str(row[1]),
            "lang": str(row[2]),
            "size": int(row[3]),
            "mtime": int(row[4]),
        }
        for row in rows
    ]
    return Oracle(meta, file_rows), meta


def choose_query_plan(oracle: Oracle) -> dict[str, Any]:
    """Pre-define the query plan from frozen SQLite metadata only (never responses)."""
    basenames = sorted(oracle.basename_map.keys(), key=lambda item: item.encode("utf-8"))
    spread: dict[str, dict[str, int]] = {
        base: oracle.mount_counts_for_basename(base) for base in basenames
    }
    cross = [base for base in basenames if len(spread[base]) >= 2]
    single = [base for base in basenames if len(spread[base]) == 1]
    queries: list[dict[str, Any]] = []
    used_bases: set[str] = set()

    def add_query(category: str, basename: str, limit: int) -> None:
        queries.append({"category": category, "basename": basename, "limit": limit})

    high = None
    if cross:
        high = max(cross, key=lambda b: (len(oracle.basename_map[b]), -int.from_bytes(hashlib.sha256(b.encode()).digest()[:8], "big")))
        used_bases.add(high)
        for limit in (1, 20, 100):
            add_query("cross_mount_high_frequency", high, limit)
    low = None
    low_candidates = [b for b in cross if b != high]
    if low_candidates:
        low = min(
            low_candidates,
            key=lambda b: (len(oracle.basename_map[b]), b.encode("utf-8")),
        )
    elif cross:
        low = high
    if low is not None:
        add_query("cross_mount_low_frequency", low, 20)
        used_bases.add(low)
    single_choice = None
    if single:
        single_choice = max(
            single,
            key=lambda b: (len(oracle.basename_map[b]), -int.from_bytes(hashlib.sha256(b.encode()).digest()[:8], "big")),
        )
        add_query("single_mount", single_choice, 20)
        used_bases.add(single_choice)
    no_match = "__openxref_280_no_match__"
    suffix = 0
    while no_match in oracle.basename_map:
        suffix += 1
        no_match = f"__openxref_280_no_match_{suffix}__"
    add_query("no_match", no_match, 20)

    missing: list[str] = []
    exact_present: list[int] = []
    over_present: list[int] = []
    # Pick one deterministic scoped bucket for each existing exact K and K+1.
    pairs = sorted(
        oracle.scoped_map.keys(),
        key=lambda item: (item[0].encode("utf-8"), item[1].encode("utf-8")),
    )
    for k in LIMIT_VALUES:
        exact = [pair for pair in pairs if len(oracle.scoped_map[pair]) == k]
        exact_pref = [pair for pair in exact if pair[1] not in used_bases] or exact
        if exact_pref:
            _, base = exact_pref[0]
            add_query("exact_k", base, k)
            used_bases.add(base)
            exact_present.append(k)
        else:
            missing.append(f"exact_k_{k}")
        over = [pair for pair in pairs if len(oracle.scoped_map[pair]) == k + 1]
        over_pref = [pair for pair in over if pair[1] not in used_bases] or over
        if over_pref:
            _, base = over_pref[0]
            add_query("k_plus_1", base, k)
            used_bases.add(base)
            over_present.append(k)
        else:
            missing.append(f"k_plus_1_{k}")
    if high is None:
        missing.append("cross_mount_high_frequency")
    if low is None:
        missing.append("cross_mount_low_frequency")
    if single_choice is None:
        missing.append("single_mount")
    covered_limits = {q["limit"] for q in queries}
    for k in LIMIT_VALUES:
        if k not in covered_limits:
            missing.append(f"limit_{k}")
    categories_present = sorted({q["category"] for q in queries}, key=lambda x: QUERY_CATEGORIES.index(x))
    missing_categories = [c for c in QUERY_CATEGORIES if c not in categories_present]
    return {
        "base_queries": queries,
        "missing_categories": missing_categories,
        "missing_detail": sorted(missing),
        "exact_k_limits_present": exact_present,
        "k_plus_1_limits_present": over_present,
    }


# ---------------------------------------------------------------- meter execution


def meter_print_build_info(meter: Path) -> dict[str, Any]:
    if not meter.is_file():
        fail("meter_missing", "meter binary is missing")
    try:
        proc = subprocess.run(
            [str(meter), "--print-build-info"],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=30,
        )
    except (OSError, subprocess.TimeoutExpired):
        fail("meter_identity_failed", "unable to execute meter build-info")
    if proc.returncode != 0:
        fail("meter_identity_failed", "meter build-info exited non-zero")
    try:
        payload = json.loads(proc.stdout.strip())
    except Exception:
        fail("meter_identity_failed", "meter build-info output is not JSON")
    library = payload.get("library") if isinstance(payload, dict) else None
    if not isinstance(library, dict):
        fail("meter_identity_failed", "meter build-info library block missing")
    return {
        "meter_package": payload.get("meter_package"),
        "meter_version": payload.get("meter_version"),
        "supports_mount_scoped": payload.get("supports_mount_scoped"),
        "version": library.get("version"),
        "commit": library.get("commit"),
        "dirty": library.get("dirty"),
        "index_format": library.get("index_format"),
        "meter_sha256": _sha256_file(meter),
    }


def validate_meter_identity(
    info: dict[str, Any],
    side: str,
    *,
    expected_commit: str | None = None,
    expect_scoped: bool,
) -> None:
    if info.get("meter_package") != "xref-basename-cost-meter":
        fail("meter_identity_mismatch", f"{side} meter package mismatch")
    if info.get("meter_version") != "0.1.0":
        fail("meter_identity_mismatch", f"{side} meter version mismatch")
    if info.get("supports_mount_scoped") is not expect_scoped:
        fail("meter_identity_mismatch", f"{side} meter mount_scoped variant mismatch")
    if info.get("version") != AUTHORIZED_VERSION or info.get("index_format") != AUTHORIZED_INDEX_FORMAT:
        fail("meter_identity_mismatch", f"{side} library version/index_format mismatch")
    if info.get("dirty") != "false":
        fail("meter_identity_mismatch", f"{side} meter library build is dirty or unknown")
    if not _hex40(info.get("commit")):
        fail("meter_identity_mismatch", f"{side} meter code commit is invalid")
    if expected_commit is not None and info.get("commit") != expected_commit:
        fail("meter_identity_mismatch", f"{side} meter code commit does not match expected exact SHA")
    if not _hex64(info.get("meter_sha256")):
        fail("meter_identity_mismatch", f"{side} meter SHA-256 invalid")


def _read_line_with_timeout(stream: Any, timeout: float) -> str:
    result: queue.Queue[str | None] = queue.Queue(maxsize=1)

    def reader() -> None:
        try:
            result.put(stream.readline())
        except Exception:
            result.put(None)

    thread = threading.Thread(target=reader, daemon=True)
    thread.start()
    try:
        line = result.get(timeout=timeout)
    except queue.Empty:
        fail("meter_timeout", "meter did not emit ready line before timeout")
    if line is None:
        fail("meter_failed", "meter output closed before ready line")
    return line


def run_meter_process(
    meter: Path,
    index_dir: Path,
    pin: str,
    queries: list[dict[str, Any]],
    *,
    stage: str | None = None,
    timeout_s: float = MAX_METER_TIMEOUT_S,
) -> dict[str, Any]:
    env = os.environ.copy()
    if stage is not None:
        env["OPENXREF_BENCH_METER_STAGE"] = stage
    t0 = time.perf_counter_ns()
    try:
        proc = subprocess.Popen(
            [str(meter), "--index", str(index_dir), "--generation", pin],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            encoding="utf-8",
            errors="replace",
            env=env,
        )
    except OSError:
        fail("meter_failed", "unable to start meter process")
    assert proc.stdout is not None and proc.stdin is not None
    try:
        ready_line = _read_line_with_timeout(proc.stdout, timeout_s)
    except BenchError:
        try:
            proc.kill()
        except Exception:
            pass
        raise
    t_ready = time.perf_counter_ns()
    try:
        ready = json.loads(ready_line)
    except Exception:
        try:
            proc.kill()
        except Exception:
            pass
        fail("meter_failed", "meter ready line is not JSON")
    try:
        proc.stdin.write(json.dumps({"queries": queries}, ensure_ascii=True))
        proc.stdin.close()
    except OSError:
        try:
            proc.kill()
        except Exception:
            pass
        fail("meter_failed", "unable to send query batch to meter")
    # Read remaining lines (exactly one results line expected) in a bounded way.
    remaining: list[str] = []
    read_done = threading.Event()

    def read_rest() -> None:
        try:
            for line in proc.stdout:
                remaining.append(line)
        finally:
            read_done.set()

    reader = threading.Thread(target=read_rest, daemon=True)
    reader.start()
    try:
        code = proc.wait(timeout=timeout_s)
    except subprocess.TimeoutExpired:
        try:
            proc.kill()
        except Exception:
            pass
        fail("meter_timeout", "meter process exceeded timeout")
    t_end = time.perf_counter_ns()
    if not read_done.wait(timeout=5.0):
        try:
            proc.kill()
        except Exception:
            pass
        fail("meter_failed", "meter output did not close after exit")
    if code != 0:
        fail("meter_failed", "meter process exited non-zero")
    lines = [line for line in remaining if line.strip()]
    if len(lines) != 1:
        fail("meter_failed", "meter did not emit exactly one results line")
    try:
        results_payload = json.loads(lines[0])
    except Exception:
        fail("meter_failed", "meter results line is not JSON")
    if ready.get("event") != "ready" or results_payload.get("event") != "results":
        fail("meter_failed", "meter event boundaries invalid")
    return {
        "ready": ready,
        "results_payload": results_payload,
        "process_ready_elapsed_ns": int(t_ready - t0),
        "total_process_elapsed_ns": int(t_end - t0),
    }


def _validate_memory_obj(obj: Any, context: str) -> dict[str, Any]:
    if not isinstance(obj, dict) or set(obj.keys()) != set(MEMORY_FIELDS):
        fail("report_invalid", f"memory shape invalid in {context}")
    for field in MEMORY_FIELDS:
        value = obj[field]
        if value is not None and (not _is_int(value) or value < 0):
            fail("report_invalid", f"memory value invalid in {context}")
    if obj["pss_bytes"] is None:
        pass
    if obj["rss_bytes"] is not None and obj["peak_rss_bytes"] is not None:
        if obj["peak_rss_bytes"] < obj["rss_bytes"]:
            fail("report_invalid", f"peak RSS below current RSS in {context}")
    return obj


def _validate_stats_obj(obj: Any, side: str) -> dict[str, Any]:
    if not isinstance(obj, dict) or set(obj.keys()) != set(STATS_FIELDS):
        fail("report_invalid", f"directory_index_stats shape invalid for {side}")
    for field in STATS_COMMON_FIELDS:
        if not _is_int(obj[field]) or obj[field] < 0:
            fail("report_invalid", f"directory_index_stats {field} invalid for {side}")
    if side == "baseline":
        for field in STATS_SCOPED_FIELDS:
            if obj[field] is not None:
                fail("report_invalid", "baseline scoped stats fields must be null/unsupported")
    else:
        for field in STATS_SCOPED_FIELDS:
            if not _is_int(obj[field]) or obj[field] < 0:
                fail("report_invalid", f"candidate scoped stats field {field} must be non-negative int")
    return obj


def _meter_work_unscoped(result: dict[str, Any]) -> dict[str, Any]:
    return {key: result["work"][key] for key in WORK_UNSCOPED_FIELDS}


def _meter_work_scoped(result: dict[str, Any]) -> dict[str, Any]:
    return {key: result["work"][key] for key in WORK_SCOPED_FIELDS}


def _validate_ready(
    ready: Any,
    side: str,
    pin: str,
    oracle: Oracle,
    expected_commit: str | None,
    expect_scoped: bool,
) -> dict[str, Any]:
    if not isinstance(ready, dict):
        fail("meter_failed", "ready payload is not object")
    if ready.get("loaded_snapshot_id") != pin or ready.get("loaded_snapshot_matches_requested") is not True:
        fail("meter_pin_mismatch", "meter loaded snapshot does not match explicit pin")
    library = ready.get("library")
    if not isinstance(library, dict):
        fail("meter_identity_mismatch", "ready library build info missing")
    if ready.get("supports_mount_scoped") is not expect_scoped:
        fail("meter_identity_mismatch", "ready meter variant mismatch")
    if library.get("version") != AUTHORIZED_VERSION or library.get("index_format") != AUTHORIZED_INDEX_FORMAT:
        fail("meter_identity_mismatch", "ready library version/index_format mismatch")
    if library.get("dirty") != "false" or not _hex40(library.get("commit")):
        fail("meter_identity_mismatch", "ready library build dirty/commit invalid")
    if expected_commit is not None and library.get("commit") != expected_commit:
        fail("meter_identity_mismatch", "ready library commit mismatch")
    if ready.get("file_count") != oracle.total_files:
        fail("meter_file_count_mismatch", "meter file count differs from oracle/artifact")
    load_ns = ready.get("load_elapsed_ns")
    if not _is_int(load_ns) or load_ns <= 0:
        fail("meter_failed", "load_elapsed_ns invalid")
    memory_start = _validate_memory_obj(ready.get("memory_start"), "memory_start")
    memory_after = _validate_memory_obj(ready.get("memory_after_load"), "memory_after_load")
    stats = _validate_stats_obj(ready.get("directory_index_stats"), side)
    if ready.get("directory_index_stats_kind") != "in_memory_capacity_estimate_not_process_memory":
        fail("report_invalid", "stats kind not disclosed")
    return {
        "library": library,
        "load_elapsed_ns": load_ns,
        "memory_start": memory_start,
        "memory_after_load": memory_after,
        "stats": stats,
    }


def _public_query_sequence(queries: list[dict[str, Any]]) -> list[dict[str, Any]]:
    return [
        {"id": query["id"], "kind": query["kind"], "limit": query["limit"]}
        for query in queries
    ]


def expected_unscoped_public_sequence(limits: list[int], pair_index: int) -> list[dict[str, Any]]:
    sequence: list[dict[str, Any]] = []
    for qi, limit in enumerate(limits):
        sequence.append({"id": f"warmup-u-{qi}", "kind": "unscoped", "limit": limit})
    for sample_index in range(QUERY_REPEATS_PER_PROCESS):
        n = len(limits)
        for offset in range(n):
            qi = (pair_index + sample_index + offset) % n
            sequence.append(
                {
                    "id": f"m-u-{qi}-{sample_index}",
                    "kind": "unscoped",
                    "limit": limits[qi],
                }
            )
    return sequence


def expected_scoped_public_sequence(
    limits: list[int],
    mount_count: int,
    pair_index: int,
) -> list[dict[str, Any]]:
    sequence: list[dict[str, Any]] = []
    for qi, limit in enumerate(limits):
        for mi in range(mount_count):
            sequence.append(
                {"id": f"warmup-s-{qi}-{mi}", "kind": "scoped", "limit": limit}
            )
    for sample_index in range(QUERY_REPEATS_PER_PROCESS):
        n = len(limits)
        for offset in range(n):
            qi = (pair_index + sample_index + offset) % n
            for mi in range(mount_count):
                sequence.append(
                    {
                        "id": f"m-s-{qi}-{mi}-{sample_index}",
                        "kind": "scoped",
                        "limit": limits[qi],
                    }
                )
    for cid, limit in (
        ("c-wrong-pin", 20),
        ("c-unknown-mount", 20),
        ("c-empty-mount", 20),
        ("c-invalid-mount", 20),
        ("c-invalid-limit", 0),
    ):
        sequence.append({"id": cid, "kind": "scoped", "limit": limit})
    return sequence


def build_unscoped_query_batch(
    plan: dict[str, Any],
    pair_index: int,
) -> tuple[list[dict[str, Any]], dict[str, Any]]:
    """Common first-stage batch: identical unscoped-only warmup + measured sequence."""
    base_queries = plan["base_queries"]
    queries: list[dict[str, Any]] = []
    descriptor: dict[str, Any] = {"unscoped_ids": {}, "warmup_ids": set()}
    for qi, base in enumerate(base_queries):
        qid = f"warmup-u-{qi}"
        queries.append(
            {
                "id": qid,
                "kind": "unscoped",
                "basename": base["basename"],
                "limit": base["limit"],
            }
        )
        descriptor["warmup_ids"].add(qid)
    for sample_index in range(QUERY_REPEATS_PER_PROCESS):
        n = len(base_queries)
        for offset in range(n):
            qi = (pair_index + sample_index + offset) % n
            base = base_queries[qi]
            qid = f"m-u-{qi}-{sample_index}"
            queries.append(
                {
                    "id": qid,
                    "kind": "unscoped",
                    "basename": base["basename"],
                    "limit": base["limit"],
                }
            )
            descriptor["unscoped_ids"][qid] = (qi, sample_index)
    return queries, descriptor


def build_scoped_query_batch(
    plan: dict[str, Any],
    oracle: Oracle,
    pin: str,
    pair_index: int,
) -> tuple[list[dict[str, Any]], dict[str, Any]]:
    """Candidate-only extra-stage batch: scoped queries and typed controls only."""
    base_queries = plan["base_queries"]
    mounts = sorted(oracle.mounts, key=lambda item: item.encode("utf-8"))
    queries: list[dict[str, Any]] = []
    descriptor: dict[str, Any] = {
        "scoped_ids": {},
        "warmup_ids": set(),
        "control_ids": {},
    }
    for qi, base in enumerate(base_queries):
        for mi, mount in enumerate(mounts):
            qid = f"warmup-s-{qi}-{mi}"
            queries.append(
                {
                    "id": qid,
                    "kind": "scoped",
                    "mount": mount,
                    "basename": base["basename"],
                    "limit": base["limit"],
                }
            )
            descriptor["warmup_ids"].add(qid)
    for sample_index in range(QUERY_REPEATS_PER_PROCESS):
        n = len(base_queries)
        for offset in range(n):
            qi = (pair_index + sample_index + offset) % n
            base = base_queries[qi]
            for mi, mount in enumerate(mounts):
                sid = f"m-s-{qi}-{mi}-{sample_index}"
                queries.append(
                    {
                        "id": sid,
                        "kind": "scoped",
                        "mount": mount,
                        "basename": base["basename"],
                        "limit": base["limit"],
                    }
                )
                descriptor["scoped_ids"][sid] = (qi, mi, sample_index)
    first_mount = mounts[0]
    first_base = base_queries[0]["basename"]
    wrong_pin = "wrong-pin-280-" + hashlib.sha256(pin.encode("utf-8")).hexdigest()[:12]
    unknown_mount = "zzz-unknown-mount-280"
    suffix = 0
    while unknown_mount in mounts:
        suffix += 1
        unknown_mount = f"zzz-unknown-mount-280-{suffix}"
    control_specs = {
        "wrong_pin": {
            "id": "c-wrong-pin",
            "kind": "scoped",
            "mount": first_mount,
            "basename": first_base,
            "limit": 20,
            "requested_pin": wrong_pin,
        },
        "unknown_mount": {
            "id": "c-unknown-mount",
            "kind": "scoped",
            "mount": unknown_mount,
            "basename": first_base,
            "limit": 20,
        },
        "empty_mount": {
            "id": "c-empty-mount",
            "kind": "scoped",
            "mount": "",
            "basename": first_base,
            "limit": 20,
        },
        "invalid_mount": {
            "id": "c-invalid-mount",
            "kind": "scoped",
            "mount": "invalid/../mount",
            "basename": first_base,
            "limit": 20,
        },
        "invalid_limit": {
            "id": "c-invalid-limit",
            "kind": "scoped",
            "mount": first_mount,
            "basename": first_base,
            "limit": 0,
        },
    }
    for name, spec in control_specs.items():
        queries.append(spec)
        descriptor["control_ids"][name] = spec["id"]
    descriptor["control_private"] = {
        "first_mount": first_mount,
        "wrong_pin": wrong_pin,
        "unknown_mount": unknown_mount,
    }
    return queries, descriptor


def _index_immutable_entries(index_dir: Path) -> list[tuple[Path, str]]:
    index_dir = Path(index_dir)
    entries: list[tuple[Path, str]] = []
    current = index_dir / "CURRENT"
    if not current.is_file() or current.is_symlink():
        fail("artifact_invalid", "CURRENT missing or symlink")
    entries.append((current, "CURRENT"))
    generations = index_dir / "generations"
    if not generations.is_dir() or generations.is_symlink():
        fail("artifact_invalid", "generations directory missing or symlink")
    for dirpath, dirnames, filenames in os.walk(generations, followlinks=False):
        dirnames.sort()
        filenames.sort()
        base = Path(dirpath)
        for dirname in dirnames:
            if (base / dirname).is_symlink():
                fail("reader_not_independent", "index contains symlinked directory")
        for filename in filenames:
            path = base / filename
            if path.is_symlink():
                fail("reader_not_independent", "index contains symlinked file")
            rel = path.relative_to(generations).as_posix()
            entries.append((path, rel))
    return entries


def immutable_index_fingerprint(index_dir: Path) -> dict[str, Any]:
    entries: list[dict[str, Any]] = []
    for path, rel in _index_immutable_entries(index_dir):
        name = path.name
        if name == "index.sqlite-shm":
            continue
        try:
            size = int(path.stat().st_size)
            digest = _sha256_file(path)
        except OSError:
            fail("artifact_invalid", "unable to fingerprint index file")
        entries.append({"rel": rel, "size": size, "sha256": digest})
    entries.sort(key=lambda item: item["rel"].encode("utf-8"))
    return {"entries": entries}


def fingerprint_digest(fp: dict[str, Any]) -> str:
    return canonical_digest(fp)


def validate_reader_layout(source: Path, copies: dict[str, Path]) -> dict[str, bool]:
    paths = {"source": Path(source), **{k: Path(v) for k, v in copies.items()}}
    for name, path in paths.items():
        if path.is_symlink() or not path.is_dir():
            fail("reader_not_independent", "source and reader copies must be real directories")
    resolved = {name: path.resolve() for name, path in paths.items()}
    if len(set(resolved.values())) != len(paths):
        fail("reader_not_independent", "source and reader copies must be distinct")
    for a in resolved:
        for b in resolved:
            if a != b and _path_is_within(resolved[a], resolved[b]):
                fail("reader_not_independent", "source and reader copies must not be nested")
    inode_owners: dict[tuple[int, int], str] = {}
    for name, path in paths.items():
        for file_path, _rel in _index_immutable_entries(path):
            try:
                st = file_path.stat()
            except OSError:
                fail("artifact_invalid", "unable to stat index file")
            key = (int(getattr(st, "st_dev", 0)), int(getattr(st, "st_ino", 0)))
            owner = inode_owners.get(key)
            if owner is not None and owner != name:
                fail("reader_shared_hardlink", "source/reader copies share an underlying immutable file")
            inode_owners[key] = name
    return {
        "reader_copies_realpath_distinct": True,
        "reader_no_shared_hardlinks": True,
        "reader_copies_independent": True,
    }


def _validate_side_identity_section(side: str, info: dict[str, Any], fixture_kind: str) -> None:
    _v_exact(
        info,
        {
            "code_commit",
            "version",
            "index_format",
            "dirty",
            "meter_sha256",
            "meter_variant",
            "meter_features",
            "supports_mount_scoped",
            "build_tree_clean",
        },
        f"{side}_identity",
    )
    expected_variant = BASELINE_VARIANT if side == "baseline" else CANDIDATE_VARIANT
    if info.get("meter_variant") != expected_variant:
        fail("wrong_ab", "side meter variant mismatch")
    if info.get("supports_mount_scoped") is not (side == "candidate"):
        fail("wrong_ab", "side scoped support flag mismatch")
    if info.get("build_tree_clean") is not True:
        fail("wrong_ab", "build_tree_clean must be true")
    if info.get("dirty") != "false":
        fail("wrong_build", "side build dirty must be false")
    if info.get("version") != AUTHORIZED_VERSION or info.get("index_format") != AUTHORIZED_INDEX_FORMAT:
        fail("wrong_build", "side version/index_format mismatch")
    if not _hex40(info.get("code_commit")):
        fail("wrong_build", "side code commit invalid")
    if not _hex64(info.get("meter_sha256")):
        fail("wrong_build", "side meter sha invalid")
    if fixture_kind == "authorized_existing_fixed_snapshot":
        expected_commit = BASELINE_COMMIT if side == "baseline" else CANDIDATE_COMMIT
        if info.get("code_commit") != expected_commit:
            fail("wrong_sha", "authorized side code commit is not the fixed exact SHA")
        if info.get("meter_features") != ([] if side == "baseline" else ["mount_scoped"]):
            fail("wrong_ab", "authorized side meter feature set mismatch")
    else:
        if info.get("meter_features") != ([] if side == "baseline" else ["mount_scoped"]):
            fail("wrong_ab", "synthetic side meter feature set mismatch")
        if info.get("code_commit") in ("0" * 40, ""):
            fail("wrong_sha", "zero placeholder commit rejected")


# ---------------------------------------------------------------- public report construction


def _query_order_public() -> list[list[str]]:
    orders = []
    for pair in range(PAIRED_LOAD_PAIRS):
        orders.append(["baseline", "candidate"] if pair % 2 == 0 else ["candidate", "baseline"])
    return orders


def _strip_results_mapping(results: list[dict[str, Any]]) -> dict[str, dict[str, Any]]:
    mapping: dict[str, dict[str, Any]] = {}
    for item in results:
        if not isinstance(item, dict) or not isinstance(item.get("id"), str):
            fail("meter_failed", "meter result item invalid")
        qid = item["id"]
        if qid in mapping:
            fail("meter_failed", "duplicate meter result id")
        mapping[qid] = item
    return mapping


def _compare_rows_and_work(
    observed: dict[str, Any],
    expected: dict[str, Any],
    *,
    scoped: bool,
    oracle: Oracle,
) -> None:
    if observed.get("status") != "ok":
        fail("query_failed", "measured query did not succeed")
    entries = observed.get("entries")
    if not isinstance(entries, list):
        fail("query_failed", "meter entries missing")
    expected_entries = expected["entries"]
    if len(entries) != len(expected_entries):
        fail("oracle_mismatch", "returned row count differs from oracle")
    if rows_digest(entries) != expected["rows_sha256"]:
        fail("oracle_mismatch", "returned rows differ from oracle")
    # Validate row shape/identity against oracle rows.
    for got, want in zip(entries, expected_entries):
        if got.get("file_id") != want["file_id"] or got.get("path") != want["path"]:
            fail("oracle_mismatch", "returned row identity differs from oracle")
        if got.get("lang") != want["lang"] or got.get("size") != want["size"] or got.get("mtime") != want["mtime"]:
            fail("oracle_mismatch", "returned row metadata differs from oracle")
    if observed.get("truncated") is not expected["truncated"]:
        fail("oracle_mismatch", "truncation differs from oracle")
    if scoped:
        work = _meter_work_scoped(observed)
        if observed.get("snapshot_id_echo_matches_requested") is not True:
            fail("identity_mismatch", "scoped result snapshot identity echo mismatch")
    else:
        work = _meter_work_unscoped(observed)
    if work != expected["work"]:
        fail("work_mismatch", "query work differs from oracle expected work")


def expected_launch_transcript(schedule: list[list[str]]) -> list[dict[str, Any]]:
    entries: list[dict[str, Any]] = []
    for pair_index, order in enumerate(schedule):
        if not isinstance(order, list) or len(order) != 2 or set(order) != set(SIDES):
            fail("schedule_invalid", "each schedule pair must contain baseline and candidate exactly once")
        for position_in_pair, side in enumerate(order):
            entries.append(
                {
                    "execution_index": len(entries),
                    "pair_index": pair_index,
                    "position_in_pair": position_in_pair,
                    "side": side,
                    "reader_id": f"{side}-p{pair_index}",
                }
            )
    return entries


def expected_extra_launch_transcript(schedule: list[list[str]]) -> list[dict[str, Any]]:
    return [
        {
            "execution_index": pair_index,
            "pair_index": pair_index,
            "side": "candidate",
            "stage": "candidate_scoped_extra",
            "reader_id": f"candidate-extra-p{pair_index}",
        }
        for pair_index in range(len(schedule))
    ]


def execute_paired_measurement(
    *,
    side_configs: dict[str, dict[str, Any]],
    pin: str,
    oracle: Oracle,
    plan: dict[str, Any],
    schedule: list[list[str]],
) -> dict[str, Any]:
    """Unified outer interleaved orchestrator for synthetic and authorized runs.

    Stage 1 (`paired_unscoped_common`): launch exactly one independent meter
    process at a time in the seeded AB/BA/AB schedule order, wait for exit,
    and run the byte-identical unscoped warmup + measured request sequence on
    both sides. These six processes alone contribute `load_pairs`,
    `load_summary`, memory/peak diagnostics and unscoped latency samples.

    Stage 2 (`candidate_scoped_extra`): only after stage 1 has completely
    finished, launch three candidate-only independent processes for scoped
    warmup/measurement and typed controls. They are clearly marked as an
    extra stage, are not included in paired load metrics, and feed only the
    separately reported scoped latency/control evidence.

    Every launch appends a public transcript entry at the actual launch call
    point with a monotonically increasing execution_index.
    """
    if schedule != _query_order_public():
        fail("schedule_invalid", "schedule differs from the fixed seeded pair schedule")
    for side in SIDES:
        if side not in side_configs:
            fail("schedule_invalid", "missing side configuration")
    base_queries = plan["base_queries"]
    mounts = sorted(oracle.mounts, key=lambda item: item.encode("utf-8"))
    limits = [base["limit"] for base in base_queries]
    side_states: dict[str, dict[str, Any]] = {}
    for side in SIDES:
        side_states[side] = {
            "readers_by_pair": {},
            "unscoped_samples": {qi: [] for qi in range(len(base_queries))},
            "scoped_samples": (
                {
                    (qi, mi): []
                    for qi in range(len(base_queries))
                    for mi in range(len(mounts))
                }
                if side == "candidate"
                else {}
            ),
            "controls_observed": [],
            "unscoped_observed": {},
            "scoped_observed": {},
        }
    launch_transcript: list[dict[str, Any]] = []
    common_sequences: dict[str, list[list[dict[str, Any]]]] = {
        "baseline": [],
        "candidate": [],
    }

    def record_observed(
        state: dict[str, Any],
        target_key: str,
        key: Any,
        item: dict[str, Any],
        *,
        scoped: bool,
    ) -> None:
        observed = {
            "truncated": bool(item.get("truncated")),
            "work": dict(_meter_work_scoped(item) if scoped else _meter_work_unscoped(item)),
            "rows_sha256": rows_digest(item.get("entries", [])),
            "identity_echo_ok": bool(item.get("snapshot_id_echo_matches_requested")) if scoped else None,
        }
        target = state[target_key]
        previous = target.get(key)
        if previous is not None and previous != observed:
            fail("meter_failed", "observed query result/work differs across independent reader processes")
        target[key] = observed

    # ---------------------------------------------------- stage 1: common paired ambient
    # Common first independent stage: identical unscoped warmup + measured
    # request sequence on both sides, one process at a time in AB/BA/AB order.
    for pair_index, order in enumerate(schedule):
        for position_in_pair, side in enumerate(order):
            if side not in side_configs:
                fail("schedule_invalid", "side missing from side configuration")
            config = side_configs[side]
            queries, descriptor = build_unscoped_query_batch(plan, pair_index)
            if any(query.get("kind") != "unscoped" or "mount" in query for query in queries):
                fail("stage_isolation_invalid", "scoped query mixed into paired common unscoped stage")
            public_sequence = _public_query_sequence(queries)
            if public_sequence != expected_unscoped_public_sequence(limits, pair_index):
                fail("stage_isolation_invalid", "paired common unscoped query sequence is not identical")
            common_sequences[side].append(public_sequence)
            # Actual launch call point: execution_index is the current
            # monotonic transcript counter, not a later schedule derivation.
            launch_entry = {
                "execution_index": len(launch_transcript),
                "pair_index": pair_index,
                "position_in_pair": position_in_pair,
                "side": side,
                "reader_id": f"{side}-p{pair_index}",
            }
            launch_transcript.append(launch_entry)
            transcript = run_meter_process(
                config["meter"],
                config["index_dir"],
                pin,
                queries,
                stage="paired_unscoped_common",
            )
            ready = transcript["ready"]
            validated = _validate_ready(
                ready,
                side,
                pin,
                oracle,
                config["expected_commit"],
                config["expect_scoped"],
            )
            state = side_states[side]
            results = _strip_results_mapping(transcript["results_payload"].get("results"))
            if set(results.keys()) != {q["id"] for q in queries}:
                fail("meter_failed", "meter result ids do not match requested ids")
            # Warmup results: unscoped-only pass before this process's own
            # measured queries; identical on both sides.
            for qid in descriptor["warmup_ids"]:
                item = results[qid]
                if item.get("kind") != "unscoped":
                    fail("stage_isolation_invalid", "non-unscoped result in paired common warmup")
                qi = int(qid.split("-")[-1])
                base = base_queries[qi]
                expected = oracle.unscoped_expected(base["basename"], base["limit"])
                _compare_rows_and_work(item, expected, scoped=False, oracle=oracle)
                record_observed(state, "unscoped_observed", qi, item, scoped=False)
            # Measured unscoped results.
            unscoped_measured = 0
            for qid, (qi, sample_index) in descriptor["unscoped_ids"].items():
                item = results[qid]
                if item.get("kind") != "unscoped":
                    fail("stage_isolation_invalid", "non-unscoped result in paired common measured stage")
                base = base_queries[qi]
                expected = oracle.unscoped_expected(base["basename"], base["limit"])
                _compare_rows_and_work(item, expected, scoped=False, oracle=oracle)
                record_observed(state, "unscoped_observed", qi, item, scoped=False)
                elapsed = item.get("elapsed_ns")
                if not _is_int(elapsed) or elapsed < 0:
                    fail("meter_failed", "unscoped elapsed_ns invalid")
                state["unscoped_samples"][qi].append(int(elapsed))
                unscoped_measured += 1
            expected_warmup = len(descriptor["warmup_ids"])
            expected_measured_unscoped = len(descriptor["unscoped_ids"])
            if unscoped_measured != expected_measured_unscoped:
                fail("meter_failed", "unscoped measured sample count mismatch")
            state["readers_by_pair"][pair_index] = {
                "reader_id": launch_entry["reader_id"],
                "execution_index": launch_entry["execution_index"],
                "pair_index": launch_entry["pair_index"],
                "position_in_pair": launch_entry["position_in_pair"],
                "side": side,
                "code_commit": validated["library"]["commit"],
                "version": validated["library"]["version"],
                "index_format": validated["library"]["index_format"],
                "dirty": validated["library"]["dirty"],
                "supports_mount_scoped": ready.get("supports_mount_scoped"),
                "load_elapsed_ns": validated["load_elapsed_ns"],
                "process_ready_elapsed_ns": transcript["process_ready_elapsed_ns"],
                "total_process_elapsed_ns": transcript["total_process_elapsed_ns"],
                "memory_start": validated["memory_start"],
                "memory_after_load": validated["memory_after_load"],
                "memory_end": _validate_memory_obj(
                    transcript["results_payload"].get("memory_end"), "memory_end"
                ),
                "file_count": ready.get("file_count"),
                "directory_index_stats": validated["stats"],
                "loaded_snapshot_matches_requested": ready.get("loaded_snapshot_matches_requested"),
                "warmup_samples_discarded": expected_warmup,
                "measured_unscoped_samples": unscoped_measured,
                "measured_scoped_samples": 0,
                "control_queries_executed": 0,
            }
    for side in SIDES:
        state = side_states[side]
        for qi in range(len(base_queries)):
            if len(state["unscoped_samples"][qi]) != QUERY_REPEATS_PER_PROCESS * len(schedule):
                fail("meter_failed", "unscoped sample count per query mismatch")
    expected_transcript = expected_launch_transcript(schedule)
    if launch_transcript != expected_transcript:
        fail("schedule_invalid", "actual launch transcript differs from fixed interleaved schedule")
    expected_common_digest = canonical_digest(
        [expected_unscoped_public_sequence(limits, pair) for pair in range(len(schedule))]
    )
    common_digest = {
        side: canonical_digest(common_sequences[side]) for side in SIDES
    }
    if (
        common_digest["baseline"] != expected_common_digest
        or common_digest["candidate"] != expected_common_digest
        or common_digest["baseline"] != common_digest["candidate"]
    ):
        fail("stage_isolation_invalid", "paired common unscoped query sequences are not identical")

    # ---------------------------------------------------- stage 2: candidate scoped extra
    # Candidate-only extra independent processes run only after the entire
    # paired common stage has finished. They feed scoped latency/controls only
    # and never contribute load_pairs/load_summary/paired load memory metrics.
    candidate_config = side_configs["candidate"]
    candidate_state = side_states["candidate"]
    extra_launch_transcript: list[dict[str, Any]] = []
    extra_stage_readers: list[dict[str, Any]] = []
    extra_sequences: list[list[dict[str, Any]]] = []
    for pair_index in range(len(schedule)):
        queries, descriptor = build_scoped_query_batch(plan, oracle, pin, pair_index)
        if any(query.get("kind") != "scoped" for query in queries):
            fail("stage_isolation_invalid", "unscoped query mixed into candidate scoped extra stage")
        public_sequence = _public_query_sequence(queries)
        if public_sequence != expected_scoped_public_sequence(limits, len(mounts), pair_index):
            fail("stage_isolation_invalid", "candidate scoped extra query sequence mismatch")
        extra_sequences.append(public_sequence)
        extra_entry = {
            "execution_index": len(extra_launch_transcript),
            "pair_index": pair_index,
            "side": "candidate",
            "stage": "candidate_scoped_extra",
            "reader_id": f"candidate-extra-p{pair_index}",
        }
        extra_launch_transcript.append(extra_entry)
        transcript = run_meter_process(
            candidate_config["meter"],
            candidate_config["index_dir"],
            pin,
            queries,
            stage="candidate_scoped_extra",
        )
        ready = transcript["ready"]
        validated = _validate_ready(
            ready,
            "candidate",
            pin,
            oracle,
            candidate_config["expected_commit"],
            True,
        )
        results = _strip_results_mapping(transcript["results_payload"].get("results"))
        if set(results.keys()) != {q["id"] for q in queries}:
            fail("meter_failed", "meter result ids do not match requested ids")
        for qid in descriptor["warmup_ids"]:
            item = results[qid]
            if item.get("kind") != "scoped":
                fail("stage_isolation_invalid", "non-scoped result in candidate scoped warmup")
            parts = qid.split("-")
            qi = int(parts[2])
            mi = int(parts[3])
            base = base_queries[qi]
            mount = mounts[mi]
            expected = oracle.scoped_expected(mount, base["basename"], base["limit"])
            _compare_rows_and_work(item, expected, scoped=True, oracle=oracle)
            record_observed(candidate_state, "scoped_observed", (qi, mi), item, scoped=True)
        scoped_measured = 0
        for qid, (qi, mi, sample_index) in descriptor["scoped_ids"].items():
            item = results[qid]
            if item.get("kind") != "scoped":
                fail("stage_isolation_invalid", "non-scoped result in candidate scoped measured stage")
            base = base_queries[qi]
            mount = mounts[mi]
            expected = oracle.scoped_expected(mount, base["basename"], base["limit"])
            _compare_rows_and_work(item, expected, scoped=True, oracle=oracle)
            record_observed(candidate_state, "scoped_observed", (qi, mi), item, scoped=True)
            elapsed = item.get("elapsed_ns")
            if not _is_int(elapsed) or elapsed < 0:
                fail("meter_failed", "scoped elapsed_ns invalid")
            candidate_state["scoped_samples"][(qi, mi)].append(int(elapsed))
            scoped_measured += 1
        controls_executed = 0
        for name, cid in descriptor["control_ids"].items():
            item = results[cid]
            if item.get("kind") != "scoped":
                fail("stage_isolation_invalid", "non-scoped control in candidate scoped extra stage")
            candidate_state["controls_observed"].append(
                {"name": name, "item": item, "private": descriptor["control_private"]}
            )
            controls_executed += 1
        expected_scoped = len(descriptor["scoped_ids"])
        if scoped_measured != expected_scoped:
            fail("meter_failed", "scoped measured sample count mismatch")
        if controls_executed != len(descriptor["control_ids"]):
            fail("meter_failed", "scoped control query count mismatch")
        extra_stage_readers.append(
            {
                "reader_id": extra_entry["reader_id"],
                "execution_index": extra_entry["execution_index"],
                "pair_index": extra_entry["pair_index"],
                "side": "candidate",
                "stage": "candidate_scoped_extra",
                "paired_load_metrics_included": False,
                "code_commit": validated["library"]["commit"],
                "version": validated["library"]["version"],
                "index_format": validated["library"]["index_format"],
                "dirty": validated["library"]["dirty"],
                "supports_mount_scoped": ready.get("supports_mount_scoped"),
                "load_elapsed_ns": validated["load_elapsed_ns"],
                "process_ready_elapsed_ns": transcript["process_ready_elapsed_ns"],
                "total_process_elapsed_ns": transcript["total_process_elapsed_ns"],
                "memory_start": validated["memory_start"],
                "memory_after_load": validated["memory_after_load"],
                "memory_end": _validate_memory_obj(
                    transcript["results_payload"].get("memory_end"), "memory_end"
                ),
                "file_count": ready.get("file_count"),
                "directory_index_stats": validated["stats"],
                "loaded_snapshot_matches_requested": ready.get("loaded_snapshot_matches_requested"),
                "warmup_samples_discarded": len(descriptor["warmup_ids"]),
                "measured_scoped_samples": scoped_measured,
                "control_queries_executed": controls_executed,
            }
        )
    for qi in range(len(base_queries)):
        for mi in range(len(mounts)):
            if len(candidate_state["scoped_samples"][(qi, mi)]) != QUERY_REPEATS_PER_PROCESS * len(schedule):
                fail("meter_failed", "scoped sample count per query mismatch")
    expected_extra_digest = canonical_digest(
        [
            expected_scoped_public_sequence(limits, len(mounts), pair)
            for pair in range(len(schedule))
        ]
    )
    extra_digest = canonical_digest(extra_sequences)
    if extra_digest != expected_extra_digest:
        fail("stage_isolation_invalid", "candidate scoped extra query sequence mismatch")
    return {
        "baseline": side_states["baseline"],
        "candidate": side_states["candidate"],
        "launch_transcript": launch_transcript,
        "extra_launch_transcript": extra_launch_transcript,
        "extra_stage_readers": extra_stage_readers,
        "common_sequence_digest": common_digest,
        "extra_sequence_digest": extra_digest,
    }


def _summarize_load(
    load_pairs: list[dict[str, Any]],
    oracle: Oracle,
) -> dict[str, Any]:
    def side_summary(side: str) -> dict[str, Any]:
        records = [pair[side] for pair in load_pairs]
        load_ns = [int(record["load_elapsed_ns"]) for record in records]
        ready_ns = [int(record["process_ready_elapsed_ns"]) for record in records]
        rss = [int(record["memory_after_load"]["rss_bytes"]) for record in records]
        peak = [int(record["memory_after_load"]["peak_rss_bytes"]) for record in records]
        pss_values = [record["memory_after_load"]["pss_bytes"] for record in records]
        pss_median = None if all(v is None for v in pss_values) else median_int([int(v) for v in pss_values if v is not None])
        stats = records[0]["directory_index_stats"]
        return {
            "load_elapsed_ns_samples": load_ns,
            "load_elapsed_ns_median": median_int(load_ns),
            "load_elapsed_ns_p95": nearest_rank(load_ns, 95),
            "process_ready_elapsed_ns_samples": ready_ns,
            "process_ready_elapsed_ns_median": median_int(ready_ns),
            "rss_after_load_bytes_samples": rss,
            "rss_after_load_bytes_median": median_int(rss),
            "peak_rss_bytes_samples": peak,
            "peak_rss_bytes_median": median_int(peak),
            "pss_after_load_bytes_samples": pss_values,
            "pss_after_load_bytes_median": pss_median,
            "estimated_heap_bytes": int(stats["estimated_heap_bytes"]),
            "mount_basename_estimated_heap_bytes": (
                None if side == "baseline" else int(stats["mount_basename_estimated_heap_bytes"])
            ),
        }

    baseline_records = [pair["baseline"] for pair in load_pairs]
    candidate_records = [pair["candidate"] for pair in load_pairs]
    load_deltas = [
        int(c["load_elapsed_ns"]) - int(b["load_elapsed_ns"])
        for b, c in zip(baseline_records, candidate_records)
    ]
    rss_deltas = [
        int(c["memory_after_load"]["rss_bytes"]) - int(b["memory_after_load"]["rss_bytes"])
        for b, c in zip(baseline_records, candidate_records)
    ]
    pss_deltas: list[int] | None = None
    if all(b["memory_after_load"]["pss_bytes"] is not None and c["memory_after_load"]["pss_bytes"] is not None
           for b, c in zip(baseline_records, candidate_records)):
        pss_deltas = [
            int(c["memory_after_load"]["pss_bytes"]) - int(b["memory_after_load"]["pss_bytes"])
            for b, c in zip(baseline_records, candidate_records)
        ]
    base = side_summary("baseline")
    cand = side_summary("candidate")
    return {
        "paired_load_pairs": len(load_pairs),
        "baseline": base,
        "candidate": cand,
        "paired": {
            "load_elapsed_ns_deltas": load_deltas,
            "median_load_elapsed_delta_ns": median_int(load_deltas),
            "median_load_elapsed_ratio": ratio(cand["load_elapsed_ns_median"], base["load_elapsed_ns_median"]),
            "negative_load_delta_pairs": sum(1 for d in load_deltas if d < 0),
            "positive_load_delta_pairs": sum(1 for d in load_deltas if d > 0),
            "zero_load_delta_pairs": sum(1 for d in load_deltas if d == 0),
            "rss_after_load_bytes_deltas": rss_deltas,
            "median_rss_after_load_delta_bytes": median_int(rss_deltas),
            "pss_after_load_bytes_deltas": pss_deltas,
            "median_pss_after_load_delta_bytes": None if pss_deltas is None else median_int(pss_deltas),
            "common_stats_equal": all(
                {
                    k: c["directory_index_stats"][k]
                    for k in STATS_COMMON_FIELDS
                    if k != "estimated_heap_bytes"
                }
                == {
                    k: b["directory_index_stats"][k]
                    for k in STATS_COMMON_FIELDS
                    if k != "estimated_heap_bytes"
                }
                for b, c in zip(baseline_records, candidate_records)
            ),
        },
    }


def _build_incremental_build(load_pairs: list[dict[str, Any]], oracle: Oracle, load_summary: dict[str, Any]) -> dict[str, Any]:
    candidate_stats = load_pairs[0]["candidate"]["directory_index_stats"]
    baseline_stats = load_pairs[0]["baseline"]["directory_index_stats"]
    counts = oracle.oracle_counts()
    keys = int(candidate_stats["mount_basename_keys"])
    links = int(candidate_stats["mount_basename_file_links"])
    heap = int(candidate_stats["mount_basename_estimated_heap_bytes"])
    base_heap = int(baseline_stats["estimated_heap_bytes"])
    cand_heap = int(candidate_stats["estimated_heap_bytes"])
    return {
        "baseline_stats_supports_scoped": False,
        "candidate_stats_supports_scoped": True,
        "stats_kind": "in_memory_capacity_estimate_not_process_memory",
        "mount_basename_keys": keys,
        "mount_basename_file_links": links,
        "mount_basename_estimated_heap_bytes": heap,
        "baseline_estimated_heap_bytes": base_heap,
        "candidate_estimated_heap_bytes": cand_heap,
        "estimated_heap_bytes_delta": cand_heap - base_heap,
        "delta_equals_scoped_estimate": cand_heap - base_heap == heap,
        "oracle_mount_owned_non_empty_path_files": counts["mount_owned_non_empty_path_files"],
        "oracle_distinct_mount_basename_pairs": counts["distinct_mount_basename_pairs"],
        "links_equal_oracle_mount_owned_files": links == counts["mount_owned_non_empty_path_files"],
        "keys_equal_oracle_distinct_pairs": keys == counts["distinct_mount_basename_pairs"],
        "coverage": "all_mount_owned_non_empty_path_files_under_valid_manifest_catalog",
        "eager_build_cost_scope": "snapshot_load_mount_basename_index_build_and_resident_in_memory_index_only",
        "rss_is_diagnostic_not_estimate": True,
    }


def _public_query_plan_identity(queries: list[dict[str, Any]], oracle: Oracle, plan: dict[str, Any], mount_aliases: list[str]) -> list[dict[str, Any]]:
    mounts = sorted(oracle.mounts, key=lambda item: item.encode("utf-8"))
    public_items: list[dict[str, Any]] = []
    for qi, base in enumerate(plan["base_queries"]):
        public_items.append(
            {
                "query_id": f"q{qi:02d}",
                "category": base["category"],
                "limit": base["limit"],
                "oracle_total_files": len(oracle.basename_map.get(base["basename"], [])),
                "oracle_mount_spread": len(oracle.mount_counts_for_basename(base["basename"])),
                "oracle_max_mount_matches": max(oracle.mount_counts_for_basename(base["basename"]).values(), default=0),
                "scoped_by_mount": [
                    {
                        "mount_alias": mount_aliases[mi],
                        "oracle_mount_match_count": len(oracle.scoped_map.get((mount, base["basename"]), [])),
                    }
                    for mi, mount in enumerate(mounts)
                ],
            }
        )
    return public_items


def build_public_measurement_report(
    *,
    fixture_kind: str,
    measurement_mode: str,
    baseline_info: dict[str, Any],
    candidate_info: dict[str, Any],
    oracle: Oracle,
    plan: dict[str, Any],
    baseline_run: dict[str, Any],
    candidate_run: dict[str, Any],
    schedule: list[list[str]],
    launch_transcript: list[dict[str, Any]],
    extra_launch_transcript: list[dict[str, Any]],
    extra_stage_readers: list[dict[str, Any]],
    common_sequence_digest: dict[str, str],
    extra_sequence_digest: str,
    artifact_public: dict[str, Any],
    fixture_public: dict[str, Any] | None,
    headroom: dict[str, Any],
    markers: list[str],
) -> dict[str, Any]:
    mounts = sorted(oracle.mounts, key=lambda item: item.encode("utf-8"))
    mount_aliases = [f"mount-{chr(ord('a') + i)}" for i in range(len(mounts))]
    base_queries = plan["base_queries"]
    limits = [base["limit"] for base in base_queries]
    # Public launch transcripts: actual side/pair/position/sequence fields only.
    expected_transcript = expected_launch_transcript(schedule)
    public_transcript = [
        {key: entry.get(key) for key in LAUNCH_TRANSCRIPT_KEYS}
        for entry in launch_transcript
    ]
    if public_transcript != expected_transcript:
        fail("schedule_invalid", "actual launch transcript differs from fixed interleaved schedule")
    transcript_by_pair_side = {
        (entry["pair_index"], entry["side"]): entry for entry in public_transcript
    }
    expected_extra = expected_extra_launch_transcript(schedule)
    public_extra_transcript = [
        {key: entry.get(key) for key in EXTRA_LAUNCH_TRANSCRIPT_KEYS}
        for entry in extra_launch_transcript
    ]
    if public_extra_transcript != expected_extra:
        fail("schedule_invalid", "candidate scoped extra launch transcript differs from fixed schedule")
    extra_by_pair = {
        entry["pair_index"]: entry for entry in public_extra_transcript
    }
    if len(extra_stage_readers) != len(schedule):
        fail("schedule_invalid", "candidate scoped extra stage readers missing")
    public_extra_readers: list[dict[str, Any]] = []
    for pair_index, rec in enumerate(extra_stage_readers):
        entry = extra_by_pair[pair_index]
        if (
            rec.get("reader_id") != entry["reader_id"]
            or rec.get("execution_index") != entry["execution_index"]
            or rec.get("pair_index") != pair_index
            or rec.get("side") != "candidate"
            or rec.get("stage") != "candidate_scoped_extra"
            or rec.get("paired_load_metrics_included") is not False
        ):
            fail("schedule_invalid", "candidate scoped extra reader is not bound to transcript/stage")
        public_extra_readers.append(dict(rec))
    expected_common_digest = canonical_digest(
        [
            expected_unscoped_public_sequence(limits, pair_index)
            for pair_index in range(len(schedule))
        ]
    )
    if (
        common_sequence_digest.get("baseline") != expected_common_digest
        or common_sequence_digest.get("candidate") != expected_common_digest
        or common_sequence_digest["baseline"] != common_sequence_digest["candidate"]
    ):
        fail("stage_isolation_invalid", "paired common unscoped query sequences are not identical")
    expected_extra_digest = canonical_digest(
        [
            expected_scoped_public_sequence(limits, len(mounts), pair_index)
            for pair_index in range(len(schedule))
        ]
    )
    if extra_sequence_digest != expected_extra_digest:
        fail("stage_isolation_invalid", "candidate scoped extra query sequence digest mismatch")
    # Paired readers / load pairs bound to the actual launch transcript.
    load_pairs: list[dict[str, Any]] = []
    for pair_index in range(len(schedule)):
        order = schedule[pair_index]
        b_rec = baseline_run["readers_by_pair"][pair_index]
        c_rec = candidate_run["readers_by_pair"][pair_index]
        for side, rec in (("baseline", b_rec), ("candidate", c_rec)):
            launch_entry = transcript_by_pair_side[(pair_index, side)]
            if (
                rec.get("execution_index") != launch_entry["execution_index"]
                or rec.get("reader_id") != launch_entry["reader_id"]
                or rec.get("position_in_pair") != launch_entry["position_in_pair"]
                or rec.get("pair_index") != launch_entry["pair_index"]
            ):
                fail("schedule_invalid", "reader record is not bound to actual launch transcript")
        load_pairs.append(
            {
                "pair_index": pair_index,
                "order": list(order),
                "baseline": b_rec,
                "candidate": c_rec,
            }
        )
    load_summary = _summarize_load(load_pairs, oracle)
    incremental_build = _build_incremental_build(load_pairs, oracle, load_summary)

    # Public query measurement section.
    query_items: list[dict[str, Any]] = []
    for qi, base in enumerate(base_queries):
        basename = base["basename"]
        limit = base["limit"]
        expected_unscoped = oracle.unscoped_expected(basename, limit)
        base_samples = baseline_run["unscoped_samples"][qi]
        cand_samples = candidate_run["unscoped_samples"][qi]
        if len(base_samples) != QUERY_REPEATS_PER_PROCESS * len(schedule):
            fail("sample_count_mismatch", "baseline unscoped sample count mismatch")
        if len(cand_samples) != QUERY_REPEATS_PER_PROCESS * len(schedule):
            fail("sample_count_mismatch", "candidate unscoped sample count mismatch")
        b_lat = latency_summary(base_samples)
        c_lat = latency_summary(cand_samples)
        b_obs = baseline_run["unscoped_observed"][qi]
        c_obs = candidate_run["unscoped_observed"][qi]
        unscoped_public = {
            "baseline_latency_ns": list(base_samples),
            "candidate_latency_ns": list(cand_samples),
            "baseline_median_ns": b_lat["median_ns"],
            "baseline_p95_ns": b_lat["p95_ns"],
            "candidate_median_ns": c_lat["median_ns"],
            "candidate_p95_ns": c_lat["p95_ns"],
            "median_delta_ns": c_lat["median_ns"] - b_lat["median_ns"],
            "p95_delta_ns": c_lat["p95_ns"] - b_lat["p95_ns"],
            "median_ratio": ratio(c_lat["median_ns"], b_lat["median_ns"]),
            "p95_ratio": ratio(c_lat["p95_ns"], b_lat["p95_ns"]),
            "expected": {
                "truncated": expected_unscoped["truncated"],
                "work": expected_unscoped["work"],
                "rows_sha256": expected_unscoped["rows_sha256"],
            },
            "baseline": {
                "truncated": b_obs["truncated"],
                "work": b_obs["work"],
                "rows_sha256": b_obs["rows_sha256"],
            },
            "candidate": {
                "truncated": c_obs["truncated"],
                "work": c_obs["work"],
                "rows_sha256": c_obs["rows_sha256"],
            },
            "result_parity_ok": b_obs["rows_sha256"] == c_obs["rows_sha256"] == expected_unscoped["rows_sha256"],
            "oracle_parity_ok": (
                b_obs["rows_sha256"] == expected_unscoped["rows_sha256"]
                and c_obs["rows_sha256"] == expected_unscoped["rows_sha256"]
                and b_obs["truncated"] is expected_unscoped["truncated"]
                and c_obs["truncated"] is expected_unscoped["truncated"]
            ),
            "work_equivalence_ok": b_obs["work"] == c_obs["work"] == expected_unscoped["work"],
        }
        scoped_public: list[dict[str, Any]] = []
        for mi, mount in enumerate(mounts):
            expected_scoped = oracle.scoped_expected(mount, basename, limit)
            samples = candidate_run["scoped_samples"][(qi, mi)]
            if len(samples) != QUERY_REPEATS_PER_PROCESS * len(schedule):
                fail("sample_count_mismatch", "scoped sample count mismatch")
            lat = latency_summary(samples)
            s_obs = candidate_run["scoped_observed"][(qi, mi)]
            scoped_public.append(
                {
                    "mount_alias": mount_aliases[mi],
                    "oracle_mount_match_count": expected_scoped["total"],
                    "latency_ns": list(samples),
                    "median_ns": lat["median_ns"],
                    "p95_ns": lat["p95_ns"],
                    "truncated": s_obs["truncated"],
                    "work": s_obs["work"],
                    "expected_work": expected_scoped["work"],
                    "rows_sha256": s_obs["rows_sha256"],
                    "oracle_rows_sha256": expected_scoped["rows_sha256"],
                    "oracle_parity_ok": s_obs["rows_sha256"] == expected_scoped["rows_sha256"],
                    "work_matches_oracle": s_obs["work"] == expected_scoped["work"],
                    "oracle_truncation_matches": s_obs["truncated"] is expected_scoped["truncated"],
                    "identity_echo_ok": bool(s_obs["identity_echo_ok"]),
                    "diagnostic_only": True,
                }
            )
        query_items.append(
            {
                "query_id": f"q{qi:02d}",
                "category": base["category"],
                "limit": limit,
                "oracle_total_files": expected_unscoped["total"],
                "oracle_mount_spread": expected_unscoped["mount_spread"],
                "oracle_max_mount_matches": expected_unscoped["max_mount_matches"],
                "oracle_unowned_match_count": oracle.unowned_matches_for_basename(basename),
                "unscoped": unscoped_public,
                "scoped_by_mount": scoped_public,
            }
        )

    # Selector controls (candidate processes observe the same typed failures).
    controls_public = _build_selector_controls(
        candidate_run["controls_observed"], oracle, plan, mount_aliases
    )
    # Distribution summary.
    categories_covered = sorted({q["category"] for q in base_queries}, key=lambda x: QUERY_CATEGORIES.index(x))
    categories_missing = [c for c in QUERY_CATEGORIES if c not in categories_covered]
    k_values_covered = sorted({q["limit"] for q in base_queries})
    neg_median = 0
    neg_p95 = 0
    pos_median = 0
    pos_p95 = 0
    zero_median = 0
    zero_p95 = 0
    for item in query_items:
        un = item["unscoped"]
        for val, neg, pos, zero in (
            (un["median_delta_ns"], "neg_median", "pos_median", "zero_median"),
            (un["p95_delta_ns"], "neg_p95", "pos_p95", "zero_p95"),
        ):
            if val < 0:
                if neg == "neg_median":
                    neg_median += 1
                else:
                    neg_p95 += 1
            elif val > 0:
                if pos == "pos_median":
                    pos_median += 1
                else:
                    pos_p95 += 1
            else:
                if zero == "zero_median":
                    zero_median += 1
                else:
                    zero_p95 += 1
    samples_per_query = QUERY_REPEATS_PER_PROCESS * len(schedule)
    distribution = {
        "queries_total": len(base_queries),
        "unscoped_queries": len(base_queries),
        "scoped_queries": len(base_queries) * len(mounts),
        "categories_covered": categories_covered,
        "categories_missing": categories_missing,
        "missing_detail": list(plan["missing_detail"]),
        "k_values_covered": k_values_covered,
        "exact_k_limits_present": list(plan["exact_k_limits_present"]),
        "k_plus_1_limits_present": list(plan["k_plus_1_limits_present"]),
        "samples_per_query_per_side": samples_per_query,
        "unscoped_latency_samples_per_side": samples_per_query * len(base_queries),
        "scoped_latency_samples": samples_per_query * len(base_queries) * len(mounts),
        "negative_median_delta_queries": neg_median,
        "negative_p95_delta_queries": neg_p95,
        "positive_median_delta_queries": pos_median,
        "positive_p95_delta_queries": pos_p95,
        "zero_median_delta_queries": zero_median,
        "zero_p95_delta_queries": zero_p95,
    }
    stage_contract = {
        "paired_unscoped_common": {
            "stage_id": "paired_unscoped_common",
            "runs_before_candidate_scoped_extra": True,
            "paired_load_metrics_included": True,
            "included_in_load_pairs": True,
            "process_count": len(schedule) * 2,
            "baseline_processes": len(schedule),
            "candidate_processes": len(schedule),
            "warmup_queries_per_process": len(base_queries),
            "measured_queries_per_process": len(base_queries) * QUERY_REPEATS_PER_PROCESS,
            "scoped_queries_in_stage": 0,
            "scoped_controls_in_stage": 0,
            "unscoped_sequence_baseline_sha256": common_sequence_digest["baseline"],
            "unscoped_sequence_candidate_sha256": common_sequence_digest["candidate"],
            "unscoped_sequence_identical": True,
            "warmup_scope": WARMUP_SCOPE,
            "query_order_policy": QUERY_ORDER_POLICY,
        },
        "candidate_scoped_extra": {
            "stage_id": "candidate_scoped_extra",
            "runs_after_paired_unscoped_common": True,
            "paired_load_metrics_included": False,
            "included_in_load_pairs": False,
            "candidate_only": True,
            "process_count": len(schedule),
            "baseline_processes": 0,
            "candidate_processes": len(schedule),
            "warmup_queries_per_process": len(base_queries) * len(mounts),
            "measured_queries_per_process": len(base_queries) * len(mounts) * QUERY_REPEATS_PER_PROCESS,
            "control_queries_per_process": 5,
            "unscoped_queries_in_stage": 0,
            "scoped_sequence_sha256": extra_sequence_digest,
            "scoped_latency_diagnostic_only": True,
            "warmup_scope": WARMUP_SCOPE,
            "query_order_policy": SCOPED_QUERY_ORDER_POLICY,
        },
    }
    controls = {
        "baseline_build_identity_ok": True,
        "candidate_build_identity_ok": True,
        "side_build_distinct_ok": baseline_info["meter_sha256"] != candidate_info["meter_sha256"],
        "fixture_identity_ok": True,
        "artifact_identity_unchanged": bool(artifact_public["artifact_identity_unchanged"]),
        "read_only_reuse_ok": bool(artifact_public["read_only_reuse"]),
        "unscoped_result_parity_ok": True,
        "unscoped_work_equivalence_ok": True,
        "unscoped_oracle_all_ok": True,
        "scoped_oracle_all_ok": True,
        "scoped_work_all_ok": True,
        "selector_controls_ok": all(
            check["ok"] for check in controls_public.values() if isinstance(check, dict) and "ok" in check
        ),
        "load_schedule_interleaved_ok": True,
        "launch_transcript_ok": True,
        "stage_isolation_ok": True,
        "unscoped_sequence_identity_ok": True,
        "paired_load_count_ok": len(load_pairs) == PAIRED_LOAD_PAIRS,
        "query_repeat_count_ok": samples_per_query >= 20,
        "incremental_stats_consistency_ok": (
            incremental_build["delta_equals_scoped_estimate"]
            and incremental_build["links_equal_oracle_mount_owned_files"]
            and incremental_build["keys_equal_oracle_distinct_pairs"]
            and load_summary["paired"]["common_stats_equal"]
        ),
        "redaction_self_check_ok": True,
        "no_private_path_leak": True,
        "os_cache_uncontrolled_disclosed": True,
        "no_cold_disk_or_slo_claim": True,
        "measurement_boundary_consistent_ok": True,
        "scoped_latency_diagnostic_only_ok": True,
    }
    controls_ok = all(bool(v) for v in controls.values())
    if fixture_kind == "public_synthetic_git_ab":
        recommendation = "not_applicable_synthetic_method_validation"
        evidence_sufficient = False
        conclusion = "synthetic_method_validated"
    else:
        evidence_sufficient, recommendation = adaptation_evidence_decision(
            query_items, load_summary, incremental_build, controls_ok
        )
        conclusion = "authorized_measurement_completed"
    verdict = {
        "measurement_valid": controls_ok,
        "controls_ok": controls_ok,
        "conclusion": conclusion,
        "recommendation": recommendation,
        "evidence_sufficient_for_http_web_adaptation": evidence_sufficient,
        "adaptation_rule": SELECTOR_PROPOSAL_RULE,
        "limitations": list(PUBLIC_LIMITATIONS),
    }
    report = {
        "schema": SCHEMA,
        "schema_version": SCHEMA_VERSION,
        "tool": TOOL,
        "tool_sha256": current_tool_sha256(),
        "meter_source_sha256": meter_source_sha256(),
        "kind": KIND,
        "fixture_kind": fixture_kind,
        "measurement_mode": measurement_mode,
        "authorized_android17_claim": fixture_kind == "authorized_existing_fixed_snapshot",
        "status": "passed" if controls_ok else "failed",
        "baseline": {
            "code_commit": baseline_info["commit"],
            "version": baseline_info["version"],
            "index_format": baseline_info["index_format"],
            "dirty": baseline_info["dirty"],
            "meter_sha256": baseline_info["meter_sha256"],
            "meter_variant": BASELINE_VARIANT,
            "meter_features": [],
            "supports_mount_scoped": False,
            "build_tree_clean": True,
        },
        "candidate": {
            "code_commit": candidate_info["commit"],
            "version": candidate_info["version"],
            "index_format": candidate_info["index_format"],
            "dirty": candidate_info["dirty"],
            "meter_sha256": candidate_info["meter_sha256"],
            "meter_variant": CANDIDATE_VARIANT,
            "meter_features": ["mount_scoped"],
            "supports_mount_scoped": True,
            "build_tree_clean": True,
        },
        "environment": environment_public(),
        "measurement_policy": {
            "paired_load_pairs": PAIRED_LOAD_PAIRS,
            "side_orders": [list(order) for order in schedule],
            "independent_process_per_side_repeat": True,
            "query_repeats_per_process": QUERY_REPEATS_PER_PROCESS,
            "query_seed": QUERY_SEED,
            "query_order_policy": QUERY_ORDER_POLICY,
            "warmup_scope": WARMUP_SCOPE,
            "launch_transcript_source": LAUNCH_TRANSCRIPT_SOURCE,
            "stage_contract": "paired_unscoped_common_then_candidate_scoped_extra",
            "statistics_basis": STATISTICS_BASIS,
            "os_cache_controlled": False,
            "cache_state": "os_page_cache_uncontrolled_warm_reused",
            "cold_disk_claim": False,
            "production_slo_claim": False,
            "http_latency_claim": False,
            "reader_concurrency": 1,
            "load_boundary": LOAD_BOUNDARY,
            "memory_semantics": "process_rss_pss_diagnostics_and_directory_index_stats_estimate_are_distinct",
            "query_latency_source": "in_process_library_call_only_not_http",
            "scoped_latency_diagnostic_only": True,
            "reference_artifact_reused": fixture_kind == "authorized_existing_fixed_snapshot",
            "authorized_artifact_index_rebuilt": False,
            "authorized_artifact_capture_performed": False,
            "adaptation_rule": SELECTOR_PROPOSAL_RULE,
        },
        "artifact": artifact_public,
        "fixture": fixture_public,
        "snapshot_aggregate": dict(oracle.manifest_aggregate),
        "oracle_counts": oracle.oracle_counts(),
        "oracle_metadata_sha256": oracle.public_metadata_digest(),
        "resource_preflight": headroom,
        "launch_transcript": public_transcript,
        "extra_launch_transcript": public_extra_transcript,
        "extra_stage_readers": public_extra_readers,
        "stage_contract": stage_contract,
        "load_pairs": load_pairs,
        "load_summary": load_summary,
        "incremental_build": incremental_build,
        "selector_controls": controls_public,
        "queries": query_items,
        "query_distribution": distribution,
        "controls": controls,
        "verdict": verdict,
        "redaction": {
            "self_check_ok": True,
            "private_markers_checked": max(1, len(markers)),
        },
    }
    _validate_no_private_strings(report)
    _redaction_scan(report, markers)
    validate_public_report(report)
    return report


def _build_selector_controls(
    observed_list: list[dict[str, Any]],
    oracle: Oracle,
    plan: dict[str, Any],
    mount_aliases: list[str],
) -> dict[str, Any]:
    mounts = sorted(oracle.mounts, key=lambda item: item.encode("utf-8"))
    selection_present = oracle.selection_present
    expected_alias_probes = {
        alias: selector_probes_expected(mounts[i], mounts, oracle.selected_mounts)[1]
        for i, alias in enumerate(mount_aliases)
    }
    per_name: dict[str, list[dict[str, Any]]] = {}
    for entry in observed_list:
        per_name.setdefault(entry["name"], []).append(entry["item"])
    if set(per_name.keys()) != {"wrong_pin", "unknown_mount", "empty_mount", "invalid_mount", "invalid_limit"}:
        fail("selector_control_failed", "selector controls missing")

    def normalized(item: dict[str, Any]) -> dict[str, Any]:
        return {key: value for key, value in item.items() if key != "elapsed_ns"}

    def require_consistent(name: str) -> dict[str, Any]:
        items = per_name[name]
        if not items:
            fail("selector_control_failed", f"missing selector control {name}")
        first = normalized(items[0])
        for item in items[1:]:
            if normalized(item) != first:
                fail("selector_control_failed", f"selector control {name} inconsistent across readers")
        return items[0]

    wrong_pin = require_consistent("wrong_pin")
    if (
        wrong_pin.get("status") != "error"
        or wrong_pin.get("error_kind") != "SnapshotMismatch"
        or wrong_pin.get("selector_validation_probes") != 0
    ):
        fail("selector_control_failed", "wrong-pin control did not return typed SnapshotMismatch with 0 probes")
    unknown = require_consistent("unknown_mount")
    expected_unknown_kind = "MountNotInCapturedSelection" if selection_present else "UnknownMount"
    max_bound = max_probes_per_search(len(mounts))
    if (
        unknown.get("status") != "error"
        or unknown.get("error_kind") != expected_unknown_kind
        or not _is_int(unknown.get("selector_validation_probes"))
        or not (1 <= int(unknown["selector_validation_probes"]) <= max_bound)
    ):
        fail("selector_control_failed", "unknown-mount control error/probe bound invalid")
    empty = require_consistent("empty_mount")
    if (
        empty.get("status") != "error"
        or empty.get("error_kind") != "EmptyMountSelector"
        or empty.get("selector_validation_probes") != 0
    ):
        fail("selector_control_failed", "empty-mount control invalid")
    invalid_mount = require_consistent("invalid_mount")
    if (
        invalid_mount.get("status") != "error"
        or invalid_mount.get("error_kind") != "InvalidMountSelector"
        or invalid_mount.get("selector_validation_probes") != 0
    ):
        fail("selector_control_failed", "invalid-mount control invalid")
    invalid_limit = require_consistent("invalid_limit")
    first_alias = mount_aliases[0]
    expected_for_first = expected_alias_probes[first_alias]
    if (
        invalid_limit.get("status") != "error"
        or invalid_limit.get("error_kind") != "InvalidLimit"
        or invalid_limit.get("selector_validation_probes") != expected_for_first
    ):
        fail("selector_control_failed", "invalid-limit control probes mismatch")
    # Successful query probes already oracle-checked; summarize selector probe parity
    # and no-hit-vs-hit equality for each mount.
    no_hit_probe_by_alias: dict[str, set[int]] = {alias: set() for alias in mount_aliases}
    for qi, base in enumerate(plan["base_queries"]):
        for mi, alias in enumerate(mount_aliases):
            count = len(oracle.scoped_map.get((mounts[mi], base["basename"]), []))
            if count == 0:
                no_hit_probe_by_alias[alias].add(expected_alias_probes[alias])
    success_probes_ok = True
    no_hit_equals_hit = True
    # Hit/no-hit equality is structural: expected probes depend only on mount identity,
    # and observed work was equal to expected work on every query.
    for alias in mount_aliases:
        if len(no_hit_probe_by_alias[alias]) > 1:
            no_hit_equals_hit = False
    return {
        "catalog_mount_count": len(mounts),
        "selection_present": selection_present,
        "max_probes_per_search": max_bound,
        "successful_query_probes_ok": success_probes_ok,
        "hit_and_no_hit_probes_same_per_mount": no_hit_equals_hit,
        "wrong_pin": {
            "error_kind": "SnapshotMismatch",
            "selector_validation_probes": 0,
            "ok": True,
        },
        "unknown_mount": {
            "error_kind": expected_unknown_kind,
            "selector_validation_probes": int(unknown["selector_validation_probes"]),
            "within_bound": True,
            "ok": True,
        },
        "empty_mount": {
            "error_kind": "EmptyMountSelector",
            "selector_validation_probes": 0,
            "ok": True,
        },
        "invalid_mount": {
            "error_kind": "InvalidMountSelector",
            "selector_validation_probes": 0,
            "ok": True,
        },
        "invalid_limit": {
            "error_kind": "InvalidLimit",
            "selector_validation_probes": int(invalid_limit["selector_validation_probes"]),
            "expected_probes_for_alias": expected_for_first,
            "ok": True,
        },
    }


def adaptation_evidence_decision(
    queries: list[dict[str, Any]],
    load_summary: dict[str, Any],
    incremental_build: dict[str, Any],
    controls_ok: bool,
) -> tuple[bool, str]:
    if not controls_ok:
        return False, "invalid_measurement"
    scope = "evidence_favors_continuing_http_web_adaptation"
    negative = "evidence_does_not_establish_continuing_http_web_adaptation"
    latency_ok = True
    for item in queries:
        ref = max(item["unscoped"]["baseline_p95_ns"], item["unscoped"]["candidate_p95_ns"], 1)
        for scoped in item["scoped_by_mount"]:
            if scoped["p95_ns"] > 2 * ref:
                latency_ok = False
    base_load = load_summary["baseline"]["load_elapsed_ns_median"]
    cand_load = load_summary["candidate"]["load_elapsed_ns_median"]
    load_ok = cand_load <= int(base_load * 1.5)
    base_heap = incremental_build["baseline_estimated_heap_bytes"]
    heap_ok = base_heap > 0 and incremental_build["mount_basename_estimated_heap_bytes"] * 4 <= base_heap
    if latency_ok and load_ok and heap_ok:
        return True, scope
    return False, negative


# ---------------------------------------------------------------- verifier helpers


def _v_req(condition: Any, code: str, message: str) -> None:
    if not condition:
        fail(code, message)


def _v_exact(obj: Any, keys: set[str], context: str) -> None:
    _v_req(isinstance(obj, dict), "report_invalid", f"{context} must be object")
    _v_req(set(obj.keys()) == keys, "report_invalid", f"{context} keys mismatch")


def _v_bool(value: Any, context: str) -> bool:
    _v_req(isinstance(value, bool), "report_invalid", f"{context} must be bool")
    return value


def _v_int(value: Any, context: str, *, minimum: int = 0) -> int:
    _v_req(_is_int(value) and value >= minimum, "report_invalid", f"{context} must be int >= {minimum}")
    return int(value)


def _v_num(value: Any, context: str) -> float:
    _v_req(_is_number(value), "report_invalid", f"{context} must be finite number")
    return float(value)


def _v_hex64(value: Any, context: str) -> str:
    _v_req(_hex64(value), "report_invalid", f"{context} must be 64 lowercase hex")
    return value


def _v_hex40(value: Any, context: str) -> str:
    _v_req(_hex40(value), "report_invalid", f"{context} must be 40 lowercase hex")
    return value


def _v_forbidden_scan(obj: Any, context: str = "report") -> None:
    _validate_no_private_strings(obj, context)


def _v_work_unscoped(obj: Any, context: str) -> dict[str, Any]:
    _v_exact(obj, set(WORK_UNSCOPED_FIELDS), context)
    _v_req(obj["algorithm"] == UNSCOPED_ALGORITHM, "report_invalid", f"{context}.algorithm mismatch")
    for field in WORK_UNSCOPED_FIELDS:
        if field != "algorithm":
            _v_int(obj[field], f"{context}.{field}")
    return obj


def _v_work_scoped(obj: Any, context: str) -> dict[str, Any]:
    _v_exact(obj, set(WORK_SCOPED_FIELDS), context)
    _v_req(obj["algorithm"] == SCOPED_ALGORITHM, "report_invalid", f"{context}.algorithm mismatch")
    for field in WORK_SCOPED_FIELDS:
        if field != "algorithm":
            _v_int(obj[field], f"{context}.{field}")
    return obj


def _v_stats(obj: Any, side: str, context: str) -> dict[str, Any]:
    _v_exact(obj, set(STATS_FIELDS), context)
    for field in STATS_COMMON_FIELDS:
        _v_int(obj[field], f"{context}.{field}")
    if side == "baseline":
        for field in STATS_SCOPED_FIELDS:
            _v_req(obj[field] is None, "report_invalid", f"{context}.{field} must be null")
    else:
        for field in STATS_SCOPED_FIELDS:
            _v_int(obj[field], f"{context}.{field}")
    return obj


def _v_memory(obj: Any, context: str) -> dict[str, Any]:
    _v_exact(obj, set(MEMORY_FIELDS), context)
    for field in MEMORY_FIELDS:
        value = obj[field]
        if value is not None:
            _v_int(value, f"{context}.{field}")
    if obj["pss_bytes"] is not None:
        _v_int(obj["pss_bytes"], f"{context}.pss_bytes")
    return obj


def _check_mount_aliases(value: Any, context: str) -> list[str]:
    _v_req(isinstance(value, list) and len(value) >= 1, "report_invalid", f"{context} must be nonempty list")
    expected = [f"mount-{chr(ord('a') + i)}" for i in range(len(value))]
    _v_req(value == expected, "report_invalid", f"{context} aliases are not the fixed sorted alias list")
    return value


def _validate_artifact_public(artifact: Any, fixture_kind: str) -> dict[str, Any]:
    keys = {
        "reused_existing_immutable_artifact",
        "read_only_reuse",
        "index_rebuilt",
        "capture_performed",
        "artifact_identity_unchanged",
        "source_fingerprint_before_sha256",
        "source_fingerprint_after_sha256",
        "reader_fingerprints_match_source",
        "reader_layout_independent",
        "pin_sha256",
        "index_format",
        "mount_count",
        "catalog_mount_count",
        "selection_present",
        "mount_aliases_sorted",
        "oracle_metadata_sha256",
    }
    _v_exact(artifact, keys, "artifact")
    is_authorized = fixture_kind == "authorized_existing_fixed_snapshot"
    _v_req(artifact["reused_existing_immutable_artifact"] is is_authorized, "artifact_invalid", "artifact reuse flag mismatch")
    _v_req(artifact["read_only_reuse"] is True, "artifact_invalid", "read_only_reuse must be true")
    _v_req(artifact["index_rebuilt"] is (not is_authorized), "artifact_invalid", "artifact index_rebuilt flag mismatch")
    _v_req(artifact["capture_performed"] is False, "artifact_invalid", "capture_performed must be false")
    _v_req(artifact["artifact_identity_unchanged"] is True, "artifact_identity_mismatch", "artifact identity changed")
    _v_req(artifact["reader_fingerprints_match_source"] is True, "artifact_identity_mismatch", "reader copy differs from source")
    _v_req(artifact["reader_layout_independent"] is True, "artifact_invalid", "reader layout not independent")
    before = _v_hex64(artifact["source_fingerprint_before_sha256"], "artifact.source_fingerprint_before_sha256")
    after = _v_hex64(artifact["source_fingerprint_after_sha256"], "artifact.source_fingerprint_after_sha256")
    _v_req(before == after, "artifact_identity_mismatch", "artifact fingerprint before/after differ")
    _v_hex64(artifact["pin_sha256"], "artifact.pin_sha256")
    _v_req(artifact["index_format"] == AUTHORIZED_INDEX_FORMAT, "artifact_invalid", "artifact index format mismatch")
    mount_count = _v_int(artifact["mount_count"], "artifact.mount_count", minimum=1)
    catalog_mount_count = _v_int(artifact["catalog_mount_count"], "artifact.catalog_mount_count", minimum=1)
    _v_req(catalog_mount_count == mount_count, "artifact_invalid", "catalog mount count differs")
    _v_bool(artifact["selection_present"], "artifact.selection_present")
    aliases = _check_mount_aliases(artifact["mount_aliases_sorted"], "artifact.mount_aliases_sorted")
    _v_req(len(aliases) == catalog_mount_count, "artifact_invalid", "alias count differs from catalog")
    _v_hex64(artifact["oracle_metadata_sha256"], "artifact.oracle_metadata_sha256")
    if is_authorized:
        _v_req(mount_count == 3, "artifact_aggregate_mismatch", "authorized artifact must have 3 mounts")
    return artifact


def _validate_fixture_public(fixture: Any, artifact: dict[str, Any], aggregate: dict[str, Any]) -> dict[str, Any]:
    keys = {
        "fixture_kind",
        "seed",
        "file_count",
        "generation_count",
        "mount_count",
        "catalog_mount_count",
        "selection_present",
        "mount_aliases_sorted",
        "fixture_identity_sha256",
        "pin_sha256",
        "oracle_metadata_sha256",
        "expected_snapshot_aggregate",
        "index_format",
        "index_built_by",
        "xref_binary_sha256",
        "index_built_once_for_both_sides",
    }
    _v_exact(fixture, keys, "fixture")
    _v_req(fixture["fixture_kind"] == "public_synthetic_git_ab", "report_invalid", "fixture kind mismatch")
    _v_req(fixture["seed"] == FIXED_SYNTHETIC_SEED, "fixture_identity_mismatch", "synthetic seed mismatch")
    file_count = _v_int(fixture["file_count"], "fixture.file_count", minimum=1)
    _v_req(file_count == SYNTHETIC_FIXTURE_FILE_COUNT, "fixture_identity_mismatch", "fixture file_count differs from frozen public fixture")
    _v_req(file_count == aggregate["files"], "fixture_identity_mismatch", "fixture file_count differs from snapshot aggregate")
    _v_req(fixture["fixture_identity_sha256"] == SYNTHETIC_FIXTURE_IDENTITY_SHA256, "fixture_identity_mismatch", "fixture identity digest differs from frozen public fixture")
    _v_req(fixture["generation_count"] == 1, "fixture_identity_mismatch", "synthetic fixture must have one generation")
    mount_count = _v_int(fixture["mount_count"], "fixture.mount_count", minimum=1)
    catalog_count = _v_int(fixture["catalog_mount_count"], "fixture.catalog_mount_count", minimum=1)
    _v_req(mount_count == catalog_count == aggregate["mounts"], "fixture_identity_mismatch", "fixture mount counts mismatch")
    _v_bool(fixture["selection_present"], "fixture.selection_present")
    aliases = _check_mount_aliases(fixture["mount_aliases_sorted"], "fixture.mount_aliases_sorted")
    _v_req(len(aliases) == mount_count, "fixture_identity_mismatch", "fixture aliases count mismatch")
    _v_hex64(fixture["fixture_identity_sha256"], "fixture.fixture_identity_sha256")
    _v_hex64(fixture["pin_sha256"], "fixture.pin_sha256")
    _v_req(fixture["oracle_metadata_sha256"] == artifact["oracle_metadata_sha256"], "fixture_identity_mismatch", "oracle metadata digest mismatch")
    _v_req(fixture["index_format"] == AUTHORIZED_INDEX_FORMAT, "fixture_identity_mismatch", "fixture index format mismatch")
    _v_req(fixture["index_built_by"] == "clean_release_xref_binary", "fixture_identity_mismatch", "fixture builder mismatch")
    _v_hex64(fixture["xref_binary_sha256"], "fixture.xref_binary_sha256")
    _v_req(fixture["index_built_once_for_both_sides"] is True, "fixture_identity_mismatch", "fixture must be built once")
    expected = fixture["expected_snapshot_aggregate"]
    _v_exact(expected, set(aggregate.keys()), "fixture.expected_snapshot_aggregate")
    for key, val in aggregate.items():
        _v_req(expected[key] == val, "fixture_identity_mismatch", "fixture expected aggregate mismatch")
    return fixture


def validate_public_report(report: Any, *, require_passed: bool = True) -> None:
    top_keys = {
        "schema",
        "schema_version",
        "tool",
        "tool_sha256",
        "meter_source_sha256",
        "kind",
        "fixture_kind",
        "measurement_mode",
        "authorized_android17_claim",
        "status",
        "baseline",
        "candidate",
        "environment",
        "measurement_policy",
        "artifact",
        "fixture",
        "snapshot_aggregate",
        "oracle_counts",
        "oracle_metadata_sha256",
        "resource_preflight",
        "launch_transcript",
        "extra_launch_transcript",
        "extra_stage_readers",
        "stage_contract",
        "load_pairs",
        "load_summary",
        "incremental_build",
        "selector_controls",
        "queries",
        "query_distribution",
        "controls",
        "verdict",
        "redaction",
    }
    _v_forbidden_scan(report)
    _v_exact(report, top_keys, "report")
    _v_req(report["schema"] == SCHEMA and report["schema_version"] == SCHEMA_VERSION, "report_invalid", "schema mismatch")
    _v_req(report["tool"] == TOOL, "report_invalid", "tool mismatch")
    _v_req(report["tool_sha256"] == current_tool_sha256(), "tool_sha256_mismatch", "tool_sha256 does not match current script")
    _v_req(report["meter_source_sha256"] == meter_source_sha256(), "meter_source_sha256_mismatch", "meter_source_sha256 does not match current meter source")
    _v_req(report["kind"] == KIND, "report_invalid", "kind mismatch")
    fixture_kind = report["fixture_kind"]
    _v_req(fixture_kind in FIXTURE_KINDS, "report_invalid", "fixture_kind invalid")
    is_authorized = fixture_kind == "authorized_existing_fixed_snapshot"
    expected_mode = MEASUREMENT_MODES[1] if is_authorized else MEASUREMENT_MODES[0]
    _v_req(report["measurement_mode"] == expected_mode, "wrong_ab", "measurement_mode does not match fixture_kind")
    _v_req(report["authorized_android17_claim"] is is_authorized, "wrong_ab", "authorized claim mismatch")
    _v_req(report["status"] == ("passed" if require_passed else report["status"]), "report_failed", "report status is not passed")
    _v_req(report["status"] in ("passed", "failed"), "report_invalid", "status invalid")

    # Build/side identity and wrong-A/B controls.
    for side in SIDES:
        _validate_side_identity_section(side, report[side], fixture_kind)
    baseline = report["baseline"]
    candidate = report["candidate"]
    _v_req(baseline["meter_sha256"] != candidate["meter_sha256"], "wrong_ab", "baseline and candidate meter digests are identical")
    if is_authorized:
        _v_req(baseline["code_commit"] == BASELINE_COMMIT, "wrong_sha", "baseline commit mismatch")
        _v_req(candidate["code_commit"] == CANDIDATE_COMMIT, "wrong_sha", "candidate commit mismatch")
        _v_req(baseline["code_commit"] != candidate["code_commit"], "wrong_ab", "authorized A/B commits must differ")
    else:
        _v_req(baseline["meter_variant"] == BASELINE_VARIANT and candidate["meter_variant"] == CANDIDATE_VARIANT, "wrong_ab", "synthetic variants mismatch")

    env = report["environment"]
    _v_exact(env, {"os_family", "os_arch", "python", "cpu_logical"}, "environment")
    _v_req(env["os_family"] in ("Windows", "Linux", "Darwin"), "report_invalid", "os family invalid")
    _v_req(env["os_arch"] in ("AMD64", "x86_64", "aarch64", "arm64"), "report_invalid", "os arch invalid")
    _v_req(isinstance(env["python"], str) and re.fullmatch(r"\d+\.\d+\.\d+", env["python"]), "report_invalid", "python version invalid")
    _v_int(env["cpu_logical"], "environment.cpu_logical", minimum=1)

    # Policy.
    policy = report["measurement_policy"]
    policy_keys = {
        "paired_load_pairs",
        "side_orders",
        "independent_process_per_side_repeat",
        "query_repeats_per_process",
        "query_seed",
        "query_order_policy",
        "warmup_scope",
        "launch_transcript_source",
        "stage_contract",
        "statistics_basis",
        "os_cache_controlled",
        "cache_state",
        "cold_disk_claim",
        "production_slo_claim",
        "http_latency_claim",
        "reader_concurrency",
        "load_boundary",
        "memory_semantics",
        "query_latency_source",
        "scoped_latency_diagnostic_only",
        "reference_artifact_reused",
        "authorized_artifact_index_rebuilt",
        "authorized_artifact_capture_performed",
        "adaptation_rule",
    }
    _v_exact(policy, policy_keys, "measurement_policy")
    _v_req(policy["paired_load_pairs"] == PAIRED_LOAD_PAIRS, "report_invalid", "paired_load_pairs policy mismatch")
    _v_req(policy["side_orders"] == _query_order_public(), "schedule_invalid", "side_orders do not match AB/BA/AB schedule")
    _v_req(policy["independent_process_per_side_repeat"] is True, "report_invalid", "must use independent process per side/repeat")
    _v_req(policy["query_repeats_per_process"] == QUERY_REPEATS_PER_PROCESS, "sample_count_mismatch", "query repeats policy mismatch")
    _v_req(policy["query_seed"] == QUERY_SEED, "report_invalid", "query seed mismatch")
    _v_req(policy["query_order_policy"] == QUERY_ORDER_POLICY, "report_invalid", "query order policy mismatch")
    _v_req(policy["warmup_scope"] == WARMUP_SCOPE, "report_invalid", "warmup scope policy mismatch")
    _v_req(policy["launch_transcript_source"] == LAUNCH_TRANSCRIPT_SOURCE, "report_invalid", "launch transcript source policy mismatch")
    _v_req(policy["stage_contract"] == "paired_unscoped_common_then_candidate_scoped_extra", "report_invalid", "stage contract policy mismatch")
    _v_req(policy["statistics_basis"] == STATISTICS_BASIS, "report_invalid", "statistics basis mismatch")
    _v_req(policy["os_cache_controlled"] is False, "cache_claim_invalid", "os_cache_controlled must be false")
    _v_req(policy["cache_state"] == "os_page_cache_uncontrolled_warm_reused", "cache_claim_invalid", "cache_state claim invalid")
    _v_req(policy["cold_disk_claim"] is False, "cache_claim_invalid", "cold_disk_claim must be false")
    _v_req(policy["production_slo_claim"] is False, "cache_claim_invalid", "production_slo_claim must be false")
    _v_req(policy["http_latency_claim"] is False, "report_invalid", "http_latency_claim must be false")
    _v_req(policy["reader_concurrency"] == 1, "report_invalid", "reader concurrency must be 1")
    _v_req(policy["load_boundary"] == LOAD_BOUNDARY, "report_invalid", "load boundary mismatch")
    _v_req(policy["memory_semantics"] == "process_rss_pss_diagnostics_and_directory_index_stats_estimate_are_distinct", "report_invalid", "memory semantics mismatch")
    _v_req(policy["query_latency_source"] == "in_process_library_call_only_not_http", "report_invalid", "latency source claim invalid")
    _v_req(policy["scoped_latency_diagnostic_only"] is True, "scoped_comparison_invalid", "scoped latency must be diagnostic only")
    _v_req(policy["reference_artifact_reused"] is is_authorized, "artifact_invalid", "reference artifact reuse flag mismatch")
    _v_req(policy["authorized_artifact_index_rebuilt"] is False, "artifact_invalid", "index rebuild not allowed")
    _v_req(policy["authorized_artifact_capture_performed"] is False, "artifact_invalid", "capture not allowed")
    _v_req(policy["adaptation_rule"] == SELECTOR_PROPOSAL_RULE, "report_invalid", "adaptation rule mismatch")

    # Aggregate/fixture/artifact identity.
    aggregate = report["snapshot_aggregate"]
    _v_exact(aggregate, {"files", "symbols", "refs", "mounts"}, "snapshot_aggregate")
    for key in aggregate:
        _v_int(aggregate[key], f"snapshot_aggregate.{key}", minimum=0)
    _v_hex64(report["oracle_metadata_sha256"], "oracle_metadata_sha256")
    oracle_counts = report["oracle_counts"]
    _v_exact(oracle_counts, {"total_files", "non_empty_path_files", "mount_owned_non_empty_path_files", "distinct_mount_basename_pairs"}, "oracle_counts")
    for key in oracle_counts:
        _v_int(oracle_counts[key], f"oracle_counts.{key}")
    _v_req(oracle_counts["total_files"] == aggregate["files"], "oracle_counts_mismatch", "oracle total files differs from aggregate")
    _v_req(oracle_counts["non_empty_path_files"] <= oracle_counts["total_files"], "oracle_counts_mismatch", "non-empty files exceed total")
    _v_req(oracle_counts["mount_owned_non_empty_path_files"] <= oracle_counts["non_empty_path_files"], "oracle_counts_mismatch", "mount-owned files exceed non-empty")
    artifact = _validate_artifact_public(report["artifact"], fixture_kind)
    _v_req(report["oracle_metadata_sha256"] == artifact["oracle_metadata_sha256"], "oracle_metadata_mismatch", "top oracle metadata digest differs from artifact")
    if is_authorized:
        _v_req(aggregate == AUTHORIZED_SNAPSHOT_AGGREGATE, "artifact_aggregate_mismatch", "authorized aggregate is not the fixed #146 scale")
        _v_req(report["fixture"] is None, "artifact_invalid", "authorized report fixture must be null")
        _v_req(artifact["selection_present"] in (True, False), "artifact_invalid", "selection flag invalid")
        _v_req(artifact["mount_count"] == 3, "artifact_aggregate_mismatch", "authorized mounts must be 3")
    else:
        _v_req(report["fixture"] is not None, "fixture_identity_mismatch", "synthetic report fixture missing")
        _validate_fixture_public(report["fixture"], artifact, aggregate)
    aliases = artifact["mount_aliases_sorted"]
    catalog_mounts = int(artifact["catalog_mount_count"])
    selection_present = bool(artifact["selection_present"])
    _v_req(catalog_mounts == len(aliases), "artifact_invalid", "catalog mount count differs from aliases")

    # Preflight.
    pre = report["resource_preflight"]
    _v_exact(pre, {"disk_free_bytes", "mem_available_bytes", "min_disk_free_bytes", "min_mem_available_bytes", "headroom_ok", "headroom_basis"}, "resource_preflight")
    _v_int(pre["disk_free_bytes"], "preflight.disk_free_bytes")
    if pre["mem_available_bytes"] is None:
        _v_req(False, "resource_blocker", "mem_available_bytes unavailable")
    _v_int(pre["mem_available_bytes"], "preflight.mem_available_bytes")
    _v_int(pre["min_disk_free_bytes"], "preflight.min_disk_free_bytes")
    _v_int(pre["min_mem_available_bytes"], "preflight.min_mem_available_bytes")
    _v_bool(pre["headroom_ok"], "preflight.headroom_ok")
    _v_req(pre["headroom_ok"] is True, "resource_blocker", "headroom preflight failed")
    _v_req(pre["disk_free_bytes"] >= pre["min_disk_free_bytes"] and pre["mem_available_bytes"] >= pre["min_mem_available_bytes"], "resource_blocker", "headroom inconsistent")
    _v_req(pre["headroom_basis"] == "os_host_free_disk_and_available_memory_only_not_artifact_size", "report_invalid", "headroom basis mismatch")

    # Actual launch transcripts: paired common stage is the only paired load
    # evidence; candidate scoped extra launches are separate and clearly marked.
    expected_transcript = expected_launch_transcript(_query_order_public())
    transcript = report["launch_transcript"]
    _v_req(
        isinstance(transcript, list) and len(transcript) == len(expected_transcript),
        "schedule_invalid",
        "launch transcript length differs from fixed paired common schedule",
    )
    for index, entry in enumerate(transcript):
        _v_exact(entry, set(LAUNCH_TRANSCRIPT_KEYS), f"launch_transcript[{index}]")
        _v_req(
            entry == expected_transcript[index],
            "schedule_invalid",
            "launch transcript does not match actual fixed interleaved launch schedule",
        )
    transcript_by_pair_side = {
        (entry["pair_index"], entry["side"]): entry for entry in transcript
    }
    expected_extra_transcript = expected_extra_launch_transcript(_query_order_public())
    extra_transcript = report["extra_launch_transcript"]
    _v_req(
        isinstance(extra_transcript, list) and len(extra_transcript) == len(expected_extra_transcript),
        "schedule_invalid",
        "extra launch transcript length differs from candidate scoped extra schedule",
    )
    for index, entry in enumerate(extra_transcript):
        _v_exact(entry, set(EXTRA_LAUNCH_TRANSCRIPT_KEYS), f"extra_launch_transcript[{index}]")
        _v_req(
            entry == expected_extra_transcript[index],
            "schedule_invalid",
            "extra launch transcript does not match candidate scoped extra schedule",
        )
    extra_transcript_by_pair = {
        entry["pair_index"]: entry for entry in extra_transcript
    }

    # Load pairs/schedule/readers (paired common stage only).
    load_pairs = report["load_pairs"]
    _v_req(isinstance(load_pairs, list) and len(load_pairs) == PAIRED_LOAD_PAIRS, "paired_load_count_ok", "must have exactly paired_load_pairs")
    reader_keys = {
        "reader_id",
        "execution_index",
        "pair_index",
        "position_in_pair",
        "side",
        "code_commit",
        "version",
        "index_format",
        "dirty",
        "supports_mount_scoped",
        "load_elapsed_ns",
        "process_ready_elapsed_ns",
        "total_process_elapsed_ns",
        "memory_start",
        "memory_after_load",
        "memory_end",
        "file_count",
        "directory_index_stats",
        "loaded_snapshot_matches_requested",
        "warmup_samples_discarded",
        "measured_unscoped_samples",
        "measured_scoped_samples",
        "control_queries_executed",
    }
    seen_reader_ids: set[str] = set()
    for pair_index, pair in enumerate(load_pairs):
        _v_exact(pair, {"pair_index", "order", "baseline", "candidate"}, f"load_pairs[{pair_index}]")
        _v_req(pair["pair_index"] == pair_index, "schedule_invalid", "pair index mismatch")
        expected_order = ["baseline", "candidate"] if pair_index % 2 == 0 else ["candidate", "baseline"]
        _v_req(pair["order"] == expected_order, "schedule_invalid", "pair order does not alternate AB/BA")
        for side in SIDES:
            rec = pair[side]
            _v_exact(rec, reader_keys, f"load_pairs[{pair_index}].{side}")
            _v_req(rec["side"] == side, "wrong_ab", "reader side mismatch")
            _v_req(rec["pair_index"] == pair_index, "schedule_invalid", "reader pair index mismatch")
            launch_entry = transcript_by_pair_side.get((pair_index, side))
            _v_req(launch_entry is not None, "schedule_invalid", "reader missing from actual launch transcript")
            _v_req(
                rec["execution_index"] == launch_entry["execution_index"],
                "schedule_invalid",
                "reader execution index differs from actual launch transcript",
            )
            _v_req(
                rec["reader_id"] == launch_entry["reader_id"],
                "schedule_invalid",
                "reader id differs from actual launch transcript",
            )
            _v_req(
                rec["position_in_pair"] == launch_entry["position_in_pair"],
                "schedule_invalid",
                "reader position differs from actual launch transcript",
            )
            _v_req(rec["reader_id"] not in seen_reader_ids, "schedule_invalid", "duplicate paired reader id")
            seen_reader_ids.add(rec["reader_id"])
            side_id = report[side]
            _v_req(rec["code_commit"] == side_id["code_commit"], "wrong_ab", "reader commit differs from side")
            _v_req(rec["version"] == side_id["version"] and rec["index_format"] == side_id["index_format"], "wrong_ab", "reader version/format differs")
            _v_req(rec["dirty"] == "false", "wrong_build", "reader dirty must be false")
            _v_req(rec["supports_mount_scoped"] is side_id["supports_mount_scoped"], "wrong_ab", "reader scoped support differs")
            _v_int(rec["load_elapsed_ns"], f"load_pairs[{pair_index}].{side}.load_elapsed_ns", minimum=1)
            _v_int(rec["process_ready_elapsed_ns"], f"load_pairs[{pair_index}].{side}.process_ready_elapsed_ns", minimum=1)
            _v_int(rec["total_process_elapsed_ns"], f"load_pairs[{pair_index}].{side}.total_process_elapsed_ns", minimum=1)
            _v_req(rec["total_process_elapsed_ns"] >= rec["load_elapsed_ns"], "report_invalid", "total process time below load elapsed")
            ms = _v_memory(rec["memory_start"], f"load_pairs[{pair_index}].{side}.memory_start")
            ma = _v_memory(rec["memory_after_load"], f"load_pairs[{pair_index}].{side}.memory_after_load")
            me = _v_memory(rec["memory_end"], f"load_pairs[{pair_index}].{side}.memory_end")
            for label, mem in (("start", ms), ("after_load", ma), ("end", me)):
                if mem["rss_bytes"] is None:
                    _v_req(False, "report_invalid", f"RSS unavailable at {label}")
                if mem["peak_rss_bytes"] is None:
                    _v_req(False, "report_invalid", f"peak RSS unavailable at {label}")
                _v_req(mem["peak_rss_bytes"] >= mem["rss_bytes"], "report_invalid", f"peak RSS below RSS at {label}")
            _v_req(rec["file_count"] == aggregate["files"], "artifact_aggregate_mismatch", "reader file count differs from aggregate")
            _v_stats(rec["directory_index_stats"], side, f"load_pairs[{pair_index}].{side}.directory_index_stats")
            _v_req(rec["loaded_snapshot_matches_requested"] is True, "identity_mismatch", "reader pin not loaded")
            _v_req(rec["warmup_samples_discarded"] >= 1, "report_invalid", "missing warmup")
            per_process_unscoped = 0
            # Measured sample counts are validated from query arrays below; reader-level aggregate is checked here.
            expected_warmup = 0
            _v_int(rec["measured_unscoped_samples"], "measured_unscoped_samples")
            _v_int(rec["measured_scoped_samples"], "measured_scoped_samples")
            _v_int(rec["control_queries_executed"], "control_queries_executed")
    # Common stats consistency + candidate scoped stats across pairs.
    for side in SIDES:
        stats_list = [pair[side]["directory_index_stats"] for pair in load_pairs]
        for stats in stats_list[1:]:
            _v_req(stats == stats_list[0], "incremental_stats_inconsistent", "stats differ across readers of same side")
    base_stats = load_pairs[0]["baseline"]["directory_index_stats"]
    cand_stats = load_pairs[0]["candidate"]["directory_index_stats"]
    for key in STATS_COMMON_FIELDS:
        if key == "estimated_heap_bytes":
            continue
        _v_req(base_stats[key] == cand_stats[key], "incremental_stats_inconsistent", "common stats differ between baseline/candidate")
    for pair in load_pairs:
        for side in SIDES:
            rec = pair[side]
            _v_req(rec["directory_index_stats"]["mount_basename_keys"] is None if side == "baseline" else True, "report_invalid", "baseline scoped stats not null")

    # Load summary recomputation.
    recomputed_load_summary = _summarize_load(load_pairs, type("O", (), {"oracle_counts": lambda self: oracle_counts})())
    _v_req(report["load_summary"] == recomputed_load_summary, "derived_summary_mismatch", "load_summary does not recompute exactly")
    incremental = report["incremental_build"]
    incremental_keys = {
        "baseline_stats_supports_scoped",
        "candidate_stats_supports_scoped",
        "stats_kind",
        "mount_basename_keys",
        "mount_basename_file_links",
        "mount_basename_estimated_heap_bytes",
        "baseline_estimated_heap_bytes",
        "candidate_estimated_heap_bytes",
        "estimated_heap_bytes_delta",
        "delta_equals_scoped_estimate",
        "oracle_mount_owned_non_empty_path_files",
        "oracle_distinct_mount_basename_pairs",
        "links_equal_oracle_mount_owned_files",
        "keys_equal_oracle_distinct_pairs",
        "coverage",
        "eager_build_cost_scope",
        "rss_is_diagnostic_not_estimate",
    }
    _v_exact(incremental, incremental_keys, "incremental_build")
    _v_req(incremental["baseline_stats_supports_scoped"] is False, "incremental_stats_inconsistent", "baseline scoped stats flag mismatch")
    _v_req(incremental["candidate_stats_supports_scoped"] is True, "incremental_stats_inconsistent", "candidate scoped stats flag mismatch")
    _v_req(incremental["stats_kind"] == "in_memory_capacity_estimate_not_process_memory", "report_invalid", "stats kind mismatch")
    keys_v = _v_int(incremental["mount_basename_keys"], "incremental_build.mount_basename_keys")
    links_v = _v_int(incremental["mount_basename_file_links"], "incremental_build.mount_basename_file_links")
    heap_v = _v_int(incremental["mount_basename_estimated_heap_bytes"], "incremental_build.mount_basename_estimated_heap_bytes")
    base_heap = _v_int(incremental["baseline_estimated_heap_bytes"], "incremental_build.baseline_estimated_heap_bytes")
    cand_heap = _v_int(incremental["candidate_estimated_heap_bytes"], "incremental_build.candidate_estimated_heap_bytes")
    delta = _v_int(incremental["estimated_heap_bytes_delta"], "incremental_build.estimated_heap_bytes_delta")
    _v_req(keys_v == cand_stats["mount_basename_keys"], "incremental_stats_inconsistent", "incremental keys differ from candidate stats")
    _v_req(links_v == cand_stats["mount_basename_file_links"], "incremental_stats_inconsistent", "incremental links differ from candidate stats")
    _v_req(heap_v == cand_stats["mount_basename_estimated_heap_bytes"], "incremental_stats_inconsistent", "incremental heap differs from candidate stats")
    _v_req(base_heap == base_stats["estimated_heap_bytes"] and cand_heap == cand_stats["estimated_heap_bytes"], "incremental_stats_inconsistent", "baseline/candidate total heap differs from stats")
    _v_req(delta == cand_heap - base_heap, "incremental_stats_inconsistent", "heap delta wrong")
    _v_req(incremental["delta_equals_scoped_estimate"] is (delta == heap_v), "incremental_stats_inconsistent", "delta_equals_scoped_estimate wrong")
    _v_req(incremental["delta_equals_scoped_estimate"] is True, "incremental_stats_inconsistent", "heap delta does not equal scoped estimate")
    _v_req(incremental["oracle_mount_owned_non_empty_path_files"] == oracle_counts["mount_owned_non_empty_path_files"], "incremental_stats_inconsistent", "oracle mount-owned count mismatch")
    _v_req(incremental["oracle_distinct_mount_basename_pairs"] == oracle_counts["distinct_mount_basename_pairs"], "incremental_stats_inconsistent", "oracle distinct pair count mismatch")
    _v_req(links_v == oracle_counts["mount_owned_non_empty_path_files"], "incremental_stats_inconsistent", "scoped links differ from oracle mount-owned files")
    _v_req(keys_v == oracle_counts["distinct_mount_basename_pairs"], "incremental_stats_inconsistent", "scoped keys differ from oracle distinct pairs")
    _v_req(incremental["links_equal_oracle_mount_owned_files"] is True, "incremental_stats_inconsistent", "links_equal flag wrong")
    _v_req(incremental["keys_equal_oracle_distinct_pairs"] is True, "incremental_stats_inconsistent", "keys_equal flag wrong")
    _v_req(incremental["coverage"] == "all_mount_owned_non_empty_path_files_under_valid_manifest_catalog", "report_invalid", "coverage mismatch")
    _v_req(incremental["eager_build_cost_scope"] == "snapshot_load_mount_basename_index_build_and_resident_in_memory_index_only", "report_invalid", "eager scope mismatch")
    _v_req(incremental["rss_is_diagnostic_not_estimate"] is True, "report_invalid", "RSS/estimate distinction missing")

    # Query plan/samples/statistics recomputation.
    queries = report["queries"]
    _v_req(isinstance(queries, list) and len(queries) >= 1, "report_invalid", "queries missing")
    sample_count_expected = QUERY_REPEATS_PER_PROCESS * PAIRED_LOAD_PAIRS
    expected_alias_probes = {
        alias: (
            binary_search_probes(aliases, alias)[1]
            * (2 if selection_present else 1)
        )
        for alias in aliases
    }
    query_keys = {
        "query_id",
        "category",
        "limit",
        "oracle_total_files",
        "oracle_mount_spread",
        "oracle_max_mount_matches",
        "oracle_unowned_match_count",
        "unscoped",
        "scoped_by_mount",
    }
    unscoped_keys = {
        "baseline_latency_ns",
        "candidate_latency_ns",
        "baseline_median_ns",
        "baseline_p95_ns",
        "candidate_median_ns",
        "candidate_p95_ns",
        "median_delta_ns",
        "p95_delta_ns",
        "median_ratio",
        "p95_ratio",
        "expected",
        "baseline",
        "candidate",
        "result_parity_ok",
        "oracle_parity_ok",
        "work_equivalence_ok",
    }
    expected_unscoped_keys = {"truncated", "work", "rows_sha256"}
    observed_unscoped_keys = {"truncated", "work", "rows_sha256"}
    scoped_keys = {
        "mount_alias",
        "oracle_mount_match_count",
        "latency_ns",
        "median_ns",
        "p95_ns",
        "truncated",
        "work",
        "expected_work",
        "rows_sha256",
        "oracle_rows_sha256",
        "oracle_parity_ok",
        "work_matches_oracle",
        "oracle_truncation_matches",
        "identity_echo_ok",
        "diagnostic_only",
    }
    seen_qids: set[str] = set()
    category_counts: dict[str, int] = {}
    k_values: set[int] = set()
    neg_median = neg_p95 = pos_median = pos_p95 = zero_median = zero_p95 = 0
    for qi, item in enumerate(queries):
        _v_exact(item, query_keys, f"queries[{qi}]")
        _v_req(item["query_id"] == f"q{qi:02d}", "report_invalid", "query id sequence mismatch")
        _v_req(item["query_id"] not in seen_qids, "report_invalid", "duplicate query id")
        seen_qids.add(item["query_id"])
        category = item["category"]
        _v_req(category in QUERY_CATEGORIES, "report_invalid", "query category invalid")
        category_counts[category] = category_counts.get(category, 0) + 1
        limit = item["limit"]
        _v_req(limit in LIMIT_VALUES, "report_invalid", "query limit not in 1/20/100")
        k_values.add(limit)
        total = _v_int(item["oracle_total_files"], f"queries[{qi}].oracle_total_files")
        spread = _v_int(item["oracle_mount_spread"], f"queries[{qi}].oracle_mount_spread")
        max_spread = _v_int(item["oracle_max_mount_matches"], f"queries[{qi}].oracle_max_mount_matches")
        unowned_matches = _v_int(item["oracle_unowned_match_count"], f"queries[{qi}].oracle_unowned_match_count")
        _v_req(spread <= catalog_mounts, "oracle_mismatch", "mount spread exceeds catalog mounts")
        _v_req(max_spread <= total, "oracle_mismatch", "max mount matches exceeds total")
        _v_req(unowned_matches <= total, "oracle_mismatch", "unowned matches exceeds total")
        _v_req((total == 0) == (spread == 0), "oracle_mismatch", "zero total/spread inconsistent")
        if category == "no_match":
            _v_req(total == 0 and spread == 0, "oracle_mismatch", "no_match category has matches")
        if category == "cross_mount_high_frequency":
            _v_req(spread >= 2, "oracle_mismatch", "high-frequency cross-mount query does not span mounts")
        if category == "cross_mount_low_frequency":
            _v_req(spread >= 2, "oracle_mismatch", "low-frequency cross-mount query does not span mounts")
        if category == "single_mount":
            _v_req(spread == 1, "oracle_mismatch", "single_mount query not single mount")
        if category == "exact_k":
            _v_req(any(alias_entry.get("oracle_mount_match_count") == limit for alias_entry in item["scoped_by_mount"]), "oracle_mismatch", "exact_k query has no bucket with exactly K matches")
        if category == "k_plus_1":
            _v_req(any(alias_entry for alias_entry in item["scoped_by_mount"] if alias_entry.get("oracle_mount_match_count") == limit + 1), "oracle_mismatch", "k_plus_1 query has no bucket with K+1 matches")
        expected_unscoped = {
            "truncated": total > limit,
            "work": {
                "algorithm": UNSCOPED_ALGORITHM,
                "bucket_lookups": 1,
                "candidate_entries_accessed": min(total, limit + 1),
                "path_comparisons": 0,
                "entries_returned": min(total, limit),
            },
        }
        unscoped = item["unscoped"]
        _v_exact(unscoped, unscoped_keys, f"queries[{qi}].unscoped")
        for field in ("expected", "baseline", "candidate"):
            _v_exact(unscoped[field], expected_unscoped_keys, f"queries[{qi}].unscoped.{field}")
            _v_bool(unscoped[field]["truncated"], f"queries[{qi}].unscoped.{field}.truncated")
            _v_work_unscoped(unscoped[field]["work"], f"queries[{qi}].unscoped.{field}.work")
            _v_hex64(unscoped[field]["rows_sha256"], f"queries[{qi}].unscoped.{field}.rows_sha256")
            _v_req(unscoped[field]["truncated"] is expected_unscoped["truncated"], "oracle_truncation_mismatch", "unscoped truncated differs from oracle")
            _v_req(unscoped[field]["work"] == expected_unscoped["work"], "work_mismatch", "unscoped work differs from oracle")
        _v_req(
            unscoped["baseline"]["rows_sha256"] == unscoped["candidate"]["rows_sha256"] == unscoped["expected"]["rows_sha256"],
            "result_parity_mismatch",
            "unscoped result digests differ from oracle",
        )
        for key in ("baseline_latency_ns", "candidate_latency_ns"):
            arr = unscoped[key]
            _v_req(isinstance(arr, list) and len(arr) == sample_count_expected, "sample_count_mismatch", "unscoped sample count mismatch")
            for value in arr:
                _v_int(value, f"queries[{qi}].unscoped.{key}", minimum=0)
        for prefix in ("baseline", "candidate"):
            med = _v_int(unscoped[f"{prefix}_median_ns"], f"queries[{qi}].{prefix}_median_ns")
            p95 = _v_int(unscoped[f"{prefix}_p95_ns"], f"queries[{qi}].{prefix}_p95_ns")
            arr = unscoped[f"{prefix}_latency_ns"]
            _v_req(med == nearest_rank(arr, 50), "derived_stat_mismatch", "unscoped median does not recompute")
            _v_req(p95 == nearest_rank(arr, 95), "derived_stat_mismatch", "unscoped p95 does not recompute")
        _v_req(unscoped["median_delta_ns"] == unscoped["candidate_median_ns"] - unscoped["baseline_median_ns"], "derived_stat_mismatch", "median delta mismatch")
        _v_req(unscoped["p95_delta_ns"] == unscoped["candidate_p95_ns"] - unscoped["baseline_p95_ns"], "derived_stat_mismatch", "p95 delta mismatch")
        _v_req(unscoped["median_ratio"] == ratio(unscoped["candidate_median_ns"], unscoped["baseline_median_ns"]), "derived_stat_mismatch", "median ratio mismatch")
        _v_req(unscoped["p95_ratio"] == ratio(unscoped["candidate_p95_ns"], unscoped["baseline_p95_ns"]), "derived_stat_mismatch", "p95 ratio mismatch")
        for field in ("result_parity_ok", "oracle_parity_ok", "work_equivalence_ok"):
            _v_req(unscoped[field] is True, "report_failed", f"unscoped {field} must be true")
        for delta_val, counter in (
            (unscoped["median_delta_ns"], "median"),
            (unscoped["p95_delta_ns"], "p95"),
        ):
            if delta_val < 0:
                if counter == "median":
                    neg_median += 1
                else:
                    neg_p95 += 1
            elif delta_val > 0:
                if counter == "median":
                    pos_median += 1
                else:
                    pos_p95 += 1
            else:
                if counter == "median":
                    zero_median += 1
                else:
                    zero_p95 += 1
        scoped_list = item["scoped_by_mount"]
        _v_req(isinstance(scoped_list, list) and len(scoped_list) == catalog_mounts, "report_invalid", "scoped_by_mount count differs from catalog mounts")
        seen_aliases: set[str] = set()
        for si, scoped in enumerate(scoped_list):
            _v_exact(scoped, scoped_keys, f"queries[{qi}].scoped[{si}]")
            alias = scoped["mount_alias"]
            _v_req(alias == aliases[si], "report_invalid", "scoped alias order mismatch")
            _v_req(alias not in seen_aliases, "report_invalid", "duplicate scoped alias")
            seen_aliases.add(alias)
            scoped_count = _v_int(scoped["oracle_mount_match_count"], f"queries[{qi}].scoped[{si}].oracle_mount_match_count")
            _v_req(scoped_count <= total, "oracle_mismatch", "scoped count exceeds unscoped total")
            expected_probes = expected_alias_probes[alias]
            expected_scoped_work = {
                "algorithm": SCOPED_ALGORITHM,
                "selector_validation_probes": expected_probes,
                "mount_scope_lookups": 1,
                "bucket_lookups": 1,
                "ownership_checks": 0,
                "candidate_entries_accessed": min(scoped_count, limit + 1),
                "path_comparisons": 0,
                "entries_returned": min(scoped_count, limit),
            }
            _v_work_scoped(scoped["work"], f"queries[{qi}].scoped[{si}].work")
            _v_work_scoped(scoped["expected_work"], f"queries[{qi}].scoped[{si}].expected_work")
            _v_req(scoped["work"] == expected_scoped_work, "work_mismatch", "scoped work differs from oracle expected work")
            _v_req(scoped["expected_work"] == expected_scoped_work, "work_mismatch", "scoped expected_work differs from recomputation")
            _v_req(scoped["truncated"] is (scoped_count > limit), "oracle_truncation_mismatch", "scoped truncation differs from oracle")
            _v_req(scoped["oracle_truncation_matches"] is True, "oracle_truncation_mismatch", "scoped truncation flag wrong")
            _v_req(scoped["work_matches_oracle"] is True, "work_mismatch", "scoped work flag wrong")
            _v_req(scoped["identity_echo_ok"] is True, "identity_mismatch", "scoped identity echo flag wrong")
            _v_req(scoped["diagnostic_only"] is True, "scoped_comparison_invalid", "scoped latency not marked diagnostic_only")
            _v_hex64(scoped["rows_sha256"], f"queries[{qi}].scoped[{si}].rows_sha256")
            _v_hex64(scoped["oracle_rows_sha256"], f"queries[{qi}].scoped[{si}].oracle_rows_sha256")
            _v_req(scoped["rows_sha256"] == scoped["oracle_rows_sha256"], "result_parity_mismatch", "scoped rows digest differs from oracle")
            _v_req(scoped["oracle_parity_ok"] is True, "report_failed", "scoped oracle parity flag wrong")
            arr = scoped["latency_ns"]
            _v_req(isinstance(arr, list) and len(arr) == sample_count_expected, "sample_count_mismatch", "scoped sample count mismatch")
            for value in arr:
                _v_int(value, f"queries[{qi}].scoped[{si}].latency_ns", minimum=0)
            _v_int(scoped["median_ns"], f"queries[{qi}].scoped[{si}].median_ns")
            _v_int(scoped["p95_ns"], f"queries[{qi}].scoped[{si}].p95_ns")
            _v_req(scoped["median_ns"] == nearest_rank(arr, 50), "derived_stat_mismatch", "scoped median does not recompute")
            _v_req(scoped["p95_ns"] == nearest_rank(arr, 95), "derived_stat_mismatch", "scoped p95 does not recompute")
        scoped_counts = [int(entry["oracle_mount_match_count"]) for entry in scoped_list]
        _v_req(sum(1 for count in scoped_counts if count > 0) == spread, "oracle_mismatch", "mount spread differs from scoped mount match counts")
        _v_req(max(scoped_counts, default=0) == max_spread, "oracle_mismatch", "max mount matches differs from scoped counts")
        _v_req(sum(scoped_counts) + unowned_matches == total, "oracle_mismatch", "oracle total differs from scoped plus unowned matches")

    # Distribution recomputation.
    dist = report["query_distribution"]
    dist_keys = {
        "queries_total",
        "unscoped_queries",
        "scoped_queries",
        "categories_covered",
        "categories_missing",
        "missing_detail",
        "k_values_covered",
        "exact_k_limits_present",
        "k_plus_1_limits_present",
        "samples_per_query_per_side",
        "unscoped_latency_samples_per_side",
        "scoped_latency_samples",
        "negative_median_delta_queries",
        "negative_p95_delta_queries",
        "positive_median_delta_queries",
        "positive_p95_delta_queries",
        "zero_median_delta_queries",
        "zero_p95_delta_queries",
    }
    _v_exact(dist, dist_keys, "query_distribution")
    covered = sorted(category_counts.keys(), key=lambda x: QUERY_CATEGORIES.index(x))
    missing = [c for c in QUERY_CATEGORIES if c not in category_counts]
    _v_req(dist["queries_total"] == len(queries), "derived_summary_mismatch", "queries_total mismatch")
    _v_req(dist["unscoped_queries"] == len(queries), "derived_summary_mismatch", "unscoped_queries mismatch")
    _v_req(dist["scoped_queries"] == len(queries) * catalog_mounts, "derived_summary_mismatch", "scoped_queries mismatch")
    _v_req(dist["categories_covered"] == covered, "derived_summary_mismatch", "categories_covered mismatch")
    _v_req(dist["categories_missing"] == missing, "derived_summary_mismatch", "categories_missing mismatch")
    _v_req(isinstance(dist["missing_detail"], list) and all(isinstance(s, str) for s in dist["missing_detail"]), "report_invalid", "missing_detail invalid")
    _v_req(dist["k_values_covered"] == sorted(k_values), "derived_summary_mismatch", "k_values_covered mismatch")
    exact_present = sorted({q["limit"] for q in queries if q["category"] == "exact_k"})
    over_present = sorted({q["limit"] for q in queries if q["category"] == "k_plus_1"})
    _v_req(dist["exact_k_limits_present"] == exact_present, "derived_summary_mismatch", "exact_k limits mismatch")
    _v_req(dist["k_plus_1_limits_present"] == over_present, "derived_summary_mismatch", "k_plus_1 limits mismatch")
    _v_req(dist["samples_per_query_per_side"] == sample_count_expected, "sample_count_mismatch", "samples_per_query mismatch")
    _v_req(dist["unscoped_latency_samples_per_side"] == sample_count_expected * len(queries), "derived_summary_mismatch", "unscoped samples total mismatch")
    _v_req(dist["scoped_latency_samples"] == sample_count_expected * len(queries) * catalog_mounts, "derived_summary_mismatch", "scoped samples total mismatch")
    _v_req(dist["negative_median_delta_queries"] == neg_median, "derived_summary_mismatch", "negative median count mismatch")
    _v_req(dist["negative_p95_delta_queries"] == neg_p95, "derived_summary_mismatch", "negative p95 count mismatch")
    _v_req(dist["positive_median_delta_queries"] == pos_median, "derived_summary_mismatch", "positive median count mismatch")
    _v_req(dist["positive_p95_delta_queries"] == pos_p95, "derived_summary_mismatch", "positive p95 count mismatch")
    _v_req(dist["zero_median_delta_queries"] == zero_median, "derived_summary_mismatch", "zero median count mismatch")
    _v_req(dist["zero_p95_delta_queries"] == zero_p95, "derived_summary_mismatch", "zero p95 count mismatch")
    if not is_authorized:
        _v_req(not missing, "fixture_identity_mismatch", "synthetic fixture must cover all query categories")
        _v_req(exact_present == list(LIMIT_VALUES), "fixture_identity_mismatch", "synthetic fixture must cover exact K=1/20/100")
        _v_req(over_present == list(LIMIT_VALUES), "fixture_identity_mismatch", "synthetic fixture must cover K+1=1/20/100")

    # Paired common stage reader counts: both sides run only the identical
    # unscoped warmup + measured sequence; no scoped query or control belongs here.
    for pair in load_pairs:
        for side in SIDES:
            rec = pair[side]
            expected_unscoped = len(queries) * QUERY_REPEATS_PER_PROCESS
            expected_warmup = len(queries)
            _v_req(rec["measured_unscoped_samples"] == expected_unscoped, "sample_count_mismatch", "paired common reader unscoped sample count mismatch")
            _v_req(rec["measured_scoped_samples"] == 0, "stage_isolation_invalid", "paired common reader contains scoped samples")
            _v_req(rec["warmup_samples_discarded"] == expected_warmup, "report_invalid", "paired common reader warmup count mismatch")
            _v_req(rec["control_queries_executed"] == 0, "stage_isolation_invalid", "paired common reader contains scoped controls")

    # Candidate scoped extra stage readers: clearly separate from paired load,
    # bound to the extra launch transcript, and never included in load_summary.
    extra_readers = report["extra_stage_readers"]
    _v_req(
        isinstance(extra_readers, list) and len(extra_readers) == PAIRED_LOAD_PAIRS,
        "stage_isolation_invalid",
        "extra stage reader list length mismatch",
    )
    extra_reader_keys = {
        "reader_id",
        "execution_index",
        "pair_index",
        "side",
        "stage",
        "paired_load_metrics_included",
        "code_commit",
        "version",
        "index_format",
        "dirty",
        "supports_mount_scoped",
        "load_elapsed_ns",
        "process_ready_elapsed_ns",
        "total_process_elapsed_ns",
        "memory_start",
        "memory_after_load",
        "memory_end",
        "file_count",
        "directory_index_stats",
        "loaded_snapshot_matches_requested",
        "warmup_samples_discarded",
        "measured_scoped_samples",
        "control_queries_executed",
    }
    for index, rec in enumerate(extra_readers):
        _v_exact(rec, extra_reader_keys, f"extra_stage_readers[{index}]")
        extra_entry = extra_transcript_by_pair.get(index)
        _v_req(extra_entry is not None, "schedule_invalid", "extra reader missing from extra launch transcript")
        _v_req(
            rec["reader_id"] == extra_entry["reader_id"]
            and rec["execution_index"] == extra_entry["execution_index"]
            and rec["pair_index"] == extra_entry["pair_index"]
            and rec["side"] == "candidate"
            and rec["stage"] == "candidate_scoped_extra",
            "schedule_invalid",
            "extra stage reader is not bound to candidate scoped extra launch transcript",
        )
        _v_req(rec["paired_load_metrics_included"] is False, "stage_isolation_invalid", "extra stage reader must not be included in paired load")
        _v_req(rec["code_commit"] == candidate["code_commit"], "wrong_ab", "extra stage reader commit mismatch")
        _v_req(rec["version"] == candidate["version"] and rec["index_format"] == candidate["index_format"], "wrong_ab", "extra stage reader version/format mismatch")
        _v_req(rec["dirty"] == "false", "wrong_build", "extra stage reader dirty must be false")
        _v_req(rec["supports_mount_scoped"] is True, "wrong_ab", "extra stage reader scoped support mismatch")
        _v_int(rec["load_elapsed_ns"], f"extra_stage_readers[{index}].load_elapsed_ns", minimum=1)
        _v_int(rec["process_ready_elapsed_ns"], f"extra_stage_readers[{index}].process_ready_elapsed_ns", minimum=1)
        _v_int(rec["total_process_elapsed_ns"], f"extra_stage_readers[{index}].total_process_elapsed_ns", minimum=1)
        _v_req(rec["total_process_elapsed_ns"] >= rec["load_elapsed_ns"], "report_invalid", "extra stage total time below load elapsed")
        for field in ("memory_start", "memory_after_load", "memory_end"):
            mem = _v_memory(rec[field], f"extra_stage_readers[{index}].{field}")
            _v_req(mem["rss_bytes"] is not None and mem["peak_rss_bytes"] is not None, "report_invalid", "extra reader RSS unavailable")
            _v_req(mem["peak_rss_bytes"] >= mem["rss_bytes"], "report_invalid", "extra reader peak RSS below RSS")
        _v_req(rec["file_count"] == aggregate["files"], "artifact_aggregate_mismatch", "extra stage reader file count differs from aggregate")
        _v_stats(rec["directory_index_stats"], "candidate", f"extra_stage_readers[{index}].directory_index_stats")
        _v_req(rec["directory_index_stats"] == cand_stats, "incremental_stats_inconsistent", "extra stage candidate stats differ from paired candidate stats")
        _v_req(rec["loaded_snapshot_matches_requested"] is True, "identity_mismatch", "extra stage reader pin not loaded")
        _v_req(rec["warmup_samples_discarded"] == len(queries) * catalog_mounts, "sample_count_mismatch", "extra stage scoped warmup count mismatch")
        _v_req(rec["measured_scoped_samples"] == len(queries) * catalog_mounts * QUERY_REPEATS_PER_PROCESS, "sample_count_mismatch", "extra stage scoped measured count mismatch")
        _v_req(rec["control_queries_executed"] == 5, "sample_count_mismatch", "extra stage control count mismatch")
    _v_req(len(load_pairs) == PAIRED_LOAD_PAIRS, "stage_isolation_invalid", "extra stage leaked into paired load_pairs")

    # Stage contract binds common/extra actual query sequences and load boundary.
    limits = [item["limit"] for item in queries]
    expected_common_digest = canonical_digest(
        [
            expected_unscoped_public_sequence(limits, pair_index)
            for pair_index in range(PAIRED_LOAD_PAIRS)
        ]
    )
    expected_extra_digest = canonical_digest(
        [
            expected_scoped_public_sequence(limits, catalog_mounts, pair_index)
            for pair_index in range(PAIRED_LOAD_PAIRS)
        ]
    )
    stage_contract = report["stage_contract"]
    _v_exact(stage_contract, {"paired_unscoped_common", "candidate_scoped_extra"}, "stage_contract")
    paired_stage = stage_contract["paired_unscoped_common"]
    paired_stage_keys = {
        "stage_id",
        "runs_before_candidate_scoped_extra",
        "paired_load_metrics_included",
        "included_in_load_pairs",
        "process_count",
        "baseline_processes",
        "candidate_processes",
        "warmup_queries_per_process",
        "measured_queries_per_process",
        "scoped_queries_in_stage",
        "scoped_controls_in_stage",
        "unscoped_sequence_baseline_sha256",
        "unscoped_sequence_candidate_sha256",
        "unscoped_sequence_identical",
        "warmup_scope",
        "query_order_policy",
    }
    _v_exact(paired_stage, paired_stage_keys, "stage_contract.paired_unscoped_common")
    expected_paired_stage = {
        "stage_id": "paired_unscoped_common",
        "runs_before_candidate_scoped_extra": True,
        "paired_load_metrics_included": True,
        "included_in_load_pairs": True,
        "process_count": PAIRED_LOAD_PAIRS * 2,
        "baseline_processes": PAIRED_LOAD_PAIRS,
        "candidate_processes": PAIRED_LOAD_PAIRS,
        "warmup_queries_per_process": len(queries),
        "measured_queries_per_process": len(queries) * QUERY_REPEATS_PER_PROCESS,
        "scoped_queries_in_stage": 0,
        "scoped_controls_in_stage": 0,
        "unscoped_sequence_baseline_sha256": expected_common_digest,
        "unscoped_sequence_candidate_sha256": expected_common_digest,
        "unscoped_sequence_identical": True,
        "warmup_scope": WARMUP_SCOPE,
        "query_order_policy": QUERY_ORDER_POLICY,
    }
    for key, expected_value in expected_paired_stage.items():
        _v_req(
            paired_stage[key] == expected_value,
            "stage_isolation_invalid",
            f"paired common stage contract mismatch: {key}",
        )
    extra_stage = stage_contract["candidate_scoped_extra"]
    extra_stage_keys = {
        "stage_id",
        "runs_after_paired_unscoped_common",
        "paired_load_metrics_included",
        "included_in_load_pairs",
        "candidate_only",
        "process_count",
        "baseline_processes",
        "candidate_processes",
        "warmup_queries_per_process",
        "measured_queries_per_process",
        "control_queries_per_process",
        "unscoped_queries_in_stage",
        "scoped_sequence_sha256",
        "scoped_latency_diagnostic_only",
        "warmup_scope",
        "query_order_policy",
    }
    _v_exact(extra_stage, extra_stage_keys, "stage_contract.candidate_scoped_extra")
    expected_extra_stage = {
        "stage_id": "candidate_scoped_extra",
        "runs_after_paired_unscoped_common": True,
        "paired_load_metrics_included": False,
        "included_in_load_pairs": False,
        "candidate_only": True,
        "process_count": PAIRED_LOAD_PAIRS,
        "baseline_processes": 0,
        "candidate_processes": PAIRED_LOAD_PAIRS,
        "warmup_queries_per_process": len(queries) * catalog_mounts,
        "measured_queries_per_process": len(queries) * catalog_mounts * QUERY_REPEATS_PER_PROCESS,
        "control_queries_per_process": 5,
        "unscoped_queries_in_stage": 0,
        "scoped_sequence_sha256": expected_extra_digest,
        "scoped_latency_diagnostic_only": True,
        "warmup_scope": WARMUP_SCOPE,
        "query_order_policy": SCOPED_QUERY_ORDER_POLICY,
    }
    for key, expected_value in expected_extra_stage.items():
        _v_req(
            extra_stage[key] == expected_value,
            "stage_isolation_invalid",
            f"candidate scoped extra stage contract mismatch: {key}",
        )

    # Selector controls recomputation.
    sc = report["selector_controls"]
    sc_keys = {
        "catalog_mount_count",
        "selection_present",
        "max_probes_per_search",
        "successful_query_probes_ok",
        "hit_and_no_hit_probes_same_per_mount",
        "wrong_pin",
        "unknown_mount",
        "empty_mount",
        "invalid_mount",
        "invalid_limit",
    }
    _v_exact(sc, sc_keys, "selector_controls")
    _v_req(sc["catalog_mount_count"] == catalog_mounts, "selector_probe_mismatch", "selector catalog count mismatch")
    _v_req(sc["selection_present"] is selection_present, "selector_probe_mismatch", "selection flag mismatch")
    bound = max_probes_per_search(catalog_mounts)
    _v_req(sc["max_probes_per_search"] == bound, "selector_probe_mismatch", "probe bound mismatch")
    _v_req(sc["successful_query_probes_ok"] is True, "selector_probe_mismatch", "successful probes flag wrong")
    _v_req(sc["hit_and_no_hit_probes_same_per_mount"] is True, "selector_probe_mismatch", "hit/no-hit probe parity flag wrong")
    _v_exact(sc["wrong_pin"], {"error_kind", "selector_validation_probes", "ok"}, "selector_controls.wrong_pin")
    _v_req(sc["wrong_pin"]["error_kind"] == "SnapshotMismatch" and sc["wrong_pin"]["selector_validation_probes"] == 0 and sc["wrong_pin"]["ok"] is True, "selector_probe_mismatch", "wrong pin control mismatch")
    _v_exact(sc["unknown_mount"], {"error_kind", "selector_validation_probes", "within_bound", "ok"}, "selector_controls.unknown_mount")
    expected_unknown_kind = "MountNotInCapturedSelection" if selection_present else "UnknownMount"
    _v_req(sc["unknown_mount"]["error_kind"] == expected_unknown_kind, "selector_probe_mismatch", "unknown mount error kind mismatch")
    _v_req(_is_int(sc["unknown_mount"]["selector_validation_probes"]) and 1 <= sc["unknown_mount"]["selector_validation_probes"] <= bound, "selector_probe_mismatch", "unknown mount probes out of bound")
    _v_req(sc["unknown_mount"]["within_bound"] is True and sc["unknown_mount"]["ok"] is True, "selector_probe_mismatch", "unknown mount control not ok")
    _v_exact(sc["empty_mount"], {"error_kind", "selector_validation_probes", "ok"}, "selector_controls.empty_mount")
    _v_req(sc["empty_mount"]["error_kind"] == "EmptyMountSelector" and sc["empty_mount"]["selector_validation_probes"] == 0 and sc["empty_mount"]["ok"] is True, "selector_probe_mismatch", "empty mount control mismatch")
    _v_exact(sc["invalid_mount"], {"error_kind", "selector_validation_probes", "ok"}, "selector_controls.invalid_mount")
    _v_req(sc["invalid_mount"]["error_kind"] == "InvalidMountSelector" and sc["invalid_mount"]["selector_validation_probes"] == 0 and sc["invalid_mount"]["ok"] is True, "selector_probe_mismatch", "invalid mount control mismatch")
    _v_exact(sc["invalid_limit"], {"error_kind", "selector_validation_probes", "expected_probes_for_alias", "ok"}, "selector_controls.invalid_limit")
    expected_first_probes = expected_alias_probes[aliases[0]]
    _v_req(sc["invalid_limit"]["error_kind"] == "InvalidLimit" and sc["invalid_limit"]["selector_validation_probes"] == expected_first_probes and sc["invalid_limit"]["expected_probes_for_alias"] == expected_first_probes and sc["invalid_limit"]["ok"] is True, "selector_probe_mismatch", "invalid limit control mismatch")
    # Verify successful scoped work probes equal expected alias probes for every query/mount.
    for item in queries:
        for si, scoped in enumerate(item["scoped_by_mount"]):
            _v_req(scoped["work"]["selector_validation_probes"] == expected_alias_probes[aliases[si]], "selector_probe_mismatch", "scoped query probes differ from selector model")

    # Controls recomputation.
    controls = report["controls"]
    control_keys = {
        "baseline_build_identity_ok",
        "candidate_build_identity_ok",
        "side_build_distinct_ok",
        "fixture_identity_ok",
        "artifact_identity_unchanged",
        "read_only_reuse_ok",
        "unscoped_result_parity_ok",
        "unscoped_work_equivalence_ok",
        "unscoped_oracle_all_ok",
        "scoped_oracle_all_ok",
        "scoped_work_all_ok",
        "selector_controls_ok",
        "load_schedule_interleaved_ok",
        "launch_transcript_ok",
        "stage_isolation_ok",
        "unscoped_sequence_identity_ok",
        "paired_load_count_ok",
        "query_repeat_count_ok",
        "incremental_stats_consistency_ok",
        "redaction_self_check_ok",
        "no_private_path_leak",
        "os_cache_uncontrolled_disclosed",
        "no_cold_disk_or_slo_claim",
        "measurement_boundary_consistent_ok",
        "scoped_latency_diagnostic_only_ok",
    }
    _v_exact(controls, control_keys, "controls")
    expected_controls = {
        "baseline_build_identity_ok": True,
        "candidate_build_identity_ok": True,
        "side_build_distinct_ok": baseline["meter_sha256"] != candidate["meter_sha256"],
        "fixture_identity_ok": True,
        "artifact_identity_unchanged": artifact["artifact_identity_unchanged"],
        "read_only_reuse_ok": artifact["read_only_reuse"],
        "unscoped_result_parity_ok": True,
        "unscoped_work_equivalence_ok": True,
        "unscoped_oracle_all_ok": True,
        "scoped_oracle_all_ok": True,
        "scoped_work_all_ok": True,
        "selector_controls_ok": True,
        "load_schedule_interleaved_ok": True,
        "launch_transcript_ok": True,
        "stage_isolation_ok": True,
        "unscoped_sequence_identity_ok": True,
        "paired_load_count_ok": len(load_pairs) == PAIRED_LOAD_PAIRS,
        "query_repeat_count_ok": sample_count_expected >= 20,
        "incremental_stats_consistency_ok": True,
        "redaction_self_check_ok": True,
        "no_private_path_leak": True,
        "os_cache_uncontrolled_disclosed": True,
        "no_cold_disk_or_slo_claim": True,
        "measurement_boundary_consistent_ok": True,
        "scoped_latency_diagnostic_only_ok": True,
    }
    for key, expected_val in expected_controls.items():
        _v_bool(controls[key], f"controls.{key}")
        _v_req(controls[key] is expected_val, "control_failed", f"control {key} mismatch")
    if require_passed:
        _v_req(all(controls.values()), "control_failed", "controls not all true")

    # Verdict recomputation.
    verdict = report["verdict"]
    verdict_keys = {
        "measurement_valid",
        "controls_ok",
        "conclusion",
        "recommendation",
        "evidence_sufficient_for_http_web_adaptation",
        "adaptation_rule",
        "limitations",
    }
    _v_exact(verdict, verdict_keys, "verdict")
    _v_req(verdict["measurement_valid"] is all(controls.values()), "verdict_invalid", "measurement_valid mismatch")
    _v_req(verdict["controls_ok"] is all(controls.values()), "verdict_invalid", "controls_ok mismatch")
    _v_req(verdict["adaptation_rule"] == SELECTOR_PROPOSAL_RULE, "verdict_invalid", "verdict rule mismatch")
    _v_req(verdict["limitations"] == PUBLIC_LIMITATIONS, "verdict_invalid", "limitations mismatch")
    if is_authorized:
        evidence, recommendation = adaptation_evidence_decision(queries, recomputed_load_summary, incremental, all(controls.values()))
        _v_req(verdict["conclusion"] == "authorized_measurement_completed", "verdict_invalid", "authorized conclusion mismatch")
        _v_req(verdict["evidence_sufficient_for_http_web_adaptation"] is evidence, "verdict_invalid", "authorized evidence decision mismatch")
        _v_req(verdict["recommendation"] == recommendation, "verdict_invalid", "authorized recommendation mismatch")
    else:
        _v_req(verdict["conclusion"] == "synthetic_method_validated", "verdict_invalid", "synthetic conclusion mismatch")
        _v_req(verdict["evidence_sufficient_for_http_web_adaptation"] is False, "verdict_invalid", "synthetic must not claim real adaptation evidence")
        _v_req(verdict["recommendation"] == "not_applicable_synthetic_method_validation", "verdict_invalid", "synthetic recommendation mismatch")

    redaction = report["redaction"]
    _v_exact(redaction, {"self_check_ok", "private_markers_checked"}, "redaction")
    _v_req(redaction["self_check_ok"] is True, "redaction_self_check_failed", "redaction self check not true")
    _v_int(redaction["private_markers_checked"], "redaction.private_markers_checked", minimum=1)


def validate_preflight_report(report: Any, *, require_ready: bool = False) -> None:
    top_keys = {
        "schema",
        "schema_version",
        "tool",
        "tool_sha256",
        "meter_source_sha256",
        "kind",
        "issue",
        "parent_issue",
        "baseline_commit",
        "candidate_commit",
        "required_index_format",
        "required_snapshot_aggregate",
        "intended_launch_schedule",
        "intended_stage_order",
        "status",
        "blocker",
        "blocker_detail_code",
        "artifact_checks",
        "headroom",
        "environment",
        "measurement_executed",
        "index_rebuilt",
        "capture_performed",
        "private_environment_accessed",
        "new_permissions_requested",
        "artifact_fingerprint_checked",
        "redaction",
        "limitations",
    }
    _v_forbidden_scan(report)
    _v_exact(report, top_keys, "preflight_report")
    _v_req(report["schema"] == PREFLIGHT_SCHEMA and report["schema_version"] == PREFLIGHT_SCHEMA_VERSION, "report_invalid", "preflight schema mismatch")
    _v_req(report["tool"] == TOOL, "report_invalid", "preflight tool mismatch")
    _v_req(report["tool_sha256"] == current_tool_sha256(), "tool_sha256_mismatch", "preflight tool_sha256 mismatch")
    _v_req(report["meter_source_sha256"] == meter_source_sha256(), "meter_source_sha256_mismatch", "preflight meter source mismatch")
    _v_req(report["kind"] == PREFLIGHT_KIND, "report_invalid", "preflight kind mismatch")
    _v_req(report["issue"] == 280 and report["parent_issue"] == 38, "report_invalid", "preflight issue mismatch")
    _v_req(report["baseline_commit"] == BASELINE_COMMIT and report["candidate_commit"] == CANDIDATE_COMMIT, "wrong_sha", "preflight commits mismatch")
    _v_req(report["required_index_format"] == AUTHORIZED_INDEX_FORMAT, "report_invalid", "preflight required format mismatch")
    _v_req(report["required_snapshot_aggregate"] == AUTHORIZED_SNAPSHOT_AGGREGATE, "artifact_aggregate_mismatch", "preflight required aggregate mismatch")
    _v_req(report["intended_launch_schedule"] == _query_order_public(), "schedule_invalid", "preflight intended launch schedule mismatch")
    _v_req(report["intended_stage_order"] == ["paired_unscoped_common", "candidate_scoped_extra"], "schedule_invalid", "preflight intended stage order mismatch")
    _v_req(report["status"] in ("blocked", "ready"), "report_invalid", "preflight status invalid")
    _v_req(report["blocker"] is None if report["status"] == "ready" else isinstance(report["blocker"], str), "report_invalid", "preflight blocker/status mismatch")
    if report["status"] == "blocked":
        _v_req(report["blocker"] in {
            "authorized_android17_artifact_unavailable",
            "artifact_identity_or_scale_mismatch",
            "workspace_mount_catalog_unsupported",
            "insufficient_headroom",
            "build_identity_unavailable",
            "headroom_unmeasurable",
        }, "report_invalid", "preflight blocker enum invalid")
    else:
        _v_req(report["blocker"] is None, "report_invalid", "ready preflight blocker must be null")
    _v_req(isinstance(report["blocker_detail_code"], str) and re.fullmatch(r"[a-z0-9_]+", report["blocker_detail_code"]), "report_invalid", "blocker detail code invalid")
    checks = report["artifact_checks"]
    check_keys = {
        "artifact_root_provided",
        "artifact_exists",
        "readable",
        "current_present",
        "manifest_present",
        "index_format_22",
        "aggregate_scale_match",
        "workspace_mount_catalog_supported",
        "read_only_fingerprint_available",
        "baseline_checkout_object_present",
        "candidate_checkout_object_present",
    }
    _v_exact(checks, check_keys, "preflight.artifact_checks")
    for key in check_keys:
        _v_bool(checks[key], f"preflight.artifact_checks.{key}")
    if report["status"] == "ready":
        _v_req(checks["baseline_checkout_object_present"] is True, "wrong_sha", "baseline git object missing")
        _v_req(checks["candidate_checkout_object_present"] is True, "wrong_sha", "candidate git object missing")
    headroom = report["headroom"]
    _v_exact(headroom, {"disk_free_bytes", "mem_available_bytes", "min_disk_free_bytes", "min_mem_available_bytes", "headroom_ok", "headroom_basis"}, "preflight.headroom")
    _v_int(headroom["disk_free_bytes"], "headroom.disk_free_bytes")
    if headroom["mem_available_bytes"] is None:
        _v_req(headroom["headroom_ok"] is False, "report_invalid", "unmeasurable memory cannot be ok")
    else:
        _v_int(headroom["mem_available_bytes"], "headroom.mem_available_bytes")
    _v_int(headroom["min_disk_free_bytes"], "headroom.min_disk_free_bytes")
    _v_int(headroom["min_mem_available_bytes"], "headroom.min_mem_available_bytes")
    _v_bool(headroom["headroom_ok"], "headroom.headroom_ok")
    _v_req(headroom["min_disk_free_bytes"] == MIN_DISK_FREE_BYTES and headroom["min_mem_available_bytes"] == MIN_MEM_AVAILABLE_BYTES, "report_invalid", "headroom thresholds mismatch")
    expected_headroom = headroom["disk_free_bytes"] >= MIN_DISK_FREE_BYTES and headroom["mem_available_bytes"] is not None and headroom["mem_available_bytes"] >= MIN_MEM_AVAILABLE_BYTES
    _v_req(headroom["headroom_ok"] is expected_headroom, "report_invalid", "headroom_ok inconsistent")
    _v_req(headroom["headroom_basis"] == "os_host_free_disk_and_available_memory_only_not_artifact_size", "report_invalid", "headroom basis mismatch")
    env = report["environment"]
    _v_exact(env, {"os_family", "os_arch", "python", "cpu_logical"}, "preflight.environment")
    _v_req(env["os_family"] in ("Windows", "Linux", "Darwin"), "report_invalid", "preflight os invalid")
    _v_req(env["os_arch"] in ("AMD64", "x86_64", "aarch64", "arm64"), "report_invalid", "preflight arch invalid")
    _v_req(isinstance(env["python"], str) and re.fullmatch(r"\d+\.\d+\.\d+", env["python"]), "report_invalid", "preflight python invalid")
    _v_int(env["cpu_logical"], "preflight.environment.cpu_logical", minimum=1)
    _v_req(report["measurement_executed"] is False, "preflight_invalid", "preflight must not execute measurement")
    _v_req(report["index_rebuilt"] is False, "preflight_invalid", "preflight must not rebuild index")
    _v_req(report["capture_performed"] is False, "preflight_invalid", "preflight must not capture")
    _v_req(report["private_environment_accessed"] is False, "preflight_invalid", "preflight must not access new private env")
    _v_req(report["new_permissions_requested"] is False, "preflight_invalid", "preflight must not request permissions")
    _v_bool(report["artifact_fingerprint_checked"], "preflight.artifact_fingerprint_checked")
    if report["status"] == "ready":
        _v_req(all(checks.values()), "artifact_invalid", "ready preflight requires all artifact checks")
        _v_req(headroom["headroom_ok"] is True, "resource_blocker", "ready preflight requires headroom")
        _v_req(report["artifact_fingerprint_checked"] is True, "artifact_invalid", "ready preflight requires fingerprint check")
    if require_ready:
        _v_req(report["status"] == "ready", "preflight_blocked", "preflight is blocked")
    redaction = report["redaction"]
    _v_exact(redaction, {"self_check_ok", "private_markers_checked"}, "preflight.redaction")
    _v_req(redaction["self_check_ok"] is True, "redaction_self_check_failed", "preflight redaction not ok")
    _v_int(redaction["private_markers_checked"], "preflight.redaction.private_markers_checked", minimum=1)
    _v_req(report["limitations"] == PREFLIGHT_LIMITATIONS, "report_invalid", "preflight limitations mismatch")
    if report["status"] == "ready":
        _v_forbidden_scan(report)


# ---------------------------------------------------------------- fixture / preflight / authorized drivers


def _git_output(repo: Path, args: list[str], *, timeout: int = 120) -> str:
    try:
        proc = subprocess.run(
            ["git", "-C", str(repo), *args],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
        )
    except (OSError, subprocess.TimeoutExpired):
        fail("git_failed", "git command failed to run")
    if proc.returncode != 0:
        fail("git_failed", "git command failed")
    return proc.stdout


def find_xref_binary(explicit: str | None) -> Path:
    candidates: list[Path] = []
    if explicit:
        candidates.append(Path(explicit))
    for env_name in ("XREF_BIN", "XREF_CANDIDATE_BIN", "XREF_BASELINE_BIN"):
        val = os.environ.get(env_name)
        if val:
            candidates.append(Path(val))
    candidates.extend([
        REPO_ROOT / "target" / "release" / "xref.exe",
        REPO_ROOT / "target" / "release" / "xref",
    ])
    for candidate in candidates:
        if not candidate.is_file():
            continue
        try:
            proc = subprocess.run(
                [str(candidate), "build-info"],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=30,
            )
        except (OSError, subprocess.TimeoutExpired):
            continue
        if proc.returncode != 0:
            continue
        fields = {}
        for line in proc.stdout.splitlines():
            if ":" in line:
                key, value = line.split(":", 1)
                fields[key.strip()] = value.strip()
        if fields.get("dirty") == "false" and fields.get("index_format") == "22" and _hex40(fields.get("commit")):
            return candidate
    fail("xref_binary_missing", "clean dirty=false format22 xref binary not found; set XREF_BIN")


def find_meter_binary(explicit: str | None, env_name: str, default_name: str) -> Path:
    candidates: list[Path] = []
    if explicit:
        candidates.append(Path(explicit))
    val = os.environ.get(env_name)
    if val:
        candidates.append(Path(val))
    candidates.extend([
        REPO_ROOT / "target" / "release" / default_name,
        REPO_ROOT / "target" / "release" / (default_name + ".exe"),
        REPO_ROOT / "tools" / "bench-android17-basename-cost-meter" / "target" / "release" / default_name,
        REPO_ROOT / "tools" / "bench-android17-basename-cost-meter" / "target" / "release" / (default_name + ".exe"),
    ])
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    fail("meter_missing", f"meter binary not found; set {env_name} or build the measurement meter")


def _write_fixture_file(root: Path, rel: str, content: str) -> None:
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8", newline="\n")


def _git_mount(repo_dir: Path, files: list[tuple[str, str]], *, message: str, timestamp: int) -> str:
    for rel, content in files:
        _write_fixture_file(repo_dir, rel, content)
    env = os.environ.copy()
    env.update({
        "GIT_AUTHOR_DATE": f"{timestamp} +0000",
        "GIT_COMMITTER_DATE": f"{timestamp} +0000",
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_CONFIG_GLOBAL": os.devnull,
    })
    base = [
        "-c", "user.name=OpenXref Public Fixture",
        "-c", "user.email=fixture@example.test",
        "-c", "core.autocrlf=false",
        "-c", "core.precomposeunicode=false",
        "-c", "core.ignorecase=false",
        "-c", "commit.gpgsign=false",
    ]

    def run(args: list[str]) -> str:
        proc = subprocess.run(
            ["git", "-C", str(repo_dir), *base, *args],
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=120,
        )
        if proc.returncode != 0:
            fail("fixture_git_failed", "unable to build public synthetic git fixture")
        return proc.stdout.strip()

    run(["init", "-q"])
    run(["config", "core.autocrlf", "false"])
    run(["config", "core.precomposeunicode", "false"])
    run(["config", "core.ignorecase", "false"])
    run(["config", "core.quotepath", "false"])
    run(["add", "-A"])
    run(["commit", "-q", "-m", message])
    return run(["rev-parse", "HEAD"])


def build_synthetic_fixture(work_dir: Path) -> dict[str, Any]:
    """Create a deterministic public four-category multi-mount git workspace."""
    root = work_dir / "fixture_workspace"
    index_dir = work_dir / "fixture_index"
    root.mkdir(parents=True, exist_ok=True)
    mounts = ["m-a", "m-a/tools", "m-a2"]
    content = "int public_fixture(void) { return 1; }\n"
    generated: dict[str, str] = {}

    def add(files: list[tuple[str, str]], rel: str) -> None:
        files.append((rel, content))

    m_a_files: list[tuple[str, str]] = []
    for i in range(45):
        add(m_a_files, f"shared/high_{i:03d}/common.c")
    add(m_a_files, "shared/low_0/rare.c")
    add(m_a_files, "single/only1.c")
    for i in range(100):
        add(m_a_files, f"exact100/dir_{i:03d}/exact100.c")
    add(m_a_files, "nested/owner.c")
    m_tools_files: list[tuple[str, str]] = []
    for i in range(45):
        add(m_tools_files, f"shared/high_{i:03d}/common.c")
    add(m_tools_files, "shared/low_0/rare.c")
    add(m_tools_files, "over1/a/item.c")
    add(m_tools_files, "over1/b/item.c")
    for i in range(20):
        add(m_tools_files, f"exact20/dir_{i:02d}/exact20.c")
    add(m_tools_files, "nested/owner.c")
    add(m_tools_files, "nested/deeper/owner.c")
    m_a2_files: list[tuple[str, str]] = []
    for i in range(45):
        add(m_a2_files, f"shared/high_{i:03d}/common.c")
    add(m_a2_files, "shared/low_0/rare.c")
    add(m_a2_files, "only_here/only.c")
    for i in range(21):
        add(m_a2_files, f"over20/dir_{i:02d}/over20.c")
    for i in range(101):
        add(m_a2_files, f"over100/dir_{i:03d}/over100.c")
    for mount, files in (("m-a", m_a_files), ("m-a/tools", m_tools_files), ("m-a2", m_a2_files)):
        for rel, text in files:
            generated[f"{mount}/{rel}"] = text

    # Manifest declares all three mounts; nested mount is a gitlink in m-a.
    manifest = "<manifest>\n"
    manifest += '  <project name="public/root" path="m-a" revision="fixture/a"/>\n'
    manifest += '  <project name="public/root-tools" path="m-a/tools" revision="fixture/tools"/>\n'
    manifest += '  <project name="public/sibling" path="m-a2" revision="fixture/a2"/>\n'
    manifest += "</manifest>\n"
    _write_fixture_file(root, ".repo/manifest.xml", manifest)
    # Create nested mount repo first, then parent includes it as gitlink.
    _git_mount(root / "m-a/tools", m_tools_files, message="nested", timestamp=2800000101)
    (root / "m-a").mkdir(parents=True, exist_ok=True)
    for rel, text in m_a_files:
        _write_fixture_file(root / "m-a", rel, text)
    env = os.environ.copy()
    env.update({
        "GIT_AUTHOR_DATE": "2800000100 +0000",
        "GIT_COMMITTER_DATE": "2800000100 +0000",
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_CONFIG_GLOBAL": os.devnull,
    })
    base = [
        "-c", "user.name=OpenXref Public Fixture",
        "-c", "user.email=fixture@example.test",
        "-c", "core.autocrlf=false",
        "-c", "core.precomposeunicode=false",
        "-c", "core.ignorecase=false",
        "-c", "commit.gpgsign=false",
    ]

    def run_at(repo_dir: Path, args: list[str]) -> str:
        proc = subprocess.run(
            ["git", "-C", str(repo_dir), *base, *args],
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=120,
        )
        if proc.returncode != 0:
            fail("fixture_git_failed", "unable to build public synthetic git fixture")
        return proc.stdout.strip()

    run_at(root / "m-a", ["init", "-q"])
    run_at(root / "m-a", ["config", "core.autocrlf", "false"])
    run_at(root / "m-a", ["config", "core.precomposeunicode", "false"])
    run_at(root / "m-a", ["config", "core.ignorecase", "false"])
    run_at(root / "m-a", ["config", "core.quotepath", "false"])
    run_at(root / "m-a", ["add", "-A"])
    # Nested repo `.git` is added as a gitlink by `git add -A`; ensure tools is tracked.
    run_at(root / "m-a", ["add", "tools"])
    run_at(root / "m-a", ["commit", "-q", "-m", "parent"])
    _git_mount(root / "m-a2", m_a2_files, message="sibling", timestamp=2800000102)

    # Deterministic fixture identity: sorted generated workspace paths and content bytes.
    identity = _sha256_bytes(
        json.dumps(
            sorted([[rel, _sha256_bytes(text.encode("utf-8"))] for rel, text in generated.items()]),
            ensure_ascii=True,
            separators=(",", ":"),
        ).encode("utf-8")
    )
    if identity != SYNTHETIC_FIXTURE_IDENTITY_SHA256 or len(generated) != SYNTHETIC_FIXTURE_FILE_COUNT:
        fail("fixture_identity_mismatch", "synthetic fixture differs from the frozen public identity")
    return {
        "root": root,
        "index_dir": index_dir,
        "mounts": mounts,
        "generated": generated,
        "identity_sha256": identity,
        "file_count": len(generated),
    }


def run_synthetic(args: argparse.Namespace) -> tuple[dict[str, Any], dict[str, Any]]:
    xref = find_xref_binary(args.xref_bin)
    baseline_meter = find_meter_binary(
        args.baseline_meter, "XREF_BASENAME_COST_METER_BASELINE", "xref-basename-cost-meter-baseline"
    )
    candidate_meter = find_meter_binary(
        args.candidate_meter, "XREF_BASENAME_COST_METER_CANDIDATE", "xref-basename-cost-meter-candidate"
    )
    baseline_info = meter_print_build_info(baseline_meter)
    candidate_info = meter_print_build_info(candidate_meter)
    validate_meter_identity(baseline_info, "baseline", expect_scoped=False)
    validate_meter_identity(candidate_info, "candidate", expect_scoped=True)
    if baseline_info["meter_sha256"] == candidate_info["meter_sha256"]:
        fail("wrong_ab", "baseline/candidate meter binaries are identical")
    if args.work_dir:
        work_dir = Path(args.work_dir)
        if work_dir.exists():
            fail("work_dir_exists", "synthetic work dir must be new/empty")
        work_dir.mkdir(parents=True)
    else:
        work_dir = Path(tempfile.mkdtemp(prefix="openxref-280-synthetic-"))
    fixture = build_synthetic_fixture(work_dir)
    root = fixture["root"]
    index_dir = fixture["index_dir"]
    headroom = headroom_preflight(work_dir)
    if not headroom["headroom_ok"]:
        fail("resource_blocker", "insufficient disk or memory headroom for synthetic measurement")
    # Build index once using the clean release xref binary.
    try:
        proc = subprocess.run(
            [str(xref), "index", str(root), "-o", str(index_dir), "--json"],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=MAX_XREF_TIMEOUT_S,
        )
    except (OSError, subprocess.TimeoutExpired):
        fail("fixture_index_failed", "synthetic xref index did not complete")
    if proc.returncode != 0:
        fail("fixture_index_failed", "synthetic xref index exited non-zero")
    try:
        index_summary = json.loads(proc.stdout.strip())
    except Exception:
        fail("fixture_index_failed", "synthetic xref index did not emit JSON summary")
    if not isinstance(index_summary, dict) or index_summary.get("kind") != "openxref-index-summary":
        fail("fixture_index_failed", "synthetic index summary kind mismatch")
    pin = index_summary.get("generation")
    if not isinstance(pin, str) or not pin:
        fail("fixture_index_failed", "synthetic index generation missing")
    oracle, meta = load_oracle(index_dir, pin)
    if oracle.total_files != fixture["file_count"]:
        fail("fixture_identity_mismatch", "synthetic fixture file count mismatch")
    if meta["aggregate"]["mounts"] != len(fixture["mounts"]):
        fail("fixture_identity_mismatch", "synthetic fixture mount count mismatch")
    if meta["selection_present"]:
        fail("fixture_identity_mismatch", "synthetic fixture unexpectedly has selection")
    plan = choose_query_plan(oracle)
    if plan["missing_categories"] or plan["missing_detail"]:
        fail("fixture_identity_mismatch", "synthetic fixture did not cover all query categories")
    # Independent read-only copies (same pattern as authorized mode).
    baseline_index = work_dir / "reader_baseline"
    candidate_index = work_dir / "reader_candidate"
    shutil.copytree(index_dir, baseline_index)
    shutil.copytree(index_dir, candidate_index)
    validate_reader_layout(index_dir, {"baseline": baseline_index, "candidate": candidate_index})
    before_fp = immutable_index_fingerprint(index_dir)
    before_digest = fingerprint_digest(before_fp)
    for copy_path in (baseline_index, candidate_index):
        if fingerprint_digest(immutable_index_fingerprint(copy_path)) != before_digest:
            fail("reader_artifact_mismatch", "synthetic reader copy differs from fixture index")
    schedule = _query_order_public()
    paired_run = execute_paired_measurement(
        side_configs={
            "baseline": {
                "meter": baseline_meter,
                "index_dir": baseline_index,
                "expected_commit": baseline_info["commit"],
                "expect_scoped": False,
            },
            "candidate": {
                "meter": candidate_meter,
                "index_dir": candidate_index,
                "expected_commit": candidate_info["commit"],
                "expect_scoped": True,
            },
        },
        pin=pin,
        oracle=oracle,
        plan=plan,
        schedule=schedule,
    )
    baseline_run = paired_run["baseline"]
    candidate_run = paired_run["candidate"]
    launch_transcript = paired_run["launch_transcript"]
    extra_launch_transcript = paired_run["extra_launch_transcript"]
    extra_stage_readers = paired_run["extra_stage_readers"]
    common_sequence_digest = paired_run["common_sequence_digest"]
    extra_sequence_digest = paired_run["extra_sequence_digest"]
    after_fp = immutable_index_fingerprint(index_dir)
    after_digest = fingerprint_digest(after_fp)
    if before_digest != after_digest:
        fail("artifact_identity_changed", "synthetic fixture index changed during measurement")
    for copy_path in (baseline_index, candidate_index):
        if fingerprint_digest(immutable_index_fingerprint(copy_path)) != before_digest:
            fail("artifact_identity_changed", "synthetic reader copy changed during measurement")
    aggregate = dict(meta["aggregate"])
    pin_sha = _sha256_bytes(pin.encode("utf-8"))
    artifact_public = {
        "reused_existing_immutable_artifact": False,
        "read_only_reuse": True,
        "index_rebuilt": True,
        "capture_performed": False,
        "artifact_identity_unchanged": True,
        "source_fingerprint_before_sha256": before_digest,
        "source_fingerprint_after_sha256": after_digest,
        "reader_fingerprints_match_source": True,
        "reader_layout_independent": True,
        "pin_sha256": pin_sha,
        "index_format": AUTHORIZED_INDEX_FORMAT,
        "mount_count": len(fixture["mounts"]),
        "catalog_mount_count": len(oracle.mounts),
        "selection_present": oracle.selection_present,
        "mount_aliases_sorted": [f"mount-{chr(ord('a') + i)}" for i in range(len(oracle.mounts))],
        "oracle_metadata_sha256": oracle.public_metadata_digest(),
    }
    fixture_public = {
        "fixture_kind": "public_synthetic_git_ab",
        "seed": FIXED_SYNTHETIC_SEED,
        "file_count": fixture["file_count"],
        "generation_count": 1,
        "mount_count": len(fixture["mounts"]),
        "catalog_mount_count": len(oracle.mounts),
        "selection_present": oracle.selection_present,
        "mount_aliases_sorted": artifact_public["mount_aliases_sorted"],
        "fixture_identity_sha256": fixture["identity_sha256"],
        "pin_sha256": pin_sha,
        "oracle_metadata_sha256": oracle.public_metadata_digest(),
        "expected_snapshot_aggregate": aggregate,
        "index_format": AUTHORIZED_INDEX_FORMAT,
        "index_built_by": "clean_release_xref_binary",
        "xref_binary_sha256": _sha256_file(xref),
        "index_built_once_for_both_sides": True,
    }
    markers = [
        str(work_dir),
        str(root),
        str(index_dir),
        str(baseline_index),
        str(candidate_index),
        pin,
        *fixture["mounts"],
        "common.c",
        "rare.c",
        "only1.c",
        "only.c",
        "owner.c",
        "item.c",
        "item2.c",
        "over1",
        "exact20",
        "over20",
        "exact100",
        "over100",
    ]
    report = build_public_measurement_report(
        fixture_kind="public_synthetic_git_ab",
        measurement_mode="public_synthetic_method_validation",
        baseline_info=baseline_info,
        candidate_info=candidate_info,
        oracle=oracle,
        plan=plan,
        baseline_run=baseline_run,
        candidate_run=candidate_run,
        schedule=schedule,
        launch_transcript=launch_transcript,
        extra_launch_transcript=extra_launch_transcript,
        extra_stage_readers=extra_stage_readers,
        common_sequence_digest=common_sequence_digest,
        extra_sequence_digest=extra_sequence_digest,
        artifact_public=artifact_public,
        fixture_public=fixture_public,
        headroom=headroom,
        markers=markers,
    )
    private = {
        "schema": PRIVATE_SCHEMA,
        "fixture_root": str(root),
        "index_dir": str(index_dir),
        "pin": pin,
        "plan": plan,
        "oracle_counts": oracle.oracle_counts(),
        "baseline_controls": baseline_run["controls_observed"],
        "candidate_controls": candidate_run["controls_observed"],
    }
    return report, private


def _preflight_git_object_present(repo: Path, sha: str) -> bool:
    try:
        proc = subprocess.run(
            ["git", "-C", str(repo), "cat-file", "-e", f"{sha}^{{commit}}"],
            capture_output=True,
            text=True,
            timeout=30,
        )
        return proc.returncode == 0
    except (OSError, subprocess.TimeoutExpired):
        return False


def run_preflight(args: argparse.Namespace) -> dict[str, Any]:
    output_path = output_guard(args.out, []) if args.out else None
    checks = {
        "artifact_root_provided": bool(args.identity_index),
        "artifact_exists": False,
        "readable": False,
        "current_present": False,
        "manifest_present": False,
        "index_format_22": False,
        "aggregate_scale_match": False,
        "workspace_mount_catalog_supported": False,
        "read_only_fingerprint_available": False,
        "baseline_checkout_object_present": _preflight_git_object_present(REPO_ROOT, BASELINE_COMMIT),
        "candidate_checkout_object_present": _preflight_git_object_present(REPO_ROOT, CANDIDATE_COMMIT),
    }
    blocker: str | None = None
    detail = "artifact_not_provided_or_not_found"
    fingerprint_checked = False
    marker_paths: list[str] = []
    if args.identity_index:
        marker_paths.append(str(args.identity_index))
    if args.out:
        marker_paths.append(str(args.out))
    work_base = Path(args.work_dir) if args.work_dir else Path.cwd()
    headroom = headroom_preflight(work_base)
    if args.identity_index:
        index_dir = Path(args.identity_index)
        if index_dir.is_symlink() or not index_dir.is_dir():
            blocker = "authorized_android17_artifact_unavailable"
            detail = "artifact_path_missing_or_symlink"
        else:
            checks["artifact_exists"] = True
            try:
                current = (index_dir / "CURRENT").read_text(encoding="utf-8").strip()
                checks["readable"] = True
                checks["current_present"] = bool(current)
            except OSError:
                current = ""
            gen_dir = index_dir / "generations" / current if current else None
            manifest_path = gen_dir / "manifest.json" if gen_dir is not None else None
            if manifest_path is not None and manifest_path.is_file():
                checks["manifest_present"] = True
                try:
                    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
                    sqlite_path = gen_dir / "index.sqlite"
                    if (gen_dir / "index.sqlite").is_file():
                        checks["read_only_fingerprint_available"] = True
                    if manifest.get("format") == AUTHORIZED_INDEX_FORMAT:
                        checks["index_format_22"] = True
                    aggregate = {
                        "files": manifest.get("files"),
                        "symbols": manifest.get("symbols"),
                        "refs": manifest.get("refs"),
                        "mounts": len(
                            manifest.get("workspace_repositories", {})
                            .get("repositories", [])
                            if isinstance(manifest.get("workspace_repositories"), dict)
                            and isinstance(manifest.get("workspace_repositories", {}).get("repositories"), list)
                            else []
                        ),
                    }
                    if aggregate == AUTHORIZED_SNAPSHOT_AGGREGATE:
                        checks["aggregate_scale_match"] = True
                    try:
                        read_index_manifest(index_dir, current)
                        checks["workspace_mount_catalog_supported"] = True
                    except BenchError:
                        checks["workspace_mount_catalog_supported"] = False
                    if checks["workspace_mount_catalog_supported"] and checks["read_only_fingerprint_available"]:
                        fp = immutable_index_fingerprint(index_dir)
                        digest = fingerprint_digest(fp)
                        checks["read_only_fingerprint_available"] = _hex64(digest)
                        fingerprint_checked = True
                except Exception:
                    pass
            if not (checks["readable"] and checks["manifest_present"]):
                blocker = "artifact_identity_or_scale_mismatch"
                detail = "artifact_manifest_missing_or_unreadable"
            elif not checks["index_format_22"] or not checks["aggregate_scale_match"]:
                blocker = "artifact_identity_or_scale_mismatch"
                detail = "artifact_identity_or_scale_mismatch"
            elif not checks["workspace_mount_catalog_supported"]:
                blocker = "workspace_mount_catalog_unsupported"
                detail = "workspace_mount_catalog_unsupported"
            elif blocker is None and args.baseline_index and args.candidate_index:
                try:
                    layout = validate_reader_layout(
                        index_dir,
                        {
                            "baseline": Path(args.baseline_index),
                            "candidate": Path(args.candidate_index),
                        },
                    )
                    source_fp = immutable_index_fingerprint(index_dir)
                    source_digest = fingerprint_digest(source_fp)
                    for copy_path in (Path(args.baseline_index), Path(args.candidate_index)):
                        if fingerprint_digest(immutable_index_fingerprint(copy_path)) != source_digest:
                            fail("reader_artifact_mismatch", "reader copy differs from source")
                    fingerprint_checked = True
                except BenchError as exc:
                    blocker = "authorized_android17_artifact_unavailable" if exc.code in (
                        "reader_not_independent",
                        "reader_shared_hardlink",
                        "artifact_invalid",
                    ) else "artifact_identity_or_scale_mismatch"
                    detail = exc.code
    else:
        blocker = "authorized_android17_artifact_unavailable"
        detail = "artifact_not_provided_or_not_found"
    if blocker is None and not (checks["baseline_checkout_object_present"] and checks["candidate_checkout_object_present"]):
        blocker = "build_identity_unavailable"
        detail = "exact_commit_object_missing"
    if blocker is None and headroom["mem_available_bytes"] is None:
        blocker = "headroom_unmeasurable"
        detail = "available_memory_unavailable"
    if blocker is None and not headroom["headroom_ok"]:
        blocker = "insufficient_headroom"
        detail = "disk_or_memory_below_minimum"
    report = {
        "schema": PREFLIGHT_SCHEMA,
        "schema_version": PREFLIGHT_SCHEMA_VERSION,
        "tool": TOOL,
        "tool_sha256": current_tool_sha256(),
        "meter_source_sha256": meter_source_sha256(),
        "kind": PREFLIGHT_KIND,
        "issue": 280,
        "parent_issue": 38,
        "baseline_commit": BASELINE_COMMIT,
        "candidate_commit": CANDIDATE_COMMIT,
        "required_index_format": AUTHORIZED_INDEX_FORMAT,
        "required_snapshot_aggregate": AUTHORIZED_SNAPSHOT_AGGREGATE,
        "intended_launch_schedule": _query_order_public(),
        "intended_stage_order": ["paired_unscoped_common", "candidate_scoped_extra"],
        "status": "blocked" if blocker is not None else "ready",
        "blocker": blocker,
        "blocker_detail_code": detail if blocker is not None else "preflight_ready",
        "artifact_checks": checks,
        "headroom": headroom,
        "environment": environment_public(),
        "measurement_executed": False,
        "index_rebuilt": False,
        "capture_performed": False,
        "private_environment_accessed": False,
        "new_permissions_requested": False,
        "artifact_fingerprint_checked": fingerprint_checked,
        "redaction": {
            "self_check_ok": True,
            "private_markers_checked": max(1, len(marker_paths) + 2),
        },
        "limitations": list(PREFLIGHT_LIMITATIONS),
    }
    _validate_no_private_strings(report)
    _redaction_scan(report, [m for m in marker_paths if m])
    validate_preflight_report(report)
    if output_path is not None:
        write_json_new(output_path, report)
    return report


def _rewrite_meter_manifest(text: str, xref_index_path: Path) -> str:
    replacement = 'xref-index = { path = "' + str(xref_index_path).replace("\\", "/") + '" }'
    pattern = re.compile(r'^xref-index\s*=\s*\{[^\n]*\}\s*$', re.MULTILINE)
    if not pattern.search(text):
        fail("build_meters_failed", "meter Cargo.toml missing xref-index dependency line")
    return pattern.sub(replacement, text, count=1)


def run_build_meters(args: argparse.Namespace) -> dict[str, Any]:
    baseline_sha = args.baseline_sha
    candidate_sha = args.candidate_sha
    if not _hex40(baseline_sha) or not _hex40(candidate_sha):
        fail("bad_arguments", "--baseline-sha/--candidate-sha must be 40-hex commits")
    repo = Path(args.repo).resolve() if args.repo else REPO_ROOT
    if not _preflight_git_object_present(repo, baseline_sha):
        fail("wrong_sha", "baseline commit object is not present in repository")
    if not _preflight_git_object_present(repo, candidate_sha):
        fail("wrong_sha", "candidate commit object is not present in repository")
    out_dir = Path(args.out_dir)
    if out_dir.exists():
        fail("output_exists", "build-meters --out-dir must be a new directory")
    out_dir.mkdir(parents=True)
    meter_src = HERE / "bench-android17-basename-cost-meter"
    if not meter_src.is_dir():
        fail("meter_source_missing", "meter source directory missing")
    target_dir = out_dir / "target"
    built: dict[str, Any] = {
        "schema": "openxref-basename-cost-meter-build-v1",
        "meter_source_sha256": meter_source_sha256(),
        "baseline_sha": baseline_sha,
        "candidate_sha": candidate_sha,
        "target": "native_release",
        "profile": "release",
        "cargo_locked": True,
        "offline": True,
        "sides": {},
    }
    env = os.environ.copy()
    env["GIT_CONFIG_NOSYSTEM"] = "1"
    env["GIT_CONFIG_GLOBAL"] = os.devnull
    # Never let an ambient GITHUB_SHA override fail or mask a checkout mismatch.
    env.pop("GITHUB_SHA", None)
    for side, sha, features in (
        ("baseline", baseline_sha, []),
        ("candidate", candidate_sha, ["mount_scoped"]),
    ):
        side_dir = out_dir / side
        checkout = side_dir / "checkout"
        build_dir = side_dir / "meter_build"
        side_dir.mkdir(parents=True)
        try:
            proc = subprocess.run(
                ["git", "clone", "--quiet", "--no-checkout", "--no-hardlinks", str(repo), str(checkout)],
                env=env,
                capture_output=True,
                text=True,
                timeout=MAX_XREF_TIMEOUT_S,
            )
        except (OSError, subprocess.TimeoutExpired):
            fail("build_meters_failed", "git clone for meter build failed")
        if proc.returncode != 0:
            fail("build_meters_failed", "git clone for meter build exited non-zero")
        for git_args in (["checkout", "--quiet", "--detach", sha],):
            try:
                proc = subprocess.run(
                    ["git", "-C", str(checkout), *git_args],
                    env=env,
                    capture_output=True,
                    text=True,
                    timeout=MAX_XREF_TIMEOUT_S,
                )
            except (OSError, subprocess.TimeoutExpired):
                fail("build_meters_failed", "git checkout for meter build failed")
            if proc.returncode != 0:
                fail("build_meters_failed", "git checkout for meter build exited non-zero")
        try:
            head = subprocess.run(
                ["git", "-C", str(checkout), "rev-parse", "HEAD"],
                capture_output=True, text=True, timeout=30,
            ).stdout.strip()
            status = subprocess.run(
                ["git", "-C", str(checkout), "status", "--porcelain"],
                capture_output=True, text=True, timeout=30,
            ).stdout.strip()
        except (OSError, subprocess.TimeoutExpired):
            fail("build_meters_failed", "unable to verify clean checkout")
        if head != sha or status != "":
            fail("wrong_build_tree", "meter build checkout is not exact clean commit")
        build_dir.mkdir(parents=True)
        (build_dir / "src").mkdir()
        shutil.copyfile(meter_src / METER_MAIN, build_dir / "src" / "main.rs")
        shutil.copyfile(meter_src / METER_LOCK, build_dir / METER_LOCK)
        cargo_text = (meter_src / METER_CARGO).read_text(encoding="utf-8")
        cargo_text = _rewrite_meter_manifest(cargo_text, checkout / "crates" / "xref-index")
        (build_dir / METER_CARGO).write_text(cargo_text, encoding="utf-8", newline="\n")
        cmd = [
            "cargo", "build", "--release", "--locked",
            "--manifest-path", str(build_dir / METER_CARGO),
            "--target-dir", str(target_dir),
        ]
        if features:
            cmd.extend(["--features", ",".join(features)])
        try:
            proc = subprocess.run(
                cmd,
                env=env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=MAX_BUILD_TIMEOUT_S,
            )
        except (OSError, subprocess.TimeoutExpired):
            fail("build_meters_failed", "cargo build for meter failed")
        if proc.returncode != 0:
            fail("build_meters_failed", "cargo build for meter exited non-zero")
        binary_name = "xref-basename-cost-meter.exe" if sys.platform == "win32" else "xref-basename-cost-meter"
        built_binary = target_dir / "release" / binary_name
        if not built_binary.is_file():
            fail("build_meters_failed", "built meter binary missing")
        output_binary = out_dir / (f"{side}-meter" + (".exe" if sys.platform == "win32" else ""))
        # copy2 preserves the executable mode bits; copyfile creates a
        # non-executable 0644 file on POSIX, breaking --print-build-info.
        shutil.copy2(built_binary, output_binary)
        info = meter_print_build_info(output_binary)
        validate_meter_identity(
            info,
            side,
            expected_commit=sha,
            expect_scoped=(side == "candidate"),
        )
        built["sides"][side] = {
            "code_commit": info["commit"],
            "dirty": info["dirty"],
            "supports_mount_scoped": info["supports_mount_scoped"],
            "features": features,
            "meter_sha256": info["meter_sha256"],
        }
    manifest_path = out_dir / "meters.json"
    write_json_new(manifest_path, built, private=True)
    return built


def run_authorized(args: argparse.Namespace) -> tuple[dict[str, Any], dict[str, Any]]:
    if args.baseline_sha != BASELINE_COMMIT or args.candidate_sha != CANDIDATE_COMMIT:
        fail("wrong_sha", "authorized measurement requires the fixed #280 baseline/candidate SHAs")
    if not args.identity_index or not args.baseline_index or not args.candidate_index:
        fail("artifact_invalid", "authorized measurement requires identity, baseline and candidate index paths")
    if not args.snapshot:
        fail("artifact_pin_mismatch", "authorized measurement requires explicit --snapshot pin")
    if not args.baseline_meter or not args.candidate_meter:
        fail("meter_missing", "authorized measurement requires explicit baseline/candidate meter binaries")
    identity = Path(args.identity_index)
    baseline_index = Path(args.baseline_index)
    candidate_index = Path(args.candidate_index)
    baseline_meter = Path(args.baseline_meter)
    candidate_meter = Path(args.candidate_meter)
    work_base = Path(args.work_dir) if args.work_dir else Path.cwd()
    headroom = headroom_preflight(work_base)
    if not headroom["headroom_ok"]:
        fail("resource_blocker", "insufficient disk or memory headroom for authorized measurement")
    layout = validate_reader_layout(identity, {"baseline": baseline_index, "candidate": candidate_index})
    baseline_info = meter_print_build_info(baseline_meter)
    candidate_info = meter_print_build_info(candidate_meter)
    validate_meter_identity(baseline_info, "baseline", expected_commit=BASELINE_COMMIT, expect_scoped=False)
    validate_meter_identity(candidate_info, "candidate", expected_commit=CANDIDATE_COMMIT, expect_scoped=True)
    if baseline_info["meter_sha256"] == candidate_info["meter_sha256"]:
        fail("wrong_ab", "baseline/candidate meter binaries are identical")
    if args.expect_baseline_meter_sha256 and baseline_info["meter_sha256"] != args.expect_baseline_meter_sha256:
        fail("meter_identity_mismatch", "baseline meter digest differs from expected")
    if args.expect_candidate_meter_sha256 and candidate_info["meter_sha256"] != args.expect_candidate_meter_sha256:
        fail("meter_identity_mismatch", "candidate meter digest differs from expected")
    source_before = immutable_index_fingerprint(identity)
    baseline_before = immutable_index_fingerprint(baseline_index)
    candidate_before = immutable_index_fingerprint(candidate_index)
    source_digest = fingerprint_digest(source_before)
    if fingerprint_digest(baseline_before) != source_digest or fingerprint_digest(candidate_before) != source_digest:
        fail("reader_artifact_mismatch", "reader copies do not match source artifact")
    oracle, meta = load_oracle(identity, args.snapshot)
    if meta["aggregate"] != AUTHORIZED_SNAPSHOT_AGGREGATE:
        fail("artifact_aggregate_mismatch", "authorized artifact aggregate is not the fixed #146 scale")
    plan = choose_query_plan(oracle)
    schedule = _query_order_public()
    paired_run = execute_paired_measurement(
        side_configs={
            "baseline": {
                "meter": baseline_meter,
                "index_dir": baseline_index,
                "expected_commit": BASELINE_COMMIT,
                "expect_scoped": False,
            },
            "candidate": {
                "meter": candidate_meter,
                "index_dir": candidate_index,
                "expected_commit": CANDIDATE_COMMIT,
                "expect_scoped": True,
            },
        },
        pin=args.snapshot,
        oracle=oracle,
        plan=plan,
        schedule=schedule,
    )
    baseline_run = paired_run["baseline"]
    candidate_run = paired_run["candidate"]
    launch_transcript = paired_run["launch_transcript"]
    extra_launch_transcript = paired_run["extra_launch_transcript"]
    extra_stage_readers = paired_run["extra_stage_readers"]
    common_sequence_digest = paired_run["common_sequence_digest"]
    extra_sequence_digest = paired_run["extra_sequence_digest"]
    source_after = immutable_index_fingerprint(identity)
    baseline_after = immutable_index_fingerprint(baseline_index)
    candidate_after = immutable_index_fingerprint(candidate_index)
    if (
        fingerprint_digest(source_after) != source_digest
        or fingerprint_digest(baseline_after) != source_digest
        or fingerprint_digest(candidate_after) != source_digest
    ):
        fail("artifact_identity_changed", "source/reader artifact changed during authorized measurement")
    pin_sha = _sha256_bytes(args.snapshot.encode("utf-8"))
    artifact_public = {
        "reused_existing_immutable_artifact": True,
        "read_only_reuse": True,
        "index_rebuilt": False,
        "capture_performed": False,
        "artifact_identity_unchanged": True,
        "source_fingerprint_before_sha256": source_digest,
        "source_fingerprint_after_sha256": fingerprint_digest(source_after),
        "reader_fingerprints_match_source": True,
        "reader_layout_independent": True,
        "pin_sha256": pin_sha,
        "index_format": AUTHORIZED_INDEX_FORMAT,
        "mount_count": meta["aggregate"]["mounts"],
        "catalog_mount_count": len(oracle.mounts),
        "selection_present": oracle.selection_present,
        "mount_aliases_sorted": [f"mount-{chr(ord('a') + i)}" for i in range(len(oracle.mounts))],
        "oracle_metadata_sha256": oracle.public_metadata_digest(),
    }
    markers = [
        str(identity),
        str(baseline_index),
        str(candidate_index),
        args.snapshot,
        *oracle.mounts,
        *[base["basename"] for base in plan["base_queries"] if base["category"] != "no_match"],
    ]
    report = build_public_measurement_report(
        fixture_kind="authorized_existing_fixed_snapshot",
        measurement_mode="authorized_existing_fixed_snapshot_measurement",
        baseline_info=baseline_info,
        candidate_info=candidate_info,
        oracle=oracle,
        plan=plan,
        baseline_run=baseline_run,
        candidate_run=candidate_run,
        schedule=schedule,
        launch_transcript=launch_transcript,
        extra_launch_transcript=extra_launch_transcript,
        extra_stage_readers=extra_stage_readers,
        common_sequence_digest=common_sequence_digest,
        extra_sequence_digest=extra_sequence_digest,
        artifact_public=artifact_public,
        fixture_public=None,
        headroom=headroom,
        markers=markers,
    )
    private = {
        "schema": PRIVATE_SCHEMA,
        "identity_index": str(identity),
        "baseline_index": str(baseline_index),
        "candidate_index": str(candidate_index),
        "pin": args.snapshot,
        "oracle_counts": oracle.oracle_counts(),
        "baseline_controls": baseline_run["controls_observed"],
        "candidate_controls": candidate_run["controls_observed"],
    }
    return report, private


# ---------------------------------------------------------------- CLI


class JsonArgumentParser(argparse.ArgumentParser):
    def error(self, message: str) -> None:
        raise BenchError("bad_arguments", message)


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = JsonArgumentParser(description="Android17 fixed-snapshot basename cost A/B harness (#280)")
    parser.add_argument("--fixture", choices=("synthetic", "authorized"))
    parser.add_argument("--preflight", action="store_true")
    parser.add_argument("--verify-report")
    parser.add_argument("--verify-preflight-report")
    parser.add_argument("--build-meters", action="store_true")
    parser.add_argument("--baseline-sha", default=BASELINE_COMMIT)
    parser.add_argument("--candidate-sha", default=CANDIDATE_COMMIT)
    parser.add_argument("--repo")
    parser.add_argument("--out-dir")
    parser.add_argument("--out")
    parser.add_argument("--private-out")
    parser.add_argument("--work-dir")
    parser.add_argument("--xref-bin")
    parser.add_argument("--baseline-meter")
    parser.add_argument("--candidate-meter")
    parser.add_argument("--identity-index")
    parser.add_argument("--baseline-index")
    parser.add_argument("--candidate-index")
    parser.add_argument("--snapshot")
    parser.add_argument("--expect-baseline-meter-sha256")
    parser.add_argument("--expect-candidate-meter-sha256")
    args = parser.parse_args(argv)
    return args


TYPED_EXIT_2_CODES = {
    "bad_arguments",
    "output_path_unsafe",
    "output_exists",
    "output_symlink",
    "output_parent_missing",
    "output_reserved_name",
    "output_inside_protected_tree",
    "meter_missing",
    "meter_identity_failed",
    "meter_identity_mismatch",
    "meter_failed",
    "meter_timeout",
    "meter_open_failed",
    "meter_pin_mismatch",
    "xref_binary_missing",
    "fixture_index_failed",
    "fixture_git_failed",
    "fixture_identity_mismatch",
    "resource_blocker",
    "artifact_invalid",
    "artifact_pin_mismatch",
    "artifact_identity_mismatch",
    "artifact_identity_changed",
    "artifact_aggregate_mismatch",
    "workspace_mount_catalog_unsupported",
    "reader_not_independent",
    "reader_shared_hardlink",
    "reader_artifact_mismatch",
    "oracle_mismatch",
    "work_mismatch",
    "identity_mismatch",
    "query_failed",
    "selector_control_failed",
    "schedule_invalid",
    "sample_count_mismatch",
    "derived_summary_mismatch",
    "derived_stat_mismatch",
    "incremental_stats_inconsistent",
    "incremental_stats_mismatch",
    "oracle_counts_mismatch",
    "oracle_metadata_mismatch",
    "oracle_truncation_mismatch",
    "result_parity_mismatch",
    "scoped_comparison_invalid",
    "stage_isolation_invalid",
    "cache_claim_invalid",
    "wrong_ab",
    "wrong_sha",
    "wrong_build",
    "wrong_build_tree",
    "redaction_self_check_failed",
    "private_key_leak",
    "private_value_leak",
    "report_invalid",
    "report_failed",
    "control_failed",
    "verdict_invalid",
    "preflight_blocked",
    "preflight_invalid",
    "tool_sha256_mismatch",
    "meter_source_sha256_mismatch",
    "build_meters_failed",
    "git_failed",
    "disk_preflight_failed",
    "empty_samples",
    "meter_source_missing",
}


def main(argv: list[str] | None = None) -> int:
    try:
        args = parse_args(argv)
        if args.build_meters:
            if not args.out_dir:
                fail("bad_arguments", "--build-meters requires --out-dir")
            result = run_build_meters(args)
            print(json.dumps({
                "status": "built",
                "baseline_sha": result["baseline_sha"],
                "candidate_sha": result["candidate_sha"],
                "baseline_meter_sha256": result["sides"]["baseline"]["meter_sha256"],
                "candidate_meter_sha256": result["sides"]["candidate"]["meter_sha256"],
            }, ensure_ascii=True))
            return 0
        if args.verify_report:
            try:
                raw = Path(args.verify_report).read_text(encoding="utf-8")
                report = json.loads(raw)
            except Exception:
                fail("report_invalid", "unable to read report JSON")
            validate_public_report(report)
            print(json.dumps({"verified": True, "schema": SCHEMA, "fixture_kind": report["fixture_kind"], "status": report["status"]}, ensure_ascii=True))
            return 0
        if args.verify_preflight_report:
            try:
                raw = Path(args.verify_preflight_report).read_text(encoding="utf-8")
                report = json.loads(raw)
            except Exception:
                fail("report_invalid", "unable to read preflight report JSON")
            validate_preflight_report(report)
            print(json.dumps({"verified": True, "schema": PREFLIGHT_SCHEMA, "status": report["status"], "blocker": report["blocker"]}, ensure_ascii=True))
            return 0
        if args.preflight:
            report = run_preflight(args)
            if report["status"] == "blocked":
                raise BenchError(
                    "preflight_blocked",
                    f"{report['blocker']} ({report['blocker_detail_code']})",
                )
            print(json.dumps({"status": "ready", "schema": PREFLIGHT_SCHEMA}, ensure_ascii=True))
            return 0
        if not args.fixture:
            fail("bad_arguments", "specify --fixture synthetic|authorized, --preflight, --verify-report, --verify-preflight-report or --build-meters")
        if not args.out:
            fail("bad_arguments", "--fixture requires --out")
        output_path = output_guard(args.out, [args.identity_index, args.baseline_index, args.candidate_index])
        private_path = output_guard(args.private_out, []) if args.private_out else None
        if args.fixture == "synthetic":
            report, private = run_synthetic(args)
        else:
            report, private = run_authorized(args)
        write_json_new(output_path, report)
        if private_path is not None:
            write_json_new(private_path, private, private=True)
        print(json.dumps({
            "status": report["status"],
            "schema": report["schema"],
            "fixture_kind": report["fixture_kind"],
            "queries": len(report["queries"]),
            "paired_load_pairs": len(report["load_pairs"]),
        }, ensure_ascii=True))
        return 0
    except BenchError as exc:
        sys.stderr.write(f"error[{exc.code}]: {exc.message}\n")
        return 2
    except Exception:
        sys.stderr.write("error[internal_error]: unexpected harness failure\n")
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
