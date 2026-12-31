#!/usr/bin/env python3
"""Frozen API workload measurement for a running OpenXref server.

Parameterized harness (no private corpus or coordinates in source): reads a
JSON config describing fixed light requests (path locate, source window, xref,
refs), fixed heavy search requests, and the expected fixed snapshot pin.
Every request/reply is checked against that pin and a minimal endpoint payload
shape; wrong/missing pins or malformed payloads are errors, never successes.

Measurement phases:
  light_alone   - fixed light requests without other load (quiet server)
  heavy_alone   - fixed heavy search requests alone
  mixed         - same light requests while concurrent heavy searches run
  recovery      - light requests after heavy workers finish

Timing is wall time from before the HTTP request until body read AND JSON
decode (including parse-failure handling) complete. Percentiles use
nearest-rank; outcomes are split into success / busy / partial / error and are
never merged. All required phases must have positive sample counts, positive
concurrency, and exact planned==accounted request accounting for status=passed.

Privacy boundary:
  --out         raw machine report for the authorized private environment only
  --public-out  public-safe summary built with an explicit default-deny field
                whitelist (never copies arbitrary report/config/response/path/
                exception/label strings). No raw response, request, path,
                error text, health JSON or free-form string is written there.
"""

from __future__ import annotations

import argparse
import json
import math
import queue
import re
import socket
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

TOOL = "tools/bench-frozen-api.py"
VISIBILITY_RAW = "private-authorized-environment-only"
VISIBILITY_PUBLIC = "public-safe"

ALLOWED_PHASES = ("light_alone", "heavy_alone", "mixed_light", "mixed_heavy", "recovery")
LIGHT_KINDS = ("tree", "file", "xref", "refs")
HEAVY_KINDS = ("search",)
KIND_PATH = {
    "tree": "/api/v1/tree",
    "file": "/api/v1/file",
    "xref": "/api/v1/xref",
    "refs": "/api/v1/refs",
    "search": "/api/v1/search",
}
LATENCY_KEYS = ("count", "min_ms", "p50_ms", "p95_ms", "p99_ms", "max_ms")
SAFE_LABEL_RE = re.compile(r"^[A-Za-z0-9_.-]{1,64}$")
SAFE_PIN_RE = re.compile(r"^[A-Za-z0-9_.:-]{1,200}$")


class ConfigError(ValueError):
    """Safe configuration error: messages never echo raw config values."""


def percentile(values: list[float], p: float) -> float | None:
    if not values:
        return None
    ordered = sorted(values)
    rank = max(0, min(len(ordered) - 1, int(math.ceil(p * len(ordered))) - 1))
    return ordered[rank]


def latency_summary(values: list[float]) -> dict:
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


def _require_single_param(query: dict[str, list[str]], key: str, group: str, index: int) -> str:
    values = query.get(key)
    if not isinstance(values, list) or len(values) != 1 or not values[0]:
        raise ConfigError(f"config.{group}[{index}].path requires exactly one non-empty {key} parameter")
    return values[0]


def _validate_item(item: object, group: str, index: int, kinds: tuple[str, ...], expected_pin: str) -> dict:
    prefix = f"config.{group}[{index}]"
    if not isinstance(item, dict):
        raise ConfigError(f"{prefix} must be an object")
    if set(item.keys()) != {"label", "kind", "path"}:
        raise ConfigError(f"{prefix} must contain exactly label, kind and path")
    label = item.get("label")
    if not isinstance(label, str) or not SAFE_LABEL_RE.fullmatch(label):
        raise ConfigError(f"{prefix}.label must match safe label pattern")
    kind = item.get("kind")
    if not isinstance(kind, str) or kind not in kinds:
        raise ConfigError(f"{prefix}.kind is not allowed for {group}")
    path = item.get("path")
    if not isinstance(path, str):
        raise ConfigError(f"{prefix}.path must be a string")
    try:
        parsed = urllib.parse.urlsplit(path)
    except Exception:
        raise ConfigError(f"{prefix}.path is not a valid relative API path") from None
    if parsed.scheme or parsed.netloc or parsed.fragment:
        raise ConfigError(f"{prefix}.path must be a relative /api/v1 path without host/fragment")
    if parsed.path != KIND_PATH[kind]:
        raise ConfigError(f"{prefix}.path endpoint does not match kind")
    try:
        query = urllib.parse.parse_qs(parsed.query, keep_blank_values=True)
    except Exception:
        raise ConfigError(f"{prefix}.path query is invalid") from None
    pins = query.get("snapshot_id")
    if not isinstance(pins, list) or pins != [expected_pin]:
        raise ConfigError(f"{prefix}.path must carry exactly one snapshot_id matching expected_snapshot_id")
    normalized = {"label": label, "kind": kind, "path": path}
    if kind == "tree":
        pass
    elif kind == "file":
        _require_single_param(query, "path", group, index)
    elif kind == "xref":
        _require_single_param(query, "path", group, index)
        line = _require_single_param(query, "line", group, index)
        character = _require_single_param(query, "character", group, index)
        if not (line.isdigit() and character.isdigit()):
            raise ConfigError(f"{prefix}.path requires non-negative decimal line and character")
    elif kind == "refs":
        raw_symbol_id = _require_single_param(query, "symbol_id", group, index)
        if not raw_symbol_id.isdigit():
            raise ConfigError(f"{prefix}.path requires a positive decimal symbol_id")
        normalized["expected_symbol_id"] = int(raw_symbol_id)
    elif kind == "search":
        _require_single_param(query, "q", group, index)
    return normalized


def load_config(path: Path) -> dict:
    try:
        raw = path.read_text(encoding="utf-8")
    except OSError:
        raise ConfigError("config file cannot be read") from None
    try:
        config = json.loads(raw)
    except Exception:
        raise ConfigError("config is not valid JSON") from None
    if not isinstance(config, dict):
        raise ConfigError("config root must be an object")
    if set(config.keys()) - {"expected_snapshot_id", "health_path", "light", "heavy"}:
        raise ConfigError("config has unsupported top-level fields")
    expected_pin = config.get("expected_snapshot_id")
    if not isinstance(expected_pin, str) or not SAFE_PIN_RE.fullmatch(expected_pin):
        raise ConfigError("config.expected_snapshot_id must be a safe non-empty snapshot id")
    health_path = config.get("health_path", "/api/v1/health")
    if health_path != "/api/v1/health":
        raise ConfigError("config.health_path must be /api/v1/health")
    light_raw = config.get("light")
    heavy_raw = config.get("heavy")
    if not isinstance(light_raw, list) or not light_raw:
        raise ConfigError("config.light must be a non-empty list")
    if not isinstance(heavy_raw, list) or not heavy_raw:
        raise ConfigError("config.heavy must be a non-empty list")
    light = [
        _validate_item(item, "light", index, LIGHT_KINDS, expected_pin)
        for index, item in enumerate(light_raw)
    ]
    heavy = [
        _validate_item(item, "heavy", index, HEAVY_KINDS, expected_pin)
        for index, item in enumerate(heavy_raw)
    ]
    return {
        "expected_snapshot_id": expected_pin,
        "health_path": health_path,
        "light": light,
        "heavy": heavy,
    }


def _is_int(value: object) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def classify_response(
    status: int,
    payload: object,
    kind: str,
    expected_pin: str,
    expected_symbol_id: int | None = None,
) -> tuple[str, str | None, str | None]:
    """Return (outcome, error_code, partial_code) with fixed enum codes only."""
    if status == 503 or (isinstance(payload, dict) and payload.get("code") == "busy"):
        return "busy", None, None
    if status != 200:
        return "error", "http_status", None
    if not isinstance(payload, dict):
        return "error", "invalid_json", None
    if payload.get("snapshot_id") != expected_pin:
        return "error", "pin_mismatch", None
    if kind == "tree":
        entries = payload.get("entries")
        if not isinstance(entries, list) or any(
            not isinstance(entry, dict) or not isinstance(entry.get("path"), str)
            for entry in entries
        ):
            return "error", "invalid_payload", None
        return "success", None, None
    if kind == "file":
        lines = payload.get("lines")
        if not (
            isinstance(lines, list)
            and all(isinstance(line, str) for line in lines)
            and _is_int(payload.get("start_line"))
            and _is_int(payload.get("end_line"))
            and _is_int(payload.get("total_lines"))
        ):
            return "error", "invalid_payload", None
        return "success", None, None
    if kind == "xref":
        targets = payload.get("targets")
        if not isinstance(payload.get("status"), str) or not isinstance(targets, list) or any(
            not isinstance(target, dict) for target in targets
        ):
            return "error", "invalid_payload", None
        if payload.get("candidates_truncated") is True:
            return "partial", None, "xref_truncated"
        return "success", None, None
    if kind == "refs":
        references = payload.get("references")
        if not (
            isinstance(references, list)
            and all(isinstance(ref, dict) for ref in references)
            and isinstance(payload.get("complete"), bool)
            and isinstance(payload.get("evidence_complete"), bool)
            and isinstance(payload.get("evidence_budget_reached"), bool)
            and _is_int(payload.get("requested_symbol_id"))
        ):
            return "error", "invalid_payload", None
        if expected_symbol_id is not None and payload.get("requested_symbol_id") != expected_symbol_id:
            return "error", "symbol_id_mismatch", None
        if "next_cursor" in payload and payload.get("next_cursor") is not None and not isinstance(
            payload.get("next_cursor"), str
        ):
            return "error", "invalid_payload", None
        partial = (
            payload.get("evidence_complete") is False
            or payload.get("evidence_budget_reached") is True
            or payload.get("evidence_partial") is True
            or payload.get("origins_truncated") is True
            or payload.get("untargeted_origins_truncated") is True
            or bool(payload.get("partial_reason"))
            or any(
                ref.get("evidence_partial") is True
                or ref.get("origins_truncated") is True
                or ref.get("untargeted_origins_truncated") is True
                for ref in references
            )
        )
        if partial:
            return "partial", None, "refs_evidence_partial"
        if payload.get("complete") is False:
            cursor = payload.get("next_cursor")
            if not isinstance(cursor, str) or not cursor:
                return "error", "invalid_payload", None
        return "success", None, None
    if kind == "search":
        hits = payload.get("hits")
        if not (
            isinstance(hits, list)
            and all(isinstance(hit, dict) for hit in hits)
            and isinstance(payload.get("complete"), bool)
            and isinstance(payload.get("truncated"), bool)
        ):
            return "error", "invalid_payload", None
        if payload.get("complete") is False or payload.get("truncated") is True:
            return "partial", None, "search_partial"
        return "success", None, None
    return "error", "invalid_kind", None


def _transport_error_code(error: Exception) -> str:
    if isinstance(error, (TimeoutError, socket.timeout)):
        return "transport_timeout"
    return "transport_error"


def request_once(
    base_url: str,
    item: dict,
    expected_pin: str,
    timeout: float,
) -> dict:
    url = base_url.rstrip("/") + item["path"]
    started = time.perf_counter()
    status = 0
    raw = b""
    transport_code = None
    try:
        with urllib.request.urlopen(url, timeout=timeout) as response:
            status = response.status
            raw = response.read()
    except urllib.error.HTTPError as error:
        status = error.code
        try:
            raw = error.read()
        except Exception:
            raw = b""
    except Exception as error:  # transport failure/timeout: never store raw text
        transport_code = _transport_error_code(error)
    payload = None
    parse_failed = False
    if raw:
        try:
            payload = json.loads(raw.decode("utf-8"))
        except Exception:
            parse_failed = True
    # Timing ends only after body read AND JSON decode/failure handling so the
    # reported latency covers parsing exactly as documented.
    elapsed_ms = round((time.perf_counter() - started) * 1000.0, 3)
    if transport_code is not None:
        outcome, error_code, partial_code = "error", transport_code, None
    elif parse_failed and status == 200:
        outcome, error_code, partial_code = "error", "invalid_json", None
    else:
        outcome, error_code, partial_code = classify_response(
            status,
            payload,
            item["kind"],
            expected_pin,
            item.get("expected_symbol_id"),
        )
    return {
        "kind": item["kind"],
        "status": status,
        "outcome": outcome,
        "ms": elapsed_ms,
        "error_code": error_code,
        "partial_code": partial_code,
        "completed_at": time.perf_counter(),
    }


def summarize_records(records: list[dict], planned: int) -> dict:
    classes = {"success": 0, "busy": 0, "partial": 0, "error": 0}
    for record in records:
        classes[record["outcome"]] = classes.get(record["outcome"], 0) + 1
    by_kind: dict[str, list[float]] = {}
    for record in records:
        by_kind.setdefault(record["kind"], []).append(record["ms"])
    accounted = len(records)
    missing = max(0, planned - accounted)
    extra = max(0, accounted - planned)
    return {
        "planned_requests": planned,
        "accounted_requests": accounted,
        "missing_requests": missing,
        "extra_requests": extra,
        "total_requests": accounted,
        **classes,
        "latency": latency_summary([record["ms"] for record in records]),
        "by_kind": {
            kind: {"count": len(values), "latency": latency_summary(values)}
            for kind, values in sorted(by_kind.items())
        },
        "non_success": [
            {
                "phase": record.get("phase"),
                "kind": record["kind"],
                "status": record["status"],
                "outcome": record["outcome"],
                "error_code": record["error_code"],
                "partial_code": record["partial_code"],
            }
            for record in records
            if record["outcome"] != "success"
        ],
        "accounting_ok": missing == 0 and extra == 0,
    }


def run_queue(
    base_url: str,
    tasks: list[dict],
    concurrency: int,
    timeout: float,
    phase: str,
    expected_pin: str,
    worker_errors: list[dict],
) -> tuple[list[dict], int]:
    records: list[dict] = []
    lock = threading.Lock()
    work: queue.Queue[dict] = queue.Queue()
    for task in tasks:
        work.put(task)

    def worker() -> None:
        while True:
            try:
                item = work.get_nowait()
            except queue.Empty:
                return
            try:
                record = request_once(base_url, item, expected_pin, timeout)
                record["phase"] = phase
                with lock:
                    records.append(record)
            except Exception:
                with lock:
                    worker_errors.append(
                        {"phase": phase, "kind": item["kind"], "error_code": "worker_exception"}
                    )
                    records.append(
                        {
                            "phase": phase,
                            "kind": item["kind"],
                            "status": 0,
                            "outcome": "error",
                            "ms": 0.0,
                            "error_code": "worker_exception",
                            "partial_code": None,
                            "completed_at": time.perf_counter(),
                        }
                    )
            finally:
                work.task_done()

    threads = [threading.Thread(target=worker, daemon=True) for _ in range(concurrency)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    records.sort(key=lambda r: r["completed_at"])
    if len(records) != len(tasks):
        worker_errors.append(
            {"phase": phase, "kind": "mixed", "error_code": "accounting_mismatch"}
        )
    return records, len(tasks)


def health_snapshot(base_url: str, health_path: str, timeout: float, expected_pin: str) -> dict:
    """Sanitized health probe: fixed numeric/boolean fields only, never raw JSON."""
    result = {
        "ok": False,
        "error_code": None,
        "ready": None,
        "failed_checks_empty": False,
        "snapshot_id_matches": False,
        "active_jobs": None,
        "available_workers": None,
        "overloaded": None,
    }
    try:
        with urllib.request.urlopen(base_url.rstrip("/") + health_path, timeout=timeout) as response:
            status = response.status
            raw = response.read()
    except urllib.error.HTTPError as error:
        result["error_code"] = "health_http_status"
        return result
    except Exception as error:
        result["error_code"] = _transport_error_code(error)
        return result
    if status != 200:
        result["error_code"] = "health_http_status"
        return result
    try:
        payload = json.loads(raw.decode("utf-8"))
    except Exception:
        result["error_code"] = "health_invalid_json"
        return result
    if not isinstance(payload, dict):
        result["error_code"] = "health_invalid_payload"
        return result
    ready = payload.get("ready")
    failed_checks = payload.get("failed_checks")
    result["ready"] = ready if isinstance(ready, bool) else None
    result["failed_checks_empty"] = isinstance(failed_checks, list) and len(failed_checks) == 0
    result["snapshot_id_matches"] = payload.get("snapshot_id") == expected_pin
    result["active_jobs"] = payload.get("active_jobs") if _is_int(payload.get("active_jobs")) else None
    result["available_workers"] = (
        payload.get("available_workers") if _is_int(payload.get("available_workers")) else None
    )
    result["overloaded"] = payload.get("overloaded") if isinstance(payload.get("overloaded"), bool) else None
    if result["ready"] is not True:
        result["error_code"] = "health_unready"
    elif not result["failed_checks_empty"]:
        result["error_code"] = "health_failed_checks"
    elif not result["snapshot_id_matches"]:
        result["error_code"] = "health_pin_mismatch"
    else:
        result["ok"] = True
    return result


def _safe_latency(latency: object) -> dict:
    source = latency if isinstance(latency, dict) else {}
    result = {}
    for key in LATENCY_KEYS:
        value = source.get(key)
        if key == "count":
            result[key] = value if _is_int(value) else 0
        else:
            result[key] = value if isinstance(value, (int, float)) and not isinstance(value, bool) else None
    return result


def build_public_summary(raw: dict) -> dict:
    """Default-deny public projection: only explicitly listed fields survive.

    Nothing is copied from the raw report as a whole; arbitrary extra fields,
    labels, paths, snapshot IDs, exception text, health JSON and free-form
    strings can never enter this output.
    """
    raw_phases = raw.get("phases") if isinstance(raw.get("phases"), dict) else {}
    phases: dict[str, dict] = {}
    for phase_name in ALLOWED_PHASES:
        phase = raw_phases.get(phase_name)
        if not isinstance(phase, dict):
            continue
        projected: dict = {}
        for key in (
            "total_requests",
            "planned_requests",
            "accounted_requests",
            "missing_requests",
            "extra_requests",
            "success",
            "busy",
            "partial",
            "error",
        ):
            value = phase.get(key)
            projected[key] = value if _is_int(value) else 0
        projected["latency_ms"] = _safe_latency(phase.get("latency"))
        raw_kinds = phase.get("by_kind") if isinstance(phase.get("by_kind"), dict) else {}
        by_kind: dict[str, dict] = {}
        for kind in ("tree", "file", "xref", "refs", "search"):
            kind_data = raw_kinds.get(kind)
            if not isinstance(kind_data, dict):
                continue
            by_kind[kind] = {
                "count": kind_data.get("count") if _is_int(kind_data.get("count")) else 0,
                "latency_ms": _safe_latency(kind_data.get("latency")),
            }
        projected["by_kind"] = by_kind
        phases[phase_name] = projected

    overlap_raw = raw.get("mixed_overlap")
    overlap = None
    if isinstance(overlap_raw, dict):
        overlap = {}
        for key in (
            "light_window_ms",
            "heavy_completed_before_light",
            "heavy_completed_during_light",
            "heavy_completed_after_light",
            "heavy_total",
        ):
            value = overlap_raw.get(key)
            overlap[key] = (
                value
                if isinstance(value, (int, float)) and not isinstance(value, bool)
                else None
            )

    health_raw = raw.get("mixed_health")
    mixed_health = None
    if isinstance(health_raw, dict):
        mixed_health = {}
        for key in (
            "samples",
            "active_jobs_max",
            "available_workers_min",
            "overloaded_samples",
            "ready_false_samples",
        ):
            value = health_raw.get(key)
            mixed_health[key] = value if _is_int(value) else None

    health_after_raw = raw.get("health_after")
    health_after_ok = bool(
        isinstance(health_after_raw, dict) and health_after_raw.get("ok") is True
    )
    return {
        "schema_version": 1,
        "tool": TOOL,
        "visibility": VISIBILITY_PUBLIC,
        "status": raw.get("status") if raw.get("status") in ("passed", "failed") else "failed",
        "accounting_ok": bool(raw.get("accounting_ok")),
        "worker_error_count": len(raw.get("worker_errors") or []),
        "health_after_ok": health_after_ok,
        "phases": phases,
        "mixed_overlap": overlap,
        "mixed_health": mixed_health,
    }


def write_report(path: Path, payload: dict) -> bool:
    """Write a report; never expose exception text or paths to stderr/stdout."""
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(
            json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8"
        )
        return True
    except OSError:
        return False


def _positive_int(text: str) -> int:
    try:
        value = int(text)
    except Exception:
        raise argparse.ArgumentTypeError("must be a positive integer") from None
    if value <= 0:
        raise argparse.ArgumentTypeError("must be a positive integer")
    return value


def _positive_float(text: str) -> float:
    try:
        value = float(text)
    except Exception:
        raise argparse.ArgumentTypeError("must be a positive number") from None
    if not math.isfinite(value) or value <= 0:
        raise argparse.ArgumentTypeError("must be a positive number")
    return value


def _phase_passed(phase: dict) -> bool:
    return (
        phase.get("accounting_ok") is True
        and _is_int(phase.get("planned_requests"))
        and phase["planned_requests"] > 0
        and phase.get("accounted_requests") == phase["planned_requests"]
        and phase.get("missing_requests") == 0
        and phase.get("extra_requests") == 0
        and phase.get("total_requests") == phase["planned_requests"]
        and phase.get("success") == phase["planned_requests"]
        and phase.get("busy") == 0
        and phase.get("partial") == 0
        and phase.get("error") == 0
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base-url", required=True)
    parser.add_argument("--config", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path, help="raw private report (authorized environment only)")
    parser.add_argument("--public-out", required=True, type=Path, help="public-safe whitelisted summary")
    parser.add_argument("--timeout", type=_positive_float, default=30.0)
    parser.add_argument("--light-rounds", type=_positive_int, default=5)
    parser.add_argument("--heavy-rounds", type=_positive_int, default=5)
    parser.add_argument("--recovery-rounds", type=_positive_int, default=5)
    parser.add_argument("--mixed-light-rounds", type=_positive_int, default=5)
    parser.add_argument("--light-concurrency", type=_positive_int, default=1)
    parser.add_argument("--heavy-concurrency", type=_positive_int, default=1)
    parser.add_argument("--mixed-light-concurrency", type=_positive_int, default=1)
    parser.add_argument("--mixed-heavy-concurrency", type=_positive_int, default=4)
    parser.add_argument("--health-interval-ms", type=_positive_float, default=20.0)
    args = parser.parse_args()

    try:
        config = load_config(args.config)
    except ConfigError as error:
        print(f"config error: {error}", file=sys.stderr)
        return 2

    base_url = args.base_url
    expected_pin = config["expected_snapshot_id"]
    light = config["light"]
    heavy = config["heavy"]
    health_path = config["health_path"]
    worker_errors: list[dict] = []

    # Warmup: fixed brief pass, not counted in statistics.
    for item in light[: min(len(light), 8)] + heavy[: min(len(heavy), 2)]:
        request_once(base_url, item, expected_pin, args.timeout)

    phases: dict[str, dict] = {}

    light_tasks = [item for _ in range(args.light_rounds) for item in light]
    light_records, light_planned = run_queue(
        base_url,
        light_tasks,
        args.light_concurrency,
        args.timeout,
        "light_alone",
        expected_pin,
        worker_errors,
    )
    phases["light_alone"] = summarize_records(light_records, light_planned)

    heavy_tasks = [item for _ in range(args.heavy_rounds) for item in heavy]
    heavy_records, heavy_planned = run_queue(
        base_url,
        heavy_tasks,
        args.heavy_concurrency,
        args.timeout,
        "heavy_alone",
        expected_pin,
        worker_errors,
    )
    phases["heavy_alone"] = summarize_records(heavy_records, heavy_planned)

    mixed_light_tasks = [
        item for _ in range(args.mixed_light_rounds) for item in light
    ]
    mixed_heavy_records: list[dict] = []
    mixed_health: list[dict] = []
    stop_heavy = threading.Event()
    heavy_started = threading.Event()
    heavy_lock = threading.Lock()
    mixed_window_start = 0.0
    mixed_window_end = 0.0

    def heavy_worker() -> None:
        index = 0
        while not stop_heavy.is_set():
            item = heavy[index % len(heavy)]
            index += 1
            heavy_started.set()
            try:
                record = request_once(base_url, item, expected_pin, args.timeout)
                record["phase"] = "mixed_heavy"
                with heavy_lock:
                    mixed_heavy_records.append(record)
            except Exception:
                with heavy_lock:
                    worker_errors.append(
                        {"phase": "mixed_heavy", "kind": item["kind"], "error_code": "worker_exception"}
                    )
            time.sleep(0.001)

    def health_worker() -> None:
        interval = args.health_interval_ms / 1000.0
        while not stop_heavy.is_set():
            mixed_health.append(
                health_snapshot(base_url, health_path, args.timeout, expected_pin)
            )
            time.sleep(interval)

    health_thread = threading.Thread(target=health_worker, daemon=True)
    health_thread.start()
    heavy_threads = [
        threading.Thread(target=heavy_worker, daemon=True)
        for _ in range(args.mixed_heavy_concurrency)
    ]
    for thread in heavy_threads:
        thread.start()
    heavy_started.wait(timeout=5.0)
    time.sleep(0.05)
    mixed_window_start = time.perf_counter()
    mixed_light_records, mixed_light_planned = run_queue(
        base_url,
        mixed_light_tasks,
        args.mixed_light_concurrency,
        args.timeout,
        "mixed_light",
        expected_pin,
        worker_errors,
    )
    mixed_window_end = time.perf_counter()
    stop_heavy.set()
    for thread in heavy_threads:
        thread.join()
    health_thread.join(timeout=2.0)
    phases["mixed_light"] = summarize_records(mixed_light_records, mixed_light_planned)
    if mixed_heavy_records:
        phases["mixed_heavy"] = summarize_records(
            sorted(mixed_heavy_records, key=lambda r: r["completed_at"]),
            len(mixed_heavy_records),
        )
    else:
        worker_errors.append(
            {"phase": "mixed_heavy", "kind": "search", "error_code": "mixed_heavy_no_samples"}
        )
        phases["mixed_heavy"] = summarize_records([], 1)
    before = sum(1 for r in mixed_heavy_records if r["completed_at"] < mixed_window_start)
    during = sum(
        1
        for r in mixed_heavy_records
        if mixed_window_start <= r["completed_at"] <= mixed_window_end
    )
    after = sum(1 for r in mixed_heavy_records if r["completed_at"] > mixed_window_end)
    mixed_overlap = {
        "light_window_ms": round((mixed_window_end - mixed_window_start) * 1000.0, 3),
        "heavy_completed_before_light": before,
        "heavy_completed_during_light": during,
        "heavy_completed_after_light": after,
        "heavy_total": len(mixed_heavy_records),
    }

    recovery_tasks = [item for _ in range(args.recovery_rounds) for item in light]
    recovery_records, recovery_planned = run_queue(
        base_url,
        recovery_tasks,
        args.light_concurrency,
        args.timeout,
        "recovery",
        expected_pin,
        worker_errors,
    )
    phases["recovery"] = summarize_records(recovery_records, recovery_planned)

    health_after = health_snapshot(base_url, health_path, args.timeout, expected_pin)

    mixed_health_summary = None
    if mixed_health:
        active_values = [
            sample["active_jobs"]
            for sample in mixed_health
            if _is_int(sample.get("active_jobs"))
        ]
        available_values = [
            sample["available_workers"]
            for sample in mixed_health
            if _is_int(sample.get("available_workers"))
        ]
        mixed_health_summary = {
            "samples": len(mixed_health),
            "active_jobs_max": max(active_values) if active_values else None,
            "available_workers_min": min(available_values) if available_values else None,
            "overloaded_samples": sum(
                1 for sample in mixed_health if sample.get("overloaded") is True
            ),
            "ready_false_samples": sum(
                1 for sample in mixed_health if sample.get("ok") is not True
            ),
        }

    all_phases_present_and_passed = all(
        name in phases and _phase_passed(phases[name]) for name in ALLOWED_PHASES
    )
    accounting_ok = all(
        phase.get("accounting_ok") is True and phase.get("planned_requests", 0) > 0
        for phase in phases.values()
    ) and not worker_errors
    passed = all_phases_present_and_passed and accounting_ok and health_after.get("ok") is True
    raw_summary = {
        "schema_version": 1,
        "tool": TOOL,
        "visibility": VISIBILITY_RAW,
        "status": "passed" if passed else "failed",
        "accounting_ok": accounting_ok,
        "worker_errors": worker_errors,
        "phases": phases,
        "mixed_overlap": mixed_overlap,
        "mixed_health": mixed_health_summary,
        "health_after": health_after,
    }
    public_summary = build_public_summary(raw_summary)
    if not write_report(args.out, raw_summary):
        print("report_write_failed", file=sys.stderr)
        return 1
    if not write_report(args.public_out, public_summary):
        print("report_write_failed", file=sys.stderr)
        return 1
    print(json.dumps(public_summary, indent=2, sort_keys=True))
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
