#!/usr/bin/env python3
"""Local mixed-workload baseline for OpenXref (#36).

Starts an isolated local `xref serve` over a fixed small generated corpus and
compares light file/xref requests alone, mixed with heavier full-text searches,
and after the heavy load is removed. This is a baseline measurement harness,
not an absolute latency gate and not an online test.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import re
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import Counter
from pathlib import Path

TOOL = "tools/mixed-workload.py"
GENERATOR_VERSION = 1
DEFAULT_SEED = 20261216
DEFAULT_HEAVY_QUERY = "/worker_[0-9]+_[0-9]+/"


class HarnessFailure(Exception):
    """Failure carrying optional manifest/results for a machine-readable report."""

    def __init__(
        self,
        message: str,
        manifest: dict | None = None,
        results: dict | None = None,
    ):
        super().__init__(message)
        self.manifest = manifest
        self.results = results


def content_for(index: int, lines_per_file: int, seed: int) -> str:
    h = hashlib.sha256(f"{seed}:{index}".encode()).digest()
    value = int.from_bytes(h[:4], "little") % 97
    lines = [
        "/* deterministic mixed workload corpus file */",
        f"int helper_{index:04d}(int x) {{ return x + {value}; }}",
        f"int caller_{index:04d}(int x) {{ return helper_{index:04d}(x) + {value}; }}",
    ]
    n = len(lines)
    while len(lines) < max(lines_per_file, 4):
        n += 1
        lines.append(
            f"int worker_{index:04d}_{n:02d}(int x) {{ return x + {value} + {n}; }} /* hot_signal */"
        )
    return "\n".join(lines) + "\n"


def generate_corpus(root: Path, files: int, lines_per_file: int, seed: int) -> dict:
    src = root / "src"
    src.mkdir(parents=True, exist_ok=True)
    total_bytes = 0
    digest = hashlib.sha256()
    for index in range(files):
        rel = f"src/file_{index:04d}.c"
        data = content_for(index, lines_per_file, seed).encode("utf-8")
        path = root / rel
        path.write_bytes(data)
        total_bytes += len(data)
        digest.update(rel.encode())
        digest.update(b"\0")
        digest.update(hashlib.sha256(data).digest())
    return {
        "files": files,
        "lines_per_file": max(lines_per_file, 4),
        "bytes": total_bytes,
        "digest_sha256": digest.hexdigest(),
        "generator": TOOL,
        "generator_version": GENERATOR_VERSION,
        "seed": seed,
    }


def percentile(values: list[float], p: float) -> float | None:
    if not values:
        return None
    ordered = sorted(values)
    rank = max(0, min(len(ordered) - 1, int(-(-p * len(ordered) // 1)) - 1))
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


def classify_response(status: int, payload: object, endpoint: str) -> str:
    if status == 503 or (
        isinstance(payload, dict) and payload.get("code") == "busy"
    ):
        return "busy"
    if status != 200 or not isinstance(payload, dict):
        return "error"
    if endpoint in ("search", "spans"):
        if payload.get("complete") is False or payload.get("truncated") is True:
            return "partial"
        if endpoint == "spans" and (
            payload.get("spans_truncated") is True
            or payload.get("includes_truncated") is True
        ):
            return "partial"
    return "success"


def endpoint_kind(path: str) -> str:
    parsed = urllib.parse.urlparse(path)
    if parsed.path == "/api/v1/file":
        return "file"
    if parsed.path == "/api/v1/xref":
        return "xref"
    if parsed.path == "/api/v1/search":
        return "search"
    if parsed.path == "/api/v1/xref/spans":
        return "spans"
    if parsed.path == "/api/v1/health":
        return "health"
    return "other"


def http_json(port: int, path: str, timeout: float = 20.0) -> dict:
    url = f"http://127.0.0.1:{port}{path}"
    started = time.perf_counter()
    status = 0
    body = b""
    error = None
    try:
        with urllib.request.urlopen(url, timeout=timeout) as response:
            status = response.status
            body = response.read()
    except urllib.error.HTTPError as http_error:
        status = http_error.code
        try:
            body = http_error.read()
        except Exception as exc:  # noqa: BLE001 - read failure is an explicit error
            error = f"{type(exc).__name__}: {exc}"
        finally:
            try:
                http_error.close()
            except Exception:  # noqa: BLE001
                pass
    except Exception as exc:  # noqa: BLE001 - recorded as an explicit error
        error = f"{type(exc).__name__}: {exc}"
    elapsed_ms = (time.perf_counter() - started) * 1000.0
    payload = None
    if error is None:
        try:
            payload = json.loads(body)
        except Exception as exc:  # noqa: BLE001
            error = f"invalid JSON response: {exc}"
    return {
        "status": status,
        "elapsed_ms": elapsed_ms,
        "payload": payload,
        "error": error,
        "body_bytes": len(body),
    }


def summarize_results(records: list[dict]) -> dict:
    counts = Counter(r["outcome"] for r in records)
    errors = Counter(r["kind"] for r in records if r["outcome"] == "error")
    latencies = [r["elapsed_ms"] for r in records]
    by_kind = {}
    for kind in sorted({r["kind"] for r in records}):
        subset = [r for r in records if r["kind"] == kind]
        by_kind[kind] = {
            "requests": len(subset),
            "counts": dict(sorted(Counter(r["outcome"] for r in subset).items())),
            "latency_ms": latency_summary([r["elapsed_ms"] for r in subset]),
        }
    return {
        "requests": len(records),
        "counts": {
            "success": counts.get("success", 0),
            "busy": counts.get("busy", 0),
            "partial": counts.get("partial", 0),
            "error": counts.get("error", 0),
        },
        "error_kinds": dict(sorted(errors.items())),
        "latency_ms": latency_summary(latencies),
        "by_endpoint": by_kind,
        "error_samples": [
            r["error"] for r in records if r["outcome"] == "error" and r.get("error")
        ][:5],
    }


def accounting_for(
    planned_endpoints: list[tuple[str, str]],
    records: list[dict],
    worker_errors: list[str],
) -> dict:
    planned_by_kind = Counter(kind for kind, _ in planned_endpoints)
    accounted_by_kind = Counter(record.get("kind", "unknown") for record in records)
    missing_by_kind = {
        kind: max(0, planned_by_kind.get(kind, 0) - accounted_by_kind.get(kind, 0))
        for kind in sorted(planned_by_kind)
    }
    extra_by_kind = {
        kind: max(0, accounted_by_kind.get(kind, 0) - planned_by_kind.get(kind, 0))
        for kind in sorted(accounted_by_kind)
    }
    planned = len(planned_endpoints)
    accounted = len(records)
    return {
        "planned_requests": planned,
        "accounted_requests": accounted,
        "missing_requests": planned - accounted if planned > accounted else 0,
        "extra_requests": accounted - planned if accounted > planned else 0,
        "planned_by_endpoint": dict(sorted(planned_by_kind.items())),
        "accounted_by_endpoint": dict(sorted(accounted_by_kind.items())),
        "missing_by_endpoint": missing_by_kind,
        "extra_by_endpoint": extra_by_kind,
        "worker_errors": list(worker_errors),
    }


def accounting_problems(accounting: dict) -> list[str]:
    problems = []
    if accounting["accounted_requests"] != accounting["planned_requests"]:
        problems.append(
            f"planned {accounting['planned_requests']} but accounted "
            f"{accounting['accounted_requests']} requests"
        )
    if accounting["missing_requests"] or any(
        v for v in accounting["missing_by_endpoint"].values()
    ):
        problems.append(
            f"missing requests: {accounting['missing_by_endpoint']}"
        )
    if accounting["extra_requests"] or any(
        v for v in accounting["extra_by_endpoint"].values()
    ):
        problems.append(f"extra requests: {accounting['extra_by_endpoint']}")
    if accounting["worker_errors"]:
        problems.append(
            f"{len(accounting['worker_errors'])} worker exception(s)"
        )
    return problems


def make_record(kind: str, result: dict) -> dict:
    outcome = "error"
    if result["error"] is None:
        outcome = classify_response(
            result["status"], result["payload"], kind
        )
    return {
        "kind": kind,
        "outcome": outcome,
        "status": result["status"],
        "elapsed_ms": result["elapsed_ms"],
        "error": result["error"],
    }


def light_endpoints(files: int, requests: int) -> list[tuple[str, str]]:
    paths = []
    count = max(1, min(files, 32))
    for i in range(requests):
        file_index = i % count
        path = f"src/file_{file_index:04d}.c"
        if i % 2 == 0:
            query = urllib.parse.urlencode(
                {"path": path, "start_line": 0, "end_line": 40}
            )
            paths.append(("file", f"/api/v1/file?{query}"))
        else:
            query = urllib.parse.urlencode(
                {"path": path, "line": 1, "character": 4}
            )
            paths.append(("xref", f"/api/v1/xref?{query}"))
    return paths


def run_light_phase(
    port: int, endpoints: list[tuple[str, str]], concurrency: int
) -> dict:
    records: list[dict] = []
    worker_errors: list[str] = []
    lock = threading.Lock()
    cursor = 0
    barrier = threading.Barrier(concurrency + 1)

    def worker() -> None:
        nonlocal cursor
        barrier.wait()
        while True:
            with lock:
                if cursor >= len(endpoints):
                    return
                kind, path = endpoints[cursor]
                cursor += 1
            try:
                result = http_json(port, path)
                record = make_record(kind, result)
                if (
                    kind == "xref"
                    and result["error"] is None
                    and isinstance(result["payload"], dict)
                ):
                    record["xref_status"] = result["payload"].get("status")
            except Exception as exc:  # noqa: BLE001 - worker failures are counted
                message = f"{kind} {path}: {type(exc).__name__}: {exc}"
                with lock:
                    worker_errors.append(message)
                record = {
                    "kind": kind,
                    "outcome": "error",
                    "status": 0,
                    "elapsed_ms": 0.0,
                    "error": f"worker exception: {type(exc).__name__}: {exc}",
                }
            with lock:
                records.append(record)

    threads = [threading.Thread(target=worker, daemon=True) for _ in range(concurrency)]
    for thread in threads:
        thread.start()
    barrier.wait()
    for thread in threads:
        thread.join()
    summary = summarize_results(records)
    xref_statuses = Counter(
        r.get("xref_status")
        for r in records
        if r["kind"] == "xref" and r.get("xref_status") is not None
    )
    summary["xref_resolution_statuses"] = dict(sorted(xref_statuses.items()))
    summary.update(accounting_for(endpoints, records, worker_errors))
    return summary


def health_snapshot(port: int) -> dict:
    result = http_json(port, "/api/v1/health", timeout=5.0)
    if result["error"] or result["status"] != 200 or not isinstance(result["payload"], dict):
        raise RuntimeError(
            f"health request failed: status={result['status']} error={result['error']}"
        )
    return result["payload"]


def run_mixed_phase(
    port: int,
    endpoints: list[tuple[str, str]],
    light_concurrency: int,
    heavy_concurrency: int,
    heavy_query: str,
    heavy_limit: int,
) -> tuple[dict, dict, dict]:
    heavy_path = "/api/v1/search?" + urllib.parse.urlencode(
        {"q": heavy_query, "limit": heavy_limit}
    )
    heavy_records: list[dict] = []
    heavy_worker_errors: list[str] = []
    heavy_lock = threading.Lock()
    stop = threading.Event()
    started = threading.Event()
    first_completed = threading.Event()
    barrier = threading.Barrier(heavy_concurrency + 1)
    sampler = {
        "samples": 0,
        "max_active_jobs": 0,
        "min_available_workers": None,
        "overloaded_samples": 0,
    }

    def heavy_worker() -> None:
        barrier.wait()
        started.set()
        while not stop.is_set():
            try:
                result = http_json(port, heavy_path)
                record = make_record("search", result)
            except Exception as exc:  # noqa: BLE001 - worker failures are counted
                message = f"search {heavy_path}: {type(exc).__name__}: {exc}"
                with heavy_lock:
                    heavy_worker_errors.append(message)
                record = {
                    "kind": "search",
                    "outcome": "error",
                    "status": 0,
                    "elapsed_ms": 0.0,
                    "error": f"worker exception: {type(exc).__name__}: {exc}",
                }
            record["completed_at"] = time.perf_counter()
            with heavy_lock:
                heavy_records.append(record)
            first_completed.set()

    def health_sampler() -> None:
        while not stop.is_set():
            try:
                health = health_snapshot(port)
                sampler["samples"] += 1
                sampler["max_active_jobs"] = max(
                    sampler["max_active_jobs"], int(health.get("active_jobs", 0))
                )
                available = int(
                    health.get("available_workers", health.get("workers", 0))
                )
                if sampler["min_available_workers"] is None:
                    sampler["min_available_workers"] = available
                else:
                    sampler["min_available_workers"] = min(
                        sampler["min_available_workers"], available
                    )
                if health.get("overloaded") is True:
                    sampler["overloaded_samples"] += 1
            except Exception:  # noqa: BLE001 - best-effort sampling only
                pass
            time.sleep(0.02)

    heavy_threads = [
        threading.Thread(target=heavy_worker, daemon=True)
        for _ in range(heavy_concurrency)
    ]
    sampler_thread = threading.Thread(target=health_sampler, daemon=True)
    for thread in heavy_threads:
        thread.start()
    barrier.wait()
    started.wait(timeout=2.0)
    first_completed.wait(timeout=5.0)
    sampler_thread.start()
    light_started_at = time.perf_counter()
    try:
        light = run_light_phase(port, endpoints, light_concurrency)
    finally:
        light_finished_at = time.perf_counter()
        stop.set()
        for thread in heavy_threads:
            thread.join()
        sampler_thread.join()
    heavy = summarize_results(heavy_records)
    warmup_completed = sum(
        1 for r in heavy_records if r["completed_at"] < light_started_at
    )
    overlap_completed = sum(
        1
        for r in heavy_records
        if light_started_at <= r["completed_at"] <= light_finished_at
    )
    teardown_completed = sum(
        1 for r in heavy_records if r["completed_at"] > light_finished_at
    )
    heavy["overlap_evidence"] = {
        "light_window_s": round(light_finished_at - light_started_at, 3),
        "heavy_records_total": len(heavy_records),
        "heavy_completed_before_light": warmup_completed,
        "heavy_completed_during_light": overlap_completed,
        "heavy_completed_after_light": teardown_completed,
    }
    heavy["worker_errors"] = list(heavy_worker_errors)
    return light, heavy, sampler


def drain_health(port: int, workers: int, timeout_s: float = 3.0) -> dict:
    started = time.perf_counter()
    last = health_snapshot(port)
    while time.perf_counter() - started < timeout_s:
        if int(last.get("active_jobs", 0)) == 0 and int(
            last.get("available_workers", 0)
        ) >= workers:
            break
        time.sleep(0.02)
        last = health_snapshot(port)
    return {
        "drained_after_ms": round((time.perf_counter() - started) * 1000.0, 3),
        "drained": int(last.get("active_jobs", 0)) == 0
        and int(last.get("available_workers", 0)) >= workers,
        "health": last,
    }


def parse_build_info(text: str) -> dict:
    parsed = {}
    for line in text.splitlines():
        if ":" in line:
            key, value = line.split(":", 1)
            parsed[key.strip()] = value.strip()
    return {
        "version": parsed.get("version"),
        "commit": parsed.get("commit"),
        "dirty": parsed.get("dirty"),
        "index_format": parsed.get("index_format"),
        "raw": text.strip(),
    }


def parse_index_output(text: str) -> dict:
    def match(pattern: str):
        return re.search(pattern, text, re.MULTILINE)

    generation = match(r"^generation:\s*(\S+)")
    files = match(r"^files:\s+(\d+) \((\d+) parsed, (\d+) skipped\)")
    symbols = match(r"^symbols:\s+(\d+)")
    refs = match(r"^refs:\s+(\d+) \((\d+) resolved, (\d+) ambiguous, (\d+) unresolved\)")
    facts = match(r"^facts:\s+(\d+) hits, (\d+) misses")
    return {
        "generation": generation.group(1) if generation else None,
        "files": int(files.group(1)) if files else None,
        "files_parsed": int(files.group(2)) if files else None,
        "files_skipped": int(files.group(3)) if files else None,
        "symbols": int(symbols.group(1)) if symbols else None,
        "refs": int(refs.group(1)) if refs else None,
        "refs_resolved": int(refs.group(2)) if refs else None,
        "refs_ambiguous": int(refs.group(3)) if refs else None,
        "refs_unresolved": int(refs.group(4)) if refs else None,
        "facts_hits": int(facts.group(1)) if facts else None,
        "facts_misses": int(facts.group(2)) if facts else None,
    }


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def run(args: argparse.Namespace) -> tuple[dict, dict]:
    binary = os.path.abspath(os.path.expanduser(str(args.binary)))
    if not os.path.isfile(binary):
        raise RuntimeError(f"xref binary not found: {binary}")
    files = args.files
    lines_per_file = args.lines_per_file
    light_requests = args.light_requests
    if files < 1 or lines_per_file < 4 or light_requests < 1:
        raise RuntimeError("files >= 1, lines_per_file >= 4 and light_requests >= 1 required")
    if args.light_concurrency < 1 or args.heavy_concurrency < 1:
        raise RuntimeError("light_concurrency and heavy_concurrency must be >= 1")

    with tempfile.TemporaryDirectory(prefix="openxref-mixed-") as tmp:
        root = Path(tmp) / "corpus"
        index = Path(tmp) / "index"
        root.mkdir()
        corpus = generate_corpus(root, files, lines_per_file, args.seed)

        build_proc = subprocess.run(
            [binary, "build-info"], capture_output=True, text=True, timeout=30
        )
        if build_proc.returncode != 0:
            raise RuntimeError(f"build-info failed: {build_proc.stderr.strip()}")
        build_info = parse_build_info(build_proc.stdout)

        index_proc = subprocess.run(
            [binary, "index", str(root), "-o", str(index)],
            capture_output=True,
            text=True,
            timeout=300,
        )
        index_text = (index_proc.stdout or "") + (index_proc.stderr or "")
        if index_proc.returncode != 0:
            raise RuntimeError(
                f"xref index failed with exit {index_proc.returncode}: {index_text.strip()}"
            )
        index_metrics = parse_index_output(index_text)

        port = free_port()
        serve_cmd = [
            binary,
            "serve",
            "-i",
            str(index),
            "-r",
            str(root),
            "-p",
            str(port),
            "--bind",
            "127.0.0.1",
        ]
        serve_env = dict(os.environ)
        server = subprocess.Popen(
            serve_cmd,
            env=serve_env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        try:
            deadline = time.time() + 15
            health_initial = None
            while time.time() < deadline:
                if server.poll() is not None:
                    raise RuntimeError(
                        f"xref serve exited before becoming healthy (exit {server.returncode})"
                    )
                try:
                    health_initial = health_snapshot(port)
                    break
                except Exception:  # noqa: BLE001 - retry until healthy
                    time.sleep(0.05)
            if health_initial is None:
                raise RuntimeError("xref serve did not become healthy within 15s")
            stats_result = http_json(port, "/api/v1/stats", timeout=10.0)
            if (
                stats_result["error"]
                or stats_result["status"] != 200
                or not isinstance(stats_result["payload"], dict)
            ):
                raise RuntimeError(
                    f"stats request failed: status={stats_result['status']} error={stats_result['error']}"
                )
            stats = stats_result["payload"]
            capabilities_result = http_json(port, "/api/v1/capabilities", timeout=10.0)
            capabilities = (
                capabilities_result["payload"]
                if isinstance(capabilities_result["payload"], dict)
                else {}
            )
            workers = int(health_initial.get("workers", 1))
            endpoints = light_endpoints(files, light_requests)

            light_alone = run_light_phase(port, endpoints, args.light_concurrency)
            health_after_alone = health_snapshot(port)

            mixed_light, heavy, sampler = run_mixed_phase(
                port,
                endpoints,
                args.light_concurrency,
                args.heavy_concurrency,
                args.heavy_query,
                args.heavy_limit,
            )
            health_after_mixed = health_snapshot(port)
            recovery = run_light_phase(port, endpoints, args.light_concurrency)
            drained = drain_health(port, workers)
            health_after_recovery = drained["health"]
        finally:
            server.terminate()
            try:
                server.wait(timeout=5)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait(timeout=5)

    heavy_counts = heavy["counts"]
    mixed_light_counts = mixed_light["counts"]
    recovery_counts = recovery["counts"]
    accounting_keys = (
        "planned_requests",
        "accounted_requests",
        "missing_requests",
        "extra_requests",
        "planned_by_endpoint",
        "accounted_by_endpoint",
        "missing_by_endpoint",
        "extra_by_endpoint",
        "worker_errors",
    )
    accounting_summary = {
        "light_alone": {k: light_alone[k] for k in accounting_keys},
        "mixed_light": {k: mixed_light[k] for k in accounting_keys},
        "recovery_light": {k: recovery[k] for k in accounting_keys},
        "heavy_worker_errors": heavy.get("worker_errors", []),
    }
    summary = {
        "light_alone_success": light_alone["counts"]["success"],
        "light_alone_busy": light_alone["counts"]["busy"],
        "light_alone_partial": light_alone["counts"]["partial"],
        "light_alone_error": light_alone["counts"]["error"],
        "mixed_light_success": mixed_light_counts["success"],
        "mixed_light_busy": mixed_light_counts["busy"],
        "mixed_light_partial": mixed_light_counts["partial"],
        "mixed_light_error": mixed_light_counts["error"],
        "mixed_heavy_success": heavy_counts["success"],
        "mixed_heavy_busy": heavy_counts["busy"],
        "mixed_heavy_partial": heavy_counts["partial"],
        "mixed_heavy_error": heavy_counts["error"],
        "recovery_light_success": recovery_counts["success"],
        "recovery_light_busy": recovery_counts["busy"],
        "recovery_light_partial": recovery_counts["partial"],
        "recovery_light_error": recovery_counts["error"],
        "drained": drained["drained"],
        "drained_after_ms": drained["drained_after_ms"],
        "recovered": (
            recovery_counts["success"] == len(endpoints)
            and recovery_counts["busy"] == 0
            and recovery_counts["error"] == 0
            and drained["drained"]
            and not accounting_problems(recovery)
        ),
        "latency_note": "absolute latency is recorded as a baseline, not used as a pass/fail threshold",
        "accounting": accounting_summary,
        "accounting_ok": (
            not any(
                accounting_problems(phase)
                for phase in (light_alone, mixed_light, recovery)
            )
            and not heavy.get("worker_errors")
        ),
    }
    # Harness correctness gates only: request/transport errors are never
    # reported as success. Busy and partial are separate expected categories;
    # light-alone and recovery must not see busy/errors, and every phase must
    # account for all planned requests with no escaping worker exception.
    failed_reasons = []
    for label, phase in (
        ("light_alone", light_alone),
        ("mixed_light", mixed_light),
        ("recovery", recovery),
    ):
        problems = accounting_problems(phase)
        if problems:
            failed_reasons.append(
                f"{label} request accounting incomplete: " + "; ".join(problems)
            )
    if heavy.get("worker_errors"):
        failed_reasons.append(
            f"mixed heavy phase had {len(heavy['worker_errors'])} worker exception(s)"
        )
    if (
        light_alone["counts"]["error"]
        or mixed_light["counts"]["error"]
        or heavy_counts["error"]
        or recovery["counts"]["error"]
    ):
        failed_reasons.append("one or more HTTP/transport errors occurred")
    if light_alone["counts"]["busy"] or light_alone["counts"]["partial"]:
        failed_reasons.append("light-alone phase unexpectedly observed busy/partial")
    if not summary["recovered"]:
        failed_reasons.append("light requests did not fully recover after heavy load was removed")
    if summary["light_alone_success"] != len(endpoints):
        failed_reasons.append("light-alone phase did not return all successes")
    failed_reasons = list(dict.fromkeys(failed_reasons))
    summary["failed_reasons"] = failed_reasons
    status = "success" if not failed_reasons else "failed"

    manifest = {
        "schema_version": 1,
        "kind": "openxref-mixed-workload-baseline",
        "tool": TOOL,
        "corpus": corpus,
        "workload": {
            "light_requests_per_phase": len(endpoints),
            "light_concurrency": args.light_concurrency,
            "light_endpoints": {
                "file": sum(1 for kind, _ in endpoints if kind == "file"),
                "xref": sum(1 for kind, _ in endpoints if kind == "xref"),
            },
            "heavy_concurrency": args.heavy_concurrency,
            "heavy_query": args.heavy_query,
            "heavy_limit": args.heavy_limit,
        },
        "openxref": {
            "binary_path": binary,
            "binary_sha256": hashlib.sha256(Path(binary).read_bytes()).hexdigest(),
            "build_info": build_info,
            "commands": {
                "build_info": ["xref", "build-info"],
                "index": ["xref", "index", "<tmp-corpus>", "-o", "<tmp-index>"],
                "serve": [
                    "xref",
                    "serve",
                    "-i",
                    "<tmp-index>",
                    "-r",
                    "<tmp-corpus>",
                    "-p",
                    str(port),
                    "--bind",
                    "127.0.0.1",
                ],
            },
            "serve_command": [
                "xref",
                "serve",
                "-i",
                "<tmp-index>",
                "-r",
                "<tmp-corpus>",
                "-p",
                str(port),
                "--bind",
                "127.0.0.1",
            ],
            "server_env_queue_timeout_ms": serve_env.get("OPENXREF_QUEUE_TIMEOUT_MS"),
            "index_metrics": index_metrics,
            "snapshot_id": stats.get("snapshot_id"),
            "stats_subset": {
                "files": stats.get("files"),
                "symbols": stats.get("symbols"),
                "refs": stats.get("refs"),
            },
            "capabilities_subset": {
                "api_version": capabilities.get("api_version"),
                "limits": capabilities.get("limits"),
            },
        },
        "measurement": {
            "latency": "Python time.perf_counter() around one HTTP request including JSON decode",
            "percentile": "nearest-rank: sorted[ceil(p*n)-1]",
            "phases": [
                "light_alone: light file/xref requests only",
                "mixed: same light workload runs while heavy search workers loop until light finishes",
                "recovery: same light workload after heavy workers stop and handlers drain",
            ],
            "health_sampling": "independent /api/v1/health sampler every 20ms during mixed phase",
        },
        "environment": {
            "platform": platform.platform(),
            "python": platform.python_version(),
            "cpu_count": os.cpu_count(),
            "machine": platform.machine(),
        },
    }
    limits = [
        "Local isolated WSL instance only; not an online deployment test.",
        "Small generated corpus; not AOSP/XNU or 10k/100k scale.",
        "No scheduler/cancellation/worker-default changes in this baseline.",
        "Absolute latency numbers are environment-specific and not a CI pass/fail gate.",
    ]
    manifest["limitations"] = limits
    results = {
        "schema_version": 1,
        "status": status,
        "kind": "openxref-mixed-workload-baseline",
        "tool": TOOL,
        "failed_reasons": failed_reasons,
        "corpus": {
            "files": corpus["files"],
            "lines_per_file": corpus["lines_per_file"],
            "bytes": corpus["bytes"],
            "digest_sha256": corpus["digest_sha256"],
            "seed": corpus["seed"],
        },
        "openxref": {
            "binary_sha256": manifest["openxref"]["binary_sha256"],
            "build_info": build_info,
            "snapshot_id": stats.get("snapshot_id"),
            "health_initial": health_initial,
            "health_after_light_alone": health_after_alone,
            "health_after_mixed": health_after_mixed,
            "health_after_recovery": health_after_recovery,
            "workers": workers,
            "queue_timeout_ms": health_initial.get("queue_timeout_ms"),
            "active_jobs_sampled_max": sampler["max_active_jobs"],
            "available_workers_sampled_min": sampler["min_available_workers"],
            "overloaded_samples": sampler["overloaded_samples"],
            "health_samples_during_mixed": sampler["samples"],
            "index_metrics": index_metrics,
        },
        "phases": {
            "light_alone": {
                "light": light_alone,
            },
            "mixed": {
                "light": mixed_light,
                "heavy": heavy,
                "health_sampler": sampler,
            },
            "recovery": {
                "light": recovery,
                "drain": drained,
            },
        },
        "summary": summary,
        "limitations": limits,
    }
    if status != "success":
        raise HarnessFailure(
            "mixed workload baseline failed: " + "; ".join(failed_reasons),
            manifest,
            results,
        )
    return manifest, results


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary", default=os.environ.get("XREF_BIN", "target/release/xref")
    )
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--files", type=int, default=320)
    parser.add_argument("--lines-per-file", type=int, default=60)
    parser.add_argument("--seed", type=int, default=DEFAULT_SEED)
    parser.add_argument("--light-requests", type=int, default=240)
    parser.add_argument("--light-concurrency", type=int, default=4)
    parser.add_argument("--heavy-concurrency", type=int, default=24)
    parser.add_argument("--heavy-query", default=DEFAULT_HEAVY_QUERY)
    parser.add_argument("--heavy-limit", type=int, default=50)
    parser.add_argument("--smoke", action="store_true")
    parser.add_argument("--force", action="store_true")
    args = parser.parse_args()
    if args.smoke:
        args.files = min(args.files, 24)
        args.lines_per_file = min(args.lines_per_file, 8)
        args.light_requests = min(args.light_requests, 24)
        args.light_concurrency = min(args.light_concurrency, 2)
        args.heavy_concurrency = min(args.heavy_concurrency, 2)
    if args.out.exists() and any(args.out.iterdir()) and not args.force:
        print(f"refusing to overwrite non-empty {args.out} (use --force)", file=sys.stderr)
        return 1
    args.out.mkdir(parents=True, exist_ok=True)
    manifest = None
    try:
        manifest, results = run(args)
    except HarnessFailure as error:
        manifest, results = error.manifest, error.results
        failed = results or {
            "schema_version": 1,
            "status": "failed",
            "kind": "openxref-mixed-workload-baseline",
            "tool": TOOL,
            "failed_reasons": [str(error)],
        }
        (args.out / "results.json").write_text(
            json.dumps(failed, indent=2, sort_keys=True) + "\n", encoding="utf-8"
        )
        if manifest is not None:
            (args.out / "manifest.json").write_text(
                json.dumps(manifest, indent=2, sort_keys=True) + "\n",
                encoding="utf-8",
            )
        print(f"mixed workload failed: {error}", file=sys.stderr)
        return 1
    except Exception as error:  # noqa: BLE001 - readable failed result
        failed = {
            "schema_version": 1,
            "status": "failed",
            "kind": "openxref-mixed-workload-baseline",
            "tool": TOOL,
            "failed_reasons": [str(error)],
        }
        (args.out / "results.json").write_text(
            json.dumps(failed, indent=2, sort_keys=True) + "\n", encoding="utf-8"
        )
        print(f"mixed workload failed: {error}", file=sys.stderr)
        return 1
    (args.out / "manifest.json").write_text(
        json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    (args.out / "results.json").write_text(
        json.dumps(results, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    summary = results["summary"]
    print(
        f"workers={results['openxref']['workers']} "
        f"queue_timeout_ms={results['openxref']['queue_timeout_ms']} "
        f"light_alone={summary['light_alone_success']} "
        f"mixed_light={summary['mixed_light_success']}/busy={summary['mixed_light_busy']} "
        f"heavy={summary['mixed_heavy_success']}/partial={summary['mixed_heavy_partial']}/busy={summary['mixed_heavy_busy']} "
        f"recovered={summary['recovered']}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
