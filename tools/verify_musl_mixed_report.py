#!/usr/bin/env python3
"""Fail-closed verifier for the redacted public mixed-light/heavy workload report.

Validates the strict public allowlist (no unknown or sensitive fields),
recomputes every latency/count/byte/outcome aggregate and actual light/heavy
overlap from per-request public events, enforces classification invariants
(partial/busy/error never counted as success), checks warmup/repeat/overlap/
oracle/control/artifact/redaction booleans, and rejects swapped light/heavy
accounting, fake overlap claims or mutated summary/verdict fields.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import re
import sys
from pathlib import Path
from typing import Any

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
SCHEMA = "openxref-musl-mixed-read-workload-v1"
VERIFY_SCHEMA = "openxref-musl-mixed-read-workload-verification-v1"
LIGHT_OPS = {
    "file_window",
    "search_unique",
    "search_no_hit",
    "xref_point",
    "file_symbols",
    "refs_page",
}
HEAVY_OPS = {"heavy_search"}
AUTHORIZED_CODE_COMMIT = "2c658d05d2aef609acf6c93ad8f0c3abb22d72b3"
AUTHORIZED_VERSION = "0.1.0"
AUTHORIZED_INDEX_FORMAT = 22
AUTHORIZED_BINARY_SHA256 = "4ed2ba82fab62abbfe10022d1e705a542800af1ed73f4bd81fb4352e4bd63239"
AUTHORIZED_SNAPSHOT_AGGREGATE = {
    "files": 103033,
    "symbols": 2866954,
    "refs": 19139032,
    "mounts": 3,
}
FIXED_PUBLIC_LABELS = {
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
PUBLIC_LIMITATIONS = [
    "Fixed read-only snapshot workload only; not a full Android tree or full-tree index/build validation.",
    "Measurements are local loopback warm diagnostic observations, not a production SLO or cross-host performance claim.",
    "Light/heavy overlap is computed from per-request start/end timestamps; partial/busy/error are counted separately and never treated as success.",
    "Public report contains only public code SHA, aggregate counts, anonymous opcodes/query classes, opaque aliases, timings, byte counts, resources, typed statuses and identity booleans; private paths/revisions/source/query text/URLs/IPs/config/raw errors are excluded.",
    "No indexing/re-capture is performed in authorized artifact mode; the existing immutable artifact is reused read-only and checked before/after.",
]
PUBLIC_TERMINATION_CONDITIONS = [
    "fixed light request count per block",
    "heavy workers stop when light block completes or bounded per-worker request cap is reached or phase timeout expires",
    "no unbounded retries, ramping or extra work",
]
ALLOWED_TRUTH_SOURCES = {
    "file_window",
    "search_unique",
    "search_no_hit",
    "response_sha256",
    "refs_nonempty",
    "heavy_search_partial",
    "file_symbols_semantic",
}
BOUNDS = {
    "light_queries_min": 6,
    "light_queries_max": 12,
    "repeats_min": 3,
    "repeats_max": 5,
    "warmup_min": 1,
    "warmup_max": 3,
    "concurrency_max": 8,
    "total_concurrency_max": 12,
    "rounds_max": 8,
    "heavy_max_requests_max": 16,
    "phase_timeout_min": 0.01,
    "phase_timeout_max": 60.0,
    "http_timeout_min": 0.01,
    "http_timeout_max": 60.0,
}
PHASE_CLEANUP_GRACE_S = 0.20
PHASE_DEADLINE_TIMING_TOLERANCE_S = 0.30
OUTCOME_VALUES = {"success", "partial", "busy", "error"}
ERROR_CLASSES = {
    "none",
    "transport",
    "timeout",
    "invalid_json",
    "busy",
    "http_error",
}
EVENT_KEYS_COMMON = {
    "opcode",
    "workload_class",
    "phase",
    "repeat",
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
}
EVENT_KEYS_HEAVY_EXTRA = {"work_fields_present", "candidate_files", "scanned_files"}


class VerifyError(Exception):
    def __init__(self, code: str, message: str, details: Any = None):
        super().__init__(message)
        self.code = code
        self.message = message
        self.details = details


def fail(code: str, message: str, details: Any = None) -> None:
    raise VerifyError(code, message, details)


def require(cond: Any, code: str, message: str, details: Any = None) -> None:
    if not cond:
        fail(code, message, details)


def require_dict(value: Any, code: str, label: str) -> dict[str, Any]:
    require(isinstance(value, dict), code, f"{label} must be an object")
    return value


def require_list(value: Any, code: str, label: str) -> list[Any]:
    require(isinstance(value, list), code, f"{label} must be an array")
    return value


def require_exact_keys(obj: dict[str, Any], keys: set[str], code: str, label: str) -> None:
    actual = set(obj.keys())
    extra = actual - keys
    require(
        actual == keys,
        "sensitive_field_or_schema_error" if extra else code,
        f"{label} fields must be exactly {sorted(keys)}",
        {"missing": sorted(keys - actual), "extra": sorted(extra)},
    )


def require_int(value: Any, code: str, label: str, minimum: int = 0) -> int:
    require(
        isinstance(value, int) and not isinstance(value, bool) and value >= minimum,
        code,
        f"{label} must be an integer >= {minimum}",
        {"actual": value},
    )
    return value


def require_number(value: Any, code: str, label: str, minimum: float = 0.0) -> float:
    require(
        isinstance(value, (int, float))
        and not isinstance(value, bool)
        and math.isfinite(float(value))
        and float(value) >= minimum,
        code,
        f"{label} must be a finite number >= {minimum}",
        {"actual": value},
    )
    return float(value)


def require_bool(value: Any, code: str, label: str) -> bool:
    require(isinstance(value, bool), code, f"{label} must be a boolean")
    return value


def require_str(value: Any, code: str, label: str) -> str:
    require(isinstance(value, str), code, f"{label} must be a string")
    return value


def require_hex(value: Any, length: int, code: str, label: str) -> str:
    text = require_str(value, code, label)
    require(
        len(text) == length and all(c in "0123456789abcdef" for c in text),
        code,
        f"{label} must be {length} lowercase hex chars",
        {"actual": text},
    )
    return text


def percentile(values: list[float], p: float) -> float | None:
    if not values:
        return None
    ordered = sorted(values)
    rank = max(0, min(len(ordered) - 1, int(-(-p * len(ordered) // 1)) - 1))
    return ordered[rank]


def latency_summary(values: list[float]) -> dict[str, Any]:
    if not values:
        return {
            "count": 0,
            "min_ms": None,
            "p50_ms": None,
            "p95_ms": None,
            "p99_ms": None,
            "max_ms": None,
        }
    return {
        "count": len(values),
        "min_ms": round(min(values), 3),
        "p50_ms": round(percentile(values, 0.50), 3),
        "p95_ms": round(percentile(values, 0.95), 3),
        "p99_ms": round(percentile(values, 0.99), 3),
        "max_ms": round(max(values), 3),
    }


def expected_outcome(http_status: int, error_class: str, response_partial: Any) -> str:
    if error_class in ("timeout", "transport", "invalid_json"):
        require(
            response_partial is None,
            "classification_invalid",
            "transport/timeout/invalid_json events must have null response_partial",
        )
        return "error"
    if error_class == "busy" or http_status == 503:
        require(
            response_partial is None,
            "classification_invalid",
            "busy events must have null response_partial",
        )
        return "busy"
    if error_class == "http_error" or http_status != 200:
        require(
            response_partial is None,
            "classification_invalid",
            "HTTP error events must have null response_partial",
        )
        return "error"
    require(
        error_class == "none" and isinstance(response_partial, bool),
        "classification_invalid",
        "HTTP 200 non-error events require boolean response_partial",
    )
    return "partial" if response_partial else "success"


def event_timing_summary(events: list[dict[str, Any]]) -> dict[str, Any]:
    durations = [float(e["duration_ms"]) for e in events]
    outcomes = {k: 0 for k in ("success", "partial", "busy", "error")}
    error_classes = {k: 0 for k in ("none", "transport", "timeout", "invalid_json", "busy", "http_error")}
    for event in events:
        outcomes[event["outcome"]] += 1
        error_classes[event["error_class"]] += 1
    return {
        "requests": len(events),
        "outcomes": outcomes,
        "error_classes": error_classes,
        "body_bytes_total": sum(int(e["body_bytes"]) for e in events),
        "latency_ms": latency_summary(durations),
        "oracle_ok_count": sum(1 for e in events if e["oracle_ok"] is True),
        "oracle_all_ok": bool(events) and all(e["oracle_ok"] is True for e in events),
        "oracle_fail_count": sum(1 for e in events if e["oracle_ok"] is not True),
    }


def summarize_by_opcode(events: list[dict[str, Any]]) -> dict[str, Any]:
    grouped: dict[str, list[dict[str, Any]]] = {}
    for event in events:
        grouped.setdefault(event["opcode"], []).append(event)
    result: dict[str, Any] = {}
    for opcode in sorted(grouped):
        group = grouped[opcode]
        summary = event_timing_summary(group)
        summary["workload_class"] = (
            "heavy" if group[0]["workload_class"] == "heavy" else "light"
        )
        summary.pop("oracle_all_ok", None)
        summary.pop("oracle_fail_count", None)
        summary["oracle_all_ok"] = all(e["oracle_ok"] is True for e in group)
        result[opcode] = summary
    return result


def compute_overlap(
    light_events: list[dict[str, Any]], heavy_events: list[dict[str, Any]]
) -> dict[str, Any]:
    if not light_events:
        fail("overlap_invalid", "mixed repeat has no light events")
    l_start = min(float(e["start_ms"]) for e in light_events)
    l_end = max(float(e["end_ms"]) for e in light_events)
    h_start = min((float(e["start_ms"]) for e in heavy_events), default=None)
    h_end = max((float(e["end_ms"]) for e in heavy_events), default=None)
    light_intervals = [(float(e["start_ms"]), float(e["end_ms"])) for e in light_events]
    overlapping = 0
    overlapping_pairs = 0
    overlapped_light: set[int] = set()
    started = 0
    completed = 0
    for event in heavy_events:
        s = float(event["start_ms"])
        e = float(event["end_ms"])
        hit_any = False
        for li, (ls, le) in enumerate(light_intervals):
            if max(s, ls) < min(e, le):
                hit_any = True
                overlapping_pairs += 1
                overlapped_light.add(li)
        if hit_any:
            overlapping += 1
        if l_start <= s < l_end:
            started += 1
        if l_start <= s and e <= l_end:
            completed += 1
    return {
        "light_window_start_ms": round(l_start, 3),
        "light_window_end_ms": round(l_end, 3),
        "light_window_ms": round(l_end - l_start, 3),
        "heavy_window_start_ms": round(h_start, 3) if h_start is not None else None,
        "heavy_window_end_ms": round(h_end, 3) if h_end is not None else None,
        "heavy_requests": len(heavy_events),
        "heavy_overlapping_light_count": overlapping,
        "heavy_light_overlapping_pairs": overlapping_pairs,
        "light_events_overlapped_by_heavy_count": len(overlapped_light),
        "heavy_started_during_light_count": started,
        "heavy_completed_during_light_count": completed,
        "actual_overlap": bool(
            light_events
            and heavy_events
            and overlapping > 0
            and overlapping_pairs > 0
            and overlapped_light
        ),
    }


def compare_summary(actual: dict[str, Any], expected: dict[str, Any], label: str) -> None:
    require(
        actual == expected,
        "aggregate_mismatch",
        f"{label} aggregate does not match recomputed public events",
        {"expected": expected, "actual": actual},
    )


def validate_events(
    raw_events: dict[str, Any], workload: dict[str, Any], repeats: int
) -> dict[str, list[dict[str, Any]]]:
    expected_phase_classes = {
        "light_alone": "light",
        "mixed_light": "light",
        "mixed_heavy": "heavy",
    }
    require_exact_keys(raw_events, set(expected_phase_classes), "schema_error", "phases.events")
    events_by_phase: dict[str, list[dict[str, Any]]] = {}
    for phase, expected_class in expected_phase_classes.items():
        raw_list = require_list(raw_events[phase], "schema_error", f"events.{phase}")
        events: list[dict[str, Any]] = []
        seen_sequences: set[tuple[int, int]] = set()
        for index, raw_event in enumerate(raw_list):
            label = f"events.{phase}[{index}]"
            event = require_dict(raw_event, "schema_error", label)
            keys = set(EVENT_KEYS_COMMON)
            if expected_class == "heavy":
                keys |= EVENT_KEYS_HEAVY_EXTRA
            require_exact_keys(event, keys, "sensitive_field_or_schema_error", label)
            opcode = require_str(event["opcode"], "schema_error", f"{label}.opcode")
            if expected_class == "light":
                require(
                    opcode in LIGHT_OPS and opcode in workload["light_opcodes"],
                    "class_mismatch",
                    f"{label}.opcode is not an allowed light opcode",
                    {"opcode": opcode},
                )
            else:
                require(
                    opcode in HEAVY_OPS and opcode in workload["heavy_opcodes"],
                    "class_mismatch",
                    f"{label}.opcode is not an allowed heavy opcode",
                    {"opcode": opcode},
                )
            require(
                event["workload_class"] == expected_class,
                "class_mismatch",
                f"{label}.workload_class does not match phase",
                {"expected": expected_class, "actual": event["workload_class"]},
            )
            require(event["phase"] == phase, "schema_error", f"{label}.phase mismatch")
            repeat = require_int(event["repeat"], "schema_error", f"{label}.repeat")
            require(
                0 <= repeat < repeats,
                "schema_error",
                f"{label}.repeat outside measured repeats",
                {"repeat": repeat, "repeats": repeats},
            )
            sequence = require_int(event["sequence"], "schema_error", f"{label}.sequence")
            require(
                (repeat, sequence) not in seen_sequences,
                "request_accounting_mismatch",
                f"{label}: duplicate (repeat, sequence)",
                {"repeat": repeat, "sequence": sequence},
            )
            seen_sequences.add((repeat, sequence))
            start_ms = require_number(event["start_ms"], "timing_mismatch", f"{label}.start_ms")
            end_ms = require_number(event["end_ms"], "timing_mismatch", f"{label}.end_ms")
            duration_ms = require_number(event["duration_ms"], "timing_mismatch", f"{label}.duration_ms")
            require(
                end_ms >= start_ms - 0.001,
                "timing_mismatch",
                f"{label}: end_ms precedes start_ms",
            )
            require(
                abs((end_ms - start_ms) - duration_ms) <= 0.02,
                "timing_mismatch",
                f"{label}: duration_ms inconsistent with start/end timestamps",
                {"start_ms": start_ms, "end_ms": end_ms, "duration_ms": duration_ms},
            )
            http_status = require_int(event["http_status"], "schema_error", f"{label}.http_status")
            require(0 <= http_status <= 599, "schema_error", f"{label}.http_status out of range")
            body_bytes = require_int(event["body_bytes"], "schema_error", f"{label}.body_bytes")
            error_class = require_str(event["error_class"], "schema_error", f"{label}.error_class")
            require(
                error_class in ERROR_CLASSES,
                "classification_invalid",
                f"{label}.error_class invalid",
                {"error_class": error_class},
            )
            response_partial = event["response_partial"]
            require(
                response_partial is None or isinstance(response_partial, bool),
                "classification_invalid",
                f"{label}.response_partial must be boolean or null",
            )
            computed_outcome = expected_outcome(http_status, error_class, response_partial)
            require(
                event["outcome"] in OUTCOME_VALUES,
                "classification_invalid",
                f"{label}.outcome invalid",
            )
            require(
                event["outcome"] == computed_outcome,
                "classification_invalid",
                f"{label}: outcome must match status/error_class/response_partial classification",
                {"expected": computed_outcome, "actual": event["outcome"]},
            )
            oracle_ok = require_bool(event["oracle_ok"], "schema_error", f"{label}.oracle_ok")
            if computed_outcome in ("error", "busy"):
                require(
                    oracle_ok is False,
                    "classification_invalid",
                    f"{label}: error/busy event cannot claim oracle_ok=true",
                )
            if expected_class == "heavy" and oracle_ok is True:
                require(
                    computed_outcome == "partial",
                    "classification_invalid",
                    f"{label}: heavy oracle_ok=true requires partial outcome",
                )
            if expected_class == "heavy":
                require_bool(
                    event["work_fields_present"],
                    "schema_error",
                    f"{label}.work_fields_present",
                )
                for key in ("candidate_files", "scanned_files"):
                    value = event[key]
                    require(
                        value is None or (isinstance(value, int) and not isinstance(value, bool) and value >= 0),
                        "schema_error",
                        f"{label}.{key} must be null or non-negative integer",
                    )
            events.append(event)
        events_by_phase[phase] = events
    return events_by_phase


def validate_report(report: dict[str, Any]) -> dict[str, Any]:
    report = require_dict(report, "schema_error", "report")
    top_keys = {
        "schema",
        "tool",
        "fixture_kind",
        "status",
        "binary",
        "environment",
        "workload",
        "phases",
        "controls",
        "resources",
        "verdict",
        "redaction",
        "limitations",
        "phase_wall_ms",
        "warmup",
        "artifact",
    }
    allowed_top = set(top_keys)
    # Public fixture/aggregate metadata is only emitted in its own mode.
    if report.get("fixture_kind") == "public_synthetic_git_ab":
        allowed_top.add("fixture")
    if report.get("fixture_kind") == "authorized_existing_fixed_snapshot":
        allowed_top.add("resource_preflight")
        allowed_top.add("snapshot_aggregate")
    require(
        set(report.keys()) == allowed_top,
        "sensitive_field_or_schema_error",
        "public report top-level fields do not match the strict allowlist",
        {"missing": sorted(allowed_top - set(report.keys())), "extra": sorted(set(report.keys()) - allowed_top)},
    )
    require(report["schema"] == SCHEMA, "schema_error", "unexpected report schema")
    require(report["tool"] == "tools/bench-musl-mixed-workload.py", "schema_error", "unexpected tool")
    fixture_kind = require_str(report["fixture_kind"], "schema_error", "fixture_kind")
    require(
        fixture_kind in {"public_synthetic_git_ab", "authorized_existing_fixed_snapshot"},
        "schema_error",
        "fixture_kind unsupported",
    )
    require(report["status"] == "passed", "report_not_success", "report status must be passed")

    binary = require_dict(report["binary"], "schema_error", "binary")
    require_exact_keys(
        binary,
        {
            "code_commit",
            "version",
            "index_format",
            "dirty",
            "binary_sha256",
            "static_musl",
        },
        "schema_error",
        "binary",
    )
    require_hex(binary["code_commit"], 40, "schema_error", "binary.code_commit")
    require_str(binary["version"], "schema_error", "binary.version")
    require_int(binary["index_format"], "schema_error", "binary.index_format", minimum=1)
    require(binary["dirty"] == "false", "schema_error", "binary dirty must be string 'false'")
    require_hex(binary["binary_sha256"], 64, "schema_error", "binary.binary_sha256")
    require_bool(binary["static_musl"], "schema_error", "binary.static_musl")
    if fixture_kind == "authorized_existing_fixed_snapshot":
        require(
            binary["code_commit"] == AUTHORIZED_CODE_COMMIT
            and binary["version"] == AUTHORIZED_VERSION
            and binary["index_format"] == AUTHORIZED_INDEX_FORMAT
            and binary["binary_sha256"] == AUTHORIZED_BINARY_SHA256
            and binary["static_musl"] is True,
            "binary_identity_mismatch",
            "authorized binary identity must match the public #146 musl reference",
        )
    else:
        require(
            binary["version"] == AUTHORIZED_VERSION
            and binary["index_format"] == AUTHORIZED_INDEX_FORMAT
            and binary["static_musl"] is False,
            "binary_identity_mismatch",
            "synthetic report binary identity/format invalid",
        )

    environment = require_dict(report["environment"], "schema_error", "environment")
    require_exact_keys(environment, {"os_family", "os_arch", "python", "cpu_logical"}, "schema_error", "environment")
    require(
        environment["os_family"] in {"Linux", "Windows", "Darwin"},
        "public_label_invalid",
        "environment.os_family must be an allowed enum",
    )
    require(
        isinstance(environment["os_arch"], str)
        and re.fullmatch(r"[A-Za-z0-9_.-]{1,32}", environment["os_arch"]) is not None,
        "public_label_invalid",
        "environment.os_arch must be a short platform identifier",
    )
    require(
        isinstance(environment["python"], str)
        and re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:[a-zA-Z0-9.+-]{0,16})?", environment["python"])
        is not None,
        "public_label_invalid",
        "environment.python must be a version string",
    )
    require_int(environment["cpu_logical"], "schema_error", "environment.cpu_logical", minimum=1)

    workload = require_dict(report["workload"], "schema_error", "workload")
    require_exact_keys(
        workload,
        {
            "public_workload_id",
            "pin_alias",
            "mount_aliases",
            "light_query_count",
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
            "termination_conditions",
            "light_queries_per_block",
            "oracle_truth_sources",
        },
        "schema_error",
        "workload",
    )
    labels = FIXED_PUBLIC_LABELS[fixture_kind]
    require(
        workload["public_workload_id"] == labels["public_workload_id"]
        and workload["pin_alias"] == labels["pin_alias"]
        and workload["mount_aliases"] == labels["mount_aliases"],
        "public_label_invalid",
        "public workload labels must equal fixed code-defined anonymous values for this fixture kind",
    )
    mount_aliases = workload["mount_aliases"]
    light_query_count = require_int(workload["light_query_count"], "schema_error", "workload.light_query_count", minimum=6)
    require(light_query_count <= 12, "schema_error", "workload.light_query_count must be <= 12")
    light_opcodes = require_list(workload["light_opcodes"], "schema_error", "workload.light_opcodes")
    require(
        bool(light_opcodes)
        and len(light_opcodes) == len(set(light_opcodes))
        and all(op in LIGHT_OPS for op in light_opcodes)
        and all(isinstance(op, str) for op in light_opcodes)
        and light_opcodes == sorted(light_opcodes),
        "schema_error",
        "workload.light_opcodes invalid",
    )
    heavy_opcodes = require_list(workload["heavy_opcodes"], "schema_error", "workload.heavy_opcodes")
    require(
        len(heavy_opcodes) >= 1 and all(op in HEAVY_OPS for op in heavy_opcodes),
        "schema_error",
        "workload.heavy_opcodes invalid",
    )
    repeats = require_int(workload["repeats"], "schema_error", "workload.repeats", minimum=BOUNDS["repeats_min"])
    require(repeats <= BOUNDS["repeats_max"], "config_bound_violation", "repeats exceeds fixed low-load bound")
    warmup_passes = require_int(workload["warmup_passes"], "schema_error", "workload.warmup_passes", minimum=BOUNDS["warmup_min"])
    require(warmup_passes <= BOUNDS["warmup_max"], "config_bound_violation", "warmup_passes exceeds fixed low-load bound")
    light_concurrency = require_int(workload["light_concurrency"], "schema_error", "workload.light_concurrency", minimum=1)
    heavy_concurrency = require_int(workload["heavy_concurrency"], "schema_error", "workload.heavy_concurrency", minimum=1)
    require(
        light_concurrency <= BOUNDS["concurrency_max"]
        and heavy_concurrency <= BOUNDS["concurrency_max"]
        and light_concurrency + heavy_concurrency <= BOUNDS["total_concurrency_max"],
        "config_bound_violation",
        "workload concurrency exceeds fixed low-concurrency bound",
    )
    rounds = require_int(workload["light_rounds_per_block"], "schema_error", "workload.light_rounds_per_block", minimum=1)
    require(rounds <= BOUNDS["rounds_max"], "config_bound_violation", "light_rounds_per_block exceeds bound")
    max_heavy = require_int(workload["heavy_max_requests_per_worker"], "schema_error", "workload.heavy_max_requests_per_worker", minimum=1)
    require(max_heavy <= BOUNDS["heavy_max_requests_max"], "config_bound_violation", "heavy_max_requests_per_worker exceeds bound")
    phase_timeout = require_number(workload["phase_timeout_s"], "schema_error", "workload.phase_timeout_s", minimum=BOUNDS["phase_timeout_min"])
    require(phase_timeout <= BOUNDS["phase_timeout_max"], "config_bound_violation", "phase_timeout_s exceeds bound")
    http_timeout = require_number(workload["http_timeout_s"], "schema_error", "workload.http_timeout_s", minimum=BOUNDS["http_timeout_min"])
    require(http_timeout <= BOUNDS["http_timeout_max"], "config_bound_violation", "http_timeout_s exceeds bound")
    expected_light_per_block = light_query_count * rounds
    require(
        workload["light_queries_per_block"] == expected_light_per_block,
        "request_accounting_mismatch",
        "workload.light_queries_per_block inconsistent with query_count*rounds",
        {"expected": expected_light_per_block, "actual": workload["light_queries_per_block"]},
    )
    require(
        workload["termination_conditions"] == PUBLIC_TERMINATION_CONDITIONS,
        "public_label_invalid",
        "workload.termination_conditions must equal fixed public strings",
    )
    truth_sources = require_list(workload["oracle_truth_sources"], "schema_error", "workload.oracle_truth_sources")
    require(
        bool(truth_sources)
        and truth_sources == sorted(truth_sources)
        and len(truth_sources) == len(set(truth_sources))
        and all(isinstance(x, str) and x in ALLOWED_TRUTH_SOURCES for x in truth_sources),
        "public_label_invalid",
        "workload.oracle_truth_sources must be unique sorted allowed enum values",
    )

    phases = require_dict(report["phases"], "schema_error", "phases")
    require_exact_keys(
        phases,
        {"measured_repeats", "warmup_passes", "summary", "overlap", "events"},
        "schema_error",
        "phases",
    )
    require(phases["measured_repeats"] == repeats, "schema_error", "phases.measured_repeats mismatch")
    require(phases["warmup_passes"] == warmup_passes, "schema_error", "phases.warmup_passes mismatch")
    events_by_phase = validate_events(phases["events"], workload, repeats)

    # Per-block request accounting and repeat presence.
    for phase in ("light_alone", "mixed_light"):
        for repeat_index in range(repeats):
            count = sum(1 for e in events_by_phase[phase] if e["repeat"] == repeat_index)
            require(
                count == expected_light_per_block,
                "request_accounting_mismatch",
                f"{phase} repeat {repeat_index} light request count mismatch",
                {"expected": expected_light_per_block, "actual": count},
            )
    require(
        len(events_by_phase["light_alone"]) == repeats * expected_light_per_block,
        "request_accounting_mismatch",
        "light_alone total request count mismatch",
    )
    require(
        len(events_by_phase["mixed_light"]) == repeats * expected_light_per_block,
        "request_accounting_mismatch",
        "mixed_light total request count mismatch",
    )
    for repeat_index in range(repeats):
        heavy_count = sum(1 for e in events_by_phase["mixed_heavy"] if e["repeat"] == repeat_index)
        require(
            1 <= heavy_count <= max_heavy * heavy_concurrency,
            "request_accounting_mismatch",
            f"mixed repeat {repeat_index} heavy request count outside bounded range",
            {"heavy_requests": heavy_count, "max": max_heavy * heavy_concurrency},
        )

    summary = require_dict(phases["summary"], "schema_error", "phases.summary")
    require_exact_keys(
        summary,
        {
            "light_alone",
            "mixed_light",
            "mixed_heavy",
            "by_opcode_light_alone",
            "by_opcode_mixed_light",
            "by_opcode_mixed_heavy",
        },
        "schema_error",
        "phases.summary",
    )
    light_alone_summary = event_timing_summary(events_by_phase["light_alone"])
    mixed_light_summary = event_timing_summary(events_by_phase["mixed_light"])
    mixed_heavy_summary = event_timing_summary(events_by_phase["mixed_heavy"])
    compare_summary(summary["light_alone"], light_alone_summary, "light_alone")
    compare_summary(summary["mixed_light"], mixed_light_summary, "mixed_light")
    compare_summary(summary["mixed_heavy"], mixed_heavy_summary, "mixed_heavy")
    compare_summary(
        summary["by_opcode_light_alone"],
        summarize_by_opcode(events_by_phase["light_alone"]),
        "by_opcode_light_alone",
    )
    compare_summary(
        summary["by_opcode_mixed_light"],
        summarize_by_opcode(events_by_phase["mixed_light"]),
        "by_opcode_mixed_light",
    )
    compare_summary(
        summary["by_opcode_mixed_heavy"],
        summarize_by_opcode(events_by_phase["mixed_heavy"]),
        "by_opcode_mixed_heavy",
    )
    # Light queries must have oracle parity; partial/error cannot masquerade as success.
    require(
        light_alone_summary["oracle_all_ok"]
        and mixed_light_summary["oracle_all_ok"]
        and light_alone_summary["outcomes"]["error"] == 0
        and light_alone_summary["outcomes"]["busy"] == 0
        and mixed_light_summary["outcomes"]["error"] == 0
        and mixed_light_summary["outcomes"]["busy"] == 0,
        "oracle_mismatch",
        "light phase has oracle mismatch or error/busy outcomes",
    )

    overlap_raw = require_dict(phases["overlap"], "schema_error", "phases.overlap")
    require_exact_keys(
        overlap_raw,
        {
            "by_repeat",
            "all_mixed_repeats_actual_overlap",
            "total_heavy_overlapping_light",
            "total_heavy_light_overlapping_pairs",
            "total_light_events_overlapped_by_heavy",
            "total_heavy_completed_during_light",
        },
        "schema_error",
        "phases.overlap",
    )
    by_repeat = require_list(overlap_raw["by_repeat"], "schema_error", "phases.overlap.by_repeat")
    require(len(by_repeat) == repeats, "overlap_invalid", "overlap.by_repeat length mismatch")
    recomputed_overlap: list[dict[str, Any]] = []
    for repeat_index, raw_item in enumerate(by_repeat):
        item = require_dict(raw_item, "overlap_invalid", f"overlap.by_repeat[{repeat_index}]")
        require_exact_keys(
            item,
            {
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
            },
            "overlap_invalid",
            f"overlap.by_repeat[{repeat_index}]",
        )
        light_events = [e for e in events_by_phase["mixed_light"] if e["repeat"] == repeat_index]
        heavy_events = [e for e in events_by_phase["mixed_heavy"] if e["repeat"] == repeat_index]
        computed = compute_overlap(light_events, heavy_events)
        require(
            item == computed,
            "overlap_invalid",
            f"overlap.by_repeat[{repeat_index}] does not match recomputed timestamps",
            {"expected": computed, "actual": item},
        )
        require(
            computed["actual_overlap"] is True,
            "no_actual_overlap",
            f"mixed repeat {repeat_index} has no actual heavy/light timestamp overlap",
            computed,
        )
        recomputed_overlap.append(computed)
    expected_overlap_all = bool(recomputed_overlap) and all(
        item["actual_overlap"] is True for item in recomputed_overlap
    )
    require(
        overlap_raw["all_mixed_repeats_actual_overlap"] == expected_overlap_all,
        "overlap_invalid",
        "all_mixed_repeats_actual_overlap mismatch",
    )
    require(
        overlap_raw["total_heavy_overlapping_light"]
        == sum(item["heavy_overlapping_light_count"] for item in recomputed_overlap),
        "overlap_invalid",
        "total_heavy_overlapping_light mismatch",
    )
    require(
        overlap_raw["total_heavy_light_overlapping_pairs"]
        == sum(item["heavy_light_overlapping_pairs"] for item in recomputed_overlap),
        "overlap_invalid",
        "total_heavy_light_overlapping_pairs mismatch",
    )
    require(
        overlap_raw["total_light_events_overlapped_by_heavy"]
        == sum(item["light_events_overlapped_by_heavy_count"] for item in recomputed_overlap),
        "overlap_invalid",
        "total_light_events_overlapped_by_heavy mismatch",
    )
    require(
        overlap_raw["total_heavy_completed_during_light"]
        == sum(item["heavy_completed_during_light_count"] for item in recomputed_overlap),
        "overlap_invalid",
        "total_heavy_completed_during_light mismatch",
    )

    controls = require_dict(report["controls"], "schema_error", "controls")
    require_exact_keys(
        controls,
        {
            "wrong_pin_http_status",
            "wrong_pin_code_is_snapshot_mismatch",
            "wrong_pin_typed_409",
            "wrong_pin_no_fallback_success",
            "wrong_pin_control_ok",
            "cross_generation_isolation_ok",
            "artifact_identity_unchanged",
            "reader_matches_source_artifact",
            "artifact_identity_checked",
        },
        "schema_error",
        "controls",
    )
    require(controls["wrong_pin_http_status"] == 409, "control_failed", "wrong pin must return 409")
    require(controls["wrong_pin_code_is_snapshot_mismatch"] is True, "control_failed", "wrong pin code mismatch")
    require(controls["wrong_pin_typed_409"] is True, "control_failed", "wrong pin typed 409 control failed")
    require(controls["wrong_pin_no_fallback_success"] is True, "control_failed", "wrong pin fell back to success")
    require(controls["wrong_pin_control_ok"] is True, "control_failed", "wrong pin control failed")
    require(
        controls["artifact_identity_checked"] == (fixture_kind == "authorized_existing_fixed_snapshot"),
        "control_failed",
        "artifact_identity_checked mismatch",
    )
    require(controls["artifact_identity_unchanged"] is True, "control_failed", "artifact identity changed")
    if fixture_kind == "public_synthetic_git_ab":
        require(controls["cross_generation_isolation_ok"] is True, "control_failed", "A/B isolation control failed")
        require(controls["reader_matches_source_artifact"] is None, "control_failed", "synthetic reader-copy control must be null")
    else:
        require(controls["cross_generation_isolation_ok"] is None, "control_failed", "cross-generation control must be null in authorized mode")
        require(controls["reader_matches_source_artifact"] is True, "control_failed", "reader artifact content does not match source artifact")

    payload = require_dict(report["artifact"], "schema_error", "artifact")
    if fixture_kind == "authorized_existing_fixed_snapshot":
        require_exact_keys(
            payload,
            {
                "reused_existing_immutable_artifact",
                "index_rebuilt",
                "capture_performed",
                "read_only_reader_started",
                "server_ready",
                "reader_used_temporary_copy",
            },
            "schema_error",
            "artifact",
        )
        require(payload["reused_existing_immutable_artifact"] is True, "artifact_claim_invalid", "artifact must be reused")
        require(payload["index_rebuilt"] is False, "artifact_claim_invalid", "authorized mode must not rebuild index")
        require(payload["capture_performed"] is False, "artifact_claim_invalid", "authorized mode must not capture")
        require(payload["read_only_reader_started"] is True, "artifact_claim_invalid", "reader not started")
        require(payload["server_ready"] is True, "artifact_claim_invalid", "server not ready")
        require_bool(payload["reader_used_temporary_copy"], "schema_error", "artifact.reader_used_temporary_copy")
        aggregate = require_dict(report["snapshot_aggregate"], "schema_error", "snapshot_aggregate")
        require_exact_keys(aggregate, {"files", "symbols", "refs", "mounts"}, "schema_error", "snapshot_aggregate")
        require(
            aggregate == AUTHORIZED_SNAPSHOT_AGGREGATE,
            "artifact_aggregate_mismatch",
            "snapshot aggregate counts must match pinned public #146 scale",
            {"expected": AUTHORIZED_SNAPSHOT_AGGREGATE, "actual": aggregate},
        )
        preflight = require_dict(report["resource_preflight"], "schema_error", "resource_preflight")
        require_exact_keys(
            preflight,
            {"ok", "disk_free_bytes", "mem_available_kb"},
            "schema_error",
            "resource_preflight",
        )
        require(preflight["ok"] is True, "resource_blocker", "resource preflight not ok")
        require_int(preflight["disk_free_bytes"], "schema_error", "resource_preflight.disk_free_bytes")
        require(
            preflight["mem_available_kb"] is None or (isinstance(preflight["mem_available_kb"], int) and preflight["mem_available_kb"] >= 0),
            "schema_error",
            "resource_preflight.mem_available_kb invalid",
        )
    else:
        require_exact_keys(
            payload,
            {
                "reused_existing_immutable_artifact",
                "index_rebuilt",
                "capture_performed",
                "synthetic_fixture_only",
                "reader_used_temporary_copy",
            },
            "schema_error",
            "artifact",
        )
        require(payload["reused_existing_immutable_artifact"] is False, "artifact_claim_invalid", "synthetic artifact claim")
        require(payload["index_rebuilt"] is False, "artifact_claim_invalid", "synthetic index rebuild claim")
        require(payload["capture_performed"] is False, "artifact_claim_invalid", "synthetic capture claim")
        require(payload["synthetic_fixture_only"] is True, "artifact_claim_invalid", "synthetic fixture flag required")
        require(
            payload["reader_used_temporary_copy"] is False,
            "schema_error",
            "synthetic reader_used_temporary_copy must be false",
        )
        fixture = require_dict(report["fixture"], "schema_error", "fixture")
        require_exact_keys(
            fixture,
            {
                "synthetic_public",
                "git_generations",
                "generations_distinct",
                "a_pin_alias",
                "b_pin_alias",
                "wrong_pin_cross_generation_409",
                "cross_generation_content_differs",
            },
            "schema_error",
            "fixture",
        )
        require(fixture["synthetic_public"] is True and fixture["git_generations"] == 2, "schema_error", "fixture metadata mismatch")
        require(fixture["generations_distinct"] is True, "fixture_invalid", "synthetic A/B pins not distinct")
        require(fixture["a_pin_alias"] == "pin-a" and fixture["b_pin_alias"] == "pin-b", "public_label_invalid", "fixture aliases must be fixed pin-a/pin-b")
        require(fixture["wrong_pin_cross_generation_409"] is True, "fixture_invalid", "fixture wrong pin 409 missing")
        require(fixture["cross_generation_content_differs"] is True, "fixture_invalid", "fixture A/B content does not differ")

    resources = require_dict(report["resources"], "schema_error", "resources")
    require_exact_keys(
        resources,
        {
            "sampled",
            "rss_start_kb",
            "rss_peak_kb",
            "rss_end_kb",
            "cpu_ticks_delta",
            "mem_available_min_kb",
            "disk_free_min_bytes",
        },
        "schema_error",
        "resources",
    )
    require_bool(resources["sampled"], "schema_error", "resources.sampled")
    for key in ("rss_start_kb", "rss_peak_kb", "rss_end_kb", "cpu_ticks_delta", "mem_available_min_kb", "disk_free_min_bytes"):
        value = resources[key]
        require(
            value is None or (isinstance(value, int) and not isinstance(value, bool) and value >= 0),
            "schema_error",
            f"resources.{key} must be null or non-negative integer",
        )

    wall = require_list(report["phase_wall_ms"], "schema_error", "phase_wall_ms")
    require(len(wall) == repeats * 2, "request_accounting_mismatch", "phase_wall_ms count mismatch")
    max_phase_wall_ms = (
        phase_timeout + PHASE_CLEANUP_GRACE_S + PHASE_DEADLINE_TIMING_TOLERANCE_S
    ) * 1000.0
    for index, item in enumerate(wall):
        entry = require_dict(item, "schema_error", f"phase_wall_ms[{index}]")
        require_exact_keys(entry, {"phase", "repeat", "wall_ms"}, "schema_error", f"phase_wall_ms[{index}]")
        require(entry["phase"] in {"light_alone", "mixed"}, "schema_error", f"phase_wall_ms[{index}].phase invalid")
        require_int(entry["repeat"], "schema_error", f"phase_wall_ms[{index}].repeat")
        require(entry["repeat"] < repeats, "schema_error", f"phase_wall_ms[{index}].repeat out of range")
        wall_ms = require_number(entry["wall_ms"], "schema_error", f"phase_wall_ms[{index}].wall_ms")
        require(
            wall_ms <= max_phase_wall_ms,
            "phase_deadline_exceeded",
            f"phase_wall_ms[{index}].wall_ms exceeds absolute phase deadline + cleanup grace + tolerance",
            {"max_ms": max_phase_wall_ms, "actual_ms": wall_ms},
        )
    warmup = require_dict(report["warmup"], "schema_error", "warmup")
    require_exact_keys(warmup, {"passes", "discarded_events", "included_in_metrics"}, "schema_error", "warmup")
    require(warmup["passes"] == warmup_passes, "schema_error", "warmup.passes mismatch")
    require_int(warmup["discarded_events"], "schema_error", "warmup.discarded_events", minimum=1)
    require(warmup["included_in_metrics"] is False, "schema_error", "warmup events must be excluded from metrics")

    heavy_partial_count = mixed_heavy_summary["outcomes"]["partial"]
    heavy_error_count = mixed_heavy_summary["outcomes"]["error"] + mixed_heavy_summary["outcomes"]["busy"]
    heavy_nonempty_work_ok = all(
        e.get("work_fields_present") is True for e in events_by_phase["mixed_heavy"]
    ) and all(
        (e.get("candidate_files") or 0) + (e.get("scanned_files") or 0) > 0
        for e in events_by_phase["mixed_heavy"]
        if e["http_status"] == 200
    )
    light_parity_ok = (
        light_alone_summary["oracle_all_ok"]
        and mixed_light_summary["oracle_all_ok"]
        and light_alone_summary["outcomes"]["error"] == 0
        and light_alone_summary["outcomes"]["busy"] == 0
        and mixed_light_summary["outcomes"]["error"] == 0
        and mixed_light_summary["outcomes"]["busy"] == 0
    )
    heavy_oracle_ok = (
        mixed_heavy_summary["oracle_all_ok"]
        and heavy_partial_count > 0
        and heavy_error_count == 0
        and heavy_nonempty_work_ok
    )
    redaction = require_dict(report["redaction"], "schema_error", "redaction")
    require_exact_keys(redaction, {"self_check_ok", "private_markers_checked"}, "schema_error", "redaction")
    require(redaction["self_check_ok"] is True, "redaction_failed", "redaction self-check not ok")
    require_int(redaction["private_markers_checked"], "schema_error", "redaction.private_markers_checked")

    verdict = require_dict(report["verdict"], "schema_error", "verdict")
    require_exact_keys(
        verdict,
        {
            "actual_overlap_all_mixed_repeats",
            "light_alone_oracle_all_ok",
            "mixed_light_oracle_all_ok",
            "light_parity_ok",
            "heavy_partial_oracle_ok",
            "wrong_pin_control_ok",
            "artifact_identity_ok",
            "reader_matches_source_artifact",
            "cross_generation_isolation_ok",
            "redaction_self_check_ok",
        },
        "schema_error",
        "verdict",
    )
    expected_verdict = {
        "actual_overlap_all_mixed_repeats": expected_overlap_all,
        "light_alone_oracle_all_ok": light_alone_summary["oracle_all_ok"],
        "mixed_light_oracle_all_ok": mixed_light_summary["oracle_all_ok"],
        "light_parity_ok": light_parity_ok,
        "heavy_partial_oracle_ok": heavy_oracle_ok,
        "wrong_pin_control_ok": controls["wrong_pin_control_ok"],
        "artifact_identity_ok": controls["artifact_identity_unchanged"],
        "reader_matches_source_artifact": controls["reader_matches_source_artifact"],
        "cross_generation_isolation_ok": controls["cross_generation_isolation_ok"],
        "redaction_self_check_ok": redaction["self_check_ok"],
    }
    require(
        verdict == expected_verdict,
        "verdict_mismatch",
        "verdict does not match recomputed public evidence",
        {"expected": expected_verdict, "actual": verdict},
    )
    require(
        all(
            [
                expected_overlap_all,
                light_parity_ok,
                heavy_oracle_ok,
                controls["wrong_pin_control_ok"] is True,
                controls["artifact_identity_unchanged"] is True,
                (
                    fixture_kind != "public_synthetic_git_ab"
                    or controls["cross_generation_isolation_ok"] is True
                ),
                (
                    fixture_kind != "authorized_existing_fixed_snapshot"
                    or controls["reader_matches_source_artifact"] is True
                ),
                redaction["self_check_ok"] is True,
            ]
        ),
        "verdict_mismatch",
        "one or more required benchmark verdicts are false",
    )
    limitations = require_list(report["limitations"], "schema_error", "limitations")
    require(
        limitations == PUBLIC_LIMITATIONS,
        "public_label_invalid",
        "limitations must equal fixed public boundary statements",
    )
    return {
        "schema": VERIFY_SCHEMA,
        "ok": True,
        "status": "success",
        "fixture_kind": fixture_kind,
        "code_commit": binary["code_commit"],
        "repeats": repeats,
        "light_query_count": light_query_count,
        "light_requests_alive_alone": len(events_by_phase["light_alone"]),
        "light_requests_mixed": len(events_by_phase["mixed_light"]),
        "heavy_requests_mixed": len(events_by_phase["mixed_heavy"]),
        "actual_overlap_all_mixed_repeats": expected_overlap_all,
        "total_heavy_overlapping_light": overlap_raw["total_heavy_overlapping_light"],
        "total_heavy_light_overlapping_pairs": overlap_raw["total_heavy_light_overlapping_pairs"],
        "total_light_events_overlapped_by_heavy": overlap_raw["total_light_events_overlapped_by_heavy"],
        "total_heavy_completed_during_light": overlap_raw["total_heavy_completed_during_light"],
        "reader_matches_source_artifact": controls["reader_matches_source_artifact"],
        "outcomes": {
            "light_alone": light_alone_summary["outcomes"],
            "mixed_light": mixed_light_summary["outcomes"],
            "mixed_heavy": mixed_heavy_summary["outcomes"],
        },
        "oracle_all_ok": light_parity_ok and heavy_oracle_ok,
        "redaction_self_check_ok": redaction["self_check_ok"],
        "artifact_reused": payload["reused_existing_immutable_artifact"],
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", required=True)
    parser.add_argument("--out", default="-")
    args = parser.parse_args(argv)
    try:
        out_path = None
        if args.out != "-":
            path = Path(args.out)
            if path.is_symlink():
                fail("output_symlink", "refusing symlink verification output")
            if path.exists():
                fail("output_exists", "refusing to overwrite existing verification output")
            if not path.parent.is_dir():
                fail("output_parent_missing", "verification output parent missing")
            out_path = path
        try:
            report = json.loads(Path(args.report).read_text(encoding="utf-8"))
        except Exception as exc:
            fail("input_error", f"could not read report JSON: {type(exc).__name__}")
        result = validate_report(report)
        data = json.dumps(result, ensure_ascii=False, indent=2) + "\n"
        if out_path is None:
            sys.stdout.write(data)
            sys.stdout.flush()
        else:
            fd = os.open(str(out_path), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
            with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as fh:
                fh.write(data)
        return 0
    except VerifyError as exc:
        payload = {
            "schema": VERIFY_SCHEMA,
            "ok": False,
            "status": "failed",
            "error": {"code": exc.code, "message": exc.message, "details": exc.details},
        }
        sys.stdout.write(json.dumps(payload, ensure_ascii=False, indent=2) + "\n")
        sys.stdout.flush()
        return 1


if __name__ == "__main__":
    sys.exit(main())
