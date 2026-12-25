#!/usr/bin/env python3
"""Read-only A/B full-text search benchmark on a fixed existing snapshot (#169).

Two modes:
- `synthetic`: public Git A/B small fixture; exercises reading, build/artifact
  identity, aggregation, interleaved A/B schedule, swapped label/result/privacy
  negative controls, wrong pin, missing/timeout handling.
- `authorized`: reuses an existing immutable Android17 three-repo musl snapshot
  artifact and the #164 frozen single-read workload config, with two
  independent loopback readers on read-only copies. No capture/index/rebuild,
  no production service changes, no extra directories/repos.

Public output is a strict allowlisted new JSON file written with O_EXCL; it
contains only public code/tool SHA-256 values, anonymous classes, aggregate
counts/scale, timings, status counts, identity/parity booleans, CPU/RSS and
fixed limitations. Private config queries/oracles/paths/revisions never enter
the public report. `--verify-report PATH` independently recomputes every
aggregate/comparison/parity/control from public events.
"""

from __future__ import annotations

import argparse
import copy
import importlib.util
import json
import math
import os
import platform
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent


def _load_164():
    path = HERE / "bench-musl-mixed-workload.py"
    spec = importlib.util.spec_from_file_location("bench_musl_mixed_workload_164", path)
    if spec is None or spec.loader is None:
        raise RuntimeError("cannot load #164 public harness")
    module = importlib.util.module_from_spec(spec)
    sys.modules["bench_musl_mixed_workload_164"] = module
    spec.loader.exec_module(module)
    return module


B164 = _load_164()
BenchError = B164.BenchError
fail = B164.fail

TOOL = "tools/bench-android17-search-ab.py"
SCHEMA = "openxref-android17-search-ab-v1"
SCHEMA_VERSION = 1
KIND = "public-environment-diagnostic"
PRIVATE_SCHEMA = "openxref-android17-search-ab-private-evidence-v1"

BASELINE_COMMIT = "85401c079bacf82361c4d5d51829add8220a500b"
CANDIDATE_COMMIT = "976ccb62ac535b090de52fb745c73feb6146327c"
AUTHORIZED_VERSION = "0.1.0"
AUTHORIZED_INDEX_FORMAT = 22
AUTHORIZED_SNAPSHOT_AGGREGATE = {
    "files": 103033,
    "symbols": 2866954,
    "refs": 19139032,
    "mounts": 3,
}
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
SELECTED_CLASSES = ("file_window", "search_no_hit", "search_unique")
CLASS_ENDPOINTS = {
    "file_window": "/api/v1/file",
    "search_no_hit": "/api/v1/search",
    "search_unique": "/api/v1/search",
}
REQUIRED_SEARCH_UNIQUE = 2
REQUIRED_SEARCH_NO_HIT = 1
MIN_FILE_WINDOW = 1
MAX_FILE_WINDOW = 12
MAX_SELECTED_QUERIES = 12
BOUNDS = {
    "repeats_min": 3,
    "repeats_max": 5,
    "warmup_min": 1,
    "warmup_max": 3,
    "rounds_min": 1,
    "rounds_max": 8,
    "timeout_min": 0.01,
    "timeout_max": 60.0,
    "body_limit_bytes": 256 * 1024 * 1024,
}
BLOCK_GRACE_MS = 500.0
REQUEST_GRACE_MS = 500.0
OUTCOMES = ("success", "partial", "busy", "error")
ERROR_CLASSES = ("none", "transport", "timeout", "invalid_json", "busy", "http_error")
SCHEDULE_TEMPLATE = [
    ["baseline", "candidate"],
    ["candidate", "baseline"],
    ["baseline", "candidate"],
    ["candidate", "baseline"],
    ["baseline", "candidate"],
]
PUBLIC_LIMITATIONS = [
    "Fixed existing Android17 three-repo musl snapshot single-read comparison only; not a full-tree/Soong/deployment validation, mixed-read isolation test, or production SLO.",
    "Measurements are same-host warm loopback diagnostic observations from single sequential requests; not a cross-host or absolute-millisecond promise.",
    "Baseline and candidate are exact clean public commits 85401c0 and 976ccb6 built for x86_64-unknown-linux-musl; no floating main or historical #164 reader binary is substituted.",
    "The existing immutable format22 artifact and frozen #164 private single-read workload are reused read-only on independent copies; no capture, re-index, service/config/resource-limit change, extra directory or private repo access occurs.",
    "Public report contains only public code/tool SHA-256 values, anonymous query classes, aggregate counts/scale, timings, status counts, identity/parity booleans, CPU/RSS and fixed text; private repo/revision/query/path/source/URL/IP/raw-response/error/environment coordinates are excluded.",
    "Search work counters and complete/partial flags are response data recorded for parity only; client wall timing is measured separately and oracle/parity/aggregation validation runs outside the timed request stage.",
    "Request failures record actual body bytes received (never fabricated as zero); errors/partial/busy are counted separately and never treated as success.",
    "If the measured search-class p50 improvement is not established, the report states that conclusion honestly without a prescribed absolute latency target.",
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
    "resources",
    "verdict",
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
    "binary_sha256",
    "static_musl",
}
ENVIRONMENT_KEYS = {"os_family", "os_arch", "python", "cpu_logical"}
WORKLOAD_KEYS = {
    "public_workload_id",
    "pin_alias",
    "mount_aliases",
    "selected_classes",
    "class_counts",
    "warmup_passes",
    "measured_repeats",
    "rounds_per_query_per_block",
    "schedule",
    "http_timeout_s",
    "phase_timeout_s",
    "single_read",
    "mixed_heavy_included",
    "oracle_truth_sources",
}
EVENT_KEYS = {
    "side",
    "class",
    "repeat",
    "round",
    "slot",
    "sequence",
    "duration_ms",
    "http_status",
    "body_bytes",
    "error_class",
    "outcome",
    "oracle_ok",
    "parity_ok",
    "response_complete",
    "response_truncated",
    "result_count",
    "candidate_files",
    "scanned_files",
    "full_scan",
}
SUMMARY_SIDE_KEYS = {"requests", "outcomes", "error_classes", "total_body_bytes", "latency_ms", "oracle_ok_count", "oracle_fail_count", "oracle_all_ok", "parity_ok_count", "parity_fail_count", "parity_all_ok", "complete_counts", "truncated_counts", "result_count_total", "work_counters"}
LATENCY_KEYS = {"count", "min_ms", "p50_ms", "p95_ms", "p99_ms", "max_ms", "sum_ms"}
WORK_SUMMARY_KEYS = {"candidate_files_min", "candidate_files_max", "scanned_files_min", "scanned_files_max", "full_scan_true", "full_scan_false", "full_scan_null"}
COMPARISON_KEYS = {"baseline_p50_ms", "candidate_p50_ms", "p50_delta_ms", "p50_ratio", "baseline_p95_ms", "candidate_p95_ms", "p95_delta_ms", "p95_ratio"}
SUMMARY_KEYS = {"baseline", "candidate", "comparison", "parity"}
PARITY_KEYS = {"all_classes_parity_ok", "by_class"}
CONTROL_KEYS = {
    "binary_identity_ok",
    "schedule_interleaved_ok",
    "all_requests_bounded",
    "positive_pin_ok",
    "file_window_positive_pin_ok",
    "wrong_pin_typed_409",
    "wrong_pin_no_fallback_success",
    "wrong_pin_control_ok",
    "oracle_all_ok",
    "result_parity_ok",
    "artifact_identity_unchanged",
    "reader_matches_source_artifact",
    "cross_generation_isolation_ok",
    "redaction_self_check_ok",
}
RESOURCE_KEYS = {"sampled", "rss_start_kb", "rss_peak_kb", "rss_end_kb", "cpu_ticks_delta"}
RESOURCES_KEYS = {"baseline", "candidate"}
VERDICT_KEYS = {"measurement_valid", "parity_ok", "controls_ok", "search_unique_p50_improved", "search_no_hit_p50_improved", "file_window_p50_improved", "improvement_established", "conclusion"}
REDACTION_KEYS = {"self_check_ok", "private_markers_checked"}
AUTHORIZED_ARTIFACT_KEYS = {
    "reused_existing_immutable_artifact",
    "index_rebuilt",
    "capture_performed",
    "read_only_reader_started",
    "reader_used_temporary_copy",
    "reader_copies_independent",
    "reader_matches_source_artifact",
    "artifact_identity_unchanged",
}
FIXTURE_KEYS = {
    "synthetic_public",
    "git_generations",
    "generations_distinct",
    "cross_generation_content_differs",
    "wrong_pin_cross_generation_409",
}
CONCLUSIONS = {
    "both_search_classes_p50_improved",
    "one_search_class_p50_improved",
    "no_search_class_p50_improved_measured",
}


def is_windows_reserved_name(name: str) -> bool:
    base = name.rstrip(" .").split(".", 1)[0].upper()
    if base in {"CON", "PRN", "AUX", "NUL"}:
        return True
    return re.fullmatch(r"(COM|LPT)[1-9]", base) is not None


def output_guard(path_text: str) -> Path:
    if not isinstance(path_text, str) or not path_text or path_text == "-":
        fail("bad_arguments", "output path must be a new tree-external file path")
    raw = Path(path_text)
    if str(raw) in ("", ".") or raw.name in ("", ".", ".."):
        fail("output_path_unsafe", "refusing invalid output path or leaf")
    for part in raw.parts:
        if part not in ("/", "\\") and is_windows_reserved_name(part):
            fail("output_reserved_name", "refusing reserved Windows device file name")
    try:
        if os.path.lexists(str(raw)):
            if os.path.islink(str(raw)):
                fail("output_symlink", "refusing symlink output path (including dangling symlink)")
            fail("output_exists", "refusing to overwrite an existing output path")
    except OSError:
        fail("output_path_unsafe", "unable to inspect output path")
    if raw.is_symlink():
        fail("output_symlink", "refusing symlink output path")
    probe = raw.absolute()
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
    if not raw.parent.is_dir():
        fail("output_parent_missing", "output parent directory does not exist")
    return raw


def write_json_new(path: Path, obj: Any) -> None:
    data = json.dumps(obj, ensure_ascii=True, indent=2) + "\n"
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


class VerifiedError(ValueError):
    pass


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
        has_extra = bool(actual - keys)
        code = "report_allowlist_violation" if has_extra else "report_schema_invalid"
        _verify_fail(code, f"{context} keys mismatch")


def _is_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _hex64(value: Any, context: str) -> None:
    _req(isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) is not None, "report_schema_invalid", f"{context} must be lowercase hex64")


def _hex40(value: Any, context: str) -> None:
    _req(isinstance(value, str) and re.fullmatch(r"[0-9a-f]{40}", value) is not None, "report_schema_invalid", f"{context} must be lowercase hex40")


def percentile(values: list[float], p: float) -> float | None:
    if not values:
        return None
    ordered = sorted(values)
    rank = max(0, min(len(ordered) - 1, int(-(-p * len(ordered) // 1)) - 1))
    return ordered[rank]


def latency_summary(values: list[float]) -> dict[str, Any]:
    if not values:
        return {"count": 0, "min_ms": None, "p50_ms": None, "p95_ms": None, "p99_ms": None, "max_ms": None, "sum_ms": 0.0}
    return {
        "count": len(values),
        "min_ms": round(min(values), 3),
        "p50_ms": round(percentile(values, 0.5), 3),
        "p95_ms": round(percentile(values, 0.95), 3),
        "p99_ms": round(percentile(values, 0.99), 3),
        "max_ms": round(max(values), 3),
        "sum_ms": round(sum(values), 3),
    }


class _DeadlineReader:
    def __init__(self, sock: socket.socket, deadline: float):
        self.sock = sock
        self.deadline = deadline
        self.buffer = bytearray()
        self.total_received = 0

    def _recv_more(self) -> None:
        remaining = self.deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("request wall deadline exceeded")
        self.sock.settimeout(remaining)
        chunk = self.sock.recv(65536)
        if not chunk:
            raise ConnectionError("connection closed before full response")
        self.buffer.extend(chunk)
        self.total_received += len(chunk)

    def read_until(self, needle: bytes, max_bytes: int) -> bytes:
        while True:
            index = self.buffer.find(needle)
            if index != -1:
                end = index + len(needle)
                result = bytes(self.buffer[:index])
                del self.buffer[:end]
                return result
            if len(self.buffer) > max_bytes:
                raise ValueError("response header/trailer section too large")
            self._recv_more()

    def read_exact(self, count: int) -> bytes:
        if count < 0:
            raise ValueError("negative read count")
        while len(self.buffer) < count:
            self._recv_more()
        result = bytes(self.buffer[:count])
        del self.buffer[:count]
        return result

    def read_to_eof(self) -> bytes:
        while True:
            remaining = self.deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("request wall deadline exceeded")
            self.sock.settimeout(remaining)
            chunk = self.sock.recv(65536)
            if not chunk:
                break
            self.buffer.extend(chunk)
            self.total_received += len(chunk)
        result = bytes(self.buffer)
        self.buffer.clear()
        return result


def _send_all(sock: socket.socket, data: bytes, deadline: float) -> None:
    view = memoryview(data)
    while view:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("request wall deadline exceeded")
        sock.settimeout(remaining)
        sent = sock.send(view)
        if sent <= 0:
            raise ConnectionError("socket send failed")
        view = view[sent:]


def _read_headers(reader: _DeadlineReader) -> tuple[int, dict[str, str], int]:
    raw = reader.read_until(b"\r\n\r\n", 65536)
    header_len = len(raw) + 4
    lines = raw.split(b"\r\n")
    if not lines:
        raise ValueError("empty HTTP response")
    status_parts = lines[0].decode("iso-8859-1").split(" ", 2)
    if len(status_parts) < 2 or not status_parts[0].startswith("HTTP/"):
        raise ValueError("invalid HTTP status line")
    status = int(status_parts[1])
    headers: dict[str, str] = {}
    for line in lines[1:]:
        if not line:
            continue
        if b":" not in line:
            raise ValueError("invalid HTTP header line")
        name, value = line.split(b":", 1)
        key = name.decode("iso-8859-1").strip().lower()
        val = value.decode("iso-8859-1").strip()
        if key == "content-length" and key in headers and headers[key] != val:
            raise ValueError("conflicting content-length")
        headers[key] = val
    return status, headers, header_len


def _read_chunked(reader: _DeadlineReader) -> bytes:
    body = bytearray()
    while True:
        size_line = reader.read_until(b"\r\n", 8192)
        if not size_line:
            raise ValueError("empty chunk size")
        size_text = size_line.split(b";", 1)[0].strip()
        if not size_text:
            raise ValueError("invalid chunk size")
        size = int(size_text, 16)
        if size < 0:
            raise ValueError("negative chunk size")
        if size == 0:
            while True:
                trailer = reader.read_until(b"\r\n", 8192)
                if trailer == b"":
                    break
            break
        body.extend(reader.read_exact(size))
        if reader.read_exact(2) != b"\r\n":
            raise ValueError("invalid chunk terminator")
        if len(body) > BOUNDS["body_limit_bytes"]:
            raise ValueError("response body too large")
    return bytes(body)


def build_query_target(endpoint: str, params: dict[str, Any]) -> str:
    pairs = []
    for key, value in params.items():
        if value is None:
            continue
        pairs.append(f"{urllib.parse.quote(str(key), safe='')}={urllib.parse.quote(str(value), safe='')}")
    return endpoint + ("?" + "&".join(pairs) if pairs else "")


def http_json_request(port: int, endpoint: str, params: dict[str, Any], *, timeout: float, deadline: float | None = None) -> dict[str, Any]:
    target = build_query_target(endpoint, params)
    started = time.perf_counter()
    wall_deadline = time.monotonic() + max(0.0, float(timeout))
    if deadline is not None:
        wall_deadline = min(wall_deadline, float(deadline))
    status = 0
    payload: Any = None
    body = b""
    body_received = 0
    header_len = 0
    headers_parsed = False
    error_class = "none"
    ended: float | None = None
    reader: _DeadlineReader | None = None
    sock: socket.socket | None = None
    try:
        request_bytes = (
            f"GET {target} HTTP/1.1\r\n"
            f"Host: 127.0.0.1:{port}\r\n"
            "Accept: application/json\r\n"
            "Connection: close\r\n\r\n"
        ).encode("ascii")
        remaining = wall_deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("request wall deadline exceeded")
        sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        sock.settimeout(remaining)
        sock.connect(("127.0.0.1", port))
        _send_all(sock, request_bytes, wall_deadline)
        reader = _DeadlineReader(sock, wall_deadline)
        while True:
            status, response_headers, header_len = _read_headers(reader)
            headers_parsed = True
            if 100 <= status < 200 and status != 101:
                continue
            break
        if status in (204, 304) or 100 <= status < 200:
            body = b""
        elif "chunked" in response_headers.get("transfer-encoding", "").lower():
            body = _read_chunked(reader)
        elif "content-length" in response_headers:
            length_text = response_headers["content-length"].split(",", 1)[0].strip()
            length = int(length_text)
            if length < 0:
                raise ValueError("negative content-length")
            if length > BOUNDS["body_limit_bytes"]:
                raise ValueError("response body too large")
            body = reader.read_exact(length)
        else:
            body = reader.read_to_eof()
        body_received = len(body)
        # End the timed request stage before JSON decode/oracle/work extraction.
        ended = time.perf_counter()
        try:
            payload = json.loads(body.decode("utf-8")) if body else None
        except Exception:
            payload = None
            if status == 200:
                error_class = "invalid_json"
    except (TimeoutError, socket.timeout):
        ended = time.perf_counter()
        error_class = "timeout"
        if headers_parsed and reader is not None:
            body_received = max(0, reader.total_received - header_len)
    except Exception:
        ended = time.perf_counter()
        error_class = "transport"
        if headers_parsed and reader is not None:
            body_received = max(0, reader.total_received - header_len)
    finally:
        if sock is not None:
            try:
                sock.close()
            except Exception:
                pass
    if ended is None:
        ended = time.perf_counter()
    if error_class == "none" and status == 503:
        error_class = "busy"
    elif error_class == "none" and isinstance(payload, dict) and payload.get("code") == "busy":
        error_class = "busy"
    elif error_class == "none" and status != 200:
        error_class = "http_error"
    return {
        "status": status,
        "payload": payload,
        "body_bytes": int(body_received),
        "error_class": error_class,
        "started": started,
        "ended": ended,
    }


def _payload_digest(payload: Any) -> str | None:
    if payload is None:
        return None
    return B164.canonical_digest(payload)


def _is_int_payload(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool) and value >= 0


def perform_request(
    port: int,
    query: dict[str, Any],
    pin: str,
    *,
    timeout: float,
    deadline: float | None,
) -> tuple[dict[str, Any], dict[str, Any]]:
    """Perform one request; timing ends before oracle/field extraction."""
    params = copy.deepcopy(query["params"])
    params["snapshot_id"] = pin
    res = http_json_request(port, query["endpoint"], params, timeout=timeout, deadline=deadline)
    duration_ms = round(max(0.0, (res["ended"] - res["started"]) * 1000.0), 3)
    status = res["status"]
    payload = res["payload"]
    error_class = res["error_class"]
    opcode = query["opcode"]
    endpoint = query["endpoint"]
    outcome, partial = B164.classify_outcome(endpoint, status, payload, error_class)
    result_count: int | None = None
    complete: bool | None = None
    truncated: bool | None = None
    candidate_files: int | None = None
    scanned_files: int | None = None
    full_scan: bool | None = None
    schema_fields_ok = False
    if outcome in ("success", "partial") and isinstance(payload, dict):
        if opcode in ("search_unique", "search_no_hit"):
            hits = payload.get("hits")
            c = payload.get("complete")
            t = payload.get("truncated")
            cf = payload.get("candidate_files")
            sf = payload.get("scanned_files")
            fs = payload.get("full_scan")
            if isinstance(hits, list):
                result_count = len(hits)
            if isinstance(c, bool):
                complete = c
            if isinstance(t, bool):
                truncated = t
            if _is_int_payload(cf):
                candidate_files = cf
            if _is_int_payload(sf):
                scanned_files = sf
            if isinstance(fs, bool):
                full_scan = fs
            if B164.classify_outcome(endpoint, status, payload, error_class)[0] == outcome:
                if (
                    result_count is not None
                    and complete is not None
                    and truncated is not None
                    and candidate_files is not None
                    and scanned_files is not None
                    and full_scan is not None
                    and (outcome == "partial" or complete is True and truncated is False)
                    and (outcome != "partial" or complete is False or truncated is True)
                ):
                    schema_fields_ok = True
        else:
            lines = payload.get("lines")
            if isinstance(lines, list):
                result_count = len(lines)
            if result_count is not None and outcome == "success":
                schema_fields_ok = True
    oracle_ok = False
    if schema_fields_ok:
        try:
            oracle_ok = bool(
                B164.evaluate_oracle(
                    query,
                    pin,
                    {"status": status, "payload": payload, "outcome": outcome},
                )
            )
        except Exception:
            oracle_ok = False
    if not oracle_ok:
        parity_ok = False
    else:
        parity_ok = False
    event = {
        "side": None,
        "class": opcode,
        "repeat": None,
        "round": None,
        "slot": None,
        "sequence": None,
        "duration_ms": duration_ms,
        "http_status": int(status),
        "body_bytes": int(res["body_bytes"]),
        "error_class": error_class,
        "outcome": outcome,
        "oracle_ok": bool(oracle_ok),
        "parity_ok": parity_ok,
        "response_complete": complete,
        "response_truncated": truncated,
        "result_count": result_count,
        "candidate_files": candidate_files,
        "scanned_files": scanned_files,
        "full_scan": full_scan,
    }
    private = {
        "response_digest": _payload_digest(payload) if outcome in ("success", "partial") else None,
        "body_bytes": int(res["body_bytes"]),
        "http_status": int(status),
        "error_class": error_class,
        "outcome": outcome,
        "oracle_ok": bool(oracle_ok),
    }
    return event, private


def pair_parity(base_event: dict[str, Any], cand_event: dict[str, Any], base_priv: dict[str, Any], cand_priv: dict[str, Any]) -> bool:
    if not (base_event["oracle_ok"] is True and cand_event["oracle_ok"] is True):
        return False
    if base_event["outcome"] not in ("success", "partial") or cand_event["outcome"] not in ("success", "partial"):
        return False
    if base_event["outcome"] != cand_event["outcome"]:
        return False
    if base_event["http_status"] != cand_event["http_status"] or base_event["error_class"] != cand_event["error_class"]:
        return False
    for key in (
        "response_complete",
        "response_truncated",
        "result_count",
        "candidate_files",
        "scanned_files",
        "full_scan",
    ):
        if base_event[key] != cand_event[key]:
            return False
    if not base_priv.get("response_digest") or base_priv["response_digest"] != cand_priv.get("response_digest"):
        return False
    return True


def is_static_musl_binary(path: Path) -> bool:
    try:
        data = path.read_bytes()
    except OSError:
        return False
    if len(data) < 64 or data[:4] != b"\x7fELF" or data[4] != 2 or data[5] != 1:
        return False
    e_type = int.from_bytes(data[16:18], "little")
    e_machine = int.from_bytes(data[18:20], "little")
    if e_type not in (2, 3) or e_machine != 62:
        return False
    e_phoff = int.from_bytes(data[32:40], "little")
    e_phentsize = int.from_bytes(data[54:56], "little")
    e_phnum = int.from_bytes(data[56:58], "little")
    if e_phoff <= 0 or e_phentsize < 56 or e_phnum <= 0:
        return False
    for index in range(e_phnum):
        off = e_phoff + index * e_phentsize
        if off + 4 > len(data):
            return False
        p_type = int.from_bytes(data[off : off + 4], "little")
        if p_type == 3:  # PT_INTERP
            return False
    return True


def read_binary_identity(binary_text: str, side: str, fixture_kind: str, expected_sha: str | None = None) -> dict[str, Any]:
    binary = Path(binary_text)
    if not binary.is_file():
        fail("binary_not_found", f"{side} binary not found")
    info = B164.read_build_info(str(binary))
    sha256 = B164.sha256_file(binary)
    if info.get("dirty") != "false":
        fail("binary_identity_mismatch", f"{side} binary is not clean (dirty must be false)")
    if info.get("index_format") != AUTHORIZED_INDEX_FORMAT:
        fail("binary_identity_mismatch", f"{side} binary index_format must be 22")
    if not re.fullmatch(r"[0-9a-f]{40}", str(info.get("commit", ""))):
        fail("binary_identity_mismatch", f"{side} binary commit invalid")
    static = is_static_musl_binary(binary)
    if fixture_kind == "authorized_existing_fixed_snapshot":
        expected_commit = BASELINE_COMMIT if side == "baseline" else CANDIDATE_COMMIT
        if (
            info.get("commit") != expected_commit
            or info.get("version") != AUTHORIZED_VERSION
            or not static
        ):
            fail("binary_identity_mismatch", f"authorized {side} binary must be clean exact public commit with static musl x86_64 build")
    if expected_sha is not None and sha256 != expected_sha:
        fail("binary_identity_mismatch", f"{side} binary sha256 does not match explicit expected digest")
    return {
        "code_commit": info["commit"],
        "version": info["version"],
        "index_format": int(info["index_format"]),
        "dirty": info["dirty"],
        "binary_sha256": sha256,
        "static_musl": bool(static),
    }


def validate_workload(config: Any, fixture_kind: str) -> list[dict[str, Any]]:
    if not isinstance(config, dict) or config.get("schema") != "openxref-musl-mixed-private-workload-v1":
        fail("config_invalid", "private workload config schema mismatch")
    labels = EXPECTED_LABELS[fixture_kind]
    for key in ("public_workload_id", "pin_alias", "mount_aliases"):
        if config.get(key) != labels[key]:
            fail("config_invalid", "public workload labels must match fixed anonymous values")
    if not isinstance(config.get("pin"), str) or not config["pin"]:
        fail("config_invalid", "private workload config pin invalid")
    if not isinstance(config.get("wrong_pin"), str) or not config["wrong_pin"] or config["wrong_pin"] == config["pin"]:
        fail("config_invalid", "private workload config wrong_pin invalid")
    queries = config.get("light_queries")
    if not isinstance(queries, list) or not queries or len(queries) > 12:
        fail("config_invalid", "light_queries must be a bounded non-empty list")
    selected: list[dict[str, Any]] = []
    seen_aliases: set[str] = set()
    for query in queries:
        if not isinstance(query, dict):
            fail("config_invalid", "light query must be an object")
        for field in ("alias", "opcode", "endpoint", "params", "oracle"):
            if field not in query:
                fail("config_invalid", f"light query missing {field}")
        if not isinstance(query["alias"], str) or not query["alias"] or query["alias"] in seen_aliases:
            fail("config_invalid", "light query alias invalid or duplicate")
        seen_aliases.add(query["alias"])
        opcode = query["opcode"]
        if opcode not in CLASS_ENDPOINTS:
            continue
        if query["endpoint"] != CLASS_ENDPOINTS[opcode]:
            fail("config_invalid", "selected query endpoint mismatch")
        if not isinstance(query["params"], dict) or "snapshot_id" in query["params"]:
            fail("config_invalid", "selected query params invalid")
        if not isinstance(query["oracle"], dict) or query["oracle"].get("kind") != opcode:
            fail("config_invalid", "selected query oracle kind mismatch")
        selected.append(copy.deepcopy(query))
    counts = {name: sum(1 for q in selected if q["opcode"] == name) for name in SELECTED_CLASSES}
    if counts["search_unique"] != REQUIRED_SEARCH_UNIQUE:
        fail("config_invalid", "frozen workload must select exactly two search_unique queries")
    if counts["search_no_hit"] != REQUIRED_SEARCH_NO_HIT:
        fail("config_invalid", "frozen workload must select exactly one search_no_hit query")
    if not (MIN_FILE_WINDOW <= counts["file_window"] <= MAX_FILE_WINDOW):
        fail("config_invalid", "frozen workload must select bounded file_window control queries")
    if not (3 <= len(selected) <= MAX_SELECTED_QUERIES):
        fail("config_invalid", "selected workload query count out of bounds")
    for key, bounds in (
        ("repeats", (BOUNDS["repeats_min"], BOUNDS["repeats_max"])),
        ("warmup_passes", (BOUNDS["warmup_min"], BOUNDS["warmup_max"])),
        ("light_rounds_per_block", (BOUNDS["rounds_min"], BOUNDS["rounds_max"])),
    ):
        value = config.get(key)
        if not _is_int(value) or not (bounds[0] <= value <= bounds[1]):
            fail("config_invalid", f"{key} outside bounded range")
    for key in ("http_timeout_s", "phase_timeout_s"):
        value = config.get(key)
        if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(float(value)) or not (BOUNDS["timeout_min"] <= float(value) <= BOUNDS["timeout_max"]):
            fail("config_invalid", f"{key} outside bounded range")
    return selected


def _build_synthetic_config(port: int, pin: str, repo: Path, timeout: float) -> dict[str, Any]:
    return B164.build_synthetic_config(port, pin, repo, timeout=timeout)


def _make_selected_slots(selected: list[dict[str, Any]]) -> list[tuple[dict[str, Any], str, int]]:
    class_slot: dict[str, int] = {}
    rows: list[tuple[dict[str, Any], str, int]] = []
    for query in selected:
        opcode = query["opcode"]
        slot = class_slot.get(opcode, 0)
        class_slot[opcode] = slot + 1
        rows.append((query, opcode, slot))
    return rows


def _public_resources(summary: dict[str, Any]) -> dict[str, Any]:
    return {
        "sampled": bool(summary.get("sampled")),
        "rss_start_kb": summary.get("rss_start_kb"),
        "rss_peak_kb": summary.get("rss_peak_kb"),
        "rss_end_kb": summary.get("rss_end_kb"),
        "cpu_ticks_delta": summary.get("cpu_ticks_delta"),
    }


def _summary_side_class(events: list[dict[str, Any]]) -> dict[str, Any]:
    outcomes = {name: 0 for name in OUTCOMES}
    error_classes = {name: 0 for name in ERROR_CLASSES}
    complete_counts = {"true": 0, "false": 0, "null": 0}
    truncated_counts = {"true": 0, "false": 0, "null": 0}
    for event in events:
        outcomes[event["outcome"]] += 1
        error_classes[event["error_class"]] += 1
        c = event["response_complete"]
        t = event["response_truncated"]
        complete_counts["null" if c is None else ("true" if c else "false")] += 1
        truncated_counts["null" if t is None else ("true" if t else "false")] += 1
    durations = [float(e["duration_ms"]) for e in events]
    cands = [e["candidate_files"] for e in events if isinstance(e["candidate_files"], int) and not isinstance(e["candidate_files"], bool)]
    scans = [e["scanned_files"] for e in events if isinstance(e["scanned_files"], int) and not isinstance(e["scanned_files"], bool)]
    result_total = sum(e["result_count"] for e in events if _is_int(e["result_count"]))
    return {
        "requests": len(events),
        "outcomes": outcomes,
        "error_classes": error_classes,
        "total_body_bytes": sum(int(e["body_bytes"]) for e in events),
        "latency_ms": latency_summary(durations),
        "oracle_ok_count": sum(1 for e in events if e["oracle_ok"] is True),
        "oracle_fail_count": sum(1 for e in events if e["oracle_ok"] is not True),
        "oracle_all_ok": bool(events) and all(e["oracle_ok"] is True for e in events),
        "parity_ok_count": sum(1 for e in events if e["parity_ok"] is True),
        "parity_fail_count": sum(1 for e in events if e["parity_ok"] is not True),
        "parity_all_ok": bool(events) and all(e["parity_ok"] is True for e in events),
        "complete_counts": complete_counts,
        "truncated_counts": truncated_counts,
        "result_count_total": result_total,
        "work_counters": {
            "candidate_files_min": min(cands) if cands else None,
            "candidate_files_max": max(cands) if cands else None,
            "scanned_files_min": min(scans) if scans else None,
            "scanned_files_max": max(scans) if scans else None,
            "full_scan_true": sum(1 for e in events if e["full_scan"] is True),
            "full_scan_false": sum(1 for e in events if e["full_scan"] is False),
            "full_scan_null": sum(1 for e in events if e["full_scan"] is None),
        },
    }


def _comparison(base: dict[str, Any], cand: dict[str, Any]) -> dict[str, Any]:
    b50 = base["latency_ms"]["p50_ms"]
    c50 = cand["latency_ms"]["p50_ms"]
    b95 = base["latency_ms"]["p95_ms"]
    c95 = cand["latency_ms"]["p95_ms"]
    return {
        "baseline_p50_ms": b50,
        "candidate_p50_ms": c50,
        "p50_delta_ms": round(float(c50) - float(b50), 3),
        "p50_ratio": round(float(c50) / float(b50), 6) if b50 and b50 > 0 else None,
        "baseline_p95_ms": b95,
        "candidate_p95_ms": c95,
        "p95_delta_ms": round(float(c95) - float(b95), 3),
        "p95_ratio": round(float(c95) / float(b95), 6) if b95 and b95 > 0 else None,
    }


def _schedule_for(repeats: int) -> list[list[str]]:
    return [list(SCHEDULE_TEMPLATE[i]) for i in range(repeats)]


def _build_report(
    *,
    fixture_kind: str,
    baseline_info: dict[str, Any],
    candidate_info: dict[str, Any],
    config: dict[str, Any],
    selected: list[dict[str, Any]],
    events: list[dict[str, Any]],
    controls: dict[str, Any],
    resources: dict[str, Any],
    tool_sha256: str,
    extra_public: dict[str, Any],
) -> dict[str, Any]:
    counts = {name: sum(1 for q in selected if q["opcode"] == name) for name in SELECTED_CLASSES}
    repeats = int(config["repeats"])
    rounds = int(config["light_rounds_per_block"])
    summary = {"baseline": {}, "candidate": {}}
    for side in ("baseline", "candidate"):
        for cls in SELECTED_CLASSES:
            subset = [e for e in events if e["side"] == side and e["class"] == cls]
            summary[side][cls] = _summary_side_class(subset)
    comparisons = {
        cls: _comparison(summary["baseline"][cls], summary["candidate"][cls])
        for cls in SELECTED_CLASSES
    }
    parity_by_class = {}
    for cls in SELECTED_CLASSES:
        subset = [e for e in events if e["class"] == cls]
        parity_by_class[cls] = bool(subset) and all(e["parity_ok"] is True for e in subset)
    summary["comparison"] = comparisons
    summary["parity"] = {
        "all_classes_parity_ok": bool(all(parity_by_class.values())),
        "by_class": parity_by_class,
    }
    unique_imp = comparisons["search_unique"]["candidate_p50_ms"] < comparisons["search_unique"]["baseline_p50_ms"]
    nohit_imp = comparisons["search_no_hit"]["candidate_p50_ms"] < comparisons["search_no_hit"]["baseline_p50_ms"]
    file_imp = comparisons["file_window"]["candidate_p50_ms"] < comparisons["file_window"]["baseline_p50_ms"]
    if unique_imp and nohit_imp:
        conclusion = "both_search_classes_p50_improved"
    elif unique_imp or nohit_imp:
        conclusion = "one_search_class_p50_improved"
    else:
        conclusion = "no_search_class_p50_improved_measured"
    parity_ok = bool(summary["parity"]["all_classes_parity_ok"])
    controls_ok = bool(all(v is True for k, v in controls.items() if k != "cross_generation_isolation_ok")) and (
        fixture_kind != "public_synthetic_git_ab" or controls.get("cross_generation_isolation_ok") is True
    )
    measurement_valid = bool(parity_ok and controls_ok and controls.get("oracle_all_ok") is True and controls.get("redaction_self_check_ok") is True)
    verdict = {
        "measurement_valid": measurement_valid,
        "parity_ok": parity_ok,
        "controls_ok": controls_ok,
        "search_unique_p50_improved": bool(unique_imp),
        "search_no_hit_p50_improved": bool(nohit_imp),
        "file_window_p50_improved": bool(file_imp),
        "improvement_established": bool(unique_imp and nohit_imp),
        "conclusion": conclusion,
    }
    environment = {
        "os_family": platform.system(),
        "os_arch": platform.machine(),
        "python": sys.version.split()[0],
        "cpu_logical": int(os.cpu_count() or 1),
    }
    report = {
        "schema": SCHEMA,
        "schema_version": SCHEMA_VERSION,
        "tool": TOOL,
        "tool_sha256": tool_sha256,
        "kind": KIND,
        "fixture_kind": fixture_kind,
        "status": "passed" if measurement_valid else "failed",
        "baseline": baseline_info,
        "candidate": candidate_info,
        "environment": environment,
        "workload": {
            "public_workload_id": config["public_workload_id"],
            "pin_alias": config["pin_alias"],
            "mount_aliases": list(config["mount_aliases"]),
            "selected_classes": sorted(SELECTED_CLASSES),
            "class_counts": counts,
            "warmup_passes": int(config["warmup_passes"]),
            "measured_repeats": repeats,
            "rounds_per_query_per_block": rounds,
            "schedule": _schedule_for(repeats),
            "http_timeout_s": float(config["http_timeout_s"]),
            "phase_timeout_s": float(config["phase_timeout_s"]),
            "single_read": True,
            "mixed_heavy_included": False,
            "oracle_truth_sources": sorted(SELECTED_CLASSES),
        },
        "events": events,
        "summary": summary,
        "controls": controls,
        "resources": resources,
        "verdict": verdict,
        "redaction": {"self_check_ok": True, "private_markers_checked": 1},
        "limitations": list(PUBLIC_LIMITATIONS),
    }
    report.update(extra_public)
    return report


def _run_measurement(
    ports: dict[str, int],
    pin: str,
    config: dict[str, Any],
    selected: list[dict[str, Any]],
    *,
    phase_timeout_s: float,
    http_timeout_s: float,
    warmup_passes: int,
    repeats: int,
    rounds: int,
    fixed_queries: list[tuple[dict[str, Any], str, int]],
) -> tuple[list[dict[str, Any]], dict[str, Any], int]:
    warmup_count = 0
    for side in ("baseline", "candidate"):
        for _ in range(warmup_passes):
            for query, _, _ in fixed_queries:
                deadline = time.monotonic() + phase_timeout_s
                res = http_json_request(ports[side], query["endpoint"], {**query["params"], "snapshot_id": pin}, timeout=http_timeout_s, deadline=deadline)
                if res["error_class"] != "none" or res["status"] != 200:
                    fail("warmup_failed", "warmup request failed; refusing to continue")
                warmup_count += 1
    events: list[dict[str, Any]] = []
    private_events: list[dict[str, Any]] = []
    parity_pairs: dict[tuple[str, int, int, int], list[tuple[int, dict[str, Any], dict[str, Any], dict[str, Any], dict[str, Any]]]] = {}
    sequence = 0
    schedule = _schedule_for(repeats)
    for repeat_index in range(repeats):
        repeat_pairs: dict[tuple[str, int, int, int], list[tuple[int, dict[str, Any], dict[str, Any]]]] = {}
        for side in schedule[repeat_index]:
            block_deadline = time.monotonic() + phase_timeout_s
            for round_index in range(rounds):
                for query, cls, slot in fixed_queries:
                    if time.monotonic() > block_deadline:
                        fail("phase_timeout_incomplete", "bounded request block exceeded phase deadline")
                    event, private = perform_request(
                        ports[side],
                        query,
                        pin,
                        timeout=http_timeout_s,
                        deadline=block_deadline,
                    )
                    event.update(
                        {
                            "side": side,
                            "repeat": repeat_index,
                            "round": round_index,
                            "slot": slot,
                            "sequence": sequence,
                        }
                    )
                    events.append(event)
                    private_events.append({**private, "sequence": sequence, "side": side, "class": cls, "repeat": repeat_index, "round": round_index, "slot": slot})
                    repeat_pairs.setdefault((cls, round_index, slot), []).append((sequence, event, private))
                    sequence += 1
            if time.monotonic() > block_deadline + (BLOCK_GRACE_MS / 1000.0):
                fail("phase_timeout_incomplete", "request block exceeded phase deadline")
        for key, rows in repeat_pairs.items():
            if len(rows) != 2:
                _verify_fail("report_consistency_violation", "missing baseline/candidate pair")
            rows.sort(key=lambda row: 0 if row[1]["side"] == "baseline" else 1)
            base_seq, base_event, base_priv = rows[0]
            cand_seq, cand_event, cand_priv = rows[1]
            parity = pair_parity(base_event, cand_event, base_priv, cand_priv)
            base_event["parity_ok"] = parity
            cand_event["parity_ok"] = parity
            parity_pairs[key] = rows
    timings = {}
    # Bounded block accounting is computed from measured request durations.
    for repeat_index in range(repeats):
        for side in ("baseline", "candidate"):
            total = sum(float(e["duration_ms"]) for e in events if e["repeat"] == repeat_index and e["side"] == side)
            timings[(repeat_index, side)] = total
    return events, {"private_events": private_events, "block_totals_ms": timings}, warmup_count


def _wrong_pin_control(port: int, query: dict[str, Any], wrong_pin: str, timeout: float) -> dict[str, Any]:
    params = copy.deepcopy(query["params"])
    params["snapshot_id"] = wrong_pin
    res = http_json_request(port, query["endpoint"], params, timeout=timeout)
    code = res["payload"].get("code") if isinstance(res["payload"], dict) else None
    outcome, partial = B164.classify_outcome(query["endpoint"], res["status"], res["payload"], res["error_class"])
    return {
        "status": res["status"],
        "code_is_snapshot_mismatch": code == "snapshot_mismatch",
        "typed_409": res["status"] == 409 and code == "snapshot_mismatch",
        "no_fallback_success": outcome != "success",
        "error_class_is_http_error": res["error_class"] == "http_error",
        "partial_is_none": partial is None,
        "body_bytes": int(res["body_bytes"]),
    }


def _authorized_snapshot_aggregate(stats_payload: Any) -> dict[str, int] | None:
    if not isinstance(stats_payload, dict):
        return None
    files = stats_payload.get("files", stats_payload.get("indexed_files"))
    symbols = stats_payload.get("symbols")
    refs = stats_payload.get("refs")
    if not all(_is_int_payload(v) for v in (files, symbols, refs)):
        return None
    return {
        "files": int(files),
        "symbols": int(symbols),
        "refs": int(refs),
        "mounts": AUTHORIZED_SNAPSHOT_AGGREGATE["mounts"],
    }


def _collect_extra_forbidden(config: dict[str, Any], extras: list[str]) -> set[str]:
    forbidden = set(B164.collect_forbidden_strings(config, extras))
    for query in config.get("light_queries", []):
        if isinstance(query, dict) and isinstance(query.get("alias"), str) and len(query["alias"]) >= 4:
            forbidden.add(query["alias"])
    for marker in ("127.0.0.1", "http://", "https://"):
        forbidden.add(marker)
    return {marker for marker in forbidden if isinstance(marker, str) and len(marker) >= 4}


def _redaction_check(report: dict[str, Any], forbidden: set[str]) -> dict[str, Any]:
    try:
        result = B164.redaction_self_check(report, forbidden)
    except B164.BenchError as exc:
        raise BenchError("redaction_self_check_failed", exc.message) from exc
    return {"self_check_ok": True, "private_markers_checked": max(1, int(result.get("private_markers_checked", len(forbidden))))}


def _check_resources_preflight(index_dir: Path, config: dict[str, Any]) -> dict[str, Any]:
    pre = B164.resource_preflight(index_dir, config)
    if not pre.get("ok"):
        fail("resource_blocker", "insufficient disk or memory for fixed snapshot A/B benchmark")
    return pre


def _validate_artifact_before(source: Path, copies: dict[str, Path]) -> dict[str, Any]:
    try:
        source_fp = B164.artifact_content_fingerprint(source)
        copy_fps = {side: B164.artifact_content_fingerprint(path) for side, path in copies.items()}
    except B164.BenchError as exc:
        raise BenchError(exc.code, exc.message) from exc
    for side, fp in copy_fps.items():
        if not B164.compare_reader_and_source_fingerprint(source_fp, fp):
            fail("reader_artifact_mismatch", f"{side} reader copy immutable content differs from source artifact")
    return {"source": source_fp, "copies": copy_fps}


def _validate_artifact_after(source: Path, copies: dict[str, Path], before: dict[str, Any]) -> dict[str, bool]:
    try:
        source_after = B164.artifact_content_fingerprint(source)
        copy_after = {side: B164.artifact_content_fingerprint(path) for side, path in copies.items()}
    except B164.BenchError as exc:
        raise BenchError(exc.code, exc.message) from exc
    identity_unchanged = B164.compare_reader_and_source_fingerprint(before["source"], source_after)
    reader_matches = all(
        B164.compare_reader_and_source_fingerprint(before["source"], before["copies"][side])
        and B164.compare_reader_and_source_fingerprint(before["source"], copy_after[side])
        for side in copies
    )
    return {"artifact_identity_unchanged": bool(identity_unchanged), "reader_matches_source_artifact": bool(reader_matches)}


def _ensure_private_work_dir(path_text: str | None) -> Path:
    if path_text is None:
        return Path(tempfile.mkdtemp(prefix="openxref-169-work-"))
    path = Path(path_text)
    if not path.is_dir():
        fail("workdir_missing", "private work directory missing")
    return path


def _server_log_path(work_dir: Path, side: str) -> Path:
    path = work_dir / f"serve-{side}.log"
    if os.path.lexists(str(path)):
        fail("output_exists", "refusing existing private server log path")
    return path


def _run_synthetic(args: argparse.Namespace, baseline_info: dict[str, Any], candidate_info: dict[str, Any], tool_sha: str) -> tuple[dict[str, Any], dict[str, Any]]:
    work = Path(tempfile.mkdtemp(prefix="openxref-169-synth-"))
    baseline_proc = candidate_proc = fixture_proc = None
    baseline_sampler = candidate_sampler = None
    try:
        repo = work / "repo"
        repo.mkdir()
        B164.git_cmd(repo, "init", "-q")
        B164.git_cmd(repo, "config", "user.email", "search-ab-smoke@example.invalid")
        B164.git_cmd(repo, "config", "user.name", "Search AB Smoke Fixture")
        B164.git_cmd(repo, "config", "core.autocrlf", "false")
        B164.write_synthetic_fixture(repo)
        B164.git_cmd(repo, "add", "-A")
        B164.git_cmd(repo, "commit", "-q", "-m", "fixture generation A")
        index_a = work / "index-a"
        idx = subprocess.run([args.candidate_binary, "index", str(repo), "-o", str(index_a)], capture_output=True, text=True, timeout=120)
        if idx.returncode != 0:
            fail("fixture_index_failed", "synthetic fixture index failed")
        pin_a = (index_a / "CURRENT").read_text(encoding="utf-8").strip()
        # Initialize the synthetic index's operational SQLite WAL once before
        # fingerprinting/copying so the strict immutable-content check (which
        # includes WAL and excludes only SQLite shm/reader leases, matching
        # #164) is stable across later reader starts.
        boot_proc, _boot_port, _boot_health = B164.start_server(
            args.candidate_binary,
            index_a,
            repo,
            pin_a,
            timeout=30,
            log_path=_server_log_path(work, "boot"),
        )
        B164.stop_server(boot_proc)
        copy_base = work / "reader-baseline"
        copy_cand = work / "reader-candidate"
        shutil.copytree(index_a, copy_base)
        shutil.copytree(index_a, copy_cand)
        source_before = _validate_artifact_before(index_a, {"baseline": copy_base, "candidate": copy_cand})
        log_base = _server_log_path(work, "baseline")
        log_cand = _server_log_path(work, "candidate")
        baseline_proc, port_base, _ = B164.start_server(args.baseline_binary, copy_base, repo, pin_a, timeout=30, log_path=log_base)
        candidate_proc, port_cand, _ = B164.start_server(args.candidate_binary, copy_cand, repo, pin_a, timeout=30, log_path=log_cand)
        config = _build_synthetic_config(port_base, pin_a, repo, 30.0)
        config["expected_version"] = candidate_info["version"]
        config["expected_index_format"] = candidate_info["index_format"]
        config["expected_code_commit"] = candidate_info["code_commit"]
        selected = validate_workload(config, "public_synthetic_git_ab")
        fixed_queries = _make_selected_slots(selected)
        first_file = next(q for q in selected if q["opcode"] == "file_window")
        rel = first_file["oracle"]["path"]
        start_line = int(first_file["oracle"]["start_line"])
        target_path = repo / rel
        lines = target_path.read_text(encoding="utf-8").splitlines(keepends=True)
        if not (1 <= start_line <= len(lines)):
            fail("fixture_generation_failed", "synthetic generation B line target invalid")
        lines = [(line.rstrip("\r\n") + " /* generation_b_change */") for line in lines]
        target_path.write_text("\n".join(lines) + "\n", encoding="utf-8")
        (repo / "src" / "gen_b_only.c").write_bytes(b"int gen_b_only(int x) { return x + 169; }\n")
        B164.git_cmd(repo, "add", "-A")
        B164.git_cmd(repo, "commit", "-q", "-m", "fixture generation B")
        index_b = work / "index-b"
        idx_b = subprocess.run([args.candidate_binary, "index", str(repo), "-o", str(index_b)], capture_output=True, text=True, timeout=120)
        if idx_b.returncode != 0:
            fail("fixture_index_failed", "synthetic generation B index failed")
        pin_b = (index_b / "CURRENT").read_text(encoding="utf-8").strip()
        if pin_a == pin_b:
            fail("fixture_pin_collision", "synthetic A/B pins must differ")
        log_b = _server_log_path(work, "fixture-b")
        fixture_proc, port_b, _ = B164.start_server(args.candidate_binary, index_b, repo, pin_b, timeout=30, log_path=log_b)
        direct_a = http_json_request(port_base, first_file["endpoint"], {**first_file["params"], "snapshot_id": pin_a}, timeout=30.0)
        direct_b = http_json_request(port_b, first_file["endpoint"], {**first_file["params"], "snapshot_id": pin_b}, timeout=30.0)
        wrong_on_b = http_json_request(port_b, first_file["endpoint"], {**first_file["params"], "snapshot_id": pin_a}, timeout=30.0)
        wrong_code_b = wrong_on_b["payload"].get("code") if isinstance(wrong_on_b["payload"], dict) else None
        cross_generation_content_differs = (
            direct_a["status"] == 200
            and direct_b["status"] == 200
            and isinstance(direct_a["payload"], dict)
            and direct_b["payload"] != direct_a["payload"]
        )
        wrong_pin_cross_generation_409 = wrong_on_b["status"] == 409 and wrong_code_b == "snapshot_mismatch"
        if not cross_generation_content_differs or not wrong_pin_cross_generation_409:
            fail("fixture_cross_generation_failed", "synthetic A/B cross-generation isolation control failed")
        controls_wrong = {
            "baseline": _wrong_pin_control(port_base, first_file, config["wrong_pin"], 30.0),
            "candidate": _wrong_pin_control(port_cand, first_file, config["wrong_pin"], 30.0),
        }
        baseline_sampler = B164.ResourceSampler(baseline_proc.pid, copy_base)
        candidate_sampler = B164.ResourceSampler(candidate_proc.pid, copy_cand)
        baseline_sampler.start()
        candidate_sampler.start()
        try:
            events, private, warmup_count = _run_measurement(
                {"baseline": port_base, "candidate": port_cand},
                pin_a,
                config,
                selected,
                phase_timeout_s=float(config["phase_timeout_s"]),
                http_timeout_s=float(config["http_timeout_s"]),
                warmup_passes=int(config["warmup_passes"]),
                repeats=int(config["repeats"]),
                rounds=int(config["light_rounds_per_block"]),
                fixed_queries=fixed_queries,
            )
        finally:
            resources = {
                "baseline": _public_resources(baseline_sampler.finish()),
                "candidate": _public_resources(candidate_sampler.finish()),
            }
        B164.stop_server(fixture_proc)
        fixture_proc = None
        B164.stop_server(baseline_proc)
        baseline_proc = None
        B164.stop_server(candidate_proc)
        candidate_proc = None
        after = _validate_artifact_after(index_a, {"baseline": copy_base, "candidate": copy_cand}, source_before)
        controls = {
            "binary_identity_ok": True,
            "schedule_interleaved_ok": True,
            "all_requests_bounded": _requests_bounded(events, config),
            "positive_pin_ok": all(e["oracle_ok"] is True and e["outcome"] in ("success", "partial") for e in events),
            "file_window_positive_pin_ok": all(e["oracle_ok"] is True and e["outcome"] == "success" for e in events if e["class"] == "file_window"),
            "wrong_pin_typed_409": all(v["typed_409"] for v in controls_wrong.values()),
            "wrong_pin_no_fallback_success": all(v["no_fallback_success"] for v in controls_wrong.values()),
            "wrong_pin_control_ok": all(v["typed_409"] and v["no_fallback_success"] and v["error_class_is_http_error"] and v["partial_is_none"] for v in controls_wrong.values()),
            "oracle_all_ok": all(e["oracle_ok"] is True for e in events),
            "result_parity_ok": all(e["parity_ok"] is True for e in events),
            "artifact_identity_unchanged": bool(after["artifact_identity_unchanged"]),
            "reader_matches_source_artifact": bool(after["reader_matches_source_artifact"]),
            "cross_generation_isolation_ok": bool(cross_generation_content_differs and wrong_pin_cross_generation_409),
            "redaction_self_check_ok": True,
        }
        if not controls["artifact_identity_unchanged"] or not controls["reader_matches_source_artifact"]:
            fail("artifact_identity_changed", "synthetic reader copies changed during benchmark")
        extra_public = {
            "fixture": {
                "synthetic_public": True,
                "git_generations": 2,
                "generations_distinct": pin_a != pin_b,
                "cross_generation_content_differs": bool(cross_generation_content_differs),
                "wrong_pin_cross_generation_409": bool(wrong_pin_cross_generation_409),
            }
        }
        report = _build_report(
            fixture_kind="public_synthetic_git_ab",
            baseline_info=baseline_info,
            candidate_info=candidate_info,
            config=config,
            selected=selected,
            events=events,
            controls=controls,
            resources=resources,
            tool_sha256=tool_sha,
            extra_public=extra_public,
        )
        forbidden = _collect_extra_forbidden(
            config,
            [
                pin_a,
                pin_b,
                str(repo),
                str(index_a),
                str(index_b),
                str(copy_base),
                str(copy_cand),
                str(Path(args.baseline_binary).resolve()),
                str(Path(args.candidate_binary).resolve()),
                str(work),
                str(log_base),
                str(log_cand),
                str(log_b),
                *([str(Path(args.private_out).resolve())] if args.private_out else []),
            ],
        )
        redaction = _redaction_check(report, forbidden)
        report["redaction"] = redaction
        controls["redaction_self_check_ok"] = redaction["self_check_ok"]
        report["controls"]["redaction_self_check_ok"] = redaction["self_check_ok"]
        report["verdict"]["measurement_valid"] = bool(
            report["verdict"]["parity_ok"]
            and all(v is True for k, v in report["controls"].items() if k != "cross_generation_isolation_ok")
            and report["controls"]["cross_generation_isolation_ok"] is True
        )
        report["verdict"]["controls_ok"] = bool(
            all(v is True for k, v in report["controls"].items() if k != "cross_generation_isolation_ok")
            and report["controls"]["cross_generation_isolation_ok"] is True
        )
        report["status"] = "passed" if report["verdict"]["measurement_valid"] else "failed"
        validate_public_report(report, require_passed=True)
        private_evidence = {
            "schema": PRIVATE_SCHEMA,
            "fixture_kind": "public_synthetic_git_ab",
            "tool": TOOL,
            "tool_sha256": tool_sha,
            "pin": pin_a,
            "pin_b": pin_b,
            "workload_selection": {
                "classes": sorted(SELECTED_CLASSES),
                "counts": {name: sum(1 for q in selected if q["opcode"] == name) for name in SELECTED_CLASSES},
            },
            "warmup_discarded_events": warmup_count,
            "block_totals_ms": {f"{k[0]}:{k[1]}": round(v, 3) for k, v in private["block_totals_ms"].items()},
            "events": private["private_events"],
        }
        return report, private_evidence
    finally:
        for proc in (baseline_proc, candidate_proc, fixture_proc):
            B164.stop_server(proc)
        for sampler in (baseline_sampler, candidate_sampler):
            if sampler is not None:
                try:
                    sampler.finish()
                except Exception:
                    pass
        shutil.rmtree(work, ignore_errors=True)


def _run_authorized(args: argparse.Namespace, baseline_info: dict[str, Any], candidate_info: dict[str, Any], tool_sha: str) -> tuple[dict[str, Any], dict[str, Any]]:
    for attr in ("config", "baseline_index", "candidate_index", "identity_index", "root", "snapshot"):
        if not getattr(args, attr):
            fail("config_invalid", f"authorized mode requires --{attr.replace('_', '-')}")
    config_path = Path(args.config)
    if not config_path.is_file():
        fail("config_invalid", "private workload config file missing")
    try:
        config = json.loads(config_path.read_text(encoding="utf-8"))
    except Exception:
        fail("config_invalid", "private workload config is not valid JSON")
    selected = validate_workload(config, "authorized_existing_fixed_snapshot")
    pin = str(args.snapshot)
    if config.get("pin") != pin:
        fail("pin_mismatch", "private config pin does not match explicit --snapshot")
    source = Path(args.identity_index)
    base_copy = Path(args.baseline_index)
    cand_copy = Path(args.candidate_index)
    root = Path(args.root)
    if not source.is_dir() or not base_copy.is_dir() or not cand_copy.is_dir() or not root.is_dir():
        fail("artifact_invalid", "authorized index/root path missing")
    try:
        current_pin = (source / "CURRENT").read_text(encoding="utf-8").strip()
    except OSError:
        fail("artifact_invalid", "identity CURRENT missing")
    if current_pin != pin:
        fail("artifact_pin_mismatch", "identity CURRENT differs from explicit fixed pin")
    for side, path in (("baseline", base_copy), ("candidate", cand_copy)):
        try:
            reader_pin = (path / "CURRENT").read_text(encoding="utf-8").strip()
        except OSError:
            fail("artifact_invalid", f"{side} reader CURRENT missing")
        if reader_pin != pin:
            fail("artifact_pin_mismatch", f"{side} reader CURRENT differs from explicit fixed pin")
        if path.resolve() == source.resolve():
            fail("artifact_invalid", "authorized mode requires independent read-only reader copies")
    _check_resources_preflight(base_copy, config)
    source_before = _validate_artifact_before(source, {"baseline": base_copy, "candidate": cand_copy})
    work_dir = _ensure_private_work_dir(args.work_dir)
    log_base = _server_log_path(work_dir, "baseline")
    log_cand = _server_log_path(work_dir, "candidate")
    baseline_proc = candidate_proc = None
    sampler_base = sampler_cand = None
    try:
        baseline_proc, port_base, _ = B164.start_server(args.baseline_binary, base_copy, root, pin, timeout=30, log_path=log_base)
        candidate_proc, port_cand, _ = B164.start_server(args.candidate_binary, cand_copy, root, pin, timeout=30, log_path=log_cand)
        stats_by_side = {}
        for side, port in (("baseline", port_base), ("candidate", port_cand)):
            stats = http_json_request(port, "/api/v1/stats", {}, timeout=30.0)
            aggregate = _authorized_snapshot_aggregate(stats["payload"]) if stats["status"] == 200 else None
            if aggregate != AUTHORIZED_SNAPSHOT_AGGREGATE:
                fail("artifact_aggregate_mismatch", f"{side} reader snapshot aggregate does not match fixed #146 public scale")
            stats_by_side[side] = aggregate
        first_file = next(q for q in selected if q["opcode"] == "file_window")
        controls_wrong = {
            "baseline": _wrong_pin_control(port_base, first_file, config["wrong_pin"], float(config["http_timeout_s"])),
            "candidate": _wrong_pin_control(port_cand, first_file, config["wrong_pin"], float(config["http_timeout_s"])),
        }
        fixed_queries = _make_selected_slots(selected)
        sampler_base = B164.ResourceSampler(baseline_proc.pid, base_copy)
        sampler_cand = B164.ResourceSampler(candidate_proc.pid, cand_copy)
        sampler_base.start()
        sampler_cand.start()
        try:
            events, private, warmup_count = _run_measurement(
                {"baseline": port_base, "candidate": port_cand},
                pin,
                config,
                selected,
                phase_timeout_s=float(config["phase_timeout_s"]),
                http_timeout_s=float(config["http_timeout_s"]),
                warmup_passes=int(config["warmup_passes"]),
                repeats=int(config["repeats"]),
                rounds=int(config["light_rounds_per_block"]),
                fixed_queries=fixed_queries,
            )
        finally:
            resources = {
                "baseline": _public_resources(sampler_base.finish()),
                "candidate": _public_resources(sampler_cand.finish()),
            }
    finally:
        B164.stop_server(baseline_proc)
        B164.stop_server(candidate_proc)
    after = _validate_artifact_after(source, {"baseline": base_copy, "candidate": cand_copy}, source_before)
    if not after["artifact_identity_unchanged"] or not after["reader_matches_source_artifact"]:
        fail("artifact_identity_changed", "source artifact or reader copy identity changed during benchmark")
    controls = {
        "binary_identity_ok": True,
        "schedule_interleaved_ok": True,
        "all_requests_bounded": _requests_bounded(events, config),
        "positive_pin_ok": all(e["oracle_ok"] is True and e["outcome"] in ("success", "partial") for e in events),
        "file_window_positive_pin_ok": all(e["oracle_ok"] is True and e["outcome"] == "success" for e in events if e["class"] == "file_window"),
        "wrong_pin_typed_409": all(v["typed_409"] for v in controls_wrong.values()),
        "wrong_pin_no_fallback_success": all(v["no_fallback_success"] for v in controls_wrong.values()),
        "wrong_pin_control_ok": all(v["typed_409"] and v["no_fallback_success"] and v["error_class_is_http_error"] and v["partial_is_none"] for v in controls_wrong.values()),
        "oracle_all_ok": all(e["oracle_ok"] is True for e in events),
        "result_parity_ok": all(e["parity_ok"] is True for e in events),
        "artifact_identity_unchanged": bool(after["artifact_identity_unchanged"]),
        "reader_matches_source_artifact": bool(after["reader_matches_source_artifact"]),
        "cross_generation_isolation_ok": None,
        "redaction_self_check_ok": True,
    }
    extra_public = {
        "artifact": {
            "reused_existing_immutable_artifact": True,
            "index_rebuilt": False,
            "capture_performed": False,
            "read_only_reader_started": True,
            "reader_used_temporary_copy": True,
            "reader_copies_independent": True,
            "reader_matches_source_artifact": True,
            "artifact_identity_unchanged": True,
        },
        "snapshot_aggregate": dict(AUTHORIZED_SNAPSHOT_AGGREGATE),
    }
    report = _build_report(
        fixture_kind="authorized_existing_fixed_snapshot",
        baseline_info=baseline_info,
        candidate_info=candidate_info,
        config=config,
        selected=selected,
        events=events,
        controls=controls,
        resources=resources,
        tool_sha256=tool_sha,
        extra_public=extra_public,
    )
    forbidden = _collect_extra_forbidden(
        config,
        [
            pin,
            config.get("wrong_pin", ""),
            str(source),
            str(base_copy),
            str(cand_copy),
            str(root),
            str(config_path),
            str(Path(args.baseline_binary).resolve()),
            str(Path(args.candidate_binary).resolve()),
            str(work_dir),
            str(log_base),
            str(log_cand),
            *([str(Path(args.private_out).resolve())] if args.private_out else []),
        ],
    )
    redaction = _redaction_check(report, forbidden)
    report["redaction"] = redaction
    report["controls"]["redaction_self_check_ok"] = redaction["self_check_ok"]
    report["verdict"]["measurement_valid"] = bool(
        report["verdict"]["parity_ok"]
        and all(v is True for k, v in report["controls"].items() if k != "cross_generation_isolation_ok")
    )
    report["verdict"]["controls_ok"] = bool(
        all(v is True for k, v in report["controls"].items() if k != "cross_generation_isolation_ok")
    )
    report["status"] = "passed" if report["verdict"]["measurement_valid"] else "failed"
    validate_public_report(report, require_passed=True)
    private_evidence = {
        "schema": PRIVATE_SCHEMA,
        "fixture_kind": "authorized_existing_fixed_snapshot",
        "tool": TOOL,
        "tool_sha256": tool_sha,
        "pin": pin,
        "wrong_pin": config.get("wrong_pin"),
        "workload_selection": {
            "classes": sorted(SELECTED_CLASSES),
            "counts": {name: sum(1 for q in selected if q["opcode"] == name) for name in SELECTED_CLASSES},
        },
        "warmup_discarded_events": warmup_count,
        "wrong_pin_controls": controls_wrong,
        "block_totals_ms": {f"{k[0]}:{k[1]}": round(v, 3) for k, v in private["block_totals_ms"].items()},
        "frozen_workload_config": config,
        "source_fingerprint_digest": B164.canonical_digest(source_before["source"]),
        "baseline_copy_fingerprint_digest": B164.canonical_digest(source_before["copies"]["baseline"]),
        "candidate_copy_fingerprint_digest": B164.canonical_digest(source_before["copies"]["candidate"]),
        "artifact_identity_after": after,
        "events": private["private_events"],
    }
    return report, private_evidence


def _requests_bounded(events: list[dict[str, Any]], config: dict[str, Any]) -> bool:
    http_ms = float(config["http_timeout_s"]) * 1000.0 + REQUEST_GRACE_MS
    phase_ms = float(config["phase_timeout_s"]) * 1000.0 + BLOCK_GRACE_MS
    if any(float(e["duration_ms"]) > http_ms for e in events):
        return False
    repeats = int(config["repeats"])
    for repeat_index in range(repeats):
        for side in ("baseline", "candidate"):
            total = sum(float(e["duration_ms"]) for e in events if e["repeat"] == repeat_index and e["side"] == side)
            if total > phase_ms:
                return False
    return True


def validate_public_report(report: Any, *, require_passed: bool = True) -> None:
    if not isinstance(report, dict):
        _verify_fail("report_schema_invalid", "report must be an object")
    fixture_kind = report.get("fixture_kind")
    if fixture_kind not in FIXTURE_KINDS:
        _verify_fail("report_schema_invalid", "fixture_kind invalid")
    top_keys = set(TOP_KEYS)
    if fixture_kind == "authorized_existing_fixed_snapshot":
        top_keys |= AUTHORIZED_EXTRA_KEYS
    else:
        top_keys |= SYNTHETIC_EXTRA_KEYS
    _exact_keys(report, top_keys, "report")
    _req(report["schema"] == SCHEMA, "report_schema_invalid", "schema mismatch")
    _req(report["schema_version"] == SCHEMA_VERSION and _is_int(report["schema_version"]), "report_schema_invalid", "schema_version mismatch")
    _req(report["tool"] == TOOL, "report_schema_invalid", "tool mismatch")
    _hex64(report["tool_sha256"], "report.tool_sha256")
    _req(report["kind"] == KIND, "report_schema_invalid", "kind mismatch")
    _req(report["status"] in ("passed", "failed"), "report_schema_invalid", "status invalid")
    if require_passed:
        _req(report["status"] == "passed", "report_not_passed", "report status is not passed")
    for side in ("baseline", "candidate"):
        binary = report[side]
        _exact_keys(binary, BINARY_KEYS, side)
        _hex40(binary["code_commit"], f"{side}.code_commit")
        _hex64(binary["binary_sha256"], f"{side}.binary_sha256")
        _req(binary["dirty"] == "false", "report_consistency_violation", f"{side}.dirty must be 'false'")
        _req(_is_int(binary["index_format"]) and binary["index_format"] == AUTHORIZED_INDEX_FORMAT, "report_consistency_violation", f"{side}.index_format must be 22")
        _req(isinstance(binary["version"], str) and bool(binary["version"]), "report_schema_invalid", f"{side}.version invalid")
        _req(isinstance(binary["static_musl"], bool), "report_schema_invalid", f"{side}.static_musl invalid")
        if fixture_kind == "authorized_existing_fixed_snapshot":
            expected = BASELINE_COMMIT if side == "baseline" else CANDIDATE_COMMIT
            _req(binary["code_commit"] == expected, "report_consistency_violation", f"authorized {side} commit mismatch")
            _req(binary["version"] == AUTHORIZED_VERSION, "report_consistency_violation", f"authorized {side} version mismatch")
            _req(binary["static_musl"] is True, "report_consistency_violation", f"authorized {side} must be static musl")
    env = report["environment"]
    _exact_keys(env, ENVIRONMENT_KEYS, "environment")
    _req(env["os_family"] in ("Linux", "Windows", "Darwin"), "report_schema_invalid", "environment.os_family invalid")
    _req(isinstance(env["os_arch"], str) and env["os_arch"] in ("x86_64", "AMD64", "aarch64", "arm64"), "report_schema_invalid", "environment.os_arch invalid")
    _req(isinstance(env["python"], str) and re.fullmatch(r"[0-9]+\.[0-9]+(\.[0-9]+)?", env["python"]) is not None, "report_schema_invalid", "environment.python invalid")
    _req(_is_int(env["cpu_logical"]) and env["cpu_logical"] >= 1, "report_schema_invalid", "environment.cpu_logical invalid")
    workload = report["workload"]
    _exact_keys(workload, WORKLOAD_KEYS, "workload")
    expected_labels = EXPECTED_LABELS[fixture_kind]
    _req(workload["public_workload_id"] == expected_labels["public_workload_id"], "report_consistency_violation", "workload public_workload_id mismatch")
    _req(workload["pin_alias"] == expected_labels["pin_alias"], "report_consistency_violation", "workload pin_alias mismatch")
    _req(workload["mount_aliases"] == expected_labels["mount_aliases"], "report_consistency_violation", "workload mount_aliases mismatch")
    _req(workload["selected_classes"] == sorted(SELECTED_CLASSES), "report_consistency_violation", "workload selected_classes mismatch")
    _req(workload["oracle_truth_sources"] == sorted(SELECTED_CLASSES), "report_consistency_violation", "workload oracle_truth_sources mismatch")
    counts = workload["class_counts"]
    _exact_keys(counts, set(SELECTED_CLASSES), "workload.class_counts")
    for cls in SELECTED_CLASSES:
        _req(_is_int(counts[cls]) and counts[cls] >= 0, "report_schema_invalid", f"workload.class_counts.{cls} invalid")
    _req(counts["search_unique"] == REQUIRED_SEARCH_UNIQUE, "report_consistency_violation", "search_unique count mismatch")
    _req(counts["search_no_hit"] == REQUIRED_SEARCH_NO_HIT, "report_consistency_violation", "search_no_hit count mismatch")
    _req(MIN_FILE_WINDOW <= counts["file_window"] <= MAX_FILE_WINDOW, "report_consistency_violation", "file_window count mismatch")
    warmup = workload["warmup_passes"]
    repeats = workload["measured_repeats"]
    rounds = workload["rounds_per_query_per_block"]
    _req(_is_int(warmup) and BOUNDS["warmup_min"] <= warmup <= BOUNDS["warmup_max"], "report_consistency_violation", "workload.warmup_passes invalid")
    _req(_is_int(repeats) and BOUNDS["repeats_min"] <= repeats <= BOUNDS["repeats_max"], "report_consistency_violation", "workload.measured_repeats invalid")
    _req(_is_int(rounds) and BOUNDS["rounds_min"] <= rounds <= BOUNDS["rounds_max"], "report_consistency_violation", "workload.rounds invalid")
    _req(workload["schedule"] == _schedule_for(repeats), "report_consistency_violation", "workload.schedule must be fixed interleaved AB/BA order")
    _req(workload["single_read"] is True and workload["mixed_heavy_included"] is False, "report_consistency_violation", "workload must be single-read only")
    for key in ("http_timeout_s", "phase_timeout_s"):
        val = workload[key]
        _req(not isinstance(val, bool) and isinstance(val, (int, float)) and math.isfinite(float(val)) and BOUNDS["timeout_min"] <= float(val) <= BOUNDS["timeout_max"], "report_consistency_violation", f"workload.{key} invalid")
    events = report["events"]
    _req(isinstance(events, list) and bool(events), "report_schema_invalid", "events must be a non-empty list")
    expected_total = 2 * repeats * rounds * sum(counts.values())
    _req(len(events) == expected_total, "report_consistency_violation", "events count mismatch")
    seen: dict[tuple[str, str, int, int, int], dict[str, Any]] = {}
    by_repeat_side: dict[tuple[int, str], list[dict[str, Any]]] = {}
    for index, event in enumerate(events):
        _exact_keys(event, EVENT_KEYS, f"events[{index}]")
        _req(event["sequence"] == index, "report_consistency_violation", f"events[{index}].sequence mismatch")
        _req(event["side"] in ("baseline", "candidate"), "report_schema_invalid", f"events[{index}].side invalid")
        _req(event["class"] in SELECTED_CLASSES, "report_schema_invalid", f"events[{index}].class invalid")
        _req(_is_int(event["repeat"]) and 0 <= event["repeat"] < repeats, "report_schema_invalid", f"events[{index}].repeat invalid")
        _req(_is_int(event["round"]) and 0 <= event["round"] < rounds, "report_schema_invalid", f"events[{index}].round invalid")
        _req(_is_int(event["slot"]) and 0 <= event["slot"] < counts[event["class"]], "report_schema_invalid", f"events[{index}].slot invalid")
        key = (event["side"], event["class"], event["repeat"], event["round"], event["slot"])
        _req(key not in seen, "report_consistency_violation", "duplicate event slot")
        seen[key] = event
        _req(isinstance(event["duration_ms"], (int, float)) and not isinstance(event["duration_ms"], bool) and math.isfinite(float(event["duration_ms"])) and float(event["duration_ms"]) >= 0, "report_schema_invalid", f"events[{index}].duration_ms invalid")
        _req(_is_int(event["http_status"]) and 0 <= event["http_status"] <= 599, "report_schema_invalid", f"events[{index}].http_status invalid")
        _req(_is_int(event["body_bytes"]) and event["body_bytes"] >= 0, "report_schema_invalid", f"events[{index}].body_bytes invalid")
        _req(event["error_class"] in ERROR_CLASSES, "report_schema_invalid", f"events[{index}].error_class invalid")
        _req(event["outcome"] in OUTCOMES, "report_schema_invalid", f"events[{index}].outcome invalid")
        _req(isinstance(event["oracle_ok"], bool) and isinstance(event["parity_ok"], bool), "report_schema_invalid", f"events[{index}] booleans invalid")
        if event["outcome"] in ("success", "partial"):
            _req(event["error_class"] == "none" and event["http_status"] == 200, "report_consistency_violation", "successful event has error status/class")
        elif event["outcome"] == "busy":
            _req(event["error_class"] == "busy", "report_consistency_violation", "busy event error_class mismatch")
        else:
            _req(event["error_class"] in ("transport", "timeout", "invalid_json", "http_error"), "report_consistency_violation", "error event error_class mismatch")
        if event["class"] in ("search_unique", "search_no_hit"):
            _req(isinstance(event["response_complete"], bool) and isinstance(event["response_truncated"], bool), "report_consistency_violation", "search event complete/truncated must be booleans")
            _req(event["outcome"] in ("success", "partial"), "report_consistency_violation", "search event must not be error in passed report")
            _req(event["outcome"] == ("partial" if (not event["response_complete"] or event["response_truncated"]) else "success"), "report_consistency_violation", "search event outcome/complete/truncated mismatch")
            _req(_is_int(event["result_count"]) and event["result_count"] >= 0, "report_schema_invalid", "search result_count invalid")
            _req(_is_int(event["candidate_files"]) and event["candidate_files"] >= 0, "report_schema_invalid", "search candidate_files invalid")
            _req(_is_int(event["scanned_files"]) and event["scanned_files"] >= 0, "report_schema_invalid", "search scanned_files invalid")
            _req(isinstance(event["full_scan"], bool), "report_schema_invalid", "search full_scan invalid")
        else:
            _req(event["response_complete"] is None and event["response_truncated"] is None, "report_consistency_violation", "file_window complete/truncated must be null")
            _req(event["outcome"] == "success", "report_consistency_violation", "file_window event must be success in passed report")
            _req(_is_int(event["result_count"]) and event["result_count"] >= 0, "report_schema_invalid", "file_window result_count invalid")
            _req(event["candidate_files"] is None and event["scanned_files"] is None and event["full_scan"] is None, "report_consistency_violation", "file_window work counters must be null")
        by_repeat_side.setdefault((event["repeat"], event["side"]), []).append(event)
    # Execution order must follow the fixed AB/BA/AB schedule in complete blocks.
    cursor = 0
    for repeat_index in range(repeats):
        for side in _schedule_for(repeats)[repeat_index]:
            block_count = rounds * sum(counts.values())
            block_events = events[cursor : cursor + block_count]
            _req(len(block_events) == block_count and all(e["repeat"] == repeat_index and e["side"] == side for e in block_events), "report_consistency_violation", "event order does not match interleaved schedule")
            cursor += block_count
        for cls in SELECTED_CLASSES:
            for round_index in range(rounds):
                for slot in range(counts[cls]):
                    b = seen.get(("baseline", cls, repeat_index, round_index, slot))
                    c = seen.get(("candidate", cls, repeat_index, round_index, slot))
                    _req(b is not None and c is not None, "report_consistency_violation", "missing baseline/candidate pair")
                    expected_parity = bool(
                        b["oracle_ok"] is True
                        and c["oracle_ok"] is True
                        and b["outcome"] in ("success", "partial")
                        and c["outcome"] in ("success", "partial")
                        and b["outcome"] == c["outcome"]
                        and b["http_status"] == c["http_status"]
                        and b["error_class"] == c["error_class"]
                        and all(b[k] == c[k] for k in ("response_complete", "response_truncated", "result_count", "candidate_files", "scanned_files", "full_scan"))
                    )
                    _req(b["parity_ok"] == expected_parity and c["parity_ok"] == expected_parity, "report_consistency_violation", "event parity_ok differs from recomputed parity")
    # Summary recomputation.
    summary = report["summary"]
    _exact_keys(summary, SUMMARY_KEYS, "summary")
    for side in ("baseline", "candidate"):
        _exact_keys(summary[side], set(SELECTED_CLASSES), f"summary.{side}")
        for cls in SELECTED_CLASSES:
            subset = [e for e in events if e["side"] == side and e["class"] == cls]
            expected = _summary_side_class(subset)
            _exact_keys(summary[side][cls], SUMMARY_SIDE_KEYS, f"summary.{side}.{cls}")
            _req(summary[side][cls] == expected, "report_consistency_violation", f"summary.{side}.{cls} does not match events")
    comparisons = summary["comparison"]
    _exact_keys(comparisons, set(SELECTED_CLASSES), "summary.comparison")
    for cls in SELECTED_CLASSES:
        _exact_keys(comparisons[cls], COMPARISON_KEYS, f"summary.comparison.{cls}")
        _req(comparisons[cls] == _comparison(summary["baseline"][cls], summary["candidate"][cls]), "report_consistency_violation", f"comparison.{cls} mismatch")
    parity_summary = summary["parity"]
    _exact_keys(parity_summary, PARITY_KEYS, "summary.parity")
    expected_by_class = {
        cls: bool([e for e in events if e["class"] == cls]) and all(e["parity_ok"] is True for e in events if e["class"] == cls)
        for cls in SELECTED_CLASSES
    }
    _req(parity_summary["by_class"] == expected_by_class, "report_consistency_violation", "summary.parity.by_class mismatch")
    _req(parity_summary["all_classes_parity_ok"] == all(expected_by_class.values()), "report_consistency_violation", "summary.parity.all_classes_parity_ok mismatch")
    # Controls and verdict recomputation.
    controls = report["controls"]
    _exact_keys(controls, CONTROL_KEYS, "controls")
    for key in CONTROL_KEYS:
        if key == "cross_generation_isolation_ok" and fixture_kind == "authorized_existing_fixed_snapshot":
            _req(controls[key] is None, "report_consistency_violation", "authorized cross_generation_isolation_ok must be null")
        else:
            _req(controls[key] is True, "report_consistency_violation", f"controls.{key} must be true")
    expected_bounded = _requests_bounded(events, {"http_timeout_s": workload["http_timeout_s"], "phase_timeout_s": workload["phase_timeout_s"], "repeats": repeats})
    _req(controls["all_requests_bounded"] == expected_bounded, "report_consistency_violation", "controls.all_requests_bounded mismatch")
    _req(controls["schedule_interleaved_ok"] is True, "report_consistency_violation", "schedule_interleaved_ok must be true")
    expected_oracle = all(e["oracle_ok"] is True for e in events)
    expected_parity = all(e["parity_ok"] is True for e in events)
    _req(controls["oracle_all_ok"] == expected_oracle, "report_consistency_violation", "controls.oracle_all_ok mismatch")
    _req(controls["result_parity_ok"] == expected_parity, "report_consistency_violation", "controls.result_parity_ok mismatch")
    expected_positive = all(e["oracle_ok"] is True and e["outcome"] in ("success", "partial") for e in events)
    _req(controls["positive_pin_ok"] == expected_positive, "report_consistency_violation", "controls.positive_pin_ok mismatch")
    expected_file_positive = all(e["oracle_ok"] is True and e["outcome"] == "success" for e in events if e["class"] == "file_window")
    _req(controls["file_window_positive_pin_ok"] == expected_file_positive, "report_consistency_violation", "controls.file_window_positive_pin_ok mismatch")
    if fixture_kind == "authorized_existing_fixed_snapshot":
        _req(report["snapshot_aggregate"] == AUTHORIZED_SNAPSHOT_AGGREGATE, "report_consistency_violation", "snapshot_aggregate mismatch")
        artifact = report["artifact"]
        _exact_keys(artifact, AUTHORIZED_ARTIFACT_KEYS, "artifact")
        expected_artifact = {
            "reused_existing_immutable_artifact": True,
            "index_rebuilt": False,
            "capture_performed": False,
            "read_only_reader_started": True,
            "reader_used_temporary_copy": True,
            "reader_copies_independent": True,
            "reader_matches_source_artifact": True,
            "artifact_identity_unchanged": True,
        }
        _req(artifact == expected_artifact, "report_consistency_violation", "artifact flags mismatch")
    else:
        fixture = report["fixture"]
        _exact_keys(fixture, FIXTURE_KEYS, "fixture")
        _req(fixture["synthetic_public"] is True and fixture["git_generations"] == 2, "report_consistency_violation", "fixture metadata mismatch")
        for key in ("generations_distinct", "cross_generation_content_differs", "wrong_pin_cross_generation_409"):
            _req(fixture[key] is True, "report_consistency_violation", f"fixture.{key} must be true")
    resources = report["resources"]
    _exact_keys(resources, RESOURCES_KEYS, "resources")
    for side in ("baseline", "candidate"):
        res = resources[side]
        _exact_keys(res, RESOURCE_KEYS, f"resources.{side}")
        _req(isinstance(res["sampled"], bool), "report_schema_invalid", f"resources.{side}.sampled invalid")
        for key in ("rss_start_kb", "rss_peak_kb", "rss_end_kb", "cpu_ticks_delta"):
            val = res[key]
            _req(val is None or (_is_int(val) and val >= 0), "report_schema_invalid", f"resources.{side}.{key} invalid")
        if res["sampled"] is False:
            _req(all(res[key] is None for key in ("rss_start_kb", "rss_peak_kb", "rss_end_kb", "cpu_ticks_delta")), "report_consistency_violation", f"resources.{side} unsampled entries must be null")
        else:
            _req(any(res[key] is not None for key in ("rss_start_kb", "rss_peak_kb", "rss_end_kb", "cpu_ticks_delta")), "report_consistency_violation", f"resources.{side} sampled but all null")
    verdict = report["verdict"]
    _exact_keys(verdict, VERDICT_KEYS, "verdict")
    unique_imp = comparisons["search_unique"]["candidate_p50_ms"] < comparisons["search_unique"]["baseline_p50_ms"]
    nohit_imp = comparisons["search_no_hit"]["candidate_p50_ms"] < comparisons["search_no_hit"]["baseline_p50_ms"]
    file_imp = comparisons["file_window"]["candidate_p50_ms"] < comparisons["file_window"]["baseline_p50_ms"]
    if unique_imp and nohit_imp:
        conclusion = "both_search_classes_p50_improved"
    elif unique_imp or nohit_imp:
        conclusion = "one_search_class_p50_improved"
    else:
        conclusion = "no_search_class_p50_improved_measured"
    controls_ok = all(v is True for k, v in controls.items() if k != "cross_generation_isolation_ok") and (
        fixture_kind != "public_synthetic_git_ab" or controls.get("cross_generation_isolation_ok") is True
    )
    measurement_valid = bool(parity_summary["all_classes_parity_ok"] and controls_ok and expected_oracle)
    _req(verdict["parity_ok"] == parity_summary["all_classes_parity_ok"], "report_consistency_violation", "verdict.parity_ok mismatch")
    _req(verdict["controls_ok"] == controls_ok, "report_consistency_violation", "verdict.controls_ok mismatch")
    _req(verdict["measurement_valid"] == measurement_valid, "report_consistency_violation", "verdict.measurement_valid mismatch")
    _req(verdict["search_unique_p50_improved"] == unique_imp and verdict["search_no_hit_p50_improved"] == nohit_imp and verdict["file_window_p50_improved"] == file_imp, "report_consistency_violation", "verdict improvement flags mismatch")
    _req(verdict["improvement_established"] == (unique_imp and nohit_imp), "report_consistency_violation", "verdict.improvement_established mismatch")
    _req(verdict["conclusion"] == conclusion, "report_consistency_violation", "verdict.conclusion mismatch")
    _req(report["status"] == ("passed" if measurement_valid else "failed"), "report_consistency_violation", "report status differs from measurement validity")
    if require_passed:
        _req(measurement_valid is True, "report_not_passed", "measurement invalid")
    redaction = report["redaction"]
    _exact_keys(redaction, REDACTION_KEYS, "redaction")
    _req(redaction["self_check_ok"] is True, "report_consistency_violation", "redaction self_check_ok must be true")
    _req(_is_int(redaction["private_markers_checked"]) and redaction["private_markers_checked"] >= 1, "report_schema_invalid", "private_markers_checked invalid")
    _req(report["limitations"] == PUBLIC_LIMITATIONS, "report_consistency_violation", "limitations must equal fixed public text")


def run_benchmark(args: argparse.Namespace) -> tuple[dict[str, Any], dict[str, Any]]:
    out_path = output_guard(args.out)
    private_path = output_guard(args.private_out) if args.private_out else None
    if private_path is not None and private_path.resolve() == out_path.resolve():
        fail("output_exists", "public and private output paths must differ")
    tool_sha = B164.sha256_file(Path(__file__).resolve())
    fixture_kind = "authorized_existing_fixed_snapshot" if args.fixture == "authorized" else "public_synthetic_git_ab"
    baseline_info = read_binary_identity(args.baseline_binary, "baseline", fixture_kind, args.expect_baseline_sha256)
    candidate_info = read_binary_identity(args.candidate_binary, "candidate", fixture_kind, args.expect_candidate_sha256)
    if args.fixture == "authorized":
        report, private = _run_authorized(args, baseline_info, candidate_info, tool_sha)
    else:
        report, private = _run_synthetic(args, baseline_info, candidate_info, tool_sha)
    validate_public_report(report, require_passed=True)
    write_json_new(out_path, report)
    if private_path is not None:
        write_json_new(private_path, private)
    return report, private


class JsonArgumentParser(argparse.ArgumentParser):
    def error(self, message: str):  # type: ignore[override]
        fail("bad_arguments", message)


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = JsonArgumentParser(description=__doc__)
    parser.add_argument("--fixture", choices=("synthetic", "authorized"), default="synthetic")
    parser.add_argument("--baseline-binary", default=os.environ.get("XREF_BASELINE_BIN", ""))
    parser.add_argument("--candidate-binary", default=os.environ.get("XREF_CANDIDATE_BIN", os.environ.get("XREF_BIN", "")))
    parser.add_argument("--baseline-index", default="")
    parser.add_argument("--candidate-index", default="")
    parser.add_argument("--identity-index", default="")
    parser.add_argument("--root", default="")
    parser.add_argument("--snapshot", default="")
    parser.add_argument("--config", default="")
    parser.add_argument("--out", default="")
    parser.add_argument("--private-out", default="")
    parser.add_argument("--work-dir", default="")
    parser.add_argument("--expect-baseline-sha256", default=None)
    parser.add_argument("--expect-candidate-sha256", default=None)
    parser.add_argument("--verify-report", default="")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    try:
        args = parse_args(argv)
        if args.verify_report:
            path = Path(args.verify_report)
            try:
                report = json.loads(path.read_text(encoding="utf-8"))
            except Exception:
                fail("report_schema_invalid", "report is not valid JSON")
            validate_public_report(report, require_passed=True)
            payload = {
                "ok": True,
                "schema": report["schema"],
                "fixture_kind": report["fixture_kind"],
                "status": report["status"],
                "improvement_established": report["verdict"]["improvement_established"],
                "conclusion": report["verdict"]["conclusion"],
            }
            sys.stdout.write(json.dumps(payload, ensure_ascii=True, indent=2) + "\n")
            return 0
        if not args.baseline_binary or not args.candidate_binary:
            fail("bad_arguments", "--baseline-binary and --candidate-binary are required")
        if not args.out:
            fail("bad_arguments", "--out is required")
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
            "binary_not_found",
            "binary_identity_mismatch",
            "config_invalid",
            "pin_mismatch",
            "artifact_invalid",
            "artifact_pin_mismatch",
            "artifact_aggregate_mismatch",
            "reader_artifact_mismatch",
            "resource_blocker",
            "workdir_missing",
            "report_not_passed",
            "report_schema_invalid",
            "report_allowlist_violation",
            "report_consistency_violation",
        ):
            return 2 if exc.code not in ("report_not_passed",) else 1
        return 1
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
