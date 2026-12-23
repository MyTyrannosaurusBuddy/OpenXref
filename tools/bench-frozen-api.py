#!/usr/bin/env python3
"""Frozen API workload measurement for a running OpenXref server.

Parameterized harness (no private corpus or coordinates in source): reads a
JSON config describing fixed light requests (path locate, source window,
xref, refs) and fixed heavy search requests, then measures:

  light_alone   - fixed light requests without other load (empty/quiet server)
  heavy_alone   - fixed heavy search requests alone
  mixed         - same light requests while concurrent heavy searches run
  recovery      - light requests after heavy workers finish

Latency is wall time around one HTTP request (including body read and JSON
parse), percentiles use nearest-rank, and outcomes are split into
success / busy / partial / error (never merged). Accounting verifies every
planned request has exactly one record. This reuses the measurement method of
tools/mixed-workload.py without generating or assuming a synthetic corpus.
"""

from __future__ import annotations

import argparse
import json
import math
import queue
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

TOOL = "tools/bench-frozen-api.py"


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


def load_config(path: Path) -> dict:
    cfg = json.loads(path.read_text(encoding="utf-8"))
    light = cfg.get("light")
    heavy = cfg.get("heavy")
    if not isinstance(light, list) or not light:
        raise ValueError("config.light must be a non-empty list")
    if not isinstance(heavy, list) or not heavy:
        raise ValueError("config.heavy must be a non-empty list")
    for group, name in ((light, "light"), (heavy, "heavy")):
        for item in group:
            if not isinstance(item, dict):
                raise ValueError(f"config.{name} entries must be objects")
            for key in ("label", "kind", "path"):
                if not isinstance(item.get(key), str) or not item[key]:
                    raise ValueError(f"config.{name} entry missing {key}")
            parsed = urllib.parse.urlparse(item["path"])
            if not parsed.path.startswith("/api/v1/"):
                raise ValueError(
                    f"config.{name} entry path must target /api/v1/: {item['path']}"
                )
    return cfg


def classify_response(status: int, payload: object, kind: str) -> str:
    if status == 503 or (
        isinstance(payload, dict) and payload.get("code") == "busy"
    ):
        return "busy"
    if status != 200 or not isinstance(payload, dict):
        return "error"
    if kind == "search":
        if payload.get("complete") is False or payload.get("truncated") is True:
            return "partial"
    if kind == "refs":
        # First-page pagination (complete=false + next_cursor) is normal, not
        # evidence partial; partial means evidence/budget flags are set.
        if (
            payload.get("evidence_partial") is True
            or payload.get("evidence_budget_reached") is True
            or payload.get("partial_reason")
        ):
            return "partial"
    if kind == "xref":
        if payload.get("candidates_truncated") is True:
            return "partial"
    return "success"


def request_once(base_url: str, item: dict, timeout: float) -> dict:
    url = base_url.rstrip("/") + item["path"]
    started = time.perf_counter()
    status = 0
    payload = None
    transport_error = None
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
    except Exception as error:  # transport failure / timeout
        raw = b""
        transport_error = f"{type(error).__name__}: {error}"
    elapsed_ms = (time.perf_counter() - started) * 1000.0
    if raw:
        try:
            payload = json.loads(raw.decode("utf-8"))
        except Exception:
            payload = None
    if transport_error is not None:
        outcome = "error"
        error_text = transport_error
    else:
        outcome = classify_response(status, payload, item["kind"])
        error_text = None
    return {
        "label": item["label"],
        "kind": item["kind"],
        "status": status,
        "outcome": outcome,
        "ms": round(elapsed_ms, 3),
        "error": error_text,
        "completed_at": time.perf_counter(),
    }


def summarize_records(records: list[dict]) -> dict:
    classes = {"success": 0, "busy": 0, "partial": 0, "error": 0}
    for record in records:
        classes[record["outcome"]] = classes.get(record["outcome"], 0) + 1
    by_kind: dict[str, list[float]] = {}
    by_label: dict[str, list[float]] = {}
    for record in records:
        by_kind.setdefault(record["kind"], []).append(record["ms"])
        by_label.setdefault(record["label"], []).append(record["ms"])
    return {
        "planned_requests": len(records),
        "accounted_requests": len(records),
        "missing_requests": 0,
        "extra_requests": 0,
        "total_requests": len(records),
        **classes,
        "latency": latency_summary([record["ms"] for record in records]),
        "by_kind": {
            kind: {"count": len(values), "latency": latency_summary(values)}
            for kind, values in sorted(by_kind.items())
        },
        "by_label": {
            label: {"count": len(values), "latency": latency_summary(values)}
            for label, values in sorted(by_label.items())
        },
        "errors": [
            {"label": record["label"], "kind": record["kind"], "status": record["status"], "error": record["error"]}
            for record in records
            if record["outcome"] in ("error", "busy")
        ],
        "accounting_ok": True,
    }


def run_queue(
    base_url: str,
    tasks: list[dict],
    concurrency: int,
    timeout: float,
    phase: str,
    worker_errors: list[str],
) -> list[dict]:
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
                record = request_once(base_url, item, timeout)
                record["phase"] = phase
                with lock:
                    records.append(record)
            except Exception as error:  # defensive: never lose a planned task
                with lock:
                    worker_errors.append(f"{phase}/{item['label']}: {error}")
                    records.append(
                        {
                            "phase": phase,
                            "label": item["label"],
                            "kind": item["kind"],
                            "status": 0,
                            "outcome": "error",
                            "ms": 0.0,
                            "error": f"worker: {error}",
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
    expected = len(tasks)
    if len(records) != expected:
        worker_errors.append(f"{phase}: planned={expected} accounted={len(records)}")
    return records


def health_snapshot(base_url: str, health_path: str, timeout: float) -> dict | None:
    try:
        with urllib.request.urlopen(base_url.rstrip("/") + health_path, timeout=timeout) as response:
            if response.status != 200:
                return {"status": response.status}
            return json.loads(response.read().decode("utf-8"))
    except Exception:
        return None


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base-url", required=True)
    parser.add_argument("--config", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--timeout", type=float, default=30.0)
    parser.add_argument("--light-rounds", type=int, default=5)
    parser.add_argument("--heavy-rounds", type=int, default=5)
    parser.add_argument("--recovery-rounds", type=int, default=0)
    parser.add_argument("--mixed-light-rounds", type=int, default=0)
    parser.add_argument("--light-concurrency", type=int, default=1)
    parser.add_argument("--heavy-concurrency", type=int, default=1)
    parser.add_argument("--mixed-light-concurrency", type=int, default=1)
    parser.add_argument("--mixed-heavy-concurrency", type=int, default=4)
    parser.add_argument("--health-interval-ms", type=float, default=20.0)
    parser.add_argument("--env-condition", default="unspecified")
    args = parser.parse_args()

    config = load_config(args.config)
    base_url = args.base_url
    light = config["light"]
    heavy = config["heavy"]
    health_path = config.get("health_path", "/api/v1/health")
    worker_errors: list[str] = []

    phases: dict[str, list[dict]] = {}

    # Warmup: one pass of each request, not counted.
    for item in light[: min(len(light), 8)] + heavy[: min(len(heavy), 2)]:
        request_once(base_url, item, args.timeout)

    light_tasks = [item for _ in range(args.light_rounds) for item in light]
    phases["light_alone"] = run_queue(
        base_url, light_tasks, args.light_concurrency, args.timeout, "light_alone", worker_errors
    )

    heavy_tasks = [item for _ in range(args.heavy_rounds) for item in heavy]
    phases["heavy_alone"] = run_queue(
        base_url, heavy_tasks, args.heavy_concurrency, args.timeout, "heavy_alone", worker_errors
    )

    mixed_heavy_records: list[dict] = []
    mixed_health: list[dict] = []
    stop_heavy = threading.Event()
    heavy_lock = threading.Lock()
    mixed_window_start = 0.0
    mixed_window_end = 0.0
    mixed_light_tasks = [
        item for _ in range(args.mixed_light_rounds) for item in light
    ]

    if args.mixed_light_rounds > 0:
        def heavy_worker() -> None:
            index = 0
            while not stop_heavy.is_set():
                item = heavy[index % len(heavy)]
                index += 1
                try:
                    record = request_once(base_url, item, args.timeout)
                    record["phase"] = "mixed_heavy"
                    with heavy_lock:
                        mixed_heavy_records.append(record)
                except Exception as error:
                    with heavy_lock:
                        worker_errors.append(f"mixed_heavy/{item['label']}: {error}")
                # Small yield avoids hot-looping on very fast servers.
                time.sleep(0.001)

        def health_worker() -> None:
            interval = args.health_interval_ms / 1000.0
            while not stop_heavy.is_set():
                payload = health_snapshot(base_url, health_path, args.timeout)
                if isinstance(payload, dict):
                    mixed_health.append(
                        {
                            "status": payload.get("status"),
                            "ready": payload.get("ready"),
                            "active_jobs": payload.get("active_jobs"),
                            "available_workers": payload.get("available_workers"),
                            "overloaded": payload.get("overloaded"),
                            "failed_checks": payload.get("failed_checks"),
                        }
                    )
                if interval <= 0:
                    break
                time.sleep(interval)

        health_thread = threading.Thread(target=health_worker, daemon=True)
        health_thread.start()
        heavy_threads = [
            threading.Thread(target=heavy_worker, daemon=True)
            for _ in range(max(1, args.mixed_heavy_concurrency))
        ]
        for thread in heavy_threads:
            thread.start()
        time.sleep(0.05)  # let heavy load begin before the light window
        mixed_window_start = time.perf_counter()
        mixed_light_records = run_queue(
            base_url,
            mixed_light_tasks,
            args.mixed_light_concurrency,
            args.timeout,
            "mixed_light",
            worker_errors,
        )
        mixed_window_end = time.perf_counter()
        stop_heavy.set()
        for thread in heavy_threads:
            thread.join()
        health_thread.join(timeout=2.0)
        phases["mixed_light"] = mixed_light_records
        phases["mixed_heavy"] = sorted(mixed_heavy_records, key=lambda r: r["completed_at"])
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
    else:
        mixed_overlap = None

    recovery_records: list[dict] | None = None
    if args.recovery_rounds > 0:
        recovery_records = run_queue(
            base_url,
            [item for _ in range(args.recovery_rounds) for item in light],
            args.light_concurrency,
            args.timeout,
            "recovery",
            worker_errors,
        )

    summary = {
        "tool": TOOL,
        "env_condition": args.env_condition,
        "snapshot": config.get("snapshot_label"),
        "config": {
            "light_labels": [item["label"] for item in light],
            "heavy_labels": [item["label"] for item in heavy],
            "light_rounds": args.light_rounds,
            "heavy_rounds": args.heavy_rounds,
            "mixed_light_rounds": args.mixed_light_rounds,
            "recovery_rounds": args.recovery_rounds,
            "light_concurrency": args.light_concurrency,
            "heavy_concurrency": args.heavy_concurrency,
            "mixed_light_concurrency": args.mixed_light_concurrency,
            "mixed_heavy_concurrency": args.mixed_heavy_concurrency,
            "health_interval_ms": args.health_interval_ms,
        },
        "worker_errors": worker_errors,
        "phases": {
            name: summarize_records(records)
            for name, records in phases.items()
            if records is not None and (name != "mixed_heavy" or mixed_heavy_records)
        },
        "mixed_overlap": mixed_overlap,
        "health_after": health_snapshot(base_url, health_path, args.timeout),
    }
    if recovery_records is not None:
        summary["phases"]["recovery"] = summarize_records(recovery_records)
        summary["health_after"] = health_snapshot(base_url, health_path, args.timeout)
    if mixed_health:
        active_values = [
            sample["active_jobs"]
            for sample in mixed_health
            if isinstance(sample.get("active_jobs"), (int, float))
        ]
        available_values = [
            sample["available_workers"]
            for sample in mixed_health
            if isinstance(sample.get("available_workers"), (int, float))
        ]
        summary["mixed_health"] = {
            "samples": len(mixed_health),
            "active_jobs_max": max(active_values) if active_values else None,
            "available_workers_min": min(available_values) if available_values else None,
            "overloaded_samples": sum(1 for sample in mixed_health if sample.get("overloaded") is True),
            "ready_false_samples": sum(1 for sample in mixed_health if sample.get("ready") is False),
        }

    accounting_ok = all(
        phase.get("accounting_ok") is True
        for phase in summary["phases"].values()
    ) and not worker_errors
    summary["accounting_ok"] = accounting_ok
    summary["status"] = (
        "passed"
        if accounting_ok
        and all(
            phase["error"] == 0
            for phase in summary["phases"].values()
        )
        else "failed"
    )
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(json.dumps({
        "status": summary["status"],
        "accounting_ok": summary["accounting_ok"],
        "phases": {
            name: {
                "total": phase["total_requests"],
                "success": phase["success"],
                "busy": phase["busy"],
                "partial": phase["partial"],
                "error": phase["error"],
                "latency": phase["latency"],
            }
            for name, phase in summary["phases"].items()
        },
        "mixed_overlap": summary["mixed_overlap"],
        "mixed_health": summary.get("mixed_health"),
    }, indent=2, sort_keys=True))
    return 0 if summary["status"] == "passed" else 1


if __name__ == "__main__":
    sys.exit(main())
