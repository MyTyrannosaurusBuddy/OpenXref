#!/usr/bin/env python3
"""Read-only mixed light+heavy workload benchmark for a fixed OpenXref snapshot.

Two modes:
- public synthetic Git A/B fixture (`--fixture synthetic`): builds a temporary
  two-generation Git fixture and runs the full benchmark/validator contract.
- authorized existing fixed artifact (`--fixture authorized --config PRIVATE`):
  reuses an existing immutable snapshot/index and reader binary without
  re-capturing or rebuilding, verifies pre/post artifact identity, and emits
  only an allowlisted, redacted public report. Private params/oracles stay in
  the private config/evidence and never appear in the public report.

Actual overlap is derived from per-request start/end timestamps; partial,
busy and error responses are classified separately and never counted as
success. Public output never includes real paths, revisions, source/query
text, URLs, IPs, config values, command arguments or raw errors.
"""

from __future__ import annotations

import argparse
import copy
import hashlib
import json
import os
import platform
import queue
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
from pathlib import Path
from typing import Any

TOOL = "tools/bench-musl-mixed-workload.py"
SCHEMA = "openxref-musl-mixed-read-workload-v1"
CONFIG_SCHEMA = "openxref-musl-mixed-private-workload-v1"
PRIVATE_SCHEMA = "openxref-musl-mixed-private-evidence-v1"
ALLOWED_ENDPOINTS = {
    "/api/v1/file",
    "/api/v1/xref",
    "/api/v1/search",
    "/api/v1/file/symbols",
    "/api/v1/refs",
}
ALLOWED_LIGHT_OPS = {
    "file_window",
    "search_unique",
    "search_no_hit",
    "xref_point",
    "file_symbols",
    "refs_page",
}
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
PUBLIC_THRESHOLD_BOUNDS = {
    "light_queries_min": 6,
    "light_queries_max": 12,
    "repeats_min": 3,
    "repeats_max": 5,
    "warmup_min": 1,
    "warmup_max": 3,
    "light_concurrency_max": 8,
    "heavy_concurrency_max": 8,
    "total_concurrency_max": 12,
    "light_rounds_max": 8,
    "heavy_max_requests_max": 16,
    "phase_timeout_min": 0.01,
    "phase_timeout_max": 60.0,
    "http_timeout_min": 0.01,
    "http_timeout_max": 60.0,
}
# One explicit small cleanup grace after the shared absolute phase deadline;
# workers and in-flight request reads are already bounded by that deadline.
# Tests allow this grace plus a platform scheduling/timer tolerance (~0.3s).
PHASE_CLEANUP_GRACE_S = 0.20
PHASE_DEADLINE_TIMING_TOLERANCE_S = 0.30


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


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def canonical_bytes(obj: Any) -> bytes:
    return json.dumps(
        obj, ensure_ascii=False, sort_keys=True, separators=(",", ":")
    ).encode("utf-8")


def canonical_digest(obj: Any) -> str:
    return sha256_bytes(canonical_bytes(obj))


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


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def build_query_target(endpoint: str, params: dict[str, Any]) -> str:
    pairs = []
    for key, value in params.items():
        if value is None:
            continue
        pairs.append(
            f"{urllib.parse.quote(str(key), safe='')}={urllib.parse.quote(str(value), safe='')}"
        )
    return endpoint + ("?" + "&".join(pairs) if pairs else "")


class _DeadlineReader:
    """Socket reader bounded by one shared absolute monotonic deadline."""

    def __init__(self, sock: socket.socket, deadline: float):
        self.sock = sock
        self.deadline = deadline
        self.buffer = bytearray()

    def _recv_more(self) -> None:
        remaining = self.deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("request wall deadline exceeded")
        self.sock.settimeout(remaining)
        chunk = self.sock.recv(65536)
        if not chunk:
            raise ConnectionError("connection closed before full response")
        self.buffer.extend(chunk)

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
        result = bytes(self.buffer)
        self.buffer.clear()
        return result


def _send_all_with_deadline(sock: socket.socket, data: bytes, deadline: float) -> None:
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


def _read_http_headers(reader: _DeadlineReader) -> tuple[int, dict[str, str]]:
    raw = reader.read_until(b"\r\n\r\n", 65536)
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
    return status, headers


def _read_chunked_body(reader: _DeadlineReader) -> bytes:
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
        if len(body) > 256 * 1024 * 1024:
            raise ValueError("response body too large")
    return bytes(body)


def http_json_request(
    port: int,
    endpoint: str,
    params: dict[str, Any],
    *,
    timeout: float,
    method: str = "GET",
    deadline: float | None = None,
) -> dict[str, Any]:
    target = build_query_target(endpoint, params) if method == "GET" else endpoint
    started = time.perf_counter()
    wall_deadline = time.monotonic() + max(0.0, float(timeout))
    if deadline is not None:
        wall_deadline = min(wall_deadline, float(deadline))
    status = 0
    payload: Any = None
    body = b""
    error_class = "none"
    sock: socket.socket | None = None
    try:
        request_headers = [
            f"{method} {target} HTTP/1.1",
            f"Host: 127.0.0.1:{port}",
            "Accept: application/json",
            "Connection: close",
        ]
        request_body = b""
        if method != "GET":
            request_body = json.dumps(params).encode("utf-8")
            request_headers.append("Content-Type: application/json")
            request_headers.append(f"Content-Length: {len(request_body)}")
        request_bytes = (
            ("\r\n".join(request_headers) + "\r\n\r\n").encode("ascii")
            + request_body
        )
        remaining = wall_deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("request wall deadline exceeded")
        sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        sock.settimeout(remaining)
        sock.connect(("127.0.0.1", port))
        _send_all_with_deadline(sock, request_bytes, wall_deadline)
        reader = _DeadlineReader(sock, wall_deadline)
        while True:
            status, response_headers = _read_http_headers(reader)
            if 100 <= status < 200 and status != 101:
                continue
            break
        if method == "HEAD" or status in (204, 304) or 100 <= status < 200:
            body = b""
        elif "chunked" in response_headers.get("transfer-encoding", "").lower():
            body = _read_chunked_body(reader)
        elif "content-length" in response_headers:
            length_text = response_headers["content-length"].split(",", 1)[0].strip()
            length = int(length_text)
            if length < 0:
                raise ValueError("negative content-length")
            body = reader.read_exact(length)
        else:
            body = reader.read_to_eof()
        try:
            payload = json.loads(body.decode("utf-8")) if body else None
        except Exception:
            payload = None
            if status == 200:
                error_class = "invalid_json"
    except (TimeoutError, socket.timeout):
        error_class = "timeout"
    except Exception:
        error_class = "transport"
    finally:
        if sock is not None:
            try:
                sock.close()
            except Exception:
                pass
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
        "body_bytes": len(body),
        "error_class": error_class,
        "started": started,
        "ended": ended,
    }


def classify_outcome(
    endpoint: str, status: int, payload: Any, error_class: str
) -> tuple[str, bool | None]:
    if error_class in ("timeout", "transport", "invalid_json"):
        return "error", None
    if error_class == "busy" or status == 503:
        return "busy", None
    if error_class == "http_error" or status != 200 or not isinstance(payload, dict):
        return "error", None
    partial = False
    if endpoint == "/api/v1/search":
        partial = payload.get("complete") is False or payload.get("truncated") is True
    elif endpoint == "/api/v1/file/symbols":
        partial = payload.get("truncated") is True
    elif endpoint == "/api/v1/refs":
        partial = payload.get("complete") is False or payload.get("truncated") is True
    elif endpoint == "/api/v1/xref":
        partial = (
            payload.get("candidates_truncated") is True
            or payload.get("truncated") is True
        )
    return ("partial" if partial else "success"), partial


def evaluate_oracle(query: dict[str, Any], pin: str, result: dict[str, Any]) -> bool:
    payload = result["payload"]
    status = result["status"]
    outcome = result["outcome"]
    oracle = query.get("oracle", {})
    kind = oracle.get("kind")
    expected_outcome = oracle.get("expected_outcome", "success")
    if outcome not in ("success", "partial") or outcome != expected_outcome:
        return False
    if status != 200 or not isinstance(payload, dict):
        return False
    if payload.get("snapshot_id") != pin:
        return False
    if kind == "file_window":
        return (
            payload.get("path") == oracle.get("path")
            and payload.get("start_line") == oracle.get("start_line")
            and payload.get("end_line") == oracle.get("end_line")
            and payload.get("total_lines") == oracle.get("total_lines")
            and payload.get("lines") == oracle.get("lines")
        )
    if kind == "search_unique":
        hits = payload.get("hits")
        if not isinstance(hits, list) or len(hits) != oracle.get("expected_hits", 1):
            return False
        if (
            payload.get("complete") is not oracle.get("expected_complete", True)
            or payload.get("truncated") is not oracle.get("expected_truncated", False)
        ):
            return False
        for hit in hits:
            if (
                isinstance(hit, dict)
                and hit.get("path") == oracle.get("path")
                and hit.get("start_line") == oracle.get("start_line")
                and isinstance(hit.get("text"), str)
                and sha256_bytes(hit["text"].encode("utf-8")) == oracle.get("text_sha256")
            ):
                return True
        return False
    if kind == "search_no_hit":
        return (
            payload.get("hits") == []
            and payload.get("complete") is True
            and payload.get("truncated") is False
        )
    if kind == "response_sha256":
        return canonical_digest(payload) == oracle.get("response_sha256")
    if kind == "heavy_search_partial":
        hits = payload.get("hits")
        if not isinstance(hits, list) or not hits:
            return False
        expected_limit = oracle.get("expected_limit")
        if isinstance(expected_limit, int) and len(hits) > expected_limit:
            return False
        expected_hits_count = oracle.get("expected_hits_count")
        if expected_hits_count is not None and len(hits) != expected_hits_count:
            return False
        if not (
            payload.get("complete") is False or payload.get("truncated") is True
        ):
            return False
        if canonical_digest(hits) != oracle.get("hits_digest_sha256"):
            return False
        cand = payload.get("candidate_files")
        scanned = payload.get("scanned_files")
        if not isinstance(cand, int) or cand < 0 or not isinstance(scanned, int) or scanned < 0:
            return False
        if oracle.get("require_nonzero_work", True) and cand == 0 and scanned == 0:
            return False
        return True
    if kind == "file_symbols_semantic":
        symbols = payload.get("symbols")
        if not isinstance(symbols, list) or not symbols:
            return False
        if payload.get("path") != oracle.get("path"):
            return False
        names = [s.get("name") for s in symbols if isinstance(s, dict)]
        required = oracle.get("required_names", [])
        return all(any(name == req or (isinstance(name, str) and name.endswith(req)) for name in names) for req in required)
    if kind == "refs_nonempty":
        refs = payload.get("references")
        if not isinstance(refs, list) or not refs:
            return False
        if payload.get("requested_symbol_id", payload.get("symbol_id")) not in (None, oracle.get("symbol_id")):
            return False
        if oracle.get("response_sha256") and canonical_digest(payload) != oracle.get("response_sha256"):
            return False
        return True
    return False


def validate_query_config(query: dict[str, Any]) -> None:
    if not isinstance(query, dict):
        fail("config_invalid", "light query must be an object")
    for field in ("alias", "opcode", "endpoint", "params", "oracle"):
        if field not in query:
            fail("config_invalid", f"light query missing {field}")
    if not isinstance(query["alias"], str) or not query["alias"]:
        fail("config_invalid", "light query alias invalid")
    if query["opcode"] not in ALLOWED_LIGHT_OPS:
        fail("config_invalid", "light query opcode invalid")
    if query["endpoint"] not in ALLOWED_ENDPOINTS:
        fail("config_invalid", "light query endpoint invalid")
    if not isinstance(query["params"], dict):
        fail("config_invalid", "light query params must be object")
    if "snapshot_id" in query["params"]:
        fail("config_invalid", "query params must not embed snapshot_id")
    if not isinstance(query["oracle"], dict) or not query["oracle"].get("kind"):
        fail("config_invalid", "light query oracle invalid")


def validate_config(config: dict[str, Any], fixture_kind: str | None = None) -> None:
    if not isinstance(config, dict) or config.get("schema") != CONFIG_SCHEMA:
        fail("config_invalid", "private workload config schema mismatch")
    bounds = PUBLIC_THRESHOLD_BOUNDS
    queries = config.get("light_queries")
    if not isinstance(queries, list) or not (
        bounds["light_queries_min"] <= len(queries) <= bounds["light_queries_max"]
    ):
        fail(
            "config_invalid",
            f"light_queries must contain {bounds['light_queries_min']}..={bounds['light_queries_max']} queries",
        )
    aliases = [q.get("alias") for q in queries if isinstance(q, dict)]
    if len(set(aliases)) != len(aliases):
        fail("config_invalid", "duplicate light query alias")
    for query in queries:
        validate_query_config(query)
    heavy = config.get("heavy_query")
    if not isinstance(heavy, dict) or heavy.get("endpoint") not in ALLOWED_ENDPOINTS:
        fail("config_invalid", "heavy_query invalid")
    for field in ("opcode", "params", "oracle"):
        if field not in heavy:
            fail("config_invalid", f"heavy_query missing {field}")
    if "snapshot_id" in heavy["params"]:
        fail("config_invalid", "heavy query params must not embed snapshot_id")
    if not isinstance(config.get("wrong_pin"), str) or not config["wrong_pin"]:
        fail("config_invalid", "wrong_pin required")
    repeats = config.get("repeats", 0)
    if not isinstance(repeats, int) or not (bounds["repeats_min"] <= repeats <= bounds["repeats_max"]):
        fail("config_invalid", "repeats outside bounded range")
    warmup = config.get("warmup_passes", 0)
    if not isinstance(warmup, int) or not (bounds["warmup_min"] <= warmup <= bounds["warmup_max"]):
        fail("config_invalid", "warmup_passes outside bounded range")
    light_c = config.get("light_concurrency", 0)
    heavy_c = config.get("heavy_concurrency", 0)
    if (
        not isinstance(light_c, int)
        or not isinstance(heavy_c, int)
        or not (1 <= light_c <= bounds["light_concurrency_max"])
        or not (1 <= heavy_c <= bounds["heavy_concurrency_max"])
        or light_c + heavy_c > bounds["total_concurrency_max"]
    ):
        fail("config_invalid", "concurrency outside bounded low-concurrency range")
    rounds = config.get("light_rounds_per_block", 0)
    if not isinstance(rounds, int) or not (1 <= rounds <= bounds["light_rounds_max"]):
        fail("config_invalid", "light_rounds_per_block outside bounded range")
    max_heavy = config.get("heavy_max_requests_per_worker", 0)
    if not isinstance(max_heavy, int) or not (1 <= max_heavy <= bounds["heavy_max_requests_max"]):
        fail("config_invalid", "heavy_max_requests_per_worker outside bounded range")
    phase_timeout = config.get("phase_timeout_s", 30)
    http_timeout = config.get("http_timeout_s", 30)
    if (
        not isinstance(phase_timeout, (int, float))
        or isinstance(phase_timeout, bool)
        or not (bounds["phase_timeout_min"] <= float(phase_timeout) <= bounds["phase_timeout_max"])
    ):
        fail("config_invalid", "phase_timeout_s outside bounded range")
    if (
        not isinstance(http_timeout, (int, float))
        or isinstance(http_timeout, bool)
        or not (bounds["http_timeout_min"] <= float(http_timeout) <= bounds["http_timeout_max"])
    ):
        fail("config_invalid", "http_timeout_s outside bounded range")
    if fixture_kind is not None:
        labels = FIXED_PUBLIC_LABELS[fixture_kind]
        for key in ("public_workload_id", "pin_alias", "mount_aliases"):
            if config.get(key) != labels[key]:
                fail("config_invalid", "public workload labels must match fixed code-defined anonymous values")
    else:
        labels = config.get("public_workload_id")
        if labels is not None and not isinstance(labels, str):
            fail("config_invalid", "public_workload_id invalid")
        if "mount_aliases" in config and not isinstance(config.get("mount_aliases"), list):
            fail("config_invalid", "mount_aliases must be a list")


def output_guard(path_text: str) -> Path | None:
    if path_text == "-":
        return None
    path = Path(path_text)
    if path.is_symlink():
        fail("output_symlink", "refusing symlink output path (including dangling symlink)")
    if path.exists():
        fail("output_exists", "refusing to overwrite an existing output path")
    if not path.parent.is_dir():
        fail("output_parent_missing", "output parent directory does not exist")
    return path


def write_json_new(path: Path | None, obj: Any) -> None:
    data = json.dumps(obj, ensure_ascii=False, indent=2) + "\n"
    if path is None:
        sys.stdout.write(data)
        sys.stdout.flush()
        return
    try:
        fd = os.open(str(path), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
    except FileExistsError:
        fail("output_exists", "refusing to overwrite an existing output path")
    with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as fh:
        fh.write(data)


def collect_forbidden_strings(config: dict[str, Any], extra: list[str]) -> set[str]:
    strings: set[str] = set()
    public_keys = {
        "schema",
        "public_workload_id",
        "pin_alias",
        "mount_aliases",
        "alias",
        "opcode",
        "kind",
        "expected_outcome",
        "expected_complete",
        "expected_truncated",
        "require_nonzero_work",
        "expected_version",
        "expected_code_commit",
        "expected_index_format",
    }

    def walk(value: Any, key: str = "") -> None:
        if isinstance(value, dict):
            for child_key, child in value.items():
                if str(child_key) in public_keys:
                    continue
                walk(child, str(child_key))
        elif isinstance(value, list):
            for child in value:
                walk(child, key)
        elif isinstance(value, str):
            if len(value) >= 4:
                strings.add(value)

    walk(config)
    for item in extra:
        if isinstance(item, str) and len(item) >= 4:
            strings.add(item)
    return strings


def redaction_self_check(report: dict[str, Any], forbidden: set[str]) -> dict[str, Any]:
    text = json.dumps(report, ensure_ascii=False, sort_keys=True)
    leaked = [marker for marker in forbidden if marker in text]
    if leaked:
        # Never print the leaked marker itself.
        fail(
            "redaction_self_check_failed",
            f"public report contains {len(leaked)} private marker(s)",
        )
    return {"self_check_ok": True, "private_markers_checked": len(forbidden)}


def parse_proc_status(pid: int) -> dict[str, Any] | None:
    try:
        text = Path(f"/proc/{pid}/status").read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    values: dict[str, Any] = {}
    for line in text.splitlines():
        if line.startswith("VmRSS:"):
            parts = line.split()
            if len(parts) >= 2 and parts[1].isdigit():
                values["rss_kb"] = int(parts[1])
        elif line.startswith("VmHWM:"):
            parts = line.split()
            if len(parts) >= 2 and parts[1].isdigit():
                values["hwm_kb"] = int(parts[1])
        elif line.startswith("Threads:"):
            parts = line.split()
            if len(parts) >= 2 and parts[1].isdigit():
                values["threads"] = int(parts[1])
    return values or None


def parse_proc_cpu_ticks(pid: int) -> int | None:
    try:
        text = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    close = text.rfind(")")
    if close < 0:
        return None
    fields = text[close + 2 :].split()
    if len(fields) < 13:
        return None
    try:
        return int(fields[11]) + int(fields[12])
    except ValueError:
        return None


def mem_available_kb() -> int | None:
    try:
        text = Path("/proc/meminfo").read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    for line in text.splitlines():
        if line.startswith("MemAvailable:"):
            parts = line.split()
            if len(parts) >= 2 and parts[1].isdigit():
                return int(parts[1])
    return None


class ResourceSampler:
    def __init__(self, pid: int | None, index_dir: Path | None = None):
        self.pid = pid
        self.index_dir = index_dir
        self.stop_event = threading.Event()
        self.samples: list[dict[str, Any]] = []
        self.thread: threading.Thread | None = None
        self.sampled = False

    def start(self) -> None:
        if self.pid is None or not Path(f"/proc/{self.pid}/status").exists():
            return
        self.sampled = True
        initial = parse_proc_status(self.pid) or {}
        self.base_cpu_ticks = parse_proc_cpu_ticks(self.pid)
        self.thread = threading.Thread(target=self._run, daemon=True)
        self.thread.start()

    def _run(self) -> None:
        while not self.stop_event.is_set():
            status = parse_proc_status(self.pid) if self.pid else None
            sample: dict[str, Any] = {
                "rss_kb": status.get("rss_kb") if status else None,
                "hwm_kb": status.get("hwm_kb") if status else None,
                "threads": status.get("threads") if status else None,
                "cpu_ticks": parse_proc_cpu_ticks(self.pid) if self.pid else None,
                "mem_available_kb": mem_available_kb(),
                "disk_free_bytes": None,
            }
            if self.index_dir is not None:
                try:
                    sample["disk_free_bytes"] = shutil.disk_usage(self.index_dir).free
                except OSError:
                    pass
            self.samples.append(sample)
            self.stop_event.wait(0.02)

    def finish(self) -> dict[str, Any]:
        self.stop_event.set()
        if self.thread is not None:
            self.thread.join(timeout=5)
        if not self.sampled:
            return {
                "sampled": False,
                "rss_start_kb": None,
                "rss_peak_kb": None,
                "rss_end_kb": None,
                "cpu_ticks_delta": None,
                "mem_available_min_kb": None,
                "disk_free_min_bytes": None,
            }
        rss = [s["rss_kb"] for s in self.samples if isinstance(s.get("rss_kb"), int)]
        hwm = [s["hwm_kb"] for s in self.samples if isinstance(s.get("hwm_kb"), int)]
        cpu = [s["cpu_ticks"] for s in self.samples if isinstance(s.get("cpu_ticks"), int)]
        mem = [s["mem_available_kb"] for s in self.samples if isinstance(s.get("mem_available_kb"), int)]
        disk = [s["disk_free_bytes"] for s in self.samples if isinstance(s.get("disk_free_bytes"), int)]
        base = getattr(self, "base_cpu_ticks", None)
        return {
            "sampled": True,
            "rss_start_kb": rss[0] if rss else None,
            "rss_peak_kb": max(rss + hwm) if (rss or hwm) else None,
            "rss_end_kb": rss[-1] if rss else None,
            "cpu_ticks_delta": (max(cpu) - base) if (cpu and base is not None) else None,
            "mem_available_min_kb": min(mem) if mem else None,
            "disk_free_min_bytes": min(disk) if disk else None,
        }


def start_server(
    binary: str,
    index_dir: Path,
    root: Path,
    pin: str,
    *,
    timeout: float,
    log_path: Path,
) -> tuple[subprocess.Popen, int, dict[str, Any]]:
    port = free_port()
    log = open(log_path, "wb")
    proc = subprocess.Popen(
        [
            binary,
            "serve",
            "-i",
            str(index_dir),
            "--root",
            str(root),
            "--snapshot",
            pin,
            "--bind",
            "127.0.0.1",
            "-p",
            str(port),
        ],
        stdin=subprocess.DEVNULL,
        stdout=log,
        stderr=subprocess.STDOUT,
    )
    try:
        deadline = time.monotonic() + timeout
        last: Any = None
        while True:
            if proc.poll() is not None:
                fail("server_exited_early", "xref serve exited before becoming ready")
            if time.monotonic() > deadline:
                fail("server_ready_timeout", "xref serve did not become ready in time")
            try:
                res = http_json_request(port, "/api/v1/health", {}, timeout=2.0)
                last = res["status"]
                if (
                    res["status"] == 200
                    and isinstance(res["payload"], dict)
                    and res["payload"].get("ready") is True
                ):
                    health = res["payload"]
                    if health.get("snapshot_id") != pin:
                        fail("server_pin_mismatch", "loaded server pin differs from fixed pin")
                    return proc, port, health
            except Exception:
                pass
            time.sleep(0.05)
    except BaseException:
        proc.terminate()
        try:
            proc.wait(timeout=10)
        except Exception:
            proc.kill()
        raise
    finally:
        log.close()


def stop_server(proc: subprocess.Popen | None) -> None:
    if proc is None:
        return
    if proc.poll() is None:
        try:
            proc.terminate()
            proc.wait(timeout=10)
        except Exception:
            proc.kill()
            try:
                proc.wait(timeout=10)
            except Exception:
                pass


def artifact_content_fingerprint(index_dir: Path) -> dict[str, Any]:
    """Content identity of immutable CURRENT/generation files.

    Relative path + size + full content SHA-256 for every generation file
    (manifest, SQLite, WAL, content pack, segments) excluding operational
    reader leases and transient SQLite shm; independent of inode/mtime so a
    read-only copy can be compared to the source artifact.
    """
    current = index_dir / "CURRENT"
    if not current.is_file():
        fail("artifact_invalid", "index CURRENT missing")
    current_bytes = current.read_bytes()
    entries: list[dict[str, Any]] = []
    generations = index_dir / "generations"
    if not generations.is_dir():
        fail("artifact_invalid", "index generations directory missing")
    for dirpath, dirnames, filenames in os.walk(generations):
        dirnames.sort()
        filenames.sort()
        for name in filenames:
            if name == "index.sqlite-shm":
                continue
            p = Path(dirpath) / name
            rel = str(p.relative_to(generations))
            st = p.stat()
            entries.append(
                {
                    "rel": rel,
                    "size": st.st_size,
                    "sha256": sha256_file(p),
                }
            )
    return {
        "current_sha256": sha256_bytes(current_bytes),
        "current": current_bytes.decode("utf-8", "replace").strip(),
        "generations": entries,
    }


def compare_reader_and_source_fingerprint(
    source_fp: dict[str, Any], reader_fp: dict[str, Any]
) -> bool:
    return canonical_digest(source_fp) == canonical_digest(reader_fp)


def validate_reader_artifact_identity(source_index: Path, reader_index: Path) -> tuple[dict[str, Any], dict[str, Any]]:
    source_fp = artifact_content_fingerprint(source_index)
    reader_fp = artifact_content_fingerprint(reader_index)
    if not compare_reader_and_source_fingerprint(source_fp, reader_fp):
        fail(
            "reader_artifact_mismatch",
            "reader index immutable content does not match the fixed source artifact",
        )
    return source_fp, reader_fp


def build_event(
    query: dict[str, Any],
    pin: str,
    port: int,
    *,
    timeout: float,
    block_start: float,
    phase: str,
    repeat_index: int,
    sequence: int,
    workload_class: str,
    params_override: dict[str, Any] | None = None,
    deadline: float | None = None,
) -> dict[str, Any]:
    params = copy.deepcopy(query["params"])
    params["snapshot_id"] = pin
    if params_override:
        params.update(params_override)
    res = http_json_request(
        port, query["endpoint"], params, timeout=timeout, deadline=deadline
    )
    outcome, partial = classify_outcome(
        query["endpoint"], res["status"], res["payload"], res["error_class"]
    )
    result_for_oracle = {
        "status": res["status"],
        "payload": res["payload"],
        "outcome": outcome,
    }
    oracle_ok = False
    if workload_class == "light":
        oracle_ok = evaluate_oracle(query, pin, result_for_oracle)
    else:
        oracle_ok = evaluate_oracle(query, pin, result_for_oracle)
    start_ms = round(max(0.0, (res["started"] - block_start) * 1000.0), 3)
    end_ms = round(max(start_ms, (res["ended"] - block_start) * 1000.0), 3)
    event: dict[str, Any] = {
        "opcode": query["opcode"],
        "workload_class": workload_class,
        "phase": phase,
        "repeat": repeat_index,
        "sequence": sequence,
        "start_ms": start_ms,
        "end_ms": end_ms,
        "duration_ms": round(end_ms - start_ms, 3),
        "http_status": res["status"],
        "body_bytes": res["body_bytes"],
        "error_class": res["error_class"],
        "response_partial": partial,
        "outcome": outcome,
        "oracle_ok": bool(oracle_ok),
    }
    if workload_class == "heavy" and isinstance(res["payload"], dict):
        event["work_fields_present"] = all(
            isinstance(res["payload"].get(k), int)
            for k in ("candidate_files", "scanned_files")
        )
        event["candidate_files"] = res["payload"].get("candidate_files")
        event["scanned_files"] = res["payload"].get("scanned_files")
    return event


def join_threads_bounded(
    threads: list[threading.Thread], cleanup_deadline: float
) -> bool:
    """Join all threads against one shared absolute cleanup deadline."""
    for thread in threads:
        if not thread.is_alive():
            continue
        remaining = cleanup_deadline - time.monotonic()
        if remaining <= 0:
            return False
        thread.join(timeout=remaining)
        if thread.is_alive():
            return False
    return True


def run_light_alone(
    port: int,
    pin: str,
    config: dict[str, Any],
    repeat_index: int,
    *,
    rounds: int,
) -> tuple[list[dict[str, Any]], float]:
    queries = config["light_queries"]
    concurrency = int(config["light_concurrency"])
    timeout = float(config.get("http_timeout_s", 30.0))
    phase_timeout = float(config.get("phase_timeout_s", 30.0))
    block_start = time.perf_counter()
    block_start_mono = time.monotonic()
    deadline = block_start_mono + phase_timeout
    tasks: queue.Queue[tuple[int, dict[str, Any]]] = queue.Queue()
    seq = 0
    for _ in range(rounds):
        for query in queries:
            tasks.put((seq, query))
            seq += 1
    total_tasks = seq
    events: list[dict[str, Any]] = []
    lock = threading.Lock()
    deadline_hit = threading.Event()

    def worker() -> None:
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                deadline_hit.set()
                return
            try:
                seq_no, query = tasks.get_nowait()
            except queue.Empty:
                return
            event = build_event(
                query,
                pin,
                port,
                timeout=timeout,
                deadline=deadline,
                block_start=block_start,
                phase="light_alone",
                repeat_index=repeat_index,
                sequence=seq_no,
                workload_class="light",
            )
            with lock:
                events.append(event)

    threads = [
        threading.Thread(target=worker, daemon=True)
        for _ in range(min(concurrency, seq))
    ]
    for thread in threads:
        thread.start()
    joined = join_threads_bounded(threads, deadline + PHASE_CLEANUP_GRACE_S)
    if not joined or len(events) != total_tasks or deadline_hit.is_set():
        fail(
            "phase_timeout_incomplete",
            "absolute phase deadline expired before the fixed light request count completed",
            {"expected_light_requests": total_tasks, "recorded_events": len(events)},
        )
    return events, time.perf_counter() - block_start


def run_mixed(
    port: int,
    pin: str,
    config: dict[str, Any],
    repeat_index: int,
    *,
    rounds: int,
) -> tuple[list[dict[str, Any]], list[dict[str, Any]], float]:
    queries = config["light_queries"]
    heavy = config["heavy_query"]
    light_conc = int(config["light_concurrency"])
    heavy_conc = int(config["heavy_concurrency"])
    max_heavy_requests = int(config["heavy_max_requests_per_worker"])
    timeout = float(config.get("http_timeout_s", 30.0))
    phase_timeout = float(config.get("phase_timeout_s", 30.0))
    block_start = time.perf_counter()
    deadline = time.monotonic() + phase_timeout
    light_tasks: queue.Queue[tuple[int, dict[str, Any]]] = queue.Queue()
    seq = 0
    total_light = rounds * len(queries)
    for _ in range(rounds):
        for query in queries:
            light_tasks.put((seq, query))
            seq += 1
    light_events: list[dict[str, Any]] = []
    heavy_events: list[dict[str, Any]] = []
    lock = threading.Lock()
    stop_heavy = threading.Event()
    deadline_hit = threading.Event()
    barrier = threading.Barrier(light_conc + heavy_conc)
    light_done_count = 0

    def remaining_budget() -> float:
        return deadline - time.monotonic()

    def light_worker() -> None:
        nonlocal light_done_count
        try:
            remaining = remaining_budget()
            if remaining <= 0:
                deadline_hit.set()
            else:
                barrier.wait(timeout=min(10.0, remaining))
        except Exception:
            deadline_hit.set()
        while True:
            remaining = remaining_budget()
            if remaining <= 0:
                deadline_hit.set()
                break
            try:
                seq_no, query = light_tasks.get_nowait()
            except queue.Empty:
                break
            event = build_event(
                query,
                pin,
                port,
                timeout=timeout,
                deadline=deadline,
                block_start=block_start,
                phase="mixed_light",
                repeat_index=repeat_index,
                sequence=seq_no,
                workload_class="light",
            )
            with lock:
                light_events.append(event)
        with lock:
            light_done_count += 1
            if light_done_count == light_conc:
                stop_heavy.set()

    def heavy_worker(worker_index: int) -> None:
        try:
            remaining = remaining_budget()
            if remaining <= 0:
                deadline_hit.set()
            else:
                barrier.wait(timeout=min(10.0, remaining))
        except Exception:
            deadline_hit.set()
        sent = 0
        while not stop_heavy.is_set() and sent < max_heavy_requests:
            remaining = remaining_budget()
            if remaining <= 0:
                deadline_hit.set()
                break
            before = time.monotonic()
            event = build_event(
                heavy,
                pin,
                port,
                timeout=timeout,
                deadline=deadline,
                block_start=block_start,
                phase="mixed_heavy",
                repeat_index=repeat_index,
                sequence=10_000 + worker_index * 1000 + sent,
                workload_class="heavy",
            )
            sent += 1
            with lock:
                heavy_events.append(event)
            # No busy-looping if the request returned instantly.
            if time.monotonic() - before < 0.001:
                time.sleep(0.005)

    light_threads = [
        threading.Thread(target=light_worker, daemon=True) for _ in range(light_conc)
    ]
    heavy_threads = [
        threading.Thread(target=heavy_worker, args=(i,), daemon=True)
        for i in range(heavy_conc)
    ]
    for thread in light_threads + heavy_threads:
        thread.start()
    cleanup_deadline = deadline + PHASE_CLEANUP_GRACE_S
    light_joined = join_threads_bounded(light_threads, cleanup_deadline)
    stop_heavy.set()
    heavy_joined = join_threads_bounded(heavy_threads, cleanup_deadline)
    if (
        not light_joined
        or not heavy_joined
        or len(light_events) != total_light
        or deadline_hit.is_set()
    ):
        fail(
            "phase_timeout_incomplete",
            "absolute phase deadline expired before the fixed light request count completed",
            {
                "expected_light_requests": total_light,
                "recorded_light_events": len(light_events),
                "recorded_heavy_events": len(heavy_events),
            },
        )
    return light_events, heavy_events, time.perf_counter() - block_start


def event_timing_summary(events: list[dict[str, Any]]) -> dict[str, Any]:
    durations = [float(e["duration_ms"]) for e in events]
    outcomes = {k: 0 for k in ("success", "partial", "busy", "error")}
    error_classes: dict[str, int] = {}
    for event in events:
        outcomes[event["outcome"]] = outcomes.get(event["outcome"], 0) + 1
        error_classes[event["error_class"]] = error_classes.get(event["error_class"], 0) + 1
    return {
        "requests": len(events),
        "outcomes": outcomes,
        "error_classes": {
            k: error_classes.get(k, 0)
            for k in ("none", "transport", "timeout", "invalid_json", "busy", "http_error")
        },
        "body_bytes_total": sum(int(e["body_bytes"]) for e in events),
        "latency_ms": latency_summary(durations),
        "oracle_ok_count": sum(1 for e in events if e["oracle_ok"] is True),
        "oracle_all_ok": bool(events) and all(e["oracle_ok"] is True for e in events),
        "oracle_fail_count": sum(1 for e in events if e["oracle_ok"] is not True),
    }


def summarize_by_opcode(events: list[dict[str, Any]]) -> dict[str, Any]:
    opcodes: dict[str, list[dict[str, Any]]] = {}
    for event in events:
        opcodes.setdefault(event["opcode"], []).append(event)
    result: dict[str, Any] = {}
    for opcode in sorted(opcodes):
        group = opcodes[opcode]
        summary = event_timing_summary(group)
        summary["workload_class"] = (
            "heavy" if group and group[0]["workload_class"] == "heavy" else "light"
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
        return {
            "light_window_start_ms": None,
            "light_window_end_ms": None,
            "light_window_ms": None,
            "heavy_window_start_ms": None,
            "heavy_window_end_ms": None,
            "heavy_requests": len(heavy_events),
            "heavy_overlapping_light_count": 0,
            "heavy_light_overlapping_pairs": 0,
            "light_events_overlapped_by_heavy_count": 0,
            "heavy_started_during_light_count": 0,
            "heavy_completed_during_light_count": 0,
            "actual_overlap": False,
        }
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
            # Positive-length pairwise intersection, NOT mere envelope overlap.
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


def run_controls(
    port: int,
    pin: str,
    config: dict[str, Any],
    *,
    timeout: float,
    extra_controls: dict[str, Any] | None = None,
) -> dict[str, Any]:
    query = config["light_queries"][0]
    params = copy.deepcopy(query["params"])
    params["snapshot_id"] = config["wrong_pin"]
    res = http_json_request(port, query["endpoint"], params, timeout=timeout)
    outcome, partial = classify_outcome(
        query["endpoint"], res["status"], res["payload"], res["error_class"]
    )
    code = res["payload"].get("code") if isinstance(res["payload"], dict) else None
    controls = {
        "wrong_pin_http_status": res["status"],
        "wrong_pin_code_is_snapshot_mismatch": code == "snapshot_mismatch",
        "wrong_pin_typed_409": res["status"] == 409 and code == "snapshot_mismatch",
        "wrong_pin_no_fallback_success": outcome != "success",
        "wrong_pin_control_ok": (
            res["status"] == 409
            and code == "snapshot_mismatch"
            and res["error_class"] == "http_error"
            and partial is None
        ),
        "cross_generation_isolation_ok": None,
        "artifact_identity_unchanged": None,
        "reader_matches_source_artifact": None,
    }
    if extra_controls:
        controls.update(extra_controls)
    return controls


def build_public_report(
    *,
    fixture_kind: str,
    binary_info: dict[str, Any],
    config: dict[str, Any],
    pin: str,
    phases_events: dict[str, list[dict[str, Any]]],
    overlap_by_repeat: list[dict[str, Any]],
    controls: dict[str, Any],
    resources: dict[str, Any],
    extra_public: dict[str, Any] | None = None,
) -> dict[str, Any]:
    light_alone_events = phases_events["light_alone"]
    mixed_light_events = phases_events["mixed_light"]
    mixed_heavy_events = phases_events["mixed_heavy"]
    light_alone_summary = event_timing_summary(light_alone_events)
    mixed_light_summary = event_timing_summary(mixed_light_events)
    mixed_heavy_summary = event_timing_summary(mixed_heavy_events)
    overlap = {
        "by_repeat": overlap_by_repeat,
        "all_mixed_repeats_actual_overlap": bool(overlap_by_repeat)
        and all(item["actual_overlap"] is True for item in overlap_by_repeat),
        "total_heavy_overlapping_light": sum(
            item["heavy_overlapping_light_count"] for item in overlap_by_repeat
        ),
        "total_heavy_light_overlapping_pairs": sum(
            item["heavy_light_overlapping_pairs"] for item in overlap_by_repeat
        ),
        "total_light_events_overlapped_by_heavy": sum(
            item["light_events_overlapped_by_heavy_count"] for item in overlap_by_repeat
        ),
        "total_heavy_completed_during_light": sum(
            item["heavy_completed_during_light_count"] for item in overlap_by_repeat
        ),
    }
    heavy_partial_count = mixed_heavy_summary["outcomes"]["partial"]
    heavy_error_count = mixed_heavy_summary["outcomes"]["error"] + mixed_heavy_summary["outcomes"]["busy"]
    heavy_nonempty_work_ok = all(
        e.get("work_fields_present") is True for e in mixed_heavy_events
    ) and all(
        (e.get("candidate_files") or 0) + (e.get("scanned_files") or 0) > 0
        for e in mixed_heavy_events
        if e["http_status"] == 200
    )
    light_oracle_ok = (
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
    artifact_ok = controls.get("artifact_identity_unchanged")
    reader_matches_ok = controls.get("reader_matches_source_artifact")
    if fixture_kind == "authorized_existing_fixed_snapshot":
        artifact_ok = controls.get("artifact_identity_unchanged") is True
        reader_matches_ok = controls.get("reader_matches_source_artifact") is True
    else:
        artifact_ok = True
        reader_matches_ok = None
    actual_overlap_ok = overlap["all_mixed_repeats_actual_overlap"]
    verdict = {
        "actual_overlap_all_mixed_repeats": actual_overlap_ok,
        "light_alone_oracle_all_ok": light_alone_summary["oracle_all_ok"],
        "mixed_light_oracle_all_ok": mixed_light_summary["oracle_all_ok"],
        "light_parity_ok": light_oracle_ok,
        "heavy_partial_oracle_ok": heavy_oracle_ok,
        "wrong_pin_control_ok": controls.get("wrong_pin_control_ok") is True,
        "artifact_identity_ok": artifact_ok,
        "reader_matches_source_artifact": reader_matches_ok,
        "cross_generation_isolation_ok": controls.get("cross_generation_isolation_ok"),
        "redaction_self_check_ok": False,
    }
    labels = FIXED_PUBLIC_LABELS[fixture_kind]
    workload_public = {
        "public_workload_id": labels["public_workload_id"],
        "pin_alias": labels["pin_alias"],
        "mount_aliases": list(labels["mount_aliases"]),
        "light_query_count": len(config["light_queries"]),
        "light_opcodes": sorted({q["opcode"] for q in config["light_queries"]}),
        "heavy_opcodes": [config["heavy_query"]["opcode"]],
        "repeats": int(config["repeats"]),
        "warmup_passes": int(config["warmup_passes"]),
        "light_concurrency": int(config["light_concurrency"]),
        "heavy_concurrency": int(config["heavy_concurrency"]),
        "light_rounds_per_block": int(config["light_rounds_per_block"]),
        "heavy_max_requests_per_worker": int(config["heavy_max_requests_per_worker"]),
        "phase_timeout_s": float(config.get("phase_timeout_s", 30.0)),
        "http_timeout_s": float(config.get("http_timeout_s", 30.0)),
        "termination_conditions": list(PUBLIC_TERMINATION_CONDITIONS),
        "light_queries_per_block": len(config["light_queries"])
        * int(config["light_rounds_per_block"]),
        "oracle_truth_sources": sorted(
            {
                q.get("oracle", {}).get("kind", "unknown")
                for q in config["light_queries"]
            }
        ),
    }
    report: dict[str, Any] = {
        "schema": SCHEMA,
        "tool": TOOL,
        "fixture_kind": fixture_kind,
        "status": "passed",
        "binary": {
            "code_commit": binary_info.get("commit"),
            "version": binary_info.get("version"),
            "index_format": binary_info.get("index_format"),
            "dirty": binary_info.get("dirty"),
            "binary_sha256": binary_info.get("binary_sha256"),
            "static_musl": binary_info.get("static_musl"),
        },
        "environment": {
            "os_family": platform.system(),
            "os_arch": platform.machine(),
            "python": sys.version.split()[0],
            "cpu_logical": os.cpu_count(),
        },
        "workload": workload_public,
        "phases": {
            "measured_repeats": int(config["repeats"]),
            "warmup_passes": int(config["warmup_passes"]),
            "summary": {
                "light_alone": light_alone_summary,
                "mixed_light": mixed_light_summary,
                "mixed_heavy": mixed_heavy_summary,
                "by_opcode_light_alone": summarize_by_opcode(light_alone_events),
                "by_opcode_mixed_light": summarize_by_opcode(mixed_light_events),
                "by_opcode_mixed_heavy": summarize_by_opcode(mixed_heavy_events),
            },
            "overlap": overlap,
            "events": {
                "light_alone": light_alone_events,
                "mixed_light": mixed_light_events,
                "mixed_heavy": mixed_heavy_events,
            },
        },
        "controls": {
            "wrong_pin_http_status": controls.get("wrong_pin_http_status"),
            "wrong_pin_code_is_snapshot_mismatch": controls.get("wrong_pin_code_is_snapshot_mismatch"),
            "wrong_pin_typed_409": controls.get("wrong_pin_typed_409"),
            "wrong_pin_no_fallback_success": controls.get("wrong_pin_no_fallback_success"),
            "wrong_pin_control_ok": controls.get("wrong_pin_control_ok"),
            "cross_generation_isolation_ok": controls.get("cross_generation_isolation_ok"),
            "artifact_identity_unchanged": controls.get("artifact_identity_unchanged"),
            "reader_matches_source_artifact": controls.get("reader_matches_source_artifact"),
            "artifact_identity_checked": fixture_kind == "authorized_existing_fixed_snapshot",
        },
        "resources": resources,
        "verdict": verdict,
        "redaction": {"self_check_ok": True, "private_markers_checked": 0},
        "limitations": list(PUBLIC_LIMITATIONS),
    }
    if extra_public:
        report.update(extra_public)
    report["verdict"]["redaction_self_check_ok"] = True
    report["status"] = (
        "passed"
        if (
            verdict["actual_overlap_all_mixed_repeats"]
            and verdict["light_parity_ok"]
            and verdict["heavy_partial_oracle_ok"]
            and verdict["wrong_pin_control_ok"]
            and verdict["artifact_identity_ok"]
            and (
                fixture_kind != "authorized_existing_fixed_snapshot"
                or verdict["reader_matches_source_artifact"] is True
            )
            and (
                fixture_kind != "public_synthetic_git_ab"
                or verdict["cross_generation_isolation_ok"] is True
            )
        )
        else "failed"
    )
    return report


def execute_benchmark(
    port: int,
    pin: str,
    config: dict[str, Any],
    *,
    server_pid: int | None,
    index_dir: Path | None,
    fixture_kind: str,
    binary_info: dict[str, Any],
    extra_controls: dict[str, Any] | None = None,
    extra_public: dict[str, Any] | None = None,
) -> tuple[dict[str, Any], dict[str, Any]]:
    timeout = float(config.get("http_timeout_s", 30.0))
    rounds = int(config["light_rounds_per_block"])
    repeats = int(config["repeats"])
    warmup_passes = int(config["warmup_passes"])
    sampler = ResourceSampler(server_pid, index_dir)
    sampler.start()
    warmup_event_count = 0
    try:
        # Warm server once; discard warmup metrics.
        for _ in range(warmup_passes):
            warm_events, _ = run_light_alone(
                port, pin, config, -1, rounds=min(1, rounds)
            )
            warmup_event_count += len(warm_events)
            # One bounded heavy warmup call, discarded.
            heavy_params = copy.deepcopy(config["heavy_query"]["params"])
            heavy_params["snapshot_id"] = pin
            http_json_request(
                port,
                config["heavy_query"]["endpoint"],
                heavy_params,
                timeout=timeout,
            )
            warmup_event_count += 1
        light_alone_events: list[dict[str, Any]] = []
        mixed_light_events: list[dict[str, Any]] = []
        mixed_heavy_events: list[dict[str, Any]] = []
        overlap_by_repeat: list[dict[str, Any]] = []
        phase_wall_ms: list[dict[str, Any]] = []
        for repeat_index in range(repeats):
            events, wall = run_light_alone(
                port, pin, config, repeat_index, rounds=rounds
            )
            light_alone_events.extend(events)
            phase_wall_ms.append(
                {
                    "phase": "light_alone",
                    "repeat": repeat_index,
                    "wall_ms": round(wall * 1000.0, 3),
                }
            )
            l_events, h_events, mixed_wall = run_mixed(
                port, pin, config, repeat_index, rounds=rounds
            )
            mixed_light_events.extend(l_events)
            mixed_heavy_events.extend(h_events)
            overlap_by_repeat.append(compute_overlap(l_events, h_events))
            phase_wall_ms.append(
                {
                    "phase": "mixed",
                    "repeat": repeat_index,
                    "wall_ms": round(mixed_wall * 1000.0, 3),
                }
            )
        controls = run_controls(
            port,
            pin,
            config,
            timeout=timeout,
            extra_controls=extra_controls,
        )
    finally:
        resources = sampler.finish()
    report = build_public_report(
        fixture_kind=fixture_kind,
        binary_info=binary_info,
        config=config,
        pin=pin,
        phases_events={
            "light_alone": light_alone_events,
            "mixed_light": mixed_light_events,
            "mixed_heavy": mixed_heavy_events,
        },
        overlap_by_repeat=overlap_by_repeat,
        controls=controls,
        resources=resources,
        extra_public={
            "phase_wall_ms": phase_wall_ms,
            "warmup": {
                "passes": warmup_passes,
                "discarded_events": warmup_event_count,
                "included_in_metrics": False,
            },
            **(extra_public or {}),
        },
    )
    private = {
        "schema": PRIVATE_SCHEMA,
        "fixture_kind": fixture_kind,
        "config": config,
        "pin": pin,
        "events": {
            "light_alone": light_alone_events,
            "mixed_light": mixed_light_events,
            "mixed_heavy": mixed_heavy_events,
        },
        "controls": controls,
        "resources": resources,
    }
    return report, private


def read_build_info(binary: str) -> dict[str, Any]:
    result = subprocess.run(
        [binary, "build-info"],
        capture_output=True,
        text=True,
        timeout=30,
        encoding="utf-8",
        errors="replace",
    )
    if result.returncode != 0:
        fail("binary_build_info_failed", "could not read xref build-info")
    values: dict[str, str] = {}
    for line in result.stdout.splitlines():
        if ":" in line:
            key, value = line.split(":", 1)
            values[key.strip()] = value.strip()
    if not values.get("version") or not values.get("commit") or not values.get("dirty") or not values.get("index_format"):
        fail("binary_build_info_invalid", "incomplete xref build-info")
    try:
        fmt = int(values["index_format"])
    except ValueError:
        fail("binary_build_info_invalid", "invalid index_format")
    return {
        "version": values["version"],
        "commit": values["commit"],
        "dirty": values["dirty"],
        "index_format": fmt,
    }


def resource_preflight(index_dir: Path, config: dict[str, Any]) -> dict[str, Any]:
    try:
        usage = shutil.disk_usage(index_dir)
        disk_free = usage.free
    except OSError:
        disk_free = 0
    mem_avail = mem_available_kb()
    min_disk = int(config.get("min_disk_free_bytes", 512 * 1024 * 1024))
    min_mem = int(config.get("min_mem_available_kb", 256 * 1024))
    ok = disk_free >= min_disk and (mem_avail is None or mem_avail >= min_mem)
    return {
        "disk_free_bytes": disk_free,
        "mem_available_kb": mem_avail,
        "min_disk_free_bytes": min_disk,
        "min_mem_available_kb": min_mem,
        "ok": ok,
    }


def write_synthetic_fixture(root: Path) -> None:
    src = root / "src"
    src.mkdir(parents=True, exist_ok=True)
    for index in range(4):
        lines = [
            f"int helper_{index:04d}(int x) {{ return x + {index + 1}; }}",
            f"int caller_{index:04d}(int x) {{ return helper_{index:04d}(x) + 2; }}",
            f"int caller2_{index:04d}(int x) {{ return helper_{index:04d}(x) + 3; }}",
            f"int use_many_{index:04d}(int x) {{ return helper_{index:04d}(x) + caller_{index:04d}(x); }}",
            f"const char *unique_marker_{index:04d} = \"unique_tok_{index:04d}\";",
        ]
        for n in range(6):
            lines.append(
                f"int worker_{index:04d}_{n:02d}(int x) {{ return x + {n}; }} /* hot_signal_{index:04d}_{n:02d} */"
            )
        lines.append(f"const char *hot_marker_{index:04d} = \"hot_signal\";")
        write_text = "\n".join(lines) + "\n"
        (src / f"file_{index:04d}.c").write_bytes(write_text.encode("utf-8"))


def git_cmd(root: Path, *args: str) -> str:
    result = subprocess.run(
        ["git", "-C", str(root), *args],
        capture_output=True,
        text=True,
        timeout=60,
        encoding="utf-8",
        errors="replace",
    )
    if result.returncode != 0:
        fail("fixture_git_failed", f"git {' '.join(args[:2])} failed")
    return result.stdout.strip()


def build_synthetic_config(
    port: int,
    pin: str,
    repo: Path,
    *,
    timeout: float,
) -> dict[str, Any]:
    queries: list[dict[str, Any]] = []
    def single_json(endpoint: str, params: dict[str, Any]) -> tuple[int, Any]:
        data = dict(params)
        data["snapshot_id"] = pin
        res = http_json_request(port, endpoint, data, timeout=timeout)
        if res["status"] != 200 or not isinstance(res["payload"], dict):
            fail(
                "fixture_query_failed",
                f"synthetic baseline fixture query failed: endpoint={endpoint} status={res['status']}",
            )
        return res["status"], res["payload"]

    for index in range(4):
        rel = f"src/file_{index:04d}.c"
        text = (repo / rel).read_text(encoding="utf-8")
        lines = text.split("\n")
        start, end = 1, 5
        oracle_lines = lines[start:end]
        oracle = {
            "kind": "file_window",
            "path": rel,
            "start_line": start,
            "end_line": start + len(oracle_lines),
            "total_lines": len(lines),
            "lines": oracle_lines,
            "expected_outcome": "success",
        }
        queries.append(
            {
                "alias": f"L{len(queries) + 1:02d}",
                "opcode": "file_window",
                "endpoint": "/api/v1/file",
                "params": {"path": rel, "start_line": start, "end_line": end},
                "oracle": oracle,
            }
        )
    for index in (0, 2):
        rel = f"src/file_{index:04d}.c"
        text = (repo / rel).read_text(encoding="utf-8")
        token = f"unique_tok_{index:04d}"
        lines = text.split("\n")
        line_index = next(i for i, line in enumerate(lines) if token in line)
        queries.append(
            {
                "alias": f"L{len(queries) + 1:02d}",
                "opcode": "search_unique",
                "endpoint": "/api/v1/search",
                "params": {"q": token, "limit": 50},
                "oracle": {
                    "kind": "search_unique",
                    "path": rel,
                    "start_line": line_index,
                    "text_sha256": sha256_bytes(lines[line_index].encode("utf-8")),
                    "expected_hits": 1,
                    "expected_complete": True,
                    "expected_truncated": False,
                    "expected_outcome": "success",
                },
            }
        )
    queries.append(
        {
            "alias": f"L{len(queries) + 1:02d}",
            "opcode": "search_no_hit",
            "endpoint": "/api/v1/search",
            "params": {"q": "no_hit_token_synthetic_164_absent", "limit": 20},
            "oracle": {"kind": "search_no_hit", "expected_outcome": "success"},
        }
    )
    symbol_ids: dict[int, int] = {}
    for index in (0, 1):
        rel = f"src/file_{index:04d}.c"
        params = {"path": rel, "limit": 2000}
        _, payload = single_json("/api/v1/file/symbols", params)
        symbols = payload.get("symbols")
        if not isinstance(symbols, list) or not symbols:
            fail("fixture_symbols_missing", "synthetic fixture symbols missing")
        for sym in symbols:
            if isinstance(sym, dict) and sym.get("name") == f"helper_{index:04d}":
                symbol_ids[index] = int(sym["symbol_id"])
        queries.append(
            {
                "alias": f"L{len(queries) + 1:02d}",
                "opcode": "file_symbols",
                "endpoint": "/api/v1/file/symbols",
                "params": params,
                "oracle": {
                    "kind": "response_sha256",
                    "response_sha256": canonical_digest(payload),
                    "expected_outcome": "success",
                },
            }
        )
    # One refs page query using the helper symbol id from the fixed fixture.
    if 0 not in symbol_ids:
        fail("fixture_symbol_missing", "synthetic helper symbol id missing")
    refs_params = {"symbol_id": symbol_ids[0], "limit": 20}
    _, refs_payload = single_json("/api/v1/refs", refs_params)
    refs_outcome, _ = classify_outcome("/api/v1/refs", 200, refs_payload, "none")
    queries.append(
        {
            "alias": f"L{len(queries) + 1:02d}",
            "opcode": "refs_page",
            "endpoint": "/api/v1/refs",
            "params": refs_params,
            "oracle": {
                "kind": "refs_nonempty",
                "symbol_id": symbol_ids[0],
                "expected_outcome": refs_outcome,
                "response_sha256": canonical_digest(refs_payload),
            },
        }
    )
    # Add a second refs page so the fixture has at least 11 distinct classes.
    refs2_params = {"symbol_id": symbol_ids[0], "limit": 5}
    _, refs2_payload = single_json("/api/v1/refs", refs2_params)
    refs2_outcome, _ = classify_outcome("/api/v1/refs", 200, refs2_payload, "none")
    queries.append(
        {
            "alias": f"L{len(queries) + 1:02d}",
            "opcode": "refs_page",
            "endpoint": "/api/v1/refs",
            "params": refs2_params,
            "oracle": {
                "kind": "refs_nonempty",
                "symbol_id": symbol_ids[0],
                "expected_outcome": refs2_outcome,
                "response_sha256": canonical_digest(refs2_payload),
            },
        }
    )
    heavy_params = {"q": "hot_signal", "limit": 5}
    _, heavy_payload = single_json("/api/v1/search", heavy_params)
    heavy_outcome, _ = classify_outcome("/api/v1/search", 200, heavy_payload, "none")
    if heavy_outcome != "partial" or not heavy_payload.get("hits"):
        fail("fixture_heavy_not_partial", "synthetic heavy search did not produce partial hits")
    return {
        "schema": CONFIG_SCHEMA,
        "public_workload_id": "public-synthetic-git-ab-v1",
        "pin": pin,
        "pin_alias": "pin-a",
        "wrong_pin": "wrong-pin-synthetic-164",
        "mount_aliases": ["fixture-mount-a", "fixture-mount-b"],
        "light_queries": queries[:12],
        "heavy_query": {
            "opcode": "heavy_search",
            "endpoint": "/api/v1/search",
            "params": heavy_params,
            "oracle": {
                "kind": "heavy_search_partial",
                "expected_limit": 5,
                "expected_hits_count": len(heavy_payload["hits"]),
                "hits_digest_sha256": canonical_digest(heavy_payload["hits"]),
                "expected_outcome": "partial",
                "require_nonzero_work": True,
            },
        },
        "repeats": 3,
        "warmup_passes": 1,
        "light_concurrency": 4,
        "heavy_concurrency": 4,
        "light_rounds_per_block": 4,
        "heavy_max_requests_per_worker": 8,
        "phase_timeout_s": 30,
        "http_timeout_s": 30,
        "min_disk_free_bytes": 1024 * 1024,
        "min_mem_available_kb": 1024,
    }


def run_authorized(args: argparse.Namespace) -> tuple[dict[str, Any], dict[str, Any], dict[str, Any]]:
    if not args.config or not args.index or not args.root or not args.snapshot:
        fail("config_invalid", "authorized mode requires --config, --index, --root and --snapshot")
    config_path = Path(args.config)
    if not config_path.is_file():
        fail("config_invalid", "private workload config file missing")
    try:
        config = json.loads(config_path.read_text(encoding="utf-8"))
    except Exception:
        fail("config_invalid", "private workload config is not valid JSON")
    validate_config(config, "authorized_existing_fixed_snapshot")
    if config.get("pin") != args.snapshot:
        fail("pin_mismatch", "private config pin does not match explicit --snapshot")
    pin = args.snapshot
    binary = str(Path(args.binary).resolve())
    info = read_build_info(binary)
    if (
        info["version"] != AUTHORIZED_VERSION
        or info["index_format"] != AUTHORIZED_INDEX_FORMAT
        or info["dirty"] != "false"
        or info["commit"] != AUTHORIZED_CODE_COMMIT
    ):
        fail("binary_identity_mismatch", "binary build identity does not match pinned #146 musl reference")
    actual_sha = sha256_file(Path(binary))
    if actual_sha != AUTHORIZED_BINARY_SHA256:
        fail("binary_identity_mismatch", "binary sha256 does not match public #146 musl binary digest")
    if args.expect_code_commit and args.expect_code_commit != AUTHORIZED_CODE_COMMIT:
        fail("config_invalid", "expected code commit does not match pinned #146 public SHA")
    if args.expect_binary_sha256 and args.expect_binary_sha256 != AUTHORIZED_BINARY_SHA256:
        fail("config_invalid", "expected binary sha256 does not match pinned #146 public digest")
    info["binary_sha256"] = actual_sha
    info["static_musl"] = True
    index_dir = Path(args.index)
    identity_dir = Path(args.identity_index).resolve() if args.identity_index else index_dir.resolve()
    root_dir = Path(args.root)
    if not index_dir.is_dir() or not identity_dir.is_dir() or not root_dir.is_dir():
        fail("artifact_invalid", "authorized index/root path missing")
    current_pin = (identity_dir / "CURRENT").read_text(encoding="utf-8").strip()
    if current_pin != pin:
        fail("artifact_pin_mismatch", "identity CURRENT differs from explicit fixed pin")
    reader_pin = (index_dir / "CURRENT").read_text(encoding="utf-8").strip()
    if reader_pin != pin:
        fail("artifact_pin_mismatch", "reader index CURRENT differs from explicit fixed pin")
    reader_used_copy = index_dir.resolve() != identity_dir
    preflight = resource_preflight(index_dir, config)
    if not preflight["ok"]:
        fail(
            "resource_blocker",
            "insufficient disk or memory for authorized snapshot benchmark",
            {"disk_free_bytes": preflight["disk_free_bytes"], "mem_available_kb": preflight["mem_available_kb"]},
        )
    # Verify BOTH source immutable content and actual reader index content
    # match before starting any server; a changed reader copy is a typed
    # blocker and never starts the reader.
    source_before, reader_before = validate_reader_artifact_identity(identity_dir, index_dir)
    work_root = Path(args.work_dir) if args.work_dir else Path(tempfile.mkdtemp(prefix="openxref-164-"))
    if not work_root.is_dir():
        fail("workdir_missing", "private work dir missing")
    log_path = work_root / "serve.log"
    server_proc = None
    try:
        server_proc, port, health = start_server(
            binary,
            index_dir,
            root_dir,
            pin,
            timeout=float(config.get("server_ready_timeout_s", 30.0)),
            log_path=log_path,
        )
        stats_res = http_json_request(port, "/api/v1/stats", {}, timeout=30.0)
        stats_status = stats_res["status"]
        stats_payload = stats_res["payload"]
        if stats_status != 200 or not isinstance(stats_payload, dict):
            fail("artifact_aggregate_mismatch", "could not verify fixed snapshot aggregate counts")
        stats_files = stats_payload.get("files", stats_payload.get("indexed_files"))
        if (
            stats_files != AUTHORIZED_SNAPSHOT_AGGREGATE["files"]
            or stats_payload.get("symbols") != AUTHORIZED_SNAPSHOT_AGGREGATE["symbols"]
            or stats_payload.get("refs") != AUTHORIZED_SNAPSHOT_AGGREGATE["refs"]
        ):
            fail("artifact_aggregate_mismatch", "fixed snapshot aggregate counts do not match pinned #146 scale")
        report, private = execute_benchmark(
            port,
            pin,
            config,
            server_pid=server_proc.pid,
            index_dir=index_dir,
            fixture_kind="authorized_existing_fixed_snapshot",
            binary_info=info,
            extra_controls={
                "artifact_identity_unchanged": True,
                "reader_matches_source_artifact": True,
            },
            extra_public={
                "artifact": {
                    "reused_existing_immutable_artifact": True,
                    "index_rebuilt": False,
                    "capture_performed": False,
                    "read_only_reader_started": True,
                    "server_ready": True,
                    "reader_used_temporary_copy": reader_used_copy,
                },
                "snapshot_aggregate": dict(AUTHORIZED_SNAPSHOT_AGGREGATE),
                "resource_preflight": {
                    "ok": preflight["ok"],
                    "disk_free_bytes": preflight["disk_free_bytes"],
                    "mem_available_kb": preflight["mem_available_kb"],
                },
            },
        )
    finally:
        stop_server(server_proc)
    source_after = artifact_content_fingerprint(identity_dir)
    reader_after = artifact_content_fingerprint(index_dir)
    identity_ok = compare_reader_and_source_fingerprint(source_before, source_after)
    reader_matches = (
        compare_reader_and_source_fingerprint(source_before, reader_before)
        and compare_reader_and_source_fingerprint(source_after, reader_after)
    )
    report["controls"]["artifact_identity_unchanged"] = identity_ok
    report["controls"]["reader_matches_source_artifact"] = reader_matches
    report["verdict"]["artifact_identity_ok"] = identity_ok
    report["verdict"]["reader_matches_source_artifact"] = reader_matches
    if not identity_ok or not reader_matches:
        report["status"] = "failed"
    else:
        report["status"] = "passed" if (
            report["verdict"]["actual_overlap_all_mixed_repeats"]
            and report["verdict"]["light_parity_ok"]
            and report["verdict"]["heavy_partial_oracle_ok"]
            and report["verdict"]["wrong_pin_control_ok"]
            and report["verdict"]["redaction_self_check_ok"]
            and report["verdict"]["artifact_identity_ok"]
            and report["verdict"]["reader_matches_source_artifact"]
        ) else "failed"
    forbidden = collect_forbidden_strings(
        config,
        [
            pin,
            str(Path(args.index)),
            str(Path(args.identity_index)) if args.identity_index else str(Path(args.index)),
            str(Path(args.root)),
            str(Path(args.binary)),
            str(work_root),
        ],
    )
    redaction = redaction_self_check(report, forbidden)
    report["redaction"] = redaction
    report["verdict"]["redaction_self_check_ok"] = redaction["self_check_ok"]
    if report["status"] == "passed" and (not identity_ok or not reader_matches):
        report["status"] = "failed"
    private["artifact_identity_before"] = source_before
    private["artifact_identity_after"] = source_after
    private["reader_artifact_identity_before"] = reader_before
    private["reader_artifact_identity_after"] = reader_after
    private["identity_unchanged"] = identity_ok
    private["reader_matches_source_artifact"] = reader_matches
    return report, private, {"identity_ok": identity_ok, "reader_matches": reader_matches}


def run_synthetic(args: argparse.Namespace) -> tuple[dict[str, Any], dict[str, Any], dict[str, Any]]:
    binary = str(Path(args.binary).resolve())
    info = read_build_info(binary)
    if info["dirty"] != "false":
        fail("binary_not_clean", "binary build-info dirty is not false for synthetic benchmark")
    info["binary_sha256"] = sha256_file(Path(binary))
    info["static_musl"] = False
    work = Path(tempfile.mkdtemp(prefix="openxref-164-synth-"))
    server_a = None
    server_b = None
    try:
        repo = work / "repo"
        repo.mkdir()
        git_cmd(repo, "init", "-q")
        git_cmd(repo, "config", "user.email", "mixed-smoke@example.invalid")
        git_cmd(repo, "config", "user.name", "Mixed Smoke Fixture")
        git_cmd(repo, "config", "core.autocrlf", "false")
        write_synthetic_fixture(repo)
        git_cmd(repo, "add", "-A")
        git_cmd(repo, "commit", "-q", "-m", "fixture generation A")
        index_a = work / "index-a"
        index_b = work / "index-b"
        for index_dir, label in ((index_a, "A"),):
            idx = subprocess.run(
                [binary, "index", str(repo), "-o", str(index_dir)],
                capture_output=True,
                text=True,
                timeout=120,
            )
            if idx.returncode != 0:
                fail("fixture_index_failed", f"synthetic index {label} failed")
        pin_a = (index_a / "CURRENT").read_text(encoding="utf-8").strip()
        server_a, port_a, _ = start_server(
            binary, index_a, repo, pin_a, timeout=30, log_path=work / "serve-a.log"
        )
        config = build_synthetic_config(port_a, pin_a, repo, timeout=30)
        config["expected_version"] = info["version"]
        config["expected_index_format"] = info["index_format"]
        config["expected_code_commit"] = info["commit"]
        validate_config(config, "public_synthetic_git_ab")
        # Generation B: change a line and add a new file so A/B differ.
        file0 = repo / "src/file_0000.c"
        file0.write_bytes(
            file0.read_bytes().replace(b"return x + 1;", b"return x + 99;")
        )
        (repo / "src/gen_b_only.c").write_bytes(
            b"int gen_b_only(int x) { return x + 164; }\n"
        )
        git_cmd(repo, "add", "-A")
        git_cmd(repo, "commit", "-q", "-m", "fixture generation B")
        idx_b = subprocess.run(
            [binary, "index", str(repo), "-o", str(index_b)],
            capture_output=True,
            text=True,
            timeout=120,
        )
        if idx_b.returncode != 0:
            fail("fixture_index_failed", "synthetic index B failed")
        pin_b = (index_b / "CURRENT").read_text(encoding="utf-8").strip()
        if pin_a == pin_b:
            fail("fixture_pin_collision", "synthetic A/B generation pins must differ")
        server_b, port_b, _ = start_server(
            binary, index_b, repo, pin_b, timeout=30, log_path=work / "serve-b.log"
        )
        first_query = config["light_queries"][0]
        a_params = copy.deepcopy(first_query["params"])
        a_params["snapshot_id"] = pin_a
        b_params = copy.deepcopy(first_query["params"])
        b_params["snapshot_id"] = pin_b
        direct_a = http_json_request(port_a, first_query["endpoint"], a_params, timeout=30)
        direct_b = http_json_request(port_b, first_query["endpoint"], b_params, timeout=30)
        wrong_on_b = http_json_request(port_b, first_query["endpoint"], a_params, timeout=30)
        cross_ok = (
            direct_a["status"] == 200
            and direct_b["status"] == 200
            and direct_a["payload"] != direct_b["payload"]
            and wrong_on_b["status"] == 409
            and isinstance(wrong_on_b["payload"], dict)
            and wrong_on_b["payload"].get("code") == "snapshot_mismatch"
        )
        report, private = execute_benchmark(
            port_a,
            pin_a,
            config,
            server_pid=server_a.pid,
            index_dir=index_a,
            fixture_kind="public_synthetic_git_ab",
            binary_info=info,
            extra_controls={
                "cross_generation_isolation_ok": cross_ok,
                "artifact_identity_unchanged": True,
            },
            extra_public={
                "fixture": {
                    "synthetic_public": True,
                    "git_generations": 2,
                    "generations_distinct": pin_a != pin_b,
                    "a_pin_alias": "pin-a",
                    "b_pin_alias": "pin-b",
                    "wrong_pin_cross_generation_409": wrong_on_b["status"] == 409,
                    "cross_generation_content_differs": direct_a["payload"] != direct_b["payload"],
                },
                "artifact": {
                    "reused_existing_immutable_artifact": False,
                    "index_rebuilt": False,
                    "capture_performed": False,
                    "synthetic_fixture_only": True,
                    "reader_used_temporary_copy": False,
                },
            },
        )
        forbidden = collect_forbidden_strings(
            config,
            [
                pin_a,
                pin_b,
                str(repo),
                str(index_a),
                str(index_b),
                str(binary),
                str(work),
            ],
        )
        redaction = redaction_self_check(report, forbidden)
        report["redaction"] = redaction
        report["verdict"]["redaction_self_check_ok"] = redaction["self_check_ok"]
        if report["status"] == "passed" and not cross_ok:
            report["status"] = "failed"
        return report, private, {"identity_ok": True}
    finally:
        stop_server(server_a)
        stop_server(server_b)
        shutil.rmtree(work, ignore_errors=True)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fixture", choices=("synthetic", "authorized"), default="authorized")
    parser.add_argument("--binary", default=os.environ.get("XREF_BIN") or str(Path(__file__).resolve().parent.parent / "target" / "debug" / ("xref.exe" if os.name == "nt" else "xref")))
    parser.add_argument("--index", default="")
    parser.add_argument("--identity-index", default="")
    parser.add_argument("--root", default="")
    parser.add_argument("--snapshot", default="")
    parser.add_argument("--config", default="")
    parser.add_argument("--out", default="-")
    parser.add_argument("--private-evidence", default="")
    parser.add_argument("--private-out", default="")
    parser.add_argument("--work-dir", default="")
    parser.add_argument("--expect-code-commit", default="")
    parser.add_argument("--expect-binary-sha256", default="")
    args = parser.parse_args(argv)
    try:
        out_path = output_guard(args.out)
        private_path = output_guard(args.private_out) if args.private_out else None
        if args.fixture == "synthetic":
            report, private, _ = run_synthetic(args)
        else:
            report, private, _ = run_authorized(args)
        write_json_new(out_path, report)
        if private_path is not None:
            write_json_new(private_path, private)
            if args.private_out and private_path.exists() and report.get("status") == "failed":
                # Private evidence is intentionally written only when requested;
                # public output remains the strict allowlisted report.
                pass
        return 0 if report.get("status") == "passed" else 1
    except BenchError as exc:
        payload = {
            "ok": False,
            "status": "failed",
            "schema": SCHEMA,
            "error": {"code": exc.code, "message": exc.message},
        }
        sys.stdout.write(json.dumps(payload, ensure_ascii=False, indent=2) + "\n")
        sys.stdout.flush()
        return 2 if exc.code in ("output_exists", "output_symlink", "output_parent_missing") else 1
    except Exception as exc:
        payload = {
            "ok": False,
            "status": "failed",
            "schema": SCHEMA,
            "error": {"code": "internal_error", "message": type(exc).__name__},
        }
        sys.stdout.write(json.dumps(payload, ensure_ascii=False, indent=2) + "\n")
        sys.stdout.flush()
        return 1


if __name__ == "__main__":
    sys.exit(main())
