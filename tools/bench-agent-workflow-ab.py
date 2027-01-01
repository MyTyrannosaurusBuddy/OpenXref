#!/usr/bin/env python3
"""Adaptive agent workflow A/B evidence benchmark over the frozen public Linux v6.12 slice (#276).

Compares two equivalent, adaptive direct-HTTP workflows on the same confirmed
snapshot pin:
  * plain HTTP arm: phase-1 text search GET, then two parallel GETs (file + xref)
    or per-step GETs (prefix -> location -> file + refs page1 parallel -> refs page2
    with explicit exact_path v2 cursor);
  * context arm: the same phase-1 search/prefix GET, then mixed POST /api/v1/context
    item batches where supported.
Expected oracle values are derived independently from raw pinned Git blobs and
the frozen manifest/task oracle, never from the API outputs under test.  Bytes are
only a proxy (no tokenizer, no LLM token/inference claim).  Two real tasks are
executed over the fixed public Linux v6.12 kernel/sched slice; a clean baseline
binary indexes generation A (7 files) and B (7 files + real rt.c) and records both
pins.  Output is written to a new report target (never overwritten) or stdout.
"""

from __future__ import annotations

import argparse
import base64
import concurrent.futures
import errno
import hashlib
import http.client
import json
import math
import os
import platform
import random
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
SCRIPT_PATH = Path(__file__).resolve()
TASKS_PATH = TOOLS / "agent-workflow-ab.tasks.json"
CORPUS_MANIFEST_PATH = ROOT / "docs" / "data" / "linux-v6.12-sched.manifest.json"
SCHEMA = "openxref-agent-workflow-ab-benchmark-v2"
TASK_SCHEMA = "openxref-agent-workflow-ab-tasks-v1"
TASK_IDS = ["search_select_file_xref", "prefix_location_file_refs_exact_pages"]
ARM_IDS = ["http", "context"]
EXPECTED_REQUESTS = {
    ("search_select_file_xref", "http"): 3,
    ("search_select_file_xref", "context"): 2,
    ("prefix_location_file_refs_exact_pages", "http"): 5,
    ("prefix_location_file_refs_exact_pages", "context"): 4,
}
EXPECTED_PHASES = {
    ("search_select_file_xref", "http"): 2,
    ("search_select_file_xref", "context"): 2,
    ("prefix_location_file_refs_exact_pages", "http"): 4,
    ("prefix_location_file_refs_exact_pages", "context"): 4,
}
EXPECTED_WORKFLOW_REQUESTS_PER_ALL_UNITS = sum(EXPECTED_REQUESTS.values())
TIMING_NOISE_THRESHOLD_MS = 10.0
TIMING_EXCLUSION_POLICY = "none; all measured samples are retained and included in task_ms/p50/p95; noisy_scheduling is a comparability flag only"
TIMING_POLICY = {
    "threshold_ms": TIMING_NOISE_THRESHOLD_MS,
    "noise_metric": "sum(phase.completion_latency_ms) + workflow_overhead_ms (scheduling/thread-completion/post-response bookkeeping outside individual HTTP exchanges)",
    "classification": {
        "normal": "scheduling_noise_ms <= threshold_ms",
        "noisy_scheduling": "scheduling_noise_ms > threshold_ms",
    },
    "hard_rejection": False,
    "exclusion_policy": TIMING_EXCLUSION_POLICY,
    "task_ms_boundary": "workflow_started_ms (0) through workflow_ended_ms; equals last_phase_completed_ms + workflow_overhead_ms; phase.completed_ms records actual completion after the phase HTTP/thread executor returns",
    "no_time_disguised_as_request": "HTTP exchange times stay within their phase [started_ms, ended_ms]; phase.completion_latency_ms and workflow_overhead_ms separately account for scheduling/thread-completion/post-response time without hiding it inside a request",
}


class BenchError(Exception):
    def __init__(self, code: str, message: str, details: Any = None):
        super().__init__(message)
        self.code = code
        self.message = message
        self.details = details


def fail(code: str, message: str, details: Any = None) -> None:
    raise BenchError(code, message, details)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def sha256_json(value: Any) -> str:
    return hashlib.sha256(
        json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")
    ).hexdigest()


def git_blob_sha1(data: bytes) -> str:
    return hashlib.sha1(f"blob {len(data)}\0".encode("ascii") + data).hexdigest()


def median_value(values: list[float]) -> float:
    ordered = sorted(values)
    mid = len(ordered) // 2
    return ordered[mid] if len(ordered) % 2 == 1 else (ordered[mid - 1] + ordered[mid]) / 2.0


def p50_value(values: list[float]) -> float:
    return round(median_value([round(float(v), 3) for v in values]), 3)


def p95_value(values: list[float]) -> float:
    ordered = sorted(round(float(v), 3) for v in values)
    if not ordered:
        return 0.0
    idx = max(0, min(len(ordered) - 1, math.ceil(0.95 * len(ordered)) - 1))
    return ordered[idx]


def run_checked(command: str | list[str], args: list[str] | None = None, cwd: Path | None = None,
                env: dict[str, str] | None = None, timeout: float = 180.0) -> str:
    argv = [command, *(args or [])]
    full_env = os.environ.copy()
    if env:
        full_env.update(env)
    try:
        result = subprocess.run(
            argv,
            cwd=str(cwd) if cwd else None,
            env=full_env,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    except subprocess.TimeoutExpired as exc:
        fail("command_timeout", f"command timed out: {' '.join(argv)}",
             {"stdout": str(exc.stdout)[-1000:], "stderr": str(exc.stderr)[-1000:]})
    if result.returncode != 0:
        fail("command_failed", f"command failed ({result.returncode}): {' '.join(argv)}",
             {"stdout": result.stdout[-2000:], "stderr": result.stderr[-2000:]})
    return result.stdout.strip()


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default=os.environ.get("XREF_BIN") or str(ROOT / "target" / "release" / ("xref.exe" if os.name == "nt" else "xref")))
    parser.add_argument("--corpus", default="", help="directory containing the pinned A slice plus real kernel/sched/rt.c")
    parser.add_argument("--fetch", action="store_true", help="download pinned real files from raw.githubusercontent.com")
    parser.add_argument("--out", default="-", help="new report target (refuses existing/symlink) or - for stdout")
    parser.add_argument("--repeats", type=int, default=20)
    parser.add_argument("--warmup", type=int, default=2)
    parser.add_argument("--seed", type=int, default=276)
    parser.add_argument("--timeout", type=float, default=30.0)
    parser.add_argument("--tasks", default=str(TASKS_PATH))
    args = parser.parse_args(argv)
    if not args.binary:
        fail("invalid_argument", "--binary is required")
    args.binary = str(Path(args.binary).resolve())
    if not Path(args.binary).is_file():
        fail("binary_not_found", f"binary not found: {args.binary}")
    if args.repeats < 3:
        fail("invalid_argument", "--repeats must be >= 3")
    if args.warmup < 0:
        fail("invalid_argument", "--warmup must be >= 0")
    if not (args.timeout > 0 and math.isfinite(args.timeout)):
        fail("invalid_argument", "--timeout must be positive finite")
    if not args.corpus and not args.fetch:
        fail("corpus_required", "provide --corpus DIR or --fetch")
    if args.corpus:
        args.corpus = str(Path(args.corpus).resolve())
    args.tasks = str(Path(args.tasks).resolve())
    if args.out != "-":
        raw_target = Path(args.out)
        if raw_target.is_symlink():
            fail("output_symlink", f"refusing symlink output target: {raw_target}")
        target = Path(os.path.abspath(raw_target))
        parent = target.parent
        if not parent.exists():
            fail("output_parent_missing", f"output directory does not exist: {parent}")
        if target.exists():
            fail("output_exists", f"refusing to overwrite existing output target: {target}")
        args.out = str(target)
    return args


# ---------------------------------------------------------------------------
# Pure selection / oracle-accounting helpers (no oracle access in selection).
# ---------------------------------------------------------------------------

def derive_file_window(line0: int, policy: dict[str, Any]) -> tuple[int, int]:
    if not isinstance(line0, int) or isinstance(line0, bool) or line0 < 0:
        fail("selection_invalid", "line0 must be a non-negative integer", {"line0": line0})
    start = max(0, line0 + int(policy["start_offset"]))
    end = line0 + int(policy["end_offset"])
    if end <= start:
        fail("window_invalid", "derived file window is empty/reversed", {"start": start, "end": end})
    return start, end


def select_search_candidate(search_body: dict[str, Any], rule: dict[str, Any]) -> dict[str, Any]:
    if not isinstance(search_body, dict) or not isinstance(search_body.get("hits"), list):
        fail("selection_invalid", "search response has no hits list")
    if rule.get("require_complete") and search_body.get("complete") is not True:
        fail("selection_incomplete", "search response is not complete; refusing partial selection")
    if rule.get("require_not_truncated") and search_body.get("truncated") is not False:
        fail("selection_incomplete", "search response is truncated; refusing partial selection")
    if rule.get("require_next_offset_null") and search_body.get("next_offset") is not None:
        fail("selection_incomplete", "search response has next_offset; refusing partial selection")
    pattern = re.compile(rule["text_regex"])
    matched = []
    for hit in search_body["hits"]:
        if hit.get("kind") != rule.get("match_kind", "match"):
            continue
        text = hit.get("text")
        if not isinstance(text, str):
            continue
        sc, ec = hit.get("start_character"), hit.get("end_character")
        if not isinstance(sc, int) or not isinstance(ec, int) or isinstance(sc, bool) or isinstance(ec, bool):
            continue
        if sc < 0 or ec < sc or ec > len(text):
            continue
        if not pattern.search(text):
            continue
        if text[sc:ec] != rule["symbol_slice"]:
            continue
        matched.append(hit)
    if not matched:
        fail("selection_no_match", "no search hit satisfied the fixed selection rule", {"rule_id": rule.get("rule_id")})
    if rule.get("require_exactly_one", True) and len(matched) != 1:
        fail("selection_ambiguous", "more than one search hit satisfied the fixed selection rule",
             {"count": len(matched), "rule_id": rule.get("rule_id")})
    hit = matched[0]
    char_field = rule.get("point_character_field", "highlight_start")
    if char_field not in hit or not isinstance(hit[char_field], int):
        fail("selection_invalid", f"selected hit missing integer {char_field}")
    if hit.get("path") is None or not isinstance(hit.get("path"), str):
        fail("selection_invalid", "selected hit missing path")
    if not isinstance(hit.get("start_line"), int) or isinstance(hit.get("start_line"), bool):
        fail("selection_invalid", "selected hit missing integer start_line")
    return {
        "rule_id": rule.get("rule_id"),
        "matched_hit_count": len(matched),
        "path": hit["path"],
        "line0": hit["start_line"],
        "line1": hit["start_line"] + 1,
        "character": hit[char_field],
        "start_character": hit["start_character"],
        "end_character": hit["end_character"],
        "start_byte": hit["start_byte"],
        "end_byte": hit["end_byte"],
        "text": hit["text"],
        "kind": hit["kind"],
    }


def select_prefix_candidate(body: dict[str, Any], rule: dict[str, Any]) -> dict[str, Any]:
    if not isinstance(body, dict) or not isinstance(body.get("entries"), list):
        fail("selection_invalid", "prefix response has no entries list")
    if rule.get("require_not_truncated") and body.get("truncated") is not False:
        fail("selection_incomplete", "prefix response is truncated; refusing partial selection")
    exact_fields = rule.get("exact_fields", {})
    matched = [e for e in body["entries"] if all(e.get(k) == v for k, v in exact_fields.items())]
    if not matched:
        fail("selection_no_match", "no prefix entry satisfied the exact identity rule")
    if rule.get("require_exactly_one", True) and len(matched) != 1:
        fail("selection_ambiguous", "more than one prefix entry matched the exact identity rule",
             {"count": len(matched)})
    entry = matched[0]
    sid = entry.get("symbol_id")
    if not isinstance(sid, int) or isinstance(sid, bool) or sid <= 0:
        fail("selection_invalid", "selected prefix entry missing positive integer symbol_id", entry)
    return {
        "rule_id": rule.get("rule_id"),
        "matched_entry_count": len(matched),
        "symbol_id": sid,
        "name": entry.get("name"),
        "scheme": entry.get("scheme"),
        "kind": entry.get("kind"),
        "lang": entry.get("lang"),
        "container": entry.get("container"),
        "auto_selected": False,
    }


def decode_exact_path_cursor(cursor: str, expected: dict[str, Any] | None = None) -> dict[str, Any]:
    if not isinstance(cursor, str) or not cursor.startswith("refs1:"):
        fail("invalid_cursor", "cursor must be a refs1: token")
    raw_hex = cursor[len("refs1:"):]
    try:
        payload_bytes = bytes.fromhex(raw_hex)
        payload = json.loads(payload_bytes.decode("utf-8"))
    except Exception as exc:
        fail("invalid_cursor", f"cursor is not valid hex/JSON: {exc}")
    if not isinstance(payload, dict):
        fail("invalid_cursor", "cursor payload is not an object")
    if payload.get("v") != 2:
        fail("invalid_cursor", "cursor is not an exact_path v2 cursor", {"v": payload.get("v")})
    if not isinstance(payload.get("exact_path"), str) or not payload["exact_path"]:
        fail("invalid_cursor", "exact_path v2 cursor missing exact_path")
    if expected:
        for key in ("snapshot_id", "symbol_id", "exact_path"):
            if key in expected and payload.get(key) != expected[key]:
                fail("cursor_mismatch", f"cursor {key} does not match expected request binding",
                     {"expected": expected[key], "actual": payload.get(key)})
    return payload


def _valid_snapshot(body: Any, pin: str, label: str) -> None:
    if not isinstance(body, dict):
        fail("response_invalid", f"{label}: response is not a JSON object")
    if body.get("snapshot_id") != pin:
        fail("pin_mismatch", f"{label}: response snapshot_id does not match the confirmed pin",
             {"expected": pin, "actual": body.get("snapshot_id")})


# ---------------------------------------------------------------------------
# Loopback HTTP transport: fresh connection per request, parallel phases with
# barrier-synchronized threads.  No retries, no keep-alive reuse, no compression.
# ---------------------------------------------------------------------------

class LoopbackTransport:
    def __init__(self, server_url: str, timeout: float):
        parsed = urllib.parse.urlsplit(server_url)
        if parsed.hostname != "127.0.0.1" or not parsed.port:
            fail("transport_invalid", "transport target must be loopback http://127.0.0.1:PORT")
        self.host = parsed.hostname
        self.port = int(parsed.port)
        self.timeout = float(timeout)
        self._bodies_lock = threading.Lock()
        self.response_bodies: dict[str, dict[str, Any]] = {}

    def _record_response_body(self, raw: bytes) -> None:
        sha = sha256_bytes(raw)
        try:
            text = raw.decode("utf-8")
            try:
                parsed = json.loads(text)
            except Exception:
                parsed = None
            if isinstance(parsed, dict):
                canonical = json.dumps(parsed, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
                if canonical != raw:
                    fail("body_error", "raw HTTP JSON response body is not canonical compact JSON wire representation",
                         {"sha256": sha})
            entry = {"bytes": len(raw), "encoding": "utf-8", "body": text}
        except UnicodeDecodeError:
            entry = {"bytes": len(raw), "encoding": "base64", "body": base64.b64encode(raw).decode("ascii")}
        with self._bodies_lock:
            existing = self.response_bodies.get(sha)
            if existing is None:
                self.response_bodies[sha] = entry
            else:
                # Same SHA cannot have two lengths/representations.
                if existing != entry:
                    fail("body_error", "response body SHA collision with different stored representation", {"sha256": sha})

    def response_bodies_snapshot(self) -> dict[str, dict[str, Any]]:
        with self._bodies_lock:
            return {k: dict(v) for k, v in self.response_bodies.items()}

    def _do_request(self, base: float, job: dict[str, Any]) -> tuple[dict[str, Any], Any, str | None]:
        method = job["method"]
        route = job["path"]
        params = job.get("params")
        body = job.get("body")
        if method == "GET":
            query = urllib.parse.urlencode([(k, str(v)) for k, v in (params or {}).items()], quote_via=urllib.parse.quote)
            full_path = route + (("?" + query) if query else "")
            raw_body = None
            headers = {"Accept": "application/json", "Connection": "close"}
            recorded_params = dict(params or {})
        elif method == "POST":
            full_path = route
            raw_body = json.dumps(body, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
            headers = {"Accept": "application/json", "Connection": "close", "Content-Type": "application/json"}
            recorded_params = body
        else:
            fail("transport_invalid", f"unsupported method: {method}")
        t0 = time.perf_counter()
        status = 0
        raw = b""
        net_error: str | None = None
        try:
            conn = http.client.HTTPConnection(self.host, self.port, timeout=self.timeout)
            conn.request(method, full_path, body=raw_body, headers=headers)
            resp = conn.getresponse()
            status = int(resp.status)
            raw = resp.read()
            conn.close()
        except Exception as exc:
            net_error = f"request_failed: {exc}"
        t1 = time.perf_counter()
        self._record_response_body(raw)
        exchange = {
            "phase": int(job["phase"]),
            "step": job["step"],
            "method": method,
            "path": full_path,
            "params": recorded_params,
            "depends_on": list(job.get("depends_on") or []),
            "status": status,
            "request_body_bytes": len(raw_body or b""),
            "response_body_bytes": len(raw),
            "request_body_sha256": sha256_bytes(raw_body or b""),
            "response_body_sha256": sha256_bytes(raw),
            "started_ms": round((t0 - base) * 1000.0, 3),
            "ended_ms": round((t1 - base) * 1000.0, 3),
            "duration_ms": round((t1 - t0) * 1000.0, 3),
        }
        parsed = None
        parse_error = None
        if status == 200 and raw:
            try:
                parsed = json.loads(raw.decode("utf-8"))
            except Exception as exc:
                parse_error = f"response JSON parse failed: {exc}"
        if net_error:
            parse_error = net_error
        return exchange, parsed, parse_error

    def request(self, base: float, job: dict[str, Any]) -> tuple[dict[str, Any], Any, str | None]:
        return self._do_request(base, job)

    def parallel(self, base: float, jobs: list[dict[str, Any]]) -> list[tuple[dict[str, Any], Any, str | None]]:
        if len(jobs) <= 1:
            return [self._do_request(base, jobs[0])] if jobs else []
        barrier = threading.Barrier(len(jobs))

        def worker(job: dict[str, Any]):
            try:
                barrier.wait(timeout=self.timeout + 5.0)
            except Exception:
                pass
            return self._do_request(base, job)

        with concurrent.futures.ThreadPoolExecutor(max_workers=len(jobs)) as pool:
            futures = [pool.submit(worker, job) for job in jobs]
            return [future.result(timeout=self.timeout + 10.0) for future in futures]


def _phase_record(phase: int, parallel: bool, exchanges: list[dict[str, Any]], completed_ms: float) -> dict[str, Any]:
    starts = [ex["started_ms"] for ex in exchanges]
    ends = [ex["ended_ms"] for ex in exchanges]
    started = min(starts)
    ended = max(ends)
    completed = round(completed_ms, 3)
    return {
        "phase": phase,
        "parallel": bool(parallel),
        "request_count": len(exchanges),
        "step_ids": [ex["step"] for ex in exchanges],
        "started_ms": round(started, 3),
        "ended_ms": round(ended, 3),
        "duration_ms": round(ended - started, 3),
        "completed_ms": completed,
        "completion_latency_ms": round(max(0.0, completed - ended), 3),
    }


def _require_ok(ex: dict[str, Any], parsed: Any, parse_error: str | None, label: str) -> None:
    if ex["status"] != 200 or parsed is None or parse_error:
        fail("http_failed", f"{label}: HTTP request failed or returned non-JSON",
             {"status": ex["status"], "error": parse_error, "path": ex["path"]})


# ---------------------------------------------------------------------------
# Normalization of effective evidence (keeps raw-oracle-relevant fields only).
# ---------------------------------------------------------------------------

def normalize_search(body: dict[str, Any]) -> dict[str, Any]:
    return {
        "snapshot_id": body.get("snapshot_id"),
        "complete": body.get("complete"),
        "truncated": body.get("truncated"),
        "next_offset": body.get("next_offset"),
        "hits": body.get("hits", []),
    }


def normalize_prefix(body: dict[str, Any]) -> dict[str, Any]:
    entries = []
    for e in body.get("entries", []):
        entries.append({k: e.get(k) for k in ("symbol_id", "name", "scheme", "kind", "lang", "container")})
    return {
        "snapshot_id": body.get("snapshot_id"),
        "prefix": body.get("prefix"),
        "limit": body.get("limit"),
        "truncated": body.get("truncated"),
        "entries": entries,
    }


def normalize_file(data: dict[str, Any]) -> dict[str, Any]:
    return {
        "snapshot_id": data.get("snapshot_id"),
        "path": data.get("path"),
        "start_line": data.get("start_line"),
        "end_line": data.get("end_line"),
        "total_lines": data.get("total_lines"),
        "lines": data.get("lines", []),
    }


def normalize_location(data: dict[str, Any]) -> dict[str, Any]:
    loc = data.get("location")
    nloc = None
    if isinstance(loc, dict):
        nloc = {k: loc.get(k) for k in ("path", "line", "col", "end_line", "end_col", "start_byte", "end_byte", "role")}
    return {
        "snapshot_id": data.get("snapshot_id"),
        "symbol_id": data.get("symbol_id"),
        "name": data.get("name"),
        "scheme": data.get("scheme"),
        "kind": data.get("kind"),
        "lang": data.get("lang"),
        "container": data.get("container"),
        "status": data.get("status"),
        "location": nloc,
    }


def _normalize_loc(x: Any) -> dict[str, Any] | None:
    if not isinstance(x, dict):
        return None
    return {k: x.get(k) for k in ("path", "start_line", "end_line", "start_character", "end_character",
                                   "start_byte", "end_byte", "role", "origins", "confidence", "confidence_scope")}


def normalize_xref(data: dict[str, Any]) -> dict[str, Any]:
    targets = []
    for t in data.get("targets", []):
        targets.append({
            "symbol_id": t.get("symbol_id"),
            "name": t.get("name"),
            "kind": t.get("kind"),
            "scheme": t.get("scheme"),
            "role": t.get("role"),
            "origins": t.get("origins"),
            "confidence": t.get("confidence"),
            "confidence_scope": t.get("confidence_scope"),
            "definition": _normalize_loc(t.get("definition")),
        })
    return {
        "snapshot_id": data.get("snapshot_id"),
        "status": data.get("status"),
        "via_reference": data.get("via_reference"),
        "candidates_truncated": data.get("candidates_truncated"),
        "candidate_count": data.get("candidate_count"),
        "primary_symbol_id": data.get("primary_symbol_id"),
        "targets": targets,
    }


def normalize_refs_page(data: dict[str, Any], cursor_binding: dict[str, Any] | None = None) -> dict[str, Any]:
    cursor = data.get("next_cursor")
    decoded = None
    version = None
    if cursor is not None:
        decoded = decode_exact_path_cursor(cursor, cursor_binding)
        version = decoded.get("v")
    refs = []
    for r in data.get("references", []):
        line0 = r.get("start_line")
        refs.append({
            "path": r.get("path"),
            "line0": line0,
            "line1": (line0 + 1) if isinstance(line0, int) else None,
            "start_character": r.get("start_character"),
            "end_character": r.get("end_character"),
            "start_byte": r.get("start_byte"),
            "end_byte": r.get("end_byte"),
            "kind": r.get("kind"),
            "origins": r.get("origins"),
        })
    return {
        "snapshot_id": data.get("snapshot_id"),
        "requested_symbol_id": data.get("requested_symbol_id"),
        "exact_path": data.get("exact_path"),
        "limit": data.get("limit"),
        "complete": data.get("complete"),
        "terminal": data.get("terminal"),
        "evidence_complete": data.get("evidence_complete"),
        "evidence_budget_reached": data.get("evidence_budget_reached"),
        "partial_reason": data.get("partial_reason"),
        "next_cursor": cursor,
        "next_cursor_version": version,
        "next_cursor_payload": decoded,
        "references": refs,
    }


CONTEXT_TOP_FIELDS = {"schema_version", "snapshot_id", "items", "complete", "partial_reason", "limit_status", "response_bytes", "work"}
CONTEXT_WORK_FIELDS_LEGACY = {
    "items_requested", "items_processed", "successful_items", "failed_items", "skipped_items",
    "file_items_ok", "xref_items_ok", "refs_items_ok", "relationships_items_ok",
    "search_items_ok", "symbol_location_items_ok", "file_bytes_read", "budget",
}
CONTEXT_WORK_FIELDS_NEIGHBORHOOD = CONTEXT_WORK_FIELDS_LEGACY | {"relationship_neighborhood_items_ok"}
CONTEXT_WORK_FIELDS = CONTEXT_WORK_FIELDS_NEIGHBORHOOD | {"symbol_details_items_ok"}
CONTEXT_BUDGET = {"items": 16, "request_bytes": 262144, "response_bytes": 2097152, "work_file_bytes": 8388608, "deadline_ms": 5000}
CONTEXT_KINDS = ("file", "xref", "refs", "relationships", "search", "symbol_location", "relationship_neighborhood", "symbol_details")
CONTEXT_LIMIT_CONSTANTS = {"deadline": 5000, "request_work_bytes": 8388608, "response_bytes": 2097152}
CONTEXT_ITEM_ERROR_CODES = {
    "bad_request", "not_found", "internal", "busy", "snapshot_mismatch",
    "relationship_origin_index_missing", "refs_exact_path_unavailable",
    "symbol_location_limit_exceeded", "symbol_details_output_byte_budget_too_small",
    "response_too_large", "request_too_large",
    "batch_limit_exceeded", "batch_deadline_exceeded",
}
CONTEXT_NO_LIMIT_STATUS = {"hit": False, "kind": None, "limit": None, "used": None}


def _ctx_int(value: Any, label: str, minimum: int = 0, maximum: int | None = None) -> int:
    if not isinstance(value, int) or isinstance(value, bool):
        fail("context_batch_invalid", f"{label} must be an integer", {"value": value})
    if value < minimum or (maximum is not None and value > maximum):
        fail("context_batch_invalid", f"{label} out of range", {"value": value, "minimum": minimum, "maximum": maximum})
    return value


def _validate_context_item_error(error: Any, label: str) -> None:
    if not isinstance(error, dict):
        fail("context_batch_invalid", f"{label} error must be an object")
    extra = set(error) - {"error", "code", "retryable", "limit"}
    if extra or not {"error", "code", "retryable"} <= set(error):
        fail("context_batch_invalid", f"{label} error has missing/extra fields", {"keys": sorted(error)})
    if not isinstance(error.get("error"), str):
        fail("context_batch_invalid", f"{label} error.error must be a string")
    code = error.get("code")
    if code not in CONTEXT_ITEM_ERROR_CODES:
        fail("context_batch_invalid", f"{label} error.code invalid", {"code": code})
    if not isinstance(error.get("retryable"), bool):
        fail("context_batch_invalid", f"{label} error.retryable must be bool")
    limit = error.get("limit")
    if "limit" in error:
        if not isinstance(limit, dict) or set(limit) != {"kind", "limit", "used"}:
            fail("context_batch_invalid", f"{label} error.limit must be closed kind,limit,used")
        if limit.get("kind") not in CONTEXT_LIMIT_CONSTANTS:
            fail("context_batch_invalid", f"{label} error.limit.kind invalid", {"kind": limit.get("kind")})
        _ctx_int(limit.get("limit"), f"{label}.limit.limit", 0)
        _ctx_int(limit.get("used"), f"{label}.limit.used", 0)
    if code == "batch_limit_exceeded":
        if error.get("retryable") is not False or not isinstance(limit, dict):
            fail("context_batch_invalid", f"{label}: batch_limit_exceeded requires retryable=false and limit object")
        if limit.get("kind") not in {"request_work_bytes", "response_bytes"}:
            fail("context_batch_invalid", f"{label}: batch_limit_exceeded limit.kind invalid")
        expected_limit = CONTEXT_LIMIT_CONSTANTS[limit["kind"]]
        if limit.get("limit") != expected_limit or limit.get("used", -1) > expected_limit:
            fail("context_batch_invalid", f"{label}: batch_limit_exceeded limit/used inconsistent with fixed batch limit")
    elif code == "batch_deadline_exceeded":
        if error.get("retryable") is not True or not isinstance(limit, dict):
            fail("context_batch_invalid", f"{label}: batch_deadline_exceeded requires retryable=true and limit object")
        if limit.get("kind") != "deadline" or limit.get("limit") != CONTEXT_LIMIT_CONSTANTS["deadline"]:
            fail("context_batch_invalid", f"{label}: batch_deadline_exceeded limit.kind/limit must be deadline/5000")
    else:
        if isinstance(limit, dict) and limit.get("kind") not in {"request_work_bytes", "response_bytes", "deadline"}:
            fail("context_batch_invalid", f"{label}: error.limit.kind invalid")


def validate_context_batch_envelope(parsed: Any, expected_kinds: list[str], pin: str,
                                    raw_len: int | None = None) -> dict[str, Any]:
    """Validate the closed POST /api/v1/context HTTP 200 batch envelope contract."""
    if not isinstance(parsed, dict):
        fail("context_batch_invalid", "context response must be a JSON object")
    if set(parsed) != CONTEXT_TOP_FIELDS:
        fail("context_batch_invalid", "context response top-level fields differ from closed contract",
             {"missing": sorted(CONTEXT_TOP_FIELDS - set(parsed)), "extra": sorted(set(parsed) - CONTEXT_TOP_FIELDS)})
    if parsed.get("schema_version") != 1 or isinstance(parsed.get("schema_version"), bool):
        fail("context_batch_invalid", "context schema_version must be 1", parsed.get("schema_version"))
    if parsed.get("snapshot_id") != pin:
        fail("pin_mismatch", "context response snapshot_id does not match confirmed pin",
             {"expected": pin, "actual": parsed.get("snapshot_id")})
    complete = parsed.get("complete")
    if not isinstance(complete, bool):
        fail("context_batch_invalid", "context complete must be boolean")
    partial_reason = parsed.get("partial_reason")
    if complete:
        if partial_reason is not None:
            fail("context_batch_invalid", "complete=true context batch requires partial_reason=null")
    else:
        if not isinstance(partial_reason, str) or not partial_reason:
            fail("context_batch_invalid", "complete=false context batch requires non-empty partial_reason")
    limit_status = parsed.get("limit_status")
    if not isinstance(limit_status, dict) or set(limit_status) != {"hit", "kind", "limit", "used"}:
        fail("context_batch_invalid", "context limit_status must be closed {hit,kind,limit,used}")
    hit = limit_status.get("hit")
    if not isinstance(hit, bool):
        fail("context_batch_invalid", "limit_status.hit must be boolean")
    if complete:
        if limit_status != CONTEXT_NO_LIMIT_STATUS:
            fail("context_batch_invalid", "complete=true context batch requires limit_status hit=false with all null details")
    else:
        if hit is not True:
            fail("context_batch_invalid", "complete=false context batch requires limit_status.hit=true")
        kind = limit_status.get("kind")
        if kind not in CONTEXT_LIMIT_CONSTANTS:
            fail("context_batch_invalid", "limit_status.kind invalid", {"kind": kind})
        expected_limit = CONTEXT_LIMIT_CONSTANTS[kind]
        if limit_status.get("limit") != expected_limit or isinstance(limit_status.get("limit"), bool):
            fail("context_batch_invalid", "limit_status.limit does not match fixed batch constant",
                 {"kind": kind, "expected": expected_limit, "actual": limit_status.get("limit")})
        _ctx_int(limit_status.get("used"), "limit_status.used", 0)
        if kind != "deadline" and limit_status["used"] > expected_limit:
            fail("context_batch_invalid", "limit_status.used exceeds fixed batch limit", limit_status)
    response_bytes = _ctx_int(parsed.get("response_bytes"), "context response_bytes", 1, 2097152)
    if raw_len is not None and response_bytes != raw_len:
        fail("context_batch_invalid", "context response_bytes does not equal raw response body length",
             {"response_bytes": response_bytes, "raw_len": raw_len})
    items = parsed.get("items")
    if not isinstance(items, list) or not (1 <= len(items) <= 16):
        fail("context_batch_invalid", "context items must be a 1..16 array")
    if len(items) != len(expected_kinds):
        fail("context_batch_invalid", "context items count differs from expected request items",
             {"expected": len(expected_kinds), "actual": len(items)})
    kind_ok = {k: 0 for k in CONTEXT_KINDS}
    for index, (item, expected_kind) in enumerate(zip(items, expected_kinds)):
        if not isinstance(item, dict):
            fail("context_batch_invalid", f"context items[{index}] must be an object")
        if item.get("index") != index or isinstance(item.get("index"), bool):
            fail("context_batch_invalid", f"context items[{index}].index mismatch", {"index": item.get("index")})
        if item.get("kind") != expected_kind:
            fail("context_batch_invalid", f"context items[{index}].kind mismatch",
                 {"expected": expected_kind, "actual": item.get("kind")})
        ok = item.get("ok")
        if not isinstance(ok, bool):
            fail("context_batch_invalid", f"context items[{index}].ok must be boolean")
        if ok:
            if set(item) != {"index", "kind", "ok", "data"} or not isinstance(item.get("data"), dict):
                fail("context_batch_invalid", f"context items[{index}] success wrapper invalid")
            kind_ok[expected_kind] += 1
        else:
            if set(item) != {"index", "kind", "ok", "error"}:
                fail("context_batch_invalid", f"context items[{index}] error wrapper invalid")
            _validate_context_item_error(item.get("error"), f"context items[{index}]")
    work = parsed.get("work")
    if not isinstance(work, dict) or set(work) not in (CONTEXT_WORK_FIELDS_LEGACY, CONTEXT_WORK_FIELDS_NEIGHBORHOOD, CONTEXT_WORK_FIELDS):
        fail("context_batch_invalid", "context work object fields differ from closed contract",
             {"missing": sorted(CONTEXT_WORK_FIELDS - set(work or {})) if isinstance(work, dict) else None,
              "extra": sorted(set(work) - CONTEXT_WORK_FIELDS) if isinstance(work, dict) else None})
    if work.get("budget") != CONTEXT_BUDGET:
        fail("context_batch_invalid", "context work.budget differs from fixed contract constants", work.get("budget"))
    counts = {}
    for key in ("items_requested", "items_processed", "successful_items", "failed_items", "skipped_items",
                "file_items_ok", "xref_items_ok", "refs_items_ok", "relationships_items_ok",
                "search_items_ok", "symbol_location_items_ok"):
        counts[key] = _ctx_int(work.get(key), f"work.{key}", 0, 16)
    for additive in ("relationship_neighborhood_items_ok", "symbol_details_items_ok"):
        if additive in work:
            counts[additive] = _ctx_int(work.get(additive), f"work.{additive}", 0, 16)
        else:
            counts[additive] = 0
    _ctx_int(work.get("file_bytes_read"), "work.file_bytes_read", 0, 8388608)
    if counts["items_requested"] != len(items):
        fail("context_batch_invalid", "work.items_requested must equal len(items)")
    if counts["successful_items"] + counts["failed_items"] + counts["skipped_items"] != counts["items_requested"]:
        fail("context_batch_invalid", "work partition successful+failed+skipped must equal items_requested")
    if counts["items_processed"] != counts["successful_items"] + counts["failed_items"]:
        fail("context_batch_invalid", "work.items_processed must equal successful+failed")
    for key, kind in (
        ("file_items_ok", "file"), ("xref_items_ok", "xref"), ("refs_items_ok", "refs"),
        ("relationships_items_ok", "relationships"), ("search_items_ok", "search"),
        ("symbol_location_items_ok", "symbol_location"),
        ("relationship_neighborhood_items_ok", "relationship_neighborhood"),
        ("symbol_details_items_ok", "symbol_details"),
    ):
        if counts[key] != kind_ok[kind]:
            fail("context_batch_invalid", f"work.{key} must equal successful items of kind {kind}",
                 {"declared": counts[key], "actual": kind_ok[kind]})
    if sum(kind_ok.values()) != counts["successful_items"]:
        fail("context_batch_invalid", "per-kind ok counts must sum to successful_items")
    error_items = len(items) - sum(kind_ok.values())
    if counts["failed_items"] + counts["skipped_items"] != error_items:
        fail("context_batch_invalid", "work failed+skipped must equal error item wrappers")
    if complete and counts["skipped_items"] != 0:
        fail("context_batch_invalid", "complete=true requires work.skipped_items=0")
    return {
        "complete": complete,
        "partial_reason": partial_reason,
        "limit_status": limit_status,
        "items": items,
        "work": work,
    }


def _require_complete_context_batch(parsed: Any, expected_kinds: list[str], pin: str,
                                    raw_len: int, step: str) -> dict[str, Any]:
    envelope = validate_context_batch_envelope(parsed, expected_kinds, pin, raw_len)
    if envelope["complete"] is not True:
        fail("context_batch_partial", f"{step}: context batch reported legal budget/deadline partial",
             {"step": step, "complete": False, "partial_reason": envelope["partial_reason"],
              "limit_status": envelope["limit_status"], "work": envelope["work"]})
    return envelope


# ---------------------------------------------------------------------------
# Adaptive workflows.  These functions receive the frozen workflow spec only
# (query/limit/selection rule/window policy), NEVER task["oracle"] or truth.
# ---------------------------------------------------------------------------

def _run_task1(arm: str, pin: str, base: float, transport: LoopbackTransport, wf: dict[str, Any],
               exchanges: list[dict[str, Any]], phases: list[dict[str, Any]],
               state: dict[str, Any]) -> None:
    spec = wf["params"]
    q = spec["query"]["q"]
    limit = spec["query"]["limit"]
    rule = spec["selection_rule"]
    window_policy = spec["window_policy"]
    ex, parsed, perr = transport.request(base, {
        "phase": 1, "step": "search", "method": "GET", "path": "/api/v1/search",
        "params": {"snapshot_id": pin, "q": q, "limit": limit}, "depends_on": [],
    })
    phase1_completed_ms = (time.perf_counter() - base) * 1000.0
    exchanges.append(ex)
    _require_ok(ex, parsed, perr, "search")
    _valid_snapshot(parsed, pin, "search")
    phase1_obs = normalize_search(parsed)
    phases.append(_phase_record(1, False, [ex], phase1_completed_ms))
    selection = select_search_candidate(parsed, rule)
    start_line, end_line = derive_file_window(selection["line0"], window_policy)
    derived = {
        "file": {"path": selection["path"], "start_line": start_line, "end_line": end_line},
        "xref": {"path": selection["path"], "line": selection["line0"], "character": selection["character"]},
    }
    state["selection"] = selection
    state["derived_requests"] = derived
    if arm == "http":
        jobs = [
            {"phase": 2, "step": "file", "method": "GET", "path": "/api/v1/file",
             "params": {"snapshot_id": pin, **derived["file"]}, "depends_on": ["search"]},
            {"phase": 2, "step": "xref", "method": "GET", "path": "/api/v1/xref",
             "params": {"snapshot_id": pin, **derived["xref"]}, "depends_on": ["search"]},
        ]
        results = transport.parallel(base, jobs)
        phase2_completed_ms = (time.perf_counter() - base) * 1000.0
        phase2_ex = []
        for job, (ex, parsed, perr) in zip(jobs, results):
            exchanges.append(ex)
            phase2_ex.append(ex)
            _require_ok(ex, parsed, perr, job["step"])
            _valid_snapshot(parsed, pin, job["step"])
        phases.append(_phase_record(2, True, phase2_ex, phase2_completed_ms))
        file_obs = normalize_file(results[0][1])
        xref_obs = normalize_xref(results[1][1])
    else:
        body = {
            "snapshot_id": pin,
            "items": [
                {"kind": "file", **derived["file"]},
                {"kind": "xref", **derived["xref"]},
            ],
        }
        ex, parsed, perr = transport.request(base, {
            "phase": 2, "step": "context_file_xref", "method": "POST", "path": "/api/v1/context",
            "params": body, "body": body, "depends_on": ["search"],
        })
        phase2_completed_ms = (time.perf_counter() - base) * 1000.0
        exchanges.append(ex)
        _require_ok(ex, parsed, perr, "context_file_xref")
        _valid_snapshot(parsed, pin, "context_file_xref")
        phases.append(_phase_record(2, False, [ex], phase2_completed_ms))
        envelope = _require_complete_context_batch(parsed, ["file", "xref"], pin, ex["response_body_bytes"], "context_file_xref")
        items = envelope["items"]
        file_obs = normalize_file(items[0].get("data") or {})
        xref_obs = normalize_xref(items[1].get("data") or {})
        if file_obs["snapshot_id"] != pin or xref_obs["snapshot_id"] != pin:
            fail("pin_mismatch", "context file/xref item snapshot_id does not match confirmed pin")
    state["observed"] = {"phase1": phase1_obs, "file": file_obs, "xref": xref_obs}


def _run_task2(arm: str, pin: str, base: float, transport: LoopbackTransport, wf: dict[str, Any],
               exchanges: list[dict[str, Any]], phases: list[dict[str, Any]],
               state: dict[str, Any]) -> None:
    spec = wf["params"]
    prefix_spec = spec["prefix"]
    rule = spec["selection_rule"]
    window_policy = spec["window_policy"]
    refs_spec = spec["refs"]
    limit = int(refs_spec["limit"])
    # Phase 1: prefix GET, same for both arms.
    ex, parsed, perr = transport.request(base, {
        "phase": 1, "step": "prefix", "method": "GET", "path": "/api/v1/symbols/name-prefix",
        "params": {"snapshot_id": pin, "prefix": prefix_spec["prefix"], "limit": prefix_spec["limit"]},
        "depends_on": [],
    })
    phase1_completed_ms = (time.perf_counter() - base) * 1000.0
    exchanges.append(ex)
    _require_ok(ex, parsed, perr, "prefix")
    _valid_snapshot(parsed, pin, "prefix")
    phase1_obs = normalize_prefix(parsed)
    phases.append(_phase_record(1, False, [ex], phase1_completed_ms))
    selection = select_prefix_candidate(parsed, rule)
    sid = selection["symbol_id"]
    state["selection"] = selection
    # Phase 2: location evidence (GET symbols/location vs context symbol_location item).
    if arm == "http":
        ex, parsed, perr = transport.request(base, {
            "phase": 2, "step": "location", "method": "GET", "path": "/api/v1/symbols/location",
            "params": {"snapshot_id": pin, "symbol_id": sid}, "depends_on": ["prefix"],
        })
        phase2_completed_ms = (time.perf_counter() - base) * 1000.0
        exchanges.append(ex)
        _require_ok(ex, parsed, perr, "location")
        _valid_snapshot(parsed, pin, "location")
        phases.append(_phase_record(2, False, [ex], phase2_completed_ms))
        location_obs = normalize_location(parsed)
    else:
        body = {"snapshot_id": pin, "items": [{"kind": "symbol_location", "symbol_id": sid}]}
        ex, parsed, perr = transport.request(base, {
            "phase": 2, "step": "context_symbol_location", "method": "POST", "path": "/api/v1/context",
            "params": body, "body": body, "depends_on": ["prefix"],
        })
        phase2_completed_ms = (time.perf_counter() - base) * 1000.0
        exchanges.append(ex)
        _require_ok(ex, parsed, perr, "context_symbol_location")
        _valid_snapshot(parsed, pin, "context_symbol_location")
        phases.append(_phase_record(2, False, [ex], phase2_completed_ms))
        envelope = _require_complete_context_batch(parsed, ["symbol_location"], pin, ex["response_body_bytes"], "context_symbol_location")
        items = envelope["items"]
        location_obs = normalize_location(items[0].get("data") or {})
        if location_obs["snapshot_id"] != pin:
            fail("pin_mismatch", "context symbol_location data snapshot_id mismatch")
    if location_obs.get("status") != "located" or not isinstance(location_obs.get("location"), dict):
        fail("response_invalid", "symbol_location did not return a located position", location_obs)
    path = location_obs["location"].get("path")
    raw_line = location_obs["location"].get("line")
    if not isinstance(path, str) or not isinstance(raw_line, int) or isinstance(raw_line, bool) or raw_line <= 0:
        fail("response_invalid", "symbol_location response missing path/line", location_obs)
    line0 = raw_line - 1
    start_line, end_line = derive_file_window(line0, window_policy)
    derived = {
        "file": {"path": path, "start_line": start_line, "end_line": end_line},
        "refs_page1": {"symbol_id": sid, "limit": limit, "exact_path": path},
    }
    state["derived_requests"] = derived
    cursor_binding = {"snapshot_id": pin, "symbol_id": sid, "exact_path": path}
    # Phase 3: file window + exact_path refs page 1.
    if arm == "http":
        jobs = [
            {"phase": 3, "step": "file", "method": "GET", "path": "/api/v1/file",
             "params": {"snapshot_id": pin, **derived["file"]}, "depends_on": ["location"]},
            {"phase": 3, "step": "refs_page1", "method": "GET", "path": "/api/v1/refs",
             "params": {"snapshot_id": pin, **derived["refs_page1"]}, "depends_on": ["location"]},
        ]
        results = transport.parallel(base, jobs)
        phase3_completed_ms = (time.perf_counter() - base) * 1000.0
        phase3_ex = []
        for job, (ex, parsed, perr) in zip(jobs, results):
            exchanges.append(ex)
            phase3_ex.append(ex)
            _require_ok(ex, parsed, perr, job["step"])
            _valid_snapshot(parsed, pin, job["step"])
        phases.append(_phase_record(3, True, phase3_ex, phase3_completed_ms))
        file_obs = normalize_file(results[0][1])
        refs1_raw = results[1][1]
    else:
        body = {
            "snapshot_id": pin,
            "items": [
                {"kind": "file", **derived["file"]},
                {"kind": "refs", **derived["refs_page1"]},
            ],
        }
        ex, parsed, perr = transport.request(base, {
            "phase": 3, "step": "context_file_refs_page1", "method": "POST", "path": "/api/v1/context",
            "params": body, "body": body, "depends_on": ["context_symbol_location"],
        })
        phase3_completed_ms = (time.perf_counter() - base) * 1000.0
        exchanges.append(ex)
        _require_ok(ex, parsed, perr, "context_file_refs_page1")
        _valid_snapshot(parsed, pin, "context_file_refs_page1")
        phases.append(_phase_record(3, False, [ex], phase3_completed_ms))
        envelope = _require_complete_context_batch(parsed, ["file", "refs"], pin, ex["response_body_bytes"], "context_file_refs_page1")
        items = envelope["items"]
        file_obs = normalize_file(items[0].get("data") or {})
        refs1_raw = items[1].get("data") or {}
    if file_obs.get("snapshot_id") != pin:
        fail("pin_mismatch", "file snapshot_id does not match pin")
    page1 = normalize_refs_page(refs1_raw, cursor_binding)
    if page1.get("snapshot_id") != pin:
        fail("pin_mismatch", "refs page1 snapshot_id mismatch")
    cursor1 = page1.get("next_cursor")
    if not cursor1 or page1.get("next_cursor_version") != 2:
        fail("refs_pagination_mismatch", "refs page1 did not return a real exact_path v2 next_cursor",
             {"next_cursor": cursor1, "version": page1.get("next_cursor_version")})
    derived["refs_page2"] = {"symbol_id": sid, "limit": limit, "exact_path": path, "cursor": cursor1}
    # Phase 4: explicit exact_path v2 cursor continuation with the actual cursor from page 1.
    if arm == "http":
        ex, parsed, perr = transport.request(base, {
            "phase": 4, "step": "refs_page2", "method": "GET", "path": "/api/v1/refs",
            "params": {"snapshot_id": pin, **derived["refs_page2"]}, "depends_on": ["refs_page1"],
        })
        phase4_completed_ms = (time.perf_counter() - base) * 1000.0
        exchanges.append(ex)
        _require_ok(ex, parsed, perr, "refs_page2")
        _valid_snapshot(parsed, pin, "refs_page2")
        phases.append(_phase_record(4, False, [ex], phase4_completed_ms))
        refs2_raw = parsed
    else:
        body = {
            "snapshot_id": pin,
            "items": [
                {"kind": "refs", **derived["refs_page2"]},
            ],
        }
        ex, parsed, perr = transport.request(base, {
            "phase": 4, "step": "context_refs_page2", "method": "POST", "path": "/api/v1/context",
            "params": body, "body": body, "depends_on": ["context_file_refs_page1"],
        })
        phase4_completed_ms = (time.perf_counter() - base) * 1000.0
        exchanges.append(ex)
        _require_ok(ex, parsed, perr, "context_refs_page2")
        _valid_snapshot(parsed, pin, "context_refs_page2")
        phases.append(_phase_record(4, False, [ex], phase4_completed_ms))
        envelope = _require_complete_context_batch(parsed, ["refs"], pin, ex["response_body_bytes"], "context_refs_page2")
        items = envelope["items"]
        refs2_raw = items[0].get("data") or {}
    page2 = normalize_refs_page(refs2_raw, cursor_binding)
    if page2.get("snapshot_id") != pin:
        fail("pin_mismatch", "refs page2 snapshot_id mismatch")
    state["observed"] = {
        "phase1": phase1_obs,
        "location": location_obs,
        "file": file_obs,
        "refs": {
            "limit": limit,
            "exact_path": path,
            "pages_requested": 2,
            "pages": [page1, page2],
            "returned_reference_count": len(page1.get("references", [])) + len(page2.get("references", [])),
        },
    }


def run_workflow(task_id: str, arm: str, pin: str, transport: LoopbackTransport, workflow_spec: dict[str, Any]) -> dict[str, Any]:
    if task_id not in TASK_IDS:
        fail("invalid_argument", f"unknown task id: {task_id}")
    if arm not in ARM_IDS:
        fail("invalid_argument", f"unknown arm: {arm}")
    base = time.perf_counter()
    exchanges: list[dict[str, Any]] = []
    phases: list[dict[str, Any]] = []
    state: dict[str, Any] = {"selection": None, "derived_requests": None, "observed": None}
    status = "ok"
    error = None
    try:
        if task_id == "search_select_file_xref":
            _run_task1(arm, pin, base, transport, workflow_spec, exchanges, phases, state)
        else:
            _run_task2(arm, pin, base, transport, workflow_spec, exchanges, phases, state)
    except BenchError as exc:
        status = "partial" if exc.code == "context_batch_partial" else "failed"
        error = {"code": exc.code, "message": exc.message, "details": exc.details}
    except Exception as exc:
        status = "failed"
        error = {"code": "internal_error", "message": str(exc), "details": None}
    t_end = time.perf_counter()
    task_ms = round((t_end - base) * 1000.0, 3)
    last_phase_ended = phases[-1]["ended_ms"] if phases else 0.0
    last_phase_completed = phases[-1]["completed_ms"] if phases else 0.0
    overhead = round(max(0.0, task_ms - last_phase_completed), 3)
    phase_completion_noise = round(sum(float(p.get("completion_latency_ms", 0.0)) for p in phases), 3)
    scheduling_noise_ms = round(phase_completion_noise + overhead, 3)
    timing_quality = {
        "scheduling_noise_ms": scheduling_noise_ms,
        "threshold_ms": TIMING_NOISE_THRESHOLD_MS,
        "classification": "noisy_scheduling" if scheduling_noise_ms > TIMING_NOISE_THRESHOLD_MS else "normal",
        "included_in_samples": True,
        "exclusion_policy": TIMING_EXCLUSION_POLICY,
    }
    if status == "failed":
        state["selection"] = state["selection"] if isinstance(state["selection"], dict) else None
        state["derived_requests"] = state["derived_requests"] if isinstance(state["derived_requests"], dict) else None
        state["observed"] = state["observed"] if isinstance(state["observed"], dict) else None
    return {
        "status": status,
        "error": error,
        "selection": state["selection"],
        "derived_requests": state["derived_requests"],
        "observed": state["observed"],
        "phases": phases,
        "exchanges": exchanges,
        "task_ms": task_ms,
        "workflow_started_ms": 0.0,
        "workflow_ended_ms": task_ms,
        "last_phase_ended_ms": last_phase_ended,
        "last_phase_completed_ms": last_phase_completed,
        "workflow_overhead_ms": overhead,
        "timing_quality": timing_quality,
        "request_count": len(exchanges),
        "request_body_bytes": sum(ex["request_body_bytes"] for ex in exchanges),
        "response_body_bytes": sum(ex["response_body_bytes"] for ex in exchanges),
    }


# ---------------------------------------------------------------------------
# Independent raw-Git oracle verification + evidence evaluation.
# ---------------------------------------------------------------------------

def fetch_bytes(url: str) -> bytes:
    last: Exception | None = None
    for attempt in range(4):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": "openxref-agent-workflow-ab-benchmark/276"})
            with urllib.request.urlopen(req, timeout=60) as resp:
                return resp.read()
        except Exception as exc:
            last = exc
            time.sleep(0.5 * (attempt + 1))
    fail("corpus_fetch_failed", f"failed to fetch {url}: {last}")


def load_corpus(args: argparse.Namespace, tasks_doc: dict[str, Any], corpus_manifest: dict[str, Any],
                work_dir: Path) -> dict[str, bytes]:
    expected = list(corpus_manifest["corpus"]["files"]) + [tasks_doc["corpus"]["generation_b_extra_file"]]
    files: dict[str, bytes] = {}
    source_dir = work_dir / "fetched-corpus" if args.fetch else Path(args.corpus)
    for entry in expected:
        rel = entry["path"]
        local = source_dir.joinpath(*rel.split("/"))
        if args.fetch:
            if local.exists():
                data = local.read_bytes()
            else:
                url = corpus_manifest["corpus"]["source_template"].replace("{path}", rel)
                data = fetch_bytes(url)
                local.parent.mkdir(parents=True, exist_ok=True)
                local.write_bytes(data)
        else:
            if not local.is_file():
                fail("corpus_missing_file", f"missing pinned corpus file: {rel}")
            data = local.read_bytes()
        if len(data) != entry["bytes"] or sha256_bytes(data) != entry["sha256"] or git_blob_sha1(data) != entry["git_blob_sha1"]:
            fail("corpus_hash_mismatch", f"{rel}: bytes/sha256/git-blob-sha1 do not match pinned manifest")
        files[rel] = data
    return files


def create_capture_repo(work_dir: Path, files: dict[str, bytes], name: str) -> tuple[Path, str]:
    repo = work_dir / name
    repo.mkdir(parents=True)
    for rel, data in files.items():
        dest = repo.joinpath(*rel.split("/"))
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(data)
    run_checked("git", ["init", "-q"], cwd=repo)
    run_checked("git", ["config", "user.name", "OpenXref Agent Workflow AB Benchmark"], cwd=repo)
    run_checked("git", ["config", "user.email", "agent-workflow-ab@example.test"], cwd=repo)
    run_checked("git", ["config", "core.autocrlf", "false"], cwd=repo)
    run_checked("git", ["config", "commit.gpgsign", "false"], cwd=repo)
    run_checked("git", ["add", "-A"], cwd=repo)
    run_checked("git", ["commit", "-q", "-m", "pinned real Linux v6.12 kernel/sched slice"], cwd=repo,
                env={"GIT_AUTHOR_DATE": "2025-12-31T00:00:00Z", "GIT_COMMITTER_DATE": "2025-12-31T00:00:00Z"})
    commit = run_checked("git", ["rev-parse", "HEAD"], cwd=repo)
    return repo, commit


def git_show(repo: Path, commit: str, rel: str) -> bytes:
    result = subprocess.run(["git", "-C", str(repo), "show", f"{commit}:{rel}"], capture_output=True, timeout=60)
    if result.returncode != 0:
        fail("git_show_failed", f"git show {commit}:{rel} failed: {result.stderr.decode(errors='replace')}")
    return result.stdout


def _raw_lines(data: bytes) -> list[str]:
    return [x.decode("utf-8") for x in data.split(b"\n")]


def _line_sha(lines: list[str], line0: int) -> str:
    return hashlib.sha256(lines[line0].encode("utf-8")).hexdigest()


def literal_hits_for(needle: str, files: dict[str, bytes], path_list: list[str]) -> list[dict[str, Any]]:
    nb = needle.encode("utf-8")
    out = []
    for path in path_list:
        data = files[path]
        lines = data.split(b"\n")
        byte_base = 0
        for line0, raw in enumerate(lines):
            text = raw.decode("utf-8")
            start = 0
            while True:
                idx = text.find(needle, start)
                if idx < 0:
                    break
                prefix = text[:idx]
                char = len(prefix.encode("utf-16-le")) // 2
                start_byte = byte_base + len(prefix.encode("utf-8"))
                out.append({
                    "path": path,
                    "start_line": line0,
                    "end_line": line0,
                    "start_character": char,
                    "end_character": char + len(needle.encode("utf-16-le")) // 2,
                    "start_byte": start_byte,
                    "end_byte": start_byte + len(nb),
                    "text": text,
                    "highlight_start": char,
                    "highlight_end": char + len(needle.encode("utf-16-le")) // 2,
                    "kind": "match",
                })
                start = idx + len(needle)
            byte_base += len(raw) + 1
    out.sort(key=lambda h: (h["path"].encode("utf-8"), h["start_byte"], h["end_byte"]))
    return out


def verify_frozen_oracle(tasks_doc: dict[str, Any], files: dict[str, bytes], corpus_manifest: dict[str, Any]) -> None:
    def require(cond: bool, msg: str, details: Any = None) -> None:
        if not cond:
            fail("truth_mismatch", msg, details)

    corpus = tasks_doc["corpus"]
    mc = corpus_manifest["corpus"]
    require(corpus["commit"] == mc["commit"], "task corpus commit differs from pinned manifest")
    require(corpus["repository"] == mc["repository"], "task corpus repository differs")
    require(corpus["digest_sha256"] == mc["digest_sha256"], "task corpus digest differs")
    require(corpus["slice_paths"] == [e["path"] for e in mc["files"]], "task corpus slice paths differ")
    require(corpus["file_count"] == len(mc["files"]) and corpus["total_bytes"] == sum(e["bytes"] for e in mc["files"]), "task corpus counts/bytes differ")
    for entry in mc["files"]:
        data = files.get(entry["path"])
        require(data is not None and len(data) == entry["bytes"] and sha256_bytes(data) == entry["sha256"] and git_blob_sha1(data) == entry["git_blob_sha1"],
                f"raw blob hash mismatch for {entry['path']}")
    extra = tasks_doc["corpus"]["generation_b_extra_file"]
    rt = files.get(extra["path"])
    require(rt is not None and len(rt) == extra["bytes"] and sha256_bytes(rt) == extra["sha256"] and git_blob_sha1(rt) == extra["git_blob_sha1"],
            "generation B rt.c raw blob hash mismatch")
    by_id = {t["id"]: t for t in tasks_doc["tasks"]}
    require(list(by_id.keys()) == TASK_IDS, "task manifest ids mismatch")
    golden = {g["id"]: g for g in corpus_manifest["golden"]}

    # ---- Task 1 raw oracle ----
    t1 = by_id["search_select_file_xref"]["oracle"]
    paths = [e["path"] for e in mc["files"]]
    hits = literal_hits_for("detach_tasks", files, paths)
    require(hits == t1["search"]["hits"], "task1 search hits do not match raw blob literal oracle")
    require(sha256_json(hits) == t1["search"]["hits_sha256"], "task1 search hits sha mismatch")
    sel_rule_body = {"complete": True, "truncated": False, "next_offset": None, "hits": hits}
    srule = by_id["search_select_file_xref"]["workflow"]["params"]["selection_rule"]
    selected = select_search_candidate(sel_rule_body, srule)
    oracle_sel = t1["selected_candidate"]
    for key in ("path", "line0", "line1", "character", "start_character", "end_character", "start_byte", "end_byte", "text"):
        require(selected[key] == oracle_sel[key], f"task1 selected candidate {key} mismatch", {"selected": selected.get(key), "oracle": oracle_sel.get(key)})
    fair_lines = _raw_lines(files["kernel/sched/fair.c"])
    sel_line = fair_lines[oracle_sel["line0"]]
    require(sel_line == oracle_sel["line_text"] and sha256_text(sel_line) == oracle_sel["line_sha256"], "task1 selected raw line mismatch")
    require(sel_line[oracle_sel["start_character"]:oracle_sel["end_character"]] == "detach_tasks", "task1 selected raw symbol slice mismatch")
    require(oracle_sel["start_byte"] == sum(len(x.encode("utf-8")) + 1 for x in fair_lines[:oracle_sel["line0"]]) + len(sel_line[:oracle_sel["start_character"]].encode("utf-8")),
            "task1 selected start_byte not raw-derived")
    g_det = golden["migration.detach_tasks.def"]
    require((oracle_sel["path"], oracle_sel["line0"], oracle_sel["line1"], oracle_sel["start_character"], oracle_sel["end_character"], oracle_sel["start_byte"], oracle_sel["end_byte"]) ==
            (g_det["path"], g_det["line0"], g_det["line0"] + 1, g_det["start_character"], g_det["end_character"], g_det["start_byte"], g_det["end_byte"]),
            "task1 selected candidate does not match frozen manifest golden")
    fw = t1["file_window"]
    require(fw["lines"] == fair_lines[fw["requested_start_line"]:fw["requested_end_line"]], "task1 file window lines do not match raw blob")
    require(sha256_json(fw["lines"]) == fw["lines_sha256"], "task1 file window lines sha mismatch")
    require(fw["total_lines"] == len(fair_lines), "task1 file total_lines mismatch")
    require(fw["lines"][oracle_sel["line0"] - fw["requested_start_line"]] == sel_line, "task1 file window does not contain selected line")
    xp = t1["xref_point"]
    require((xp["path"], xp["line0"], xp["character"]) == (oracle_sel["path"], oracle_sel["line0"], oracle_sel["start_character"]), "task1 xref point does not derive from selected candidate")
    et = xp["expected_target"]
    require((et["path"], et["line0"], et["line1"], et["start_character"], et["end_character"], et["start_byte"], et["end_byte"]) ==
            (g_det["path"], g_det["line0"], g_det["line0"] + 1, g_det["start_character"], g_det["end_character"], g_det["start_byte"], g_det["end_byte"]),
            "task1 xref expected target does not match frozen manifest golden")
    require(et["role"] == g_det["expected_role"] and et["origins"] == ["l1"] and et["confidence"] == "heuristic", "task1 xref target must be labeled L1 heuristic")

    # ---- Task 2 raw oracle ----
    t2 = by_id["prefix_location_file_refs_exact_pages"]["oracle"]
    cp_lines = _raw_lines(files["kernel/sched/cpufreq_schedutil.c"])
    loc = t2["location"]
    u = loc["utf16"]
    require(cp_lines[u["line0"]] == u["line_text"] and sha256_text(u["line_text"]) == u["line_sha256"], "task2 location raw line mismatch")
    require(u["line_text"][u["start_character"]:u["end_character"]] == "sugov_update_single_freq", "task2 location raw symbol slice mismatch")
    g_loc = golden["schedutil.sugov_update_single_freq.def"]
    require((loc["path"], u["line0"], u["line1"], u["start_character"], u["end_character"], loc["start_byte"], loc["end_byte"], loc["role"]) ==
            (g_loc["path"], g_loc["line0"], g_loc["line0"] + 1, g_loc["start_character"], g_loc["end_character"], g_loc["start_byte"], g_loc["end_byte"], g_loc["expected_role"]),
            "task2 location does not match frozen manifest golden")
    require(loc["raw_line1"] == u["line1"] and loc["raw_col1"] == u["start_character"] + 1 and loc["raw_end_line1"] == u["line1"] and loc["raw_end_col1"] == u["end_character"] + 1,
            "task2 raw column mapping mismatch")
    require(t2["prefix"]["candidate_identity"] == {"name": "sugov_update_single_freq", "scheme": "l1", "kind": "function", "lang": "c", "container": None},
            "task2 prefix candidate identity mismatch")
    require(t2["prefix"]["expected_candidate_count"] == 1 and t2["prefix"]["auto_selected"] is False, "task2 prefix candidate rule oracle mismatch")
    require(loc["status"] == "located" and loc["role"] == "definition", "task2 location status/role oracle mismatch")
    fw2 = t2["file_window"]
    require(fw2["lines"] == cp_lines[fw2["requested_start_line"]:fw2["requested_end_line"]], "task2 file window lines do not match raw blob")
    require(sha256_json(fw2["lines"]) == fw2["lines_sha256"], "task2 file window lines sha mismatch")
    require(fw2["total_lines"] == len(cp_lines), "task2 file total_lines mismatch")
    require(fw2["lines"][u["line0"] - fw2["requested_start_line"]] == u["line_text"], "task2 file window does not contain location line")
    refs = t2["refs"]
    require(refs["exact_path"] == loc["path"] and refs["limit"] == 1 and refs["pages"] == 2 and refs["cursor_version"] == 2, "task2 refs policy/oracle mismatch")
    require(refs["total"] == 2 and len(refs["references"]) == 2, "task2 refs count mismatch")
    for i, (ref, gid) in enumerate(zip(refs["references"], ["schedutil.sugov_update_single_freq.direct_call", "schedutil.sugov_update_single_freq.function_pointer_assignment"])):
        gg = golden[gid]
        raw_line = cp_lines[ref["line0"]]
        require(raw_line == ref["line_text"] and sha256_text(ref["line_text"]) == ref["line_sha256"], f"task2 ref[{i}] raw line/hash mismatch")
        require(raw_line[ref["start_character"]:ref["end_character"]] == "sugov_update_single_freq", f"task2 ref[{i}] raw symbol slice mismatch")
        require((ref["path"], ref["line0"], ref["line1"], ref["start_character"], ref["end_character"], ref["start_byte"], ref["end_byte"]) ==
                (gg["path"], gg["line0"], gg["line0"] + 1, gg["start_character"], gg["end_character"], gg["start_byte"], gg["end_byte"]),
                f"task2 ref[{i}] does not match frozen manifest golden")
        require(ref["origins"] == ["l1"], f"task2 ref[{i}] must be labeled L1 heuristic evidence")
    require(refs["page1"]["complete"] is False and refs["page1"]["terminal"] is False and refs["page1"]["next_cursor_version"] == 2, "task2 page1 oracle flags mismatch")
    require(refs["page2"]["complete"] is True and refs["page2"]["terminal"] is True and refs["page2"]["next_cursor"] is None, "task2 page2 oracle flags mismatch")


def _match_target(obs: dict[str, Any], oracle_target: dict[str, Any]) -> bool:
    if obs.get("status") != "resolved" or obs.get("via_reference") is not False:
        return False
    if obs.get("candidates_truncated") is not False or obs.get("candidate_count") != 1:
        return False
    targets = obs.get("targets")
    if not isinstance(targets, list) or len(targets) != 1:
        return False
    t = targets[0]
    for key in ("name", "kind", "scheme", "role", "origins", "confidence", "confidence_scope"):
        if t.get(key) != oracle_target[key]:
            return False
    if t.get("role") != "definition" or obs.get("primary_symbol_id") != t.get("symbol_id"):
        return False
    d = t.get("definition")
    if not isinstance(d, dict):
        return False
    checks = {
        "path": oracle_target["path"],
        "start_line": oracle_target["line0"],
        "end_line": oracle_target["line0"],
        "start_character": oracle_target["start_character"],
        "end_character": oracle_target["end_character"],
        "start_byte": oracle_target["start_byte"],
        "end_byte": oracle_target["end_byte"],
        "role": oracle_target["role"],
        "origins": oracle_target["origins"],
        "confidence": oracle_target["confidence"],
        "confidence_scope": oracle_target["confidence_scope"],
    }
    return all(d.get(k) == v for k, v in checks.items())


def _norm_ref_compare(obs_ref: dict[str, Any], oracle_ref: dict[str, Any]) -> bool:
    for key in ("path", "line0", "line1", "start_character", "end_character", "start_byte", "end_byte", "kind", "origins"):
        if obs_ref.get(key) != oracle_ref.get(key):
            return False
    return True


def evaluate_arm(task_id: str, arm_result: dict[str, Any], oracle: dict[str, Any], pin: str,
                 workflow_spec: dict[str, Any]) -> dict[str, Any]:
    checks: list[dict[str, Any]] = []
    extra = False
    missing = False
    returned_refs = 0
    correct_refs = 0

    def add(check_id: str, cond: bool) -> None:
        checks.append({"id": check_id, "matched": bool(cond)})

    if arm_result.get("status") == "partial":
        return {
            "result_category": "partial",
            "evidence_checks": [],
            "evidence_checks_total": 0,
            "evidence_checks_matched": 0,
            "returned_reference_citations": 0,
            "correct_reference_citations": 0,
        }
    if arm_result.get("status") != "ok" or not isinstance(arm_result.get("observed"), dict):
        return {
            "result_category": "failed",
            "evidence_checks": [],
            "evidence_checks_total": 0,
            "evidence_checks_matched": 0,
            "returned_reference_citations": 0,
            "correct_reference_citations": 0,
        }
    obs = arm_result["observed"]
    sel = arm_result.get("selection")
    derived = arm_result.get("derived_requests")
    if task_id == "search_select_file_xref":
        p1 = obs.get("phase1") or {}
        add("search.flags", p1.get("complete") == oracle["search"]["complete"] and p1.get("truncated") == oracle["search"]["truncated"] and p1.get("next_offset") == oracle["search"]["next_offset"])
        add("search.hits", p1.get("hits") == oracle["search"]["hits"])
        try:
            recomputed_selection = select_search_candidate(p1, workflow_spec["params"]["selection_rule"])
        except BenchError:
            recomputed_selection = None
        os_sel = oracle["selected_candidate"]
        sel_ok = isinstance(sel, dict) and recomputed_selection is not None and all(
            sel.get(k) == os_sel[k] for k in ("path", "line0", "line1", "character", "start_character", "end_character", "start_byte", "end_byte", "text")
        ) and all(sel.get(k) == recomputed_selection.get(k) for k in ("path", "line0", "line1", "character", "start_character", "end_character", "start_byte", "end_byte", "text"))
        add("selection.rule", sel_ok)
        fw = obs.get("file") or {}
        fw_ok = (fw.get("path") == oracle["file_window"]["path"] and
                 fw.get("start_line") == oracle["file_window"]["requested_start_line"] and
                 fw.get("end_line") == oracle["file_window"]["requested_end_line"] and
                 fw.get("total_lines") == oracle["file_window"]["total_lines"] and
                 fw.get("lines") == oracle["file_window"]["lines"])
        add("file.window", fw_ok)
        add("xref.target", _match_target(obs.get("xref") or {}, oracle["xref_point"]["expected_target"]))
        derived_ok = (isinstance(derived, dict) and derived.get("file") == {
            "path": os_sel["path"],
            "start_line": os_sel["line0"] + int(workflow_spec["params"]["window_policy"]["start_offset"]),
            "end_line": os_sel["line0"] + int(workflow_spec["params"]["window_policy"]["end_offset"]),
        } and derived.get("xref") == {"path": os_sel["path"], "line": os_sel["line0"], "character": os_sel["character"]})
        add("derived.requests", derived_ok)
        extra = ((isinstance(p1.get("hits"), list) and len(p1["hits"]) > len(oracle["search"]["hits"])) or
                 ((obs.get("xref") or {}).get("targets") and len(obs["xref"]["targets"]) > 1))
        missing = (not p1.get("hits") or not fw.get("lines") or not ((obs.get("xref") or {}).get("targets")))
    else:
        p1 = obs.get("phase1") or {}
        pref = oracle["prefix"]
        add("prefix.flags", p1.get("limit") == pref["limit"] and p1.get("prefix") == pref["prefix"] and p1.get("truncated") is False)
        try:
            recomputed_selection = select_prefix_candidate(p1, workflow_spec["params"]["selection_rule"])
        except BenchError:
            recomputed_selection = None
        ci = pref["candidate_identity"]
        sel_ok = (isinstance(sel, dict) and recomputed_selection is not None and
                  all(sel.get(k) == recomputed_selection.get(k) for k in ("symbol_id", "name", "scheme", "kind", "lang", "container", "auto_selected")) and
                  sel.get("name") == ci["name"] and sel.get("scheme") == ci["scheme"] and sel.get("kind") == ci["kind"] and
                  sel.get("lang") == ci["lang"] and sel.get("container") == ci["container"] and sel.get("auto_selected") is False)
        add("selection.rule", sel_ok)
        sid = sel.get("symbol_id") if isinstance(sel, dict) else None
        loc_obs = obs.get("location") or {}
        ol = oracle["location"]
        ou = ol["utf16"]
        loc_obj = loc_obs.get("location") if isinstance(loc_obs.get("location"), dict) else {}
        loc_ok = (loc_obs.get("status") == "located" and loc_obs.get("symbol_id") == sid and
                  loc_obs.get("name") == ci["name"] and loc_obs.get("scheme") == ci["scheme"] and loc_obs.get("kind") == ci["kind"] and
                  loc_obj.get("path") == ol["path"] and loc_obj.get("line") == ol["raw_line1"] and loc_obj.get("col") == ol["raw_col1"] and
                  loc_obj.get("end_line") == ol["raw_end_line1"] and loc_obj.get("end_col") == ol["raw_end_col1"] and
                  loc_obj.get("start_byte") == ol["start_byte"] and loc_obj.get("end_byte") == ol["end_byte"] and loc_obj.get("role") == ol["role"])
        add("location.expected", loc_ok)
        fw = obs.get("file") or {}
        fw_ok = (fw.get("path") == oracle["file_window"]["path"] and fw.get("start_line") == oracle["file_window"]["requested_start_line"] and
                 fw.get("end_line") == oracle["file_window"]["requested_end_line"] and fw.get("total_lines") == oracle["file_window"]["total_lines"] and
                 fw.get("lines") == oracle["file_window"]["lines"])
        add("file.window", fw_ok)
        refs_obs = obs.get("refs") or {}
        pages = refs_obs.get("pages") if isinstance(refs_obs.get("pages"), list) else []
        p1_obs = pages[0] if len(pages) >= 1 else {}
        p2_obs = pages[1] if len(pages) >= 2 else {}
        orf = oracle["refs"]
        op1, op2 = orf["page1"], orf["page2"]
        exp_ref1 = orf["references"][0]
        exp_ref2 = orf["references"][1]
        p1_refs = p1_obs.get("references") if isinstance(p1_obs.get("references"), list) else []
        p2_refs = p2_obs.get("references") if isinstance(p2_obs.get("references"), list) else []
        binding = {"snapshot_id": pin, "symbol_id": sid, "exact_path": orf["exact_path"]}
        p1_payload = p1_obs.get("next_cursor_payload") if isinstance(p1_obs.get("next_cursor_payload"), dict) else {}
        p1_ok = (
            p1_obs.get("complete") == op1["complete"] and p1_obs.get("terminal") == op1["terminal"] and
            p1_obs.get("evidence_complete") == op1["evidence_complete"] and p1_obs.get("evidence_budget_reached") == op1["evidence_budget_reached"] and
            p1_obs.get("partial_reason") == op1["partial_reason"] and p1_obs.get("limit") == orf["limit"] and
            p1_obs.get("exact_path") == orf["exact_path"] and p1_obs.get("requested_symbol_id") == sid and
            p1_obs.get("next_cursor_version") == 2 and isinstance(p1_obs.get("next_cursor"), str) and
            all(p1_payload.get(k) == v for k, v in binding.items()) and p1_payload.get("v") == 2 and
            len(p1_refs) == 1 and _norm_ref_compare(p1_refs[0], exp_ref1)
        )
        add("refs.page1", p1_ok)
        p2_ok = (
            p2_obs.get("complete") == op2["complete"] and p2_obs.get("terminal") == op2["terminal"] and
            p2_obs.get("evidence_complete") == op2["evidence_complete"] and p2_obs.get("evidence_budget_reached") == op2["evidence_budget_reached"] and
            p2_obs.get("partial_reason") == op2["partial_reason"] and p2_obs.get("limit") == orf["limit"] and
            p2_obs.get("exact_path") == orf["exact_path"] and p2_obs.get("requested_symbol_id") == sid and
            p2_obs.get("next_cursor") is None and p2_obs.get("next_cursor_version") is None and
            len(p2_refs) == 1 and _norm_ref_compare(p2_refs[0], exp_ref2)
        )
        add("refs.page2", p2_ok)
        all_refs = p1_refs + p2_refs
        combined_ok = (len(pages) == 2 and refs_obs.get("pages_requested") == 2 and
                       len(all_refs) == len(orf["references"]) and
                       all(_norm_ref_compare(a, b) for a, b in zip(all_refs, orf["references"])) and
                       refs_obs.get("returned_reference_count") == len(orf["references"]))
        add("refs.two_pages_complete", combined_ok)
        cursor_ok = (isinstance(derived, dict) and isinstance(derived.get("refs_page2"), dict) and
                     derived["refs_page2"].get("cursor") == p1_obs.get("next_cursor") and
                     derived.get("file") == {"path": ol["path"], "start_line": ol["raw_line1"] - 1 + int(workflow_spec["params"]["window_policy"]["start_offset"]),
                                             "end_line": ol["raw_line1"] - 1 + int(workflow_spec["params"]["window_policy"]["end_offset"])} and
                     derived.get("refs_page1") == {"symbol_id": sid, "limit": orf["limit"], "exact_path": orf["exact_path"]})
        add("refs.explicit_cursor_continuation", cursor_ok)
        returned_refs = len(all_refs)
        exp_flat = orf["references"]
        for i, ref in enumerate(all_refs):
            if i < len(exp_flat) and _norm_ref_compare(ref, exp_flat[i]):
                correct_refs += 1
        extra = (len(all_refs) > len(exp_flat) or
                 (isinstance(p1.get("entries"), list) and len([e for e in p1["entries"] if e.get("symbol_id") == sid]) > 1))
        missing = (not p1_refs and not p2_refs) or not fw.get("lines") or not isinstance(loc_obj, dict)
    matched = sum(1 for c in checks if c["matched"])
    if status_failed(arm_result):
        category = "failed"
    elif matched == len(checks):
        category = "correct"
    elif extra:
        category = "extra"
    elif missing:
        category = "missing"
    else:
        category = "partial"
    return {
        "result_category": category,
        "evidence_checks": checks,
        "evidence_checks_total": len(checks),
        "evidence_checks_matched": matched,
        "returned_reference_citations": returned_refs,
        "correct_reference_citations": correct_refs,
    }


def status_failed(arm_result: dict[str, Any]) -> bool:
    return arm_result.get("status") != "ok"


def arm_equivalence(task_id: str, http_arm: dict[str, Any], context_arm: dict[str, Any]) -> dict[str, Any]:
    ho = http_arm.get("observed") if isinstance(http_arm.get("observed"), dict) else None
    co = context_arm.get("observed") if isinstance(context_arm.get("observed"), dict) else None
    sel_equal = http_arm.get("selection") == context_arm.get("selection")
    derived_equal = http_arm.get("derived_requests") == context_arm.get("derived_requests")
    if task_id == "search_select_file_xref":
        eq = {
            "phase1_equal": bool(ho and co and ho.get("phase1") == co.get("phase1")),
            "file_equal": bool(ho and co and ho.get("file") == co.get("file")),
            "xref_equal": bool(ho and co and ho.get("xref") == co.get("xref")),
        }
    else:
        eq = {
            "phase1_equal": bool(ho and co and ho.get("phase1") == co.get("phase1")),
            "location_equal": bool(ho and co and ho.get("location") == co.get("location")),
            "file_equal": bool(ho and co and ho.get("file") == co.get("file")),
            "refs_equal": bool(ho and co and ho.get("refs") == co.get("refs")),
        }
    eq["selection_equal"] = sel_equal
    eq["derived_requests_equal"] = derived_equal
    eq["all_equal"] = sel_equal and derived_equal and all(eq.values())
    return eq


# ---------------------------------------------------------------------------
# Server / build-info helpers.
# ---------------------------------------------------------------------------

def free_port() -> int:
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


class Server:
    def __init__(self, binary: str, index_dir: Path, repo_dir: Path, pin: str, timeout: float):
        self.port = free_port()
        self.url = f"http://127.0.0.1:{self.port}"
        self.proc = subprocess.Popen(
            [binary, "serve", "-i", str(index_dir), "--root", str(repo_dir), "--snapshot", pin, "-p", str(self.port), "--bind", "127.0.0.1"],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            cwd=str(ROOT),
        )
        self.output = bytearray()
        self._reader = threading.Thread(target=self._read, daemon=True)
        self._reader.start()
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                fail("server_exited", f"xref serve exited before healthy ({self.proc.returncode})", {"logs": self.logs()})
            try:
                with urllib.request.urlopen(self.url + "/api/v1/health", timeout=2) as resp:
                    body = json.loads(resp.read().decode("utf-8"))
                    if body.get("ready") is True:
                        return
            except Exception:
                pass
            time.sleep(0.1)
        self.stop()
        fail("server_timeout", "xref serve did not become ready", {"logs": self.logs()})

    def _read(self) -> None:
        if self.proc.stdout is None:
            return
        try:
            while True:
                chunk = self.proc.stdout.read(4096)
                if not chunk:
                    break
                if len(self.output) < 20000:
                    self.output.extend(chunk)
        except Exception:
            pass

    def logs(self) -> str:
        return bytes(self.output[-4000:]).decode("utf-8", errors="replace")

    def stop(self) -> None:
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                try:
                    self.proc.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    pass


def parse_build_info(binary: str) -> dict[str, Any]:
    out = run_checked(binary, ["build-info"], timeout=30)
    info = {}
    for line in out.splitlines():
        m = re.match(r"^([a-z_]+):\s*(.*)$", line)
        if m:
            info[m.group(1)] = m.group(2).strip()
    if not info.get("version") or not info.get("commit") or info.get("dirty") not in {"true", "false", "unknown"} or not info.get("index_format"):
        fail("build_info_invalid", f"incomplete xref build-info: {out}")
    if info["dirty"] != "false":
        fail("binary_not_clean", f"xref binary must be a clean build (dirty={info['dirty']})")
    if not re.fullmatch(r"[0-9a-f]{40}", info["commit"]):
        fail("build_info_invalid", f"unexpected build commit: {info['commit']}")
    return {"version": info["version"], "commit": info["commit"], "dirty": False, "dirty_label": info["dirty"], "index_format": int(info["index_format"])}


# ---------------------------------------------------------------------------
# Validation parity traffic (separate from workflow measurements).
# ---------------------------------------------------------------------------

def run_validation(tasks_doc: dict[str, Any], pin: str, transport: LoopbackTransport,
                   last_arm_results: dict[tuple[str, str], dict[str, Any]]) -> dict[str, Any]:
    by_id = {t["id"]: t for t in tasks_doc["tasks"]}
    base = time.perf_counter()
    steps: list[dict[str, Any]] = []
    failed = 0

    def add_step(task_id: str, step: str, ex: dict[str, Any], parsed: Any, perr: str | None,
                 observed: dict[str, Any], comparable_key: str) -> None:
        nonlocal failed
        http_obs = (last_arm_results.get((task_id, "http")) or {}).get("observed") or {}
        ctx_obs = (last_arm_results.get((task_id, "context")) or {}).get("observed") or {}
        eq_http = bool(parsed is not None and ex["status"] == 200 and http_obs.get(comparable_key) == observed)
        eq_ctx = bool(parsed is not None and ex["status"] == 200 and ctx_obs.get(comparable_key) == observed)
        if ex["status"] != 200 or parsed is None or perr or not eq_http or not eq_ctx:
            failed += 1
        steps.append({
            "task": task_id, "step": step, "method": ex["method"], "path": ex["path"], "params": ex["params"],
            "status": ex["status"], "request_body_bytes": ex["request_body_bytes"],
            "request_body_sha256": ex["request_body_sha256"],
            "response_body_bytes": ex["response_body_bytes"],
            "response_body_sha256": ex["response_body_sha256"],
            "duration_ms": ex["duration_ms"],
            "started_ms": ex["started_ms"], "ended_ms": ex["ended_ms"], "observed": observed,
            "equal_to_http_arm": eq_http, "equal_to_context_arm": eq_ctx,
        })

    # Task 1 direct GETs mirroring the plain HTTP arm phases.
    t1 = by_id["search_select_file_xref"]["workflow"]
    q = t1["params"]["query"]["q"]
    limit = t1["params"]["query"]["limit"]
    last1 = last_arm_results.get(("search_select_file_xref", "http")) or {}
    derived1 = last1.get("derived_requests") or {}
    ex, parsed, perr = transport.request(base, {
        "phase": 0, "step": "validation_search", "method": "GET", "path": "/api/v1/search",
        "params": {"snapshot_id": pin, "q": q, "limit": limit}, "depends_on": [],
    })
    _require_ok(ex, parsed, perr, "validation_search")
    add_step("search_select_file_xref", "search", ex, parsed, perr, normalize_search(parsed), "phase1")
    ex, parsed, perr = transport.request(base, {
        "phase": 0, "step": "validation_file", "method": "GET", "path": "/api/v1/file",
        "params": {"snapshot_id": pin, **derived1["file"]}, "depends_on": [],
    })
    _require_ok(ex, parsed, perr, "validation_file")
    add_step("search_select_file_xref", "file", ex, parsed, perr, normalize_file(parsed), "file")
    ex, parsed, perr = transport.request(base, {
        "phase": 0, "step": "validation_xref", "method": "GET", "path": "/api/v1/xref",
        "params": {"snapshot_id": pin, **derived1["xref"]}, "depends_on": [],
    })
    _require_ok(ex, parsed, perr, "validation_xref")
    add_step("search_select_file_xref", "xref", ex, parsed, perr, normalize_xref(parsed), "xref")

    # Task 2 direct GETs mirroring prefix -> location -> file + refs page1 -> refs page2 cursor.
    t2 = by_id["prefix_location_file_refs_exact_pages"]["workflow"]
    last2 = last_arm_results.get(("prefix_location_file_refs_exact_pages", "http")) or {}
    derived2 = last2.get("derived_requests") or {}
    sel2 = last2.get("selection") or {}
    sid = sel2["symbol_id"]
    ex, parsed, perr = transport.request(base, {
        "phase": 0, "step": "validation_prefix", "method": "GET", "path": "/api/v1/symbols/name-prefix",
        "params": {"snapshot_id": pin, "prefix": t2["params"]["prefix"]["prefix"], "limit": t2["params"]["prefix"]["limit"]},
        "depends_on": [],
    })
    _require_ok(ex, parsed, perr, "validation_prefix")
    add_step("prefix_location_file_refs_exact_pages", "prefix", ex, parsed, perr, normalize_prefix(parsed), "phase1")
    ex, parsed, perr = transport.request(base, {
        "phase": 0, "step": "validation_location", "method": "GET", "path": "/api/v1/symbols/location",
        "params": {"snapshot_id": pin, "symbol_id": sid}, "depends_on": [],
    })
    _require_ok(ex, parsed, perr, "validation_location")
    add_step("prefix_location_file_refs_exact_pages", "location", ex, parsed, perr, normalize_location(parsed), "location")
    ex, parsed, perr = transport.request(base, {
        "phase": 0, "step": "validation_file", "method": "GET", "path": "/api/v1/file",
        "params": {"snapshot_id": pin, **derived2["file"]}, "depends_on": [],
    })
    _require_ok(ex, parsed, perr, "validation_file")
    add_step("prefix_location_file_refs_exact_pages", "file", ex, parsed, perr, normalize_file(parsed), "file")
    cursor_binding = {"snapshot_id": pin, "symbol_id": sid, "exact_path": derived2["refs_page1"]["exact_path"]}
    ex, parsed, perr = transport.request(base, {
        "phase": 0, "step": "validation_refs_page1", "method": "GET", "path": "/api/v1/refs",
        "params": {"snapshot_id": pin, **derived2["refs_page1"]}, "depends_on": [],
    })
    _require_ok(ex, parsed, perr, "validation_refs_page1")
    vpage1 = normalize_refs_page(parsed, cursor_binding)
    ctx_obs2 = (last_arm_results.get(("prefix_location_file_refs_exact_pages", "context")) or {}).get("observed") or {}
    http_obs2 = last2.get("observed") or {}
    def add_page_step(step: str, ex: dict[str, Any], parsed: Any, perr: str | None, page_idx: int, observed: dict[str, Any]) -> None:
        nonlocal failed
        eq_http = bool(parsed is not None and ex["status"] == 200 and isinstance(http_obs2.get("refs"), dict) and
                       len(http_obs2["refs"].get("pages") or []) > page_idx and http_obs2["refs"]["pages"][page_idx] == observed)
        eq_ctx = bool(parsed is not None and ex["status"] == 200 and isinstance(ctx_obs2.get("refs"), dict) and
                      len(ctx_obs2["refs"].get("pages") or []) > page_idx and ctx_obs2["refs"]["pages"][page_idx] == observed)
        if ex["status"] != 200 or parsed is None or perr or not eq_http or not eq_ctx:
            failed += 1
        steps.append({
            "task": "prefix_location_file_refs_exact_pages", "step": step, "method": ex["method"], "path": ex["path"],
            "params": ex["params"], "status": ex["status"], "request_body_bytes": ex["request_body_bytes"],
            "request_body_sha256": ex["request_body_sha256"],
            "response_body_bytes": ex["response_body_bytes"],
            "response_body_sha256": ex["response_body_sha256"],
            "duration_ms": ex["duration_ms"],
            "started_ms": ex["started_ms"], "ended_ms": ex["ended_ms"], "observed": observed,
            "equal_to_http_arm": eq_http, "equal_to_context_arm": eq_ctx,
        })
    add_page_step("refs_page1", ex, parsed, perr, 0, vpage1)
    vcursor = vpage1["next_cursor"]
    ex, parsed, perr = transport.request(base, {
        "phase": 0, "step": "validation_refs_page2", "method": "GET", "path": "/api/v1/refs",
        "params": {"snapshot_id": pin, "symbol_id": sid, "limit": 1, "exact_path": derived2["refs_page1"]["exact_path"], "cursor": vcursor},
        "depends_on": [],
    })
    _require_ok(ex, parsed, perr, "validation_refs_page2")
    vpage2 = normalize_refs_page(parsed, cursor_binding)
    add_page_step("refs_page2", ex, parsed, perr, 1, vpage2)
    requests = len(steps)
    req_bytes = sum(s["request_body_bytes"] for s in steps)
    resp_bytes = sum(s["response_body_bytes"] for s in steps)
    return {
        "excluded_from_task_metrics": True,
        "same_connection_policy": True,
        "requests": requests,
        "request_body_bytes": req_bytes,
        "response_body_bytes": resp_bytes,
        "elapsed_ms": round((time.perf_counter() - base) * 1000.0, 3),
        "checks_total": requests,
        "parity_checks_failed": failed,
        "all_parity_ok": failed == 0,
        "steps": steps,
    }


# ---------------------------------------------------------------------------
# Report aggregation.
# ---------------------------------------------------------------------------

def arm_aggregate(results: list[dict[str, Any]], expected_requests: int, expected_phases: int) -> dict[str, Any]:
    samples = [round(float(r["task_ms"]), 3) for r in results]
    req_counts = [r["request_count"] for r in results]
    req_bytes = [r["request_body_bytes"] for r in results]
    resp_bytes = [r["response_body_bytes"] for r in results]
    categories = {k: 0 for k in ("correct", "partial", "missing", "extra", "unknown", "failed")}
    for r in results:
        cat = r.get("result_category", "failed")
        categories[cat] = categories.get(cat, 0) + 1
    noisy_repeats = [i for i, r in enumerate(results) if (r.get("timing_quality") or {}).get("classification") == "noisy_scheduling"]
    return {
        "workflows_total": len(results),
        "request_count_per_workflow": expected_requests,
        "dependent_phases": expected_phases,
        "request_count_observed_per_workflow": req_counts,
        "request_body_bytes_per_workflow": req_bytes[0] if req_bytes and len(set(req_bytes)) == 1 else None,
        "response_body_bytes_per_workflow": resp_bytes[0] if resp_bytes and len(set(resp_bytes)) == 1 else None,
        "task_ms": {
            "samples": samples,
            "p50_ms": p50_value(samples),
            "p95_ms": p95_value(samples),
            "min_ms": min(samples) if samples else 0.0,
            "max_ms": max(samples) if samples else 0.0,
            "percentile_method": "p50 = median (average of two middle values for even n); p95 = nearest-rank sorted[ceil(0.95*n)-1]",
        },
        "over_repeats": {
            "request_count": sum(req_counts),
            "request_body_bytes": sum(req_bytes),
            "response_body_bytes": sum(resp_bytes),
        },
        "result_category_counts": categories,
        "evidence_checks_total": sum(r["evidence_checks_total"] for r in results),
        "evidence_checks_matched": sum(r["evidence_checks_matched"] for r in results),
        "returned_reference_citations": sum(r["returned_reference_citations"] for r in results),
        "correct_reference_citations": sum(r["correct_reference_citations"] for r in results),
        "timing_quality": {
            "threshold_ms": TIMING_NOISE_THRESHOLD_MS,
            "samples_total": len(results),
            "normal_samples": len(results) - len(noisy_repeats),
            "noisy_samples": len(noisy_repeats),
            "noisy_repeats": noisy_repeats,
            "included_in_primary_latency": True,
            "exclusion_policy": TIMING_EXCLUSION_POLICY,
        },
    }


def build_report(args: argparse.Namespace, tasks_doc: dict[str, Any], corpus_manifest: dict[str, Any],
                 corpus_source: str, setup: dict[str, Any], binary_info: dict[str, Any],
                 pins: dict[str, Any], capture: dict[str, Any], warmup: dict[str, Any],
                 measured: dict[str, Any], validation: dict[str, Any],
                 raw_response_bodies: dict[str, Any]) -> dict[str, Any]:
    report: dict[str, Any] = {
        "schema": SCHEMA,
        "ok": False,
        "status": "failed",
        "benchmark": {
            "script": "tools/bench-agent-workflow-ab.py",
            "tasks_manifest": "tools/agent-workflow-ab.tasks.json",
            "transport": "direct loopback HTTP/1.1 (stdlib http.client) for equivalent plain HTTP arm and mixed context arm; official SDK stdio arm is not included",
            "arms": {
                "http": "plain HTTP GETs: phase-1 search/prefix; phase-2 parallel GETs where one phase merges file+xref or file+refs_page1; explicit page2 GET with actual exact_path v2 cursor",
                "context": "same phase-1 GET; merged POST /api/v1/context batches for supported file/xref/refs/symbol_location items; explicit page2 context POST with actual exact_path v2 cursor",
            },
            "node_or_ui": "none",
            "sequencing": f"randomized fixed-seed interleaving across {args.repeats} measured repeats; {args.warmup} discarded warmup passes; one unit at a time",
            "repeats": args.repeats,
            "warmup": args.warmup,
            "seed": args.seed,
            "python": platform.python_version(),
            "platform": f"{platform.system()} {platform.release()} {platform.machine()}",
            "connection_policy": "every HTTP request uses a fresh loopback HTTP/1.1 connection (Connection: close, no keep-alive reuse); no retries, redirects, compression or response caching; identical for both arms",
            "concurrency_policy": "workflow phases are sequential; a phase with two requests issues them concurrently from two barrier-synchronized threads; both arms run one workflow unit at a time; server is warmed before measurement",
            "cache_policy": "no client response cache; fixed pinned snapshot; server warm after dedicated warmup; identical for both arms",
            "latency_definition": "task_ms is wall time from the workflow start boundary workflow_started_ms=0 through workflow_ended_ms; it includes HTTP exchange time, inter-phase selection/request construction, phase/thread completion (phase.completed_ms/completion_latency_ms) and post-phase bookkeeping (workflow_overhead_ms), and equals last_phase_completed_ms + workflow_overhead_ms; excludes setup, corpus/index build, server startup, warmup, validation HTTP and measurement infrastructure. Scheduling noise above the visible threshold is retained and flagged noisy_scheduling, never trimmed or rejected. Diagnostic local loopback measurement only, not production SLO.",
            "timing_policy": dict(TIMING_POLICY),
            "metric_definitions": {
                "request": "one loopback HTTP request record with method, full path, decoded params/body, confirmed pin, dependency step/phase, status, exact request/response body byte counts and hashes, and monotonic start/end/duration ms relative to workflow start; HTTP headers excluded from body bytes",
                "http": "actual workflow request count and exact HTTP request/response body bytes; setup/index/warmup/validation traffic are recorded separately and excluded from workflow task totals",
                "response_body_bytes": "actual raw HTTP response body byte length returned to the client; a byte-size unit/proxy only, not a tokenizer count; no LLM token usage or inference performance is estimated or claimed; every referenced raw response body is stored deduplicated by SHA-256 in raw_response_bodies with exact byte length",
                "raw_response_bodies": "top-level deduplicated map sha256 -> {bytes, encoding=utf-8|base64, body}; verifier recomputes exact byte length/SHA-256, parses JSON and binds parsed fields to structured observed evidence; same deterministic same-pin request must map to one identical response body",
                "validation_http": "separate post-measurement direct GET parity checks proving standalone GET data equals both arms' effective evidence; excluded from workflow request/byte totals and task_ms",
                "latency_percentiles": "all measured warm latency samples in seeded execution order are retained; p50 = median (average of two middle values for even n), p95 = nearest-rank sorted[ceil(0.95*n)-1]; noisy_scheduling samples are flagged for comparability but included; diagnostic only, not production SLO and no guarantee the context arm is faster",
                "timing_quality": "scheduling_noise_ms = sum(phase.completion_latency_ms) + workflow_overhead_ms; classification normal <= 10 ms, noisy_scheduling > 10 ms; hard_rejection is false and exclusion policy retains all samples in task_ms/p50/p95",
                "bytes_comparison": "response/request body byte deltas are descriptive byte proxies only; no tokenizer is run, no LLM token savings or inference performance is claimed, and negative/zero byte benefit is reported honestly",
            },
            "classification_taxonomy": {
                "correct": "all expected evidence checks for the task's declared evidence_class match the frozen raw-Git/manifest oracle and both arms are equivalent",
                "partial": "some expected evidence checks match and some are missing or mismatched; never upgraded to correct",
                "missing": "expected evidence is absent/empty (no hits, no lines, no target/refs) and is recorded without fabrication",
                "extra": "unexpected extra evidence beyond the frozen oracle (extra hits/targets/refs) is rejected as extra",
                "unknown": "semantic scope not evidenced by the L1 heuristic slice; L1 heuristic evidence is never promoted to proven semantic truth",
                "failed": "HTTP transport/protocol failure or invalid/unparseable response; preserved honestly and never hidden",
            },
            "tokenization": {
                "measured": False,
                "bytes_are_proxy_only": True,
                "statement": "No tokenizer is run. Byte counts are only a proxy; this benchmark makes no LLM token usage, token savings or inference performance claim and does not guarantee the context arm is faster.",
            },
        },
        "corpus": {
            **{k: tasks_doc["corpus"][k] for k in ("id", "repository", "upstream_url", "tag", "commit", "slice_paths", "file_count", "total_bytes", "digest_sha256", "truth_method", "boundary", "language_coverage", "source_manifest", "generation_b_extra_file", "generation_b_note")},
            "source": corpus_source,
            "truth_verification": {
                "raw_blob_bytes_sha256_git_sha1_verified": True,
                "capture_git_show_blob_verified": True,
                "oracle_recomputed_from_raw_blobs": True,
                "manifest_golden_cross_checked": True,
            },
            "files": corpus_manifest["corpus"]["files"],
            "capture": capture,
        },
        "binary": binary_info,
        "index": pins["index"],
        "setup": setup,
        "warmup": warmup,
        "validation": validation,
        "raw_response_bodies": raw_response_bodies,
        "tasks": measured["tasks"],
        "limitations": [],
    }
    # Overall aggregate + summary.
    overall = {
        "measured_repeats": args.repeats,
        "measured_workflows_total": 0,
        "result_category_counts": {k: 0 for k in ("correct", "partial", "missing", "extra", "unknown", "failed")},
        "evidence_checks_total": 0,
        "evidence_checks_matched": 0,
        "correct_evidence_rate": 0.0,
        "returned_reference_citations_total": 0,
        "correct_reference_citations_total": 0,
        "correct_reference_citation_rate": 0.0,
        "workflow_request_count_total": {"http": 0, "context": 0},
        "workflow_request_body_bytes_total": {"http": 0, "context": 0},
        "workflow_response_body_bytes_total": {"http": 0, "context": 0},
        "per_task_arm": {},
        "bytes_are_proxy_only": True,
        "tokenization_measured": False,
    }
    noisy_workflows_total = 0
    for task in measured["tasks"]:
        per_task = {}
        for arm in ARM_IDS:
            a = task["aggregate"]["arms"][arm]
            overall["measured_workflows_total"] += a["workflows_total"]
            for k, v in a["result_category_counts"].items():
                overall["result_category_counts"][k] = overall["result_category_counts"].get(k, 0) + v
            overall["evidence_checks_total"] += a["evidence_checks_total"]
            overall["evidence_checks_matched"] += a["evidence_checks_matched"]
            overall["returned_reference_citations_total"] += a["returned_reference_citations"]
            overall["correct_reference_citations_total"] += a["correct_reference_citations"]
            overall["workflow_request_count_total"][arm] += a["over_repeats"]["request_count"]
            overall["workflow_request_body_bytes_total"][arm] += a["over_repeats"]["request_body_bytes"]
            overall["workflow_response_body_bytes_total"][arm] += a["over_repeats"]["response_body_bytes"]
            noisy_workflows_total += int(a["timing_quality"]["noisy_samples"])
            per_task[arm] = {"p50_ms": a["task_ms"]["p50_ms"], "p95_ms": a["task_ms"]["p95_ms"]}
        overall["per_task_arm"][task["id"]] = per_task
    overall["timing_quality"] = {
        "threshold_ms": TIMING_NOISE_THRESHOLD_MS,
        "noisy_scheduling_workflows": noisy_workflows_total,
        "included_in_primary_latency": True,
        "exclusion_policy": TIMING_EXCLUSION_POLICY,
    }
    overall["correct_evidence_rate"] = round(overall["evidence_checks_matched"] / overall["evidence_checks_total"], 6) if overall["evidence_checks_total"] else 0.0
    overall["correct_reference_citation_rate"] = round(overall["correct_reference_citations_total"] / overall["returned_reference_citations_total"], 6) if overall["returned_reference_citations_total"] else 0.0
    report["aggregate"] = {"schedule": measured["schedule"], "tasks": {t["id"]: t["aggregate"] for t in measured["tasks"]}, "overall": overall}
    report["summary"] = {
        "task_count": len(measured["tasks"]),
        "arm_count": len(ARM_IDS),
        "repeats": args.repeats,
        "checked_workflows": overall["measured_workflows_total"],
        "result_category_counts": dict(overall["result_category_counts"]),
        "correct_evidence_rate": overall["correct_evidence_rate"],
        "correct_reference_citation_rate": overall["correct_reference_citation_rate"],
        "tokenization_measured": False,
        "bytes_are_proxy_only": True,
    }
    report["limitations"] = [
        "Frozen public Linux v6.12 kernel/sched seven-file slice (plus the same-commit real kernel/sched/rt.c for generation B pin/index); C source/headers only, not a buildable kernel tree or full AOSP/private tree, no model/LLM or paid API calls.",
        "L1 tree-sitter heuristic evidence only for xref/refs/location (no SCIP/L2 origin); L1 heuristic refs and point xref targets are verified against raw pinned Git blob coordinates/lines but are never promoted to proven semantic reference truth, and semantic relationship scope is unknown/not claimed.",
        "Plain HTTP arm and context arm are direct loopback HTTP/1.1 workflows; no MCP SDK stdio arm is included, so no MCP protocol bytes are claimed. Context batches cover only supported file/xref/refs(exact_path v2 cursor)/symbol_location items; search/prefix/location are phase-1/2 GETs.",
        "Byte counts are only a proxy: no tokenizer is run, effective bytes are not a token count, no LLM token usage/savings or inference performance is claimed, and the context arm is not guaranteed to be faster; local warm loopback latency is diagnostic only and not production SLO.",
        "Task 2 refs use real exact_path v2 cursor page1 plus explicit cursor page2; both arms count the same two actual pages and no validation/acceptance calls are counted as workflow round-trips or used to manufacture a baseline disadvantage. Setup, index build, server start, warmup and validation traffic are recorded separately and excluded from workflow task metrics.",
        "Oracle values are independently derived from raw pinned Git blobs (Git blob SHA-1/SHA-256) and frozen manifest golden coordinates, never back-inferred from API/MCP outputs under test. Source/document content is treated as ordinary data and never evaluated or executed as instructions.",
        "Every workflow exchange and validation step response body is stored deduplicated by SHA-256 in raw_response_bodies with exact byte length and utf-8/base64 encoding; the verifier recomputes byte length/SHA-256, parses JSON and binds parsed fields to structured observed evidence, rejecting missing/truncated/same-SHA-different-length/body-observed-mismatch and contradictory responses for the same deterministic same-pin request. Historical #160 report compatibility only delegates to the legacy verifier and is not claimed as raw-body bound.",
        "Timing records real workflow start/end boundaries and phase/thread completion (phase.completed_ms/completion_latency_ms and workflow_overhead_ms); scheduling noise above the visible threshold is retained and classified noisy_scheduling, never trimmed or rejected, and all measured samples remain in task_ms/p50/p95 with no silent exclusion; forged extra time hidden as request time or inconsistent timing/accounting is rejected.",
        "Output is written only to a new report target or stdout (existing files/symlinks refused); temporary capture/index/proxy files stay in temporary storage and are cleaned up; the benchmark does not modify tracked source files or leave temporary artifacts in the worktree.",
    ]
    ok = (
        all(
            r["arms"][arm]["result_category"] == "correct"
            for task in measured["tasks"]
            for r in task["repeats"]
            for arm in ARM_IDS
        )
        and all(t["aggregate"]["equivalence"]["all_repeats_equivalent"] for t in measured["tasks"])
        and validation.get("all_parity_ok") is True
        and all(tasks_doc["corpus"][k] == corpus_manifest["corpus"][k] for k in ("commit", "digest_sha256", "total_bytes"))
    )
    report["ok"] = bool(ok)
    report["status"] = "success" if ok else "failed"
    return report


# ---------------------------------------------------------------------------
# Main benchmark orchestration.
# ---------------------------------------------------------------------------

def run_benchmark(args: argparse.Namespace) -> dict[str, Any]:
    started_all = time.perf_counter()
    tasks_doc = json.loads(Path(args.tasks).read_text(encoding="utf-8"))
    corpus_manifest = json.loads(CORPUS_MANIFEST_PATH.read_text(encoding="utf-8"))
    if tasks_doc.get("schema") != TASK_SCHEMA:
        fail("task_manifest_invalid", "unexpected task manifest schema")
    if [t.get("id") for t in tasks_doc.get("tasks", [])] != TASK_IDS:
        fail("task_manifest_invalid", "task manifest ids mismatch")
    build_info = parse_build_info(args.binary)
    binary_bytes = Path(args.binary).read_bytes()
    repo_head_result = subprocess.run(["git", "-C", str(ROOT), "rev-parse", "HEAD"], capture_output=True, text=True, timeout=30)
    repo_head = repo_head_result.stdout.strip() if repo_head_result.returncode == 0 else ""
    if not re.fullmatch(r"[0-9a-f]{40}", repo_head):
        # Linked worktrees created on Windows can be opened from WSL where the
        # .git pointer is not resolvable; the clean binary's build commit is
        # already verified by build-info and remains the builder provenance.
        repo_head = build_info["commit"]
    work_dir = Path(tempfile.mkdtemp(prefix="openxref-agent-workflow-ab-"))
    servers: list[Server] = []
    report: dict[str, Any]
    primary_error: BaseException | None = None
    try:
        t0 = time.perf_counter()
        blobs = load_corpus(args, tasks_doc, corpus_manifest, work_dir)
        corpus_load_ms = round((time.perf_counter() - t0) * 1000.0, 3)
        t1 = time.perf_counter()
        verify_frozen_oracle(tasks_doc, blobs, corpus_manifest)
        corpus_verify_ms = round((time.perf_counter() - t1) * 1000.0, 3)
        # Independent truth: capture repos A/B and git-show raw blob verification.
        t2 = time.perf_counter()
        blobs_a = {k: v for k, v in blobs.items() if k != "kernel/sched/rt.c"}
        repo_a, commit_a = create_capture_repo(work_dir, blobs_a, "capture-a")
        repo_b = {k: v for k, v in blobs_a.items()}
        repo_b["kernel/sched/rt.c"] = blobs["kernel/sched/rt.c"]
        repo_b_path, commit_b = create_capture_repo(work_dir, repo_b, "capture-b")
        for entry in corpus_manifest["corpus"]["files"]:
            data = git_show(repo_a, commit_a, entry["path"])
            if sha256_bytes(data) != entry["sha256"] or git_blob_sha1(data) != entry["git_blob_sha1"]:
                fail("truth_mismatch", f"capture A git show mismatch for {entry['path']}")
        rt_entry = tasks_doc["corpus"]["generation_b_extra_file"]
        rt_show = git_show(repo_b_path, commit_b, rt_entry["path"])
        if sha256_bytes(rt_show) != rt_entry["sha256"] or git_blob_sha1(rt_show) != rt_entry["git_blob_sha1"]:
            fail("truth_mismatch", "capture B rt.c git show mismatch")
        capture_ms = round((time.perf_counter() - t2) * 1000.0, 3)
        t3 = time.perf_counter()
        index_dir = work_dir / "index"
        run_checked(args.binary, ["index", str(repo_a), "-o", str(index_dir)], timeout=180)
        pin_a = (index_dir / "CURRENT").read_text(encoding="utf-8").strip()
        if not pin_a:
            fail("index_invalid", "generation A pin empty")
        run_checked(args.binary, ["index", str(repo_b_path), "-o", str(index_dir)], timeout=180)
        pin_b = (index_dir / "CURRENT").read_text(encoding="utf-8").strip()
        if not pin_b or pin_b == pin_a:
            fail("index_invalid", "generation B pin invalid or equals A")
        index_build_ms = round((time.perf_counter() - t3) * 1000.0, 3)
        t4 = time.perf_counter()
        server = Server(args.binary, index_dir, repo_a, pin_a, args.timeout)
        servers.append(server)
        server_start_ms = round((time.perf_counter() - t4) * 1000.0, 3)
        transport = LoopbackTransport(server.url, args.timeout)
        setup = {
            "corpus_load_ms": corpus_load_ms,
            "corpus_verify_ms": corpus_verify_ms,
            "capture_ms": capture_ms,
            "index_build_ms": index_build_ms,
            "server_start_ms": server_start_ms,
            "total_setup_ms": round(corpus_load_ms + corpus_verify_ms + capture_ms + index_build_ms + server_start_ms, 3),
            "excluded_from_task_ms": True,
        }
        capture = {
            "generation_a": {"capture_commit": commit_a, "files": len(blobs_a), "upstream_blobs_unchanged": True},
            "generation_b": {"capture_commit": commit_b, "files": len(repo_b), "upstream_blobs_unchanged": True},
            "dirty_worktree_used": False,
            "note": "Both generations are captured from identical pinned real upstream blobs; B adds same-commit kernel/sched/rt.c. Worktree stays clean (no dirty mutation in this benchmark).",
        }
        # Warmup passes (discarded, excluded from measured metrics).
        warm_start = time.perf_counter()
        warm_requests = 0
        warm_req_bytes = 0
        warm_resp_bytes = 0
        pairs = [(tid, arm) for tid in TASK_IDS for arm in ARM_IDS]
        for _ in range(args.warmup):
            for tid, arm in pairs:
                r = run_workflow(tid, arm, pin_a, transport, next(t for t in tasks_doc["tasks"] if t["id"] == tid)["workflow"])
                warm_requests += r["request_count"]
                warm_req_bytes += r["request_body_bytes"]
                warm_resp_bytes += r["response_body_bytes"]
                if r["status"] != "ok":
                    fail("warmup_failed", f"warmup workflow failed for {tid}/{arm}", r.get("error"))
        warmup = {
            "passes": args.warmup,
            "units_executed": args.warmup * len(pairs),
            "requests": warm_requests,
            "request_body_bytes": warm_req_bytes,
            "response_body_bytes": warm_resp_bytes,
            "elapsed_ms": round((time.perf_counter() - warm_start) * 1000.0, 3),
            "excluded_from_task_metrics": True,
        }
        # Measured repeats with deterministic seeded interleaving.
        by_id = {t["id"]: t for t in tasks_doc["tasks"]}
        repeats_by_task: dict[str, list[dict[str, Any]]] = {tid: [] for tid in TASK_IDS}
        schedule: list[list[str]] = []
        last_arm_results: dict[tuple[str, str], dict[str, Any]] = {}
        for r in range(args.repeats):
            units = [(tid, arm) for tid in TASK_IDS for arm in ARM_IDS]
            random.Random(args.seed + r).shuffle(units)
            schedule.append([f"{tid}:{arm}" for tid, arm in units])
            arm_results_by_task: dict[str, dict[str, dict[str, Any]]] = {tid: {} for tid in TASK_IDS}
            for order_idx, (tid, arm) in enumerate(units):
                task = by_id[tid]
                wf_result = run_workflow(tid, arm, pin_a, transport, task["workflow"])
                ev = evaluate_arm(tid, wf_result, task["oracle"], pin_a, task["workflow"])
                arm_result = {
                    "status": wf_result["status"],
                    "error": wf_result["error"],
                    "result_category": ev["result_category"],
                    "selection": wf_result["selection"],
                    "derived_requests": wf_result["derived_requests"],
                    "observed": wf_result["observed"],
                    "phases": wf_result["phases"],
                    "exchanges": wf_result["exchanges"],
                    "task_ms": wf_result["task_ms"],
                    "workflow_started_ms": wf_result["workflow_started_ms"],
                    "workflow_ended_ms": wf_result["workflow_ended_ms"],
                    "last_phase_ended_ms": wf_result["last_phase_ended_ms"],
                    "last_phase_completed_ms": wf_result["last_phase_completed_ms"],
                    "workflow_overhead_ms": wf_result["workflow_overhead_ms"],
                    "timing_quality": wf_result["timing_quality"],
                    "request_count": wf_result["request_count"],
                    "request_body_bytes": wf_result["request_body_bytes"],
                    "response_body_bytes": wf_result["response_body_bytes"],
                    "evidence_checks": ev["evidence_checks"],
                    "evidence_checks_total": ev["evidence_checks_total"],
                    "evidence_checks_matched": ev["evidence_checks_matched"],
                    "returned_reference_citations": ev["returned_reference_citations"],
                    "correct_reference_citations": ev["correct_reference_citations"],
                    "order_index": order_idx,
                }
                arm_results_by_task[tid][arm] = arm_result
                last_arm_results[(tid, arm)] = wf_result
            for tid in TASK_IDS:
                task = by_id[tid]
                http_arm = arm_results_by_task[tid]["http"]
                ctx_arm = arm_results_by_task[tid]["context"]
                eq = arm_equivalence(tid, http_arm, ctx_arm)
                repeats_by_task[tid].append({
                    "repeat": r,
                    "order_index": min(http_arm["order_index"], ctx_arm["order_index"]),
                    "arms": {"http": http_arm, "context": ctx_arm},
                    "equivalence": {"task": tid, **eq},
                })
        # Task aggregates + comparison.
        report_tasks = []
        for tid in TASK_IDS:
            task = by_id[tid]
            reps = repeats_by_task[tid]
            arms_agg = {}
            for arm in ARM_IDS:
                arm_results = [rep["arms"][arm] for rep in reps]
                arms_agg[arm] = arm_aggregate(arm_results, EXPECTED_REQUESTS[(tid, arm)], EXPECTED_PHASES[(tid, arm)])
            http_agg, ctx_agg = arms_agg["http"], arms_agg["context"]
            http_resp = http_agg["response_body_bytes_per_workflow"]
            ctx_resp = ctx_agg["response_body_bytes_per_workflow"]
            http_req = http_agg["request_body_bytes_per_workflow"]
            ctx_req = ctx_agg["request_body_bytes_per_workflow"]
            comparison = {
                "request_count_delta_context_minus_http": ctx_agg["request_count_per_workflow"] - http_agg["request_count_per_workflow"],
                "dependent_phases_equal": http_agg["dependent_phases"] == ctx_agg["dependent_phases"],
                "phase_count_equal": len(task["workflow"]["arms"]["http"]["phases"]) == len(task["workflow"]["arms"]["context"]["phases"]),
                "request_body_bytes_delta_context_minus_http": (ctx_req - http_req) if (ctx_req is not None and http_req is not None) else None,
                "response_body_bytes_delta_context_minus_http": (ctx_resp - http_resp) if (ctx_resp is not None and http_resp is not None) else None,
                "context_returns_fewer_response_bytes": (ctx_resp < http_resp) if (ctx_resp is not None and http_resp is not None) else None,
                "p50_ms_delta_context_minus_http": round(ctx_agg["task_ms"]["p50_ms"] - http_agg["task_ms"]["p50_ms"], 3),
                "p95_ms_delta_context_minus_http": round(ctx_agg["task_ms"]["p95_ms"] - http_agg["task_ms"]["p95_ms"], 3),
                "context_faster_p50": ctx_agg["task_ms"]["p50_ms"] < http_agg["task_ms"]["p50_ms"],
                "context_faster_p95": ctx_agg["task_ms"]["p95_ms"] < http_agg["task_ms"]["p95_ms"],
                "bytes_proxy_note": "Response/request body bytes are only a proxy, not a tokenizer count; no LLM token savings or inference performance is claimed and no guarantee is made that the context arm is faster. Negative or zero benefit is reported honestly.",
            }
            mismatched = [rep["repeat"] for rep in reps if not rep["equivalence"]["all_equal"]]
            report_tasks.append({
                "id": task["id"],
                "title": task["title"],
                "expected_status": task["expected_status"],
                "expected_classification": task["expected_classification"],
                "evidence_class": task["evidence_class"],
                "oracle": task["oracle"],
                "workflow": task["workflow"],
                "repeats": reps,
                "aggregate": {
                    "arms": arms_agg,
                    "comparison": comparison,
                    "equivalence": {"all_repeats_equivalent": not mismatched, "mismatched_repeats": mismatched},
                },
            })
        try:
            validation = run_validation(tasks_doc, pin_a, transport, last_arm_results)
        except BaseException as exc:
            validation = {
                "excluded_from_task_metrics": True,
                "same_connection_policy": True,
                "requests": 0,
                "request_body_bytes": 0,
                "response_body_bytes": 0,
                "elapsed_ms": 0.0,
                "checks_total": 0,
                "parity_checks_failed": 1,
                "all_parity_ok": False,
                "steps": [],
                "error": {"code": getattr(exc, "code", "internal_error"), "message": getattr(exc, "message", str(exc)), "details": getattr(exc, "details", None)},
            }
        referenced_hashes: set[str] = set()
        for task in report_tasks:
            for rep in task["repeats"]:
                for arm in ARM_IDS:
                    for ex in rep["arms"][arm]["exchanges"]:
                        referenced_hashes.add(ex["response_body_sha256"])
        for step in validation.get("steps", []):
            if isinstance(step, dict) and isinstance(step.get("response_body_sha256"), str):
                referenced_hashes.add(step["response_body_sha256"])
        stored_bodies = transport.response_bodies_snapshot()
        missing_hashes = sorted(referenced_hashes - set(stored_bodies))
        if missing_hashes:
            fail("body_error", "referenced raw response body missing from capture store", {"missing": missing_hashes[:5]})
        raw_response_bodies = {sha: stored_bodies[sha] for sha in sorted(referenced_hashes)}
        binary_info = {
            "file_name": Path(args.binary).name,
            "sha256": sha256_bytes(binary_bytes),
            "size": len(binary_bytes),
            "build_info": build_info,
            "repo_head": repo_head,
        }
        pins = {"index": {
            "pin_a": pin_a,
            "pin_b": pin_b,
            "pins_differ": pin_a != pin_b,
            "pins_used_by_tasks": ["pin_a"],
            "index_format": build_info["index_format"],
            "task_manifest_schema": tasks_doc["schema"],
            "task_count": len(tasks_doc["tasks"]),
            "a_files": len(blobs_a),
            "b_files": len(repo_b),
        }}
        report = build_report(args, tasks_doc, corpus_manifest, "fetch" if args.fetch else "local_corpus_dir",
                              setup, binary_info, pins, capture, warmup,
                              {"tasks": report_tasks, "schedule": schedule},
                              validation, raw_response_bodies)
        report["benchmark"]["elapsed_ms"] = round((time.perf_counter() - started_all) * 1000.0, 3)
    except BaseException as exc:
        primary_error = exc
        report = {
            "schema": SCHEMA,
            "ok": False,
            "status": "failed",
            "error": {
                "code": getattr(exc, "code", "internal_error"),
                "message": getattr(exc, "message", str(exc)),
                "details": getattr(exc, "details", None),
            },
        }
    finally:
        for server in servers:
            try:
                server.stop()
            except Exception:
                pass
        try:
            shutil.rmtree(work_dir, ignore_errors=True)
        except Exception:
            pass
    if primary_error is not None:
        report["_primary_error"] = True
    return report


def main(argv: list[str] | None = None) -> int:
    argv = list(sys.argv[1:] if argv is None else argv)
    args = None
    primary_error: BaseException | None = None
    try:
        args = parse_args(argv)
        report = run_benchmark(args)
        primary_error = BenchError("benchmark_failed", "benchmark failed") if report.get("_primary_error") else None
        report.pop("_primary_error", None)
    except BenchError as exc:
        report = {"schema": SCHEMA, "ok": False, "status": "failed",
                  "error": {"code": exc.code, "message": exc.message, "details": exc.details}}
        primary_error = exc
    except Exception as exc:
        report = {"schema": SCHEMA, "ok": False, "status": "failed",
                  "error": {"code": "internal_error", "message": str(exc), "details": None}}
        primary_error = exc
    text = json.dumps(report, ensure_ascii=False, indent=2) + "\n"
    if args is None or args.out == "-":
        sys.stdout.write(text)
        sys.stdout.flush()
        if primary_error is not None:
            sys.stderr.write(f"agent workflow A/B benchmark failed: {getattr(primary_error, 'code', 'error')}: {getattr(primary_error, 'message', str(primary_error))}\n")
        return 0 if report.get("ok") else 1
    try:
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
        if hasattr(os, "O_NOFOLLOW"):
            flags |= os.O_NOFOLLOW
        fd = os.open(args.out, flags, 0o644)
        try:
            fh = os.fdopen(fd, "w", encoding="utf-8", newline="\n")
        except BaseException:
            os.close(fd)
            raise
        with fh:
            fh.write(text)
    except FileExistsError:
        payload = {"schema": SCHEMA, "ok": False, "status": "failed",
                   "error": {"code": "output_exists", "message": f"refusing to overwrite existing output target: {args.out}"}}
        sys.stdout.write(json.dumps(payload, ensure_ascii=False, indent=2) + "\n")
        return 1
    except OSError as exc:
        if getattr(exc, "errno", None) == errno.ELOOP:
            payload = {"schema": SCHEMA, "ok": False, "status": "failed",
                       "error": {"code": "output_symlink", "message": f"refusing symlink output target: {args.out}"}}
        else:
            payload = {"schema": SCHEMA, "ok": False, "status": "failed",
                       "error": {"code": "output_failed", "message": f"could not write new report target {args.out}: {exc}"}}
        sys.stdout.write(json.dumps(payload, ensure_ascii=False, indent=2) + "\n")
        return 1
    if primary_error is not None:
        sys.stderr.write("agent workflow A/B benchmark failed\n")
    return 0 if report.get("ok") else 1


if __name__ == "__main__":
    sys.exit(main())
