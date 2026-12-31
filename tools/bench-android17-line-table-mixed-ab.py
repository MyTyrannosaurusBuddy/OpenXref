#!/usr/bin/env python3
"""Fixed-snapshot Android17 three-repo mixed-read A/B benchmark (#254).

Compares the exact clean static-musl release baseline ``27f9d019...`` with
candidate ``c00a5b51...`` on the same existing authorized immutable format22
artifact and the same frozen #164 light/heavy workload.  Each measured repeat
runs a fresh independent read-only reader per side in AB/BA/AB order, with an
explicit discarded warmup pass on each fresh reader.  Light solo and mixed
blocks keep the #164 workload, concurrency, round count, heavy cap and
deadlines unchanged.  All public report values are anonymous allowlisted
counters/timings/booleans; private input paths, pin, queries, oracles and raw
payloads stay in optional 0600 private evidence only.

Two modes:
- ``authorized``: exact clean static-musl baseline/candidate binaries and
  build provenance, existing immutable source artifact + two independent
  read-only copies, existing frozen #164 private workload config, existing
  root and pin.  No capture/index rebuild/deploy/production change.
- ``synthetic``: small public real Git fixture exercising the full A/B
  schedule, independent fresh readers/warmup, wrong-pin/cross-generation
  controls and offline verifier on a clean local binary.

``--verify-report PATH`` independently re-validates the strict allowlist,
identities, schedule/readers, request-ID reconciliation, interval overlap,
terminal/outcome counts, summary latency/ratio/paired-delta/throughput
recomputation, controls and verdict from public raw events.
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
import queue
import re
import shutil
import subprocess
import sys
import tempfile
import threading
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


B177 = _load_module("bench_android17_line_table_ab_254", "bench-android17-line-table-ab.py")
B164 = B177.B164
B169 = B177.B169
BenchError = B177.BenchError
HarnessError = BenchError
fail = B177.fail

TOOL = "tools/bench-android17-line-table-mixed-ab.py"
SCHEMA = "openxref-android17-line-table-mixed-ab-v1"
SCHEMA_VERSION = 1
PRIVATE_SCHEMA = "openxref-android17-line-table-mixed-ab-private-evidence-v1"
KIND = "public-environment-diagnostic"
BASELINE_COMMIT = "27f9d019f19f4f19e4c65d229ce2e5752c94c0f5"
CANDIDATE_COMMIT = "c00a5b513cef4fa6a11db6f19c8d6cb7873abaa3"
AUTHORIZED_VERSION = "0.1.0"
AUTHORIZED_INDEX_FORMAT = 22
AUTHORIZED_SNAPSHOT_FIXED_SCALE = {
    "files": 103033,
    "symbols": 2866954,
    "refs": 19139032,
}
AUTHORIZED_SNAPSHOT_AGGREGATE = {**AUTHORIZED_SNAPSHOT_FIXED_SCALE, "mounts": 3}
BASELINE_BINARY_SHA256 = "06c404cc381881e0b59794551ca6d0865a072956e9e9bf8036f76e8f3672a7f3"
CANDIDATE_BINARY_SHA256 = "7c21df94759a021d8c096ee032f3783f1c8cd13aa067d545a0b655ba78f25e67"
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
SIDE_ORDERS = [["baseline", "candidate"], ["candidate", "baseline"], ["baseline", "candidate"]]
SIDES = ("baseline", "candidate")
PHASES = ("light_alone", "mixed_light", "mixed_heavy")
LIGHT_PHASES = ("light_alone", "mixed_light")
OPCODES = (
    "file_window",
    "search_unique",
    "search_no_hit",
    "file_symbols",
    "refs_page",
    "heavy_search",
)
AUTHORIZED_LIGHT_OPCODE_COUNTS = {
    "file_window": 6,
    "search_unique": 2,
    "search_no_hit": 1,
    "file_symbols": 2,
    "refs_page": 1,
}
SYNTHETIC_LIGHT_OPCODE_COUNTS = {
    "file_window": 4,
    "search_unique": 2,
    "search_no_hit": 1,
    "file_symbols": 2,
    "refs_page": 2,
}
LIGHT_OPCODES = (
    "file_window",
    "search_unique",
    "search_no_hit",
    "file_symbols",
    "refs_page",
    "xref_point",
)
ORACLE_TRUTH_KINDS = (
    "file_window",
    "refs_nonempty",
    "response_sha256",
    "search_no_hit",
    "search_unique",
)
AUTHORIZED_FROZEN_CFG = {
    "repeats": 3,
    "warmup_passes": 1,
    "light_concurrency": 4,
    "heavy_concurrency": 4,
    "light_rounds_per_block": 4,
    "heavy_max_requests_per_worker": 8,
    "phase_timeout_s": 30,
    "http_timeout_s": 30,
}
PHASE_TIMING_TOLERANCE_MS = 300.0
DEFAULT_SYNTHETIC_SIZE = 4
MIN_SYNTHETIC_FILES = 1
MAX_SYNTHETIC_FILES = 32
HTTP_TIMEOUT_DEFAULT_S = 30.0
PHASE_TIMEOUT_DEFAULT_S = 30.0
PUBLIC_LIMITATIONS = [
    "Same fixed existing Android17 three-repo musl snapshot (authorized mode) or small public synthetic Git fixture (synthetic mode) only; not full Android17/Soong/deployment or general SLO evidence.",
    "Mixed-read A/B uses fresh read-only reader processes per side per repeat with explicit discarded warmup; measured workload/concurrency/round/cap/deadlines are unchanged from #164.",
    "Latency/throughput are local loopback warm diagnostic observations; #177 single-read gains are not extrapolated to mixed-load or light-read isolation benefits, and no positive performance result is forced.",
    "Heavy responses are expected bounded partial searches and are reported separately from success; only real equal heavy work/request counts are compared.",
    "Public report contains only anonymous slots/counts/timings/deltas, public binary/tool SHA-256 and boolean identity/parity/oracle/control values; private query/path/pin/source/response/log data never enters it.",
    "No production Rust code, index/schema, worker/admission defaults, services, ports, configuration or deployment was modified; the original artifact/CURRENT/copies are checked unchanged before/after.",
]
PUBLIC_TERMINATION_CONDITIONS = [
    "fixed light request count per block",
    "heavy workers stop when light block completes or bounded per-worker request cap is reached or phase timeout expires",
    "no unbounded retries, ramping or extra work",
]
PRIVATE_SCHEMA = "openxref-android17-line-table-mixed-ab-private-evidence-v1"
PROVENANCE_KEYS = B177.PROVENANCE_KEYS

# Strict public schema key sets.
REPORT_KEYS = {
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
    "schedule",
    "readers",
    "artifact",
    "snapshot_aggregate",
    "resource_preflight",
    "fixture",
    "controls",
    "sides",
    "overlap",
    "reconciliation",
    "comparison",
    "work_equivalence",
    "verdict",
    "redaction",
    "limitations",
}
BINARY_KEYS = {
    "code_commit",
    "version",
    "index_format",
    "dirty",
    "binary_sha256",
    "static_elf",
    "musl_release",
    "provenance_verified",
}
ENVIRONMENT_KEYS = {"os_family", "os_arch", "python", "cpu_logical"}
WORKLOAD_KEYS = {
    "public_workload_id",
    "pin_alias",
    "mount_aliases",
    "light_query_count",
    "light_query_opcodes",
    "light_opcodes",
    "heavy_opcodes",
    "repeats",
    "warmup_passes",
    "light_concurrency",
    "heavy_concurrency",
    "light_rounds_per_block",
    "heavy_max_requests_per_worker",
    "phase_timeout_s",
    "http_timeout_s",
    "light_requests_per_block",
    "heavy_max_requests_per_block",
    "termination_conditions",
    "oracle_truth_sources",
    "single_read",
    "mixed_heavy_included",
}
SCHEDULE_KEYS = {
    "side_orders",
    "interleaved",
    "fresh_reader_process_each_side_repeat",
    "warmup_scope",
}
READER_KEYS = {
    "reader_id",
    "side",
    "repeat",
    "fresh_process",
    "warmup_passes",
    "warmup_discarded_requests",
    "server_ready",
    "stats_verified",
}
ARTIFACT_KEYS = {
    "reused_existing_immutable_artifact",
    "index_rebuilt",
    "capture_performed",
    "read_only_reader_started",
    "reader_layout_independent",
    "reader_matches_source_artifact",
    "artifact_identity_unchanged",
    "synthetic_fixture_only",
}
SNAPSHOT_KEYS = {"files", "symbols", "refs", "mounts"}
PREFLIGHT_KEYS = {
    "ok",
    "disk_free_bytes",
    "mem_available_kb",
    "min_disk_free_bytes",
    "min_mem_available_kb",
}
FIXTURE_KEYS = {
    "synthetic_public",
    "git_generations",
    "generations_distinct",
    "a_pin_alias",
    "b_pin_alias",
    "wrong_pin_cross_generation_409",
    "cross_generation_content_differs",
    "files",
    "bytes",
}
CONTROLS_KEYS = {
    "binary_identity_ok",
    "artifact_identity_unchanged",
    "reader_matches_source_artifact",
    "reader_layout_independent",
    "schedule_interleaved_ok",
    "readers_fresh_per_repeat_ok",
    "warmup_ok",
    "all_events_bounded",
    "all_events_within_phase_deadline",
    "light_oracle_all_ok",
    "mixed_light_oracle_all_ok",
    "mixed_heavy_oracle_all_ok",
    "result_parity_ok",
    "actual_overlap_all_mixed_repeats",
    "work_equivalence_ok",
    "wrong_pin_control_ok",
    "cross_generation_isolation_ok",
    "reconciliation_ok",
    "redaction_self_check_ok",
}
EVENT_KEYS = {
    "request_id",
    "side",
    "repeat",
    "reader_id",
    "phase",
    "workload_class",
    "opcode",
    "sequence",
    "start_ms",
    "end_ms",
    "duration_ms",
    "http_status",
    "body_bytes",
    "error_class",
    "response_partial",
    "outcome",
    "oracle_ok",
    "parity_ok",
    "result_count",
    "candidate_files",
    "scanned_files",
    "full_scan",
    "work_fields_present",
    "phase_deadline_ms",
    "deadline_exceeded",
    "rejected",
}
SIDE_KEYS = {"events", "summary", "resources"}
SIDE_SUMMARY_KEYS = {"light_alone", "mixed_light", "mixed_heavy", "by_opcode"}
RESOURCE_KEYS = {
    "reader_instances",
    "sampled_instances",
    "cpu_ticks_delta_total",
    "rss_peak_kb_max",
    "rss_end_kb_max",
    "mem_available_min_kb",
    "disk_free_min_bytes",
}
OVERLAP_KEYS = {
    "by_side_repeat",
    "all_mixed_repeats_actual_overlap",
    "total_heavy_overlapping_light",
    "total_heavy_light_overlapping_pairs",
    "total_light_events_overlapped_by_heavy",
    "total_heavy_completed_during_light",
}
OVERLAP_ITEM_KEYS = {
    "side",
    "repeat",
    "light_window_start_ms",
    "light_window_end_ms",
    "light_window_ms",
    "heavy_window_start_ms",
    "heavy_window_end_ms",
    "heavy_requests",
    "heavy_overlapping_light_count",
    "heavy_light_overlapping_pairs",
    "light_events_overlapped_by_heavy_count",
    "heavy_started_during_light_count",
    "heavy_completed_during_light_count",
    "actual_overlap",
}
RECON_KEYS = {"baseline", "candidate", "all_ok"}
RECON_SIDE_KEYS = {
    "light_alone",
    "mixed_light",
    "mixed_heavy",
    "deadline_or_rejected",
    "request_ids_unique",
    "all_ok",
}
RECON_LIGHT_KEYS = {
    "planned",
    "actual",
    "missing",
    "duplicate",
    "by_opcode",
}
RECON_HEAVY_KEYS = {
    "mode",
    "max_requests",
    "actual",
    "missing",
    "duplicate",
    "by_worker",
    "per_repeat",
    "work_fields_all_present",
}
RECON_DEADLINE_KEYS = {"busy", "error", "timeout", "deadline_exceeded"}
STAT_KEYS = {"requests", "p50_ms", "p95_ms", "p99_ms", "min_ms", "max_ms"}
CMP_KEYS = {
    "baseline",
    "candidate",
    "delta_p50_ms",
    "ratio_p50",
    "delta_p95_ms",
    "ratio_p95",
    "delta_max_ms",
    "ratio_max",
}
HEAVY_CMP_KEYS = CMP_KEYS | {
    "baseline_measured_ms",
    "candidate_measured_ms",
    "baseline_throughput_rps",
    "candidate_throughput_rps",
    "throughput_ratio",
    "throughput_scope",
    "per_repeat",
}
MIXED_THROUGHPUT_SCOPE = (
    "sum_heavy_requests_over_sum_per_repeat_mixed_light_plus_heavy_window_ms_including_light"
)
HEAVY_PER_REPEAT_KEYS = {"repeat", "baseline", "candidate"}
HEAVY_WINDOW_KEYS = {
    "window_start_ms",
    "window_end_ms",
    "window_ms",
    "light_requests",
    "heavy_requests",
    "throughput_rps",
}
LIGHT_ISOLATION_KEYS = {"by_side", "by_side_repeat"}
OPCODE_PHASE_KEYS = {"requests", "p95_ms"}
OPCODE_COMPARE_KEYS = {
    "light_alone",
    "mixed_light",
    "delta_p95_ms",
    "ratio_p95",
}
SOLO_MIXED_KEYS = {"baseline", "candidate", "delta_ratio_p50", "delta_ratio_p95", "delta_ratio_max"}
RATIO_KEYS = {"p50", "p95", "max"}
PAIR_DELTA_KEYS = {
    "pairs",
    "median_delta_ms",
    "min_delta_ms",
    "max_delta_ms",
    "positive_pairs",
    "negative_pairs",
    "zero_pairs",
}
COMPARISON_KEYS = {
    "light_alone",
    "mixed_light",
    "heavy",
    "solo_mixed_ratio",
    "paired",
    "light_isolation",
}
PAIRED_KEYS = {"light_alone", "mixed_light", "heavy"}
WORK_EQ_KEYS = {
    "light_request_counts_equal",
    "heavy_request_counts_equal",
    "heavy_work_counters_equal",
    "heavy_requests_baseline",
    "heavy_requests_candidate",
    "comparison_allowed",
}
VERDICT_KEYS = {
    "measurement_valid",
    "oracle_all_ok",
    "parity_ok",
    "controls_ok",
    "reconciliation_ok",
    "work_equivalence_ok",
    "actual_overlap_all_mixed_repeats",
    "candidate_light_alone_p50_improved",
    "candidate_mixed_light_p50_improved",
    "candidate_mixed_light_p95_improved",
    "candidate_heavy_p50_improved",
    "candidate_heavy_throughput_improved",
    "candidate_mixed_to_solo_p50_ratio_improved",
    "candidate_mixed_to_solo_p95_ratio_improved",
    "single_read_gain_extrapolated",
    "conclusion",
}
REDACTION_KEYS = {"self_check_ok", "private_markers_checked"}
FORBIDDEN_PUBLIC_KEYS = {
    "path",
    "paths",
    "file",
    "files_list",
    "query",
    "queries",
    "q",
    "pin",
    "snapshot_id",
    "root",
    "repo",
    "repository",
    "source",
    "revision",
    "commit",
    "url",
    "ip",
    "host",
    "raw",
    "raw_response",
    "response",
    "payload",
    "log",
    "config",
    "oracle",
    "text",
    "line",
    "location",
    "digest",
    "response_sha256",
    "hits_digest_sha256",
    "private",
}

# Allowlisted anonymous string values only.
CONSTANT_ENV_OS = ("Linux", "Windows", "Darwin")
CONSTANT_ENV_ARCH = ("x86_64", "AMD64", "aarch64", "arm64")
ERROR_CLASSES = ("none", "transport", "timeout", "invalid_json", "busy", "http_error")
OUTCOMES = ("success", "partial", "busy", "error")
CONCLUSIONS = (
    "measurement_invalid",
    "mixed_light_and_heavy_improved",
    "mixed_light_only_improved",
    "heavy_only_improved",
    "no_mixed_improvement_measured",
)


def current_tool_sha256() -> str:
    data = Path(__file__).resolve().read_bytes().replace(b"\r\n", b"\n")
    return hashlib.sha256(data).hexdigest()


def _is_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _is_number(value: Any) -> bool:
    return (
        isinstance(value, (int, float))
        and not isinstance(value, bool)
        and math.isfinite(float(value))
    )


def _round3(value: float) -> float:
    return round(float(value), 3)


def _ratio(num: float | None, den: float | None) -> float | None:
    if num is None or den is None or float(den) == 0.0:
        return None
    return round(float(num) / float(den), 6)


def _median(values: list[float]) -> float | None:
    if not values:
        return None
    ordered = sorted(values)
    n = len(ordered)
    if n % 2 == 1:
        return ordered[n // 2]
    return (ordered[n // 2 - 1] + ordered[n // 2]) / 2.0


def _stats_from_latency(latency: dict[str, Any], requests: int) -> dict[str, Any]:
    return {
        "requests": int(requests),
        "p50_ms": latency["p50_ms"],
        "p95_ms": latency["p95_ms"],
        "p99_ms": latency["p99_ms"],
        "min_ms": latency["min_ms"],
        "max_ms": latency["max_ms"],
    }


def _event_request_id(side: str, repeat: int, phase: str, sequence: int) -> str:
    return f"{side}-r{repeat}-{phase}-{sequence:05d}"


def _build_measured_event(
    query: dict[str, Any],
    pin: str,
    port: int,
    *,
    timeout: float,
    deadline: float,
    block_start: float,
    phase: str,
    repeat_index: int,
    side: str,
    sequence: int,
    workload_class: str,
    phase_timeout: float,
) -> tuple[dict[str, Any], str | None]:
    params = copy.deepcopy(query["params"])
    params["snapshot_id"] = pin
    res = B164.http_json_request(port, query["endpoint"], params, timeout=timeout, deadline=deadline)
    outcome, partial = B164.classify_outcome(
        query["endpoint"], res["status"], res["payload"], res["error_class"]
    )
    oracle_ok = B164.evaluate_oracle(
        query,
        pin,
        {"status": res["status"], "payload": res["payload"], "outcome": outcome},
    )
    payload = res["payload"]
    digest = None
    if isinstance(payload, (dict, list)):
        digest = B164.canonical_digest(payload)
    result_count = None
    candidate_files = None
    scanned_files = None
    full_scan = None
    work_fields_present = False
    if isinstance(payload, dict):
        hits = payload.get("hits")
        if isinstance(hits, list):
            result_count = len(hits)
        if workload_class == "heavy":
            candidate_files = payload.get("candidate_files")
            scanned_files = payload.get("scanned_files")
            full_scan = payload.get("full_scan")
            work_fields_present = all(
                isinstance(payload.get(k), int) and not isinstance(payload.get(k), bool)
                for k in ("candidate_files", "scanned_files")
            )
            if not isinstance(full_scan, bool):
                full_scan = None
    start_ms = _round3(max(0.0, (res["started"] - block_start) * 1000.0))
    end_ms = _round3(max(start_ms, (res["ended"] - block_start) * 1000.0))
    phase_deadline_ms = _round3(float(phase_timeout) * 1000.0)
    event = {
        "request_id": _event_request_id(side, repeat_index, phase, sequence),
        "side": side,
        "repeat": repeat_index,
        "reader_id": f"{side}-r{repeat_index}",
        "phase": phase,
        "workload_class": workload_class,
        "opcode": query["opcode"],
        "sequence": sequence,
        "start_ms": start_ms,
        "end_ms": end_ms,
        "duration_ms": _round3(end_ms - start_ms),
        "http_status": int(res["status"]),
        "body_bytes": int(res["body_bytes"]),
        "error_class": res["error_class"],
        "response_partial": partial,
        "outcome": outcome,
        "oracle_ok": bool(oracle_ok),
        "parity_ok": False,
        "result_count": result_count,
        "candidate_files": candidate_files,
        "scanned_files": scanned_files,
        "full_scan": full_scan,
        "work_fields_present": bool(work_fields_present),
        "phase_deadline_ms": phase_deadline_ms,
        "deadline_exceeded": bool(
            res["error_class"] == "timeout"
            or end_ms > phase_deadline_ms
        ),
        "rejected": bool(outcome in ("busy", "error")),
    }
    return event, digest


def _run_light_block(
    port: int,
    pin: str,
    config: dict[str, Any],
    repeat_index: int,
    *,
    rounds: int,
    phase: str,
    side: str,
) -> tuple[list[dict[str, Any]], dict[str, str | None], float]:
    queries = config["light_queries"]
    concurrency = int(config["light_concurrency"])
    timeout = float(config.get("http_timeout_s", 30.0))
    phase_timeout = float(config.get("phase_timeout_s", 30.0))
    block_start = time.perf_counter()
    deadline = time.monotonic() + phase_timeout
    tasks: queue.Queue[tuple[int, dict[str, Any]]] = queue.Queue()
    seq = 0
    for _ in range(rounds):
        for query in queries:
            tasks.put((seq, query))
            seq += 1
    total_tasks = seq
    events: list[dict[str, Any]] = []
    digests: dict[str, str | None] = {}
    lock = threading.Lock()
    deadline_hit = threading.Event()

    def worker() -> None:
        while True:
            if deadline - time.monotonic() <= 0:
                deadline_hit.set()
                return
            try:
                seq_no, query = tasks.get_nowait()
            except queue.Empty:
                return
            event, digest = _build_measured_event(
                query,
                pin,
                port,
                timeout=timeout,
                deadline=deadline,
                block_start=block_start,
                phase=phase,
                repeat_index=repeat_index,
                side=side,
                sequence=seq_no,
                workload_class="light",
                phase_timeout=phase_timeout,
            )
            with lock:
                events.append(event)
                digests[event["request_id"]] = digest

    threads = [
        threading.Thread(target=worker, daemon=True)
        for _ in range(min(concurrency, total_tasks))
    ]
    for thread in threads:
        thread.start()
    joined = B164.join_threads_bounded(threads, deadline + B164.PHASE_CLEANUP_GRACE_S)
    if not joined or len(events) != total_tasks or deadline_hit.is_set():
        fail(
            "phase_timeout_incomplete",
            "absolute phase deadline expired before the fixed light request count completed",
        )
    events.sort(key=lambda e: int(e["sequence"]))
    return events, digests, time.perf_counter() - block_start


def _run_mixed_block(
    port: int,
    pin: str,
    config: dict[str, Any],
    repeat_index: int,
    *,
    rounds: int,
    side: str,
) -> tuple[list[dict[str, Any]], list[dict[str, Any]], dict[str, str | None], float]:
    queries = config["light_queries"]
    heavy = config["heavy_query"]
    timeout = float(config.get("http_timeout_s", 30.0))
    phase_timeout = float(config.get("phase_timeout_s", 30.0))
    light_conc = int(config["light_concurrency"])
    heavy_conc = int(config["heavy_concurrency"])
    max_heavy_requests = int(config["heavy_max_requests_per_worker"])
    total_light = rounds * len(queries)
    light_tasks: queue.Queue[tuple[int, dict[str, Any]]] = queue.Queue()
    seq = 0
    for _ in range(rounds):
        for query in queries:
            light_tasks.put((seq, query))
            seq += 1
    block_start = time.perf_counter()
    deadline = time.monotonic() + phase_timeout
    light_events: list[dict[str, Any]] = []
    heavy_events: list[dict[str, Any]] = []
    digests: dict[str, str | None] = {}
    lock = threading.Lock()
    stop_heavy = threading.Event()
    barrier = threading.Barrier(light_conc + heavy_conc)
    light_done_count = 0
    deadline_hit = threading.Event()

    def light_worker() -> None:
        nonlocal light_done_count
        try:
            barrier.wait(timeout=max(0.1, deadline - time.monotonic()))
        except threading.BrokenBarrierError:
            deadline_hit.set()
            return
        while True:
            if deadline - time.monotonic() <= 0:
                deadline_hit.set()
                return
            try:
                seq_no, query = light_tasks.get_nowait()
            except queue.Empty:
                break
            event, digest = _build_measured_event(
                query,
                pin,
                port,
                timeout=timeout,
                deadline=deadline,
                block_start=block_start,
                phase="mixed_light",
                repeat_index=repeat_index,
                side=side,
                sequence=seq_no,
                workload_class="light",
                phase_timeout=phase_timeout,
            )
            with lock:
                light_events.append(event)
                digests[event["request_id"]] = digest
        with lock:
            light_done_count += 1
            if light_done_count == light_conc:
                stop_heavy.set()

    def heavy_worker(worker_index: int) -> None:
        try:
            barrier.wait(timeout=max(0.1, deadline - time.monotonic()))
        except threading.BrokenBarrierError:
            deadline_hit.set()
            return
        sent = 0
        while not stop_heavy.is_set() and sent < max_heavy_requests:
            if deadline - time.monotonic() <= 0:
                deadline_hit.set()
                return
            event, digest = _build_measured_event(
                heavy,
                pin,
                port,
                timeout=timeout,
                deadline=deadline,
                block_start=block_start,
                phase="mixed_heavy",
                repeat_index=repeat_index,
                side=side,
                sequence=10_000 + worker_index * 1000 + sent,
                workload_class="heavy",
                phase_timeout=phase_timeout,
            )
            with lock:
                heavy_events.append(event)
                digests[event["request_id"]] = digest
            sent += 1

    light_threads = [threading.Thread(target=light_worker, daemon=True) for _ in range(light_conc)]
    heavy_threads = [
        threading.Thread(target=heavy_worker, args=(i,), daemon=True)
        for i in range(heavy_conc)
    ]
    for thread in light_threads + heavy_threads:
        thread.start()
    cleanup_deadline = deadline + B164.PHASE_CLEANUP_GRACE_S
    light_joined = B164.join_threads_bounded(light_threads, cleanup_deadline)
    stop_heavy.set()
    heavy_joined = B164.join_threads_bounded(heavy_threads, cleanup_deadline)
    if (
        not light_joined
        or not heavy_joined
        or len(light_events) != total_light
        or deadline_hit.is_set()
    ):
        fail(
            "phase_timeout_incomplete",
            "absolute phase deadline expired before mixed block completed",
        )
    light_events.sort(key=lambda e: int(e["sequence"]))
    heavy_events.sort(key=lambda e: int(e["sequence"]))
    return light_events, heavy_events, digests, time.perf_counter() - block_start


def _run_warmup(
    port: int,
    pin: str,
    config: dict[str, Any],
    side: str,
    repeat_index: int,
) -> int:
    rounds = int(config["light_rounds_per_block"])
    passes = int(config["warmup_passes"])
    timeout = float(config.get("http_timeout_s", 30.0))
    discarded = 0
    for _ in range(passes):
        warm_events, _digests, _wall = _run_light_block(
            port,
            pin,
            config,
            -1,
            rounds=min(1, rounds),
            phase="light_alone",
            side=side,
        )
        for event in warm_events:
            if (
                event["outcome"] not in ("success", "partial")
                or event["oracle_ok"] is not True
            ):
                fail("warmup_failed", "warmup light request failed or oracle mismatch")
        discarded += len(warm_events)
        heavy_params = copy.deepcopy(config["heavy_query"]["params"])
        heavy_params["snapshot_id"] = pin
        res = B164.http_json_request(
            port,
            config["heavy_query"]["endpoint"],
            heavy_params,
            timeout=timeout,
        )
        outcome, partial = B164.classify_outcome(
            config["heavy_query"]["endpoint"],
            res["status"],
            res["payload"],
            res["error_class"],
        )
        if res["status"] != 200 or outcome != "partial" or partial is not True:
            fail("warmup_failed", "warmup heavy partial request failed")
        discarded += 1
    return discarded


def _summary_for_events(events: list[dict[str, Any]]) -> dict[str, Any]:
    return B164.event_timing_summary(events)


def _summarize_side(events: list[dict[str, Any]]) -> dict[str, Any]:
    by_phase = {
        phase: _summary_for_events([e for e in events if e["phase"] == phase])
        for phase in PHASES
    }
    by_opcode = {
        phase: B164.summarize_by_opcode([e for e in events if e["phase"] == phase])
        for phase in PHASES
    }
    return {
        "light_alone": by_phase["light_alone"],
        "mixed_light": by_phase["mixed_light"],
        "mixed_heavy": by_phase["mixed_heavy"],
        "by_opcode": by_opcode,
    }


def _overlap_for_side(side_events: list[dict[str, Any]], repeats: int) -> list[dict[str, Any]]:
    items: list[dict[str, Any]] = []
    for repeat_index in range(repeats):
        l_events = [
            e for e in side_events if e["phase"] == "mixed_light" and e["repeat"] == repeat_index
        ]
        h_events = [
            e for e in side_events if e["phase"] == "mixed_heavy" and e["repeat"] == repeat_index
        ]
        overlap = B164.compute_overlap(l_events, h_events)
        items.append({"side": side_events[0]["side"] if side_events else "baseline", "repeat": repeat_index, **overlap})
    return items


def _child_digest_maps(
    baseline_events: list[dict[str, Any]],
    candidate_events: list[dict[str, Any]],
) -> None:
    """Set parity_ok on public events by matching exact payload digests."""
    # Digests are carried on a private attribute during runtime only.
    def key(e: dict[str, Any]) -> tuple[int, str, int]:
        return (int(e["repeat"]), e["phase"], int(e["sequence"]))

    for side_events, other_side in (
        (baseline_events, "candidate"),
        (candidate_events, "baseline"),
    ):
        for event in side_events:
            event["parity_ok"] = False
    # light phases match by (repeat, phase, sequence); heavy match sorted lists per repeat.
    base_map = {key(e): e for e in baseline_events if e["workload_class"] == "light"}
    cand_map = {key(e): e for e in candidate_events if e["workload_class"] == "light"}
    for side_events, own_map, other_map in (
        (baseline_events, base_map, cand_map),
        (candidate_events, cand_map, base_map),
    ):
        for event in side_events:
            if event["workload_class"] == "light":
                k = key(event)
                other = other_map.get(k)
                if (
                    other is not None
                    and event.get("_payload_digest") is not None
                    and event.get("_payload_digest") == other.get("_payload_digest")
                    and event["oracle_ok"] is True
                    and other["oracle_ok"] is True
                ):
                    event["parity_ok"] = True
    for side_events, other_events in (
        (baseline_events, candidate_events),
        (candidate_events, baseline_events),
    ):
        for event in side_events:
            if event["workload_class"] != "heavy":
                continue
            repeat_index = int(event["repeat"])
            other_digests = {
                other.get("_payload_digest")
                for other in other_events
                if other["phase"] == "mixed_heavy"
                and int(other["repeat"]) == repeat_index
                and other.get("_payload_digest") is not None
            }
            if (
                event.get("_payload_digest") is not None
                and event.get("_payload_digest") in other_digests
                and event["oracle_ok"] is True
            ):
                event["parity_ok"] = True


def _reconcile_side(
    side: str,
    events: list[dict[str, Any]],
    config: dict[str, Any],
) -> dict[str, Any]:
    rounds = int(config["light_rounds_per_block"])
    repeats = int(config["repeats"])
    queries = config["light_queries"]
    light_by_opcode = {}
    for q in queries:
        light_by_opcode[q["opcode"]] = light_by_opcode.get(q["opcode"], 0) + 1
    planned_light = len(queries) * rounds
    max_heavy = int(config["heavy_concurrency"]) * int(config["heavy_max_requests_per_worker"])
    ids = [e["request_id"] for e in events]
    duplicate_ids = len(ids) - len(set(ids))
    global_keys = [(e["side"], e["repeat"], e["phase"], e["sequence"]) for e in events]
    duplicate_keys = len(global_keys) - len(set(global_keys))

    def light_recon(phase: str) -> dict[str, Any]:
        phase_events = [e for e in events if e["phase"] == phase]
        actual_by_op = {op: 0 for op in light_by_opcode}
        for e in phase_events:
            if e["opcode"] in actual_by_op:
                actual_by_op[e["opcode"]] += 1
        return {
            "planned": planned_light * repeats,
            "actual": len(phase_events),
            "missing": max(0, planned_light * repeats - len(phase_events)),
            "duplicate": duplicate_keys,
            "by_opcode": {
                op: {
                    "planned": planned_light if repeats == 0 else light_by_opcode[op] * rounds * repeats,
                    "actual": actual_by_op[op],
                }
                for op in sorted(light_by_opcode)
            },
        }

    heavy_events = [e for e in events if e["phase"] == "mixed_heavy"]
    worker_counts: dict[str, int] = {}
    for e in heavy_events:
        seq = int(e["sequence"])
        worker = (seq - 10_000) // 1000
        worker_counts[str(worker)] = worker_counts.get(str(worker), 0) + 1
    per_repeat_heavy = [
        {
            "repeat": repeat_index,
            "actual": sum(
                1
                for e in heavy_events
                if int(e["repeat"]) == repeat_index
            ),
            "max_requests": max_heavy,
        }
        for repeat_index in range(repeats)
    ]
    deadline_counts = {
        "busy": sum(1 for e in events if e["outcome"] == "busy"),
        "error": sum(1 for e in events if e["outcome"] == "error"),
        "timeout": sum(1 for e in events if e["error_class"] == "timeout"),
        "deadline_exceeded": sum(
            1 for e in events if e.get("deadline_exceeded") is True
        ),
    }
    deadline_clean = all(
        deadline_counts[key] == 0
        for key in ("busy", "error", "timeout", "deadline_exceeded")
    )
    light_ok = all(
        light_recon(phase)["actual"] == light_recon(phase)["planned"]
        and light_recon(phase)["missing"] == 0
        and light_recon(phase)["duplicate"] == 0
        and all(v["planned"] == v["actual"] for v in light_recon(phase)["by_opcode"].values())
        for phase in LIGHT_PHASES
    )
    heavy_ok = (
        0 < len(heavy_events) <= max_heavy * repeats
        and all(item["actual"] > 0 and item["actual"] <= item["max_requests"] for item in per_repeat_heavy)
        and all(e.get("work_fields_present") is True for e in heavy_events)
    )
    return {
        "light_alone": light_recon("light_alone"),
        "mixed_light": light_recon("mixed_light"),
        "mixed_heavy": {
            "mode": "bounded_workers_until_light_complete",
            "max_requests": max_heavy * repeats,
            "actual": len(heavy_events),
            "missing": 0,
            "duplicate": duplicate_keys,
            "by_worker": worker_counts,
            "per_repeat": per_repeat_heavy,
            "work_fields_all_present": all(e.get("work_fields_present") is True for e in heavy_events),
        },
        "deadline_or_rejected": deadline_counts,
        "request_ids_unique": duplicate_ids == 0 and duplicate_keys == 0,
        "all_ok": bool(
            light_ok
            and heavy_ok
            and duplicate_ids == 0
            and duplicate_keys == 0
            and deadline_clean
        ),
    }


def _reconcile(report_sides: dict[str, Any], config: dict[str, Any]) -> dict[str, Any]:
    baseline = _reconcile_side("baseline", report_sides["baseline"]["events"], config)
    candidate = _reconcile_side("candidate", report_sides["candidate"]["events"], config)
    return {
        "baseline": baseline,
        "candidate": candidate,
        "all_ok": bool(baseline["all_ok"] and candidate["all_ok"]),
    }


def _work_equivalence(
    baseline_events: list[dict[str, Any]],
    candidate_events: list[dict[str, Any]],
    config: dict[str, Any],
) -> dict[str, Any]:
    def phase_events(events: list[dict[str, Any]], phase: str, repeat: int | None = None) -> list[dict[str, Any]]:
        return [
            e
            for e in events
            if e["phase"] == phase and (repeat is None or int(e["repeat"]) == repeat)
        ]

    def light_signature(events: list[dict[str, Any]]) -> list[tuple[int, str, int, str]]:
        return sorted(
            (int(e["repeat"]), e["phase"], int(e["sequence"]), e["opcode"])
            for e in events
            if e["workload_class"] == "light"
        )

    light_equal = light_signature(baseline_events) == light_signature(candidate_events)
    repeats = int(config["repeats"])
    base_heavy_per_repeat = [
        len(phase_events(baseline_events, "mixed_heavy", r)) for r in range(repeats)
    ]
    cand_heavy_per_repeat = [
        len(phase_events(candidate_events, "mixed_heavy", r)) for r in range(repeats)
    ]
    heavy_counts_equal = base_heavy_per_repeat == cand_heavy_per_repeat

    def heavy_work_sets(
        events: list[dict[str, Any]],
    ) -> dict[int, list[tuple[int, int, bool, int]]]:
        result: dict[int, list[tuple[int, int, bool, int]]] = {}
        for repeat_index in range(repeats):
            vals: list[tuple[int, int, bool, int]] = []
            for e in phase_events(events, "mixed_heavy", repeat_index):
                if not (
                    _is_int(e["candidate_files"])
                    and _is_int(e["scanned_files"])
                    and isinstance(e["full_scan"], bool)
                    and _is_int(e["result_count"])
                ):
                    vals.append((-1, -1, False, -1))
                    continue
                vals.append(
                    (
                        int(e["candidate_files"]),
                        int(e["scanned_files"]),
                        bool(e["full_scan"]),
                        int(e["result_count"]),
                    )
                )
            # Every heavy request uses the same frozen heavy query; compare the
            # distinct per-request work signatures seen in each repeat so a
            # timing-dependent difference in request count does not invalidate
            # otherwise identical per-request work.
            result[repeat_index] = sorted(set(vals))
        return result

    heavy_work_equal = heavy_work_sets(baseline_events) == heavy_work_sets(candidate_events)
    base_heavy = len(phase_events(baseline_events, "mixed_heavy"))
    cand_heavy = len(phase_events(candidate_events, "mixed_heavy"))
    heavy_present = all(n > 0 for n in base_heavy_per_repeat) and all(
        n > 0 for n in cand_heavy_per_repeat
    )
    return {
        "light_request_counts_equal": bool(light_equal),
        "heavy_request_counts_equal": bool(heavy_counts_equal),
        "heavy_work_counters_equal": bool(heavy_work_equal and heavy_present),
        "heavy_requests_baseline": base_heavy,
        "heavy_requests_candidate": cand_heavy,
        "comparison_allowed": bool(light_equal and heavy_work_equal and heavy_present),
    }


def _throughput_rps(heavy_requests: int, measured_ms: float | None) -> float | None:
    if measured_ms is None or float(measured_ms) <= 0.0:
        return None
    return round(int(heavy_requests) / (float(measured_ms) / 1000.0), 3)


def _mixed_window_stats(events: list[dict[str, Any]], repeats: int) -> dict[str, Any]:
    """Per-repeat mixed light+heavy window and aggregate bounded throughput.

    Each repeat's events use a separate relative zero because every repeat runs
    a fresh reader.  Windows must therefore be summed per repeat rather than
    taken from a single global min/max across repeats.
    """
    per_repeat: list[dict[str, Any]] = []
    total_heavy = 0
    total_light = 0
    total_ms = 0.0
    all_windows_present = True
    for repeat_index in range(repeats):
        mixed = [
            e
            for e in events
            if int(e["repeat"]) == repeat_index
            and e["phase"] in ("mixed_light", "mixed_heavy")
        ]
        light = [e for e in mixed if e["phase"] == "mixed_light"]
        heavy = [e for e in mixed if e["phase"] == "mixed_heavy"]
        if mixed:
            start = _round3(min(float(e["start_ms"]) for e in mixed))
            end = _round3(max(float(e["end_ms"]) for e in mixed))
            window_ms: float | None = _round3(max(0.0, end - start))
            total_ms += window_ms
        else:
            start = None
            end = None
            window_ms = None
            all_windows_present = False
        total_light += len(light)
        total_heavy += len(heavy)
        per_repeat.append(
            {
                "repeat": repeat_index,
                "window_start_ms": start,
                "window_end_ms": end,
                "window_ms": window_ms,
                "light_requests": len(light),
                "heavy_requests": len(heavy),
                "throughput_rps": _throughput_rps(len(heavy), window_ms),
            }
        )
    measured_ms = _round3(total_ms) if all_windows_present else None
    return {
        "per_repeat": per_repeat,
        "light_requests": total_light,
        "heavy_requests": total_heavy,
        "measured_ms": measured_ms,
        "throughput_rps": _throughput_rps(total_heavy, measured_ms),
    }


def _phase_opcode_p95(
    events: list[dict[str, Any]], phase: str, opcode: str
) -> dict[str, Any]:
    durations = [
        float(e["duration_ms"])
        for e in events
        if e["phase"] == phase and e["opcode"] == opcode
    ]
    latency = B164.latency_summary(durations)
    return {"requests": len(durations), "p95_ms": latency["p95_ms"]}


def _build_light_isolation(
    baseline_events: list[dict[str, Any]],
    candidate_events: list[dict[str, Any]],
) -> dict[str, Any]:
    sides = {"baseline": baseline_events, "candidate": candidate_events}
    by_side: dict[str, dict[str, Any]] = {}
    by_side_repeat: list[dict[str, Any]] = []
    repeats = 1 + max(
        (int(e["repeat"]) for events in sides.values() for e in events),
        default=-1,
    )
    for side in SIDES:
        events = sides[side]
        opcodes = sorted(
            {e["opcode"] for e in events if e["workload_class"] == "light"}
        )
        side_stats: dict[str, Any] = {}
        for opcode in opcodes:
            solo = _phase_opcode_p95(events, "light_alone", opcode)
            mixed = _phase_opcode_p95(events, "mixed_light", opcode)
            delta = (
                _round3(float(mixed["p95_ms"]) - float(solo["p95_ms"]))
                if solo["p95_ms"] is not None and mixed["p95_ms"] is not None
                else None
            )
            side_stats[opcode] = {
                "light_alone": solo,
                "mixed_light": mixed,
                "delta_p95_ms": delta,
                "ratio_p95": _ratio(mixed["p95_ms"], solo["p95_ms"]),
            }
        by_side[side] = side_stats
        for repeat_index in range(repeats):
            repeat_events = [
                e for e in events if int(e["repeat"]) == repeat_index
            ]
            for opcode in opcodes:
                solo = _phase_opcode_p95(repeat_events, "light_alone", opcode)
                mixed = _phase_opcode_p95(repeat_events, "mixed_light", opcode)
                delta = (
                    _round3(float(mixed["p95_ms"]) - float(solo["p95_ms"]))
                    if solo["p95_ms"] is not None and mixed["p95_ms"] is not None
                    else None
                )
                by_side_repeat.append(
                    {
                        "side": side,
                        "repeat": repeat_index,
                        "opcode": opcode,
                        "light_alone": solo,
                        "mixed_light": mixed,
                        "delta_p95_ms": delta,
                        "ratio_p95": _ratio(mixed["p95_ms"], solo["p95_ms"]),
                    }
                )
    return {"by_side": by_side, "by_side_repeat": by_side_repeat}


def _paired_delta(
    base_events: list[dict[str, Any]],
    cand_events: list[dict[str, Any]],
    phase: str,
) -> dict[str, Any]:
    def by_key(events: list[dict[str, Any]]) -> dict[tuple[int, int], dict[str, Any]]:
        return {
            (int(e["repeat"]), int(e["sequence"])): e
            for e in events
            if e["phase"] == phase
        }

    bmap = by_key(base_events)
    cmap = by_key(cand_events)
    deltas: list[float] = []
    for k in sorted(set(bmap) & set(cmap)):
        deltas.append(_round3(float(cmap[k]["duration_ms"]) - float(bmap[k]["duration_ms"])))
    median = _median(deltas)
    return {
        "pairs": len(deltas),
        "median_delta_ms": _round3(median) if median is not None else None,
        "min_delta_ms": _round3(min(deltas)) if deltas else None,
        "max_delta_ms": _round3(max(deltas)) if deltas else None,
        "positive_pairs": sum(1 for d in deltas if d > 0),
        "negative_pairs": sum(1 for d in deltas if d < 0),
        "zero_pairs": sum(1 for d in deltas if d == 0),
    }


def _build_comparison(
    baseline_events: list[dict[str, Any]],
    candidate_events: list[dict[str, Any]],
) -> dict[str, Any]:
    base_summary = _summarize_side(baseline_events)
    cand_summary = _summarize_side(candidate_events)

    def compare_phase(phase: str, heavy: bool = False) -> dict[str, Any]:
        bs = base_summary[phase]
        cs = cand_summary[phase]
        b_lat = _stats_from_latency(bs["latency_ms"], bs["requests"])
        c_lat = _stats_from_latency(cs["latency_ms"], cs["requests"])
        result = {
            "baseline": b_lat,
            "candidate": c_lat,
            "delta_p50_ms": _round3(c_lat["p50_ms"] - b_lat["p50_ms"])
            if b_lat["p50_ms"] is not None and c_lat["p50_ms"] is not None
            else None,
            "ratio_p50": _ratio(c_lat["p50_ms"], b_lat["p50_ms"]),
            "delta_p95_ms": _round3(c_lat["p95_ms"] - b_lat["p95_ms"])
            if b_lat["p95_ms"] is not None and c_lat["p95_ms"] is not None
            else None,
            "ratio_p95": _ratio(c_lat["p95_ms"], b_lat["p95_ms"]),
            "delta_max_ms": _round3(c_lat["max_ms"] - b_lat["max_ms"])
            if b_lat["max_ms"] is not None and c_lat["max_ms"] is not None
            else None,
            "ratio_max": _ratio(c_lat["max_ms"], b_lat["max_ms"]),
        }
        if heavy:
            repeats = 1 + max(
                (
                    int(e["repeat"])
                    for e in baseline_events + candidate_events
                ),
                default=-1,
            )
            b_stats = _mixed_window_stats(baseline_events, repeats)
            c_stats = _mixed_window_stats(candidate_events, repeats)
            result.update(
                {
                    "baseline_measured_ms": b_stats["measured_ms"],
                    "candidate_measured_ms": c_stats["measured_ms"],
                    "baseline_throughput_rps": b_stats["throughput_rps"],
                    "candidate_throughput_rps": c_stats["throughput_rps"],
                    "throughput_ratio": _ratio(
                        c_stats["throughput_rps"], b_stats["throughput_rps"]
                    ),
                    "throughput_scope": MIXED_THROUGHPUT_SCOPE,
                    "per_repeat": [
                        {
                            "repeat": repeat_index,
                            "baseline": {
                                k: v
                                for k, v in b_stats["per_repeat"][repeat_index].items()
                                if k != "repeat"
                            },
                            "candidate": {
                                k: v
                                for k, v in c_stats["per_repeat"][repeat_index].items()
                                if k != "repeat"
                            },
                        }
                        for repeat_index in range(repeats)
                    ],
                }
            )
        return result

    light_alone = compare_phase("light_alone")
    mixed_light = compare_phase("mixed_light")
    heavy = compare_phase("mixed_heavy", heavy=True)

    def mix_ratio(solo_val: float | None, mixed_val: float | None) -> float | None:
        return _ratio(mixed_val, solo_val)

    base_ratio = {
        "p50": mix_ratio(light_alone["baseline"]["p50_ms"], mixed_light["baseline"]["p50_ms"]),
        "p95": mix_ratio(light_alone["baseline"]["p95_ms"], mixed_light["baseline"]["p95_ms"]),
        "max": mix_ratio(light_alone["baseline"]["max_ms"], mixed_light["baseline"]["max_ms"]),
    }
    cand_ratio = {
        "p50": mix_ratio(light_alone["candidate"]["p50_ms"], mixed_light["candidate"]["p50_ms"]),
        "p95": mix_ratio(light_alone["candidate"]["p95_ms"], mixed_light["candidate"]["p95_ms"]),
        "max": mix_ratio(light_alone["candidate"]["max_ms"], mixed_light["candidate"]["max_ms"]),
    }
    solo_mixed = {
        "baseline": base_ratio,
        "candidate": cand_ratio,
        "delta_ratio_p50": _round3(cand_ratio["p50"] - base_ratio["p50"])
        if cand_ratio["p50"] is not None and base_ratio["p50"] is not None
        else None,
        "delta_ratio_p95": _round3(cand_ratio["p95"] - base_ratio["p95"])
        if cand_ratio["p95"] is not None and base_ratio["p95"] is not None
        else None,
        "delta_ratio_max": _round3(cand_ratio["max"] - base_ratio["max"])
        if cand_ratio["max"] is not None and base_ratio["max"] is not None
        else None,
    }
    return {
        "light_alone": light_alone,
        "mixed_light": mixed_light,
        "heavy": heavy,
        "solo_mixed_ratio": solo_mixed,
        "paired": {
            "light_alone": _paired_delta(baseline_events, candidate_events, "light_alone"),
            "mixed_light": _paired_delta(baseline_events, candidate_events, "mixed_light"),
            "heavy": _paired_delta(baseline_events, candidate_events, "mixed_heavy"),
        },
        "light_isolation": _build_light_isolation(
            baseline_events, candidate_events
        ),
    }

def _build_overlap(side_events: dict[str, list[dict[str, Any]]], repeats: int) -> dict[str, Any]:
    items: list[dict[str, Any]] = []
    for side in SIDES:
        events = side_events[side]
        for repeat_index in range(repeats):
            l_events = [
                e for e in events if e["phase"] == "mixed_light" and int(e["repeat"]) == repeat_index
            ]
            h_events = [
                e for e in events if e["phase"] == "mixed_heavy" and int(e["repeat"]) == repeat_index
            ]
            overlap = B164.compute_overlap(l_events, h_events)
            items.append({"side": side, "repeat": repeat_index, **overlap})
    return {
        "by_side_repeat": items,
        "all_mixed_repeats_actual_overlap": bool(items)
        and all(item["actual_overlap"] is True for item in items),
        "total_heavy_overlapping_light": sum(
            int(item["heavy_overlapping_light_count"]) for item in items
        ),
        "total_heavy_light_overlapping_pairs": sum(
            int(item["heavy_light_overlapping_pairs"]) for item in items
        ),
        "total_light_events_overlapped_by_heavy": sum(
            int(item["light_events_overlapped_by_heavy_count"]) for item in items
        ),
        "total_heavy_completed_during_light": sum(
            int(item["heavy_completed_during_light_count"]) for item in items
        ),
    }


def _aggregate_resources(reader_resources: list[dict[str, Any]], repeats: int) -> dict[str, Any]:
    sampled = [r for r in reader_resources if r.get("sampled") is True]
    cpu_values = [r["cpu_ticks_delta"] for r in sampled if _is_int(r.get("cpu_ticks_delta"))]
    rss_values = [r["rss_peak_kb"] for r in sampled if _is_int(r.get("rss_peak_kb"))]
    rss_end_values = [r["rss_end_kb"] for r in sampled if _is_int(r.get("rss_end_kb"))]
    mem_values = [r["mem_available_min_kb"] for r in sampled if _is_int(r.get("mem_available_min_kb"))]
    disk_values = [r["disk_free_min_bytes"] for r in sampled if _is_int(r.get("disk_free_min_bytes"))]
    return {
        "reader_instances": repeats,
        "sampled_instances": len(sampled),
        "cpu_ticks_delta_total": sum(cpu_values) if cpu_values else None,
        "rss_peak_kb_max": max(rss_values) if rss_values else None,
        "rss_end_kb_max": max(rss_end_values) if rss_end_values else None,
        "mem_available_min_kb": min(mem_values) if mem_values else None,
        "disk_free_min_bytes": min(disk_values) if disk_values else None,
    }


def _public_identity(
    xref: dict[str, Any],
    provenance_verified: bool,
) -> dict[str, Any]:
    info = xref["build_info"]
    return {
        "code_commit": info["commit"],
        "version": info["version"],
        "index_format": int(info["index_format"]),
        "dirty": info["dirty"],
        "binary_sha256": xref["sha256"],
        "static_elf": bool(xref["static_elf"]),
        "musl_release": bool(xref["musl_release"]),
        "provenance_verified": bool(provenance_verified),
    }


def _binary_identity_ok(
    identity: dict[str, Any],
    side: str,
    fixture_kind: str,
) -> bool:
    try:
        if not isinstance(identity, dict) or set(identity.keys()) != BINARY_KEYS:
            return False
        if identity["dirty"] != "false":
            return False
        if not _is_int(identity["index_format"]) or identity["index_format"] != AUTHORIZED_INDEX_FORMAT:
            return False
        if re.fullmatch(r"[0-9a-f]{40}", str(identity["code_commit"])) is None:
            return False
        if not isinstance(identity["version"], str) or not identity["version"]:
            return False
        if re.fullmatch(r"[0-9a-f]{64}", str(identity["binary_sha256"])) is None:
            return False
        for key in ("static_elf", "musl_release", "provenance_verified"):
            if not isinstance(identity[key], bool):
                return False
        if identity["musl_release"] and not identity["static_elf"]:
            return False
        if fixture_kind == "authorized_existing_fixed_snapshot":
            expected = BASELINE_COMMIT if side == "baseline" else CANDIDATE_COMMIT
            if identity["code_commit"] != expected:
                return False
            if identity["version"] != AUTHORIZED_VERSION:
                return False
            if not (
                identity["static_elf"]
                and identity["musl_release"]
                and identity["provenance_verified"]
            ):
                return False
        else:
            if identity["provenance_verified"] is not False:
                return False
        return True
    except Exception:
        return False


def _workload_public(config: dict[str, Any], fixture_kind: str) -> dict[str, Any]:
    labels = EXPECTED_LABELS[fixture_kind]
    light = config["light_queries"]
    heavy = config["heavy_query"]
    return {
        "public_workload_id": labels["public_workload_id"],
        "pin_alias": labels["pin_alias"],
        "mount_aliases": list(labels["mount_aliases"]),
        "light_query_count": len(light),
        "light_query_opcodes": [q["opcode"] for q in light],
        "light_opcodes": sorted({q["opcode"] for q in light}),
        "heavy_opcodes": [heavy["opcode"]],
        "repeats": int(config["repeats"]),
        "warmup_passes": int(config["warmup_passes"]),
        "light_concurrency": int(config["light_concurrency"]),
        "heavy_concurrency": int(config["heavy_concurrency"]),
        "light_rounds_per_block": int(config["light_rounds_per_block"]),
        "heavy_max_requests_per_worker": int(config["heavy_max_requests_per_worker"]),
        "phase_timeout_s": float(config.get("phase_timeout_s", 30.0)),
        "http_timeout_s": float(config.get("http_timeout_s", 30.0)),
        "light_requests_per_block": len(light) * int(config["light_rounds_per_block"]),
        "heavy_max_requests_per_block": int(config["heavy_concurrency"])
        * int(config["heavy_max_requests_per_worker"]),
        "termination_conditions": list(PUBLIC_TERMINATION_CONDITIONS),
        "oracle_truth_sources": sorted(
            {q.get("oracle", {}).get("kind", "unknown") for q in light}
        ),
        "single_read": False,
        "mixed_heavy_included": True,
    }


def _schedule_public() -> dict[str, Any]:
    return {
        "side_orders": [list(row) for row in SIDE_ORDERS],
        "interleaved": True,
        "fresh_reader_process_each_side_repeat": True,
        "warmup_scope": "each_fresh_reader_before_measured_repeat",
    }


def _build_verdict(
    *,
    controls: dict[str, Any],
    overlap: dict[str, Any],
    work_equivalence: dict[str, Any],
    reconciliation: dict[str, Any],
    comparison: dict[str, Any],
    sides_events: dict[str, list[dict[str, Any]]],
    redaction_ok: bool,
) -> dict[str, Any]:
    controls_ok = all(
        isinstance(controls.get(k), bool) and controls[k] is True
        for k in CONTROLS_KEYS
    )
    events_all = [e for side in SIDES for e in sides_events[side]]
    oracle_all = bool(events_all) and all(e.get("oracle_ok") is True for e in events_all)
    parity_all = bool(events_all) and all(e.get("parity_ok") is True for e in events_all)
    rec_ok = reconciliation.get("all_ok") is True
    work_ok = work_equivalence.get("comparison_allowed") is True
    overlap_ok = overlap.get("all_mixed_repeats_actual_overlap") is True
    measurement_valid = bool(
        controls_ok
        and oracle_all
        and parity_all
        and rec_ok
        and work_ok
        and overlap_ok
        and redaction_ok
    )
    la = comparison["light_alone"]
    ml = comparison["mixed_light"]
    hv = comparison["heavy"]
    ratio = comparison["solo_mixed_ratio"]

    def improved(cmp: dict[str, Any], side_key: str, metric: str, lower: bool = True) -> bool:
        b = cmp["baseline"][metric]
        c = cmp["candidate"][metric]
        if b is None or c is None:
            return False
        return bool(c < b if lower else c > b)

    light_solo_p50 = improved(la, "baseline", "p50_ms")
    mixed_light_p50 = improved(ml, "baseline", "p50_ms")
    mixed_light_p95 = improved(ml, "baseline", "p95_ms")
    heavy_p50 = improved(hv, "baseline", "p50_ms")
    heavy_tput = bool(
        hv.get("baseline_throughput_rps") is not None
        and hv.get("candidate_throughput_rps") is not None
        and hv["candidate_throughput_rps"] > hv["baseline_throughput_rps"]
    )
    ratio_p50 = bool(
        ratio["candidate"]["p50"] is not None
        and ratio["baseline"]["p50"] is not None
        and ratio["candidate"]["p50"] < ratio["baseline"]["p50"]
    )
    ratio_p95 = bool(
        ratio["candidate"]["p95"] is not None
        and ratio["baseline"]["p95"] is not None
        and ratio["candidate"]["p95"] < ratio["baseline"]["p95"]
    )
    if not measurement_valid:
        conclusion = "measurement_invalid"
    elif mixed_light_p50 and heavy_p50:
        conclusion = "mixed_light_and_heavy_improved"
    elif mixed_light_p50:
        conclusion = "mixed_light_only_improved"
    elif heavy_p50:
        conclusion = "heavy_only_improved"
    else:
        conclusion = "no_mixed_improvement_measured"
    return {
        "measurement_valid": measurement_valid,
        "oracle_all_ok": oracle_all,
        "parity_ok": parity_all,
        "controls_ok": controls_ok,
        "reconciliation_ok": rec_ok,
        "work_equivalence_ok": work_ok,
        "actual_overlap_all_mixed_repeats": overlap_ok,
        "candidate_light_alone_p50_improved": light_solo_p50,
        "candidate_mixed_light_p50_improved": mixed_light_p50,
        "candidate_mixed_light_p95_improved": mixed_light_p95,
        "candidate_heavy_p50_improved": heavy_p50,
        "candidate_heavy_throughput_improved": heavy_tput,
        "candidate_mixed_to_solo_p50_ratio_improved": ratio_p50,
        "candidate_mixed_to_solo_p95_ratio_improved": ratio_p95,
        "single_read_gain_extrapolated": False,
        "conclusion": conclusion,
    }


def _readers_schedule_ok(report: dict[str, Any]) -> bool:
    workload = report.get("workload", {})
    schedule = report.get("schedule", {})
    readers = report.get("readers")
    if not isinstance(workload, dict) or not isinstance(schedule, dict) or not isinstance(readers, list):
        return False
    repeats = workload.get("repeats")
    warmup_passes = workload.get("warmup_passes")
    light_query_count = workload.get("light_query_count")
    if not (
        _is_int(repeats)
        and _is_int(warmup_passes)
        and _is_int(light_query_count)
    ):
        return False
    if repeats != len(SIDE_ORDERS) or warmup_passes != 1:
        return False
    if schedule.get("side_orders") != [list(row) for row in SIDE_ORDERS]:
        return False
    if schedule.get("interleaved") is not True:
        return False
    if schedule.get("fresh_reader_process_each_side_repeat") is not True:
        return False
    if schedule.get("warmup_scope") != "each_fresh_reader_before_measured_repeat":
        return False
    if len(readers) != len(SIDE_ORDERS) * len(SIDES):
        return False
    expected_order = [
        (side, repeat_index)
        for repeat_index, order in enumerate(SIDE_ORDERS)
        for side in order
    ]
    observed_order = []
    for item in readers:
        if not isinstance(item, dict) or not isinstance(item.get("side"), str) or not _is_int(item.get("repeat")):
            return False
        observed_order.append((item["side"], item["repeat"]))
    if observed_order != expected_order:
        return False
    seen: set[str] = set()
    for item in readers:
        side = item["side"]
        repeat_index = int(item["repeat"])
        reader_id = f"{side}-r{repeat_index}"
        if item.get("reader_id") != reader_id or reader_id in seen:
            return False
        seen.add(reader_id)
        if item.get("fresh_process") is not True:
            return False
        if item.get("warmup_passes") != 1:
            return False
        if item.get("warmup_discarded_requests") != light_query_count + 1:
            return False
        if item.get("server_ready") is not True or item.get("stats_verified") is not True:
            return False
    return True


def _events_bounded(
    events: list[dict[str, Any]],
    phase_timeout_s: float,
) -> bool:
    bound = (
        float(phase_timeout_s)
        + B164.PHASE_CLEANUP_GRACE_S
        + B164.PHASE_DEADLINE_TIMING_TOLERANCE_S
    ) * 1000.0
    for event in events:
        try:
            start = float(event["start_ms"])
            end = float(event["end_ms"])
            duration = float(event["duration_ms"])
        except Exception:
            return False
        if not (math.isfinite(start) and math.isfinite(end) and math.isfinite(duration)):
            return False
        if start < 0 or end < start or end > bound:
            return False
        if abs(duration - _round3(end - start)) > 1e-6:
            return False
    return True


def _events_within_phase_deadline(
    events: list[dict[str, Any]],
    phase_timeout_s: float,
) -> bool:
    deadline_ms = float(phase_timeout_s) * 1000.0
    for event in events:
        try:
            if event.get("deadline_exceeded") is not False:
                return False
            if float(event["end_ms"]) > deadline_ms:
                return False
        except Exception:
            return False
    return True


def _refresh_report_derivations(
    report: dict[str, Any],
    config: dict[str, Any],
) -> None:
    sides_events = {
        side: report["sides"][side]["events"] for side in SIDES
    }
    repeats = int(config["repeats"])
    report["sides"]["baseline"]["summary"] = _summarize_side(sides_events["baseline"])
    report["sides"]["candidate"]["summary"] = _summarize_side(sides_events["candidate"])
    report["overlap"] = _build_overlap(sides_events, repeats)
    report["reconciliation"] = _reconcile(report["sides"], config)
    report["work_equivalence"] = _work_equivalence(
        sides_events["baseline"], sides_events["candidate"], config
    )
    report["comparison"] = _build_comparison(
        sides_events["baseline"], sides_events["candidate"]
    )
    controls = report["controls"]
    controls["schedule_interleaved_ok"] = _readers_schedule_ok(report)
    controls["readers_fresh_per_repeat_ok"] = bool(controls["schedule_interleaved_ok"])
    controls["warmup_ok"] = bool(controls["schedule_interleaved_ok"])
    controls["all_events_bounded"] = _events_bounded(
        sides_events["baseline"] + sides_events["candidate"],
        float(config.get("phase_timeout_s", 30.0)),
    )
    controls["all_events_within_phase_deadline"] = (
        _events_within_phase_deadline(
            sides_events["baseline"] + sides_events["candidate"],
            float(config.get("phase_timeout_s", 30.0)),
        )
    )
    controls["light_oracle_all_ok"] = all(
        e["oracle_ok"] is True
        for e in sides_events["baseline"]
        if e["phase"] == "light_alone"
    ) and all(
        e["oracle_ok"] is True
        for e in sides_events["candidate"]
        if e["phase"] == "light_alone"
    )
    controls["mixed_light_oracle_all_ok"] = all(
        e["oracle_ok"] is True
        for e in sides_events["baseline"]
        if e["phase"] == "mixed_light"
    ) and all(
        e["oracle_ok"] is True
        for e in sides_events["candidate"]
        if e["phase"] == "mixed_light"
    )
    controls["mixed_heavy_oracle_all_ok"] = all(
        e["oracle_ok"] is True
        for e in sides_events["baseline"]
        if e["phase"] == "mixed_heavy"
    ) and all(
        e["oracle_ok"] is True
        for e in sides_events["candidate"]
        if e["phase"] == "mixed_heavy"
    )
    controls["result_parity_ok"] = all(
        e["parity_ok"] is True
        for side in SIDES
        for e in sides_events[side]
    )
    controls["actual_overlap_all_mixed_repeats"] = report["overlap"][
        "all_mixed_repeats_actual_overlap"
    ]
    controls["work_equivalence_ok"] = report["work_equivalence"]["comparison_allowed"]
    controls["reconciliation_ok"] = report["reconciliation"]["all_ok"]
    report["verdict"] = _build_verdict(
        controls=controls,
        overlap=report["overlap"],
        work_equivalence=report["work_equivalence"],
        reconciliation=report["reconciliation"],
        comparison=report["comparison"],
        sides_events=sides_events,
        redaction_ok=report["redaction"]["self_check_ok"] is True,
    )
    report["status"] = "passed" if report["verdict"]["measurement_valid"] else "failed"


def _strip_private_event_fields(events: list[dict[str, Any]]) -> None:
    for event in events:
        event.pop("_payload_digest", None)


def _measure_ab_schedule(
    *,
    fixture_kind: str,
    config: dict[str, Any],
    pin: str,
    binaries: dict[str, Path],
    indexes: dict[str, Path],
    root: Path,
    work_dir: Path,
    build_infos: dict[str, dict[str, Any]],
    stats_identity_check,
) -> dict[str, Any]:
    repeats = int(config["repeats"])
    if repeats != len(SIDE_ORDERS):
        fail("config_invalid", "fixed benchmark requires exactly three measured repeats")
    if int(config["warmup_passes"]) != 1:
        fail("config_invalid", "fixed benchmark requires exactly one warmup pass per reader")
    events_by_side: dict[str, list[dict[str, Any]]] = {side: [] for side in SIDES}
    readers: list[dict[str, Any]] = []
    resources_by_side: dict[str, list[dict[str, Any]]] = {side: [] for side in SIDES}
    wrong_pin_results: list[dict[str, Any]] = []
    observed_aggregates: list[tuple[str, dict[str, Any]]] = []

    for repeat_index in range(repeats):
        order = SIDE_ORDERS[repeat_index]
        for side in order:
            reader_id = f"{side}-r{repeat_index}"
            log_path = work_dir / f"serve-{reader_id}.log"
            proc = None
            try:
                proc, port, health = B169._start_server_private(
                    str(binaries[side]),
                    indexes[side],
                    root,
                    pin,
                    timeout=30,
                    log_path=log_path,
                )
                stats = B169.http_json_request(port, "/api/v1/stats", {}, timeout=30.0)
                if stats["status"] != 200:
                    fail("stats_identity_mismatch", f"{reader_id} stats request failed")
                aggregate = stats_identity_check(
                    side, stats["payload"], build_infos[side], reader_id
                )
                observed_aggregates.append((side, aggregate))
                warmup_discarded = _run_warmup(port, pin, config, side, repeat_index)
                sampler = B164.ResourceSampler(proc.pid, indexes[side])
                sampler.start()
                try:
                    light_events, light_digests, _light_wall = _run_light_block(
                        port,
                        pin,
                        config,
                        repeat_index,
                        rounds=int(config["light_rounds_per_block"]),
                        phase="light_alone",
                        side=side,
                    )
                    mixed_light, mixed_heavy, mixed_digests, _mixed_wall = _run_mixed_block(
                        port,
                        pin,
                        config,
                        repeat_index,
                        rounds=int(config["light_rounds_per_block"]),
                        side=side,
                    )
                finally:
                    resource = sampler.finish()
                controls = B164.run_controls(
                    port,
                    pin,
                    config,
                    timeout=float(config.get("http_timeout_s", 30.0)),
                )
                wrong_pin_results.append(controls)
                if controls.get("wrong_pin_control_ok") is not True:
                    fail("wrong_pin_control_failed", f"{reader_id} wrong-pin control failed")
                for event in light_events:
                    event["_payload_digest"] = light_digests.get(event["request_id"])
                for event in mixed_light:
                    event["_payload_digest"] = mixed_digests.get(event["request_id"])
                for event in mixed_heavy:
                    event["_payload_digest"] = mixed_digests.get(event["request_id"])
                events_by_side[side].extend(light_events)
                events_by_side[side].extend(mixed_light)
                events_by_side[side].extend(mixed_heavy)
                resources_by_side[side].append(resource)
                readers.append(
                    {
                        "reader_id": reader_id,
                        "side": side,
                        "repeat": repeat_index,
                        "fresh_process": True,
                        "warmup_passes": int(config["warmup_passes"]),
                        "warmup_discarded_requests": int(warmup_discarded),
                        "server_ready": bool(health.get("ready") is True and health.get("snapshot_id") == pin),
                        "stats_verified": True,
                    }
                )
            finally:
                B164.stop_server(proc)
    # stable anonymous order in the public report
    phase_order = {phase: idx for idx, phase in enumerate(PHASES)}
    for side in SIDES:
        events_by_side[side].sort(
            key=lambda e: (
                int(e["repeat"]),
                phase_order[e["phase"]],
                int(e["sequence"]),
            )
        )
    _child_digest_maps(events_by_side["baseline"], events_by_side["candidate"])
    _strip_private_event_fields(events_by_side["baseline"])
    _strip_private_event_fields(events_by_side["candidate"])
    if not observed_aggregates:
        fail("artifact_aggregate_mismatch", "no reader stats aggregate observed")
    for side, aggregate in observed_aggregates:
        if aggregate != observed_aggregates[0][1]:
            fail("artifact_aggregate_mismatch", "baseline/candidate reader scale aggregates differ")
    return {
        "events": events_by_side,
        "readers": readers,
        "resources": resources_by_side,
        "aggregate": observed_aggregates[0][1],
        "wrong_pin_results": wrong_pin_results,
    }

# ---------------------------------------------------------------------------
# Strict offline public verifier.
# ---------------------------------------------------------------------------


def _v_req(condition: Any, code: str, message: str) -> None:
    if not condition:
        fail(code, message)


def _v_exact(obj: Any, keys: set[str], context: str) -> None:
    if not isinstance(obj, dict):
        _v_req(False, "report_schema_invalid", f"{context} must be an object")
    actual = set(obj.keys())
    extra = actual - keys
    if extra:
        _v_req(False, "report_allowlist_violation", f"{context} contains unexpected key(s)")
    if keys - actual:
        _v_req(False, "report_schema_invalid", f"{context} missing required key(s)")


def _v_bool(value: Any, context: str) -> bool:
    _v_req(isinstance(value, bool), "report_schema_invalid", f"{context} must be bool")
    return value


def _v_int(
    value: Any,
    context: str,
    *,
    minimum: int | None = None,
    maximum: int | None = None,
) -> int:
    ok = _is_int(value)
    if minimum is not None:
        ok = ok and value >= minimum
    if maximum is not None:
        ok = ok and value <= maximum
    _v_req(ok, "report_schema_invalid", f"{context} must be an integer in range")
    return int(value)


def _v_number(value: Any, context: str) -> float:
    _v_req(_is_number(value), "report_schema_invalid", f"{context} must be a finite number")
    return float(value)


def _v_hex64(value: Any, context: str) -> str:
    _v_req(
        isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) is not None,
        "report_schema_invalid",
        f"{context} must be lowercase hex64",
    )
    return value


def _v_hex40(value: Any, context: str) -> str:
    _v_req(
        isinstance(value, str) and re.fullmatch(r"[0-9a-f]{40}", value) is not None,
        "report_schema_invalid",
        f"{context} must be lowercase hex40",
    )
    return value


def _v_version(value: Any, context: str) -> str:
    _v_req(
        isinstance(value, str)
        and re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.-]+)?", value)
        is not None,
        "report_schema_invalid",
        f"{context} version invalid",
    )
    return value


def _v_forbidden_keys(value: Any, context: str = "report") -> None:
    if isinstance(value, dict):
        for key, child in value.items():
            _v_req(isinstance(key, str), "report_schema_invalid", f"{context} non-string key")
            if key in FORBIDDEN_PUBLIC_KEYS:
                fail("report_allowlist_violation", f"{context} contains forbidden public key")
            _v_forbidden_keys(child, f"{context}.{key}")
    elif isinstance(value, list):
        for idx, child in enumerate(value):
            _v_forbidden_keys(child, f"{context}[{idx}]")


def _same_canonical(left: Any, right: Any) -> bool:
    return B164.canonical_digest(left) == B164.canonical_digest(right)


def _check_binary_identity(
    identity: Any,
    side: str,
    fixture_kind: str,
    expected_sha: str | None,
) -> None:
    _v_exact(identity, BINARY_KEYS, side)
    _v_hex40(identity["code_commit"], f"{side}.code_commit")
    _v_version(identity["version"], f"{side}.version")
    _v_req(
        _is_int(identity["index_format"]) and identity["index_format"] == AUTHORIZED_INDEX_FORMAT,
        "report_consistency_violation",
        f"{side}.index_format must be 22",
    )
    _v_req(
        identity["dirty"] == "false",
        "report_consistency_violation",
        f"{side}.dirty must be 'false'",
    )
    _v_hex64(identity["binary_sha256"], f"{side}.binary_sha256")
    for flag in ("static_elf", "musl_release", "provenance_verified"):
        _v_bool(identity[flag], f"{side}.{flag}")
    if identity["musl_release"]:
        _v_req(
            identity["static_elf"] is True,
            "report_consistency_violation",
            f"{side}.musl_release requires static_elf",
        )
    if fixture_kind == "authorized_existing_fixed_snapshot":
        expected_commit = BASELINE_COMMIT if side == "baseline" else CANDIDATE_COMMIT
        expected_binary_sha = (
            BASELINE_BINARY_SHA256 if side == "baseline" else CANDIDATE_BINARY_SHA256
        )
        _v_req(
            identity["code_commit"] == expected_commit,
            "report_consistency_violation",
            f"authorized {side} commit mismatch",
        )
        _v_req(
            identity["version"] == AUTHORIZED_VERSION,
            "report_consistency_violation",
            f"authorized {side} version mismatch",
        )
        _v_req(
            identity["binary_sha256"] == expected_binary_sha,
            "report_consistency_violation",
            f"authorized {side} binary sha256 mismatch",
        )
        _v_req(
            identity["static_elf"] is True
            and identity["musl_release"] is True
            and identity["provenance_verified"] is True,
            "report_consistency_violation",
            f"authorized {side} requires verified clean static musl release binary",
        )
    else:
        _v_req(
            identity["provenance_verified"] is False,
            "report_consistency_violation",
            "synthetic identity provenance_verified must be false",
        )
    if expected_sha is not None:
        _v_hex64(expected_sha, f"{side} expected binary sha256")
        _v_req(
            identity["binary_sha256"] == expected_sha,
            "report_consistency_violation",
            f"{side} binary sha256 differs from explicit expected digest",
        )


def _check_environment(environment: Any) -> None:
    _v_exact(environment, ENVIRONMENT_KEYS, "environment")
    _v_req(
        environment["os_family"] in CONSTANT_ENV_OS,
        "report_schema_invalid",
        "environment.os_family invalid",
    )
    _v_req(
        environment["os_arch"] in CONSTANT_ENV_ARCH,
        "report_schema_invalid",
        "environment.os_arch invalid",
    )
    _v_version(environment["python"], "environment.python")
    _v_int(environment["cpu_logical"], "environment.cpu_logical", minimum=1)


def _check_workload(workload: Any, fixture_kind: str) -> dict[str, Any]:
    _v_exact(workload, WORKLOAD_KEYS, "workload")
    labels = EXPECTED_LABELS[fixture_kind]
    _v_req(
        workload["public_workload_id"] == labels["public_workload_id"],
        "report_consistency_violation",
        "workload.public_workload_id mismatch",
    )
    _v_req(
        workload["pin_alias"] == labels["pin_alias"],
        "report_consistency_violation",
        "workload.pin_alias mismatch",
    )
    _v_req(
        workload["mount_aliases"] == labels["mount_aliases"],
        "report_consistency_violation",
        "workload.mount_aliases mismatch",
    )
    light_query_count = _v_int(
        workload["light_query_count"], "workload.light_query_count", minimum=6, maximum=12
    )
    light_query_opcodes = workload["light_query_opcodes"]
    _v_req(
        isinstance(light_query_opcodes, list)
        and len(light_query_opcodes) == light_query_count
        and all(isinstance(op, str) and op in LIGHT_OPCODES for op in light_query_opcodes),
        "report_schema_invalid",
        "workload.light_query_opcodes invalid",
    )
    expected_counts = (
        AUTHORIZED_LIGHT_OPCODE_COUNTS
        if fixture_kind == "authorized_existing_fixed_snapshot"
        else SYNTHETIC_LIGHT_OPCODE_COUNTS
    )
    actual_counts: dict[str, int] = {}
    for op in light_query_opcodes:
        actual_counts[op] = actual_counts.get(op, 0) + 1
    _v_req(
        actual_counts == expected_counts,
        "report_consistency_violation",
        "workload light opcode counts mismatch fixed frozen workload",
    )
    _v_req(
        workload["light_opcodes"] == sorted(set(light_query_opcodes)),
        "report_consistency_violation",
        "workload.light_opcodes mismatch",
    )
    _v_req(
        workload["heavy_opcodes"] == ["heavy_search"],
        "report_consistency_violation",
        "workload.heavy_opcodes mismatch",
    )
    for field in (
        "repeats",
        "warmup_passes",
        "light_concurrency",
        "heavy_concurrency",
        "light_rounds_per_block",
        "heavy_max_requests_per_worker",
    ):
        _v_int(workload[field], f"workload.{field}", minimum=1, maximum=100)
    _v_req(
        workload["repeats"] == AUTHORIZED_FROZEN_CFG["repeats"],
        "report_consistency_violation",
        "workload.repeats must match frozen #164 value",
    )
    _v_req(
        workload["warmup_passes"] == AUTHORIZED_FROZEN_CFG["warmup_passes"],
        "report_consistency_violation",
        "workload.warmup_passes must match frozen #164 value",
    )
    for field in (
        "light_concurrency",
        "heavy_concurrency",
        "light_rounds_per_block",
        "heavy_max_requests_per_worker",
    ):
        _v_req(
            workload[field] == AUTHORIZED_FROZEN_CFG[field],
            "report_consistency_violation",
            f"workload.{field} must match frozen #164 value",
        )
    _v_req(
        workload["light_concurrency"] + workload["heavy_concurrency"] <= 12,
        "report_consistency_violation",
        "workload total concurrency exceeds bound",
    )
    phase_timeout = _v_number(workload["phase_timeout_s"], "workload.phase_timeout_s")
    http_timeout = _v_number(workload["http_timeout_s"], "workload.http_timeout_s")
    _v_req(
        phase_timeout == float(AUTHORIZED_FROZEN_CFG["phase_timeout_s"]),
        "report_consistency_violation",
        "workload.phase_timeout_s must match frozen #164 value",
    )
    _v_req(
        http_timeout == float(AUTHORIZED_FROZEN_CFG["http_timeout_s"]),
        "report_consistency_violation",
        "workload.http_timeout_s must match frozen #164 value",
    )
    _v_req(
        workload["light_requests_per_block"]
        == light_query_count * workload["light_rounds_per_block"],
        "report_consistency_violation",
        "workload.light_requests_per_block mismatch",
    )
    _v_req(
        workload["heavy_max_requests_per_block"]
        == workload["heavy_concurrency"] * workload["heavy_max_requests_per_worker"],
        "report_consistency_violation",
        "workload.heavy_max_requests_per_block mismatch",
    )
    _v_req(
        workload["termination_conditions"] == PUBLIC_TERMINATION_CONDITIONS,
        "report_consistency_violation",
        "workload.termination_conditions mismatch",
    )
    oracle_sources = workload["oracle_truth_sources"]
    _v_req(
        isinstance(oracle_sources, list)
        and len(oracle_sources) >= 1
        and oracle_sources == sorted(set(oracle_sources))
        and all(isinstance(kind, str) and kind in ORACLE_TRUTH_KINDS for kind in oracle_sources),
        "report_schema_invalid",
        "workload.oracle_truth_sources invalid",
    )
    _v_req(
        workload["single_read"] is False,
        "report_consistency_violation",
        "workload.single_read must be false",
    )
    _v_req(
        workload["mixed_heavy_included"] is True,
        "report_consistency_violation",
        "workload.mixed_heavy_included must be true",
    )
    return workload


def _check_schedule_and_readers(report: dict[str, Any]) -> None:
    schedule = report["schedule"]
    _v_exact(schedule, SCHEDULE_KEYS, "schedule")
    _v_req(
        schedule["side_orders"] == [list(row) for row in SIDE_ORDERS],
        "report_consistency_violation",
        "schedule.side_orders mismatch fixed AB/BA/AB order",
    )
    _v_req(schedule["interleaved"] is True, "report_consistency_violation", "schedule.interleaved must be true")
    _v_req(
        schedule["fresh_reader_process_each_side_repeat"] is True,
        "report_consistency_violation",
        "schedule fresh reader flag must be true",
    )
    _v_req(
        schedule["warmup_scope"] == "each_fresh_reader_before_measured_repeat",
        "report_consistency_violation",
        "schedule warmup scope mismatch",
    )
    readers = report["readers"]
    _v_req(isinstance(readers, list), "report_schema_invalid", "readers must be a list")
    for idx, item in enumerate(readers):
        _v_exact(item, READER_KEYS, f"readers[{idx}]")
        _v_req(isinstance(item["reader_id"], str), "report_schema_invalid", "reader_id must be string")
        _v_req(item["side"] in SIDES, "report_schema_invalid", "reader side invalid")
        _v_int(item["repeat"], f"readers[{idx}].repeat", minimum=0, maximum=2)
        _v_bool(item["fresh_process"], f"readers[{idx}].fresh_process")
        _v_int(item["warmup_passes"], f"readers[{idx}].warmup_passes", minimum=0, maximum=3)
        _v_int(
            item["warmup_discarded_requests"],
            f"readers[{idx}].warmup_discarded_requests",
            minimum=1,
            maximum=1000,
        )
        _v_bool(item["server_ready"], f"readers[{idx}].server_ready")
        _v_bool(item["stats_verified"], f"readers[{idx}].stats_verified")
    _v_req(
        _readers_schedule_ok(report),
        "report_consistency_violation",
        "readers/schedule do not satisfy fixed interleaved fresh-reader warmup contract",
    )


def _check_artifact_aggregate_preflight_fixture(
    report: dict[str, Any], fixture_kind: str, repeats: int
) -> None:
    artifact = report["artifact"]
    _v_exact(artifact, ARTIFACT_KEYS, "artifact")
    for key in ARTIFACT_KEYS:
        _v_bool(artifact[key], f"artifact.{key}")
    if fixture_kind == "authorized_existing_fixed_snapshot":
        _v_req(
            artifact["reused_existing_immutable_artifact"] is True
            and artifact["index_rebuilt"] is False
            and artifact["capture_performed"] is False
            and artifact["read_only_reader_started"] is True
            and artifact["reader_layout_independent"] is True
            and artifact["reader_matches_source_artifact"] is True
            and artifact["artifact_identity_unchanged"] is True
            and artifact["synthetic_fixture_only"] is False,
            "report_consistency_violation",
            "authorized artifact flags mismatch immutable read-only reuse contract",
        )
    else:
        _v_req(
            artifact["reused_existing_immutable_artifact"] is False
            and artifact["index_rebuilt"] is True
            and artifact["capture_performed"] is False
            and artifact["read_only_reader_started"] is True
            and artifact["reader_layout_independent"] is True
            and artifact["reader_matches_source_artifact"] is True
            and artifact["artifact_identity_unchanged"] is True
            and artifact["synthetic_fixture_only"] is True,
            "report_consistency_violation",
            "synthetic artifact flags mismatch fixture contract",
        )

    aggregate = report["snapshot_aggregate"]
    _v_exact(aggregate, SNAPSHOT_KEYS, "snapshot_aggregate")
    for key in SNAPSHOT_KEYS:
        _v_int(aggregate[key], f"snapshot_aggregate.{key}", minimum=0)
    _v_req(aggregate["mounts"] >= 1, "report_consistency_violation", "snapshot mounts must be positive")
    if fixture_kind == "authorized_existing_fixed_snapshot":
        _v_req(
            aggregate == AUTHORIZED_SNAPSHOT_AGGREGATE,
            "report_consistency_violation",
            "authorized snapshot_aggregate mismatch fixed #146/#164 identity",
        )
    else:
        _v_req(
            aggregate["files"] >= 1,
            "report_consistency_violation",
            "synthetic snapshot files must be positive",
        )

    preflight = report["resource_preflight"]
    _v_exact(preflight, PREFLIGHT_KEYS, "resource_preflight")
    ok = _v_bool(preflight["ok"], "resource_preflight.ok")
    disk = _v_int(preflight["disk_free_bytes"], "resource_preflight.disk_free_bytes", minimum=0)
    mem = preflight["mem_available_kb"]
    if mem is not None:
        _v_int(mem, "resource_preflight.mem_available_kb", minimum=0)
    min_disk = _v_int(preflight["min_disk_free_bytes"], "resource_preflight.min_disk_free_bytes", minimum=0)
    min_mem = _v_int(preflight["min_mem_available_kb"], "resource_preflight.min_mem_available_kb", minimum=0)
    _v_req(
        ok is True and disk >= min_disk and (mem is None or mem >= min_mem),
        "report_consistency_violation",
        "resource_preflight does not satisfy minimum resources",
    )

    fixture = report["fixture"]
    if fixture_kind == "authorized_existing_fixed_snapshot":
        _v_req(fixture is None, "report_schema_invalid", "authorized fixture must be null")
    else:
        _v_exact(fixture, FIXTURE_KEYS, "fixture")
        _v_req(
            fixture["synthetic_public"] is True
            and fixture["git_generations"] == 2
            and fixture["generations_distinct"] is True
            and fixture["a_pin_alias"] == "pin-a"
            and fixture["b_pin_alias"] == "pin-b"
            and fixture["wrong_pin_cross_generation_409"] is True
            and fixture["cross_generation_content_differs"] is True,
            "report_consistency_violation",
            "synthetic fixture identity/isolation contract not satisfied",
        )
        _v_int(fixture["files"], "fixture.files", minimum=1, maximum=1000000)
        _v_int(fixture["bytes"], "fixture.bytes", minimum=1)


def _check_side_resources(resources: Any, repeats: int, fixture_kind: str) -> None:
    _v_exact(resources, RESOURCE_KEYS, "side.resources")
    _v_req(
        resources["reader_instances"] == repeats,
        "report_consistency_violation",
        "side.resources.reader_instances mismatch",
    )
    sampled = _v_int(
        resources["sampled_instances"],
        "side.resources.sampled_instances",
        minimum=0,
        maximum=repeats,
    )
    for key in ("cpu_ticks_delta_total", "rss_peak_kb_max", "rss_end_kb_max", "mem_available_min_kb", "disk_free_min_bytes"):
        value = resources[key]
        if value is not None:
            _v_int(value, f"side.resources.{key}", minimum=0)
    if sampled > 0:
        for key in ("cpu_ticks_delta_total", "rss_peak_kb_max", "rss_end_kb_max", "mem_available_min_kb", "disk_free_min_bytes"):
            _v_req(
                resources[key] is not None,
                "report_consistency_violation",
                f"side.resources.{key} missing despite sampled instances",
            )
    else:
        for key in ("cpu_ticks_delta_total", "rss_peak_kb_max", "rss_end_kb_max", "mem_available_min_kb", "disk_free_min_bytes"):
            _v_req(
                resources[key] is None,
                "report_consistency_violation",
                f"side.resources.{key} must be null when no instance sampled",
            )
    if fixture_kind == "authorized_existing_fixed_snapshot":
        _v_req(
            sampled == repeats,
            "report_consistency_violation",
            "authorized reader resource sampling must cover every fresh reader",
        )


def _check_event_consistency(event: dict[str, Any], context: str) -> None:
    error_class = event["error_class"]
    status = event["http_status"]
    outcome = event["outcome"]
    partial = event["response_partial"]
    if error_class in ("timeout", "transport", "invalid_json"):
        _v_req(
            outcome == "error" and partial is None,
            "report_consistency_violation",
            f"{context} error outcome/partial mismatch",
        )
    elif error_class == "busy":
        _v_req(
            outcome == "busy" and partial is None,
            "report_consistency_violation",
            f"{context} busy outcome/partial mismatch",
        )
    elif error_class == "http_error":
        _v_req(
            outcome == "error" and partial is None,
            "report_consistency_violation",
            f"{context} http_error outcome/partial mismatch",
        )
    else:
        _v_req(
            status == 200,
            "report_consistency_violation",
            f"{context} success/partial outcome requires http status 200",
        )
        if outcome == "success":
            _v_req(partial is False, "report_consistency_violation", f"{context} success requires partial=false")
        elif outcome == "partial":
            _v_req(partial is True, "report_consistency_violation", f"{context} partial requires partial=true")
        elif outcome == "error":
            _v_req(partial is None, "report_consistency_violation", f"{context} error requires partial=null")
        else:
            _v_req(False, "report_consistency_violation", f"{context} invalid outcome for error_class none")
    if partial is not None:
        _v_bool(partial, f"{context}.response_partial")


def _check_side_events(
    events: Any,
    side: str,
    workload: dict[str, Any],
    fixture_kind: str,
) -> list[dict[str, Any]]:
    _v_req(isinstance(events, list), "report_schema_invalid", f"sides.{side}.events must be a list")
    repeats = workload["repeats"]
    rounds = workload["light_rounds_per_block"]
    light_query_count = workload["light_query_count"]
    light_seq_count = workload["light_requests_per_block"]
    light_query_opcodes = workload["light_query_opcodes"]
    light_opcodes = set(workload["light_opcodes"])
    heavy_conc = workload["heavy_concurrency"]
    heavy_max = workload["heavy_max_requests_per_worker"]
    phase_timeout = float(workload["phase_timeout_s"])
    bound_ms = (
        phase_timeout
        + B164.PHASE_CLEANUP_GRACE_S
        + B164.PHASE_DEADLINE_TIMING_TOLERANCE_S
    ) * 1000.0

    heavy_worker_sents: dict[tuple[int, int], list[int]] = {}
    request_ids: set[str] = set()
    for idx, event in enumerate(events):
        ctx = f"sides.{side}.events[{idx}]"
        _v_exact(event, EVENT_KEYS, ctx)
        _v_req(event["side"] == side, "report_consistency_violation", f"{ctx} side label mismatch")
        repeat_index = _v_int(event["repeat"], f"{ctx}.repeat", minimum=0, maximum=repeats - 1)
        phase = event["phase"]
        _v_req(isinstance(phase, str) and phase in PHASES, "report_schema_invalid", f"{ctx}.phase invalid")
        expected_reader = f"{side}-r{repeat_index}"
        _v_req(
            event["reader_id"] == expected_reader,
            "report_consistency_violation",
            f"{ctx} reader_id does not match side/repeat slot",
        )
        workload_class = event["workload_class"]
        _v_req(
            workload_class == ("heavy" if phase == "mixed_heavy" else "light"),
            "report_consistency_violation",
            f"{ctx} workload_class/phase mismatch",
        )
        opcode = event["opcode"]
        _v_req(isinstance(opcode, str), "report_schema_invalid", f"{ctx}.opcode invalid")
        if workload_class == "light":
            _v_req(phase in LIGHT_PHASES, "report_consistency_violation", f"{ctx} light phase invalid")
            _v_req(opcode in light_opcodes, "report_consistency_violation", f"{ctx} light opcode invalid")
            seq = _v_int(event["sequence"], f"{ctx}.sequence", minimum=0, maximum=light_seq_count - 1)
            _v_req(
                opcode == light_query_opcodes[seq % light_query_count],
                "report_consistency_violation",
                f"{ctx} opcode does not match fixed query order for sequence",
            )
        else:
            _v_req(phase == "mixed_heavy", "report_consistency_violation", f"{ctx} heavy phase invalid")
            _v_req(opcode == "heavy_search", "report_consistency_violation", f"{ctx} heavy opcode invalid")
            seq = _v_int(event["sequence"], f"{ctx}.sequence", minimum=10_000, maximum=10_000 + heavy_conc * 1000 - 1)
            offset = seq - 10_000
            worker = offset // 1000
            sent = offset % 1000
            _v_req(sent < heavy_max, "report_consistency_violation", f"{ctx} heavy sequence exceeds per-worker cap")
            heavy_worker_sents.setdefault((repeat_index, worker), []).append(sent)
        expected_request_id = f"{side}-r{repeat_index}-{phase}-{seq:05d}"
        _v_req(
            event["request_id"] == expected_request_id,
            "report_consistency_violation",
            f"{ctx} request_id does not match side/repeat/phase/sequence",
        )
        _v_req(
            event["request_id"] not in request_ids,
            "report_consistency_violation",
            f"{ctx} duplicate request_id",
        )
        request_ids.add(event["request_id"])

        start_ms = _v_number(event["start_ms"], f"{ctx}.start_ms")
        end_ms = _v_number(event["end_ms"], f"{ctx}.end_ms")
        duration_ms = _v_number(event["duration_ms"], f"{ctx}.duration_ms")
        _v_req(
            start_ms >= 0.0
            and end_ms >= start_ms
            and end_ms <= bound_ms
            and abs(duration_ms - _round3(end_ms - start_ms)) <= 1e-6,
            "report_consistency_violation",
            f"{ctx} timing/duration/deadline mismatch",
        )
        _v_int(event["http_status"], f"{ctx}.http_status", minimum=0, maximum=599)
        _v_int(event["body_bytes"], f"{ctx}.body_bytes", minimum=0)
        _v_req(
            event["error_class"] in ERROR_CLASSES,
            "report_schema_invalid",
            f"{ctx}.error_class invalid",
        )
        _v_req(event["outcome"] in OUTCOMES, "report_schema_invalid", f"{ctx}.outcome invalid")
        _check_event_consistency(event, ctx)
        _v_req(
            abs(_v_number(event["phase_deadline_ms"], f"{ctx}.phase_deadline_ms") - _round3(phase_timeout * 1000.0)) <= 1e-6,
            "report_consistency_violation",
            f"{ctx}.phase_deadline_ms mismatch fixed phase timeout",
        )
        deadline_exceeded = _v_bool(event["deadline_exceeded"], f"{ctx}.deadline_exceeded")
        _v_req(
            deadline_exceeded
            is bool(event["error_class"] == "timeout" or end_ms > phase_timeout * 1000.0),
            "report_consistency_violation",
            f"{ctx}.deadline_exceeded inconsistency",
        )
        rejected = _v_bool(event["rejected"], f"{ctx}.rejected")
        _v_req(
            rejected is bool(event["outcome"] in ("busy", "error")),
            "report_consistency_violation",
            f"{ctx}.rejected inconsistency",
        )
        oracle_ok = _v_bool(event["oracle_ok"], f"{ctx}.oracle_ok")
        parity_ok = _v_bool(event["parity_ok"], f"{ctx}.parity_ok")
        if parity_ok:
            _v_req(oracle_ok is True, "report_consistency_violation", f"{ctx} parity requires oracle_ok")
        result_count = event["result_count"]
        if result_count is not None:
            _v_int(result_count, f"{ctx}.result_count", minimum=0)
        if workload_class == "heavy":
            for field in ("candidate_files", "scanned_files"):
                value = event[field]
                if value is not None:
                    _v_int(value, f"{ctx}.{field}", minimum=0)
            full_scan = event["full_scan"]
            if full_scan is not None:
                _v_bool(full_scan, f"{ctx}.full_scan")
            expected_present = _is_int(event["candidate_files"]) and _is_int(event["scanned_files"])
            _v_req(
                event["work_fields_present"] is expected_present
                if isinstance(event["work_fields_present"], bool)
                else False,
                "report_consistency_violation",
                f"{ctx}.work_fields_present inconsistency",
            )
            if expected_present:
                _v_req(
                    isinstance(event["full_scan"], bool),
                    "report_consistency_violation",
                    f"{ctx}.full_scan required with work counters",
                )
            else:
                _v_req(
                    event["full_scan"] is None,
                    "report_consistency_violation",
                    f"{ctx}.full_scan must be null without work counters",
                )
            if oracle_ok:
                _v_req(
                    event["work_fields_present"] is True
                    and isinstance(event["full_scan"], bool)
                    and _is_int(event["result_count"])
                    and event["result_count"] >= 1,
                    "report_consistency_violation",
                    f"{ctx} heavy oracle_ok requires complete work counters and nonempty hits",
                )
                _v_req(
                    event["outcome"] == "partial" and event["response_partial"] is True,
                    "report_consistency_violation",
                    f"{ctx} heavy oracle_ok requires bounded partial outcome",
                )
        else:
            _v_req(
                event["candidate_files"] is None
                and event["scanned_files"] is None
                and event["full_scan"] is None
                and event["work_fields_present"] is False,
                "report_consistency_violation",
                f"{ctx} light event must not carry heavy work counters",
            )
            if oracle_ok:
                _v_req(
                    event["outcome"] == "success"
                    and event["response_partial"] is False,
                    "report_consistency_violation",
                    f"{ctx} light oracle_ok requires success outcome",
                )

    # Per-worker heavy send indices must be contiguous from zero.
    for (repeat_index, worker), sents in heavy_worker_sents.items():
        ordered = sorted(sents)
        _v_req(
            ordered == list(range(len(ordered))),
            "report_consistency_violation",
            "heavy worker sequence sends must be contiguous",
        )
    return events


def _check_side_summary(summary: Any, events: list[dict[str, Any]], side: str) -> None:
    _v_exact(summary, SIDE_SUMMARY_KEYS, f"sides.{side}.summary")
    recomputed = _summarize_side(events)
    _v_req(
        _same_canonical(summary, recomputed),
        "report_consistency_violation",
        f"sides.{side}.summary does not match recomputed event timing statistics",
    )


def _minimal_config_from_workload(workload: dict[str, Any]) -> dict[str, Any]:
    return {
        "repeats": workload["repeats"],
        "light_rounds_per_block": workload["light_rounds_per_block"],
        "light_queries": [
            {"opcode": opcode} for opcode in workload["light_query_opcodes"]
        ],
        "heavy_concurrency": workload["heavy_concurrency"],
        "heavy_max_requests_per_worker": workload["heavy_max_requests_per_worker"],
        "phase_timeout_s": workload["phase_timeout_s"],
        "http_timeout_s": workload["http_timeout_s"],
    }


def _check_controls(
    report: dict[str, Any],
    workload: dict[str, Any],
    fixture_kind: str,
    overlap_recomputed: dict[str, Any],
    work_recomputed: dict[str, Any],
    recon_recomputed: dict[str, Any],
    sides_events: dict[str, list[dict[str, Any]]],
) -> None:
    controls = report["controls"]
    _v_exact(controls, CONTROLS_KEYS, "controls")
    for key in CONTROLS_KEYS:
        _v_bool(controls[key], f"controls.{key}")
    artifact = report["artifact"]
    expected: dict[str, Any] = {
        "binary_identity_ok": True,
        "artifact_identity_unchanged": artifact["artifact_identity_unchanged"],
        "reader_matches_source_artifact": artifact["reader_matches_source_artifact"],
        "reader_layout_independent": artifact["reader_layout_independent"],
        "schedule_interleaved_ok": _readers_schedule_ok(report),
        "readers_fresh_per_repeat_ok": _readers_schedule_ok(report),
        "warmup_ok": _readers_schedule_ok(report),
        "all_events_bounded": _events_bounded(
            sides_events["baseline"] + sides_events["candidate"],
            float(workload["phase_timeout_s"]),
        ),
        "all_events_within_phase_deadline": _events_within_phase_deadline(
            sides_events["baseline"] + sides_events["candidate"],
            float(workload["phase_timeout_s"]),
        ),
        "light_oracle_all_ok": all(
            e["oracle_ok"] is True
            for side in SIDES
            for e in sides_events[side]
            if e["phase"] == "light_alone"
        ),
        "mixed_light_oracle_all_ok": all(
            e["oracle_ok"] is True
            for side in SIDES
            for e in sides_events[side]
            if e["phase"] == "mixed_light"
        ),
        "mixed_heavy_oracle_all_ok": all(
            e["oracle_ok"] is True
            for side in SIDES
            for e in sides_events[side]
            if e["phase"] == "mixed_heavy"
        ),
        "result_parity_ok": all(
            e["parity_ok"] is True
            for side in SIDES
            for e in sides_events[side]
        ),
        "actual_overlap_all_mixed_repeats": overlap_recomputed[
            "all_mixed_repeats_actual_overlap"
        ],
        "work_equivalence_ok": work_recomputed["comparison_allowed"],
        "reconciliation_ok": recon_recomputed["all_ok"],
        "redaction_self_check_ok": report["redaction"]["self_check_ok"] is True,
    }
    for key, value in expected.items():
        _v_req(
            controls[key] is bool(value) and bool(controls[key]) == bool(value),
            "report_consistency_violation",
            f"controls.{key} does not match recomputed value",
        )
    _v_req(
        isinstance(controls["wrong_pin_control_ok"], bool),
        "report_schema_invalid",
        "controls.wrong_pin_control_ok must be bool",
    )
    if fixture_kind == "public_synthetic_git_ab":
        fixture = report["fixture"]
        cross_expected = bool(
            fixture["wrong_pin_cross_generation_409"]
            and fixture["cross_generation_content_differs"]
            and artifact["reader_matches_source_artifact"]
            and artifact["artifact_identity_unchanged"]
            and artifact["reader_layout_independent"]
            and controls["wrong_pin_control_ok"]
        )
    else:
        cross_expected = bool(
            artifact["reader_matches_source_artifact"]
            and artifact["artifact_identity_unchanged"]
            and artifact["reader_layout_independent"]
            and controls["wrong_pin_control_ok"]
        )
    _v_req(
        isinstance(controls["cross_generation_isolation_ok"], bool)
        and controls["cross_generation_isolation_ok"] == cross_expected,
        "report_consistency_violation",
        "controls.cross_generation_isolation_ok does not match recomputed value",
    )


def validate_public_report(
    report: Any,
    *,
    require_passed: bool = False,
    expected_tool_sha256: str | None = None,
    expected_baseline_binary_sha256: str | None = None,
    expected_candidate_binary_sha256: str | None = None,
    raw_bytes: bytes | None = None,
) -> None:
    _v_req(isinstance(report, dict), "report_schema_invalid", "report must be a JSON object")
    _v_exact(report, REPORT_KEYS, "report")
    _v_forbidden_keys(report)
    _v_req(report["schema"] == SCHEMA, "report_schema_invalid", "schema mismatch")
    _v_req(report["schema_version"] == SCHEMA_VERSION, "report_schema_invalid", "schema_version mismatch")
    _v_req(report["tool"] == TOOL, "report_schema_invalid", "tool mismatch")
    _v_req(report["kind"] == KIND, "report_schema_invalid", "kind mismatch")
    fixture_kind = report["fixture_kind"]
    _v_req(fixture_kind in FIXTURE_KINDS, "report_schema_invalid", "fixture_kind invalid")
    _v_req(report["status"] in ("passed", "failed"), "report_schema_invalid", "status invalid")
    tool_sha = _v_hex64(report["tool_sha256"], "tool_sha256")
    if expected_tool_sha256 is not None:
        _v_hex64(expected_tool_sha256, "expected_tool_sha256")
        _v_req(
            tool_sha == expected_tool_sha256,
            "report_consistency_violation",
            "tool_sha256 differs from explicit expected digest",
        )
    else:
        _v_req(
            tool_sha == current_tool_sha256(),
            "report_consistency_violation",
            "tool_sha256 does not match current script digest",
        )
    _v_req(
        report["limitations"] == PUBLIC_LIMITATIONS,
        "report_consistency_violation",
        "limitations mismatch fixed text",
    )
    redaction = report["redaction"]
    _v_exact(redaction, REDACTION_KEYS, "redaction")
    _v_req(
        redaction["self_check_ok"] is True,
        "report_consistency_violation",
        "redaction self_check_ok must be true",
    )
    _v_int(redaction["private_markers_checked"], "redaction.private_markers_checked", minimum=1)

    _check_binary_identity(report["baseline"], "baseline", fixture_kind, expected_baseline_binary_sha256)
    _check_binary_identity(report["candidate"], "candidate", fixture_kind, expected_candidate_binary_sha256)
    _check_environment(report["environment"])
    workload = _check_workload(report["workload"], fixture_kind)
    repeats = workload["repeats"]
    _check_schedule_and_readers(report)
    _check_artifact_aggregate_preflight_fixture(report, fixture_kind, repeats)

    sides = report["sides"]
    _v_exact(sides, set(SIDES), "sides")
    sides_events: dict[str, list[dict[str, Any]]] = {}
    for side in SIDES:
        side_obj = sides[side]
        _v_exact(side_obj, SIDE_KEYS, f"sides.{side}")
        events = _check_side_events(side_obj["events"], side, workload, fixture_kind)
        sides_events[side] = events
        _check_side_summary(side_obj["summary"], events, side)
        _check_side_resources(side_obj["resources"], repeats, fixture_kind)
    all_ids = [
        e["request_id"] for side in SIDES for e in sides_events[side]
    ]
    _v_req(
        len(all_ids) == len(set(all_ids)),
        "report_consistency_violation",
        "request IDs must be unique across sides",
    )

    config = _minimal_config_from_workload(workload)
    overlap_recomputed = _build_overlap(sides_events, repeats)
    _v_exact(report["overlap"], OVERLAP_KEYS, "overlap")
    _v_req(
        _same_canonical(report["overlap"], overlap_recomputed),
        "report_consistency_violation",
        "overlap does not match strict recomputation from raw intervals",
    )
    recon_recomputed = _reconcile(sides, config)
    _v_exact(report["reconciliation"], RECON_KEYS, "reconciliation")
    _v_req(
        _same_canonical(report["reconciliation"], recon_recomputed),
        "report_consistency_violation",
        "reconciliation does not match recomputation from events/workload",
    )
    work_recomputed = _work_equivalence(
        sides_events["baseline"], sides_events["candidate"], config
    )
    _v_exact(report["work_equivalence"], WORK_EQ_KEYS, "work_equivalence")
    _v_req(
        _same_canonical(report["work_equivalence"], work_recomputed),
        "report_consistency_violation",
        "work_equivalence does not match recomputation",
    )
    comparison_recomputed = _build_comparison(
        sides_events["baseline"], sides_events["candidate"]
    )
    _v_exact(report["comparison"], COMPARISON_KEYS, "comparison")
    _v_req(
        _same_canonical(report["comparison"], comparison_recomputed),
        "report_consistency_violation",
        "comparison does not match recomputation from raw events",
    )
    _check_controls(
        report,
        workload,
        fixture_kind,
        overlap_recomputed,
        work_recomputed,
        recon_recomputed,
        sides_events,
    )
    verdict_recomputed = _build_verdict(
        controls=report["controls"],
        overlap=overlap_recomputed,
        work_equivalence=work_recomputed,
        reconciliation=recon_recomputed,
        comparison=comparison_recomputed,
        sides_events=sides_events,
        redaction_ok=redaction["self_check_ok"] is True,
    )
    _v_exact(report["verdict"], VERDICT_KEYS, "verdict")
    _v_req(
        _same_canonical(report["verdict"], verdict_recomputed),
        "report_consistency_violation",
        "verdict does not match recomputation",
    )
    expected_status = "passed" if verdict_recomputed["measurement_valid"] else "failed"
    _v_req(
        report["status"] == expected_status,
        "report_consistency_violation",
        "status does not match verdict.measurement_valid",
    )
    _v_req(
        report["status"] == "passed",
        "report_not_passed",
        "public report status is not passed",
    ) if require_passed else None

# ---------------------------------------------------------------------------
# Runtime helpers, synthetic and authorized A/B execution.
# ---------------------------------------------------------------------------


def _environment_public() -> dict[str, Any]:
    return {
        "os_family": platform.system(),
        "os_arch": platform.machine(),
        "python": platform.python_version(),
        "cpu_logical": max(1, int(os.cpu_count() or 1)),
    }


def _require_frozen_config(config: dict[str, Any]) -> None:
    for key, expected in AUTHORIZED_FROZEN_CFG.items():
        value = config.get(key)
        if key in ("phase_timeout_s", "http_timeout_s"):
            if not _is_number(value) or float(value) != float(expected):
                fail("config_invalid", "private workload config does not match frozen #164 timeout values")
        elif not _is_int(value) or value != expected:
            fail("config_invalid", "private workload config does not match frozen #164 concurrency/round/cap values")


def _require_light_opcode_counts(config: dict[str, Any], expected: dict[str, int]) -> None:
    counts: dict[str, int] = {}
    for query in config.get("light_queries", []):
        if isinstance(query, dict):
            opcode = query.get("opcode")
            if isinstance(opcode, str):
                counts[opcode] = counts.get(opcode, 0) + 1
    if counts != expected:
        fail("config_invalid", "frozen workload light opcode counts mismatch fixed #254 contract")


def _bind_binary_provenance(
    path_text: str,
    side: str,
    expected_commit: str,
    identity: dict[str, Any],
) -> dict[str, Any]:
    data = B177._load_provenance_json(path_text, side)
    if data.get("binary_sha256") != identity["sha256"]:
        fail("build_provenance_invalid", f"{side} provenance does not bind actual binary sha256")
    try:
        return B177._validate_provenance_for_sha(
            data, side, expected_commit, identity["sha256"]
        )
    except BenchError:
        raise
    except Exception:
        fail("build_provenance_invalid", f"{side} provenance validation failed")
        raise AssertionError("unreachable")


def _assemble_report(
    *,
    fixture_kind: str,
    tool_sha256: str,
    baseline_identity: dict[str, Any],
    candidate_identity: dict[str, Any],
    config: dict[str, Any],
    readers: list[dict[str, Any]],
    artifact: dict[str, Any],
    aggregate: dict[str, Any],
    preflight: dict[str, Any],
    fixture: dict[str, Any] | None,
    controls: dict[str, Any],
    events_by_side: dict[str, list[dict[str, Any]]],
    resources_by_side: dict[str, dict[str, Any]],
) -> dict[str, Any]:
    return {
        "schema": SCHEMA,
        "schema_version": SCHEMA_VERSION,
        "tool": TOOL,
        "tool_sha256": tool_sha256,
        "kind": KIND,
        "fixture_kind": fixture_kind,
        "status": "failed",
        "baseline": baseline_identity,
        "candidate": candidate_identity,
        "environment": _environment_public(),
        "workload": _workload_public(config, fixture_kind),
        "schedule": _schedule_public(),
        "readers": readers,
        "artifact": artifact,
        "snapshot_aggregate": aggregate,
        "resource_preflight": preflight,
        "fixture": fixture,
        "controls": controls,
        "sides": {
            side: {
                "events": events_by_side[side],
                "summary": {},
                "resources": resources_by_side[side],
            }
            for side in SIDES
        },
        "overlap": {},
        "reconciliation": {},
        "comparison": {},
        "work_equivalence": {},
        "verdict": {},
        "redaction": {"self_check_ok": False, "private_markers_checked": 1},
        "limitations": list(PUBLIC_LIMITATIONS),
    }


def _redaction_check(report: dict[str, Any], forbidden: set[str]) -> dict[str, Any]:
    try:
        result = B164.redaction_self_check(report, forbidden)
    except BenchError as exc:
        fail("redaction_self_check_failed", exc.message)
    return {
        "self_check_ok": True,
        "private_markers_checked": max(
            1, int(result.get("private_markers_checked", len(forbidden)))
        ),
    }


def _finalize_public_report(
    report: dict[str, Any],
    *,
    config: dict[str, Any],
    forbidden: set[str],
    out_path: Path,
    private_path: Path | None,
    private_evidence: dict[str, Any],
    expected_baseline_sha256: str | None,
    expected_candidate_sha256: str | None,
) -> None:
    redaction = _redaction_check(report, forbidden)
    report["redaction"] = redaction
    report["controls"]["redaction_self_check_ok"] = True
    _refresh_report_derivations(report, config)
    validate_public_report(
        report,
        require_passed=True,
        expected_tool_sha256=None,
        expected_baseline_binary_sha256=expected_baseline_sha256,
        expected_candidate_binary_sha256=expected_candidate_sha256,
    )
    B177.write_json_new(out_path, report)
    if private_path is not None:
        B177.write_json_new(private_path, private_evidence, private=True)


def _run_index_fixture(binary: Path, repo: Path, index_dir: Path) -> None:
    try:
        result = subprocess.run(
            [str(binary), "index", str(repo), "-o", str(index_dir)],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=120,
            check=False,
        )
    except subprocess.TimeoutExpired:
        fail("fixture_index_failed", "synthetic fixture indexing timed out")
    except OSError:
        fail("fixture_index_failed", "synthetic fixture indexing failed to start")
    if result.returncode != 0:
        fail("fixture_index_failed", "synthetic fixture indexing failed")


def _synthetic_stats_callback(pin: str):
    def check(
        side: str,
        payload: Any,
        build_info: dict[str, Any],
        reader_id: str,
    ) -> dict[str, Any]:
        if not isinstance(payload, dict):
            fail("stats_identity_mismatch", f"{side} stats payload is not an object")
        if payload.get("snapshot_id") != pin:
            fail("stats_identity_mismatch", f"{side} stats snapshot_id differs from fixed pin")
        build = payload.get("build")
        if not isinstance(build, dict):
            fail("stats_identity_mismatch", f"{side} stats build identity missing")
        if (
            build.get("commit") != build_info.get("code_commit")
            or build.get("version") != build_info.get("version")
            or build.get("index_format") != AUTHORIZED_INDEX_FORMAT
            or build.get("dirty") != "false"
        ):
            fail("stats_identity_mismatch", f"{side} stats build identity differs from binary identity")
        files = payload.get("files", payload.get("indexed_files"))
        symbols = payload.get("symbols")
        refs = payload.get("refs")
        if not all(_is_int(v) and v >= 0 for v in (files, symbols, refs)):
            fail("artifact_aggregate_mismatch", f"{side} stats scale counts missing")
        return {
            "files": int(files),
            "symbols": int(symbols),
            "refs": int(refs),
            "mounts": 1,
        }

    return check


def _run_synthetic(args: argparse.Namespace, tool_sha: str) -> tuple[dict[str, Any], dict[str, Any]]:
    repo_root = B177._repo_root_if_present()
    base_protected = [repo_root] if repo_root is not None else []
    out_path = B177.output_guard(args.out, base_protected)
    private_path = B177.output_guard(args.private_out, base_protected) if args.private_out else None
    if private_path is not None and private_path.resolve() == out_path.resolve():
        fail("output_exists", "public and private output paths must differ")

    baseline_src = B177.read_xref_identity(
        B177._default_xref_binary(args, "baseline"),
        "baseline",
        "public_synthetic_git_ab",
        args.expect_baseline_sha256,
        None,
    )
    candidate_src = B177.read_xref_identity(
        B177._default_xref_binary(args, "candidate"),
        "candidate",
        "public_synthetic_git_ab",
        args.expect_candidate_sha256,
        None,
    )
    baseline_identity = _public_identity(baseline_src, False)
    candidate_identity = _public_identity(candidate_src, False)
    if not (
        _binary_identity_ok(baseline_identity, "baseline", "public_synthetic_git_ab")
        and _binary_identity_ok(candidate_identity, "candidate", "public_synthetic_git_ab")
    ):
        fail("binary_identity_mismatch", "synthetic binary identity invalid")

    work = B177._create_temp_work_dir("openxref-254-synth-", base_protected)
    B177._reject_path_inside_roots(out_path, [work], "public output")
    B177._reject_path_inside_roots(private_path, [work], "private evidence")
    index_binary = Path(baseline_src["path"])
    try:
        repo = work / "repo"
        repo.mkdir(parents=True, exist_ok=False)
        B164.git_cmd(repo, "init", "-q")
        B164.git_cmd(repo, "config", "user.email", "mixed-ab-254@example.invalid")
        B164.git_cmd(repo, "config", "user.name", "Mixed AB 254 Fixture")
        B164.git_cmd(repo, "config", "core.autocrlf", "false")
        B164.write_synthetic_fixture(repo)
        src_dir = repo / "src"
        files_a = sum(1 for p in src_dir.rglob("*") if p.is_file())
        bytes_a = sum(int(p.stat().st_size) for p in src_dir.rglob("*") if p.is_file())
        B164.git_cmd(repo, "add", "-A")
        B164.git_cmd(repo, "commit", "-q", "-m", "fixture generation A")
        index_a = work / "index-a"
        _run_index_fixture(index_binary, repo, index_a)
        try:
            pin_a = (index_a / "CURRENT").read_text(encoding="utf-8").strip()
        except OSError:
            fail("fixture_failed", "synthetic fixture CURRENT missing")
        if not pin_a:
            fail("fixture_failed", "synthetic fixture CURRENT is empty")

        setup_proc = None
        try:
            setup_proc, port_a, _health = B169._start_server_private(
                str(index_binary),
                index_a,
                repo,
                pin_a,
                timeout=30,
                log_path=work / "serve-setup-a.log",
            )
            config = B164.build_synthetic_config(port_a, pin_a, repo, timeout=30.0)
            q0 = config["light_queries"][0]
            p0 = copy.deepcopy(q0["params"])
            p0["snapshot_id"] = pin_a
            res_a = B164.http_json_request(port_a, q0["endpoint"], p0, timeout=30.0)
            if res_a["status"] != 200 or not isinstance(res_a["payload"], (dict, list)):
                fail("fixture_failed", "synthetic generation A probe query failed")
            digest_a = B164.canonical_digest(res_a["payload"])
        finally:
            B164.stop_server(setup_proc)

        try:
            B164.validate_config(config, "public_synthetic_git_ab")
        except BenchError as exc:
            fail("config_invalid", exc.message)
        _require_frozen_config(config)
        _require_light_opcode_counts(config, SYNTHETIC_LIGHT_OPCODE_COUNTS)
        if config.get("pin") != pin_a:
            fail("config_invalid", "synthetic config pin does not match fixture generation A")
        if not isinstance(config.get("wrong_pin"), str) or config["wrong_pin"] in ("", pin_a):
            fail("config_invalid", "synthetic wrong_pin must be nonempty and differ from fixture pin")

        preflight = B164.resource_preflight(index_a, config)
        if preflight.get("ok") is not True:
            fail("resource_blocker", "insufficient disk or memory for synthetic mixed A/B fixture")

        reader_base = work / "reader-baseline"
        reader_cand = work / "reader-candidate"
        shutil.copytree(index_a, reader_base)
        shutil.copytree(index_a, reader_cand)
        reader_layout = B169._validate_reader_layout(
            index_a, {"baseline": reader_base, "candidate": reader_cand}
        )
        source_before = B169._validate_artifact_before(
            index_a, {"baseline": reader_base, "candidate": reader_cand}
        )
        immutable_before = {
            name: B177._fingerprint_digest(B177.immutable_tree_fingerprint(path))
            for name, path in (
                ("source", index_a),
                ("baseline", reader_base),
                ("candidate", reader_cand),
            )
        }
        if (
            immutable_before["baseline"] != immutable_before["source"]
            or immutable_before["candidate"] != immutable_before["source"]
        ):
            fail("reader_artifact_mismatch", "synthetic reader copies do not match generation A artifact")

        file0 = repo / "src" / "file_0000.c"
        data0 = file0.read_bytes()
        if b"return x + 1;" not in data0:
            fail("fixture_failed", "synthetic generation A marker missing")
        file0.write_bytes(data0.replace(b"return x + 1;", b"return x + 99;", 1))
        (repo / "src" / "gen_b_only.c").write_bytes(
            b"int gen_b_only(int x) { return x + 254; }\n"
        )
        B164.git_cmd(repo, "add", "-A")
        B164.git_cmd(repo, "commit", "-q", "-m", "fixture generation B")
        index_b = work / "index-b"
        _run_index_fixture(index_binary, repo, index_b)
        try:
            pin_b = (index_b / "CURRENT").read_text(encoding="utf-8").strip()
        except OSError:
            fail("fixture_failed", "synthetic generation B CURRENT missing")
        if not pin_b or pin_b == pin_a:
            fail("fixture_pin_collision", "synthetic A/B generation pins must differ")

        cross_proc = None
        try:
            cross_proc, port_b, _health_b = B169._start_server_private(
                str(index_binary),
                index_b,
                repo,
                pin_b,
                timeout=30,
                log_path=work / "serve-setup-b.log",
            )
            pb = copy.deepcopy(q0["params"])
            pb["snapshot_id"] = pin_b
            res_b = B164.http_json_request(port_b, q0["endpoint"], pb, timeout=30.0)
            pw = copy.deepcopy(q0["params"])
            pw["snapshot_id"] = pin_a
            res_wrong = B164.http_json_request(port_b, q0["endpoint"], pw, timeout=30.0)
            wrong_code = (
                res_wrong["payload"].get("code")
                if isinstance(res_wrong["payload"], dict)
                else None
            )
            wrong_pin_cross_409 = (
                res_wrong["status"] == 409 and wrong_code == "snapshot_mismatch"
            )
            digest_b = (
                B164.canonical_digest(res_b["payload"])
                if res_b["status"] == 200
                and isinstance(res_b["payload"], (dict, list))
                else None
            )
            content_differs = digest_b is not None and digest_b != digest_a
            if not (wrong_pin_cross_409 and content_differs):
                fail("fixture_cross_generation_failed", "synthetic cross-generation isolation check failed")
        finally:
            B164.stop_server(cross_proc)

        binaries = {
            "baseline": Path(baseline_src["path"]),
            "candidate": Path(candidate_src["path"]),
        }
        build_infos = {
            side: {
                "code_commit": src["build_info"]["commit"],
                "version": src["build_info"]["version"],
            }
            for side, src in (("baseline", baseline_src), ("candidate", candidate_src))
        }
        measured = _measure_ab_schedule(
            fixture_kind="public_synthetic_git_ab",
            config=config,
            pin=pin_a,
            binaries=binaries,
            indexes={"baseline": reader_base, "candidate": reader_cand},
            root=repo,
            work_dir=work,
            build_infos=build_infos,
            stats_identity_check=_synthetic_stats_callback(pin_a),
        )

        after = B169._validate_artifact_before(
            index_a, {"baseline": reader_base, "candidate": reader_cand}
        )
        immutable_after = {
            name: B177._fingerprint_digest(B177.immutable_tree_fingerprint(path))
            for name, path in (
                ("source", index_a),
                ("baseline", reader_base),
                ("candidate", reader_cand),
            )
        }
        artifact_unchanged = (
            _same_canonical(source_before["source"], after["source"])
            and all(
                _same_canonical(
                    source_before["copies"][side], after["copies"][side]
                )
                for side in SIDES
            )
            and immutable_before == immutable_after
        )
        if not artifact_unchanged:
            fail("artifact_identity_changed", "synthetic fixture artifact identity changed during measurement")

        artifact = {
            "reused_existing_immutable_artifact": False,
            "index_rebuilt": True,
            "capture_performed": False,
            "read_only_reader_started": True,
            "reader_layout_independent": True,
            "reader_matches_source_artifact": True,
            "artifact_identity_unchanged": True,
            "synthetic_fixture_only": True,
        }
        fixture_public = {
            "synthetic_public": True,
            "git_generations": 2,
            "generations_distinct": pin_a != pin_b,
            "a_pin_alias": "pin-a",
            "b_pin_alias": "pin-b",
            "wrong_pin_cross_generation_409": bool(wrong_pin_cross_409),
            "cross_generation_content_differs": bool(content_differs),
            "files": int(files_a),
            "bytes": int(bytes_a),
        }
        wrong_pin_ok = (
            len(measured["wrong_pin_results"]) == len(SIDE_ORDERS) * len(SIDES)
            and all(
                item.get("wrong_pin_control_ok") is True
                for item in measured["wrong_pin_results"]
            )
        )
        if not wrong_pin_ok:
            fail("wrong_pin_control_failed", "synthetic wrong-pin control failed for a reader")
        controls = {key: False for key in CONTROLS_KEYS}
        controls.update(
            {
                "binary_identity_ok": True,
                "artifact_identity_unchanged": True,
                "reader_matches_source_artifact": True,
                "reader_layout_independent": True,
                "wrong_pin_control_ok": True,
                "cross_generation_isolation_ok": bool(
                    wrong_pin_cross_409
                    and content_differs
                    and wrong_pin_ok
                    and artifact_unchanged
                    and reader_layout.get("reader_copies_independent") is True
                ),
            }
        )
        resources_public = {
            side: _aggregate_resources(
                measured["resources"][side], int(config["repeats"])
            )
            for side in SIDES
        }
        report = _assemble_report(
            fixture_kind="public_synthetic_git_ab",
            tool_sha256=tool_sha,
            baseline_identity=baseline_identity,
            candidate_identity=candidate_identity,
            config=config,
            readers=measured["readers"],
            artifact=artifact,
            aggregate=measured["aggregate"],
            preflight=preflight,
            fixture=fixture_public,
            controls=controls,
            events_by_side=measured["events"],
            resources_by_side=resources_public,
        )
        extras = [
            pin_a,
            pin_b,
            str(repo),
            str(index_a),
            str(index_b),
            str(reader_base),
            str(reader_cand),
            str(work),
            str(Path(baseline_src["path"])),
            str(Path(candidate_src["path"])),
        ]
        forbidden = B164.collect_forbidden_strings(config, extras)
        private_evidence = {
            "schema": PRIVATE_SCHEMA,
            "fixture_kind": "public_synthetic_git_ab",
            "tool": TOOL,
            "tool_sha256": tool_sha,
            "pin": pin_a,
            "pin_a": pin_a,
            "pin_b": pin_b,
            "wrong_pin": config.get("wrong_pin"),
            "config": config,
            "binary_identities": {
                "baseline": {
                    "path": str(Path(baseline_src["path"])),
                    "sha256": baseline_src["sha256"],
                    "build_info": baseline_src["build_info"],
                },
                "candidate": {
                    "path": str(Path(candidate_src["path"])),
                    "sha256": candidate_src["sha256"],
                    "build_info": candidate_src["build_info"],
                },
            },
            "fixture": fixture_public,
            "reader_layout": reader_layout,
            "artifact_fingerprint_digests": {
                "source_before": B164.canonical_digest(source_before["source"]),
                "source_after": B164.canonical_digest(after["source"]),
                "immutable_before": immutable_before,
                "immutable_after": immutable_after,
            },
            "wrong_pin_controls": measured["wrong_pin_results"],
            "resources_private": measured["resources"],
            "events": measured["events"],
        }
        _finalize_public_report(
            report,
            config=config,
            forbidden=forbidden,
            out_path=out_path,
            private_path=private_path,
            private_evidence=private_evidence,
            expected_baseline_sha256=args.expect_baseline_sha256,
            expected_candidate_sha256=args.expect_candidate_sha256,
        )
        return report, private_evidence
    finally:
        shutil.rmtree(work, ignore_errors=True)


def _run_authorized(args: argparse.Namespace, tool_sha: str) -> tuple[dict[str, Any], dict[str, Any]]:
    required = (
        "baseline_binary",
        "candidate_binary",
        "baseline_provenance",
        "candidate_provenance",
        "baseline_index",
        "candidate_index",
        "identity_index",
        "root",
        "snapshot",
        "config",
        "out",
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
    try:
        B164.validate_config(config, "authorized_existing_fixed_snapshot")
    except BenchError as exc:
        fail("config_invalid", exc.message)
    _require_frozen_config(config)
    _require_light_opcode_counts(config, AUTHORIZED_LIGHT_OPCODE_COUNTS)
    if config.get("pin") != snapshot:
        fail("pin_mismatch", "private config pin does not match explicit --snapshot")
    if not isinstance(config.get("wrong_pin"), str) or config["wrong_pin"] in ("", snapshot):
        fail("config_invalid", "private config wrong_pin must be nonempty and differ from fixed pin")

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

    repo_root = B177._repo_root_if_present()
    protected_roots = [source, base_copy, cand_copy, root]
    if repo_root is not None:
        protected_roots.append(repo_root)
    out_path = B177.output_guard(args.out, protected_roots)
    private_path = B177.output_guard(args.private_out, protected_roots) if args.private_out else None
    if private_path is not None and private_path.resolve() == out_path.resolve():
        fail("output_exists", "public and private output paths must differ")
    work_dir, created_work = B177.ensure_private_work_dir(args.work_dir, protected_roots)
    B177._reject_path_inside_roots(out_path, [work_dir], "public output")
    B177._reject_path_inside_roots(private_path, [work_dir], "private evidence")

    try:
        baseline_src = B177.read_xref_identity(
            args.baseline_binary,
            "baseline",
            "authorized_existing_fixed_snapshot",
            args.expect_baseline_sha256,
            BASELINE_COMMIT,
        )
        candidate_src = B177.read_xref_identity(
            args.candidate_binary,
            "candidate",
            "authorized_existing_fixed_snapshot",
            args.expect_candidate_sha256,
            CANDIDATE_COMMIT,
        )
        if baseline_src["sha256"] != BASELINE_BINARY_SHA256:
            fail("binary_identity_mismatch", "baseline binary sha256 differs from fixed #254 baseline build")
        if candidate_src["sha256"] != CANDIDATE_BINARY_SHA256:
            fail("binary_identity_mismatch", "candidate binary sha256 differs from fixed #254 candidate build")
        baseline_prov = _bind_binary_provenance(
            args.baseline_provenance,
            "baseline",
            BASELINE_COMMIT,
            baseline_src,
        )
        candidate_prov = _bind_binary_provenance(
            args.candidate_provenance,
            "candidate",
            CANDIDATE_COMMIT,
            candidate_src,
        )
        baseline_identity = _public_identity(baseline_src, True)
        candidate_identity = _public_identity(candidate_src, True)
        if not (
            _binary_identity_ok(baseline_identity, "baseline", "authorized_existing_fixed_snapshot")
            and _binary_identity_ok(candidate_identity, "candidate", "authorized_existing_fixed_snapshot")
        ):
            fail("binary_identity_mismatch", "authorized binary identity invalid")

        for name, path in (
            ("identity", source),
            ("baseline", base_copy),
            ("candidate", cand_copy),
        ):
            try:
                current = (path / "CURRENT").read_text(encoding="utf-8").strip()
            except OSError:
                fail("artifact_invalid", f"{name} CURRENT missing")
            if current != snapshot:
                fail("artifact_pin_mismatch", f"{name} CURRENT differs from explicit fixed pin")

        reader_layout = B169._validate_reader_layout(
            source, {"baseline": base_copy, "candidate": cand_copy}
        )
        manifest_identity = B169._manifest_identity(source, snapshot)
        if manifest_identity.get("mounts") != len(config["mount_aliases"]):
            fail(
                "artifact_aggregate_mismatch",
                "identity manifest mount count differs from frozen workload mount aliases",
            )
        if {
            k: manifest_identity.get(k) for k in ("files", "symbols", "refs")
        } != AUTHORIZED_SNAPSHOT_FIXED_SCALE or manifest_identity.get("mounts") != int(
            AUTHORIZED_SNAPSHOT_AGGREGATE["mounts"]
        ):
            fail(
                "artifact_aggregate_mismatch",
                "identity manifest scale/mounts differ from fixed public aggregate",
            )
        preflight = B164.resource_preflight(base_copy, config)
        if preflight.get("ok") is not True:
            fail("resource_blocker", "insufficient disk or memory for authorized mixed A/B benchmark")

        source_before = B169._validate_artifact_before(
            source, {"baseline": base_copy, "candidate": cand_copy}
        )
        immutable_before = {
            name: B177._fingerprint_digest(B177.immutable_tree_fingerprint(path))
            for name, path in (
                ("source", source),
                ("baseline", base_copy),
                ("candidate", cand_copy),
            )
        }
        if (
            immutable_before["baseline"] != immutable_before["source"]
            or immutable_before["candidate"] != immutable_before["source"]
        ):
            fail("reader_artifact_mismatch", "authorized reader copies differ from source artifact")

        def stats_check(side: str, payload: Any, build_info: dict[str, Any], reader_id: str) -> dict[str, Any]:
            return B169._stats_identity_aggregate(
                payload,
                snapshot,
                build_info,
                side,
                manifest_identity,
            )

        measured = _measure_ab_schedule(
            fixture_kind="authorized_existing_fixed_snapshot",
            config=config,
            pin=snapshot,
            binaries={
                "baseline": Path(baseline_src["path"]),
                "candidate": Path(candidate_src["path"]),
            },
            indexes={"baseline": base_copy, "candidate": cand_copy},
            root=root,
            work_dir=work_dir,
            build_infos={
                "baseline": {
                    "code_commit": baseline_src["build_info"]["commit"],
                    "version": baseline_src["build_info"]["version"],
                },
                "candidate": {
                    "code_commit": candidate_src["build_info"]["commit"],
                    "version": candidate_src["build_info"]["version"],
                },
            },
            stats_identity_check=stats_check,
        )

        after = B169._validate_artifact_before(
            source, {"baseline": base_copy, "candidate": cand_copy}
        )
        immutable_after = {
            name: B177._fingerprint_digest(B177.immutable_tree_fingerprint(path))
            for name, path in (
                ("source", source),
                ("baseline", base_copy),
                ("candidate", cand_copy),
            )
        }
        artifact_unchanged = (
            _same_canonical(source_before["source"], after["source"])
            and all(
                _same_canonical(
                    source_before["copies"][side], after["copies"][side]
                )
                for side in SIDES
            )
            and immutable_before == immutable_after
        )
        if not artifact_unchanged:
            fail("artifact_identity_changed", "authorized artifact identity changed during measurement")
        aggregate = measured["aggregate"]
        if aggregate != AUTHORIZED_SNAPSHOT_AGGREGATE:
            fail("artifact_aggregate_mismatch", "reader stats aggregate differs from fixed #146/#164 identity")

        artifact = {
            "reused_existing_immutable_artifact": True,
            "index_rebuilt": False,
            "capture_performed": False,
            "read_only_reader_started": True,
            "reader_layout_independent": True,
            "reader_matches_source_artifact": True,
            "artifact_identity_unchanged": True,
            "synthetic_fixture_only": False,
        }
        wrong_pin_ok = (
            len(measured["wrong_pin_results"]) == len(SIDE_ORDERS) * len(SIDES)
            and all(
                item.get("wrong_pin_control_ok") is True
                for item in measured["wrong_pin_results"]
            )
        )
        if not wrong_pin_ok:
            fail("wrong_pin_control_failed", "authorized wrong-pin control failed for a reader")
        controls = {key: False for key in CONTROLS_KEYS}
        controls.update(
            {
                "binary_identity_ok": True,
                "artifact_identity_unchanged": True,
                "reader_matches_source_artifact": True,
                "reader_layout_independent": True,
                "wrong_pin_control_ok": True,
                "cross_generation_isolation_ok": bool(
                    wrong_pin_ok
                    and artifact_unchanged
                    and reader_layout.get("reader_copies_independent") is True
                ),
            }
        )
        resources_public = {
            side: _aggregate_resources(
                measured["resources"][side], int(config["repeats"])
            )
            for side in SIDES
        }
        report = _assemble_report(
            fixture_kind="authorized_existing_fixed_snapshot",
            tool_sha256=tool_sha,
            baseline_identity=baseline_identity,
            candidate_identity=candidate_identity,
            config=config,
            readers=measured["readers"],
            artifact=artifact,
            aggregate=aggregate,
            preflight=preflight,
            fixture=None,
            controls=controls,
            events_by_side=measured["events"],
            resources_by_side=resources_public,
        )
        extras = [
            snapshot,
            str(source),
            str(base_copy),
            str(cand_copy),
            str(root),
            str(Path(baseline_src["path"])),
            str(Path(candidate_src["path"])),
            str(config_path),
            str(Path(args.baseline_provenance)),
            str(Path(args.candidate_provenance)),
            str(work_dir),
        ]
        forbidden = B164.collect_forbidden_strings(config, extras)
        private_evidence = {
            "schema": PRIVATE_SCHEMA,
            "fixture_kind": "authorized_existing_fixed_snapshot",
            "tool": TOOL,
            "tool_sha256": tool_sha,
            "pin": snapshot,
            "wrong_pin": config.get("wrong_pin"),
            "config": config,
            "binary_identities": {
                "baseline": {
                    "path": str(Path(baseline_src["path"])),
                    "sha256": baseline_src["sha256"],
                    "build_info": baseline_src["build_info"],
                    "static_elf": baseline_src["static_elf"],
                    "musl_release": baseline_src["musl_release"],
                    "provenance": baseline_prov,
                },
                "candidate": {
                    "path": str(Path(candidate_src["path"])),
                    "sha256": candidate_src["sha256"],
                    "build_info": candidate_src["build_info"],
                    "static_elf": candidate_src["static_elf"],
                    "musl_release": candidate_src["musl_release"],
                    "provenance": candidate_prov,
                },
            },
            "manifest_identity": manifest_identity,
            "reader_layout": reader_layout,
            "source_copies_fingerprint_digests": {
                "source": B164.canonical_digest(source_before["source"]),
                "baseline": B164.canonical_digest(source_before["copies"]["baseline"]),
                "candidate": B164.canonical_digest(source_before["copies"]["candidate"]),
                "source_after": B164.canonical_digest(after["source"]),
                "baseline_after": B164.canonical_digest(after["copies"]["baseline"]),
                "candidate_after": B164.canonical_digest(after["copies"]["candidate"]),
                "immutable_before": immutable_before,
                "immutable_after": immutable_after,
            },
            "wrong_pin_controls": measured["wrong_pin_results"],
            "resources_private": measured["resources"],
            "events": measured["events"],
        }
        _finalize_public_report(
            report,
            config=config,
            forbidden=forbidden,
            out_path=out_path,
            private_path=private_path,
            private_evidence=private_evidence,
            expected_baseline_sha256=BASELINE_BINARY_SHA256,
            expected_candidate_sha256=CANDIDATE_BINARY_SHA256,
        )
        return report, private_evidence
    finally:
        if created_work:
            shutil.rmtree(work_dir, ignore_errors=True)


# ---------------------------------------------------------------------------
# CLI.
# ---------------------------------------------------------------------------


class JsonArgumentParser(argparse.ArgumentParser):
    def error(self, message: str) -> None:  # noqa: D401
        raise BenchError("bad_arguments", "invalid command line arguments")


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = JsonArgumentParser(description=__doc__)
    parser.add_argument("--fixture", choices=("synthetic", "authorized"), default="synthetic")
    parser.add_argument("--binary", default="")
    parser.add_argument("--baseline-binary", default="")
    parser.add_argument("--candidate-binary", default="")
    parser.add_argument("--baseline-provenance", default="")
    parser.add_argument("--candidate-provenance", default="")
    parser.add_argument("--baseline-index", default="")
    parser.add_argument("--candidate-index", default="")
    parser.add_argument("--identity-index", default="")
    parser.add_argument("--root", default="")
    parser.add_argument("--snapshot", default="")
    parser.add_argument("--config", default="")
    parser.add_argument("--work-dir", default="")
    parser.add_argument("--out", default="")
    parser.add_argument("--private-out", default="")
    parser.add_argument("--expect-baseline-sha256", default=None)
    parser.add_argument("--expect-candidate-sha256", default=None)
    parser.add_argument("--expect-tool-sha256", default=None)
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
    "build_provenance_missing",
    "build_provenance_invalid",
    "config_invalid",
    "pin_mismatch",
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
    "wrong_pin_control_failed",
    "fixture_failed",
    "fixture_index_failed",
    "fixture_pin_collision",
    "fixture_cross_generation_failed",
    "artifact_identity_changed",
    "redaction_self_check_failed",
    "report_schema_invalid",
    "report_allowlist_violation",
    "report_consistency_violation",
}


def run_benchmark(args: argparse.Namespace) -> tuple[dict[str, Any], dict[str, Any]]:
    tool_sha = current_tool_sha256()
    if args.fixture == "synthetic":
        return _run_synthetic(args, tool_sha)
    return _run_authorized(args, tool_sha)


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
                expected_tool_sha256=args.expect_tool_sha256,
                expected_baseline_binary_sha256=args.expect_baseline_sha256,
                expected_candidate_binary_sha256=args.expect_candidate_sha256,
                raw_bytes=raw_bytes,
            )
            payload = {
                "ok": True,
                "schema": report["schema"],
                "fixture_kind": report["fixture_kind"],
                "status": report["status"],
                "events": sum(
                    len(report["sides"][side]["events"]) for side in SIDES
                ),
                "tool_sha256": report["tool_sha256"],
                "baseline_commit": report["baseline"]["code_commit"],
                "candidate_commit": report["candidate"]["code_commit"],
                "conclusion": report["verdict"]["conclusion"],
            }
            sys.stdout.write(json.dumps(payload, ensure_ascii=True, indent=2) + "\n")
            sys.stdout.flush()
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

