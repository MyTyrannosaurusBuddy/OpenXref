#!/usr/bin/env python3
"""Reproducible local OpenXref MCP read workflow benchmark (#76).

Generates a small deterministic C fixture, builds a real index, starts a real
`xref serve` loopback backend and a real `xref mcp` stdio child process, then
runs one real newline-delimited JSON-RPC client through:

    openxref_file -> openxref_xref -> openxref_refs (follow next_cursor to end)

Correctness is checked against independent fixture-generator expectations
(exact paths, byte/UTF-16 ranges, order, no duplicates, non-hit control), not
merely against HTTP. Every MCP response is also compared field-for-field with
the same pinned direct HTTP endpoint. Output is a single JSON document.

This measures a local synthetic workflow only. It does not call an LLM, use a
public repository or service, modify MCP/HTTP features, or claim a production
SLO or cold-cache result.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import platform
import queue
import shutil
import socket
import statistics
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

SCHEMA = "openxref-mcp-workflow-benchmark-v1"
GENERATOR_VERSION = 1
FIXTURE_ID = "mcp-workflow-fixture-v1"
TARGET_SYMBOL = "bench_target"
TARGET_DEF_PATH = "src/bench_target.c"
TARGET_HEADER = "include/target_api.h"
NO_HIT_PATH = "src/no_hit.c"
NO_HIT_SYMBOL = "unrelated_control"
DEFINITION_LINE = 2
DEFINITION_CHARACTER = 4
CALLER_SPECS = (
    ("src/callers/caller_01.c", 3),
    ("src/callers/caller_02.c", 2),
    ("src/callers/caller_03.c", 3),
    ("src/callers/caller_04.c", 1),
    ("src/callers/caller_05.c", 2),
)
DEFAULT_PAGE_LIMIT = 3
DEFAULT_REPEATS = 5
DEFAULT_MAX_PAGES = 20
DEFAULT_TIMEOUT = 30.0
FILE_END_LINE = 10
WRONG_PIN = "gen-wrong-pin-negative-control"


class WorkflowError(Exception):
    """Typed failure; never converted into a successful report."""

    def __init__(self, code: str, message: str, details: Any = None):
        super().__init__(message)
        self.code = code
        self.message = message
        self.details = details

    def to_dict(self) -> dict[str, Any]:
        error: dict[str, Any] = {"code": self.code, "message": self.message}
        if self.details is not None:
            error["details"] = self.details
        return error


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _as_text(value: Any) -> str:
    """Convert subprocess/error payloads to JSON-safe text."""
    if value is None:
        return ""
    if isinstance(value, (bytes, bytearray, memoryview)):
        return bytes(value).decode("utf-8", errors="replace")
    return str(value)


def utf16_units(text: str) -> int:
    return len(text.encode("utf-16-le")) // 2


def line_start_offsets(data: bytes) -> list[int]:
    offsets = [0]
    for line in data.splitlines(keepends=True):
        offsets.append(offsets[-1] + len(line))
    return offsets


def build_fixture_files() -> dict[str, bytes]:
    """Deterministic LF-only fixture content."""
    files: dict[str, bytes] = {}
    files[TARGET_HEADER] = (
        "int bench_target(int value);\n"
    ).encode("utf-8")
    files[TARGET_DEF_PATH] = (
        '#include "../include/target_api.h"\n'
        "\n"
        "int bench_target(int value) {\n"
        "    return value + 1;\n"
        "}\n"
    ).encode("utf-8")
    files[NO_HIT_PATH] = (
        '#include "../include/target_api.h"\n'
        "\n"
        "int unrelated_control(int value) {\n"
        "    return value * 2;\n"
        "}\n"
    ).encode("utf-8")
    for rel, count in CALLER_SPECS:
        lines = [
            '#include "../../include/target_api.h"',
            "",
            f"int caller_{rel.rsplit('_', 1)[-1][:-2]}(int value) {{",
            "    int sum = 0;",
        ]
        for n in range(count):
            lines.append(f"    sum += bench_target(value + {n});")
        lines.extend(["    return sum;", "}", ""])
        files[rel] = "\n".join(lines).encode("utf-8")
    return files


def locate_symbol(
    rel: str,
    data: bytes,
    line: int,
    character: int,
    symbol: str,
) -> dict[str, Any]:
    lines = data.split(b"\n")
    if line >= len(lines):
        raise WorkflowError("fixture_error", f"line {line} out of range in {rel}")
    text = lines[line].decode("utf-8")
    prefix = text.encode("utf-16-le")[: character * 2].decode("utf-16-le")
    if not text.startswith(prefix + symbol):
        raise WorkflowError(
            "fixture_error",
            f"{rel}:{line}:{character} does not contain {symbol!r} at UTF-16 column: {text!r}",
        )
    offsets = line_start_offsets(data)
    start_byte = offsets[line] + len(prefix.encode("utf-8"))
    end_byte = start_byte + len(symbol.encode("utf-8"))
    return {
        "path": rel,
        "start_line": line,
        "start_character": character,
        "end_line": line,
        "end_character": character + utf16_units(symbol),
        "start_byte": start_byte,
        "end_byte": end_byte,
    }


def expected_refs_for(rel: str, data: bytes) -> list[dict[str, Any]]:
    lines = data.split(b"\n")
    offsets = line_start_offsets(data)
    refs: list[dict[str, Any]] = []
    needle = TARGET_SYMBOL.encode("utf-8")
    for line_no, raw_line in enumerate(lines):
        if needle not in raw_line:
            continue
        text = raw_line.decode("utf-8")
        search_from = 0
        while True:
            char_idx = text.find(TARGET_SYMBOL, search_from)
            if char_idx < 0:
                break
            # Fixture callers contain the symbol only as an identifier call.
            start_byte = offsets[line_no] + len(text[:char_idx].encode("utf-8"))
            refs.append(
                {
                    "path": rel,
                    "start_byte": start_byte,
                    "end_byte": start_byte + len(needle),
                    "start_line": line_no,
                    "start_character": utf16_units(text[:char_idx]),
                    "end_line": line_no,
                    "end_character": utf16_units(text[:char_idx]) + utf16_units(TARGET_SYMBOL),
                }
            )
            search_from = char_idx + len(TARGET_SYMBOL)
    return refs


def generate_fixture(root: Path) -> dict[str, Any]:
    """Write the fixed fixture and derive exact expectations from its source."""
    files = build_fixture_files()
    root.mkdir(parents=True, exist_ok=True)
    digest = hashlib.sha256()
    total_bytes = 0
    for rel in sorted(files):
        data = files[rel]
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        total_bytes += len(data)
        digest.update(rel.encode("utf-8"))
        digest.update(b"\0")
        digest.update(sha256_bytes(data).encode("ascii"))

    definition = locate_symbol(
        TARGET_DEF_PATH, files[TARGET_DEF_PATH], DEFINITION_LINE, DEFINITION_CHARACTER, TARGET_SYMBOL
    )
    definition["end_byte"] = definition["start_byte"] + len(TARGET_SYMBOL.encode("utf-8"))
    no_hit_definition = locate_symbol(
        NO_HIT_PATH, files[NO_HIT_PATH], DEFINITION_LINE, DEFINITION_CHARACTER, NO_HIT_SYMBOL
    )
    no_hit_definition["end_byte"] = no_hit_definition["start_byte"] + len(NO_HIT_SYMBOL.encode("utf-8"))

    expected_refs: list[dict[str, Any]] = []
    for rel in sorted(files):
        if rel.startswith("src/callers/"):
            expected_refs.extend(expected_refs_for(rel, files[rel]))
    # Explicit independent total/order oracle: path bytes ascending, then
    # (start_byte, end_byte) ascending. The fixture paths are ASCII.
    expected_refs.sort(key=lambda item: (item["path"].encode("utf-8"), item["start_byte"], item["end_byte"]))
    keys = [(item["path"], item["start_byte"], item["end_byte"]) for item in expected_refs]
    if len(keys) != len(set(keys)):
        raise WorkflowError("fixture_error", "generator produced duplicate expected references")

    def lines_of(rel: str) -> list[str]:
        return files[rel].decode("utf-8").split("\n")

    return {
        "fixture_id": FIXTURE_ID,
        "generator_version": GENERATOR_VERSION,
        "files": sorted(files),
        "file_count": len(files),
        "bytes": total_bytes,
        "digest_sha256": digest.hexdigest(),
        "line_endings": "LF",
        "target_symbol": TARGET_SYMBOL,
        "definition": definition,
        "file_window": {
            "path": TARGET_DEF_PATH,
            "start_line": 0,
            "end_line": FILE_END_LINE,
            "total_lines": len(lines_of(TARGET_DEF_PATH)),
            "lines": lines_of(TARGET_DEF_PATH),
        },
        "expected_refs": expected_refs,
        "expected_ref_count": len(expected_refs),
        "expected_distinct_paths": sorted({item["path"] for item in expected_refs}),
        "non_hit": {
            "path": NO_HIT_PATH,
            "symbol": NO_HIT_SYMBOL,
            "definition": no_hit_definition,
            "total_lines": len(lines_of(NO_HIT_PATH)),
            "lines": lines_of(NO_HIT_PATH),
        },
    }


def validate_refs_sequence(
    expected_refs: list[dict[str, Any]], actual_refs: list[dict[str, Any]]
) -> None:
    """Independent refs oracle validator; raises on any mismatch/duplicate."""
    if not isinstance(actual_refs, list):
        raise WorkflowError("validation_failed", "references is not a list")
    if len(actual_refs) != len(expected_refs):
        raise WorkflowError(
            "validation_failed",
            f"reference count mismatch: expected {len(expected_refs)}, got {len(actual_refs)}",
        )
    seen: set[tuple[str, int, int]] = set()
    fields = (
        "path",
        "start_byte",
        "end_byte",
        "start_line",
        "start_character",
        "end_line",
        "end_character",
    )
    for index, (expected, actual) in enumerate(zip(expected_refs, actual_refs)):
        if not isinstance(actual, dict):
            raise WorkflowError("validation_failed", f"reference {index} is not an object")
        for field in fields:
            if actual.get(field) != expected[field]:
                raise WorkflowError(
                    "validation_failed",
                    f"reference {index} field {field} mismatch: expected {expected[field]!r}, got {actual.get(field)!r}",
                )
        key = (actual["path"], actual["start_byte"], actual["end_byte"])
        if key in seen:
            raise WorkflowError("validation_failed", f"duplicate reference at index {index}: {key}")
        seen.add(key)


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def terminate_process(proc: subprocess.Popen) -> None:
    if proc.poll() is not None:
        return
    proc.terminate()
    try:
        proc.wait(timeout=3)
    except subprocess.TimeoutExpired:
        proc.kill()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            pass


def run_checked(
    command: list[str], timeout: float, cwd: Path | None = None
) -> tuple[subprocess.CompletedProcess, float]:
    start = time.perf_counter()
    try:
        result = subprocess.run(
            command,
            cwd=str(cwd) if cwd else None,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
            check=False,
        )
    except subprocess.TimeoutExpired as exc:
        raise WorkflowError(
            "timeout",
            f"command timed out after {timeout}s: {' '.join(command)}",
            {
                "stdout": _as_text(exc.stdout)[-2000:],
                "stderr": _as_text(exc.stderr)[-2000:],
            },
        ) from exc
    except OSError as exc:
        raise WorkflowError("command_failed", f"cannot start {' '.join(command)}: {exc}") from exc
    elapsed_ms = (time.perf_counter() - start) * 1000.0
    return result, elapsed_ms


def binary_metadata(binary: Path) -> dict[str, Any]:
    if not binary.is_file():
        raise WorkflowError("binary_not_found", f"xref binary not found: {binary}")
    build_info_result, build_info_ms = run_checked([str(binary), "build-info"], DEFAULT_TIMEOUT)
    if build_info_result.returncode != 0:
        raise WorkflowError(
            "binary_failed",
            f"xref build-info failed with exit {build_info_result.returncode}",
            {"stderr": _as_text(build_info_result.stderr)[-2000:]},
        )
    build_info: dict[str, str] = {}
    for line in _as_text(build_info_result.stdout).splitlines():
        if ":" in line:
            key, value = line.split(":", 1)
            build_info[key.strip()] = value.strip()
    metadata: dict[str, Any] = {
        "path": str(binary),
        "sha256": sha256_bytes(binary.read_bytes()),
        "size_bytes": binary.stat().st_size,
        "build_info": build_info,
        "build_info_ms": round(build_info_ms, 3),
        "git_head": None,
        "git_dirty": None,
    }
    try:
        head, _ = run_checked(["git", "rev-parse", "HEAD"], 10.0, cwd=Path(__file__).resolve().parent.parent)
        if head.returncode == 0:
            metadata["git_head"] = _as_text(head.stdout).strip()
    except WorkflowError:
        pass
    return metadata


def http_get_json(url: str, timeout: float) -> tuple[int, Any]:
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    request = urllib.request.Request(url, headers={"Accept": "application/json"})
    try:
        with opener.open(request, timeout=timeout) as response:
            status = int(response.status)
            raw = response.read()
    except urllib.error.HTTPError as exc:
        status = int(exc.code)
        raw = exc.read()
    except (TimeoutError, socket.timeout) as exc:
        raise WorkflowError("timeout", f"HTTP GET timed out after {timeout}s: {url}") from exc
    except urllib.error.URLError as exc:
        if isinstance(exc.reason, (TimeoutError, socket.timeout)):
            raise WorkflowError("timeout", f"HTTP GET timed out after {timeout}s: {url}") from exc
        raise WorkflowError("http_failed", f"HTTP GET failed for {url}: {exc}") from exc
    try:
        body = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise WorkflowError("http_failed", f"invalid JSON from {url}: {exc}") from exc
    return status, body


class Server:
    def __init__(
        self,
        binary: Path,
        index: Path,
        root: Path,
        timeout: float,
        log_dir: Path,
        label: str,
    ):
        self.port = free_port()
        self.url = f"http://127.0.0.1:{self.port}"
        self.label = label
        self.stdout_path = log_dir / f"{label}.stdout.log"
        self.stderr_path = log_dir / f"{label}.stderr.log"
        self._stdout = open(self.stdout_path, "wb")
        self._stderr = open(self.stderr_path, "wb")
        self.startup_ms: float | None = None
        self.health: dict[str, Any] | None = None
        self.proc: subprocess.Popen | None = None
        # Single monotonic clock for spawn deadline, loop comparisons, HTTP
        # remaining budget, sleep budget and successful readiness timestamp.
        start = time.monotonic()
        deadline = start + timeout
        last_error = ""
        try:
            try:
                self.proc = subprocess.Popen(
                    [
                        str(binary),
                        "serve",
                        "-i",
                        str(index),
                        "-r",
                        str(root),
                        "-p",
                        str(self.port),
                        "--bind",
                        "127.0.0.1",
                    ],
                    stdin=subprocess.DEVNULL,
                    stdout=self._stdout,
                    stderr=self._stderr,
                )
            except OSError as exc:
                raise WorkflowError("command_failed", f"cannot start xref serve: {exc}") from exc

            while True:
                now = time.monotonic()
                if now >= deadline:
                    logs = self.logs()
                    raise WorkflowError(
                        "timeout",
                        f"xref serve did not become ready within {timeout}s on {self.url}",
                        {"last_error": last_error, "logs": logs},
                    )
                if self.proc.poll() is not None:
                    logs = self.logs()
                    raise WorkflowError(
                        "server_failed",
                        f"xref serve exited before healthy with {self.proc.returncode}",
                        logs,
                    )
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    continue
                try:
                    status, body = http_get_json(
                        f"{self.url}/api/v1/health", min(2.0, remaining)
                    )
                except WorkflowError as exc:
                    last_error = exc.message
                else:
                    if not isinstance(body, dict):
                        raise WorkflowError(
                            "health_invalid",
                            f"health response must be a JSON object, got {type(body).__name__}",
                            {"status": status, "body": body},
                        )
                    if status == 200 and body.get("ready") is True:
                        ready_now = time.monotonic()
                        if ready_now >= deadline:
                            logs = self.logs()
                            raise WorkflowError(
                                "timeout",
                                f"xref serve became ready at/after deadline {timeout}s on {self.url}",
                                {
                                    "elapsed_s": ready_now - start,
                                    "timeout_s": timeout,
                                    "logs": logs,
                                },
                            )
                        self.startup_ms = (ready_now - start) * 1000.0
                        self.health = body
                        return
                    last_error = f"status={status} body={body}"
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    continue
                time.sleep(min(0.025, remaining))
        except BaseException:
            # Constructor owns the child from Popen through readiness; every
            # exception path (including invalid health JSON types) must stop
            # the child and close log handles before propagating.
            try:
                self.stop()
            except Exception:
                pass
            raise

    def logs(self) -> dict[str, str]:
        return {
            "stdout": read_text_tail(self.stdout_path),
            "stderr": read_text_tail(self.stderr_path),
        }

    def close_files(self) -> None:
        for handle in (self._stdout, self._stderr):
            try:
                handle.close()
            except OSError:
                pass

    def stop(self) -> None:
        if self.proc is not None:
            terminate_process(self.proc)
        self.close_files()


def read_text_tail(path: Path, limit: int = 4000) -> str:
    try:
        data = path.read_bytes()
    except OSError:
        return ""
    return data[-limit:].decode("utf-8", errors="replace")


class McpClient:
    def __init__(self, binary: Path, backend: str, timeout: float):
        self.timeout = timeout
        self.next_id = 0
        self.stdout_queue: queue.Queue[bytes | None] = queue.Queue()
        self.stderr_chunks: list[bytes] = []
        self.all_raw_lines: list[bytes] = []
        # Start startup timing before spawning the child so mcp_startup_ms
        # measures process spawn + reader setup + initialize round-trip.
        self.spawn_started = time.perf_counter()
        try:
            self.proc = subprocess.Popen(
                [str(binary), "mcp", "--backend", backend],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )
        except OSError as exc:
            raise WorkflowError("command_failed", f"cannot start xref mcp: {exc}") from exc
        self._stdout_thread = threading.Thread(
            target=self._pump_stdout, args=(self.proc.stdout,), daemon=True
        )
        self._stderr_thread = threading.Thread(
            target=self._pump_stderr, args=(self.proc.stderr,), daemon=True
        )
        self._stdout_thread.start()
        self._stderr_thread.start()

    def _pump_stdout(self, stream: Any) -> None:
        try:
            while True:
                line = stream.readline()
                if not line:
                    break
                self.stdout_queue.put(line)
        finally:
            self.stdout_queue.put(None)

    def _pump_stderr(self, stream: Any) -> None:
        try:
            while True:
                chunk = stream.read(4096)
                if not chunk:
                    break
                self.stderr_chunks.append(chunk)
                if sum(len(c) for c in self.stderr_chunks) > 64 * 1024:
                    del self.stderr_chunks[: max(1, len(self.stderr_chunks) // 2)]
        except OSError:
            pass

    @property
    def stderr_text(self) -> str:
        return b"".join(self.stderr_chunks).decode("utf-8", errors="replace")

    def _write_message(self, payload: dict[str, Any]) -> None:
        if self.proc.stdin is None:
            raise WorkflowError("mcp_failed", "xref mcp stdin is closed")
        raw = (json.dumps(payload, separators=(",", ":"), ensure_ascii=False) + "\n").encode(
            "utf-8"
        )
        try:
            self.proc.stdin.write(raw)
            self.proc.stdin.flush()
        except (BrokenPipeError, OSError) as exc:
            raise WorkflowError(
                "mcp_failed",
                f"cannot write to xref mcp stdin: {exc}",
                {"stderr": self.stderr_text[-2000:]},
            ) from exc

    def _read_response_line(self, timeout: float, context: str) -> tuple[bytes, float]:
        start = time.perf_counter()
        deadline = start + timeout
        while True:
            remaining = deadline - time.perf_counter()
            if remaining <= 0:
                raise WorkflowError(
                    "timeout",
                    f"timed out waiting for xref mcp response ({context}) after {timeout}s",
                    {"stderr": self.stderr_text[-2000:]},
                )
            try:
                item = self.stdout_queue.get(timeout=remaining)
            except queue.Empty:
                continue
            elapsed_ms = (time.perf_counter() - start) * 1000.0
            if item is None:
                raise WorkflowError(
                    "mcp_failed",
                    f"xref mcp stdout closed before response ({context})",
                    {"stderr": self.stderr_text[-2000:], "exit": self.proc.poll()},
                )
            self.all_raw_lines.append(item)
            return item, elapsed_ms

    def request(self, method: str, params: Any = None, context: str | None = None) -> dict[str, Any]:
        self.next_id += 1
        request_id = self.next_id
        message: dict[str, Any] = {"jsonrpc": "2.0", "id": request_id, "method": method}
        if params is not None:
            message["params"] = params
        start = time.perf_counter()
        self._write_message(message)
        raw_line, _ = self._read_response_line(
            self.timeout, context or f"{method} id={request_id}"
        )
        elapsed_ms = (time.perf_counter() - start) * 1000.0
        try:
            text = raw_line.decode("utf-8")
        except UnicodeDecodeError as exc:
            raise WorkflowError("protocol_failed", f"MCP stdout line is not UTF-8: {exc}") from exc
        try:
            parsed = json.loads(text)
        except json.JSONDecodeError as exc:
            raise WorkflowError(
                "protocol_failed", f"MCP stdout line is not JSON: {exc}: {text[:500]!r}"
            ) from exc
        if not isinstance(parsed, dict) or parsed.get("jsonrpc") != "2.0":
            raise WorkflowError("protocol_failed", f"MCP response is not JSON-RPC 2.0: {text[:500]}")
        if parsed.get("id") != request_id:
            raise WorkflowError(
                "protocol_failed",
                f"MCP response id mismatch: expected {request_id}, got {parsed.get('id')!r}",
            )
        if "result" not in parsed and "error" not in parsed:
            raise WorkflowError("protocol_failed", f"MCP response has no result/error: {text[:500]}")
        return {
            "message": parsed,
            "raw_line": raw_line,
            "protocol_reply_bytes": len(raw_line),
            "elapsed_ms": elapsed_ms,
            "context": context or method,
        }

    def notify(self, method: str, params: Any = None) -> None:
        message: dict[str, Any] = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            message["params"] = params
        self._write_message(message)

    def initialize(self, timeout: float) -> dict[str, Any]:
        response = self.request(
            "initialize",
            {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "openxref-mcp-workflow-benchmark", "version": "1.0"},
            },
            context="initialize",
        )
        startup_ms = (time.perf_counter() - self.spawn_started) * 1000.0
        if "error" in response["message"]:
            raise WorkflowError("protocol_failed", f"MCP initialize failed: {response['message']['error']}")
        self.notify("notifications/initialized", {})
        discovery_start = time.perf_counter()
        listed = self.request("tools/list", {}, context="tools/list")
        discovery_ms = (time.perf_counter() - discovery_start) * 1000.0
        if "error" in listed["message"]:
            raise WorkflowError("protocol_failed", f"MCP tools/list failed: {listed['message']['error']}")
        tools = listed["message"]["result"].get("tools", [])
        names = {tool.get("name") for tool in tools if isinstance(tool, dict)}
        expected_tools = {
            "openxref_workspace",
            "openxref_file",
            "openxref_xref",
            "openxref_refs",
            "openxref_relationships",
            "openxref_context",
            "openxref_search",
            "openxref_search_ast",
            "openxref_search_literal",
            "openxref_symbols_qualified",
            "openxref_symbols_location",
            "openxref_symbols_prefix",
            "openxref_symbols_prefix_pages",
            "openxref_file_find",
            "openxref_file_blame",
            "openxref_file_history",
            "openxref_file_diff",
            "openxref_directory_history",
            "openxref_file_history_pages",
            "openxref_directory_history_pages",
            "openxref_include",
            "openxref_file_symbols",
            "openxref_symbols_substring",
            "openxref_files_basename",
            "openxref_symbol_details",
            "openxref_relationship_neighborhood",
            "openxref_mount_file_diff",
            "openxref_mount_file_blame",
            "openxref_mount_file_history",
        }
        if names != expected_tools:
            raise WorkflowError(
                "validation_failed", f"unexpected MCP tool set: {sorted(names)}"
            )
        return {
            "startup_ms": startup_ms,
            "discovery_ms": discovery_ms,
            "protocol": response["message"]["result"].get("protocolVersion"),
            "server_info": response["message"]["result"].get("serverInfo"),
            "tools": sorted(names),
        }

    def call_tool(self, name: str, arguments: dict[str, Any], context: str) -> dict[str, Any]:
        response = self.request(
            "tools/call", {"name": name, "arguments": arguments}, context=f"tools/call {name} {context}"
        )
        if "error" in response["message"]:
            raise WorkflowError(
                "protocol_failed",
                f"MCP tools/call {name} returned JSON-RPC error: {response['message']['error']}",
            )
        result = response["message"]["result"]
        if not isinstance(result, dict):
            raise WorkflowError("protocol_failed", f"MCP {name} result is not an object")
        structured = result.get("structuredContent")
        if not isinstance(structured, dict):
            raise WorkflowError("protocol_failed", f"MCP {name} result missing structuredContent")
        content = result.get("content")
        if (
            not isinstance(content, list)
            or not content
            or content[0].get("type") != "text"
            or not isinstance(content[0].get("text"), str)
        ):
            raise WorkflowError("protocol_failed", f"MCP {name} result missing text content")
        try:
            content_payload = json.loads(content[0]["text"])
        except json.JSONDecodeError as exc:
            raise WorkflowError("protocol_failed", f"MCP {name} content text is not JSON: {exc}") from exc
        if content_payload != structured:
            raise WorkflowError(
                "protocol_failed", f"MCP {name} content text does not match structuredContent"
            )
        response_obj = structured.get("response")
        effective_data_bytes = 0
        if isinstance(response_obj, (dict, list)):
            canonical = json.dumps(
                response_obj,
                ensure_ascii=False,
                sort_keys=True,
                separators=(",", ":"),
            ).encode("utf-8")
            effective_data_bytes = len(canonical)
        return {
            "response": response,
            "message": response["message"],
            "result": result,
            "structured": structured,
            "response_obj": response_obj,
            "is_error": result.get("isError") is True,
            "protocol_reply_bytes": response["protocol_reply_bytes"],
            "effective_data_bytes": effective_data_bytes,
            "elapsed_ms": response["elapsed_ms"],
            "context": context,
        }

    def success_payload(self, name: str, context: str) -> dict[str, Any]:
        call = self.call_tool(name, context["arguments"], context["label"])
        if call["is_error"]:
            raise WorkflowError(
                "tool_error",
                f"{name} returned isError=true for {context['label']}: {call['structured']}",
            )
        return call

    def close(self, check_exit: bool = True) -> None:
        close_error: WorkflowError | None = None
        if self.proc.stdin is not None:
            try:
                self.proc.stdin.close()
            except OSError:
                pass
        try:
            exit_code = self.proc.wait(timeout=self.timeout)
        except subprocess.TimeoutExpired:
            terminate_process(self.proc)
            exit_code = self.proc.poll()
            close_error = WorkflowError(
                "timeout", f"xref mcp did not exit within {self.timeout}s after stdin close"
            )
        self._stdout_thread.join(timeout=2.0)
        self._stderr_thread.join(timeout=2.0)
        if check_exit and close_error is None and exit_code != 0:
            close_error = WorkflowError(
                "mcp_failed",
                f"xref mcp exited with code {exit_code} after stdin close",
                {"stderr": self.stderr_text[-2000:]},
            )
        for stream in (self.proc.stdout, self.proc.stderr):
            if stream is not None:
                try:
                    stream.close()
                except OSError:
                    pass
        # Any non-protocol trailing output left after all expected responses
        # indicates stdout purity was violated. We only drain when closing;
        # queue may contain the EOF sentinel.
        leftover: list[bytes] = []
        while True:
            try:
                item = self.stdout_queue.get_nowait()
            except queue.Empty:
                break
            if item is not None:
                leftover.append(item)
        if leftover and check_exit and close_error is None:
            close_error = WorkflowError(
                "protocol_failed",
                f"unexpected extra stdout lines after MCP session: {[line[:200] for line in leftover]}",
            )
        self.all_raw_lines.extend(leftover)
        if close_error is not None and check_exit:
            raise close_error

    def kill(self) -> None:
        terminate_process(self.proc)
        for stream in (self.proc.stdin, self.proc.stdout, self.proc.stderr):
            if stream is not None:
                try:
                    stream.close()
                except OSError:
                    pass


def direct_http_check(
    base_url: str,
    path: str,
    params: dict[str, Any],
    expected_status: int,
    timeout: float,
) -> tuple[Any, float]:
    query = urllib.parse.urlencode(params)
    url = f"{base_url}{path}"
    if query:
        url = f"{url}?{query}"
    start = time.perf_counter()
    status, body = http_get_json(url, timeout)
    elapsed_ms = (time.perf_counter() - start) * 1000.0
    if status != expected_status:
        raise WorkflowError(
            "validation_failed",
            f"direct HTTP {path} returned status {status}, expected {expected_status}",
            {"body": body},
        )
    return body, elapsed_ms


def validate_snapshot_identity(structured: dict[str, Any], pin: str, tool: str, endpoint: str) -> None:
    if structured.get("snapshot_id") != pin:
        raise WorkflowError(
            "validation_failed",
            f"{tool} structured snapshot_id {structured.get('snapshot_id')!r} != pin {pin!r}",
        )
    provenance = structured.get("provenance")
    if provenance != {"endpoint": endpoint, "snapshot_id": pin}:
        raise WorkflowError(
            "validation_failed", f"{tool} provenance mismatch: {provenance!r}"
        )


def validate_file_call(
    call: dict[str, Any],
    manifest: dict[str, Any],
    pin: str,
    base_url: str,
    timeout: float,
) -> tuple[dict[str, Any], float]:
    structured = call["structured"]
    validate_snapshot_identity(structured, pin, "openxref_file", "/api/v1/file")
    window = manifest["file_window"]
    requested = {
        "path": window["path"],
        "start_line": window["start_line"],
        "end_line": window["end_line"],
    }
    if structured.get("requested") != requested:
        raise WorkflowError(
            "validation_failed",
            f"openxref_file requested mismatch: {structured.get('requested')!r}",
        )
    response = call["response_obj"]
    if not isinstance(response, dict):
        raise WorkflowError("validation_failed", "openxref_file response is not an object")
    if response.get("snapshot_id") != pin:
        raise WorkflowError("validation_failed", "openxref_file response snapshot mismatch")
    if response.get("path") != window["path"]:
        raise WorkflowError("validation_failed", "openxref_file response path mismatch")
    if response.get("start_line") != window["start_line"]:
        raise WorkflowError("validation_failed", "openxref_file response start_line mismatch")
    if response.get("total_lines") != window["total_lines"]:
        raise WorkflowError(
            "validation_failed",
            f"openxref_file total_lines expected {window['total_lines']}, got {response.get('total_lines')}",
        )
    if response.get("lines") != window["lines"]:
        raise WorkflowError(
            "validation_failed",
            f"openxref_file independent content mismatch: expected {window['lines']!r}, got {response.get('lines')!r}",
        )
    if response.get("end_line") != window["total_lines"]:
        raise WorkflowError(
            "validation_failed",
            f"openxref_file end_line expected {window['total_lines']}, got {response.get('end_line')}",
        )
    limits = structured.get("limits")
    expected_limits = {
        "truncated": False,
        "complete": True,
        "returned_start_line": window["start_line"],
        "returned_end_line": response.get("end_line"),
        "total_lines": window["total_lines"],
    }
    if limits != expected_limits:
        raise WorkflowError(
            "validation_failed",
            f"openxref_file limits mismatch: expected {expected_limits!r}, got {limits!r}",
        )
    direct, http_ms = direct_http_check(base_url, "/api/v1/file", requested | {"snapshot_id": pin}, 200, timeout)
    if direct != response:
        raise WorkflowError(
            "validation_failed", "openxref_file response differs from direct pinned HTTP"
        )
    return call, http_ms


def validate_xref_call(
    call: dict[str, Any],
    manifest: dict[str, Any],
    pin: str,
    base_url: str,
    timeout: float,
) -> tuple[int, dict[str, Any], float]:
    structured = call["structured"]
    validate_snapshot_identity(structured, pin, "openxref_xref", "/api/v1/xref")
    definition = manifest["definition"]
    requested = {
        "path": definition["path"],
        "line": definition["start_line"],
        "character": definition["start_character"],
        "origin": None,
    }
    if structured.get("requested") != requested:
        raise WorkflowError(
            "validation_failed",
            f"openxref_xref requested mismatch: {structured.get('requested')!r}",
        )
    response = call["response_obj"]
    if not isinstance(response, dict):
        raise WorkflowError("validation_failed", "openxref_xref response is not an object")
    if response.get("snapshot_id") != pin:
        raise WorkflowError("validation_failed", "openxref_xref response snapshot mismatch")
    if response.get("status") != "resolved":
        raise WorkflowError(
            "validation_failed", f"openxref_xref status expected resolved, got {response.get('status')!r}"
        )
    if response.get("via_reference") is not False:
        raise WorkflowError("validation_failed", "openxref_xref expected via_reference=false")
    if response.get("candidates_truncated") is not False:
        raise WorkflowError("validation_failed", "openxref_xref unexpected candidates_truncated")
    refs_for = response.get("refs_for")
    if not isinstance(refs_for, int):
        raise WorkflowError("validation_failed", f"openxref_xref refs_for missing: {refs_for!r}")
    if response.get("primary_symbol_id") != refs_for:
        raise WorkflowError("validation_failed", "openxref_xref primary/refs_for mismatch")
    targets = response.get("targets")
    if not isinstance(targets, list) or not targets:
        raise WorkflowError("validation_failed", "openxref_xref targets empty")
    target = next((t for t in targets if t.get("symbol_id") == refs_for), None)
    if target is None:
        raise WorkflowError("validation_failed", f"openxref_xref target {refs_for} missing")
    if target.get("name") != manifest["target_symbol"]:
        raise WorkflowError(
            "validation_failed",
            f"openxref_xref target name mismatch: {target.get('name')!r}",
        )
    target_definition = target.get("definition")
    if not isinstance(target_definition, dict):
        raise WorkflowError("validation_failed", "openxref_xref target missing unique definition")
    for field in (
        "path",
        "start_line",
        "start_character",
        "end_line",
        "end_character",
        "start_byte",
        "end_byte",
    ):
        if target_definition.get(field) != definition[field]:
            raise WorkflowError(
                "validation_failed",
                f"openxref_xref definition {field} mismatch: expected {definition[field]!r}, got {target_definition.get(field)!r}",
            )
    if target_definition.get("role") != "definition":
        raise WorkflowError("validation_failed", "openxref_xref definition role mismatch")
    limits = structured.get("limits")
    expected_limits = {
        "truncated": False,
        "complete": True,
        "candidates_truncated": False,
    }
    if limits != expected_limits:
        raise WorkflowError(
            "validation_failed",
            f"openxref_xref limits mismatch: expected {expected_limits!r}, got {limits!r}",
        )
    direct, http_ms = direct_http_check(
        base_url,
        "/api/v1/xref",
        {
            "path": definition["path"],
            "line": definition["start_line"],
            "character": definition["start_character"],
            "snapshot_id": pin,
        },
        200,
        timeout,
    )
    if direct != response:
        raise WorkflowError("validation_failed", "openxref_xref response differs from direct pinned HTTP")
    return refs_for, call, http_ms


def validate_refs_page(
    call: dict[str, Any],
    manifest: dict[str, Any],
    page_index: int,
    page_count: int,
    page_refs_expected: list[dict[str, Any]],
    pin: str,
    symbol_id: int,
    limit: int,
    cursor_sent: str | None,
    base_url: str,
    timeout: float,
) -> tuple[list[dict[str, Any]], str | None, float]:
    structured = call["structured"]
    validate_snapshot_identity(structured, pin, "openxref_refs", "/api/v1/refs")
    requested = {
        "symbol_id": symbol_id,
        "limit": limit,
        "offset": None,
        "cursor": cursor_sent,
        "origin": None,
    }
    if structured.get("requested") != requested:
        raise WorkflowError(
            "validation_failed",
            f"openxref_refs page {page_index} requested mismatch: expected {requested!r}, got {structured.get('requested')!r}",
        )
    response = call["response_obj"]
    if not isinstance(response, dict):
        raise WorkflowError("validation_failed", f"openxref_refs page {page_index} response not object")
    if response.get("snapshot_id") != pin:
        raise WorkflowError("validation_failed", f"openxref_refs page {page_index} snapshot mismatch")
    if response.get("requested_symbol_id") != symbol_id:
        raise WorkflowError(
            "validation_failed", f"openxref_refs page {page_index} requested_symbol_id mismatch"
        )
    references = response.get("references")
    if not isinstance(references, list):
        raise WorkflowError("validation_failed", f"openxref_refs page {page_index} references not list")
    is_last = page_index == page_count - 1
    if len(references) != len(page_refs_expected):
        raise WorkflowError(
            "validation_failed",
            f"openxref_refs page {page_index} size {len(references)}, expected {len(page_refs_expected)}",
        )
    if len(references) > limit:
        raise WorkflowError("validation_failed", f"openxref_refs page {page_index} exceeds limit")
    # Validate independent path/range/order/no-duplicate expectations page by page.
    validate_refs_sequence(page_refs_expected, references)

    complete = response.get("complete")
    next_cursor = response.get("next_cursor")
    next_offset = response.get("next_offset")
    if not isinstance(complete, bool):
        raise WorkflowError("validation_failed", f"openxref_refs page {page_index} complete not bool")
    if is_last:
        if complete is not True:
            raise WorkflowError("validation_failed", f"last refs page {page_index} not complete")
        if next_cursor is not None:
            raise WorkflowError("validation_failed", f"last refs page {page_index} still has next_cursor")
        if next_offset is not None:
            raise WorkflowError("validation_failed", f"last refs page {page_index} still has next_offset")
    else:
        if complete is not False:
            raise WorkflowError("validation_failed", f"non-last refs page {page_index} claims complete")
        if not isinstance(next_cursor, str) or not next_cursor:
            raise WorkflowError(
                "validation_failed", f"non-last refs page {page_index} missing next_cursor"
            )
        # Only the first offset-style page carries legacy next_offset; cursor
        # continuation requests return next_offset=null and use the opaque
        # server-issued next_cursor as the sole continuation.
        expected_next_offset = limit if cursor_sent is None else None
        if next_offset != expected_next_offset:
            raise WorkflowError(
                "validation_failed",
                f"non-last refs page {page_index} next_offset expected {expected_next_offset!r}, got {next_offset!r}",
            )
    # #65 pass-through: partial/evidence flags and next state are independent
    # and must match the pinned HTTP response exactly.
    if response.get("evidence_complete") is not True:
        raise WorkflowError(
            "validation_failed",
            f"openxref_refs page {page_index} evidence_complete expected true, got {response.get('evidence_complete')!r}",
        )
    if response.get("evidence_budget_reached") is not False:
        raise WorkflowError(
            "validation_failed",
            f"openxref_refs page {page_index} evidence_budget_reached expected false, got {response.get('evidence_budget_reached')!r}",
        )
    if response.get("partial_reason") is not None:
        raise WorkflowError(
            "validation_failed",
            f"openxref_refs page {page_index} unexpected partial_reason {response.get('partial_reason')!r}",
        )
    for ref_index, reference in enumerate(references):
        if reference.get("evidence_partial") is not False:
            raise WorkflowError(
                "validation_failed",
                f"openxref_refs page {page_index} ref {ref_index} evidence_partial not false",
            )
        if reference.get("partial_reason") is not None:
            raise WorkflowError(
                "validation_failed",
                f"openxref_refs page {page_index} ref {ref_index} partial_reason not null",
            )
    expected_limits = {
        "complete": complete,
        "truncated": not complete,
        "returned_references": len(references),
        "next_cursor": next_cursor,
        "next_offset": next_offset,
        "evidence_complete": response.get("evidence_complete"),
        "evidence_budget_reached": response.get("evidence_budget_reached"),
        "partial_reason": response.get("partial_reason"),
    }
    if structured.get("limits") != expected_limits:
        raise WorkflowError(
            "validation_failed",
            f"openxref_refs page {page_index} limits mismatch: expected {expected_limits!r}, got {structured.get('limits')!r}",
        )
    http_params: dict[str, Any] = {
        "symbol_id": symbol_id,
        "limit": limit,
        "snapshot_id": pin,
    }
    if cursor_sent is not None:
        http_params["cursor"] = cursor_sent
    direct, http_ms = direct_http_check(base_url, "/api/v1/refs", http_params, 200, timeout)
    if direct != response:
        raise WorkflowError(
            "validation_failed",
            f"openxref_refs page {page_index} response differs from direct pinned HTTP",
        )
    return references, next_cursor, http_ms


def expected_page_slices(
    expected_refs: list[dict[str, Any]], limit: int
) -> list[list[dict[str, Any]]]:
    if limit <= 0:
        raise WorkflowError("invalid_argument", "page limit must be positive")
    return [expected_refs[i : i + limit] for i in range(0, len(expected_refs), limit)]


def validate_refs_pages(
    calls: list[dict[str, Any]],
    manifest: dict[str, Any],
    pin: str,
    symbol_id: int,
    limit: int,
    max_pages: int,
    base_url: str,
    timeout: float,
) -> tuple[list[dict[str, Any]], list[str | None], float]:
    expected_pages = expected_page_slices(manifest["expected_refs"], limit)
    if len(expected_pages) > max_pages:
        raise WorkflowError(
            "page_limit_exceeded",
            f"expected pages {len(expected_pages)} exceeds max_pages {max_pages}",
            {"max_pages": max_pages, "expected_pages": len(expected_pages)},
        )
    flat: list[dict[str, Any]] = []
    cursors: list[str | None] = []
    total_http_ms = 0.0
    seen_cursors: set[str] = set()
    cursor: str | None = None
    for page_index, (call, expected_page) in enumerate(zip(calls, expected_pages)):
        if page_index >= max_pages:
            raise WorkflowError(
                "page_limit_exceeded",
                f"refs traversal exceeds max_pages={max_pages}",
                {"pages": page_index + 1, "max_pages": max_pages},
            )
        cursors.append(cursor)
        refs, next_cursor, http_ms = validate_refs_page(
            call,
            manifest,
            page_index,
            len(expected_pages),
            expected_page,
            pin,
            symbol_id,
            limit,
            cursor,
            base_url,
            timeout,
        )
        total_http_ms += http_ms
        flat.extend(refs)
        if next_cursor is not None:
            if next_cursor in seen_cursors:
                raise WorkflowError("validation_failed", f"cursor loop detected at page {page_index}")
            seen_cursors.add(next_cursor)
        cursor = next_cursor
    if len(flat) != len(manifest["expected_refs"]):
        raise WorkflowError("validation_failed", "flattened refs count differs from expected")
    validate_refs_sequence(manifest["expected_refs"], flat)
    if cursor is not None:
        raise WorkflowError("validation_failed", "refs traversal ended with non-null next_cursor")
    return flat, cursors, total_http_ms


def run_refs_workflow(
    client: McpClient,
    manifest: dict[str, Any],
    pin: str,
    symbol_id: int,
    limit: int,
    max_pages: int,
    base_url: str,
    timeout: float,
) -> dict[str, Any]:
    expected_pages = expected_page_slices(manifest["expected_refs"], limit)
    calls: list[dict[str, Any]] = []
    stage_ms: list[float] = []
    protocol_bytes: list[int] = []
    data_bytes: list[int] = []
    cursor: str | None = None
    seen_cursors: set[str] = set()
    pages = 0
    while True:
        if pages >= max_pages:
            raise WorkflowError(
                "page_limit_exceeded",
                f"refs traversal still has next_cursor after {pages} pages (max_pages={max_pages})",
                {"pages": pages, "max_pages": max_pages, "next_cursor": cursor},
            )
        args: dict[str, Any] = {
            "snapshot_id": pin,
            "symbol_id": symbol_id,
            "limit": limit,
        }
        if cursor is not None:
            args["cursor"] = cursor
        call = client.success_payload(
            "openxref_refs",
            {"arguments": args, "label": f"page={pages + 1}"},
        )
        calls.append(call)
        stage_ms.append(call["elapsed_ms"])
        protocol_bytes.append(call["protocol_reply_bytes"])
        data_bytes.append(call["effective_data_bytes"])
        pages += 1
        response = call["response_obj"]
        if not isinstance(response, dict):
            raise WorkflowError("validation_failed", "openxref_refs response is not an object")
        next_cursor = response.get("next_cursor")
        if next_cursor is None:
            break
        if not isinstance(next_cursor, str) or not next_cursor:
            raise WorkflowError("validation_failed", f"invalid next_cursor at page {pages}: {next_cursor!r}")
        if next_cursor in seen_cursors:
            raise WorkflowError("validation_failed", f"cursor loop detected at page {pages}")
        seen_cursors.add(next_cursor)
        # Use the server-issued opaque cursor verbatim; never synthesize one.
        cursor = next_cursor
    if len(calls) != len(expected_pages):
        # Trigger the page-level validator to give a precise error, including
        # unfinished (premature null cursor) or extra page cases.
        raise WorkflowError(
            "validation_failed",
            f"refs page count {len(calls)} does not match expected {len(expected_pages)}",
        )
    flat, cursors, http_ms = validate_refs_pages(
        calls,
        manifest,
        pin,
        symbol_id,
        limit,
        max_pages,
        base_url,
        timeout,
    )
    return {
        "calls": calls,
        "page_sizes": [len(call["response_obj"]["references"]) for call in calls],
        "references": flat,
        "cursors": cursors,
        "stage_ms": stage_ms,
        "protocol_bytes": protocol_bytes,
        "data_bytes": data_bytes,
        "http_ms": http_ms,
    }


def run_one_repeat(
    client: McpClient,
    manifest: dict[str, Any],
    pin: str,
    limit: int,
    max_pages: int,
    base_url: str,
    timeout: float,
    repeat_index: int,
) -> dict[str, Any]:
    repeat_start = time.perf_counter()
    window = manifest["file_window"]
    file_call = client.success_payload(
        "openxref_file",
        {
            "arguments": {
                "snapshot_id": pin,
                "path": window["path"],
                "start_line": window["start_line"],
                "end_line": window["end_line"],
            },
            "label": f"repeat={repeat_index}",
        },
    )
    file_call, file_http_ms = validate_file_call(
        file_call, manifest, pin, base_url, timeout
    )
    definition = manifest["definition"]
    xref_call = client.success_payload(
        "openxref_xref",
        {
            "arguments": {
                "snapshot_id": pin,
                "path": definition["path"],
                "line": definition["start_line"],
                "character": definition["start_character"],
            },
            "label": f"repeat={repeat_index}",
        },
    )
    symbol_id, xref_call, xref_http_ms = validate_xref_call(
        xref_call, manifest, pin, base_url, timeout
    )
    refs_result = run_refs_workflow(
        client,
        manifest,
        pin,
        symbol_id,
        limit,
        max_pages,
        base_url,
        timeout,
    )
    workflow_ms = (
        file_call["elapsed_ms"]
        + xref_call["elapsed_ms"]
        + sum(refs_result["stage_ms"])
    )
    protocol_reply_bytes = (
        file_call["protocol_reply_bytes"]
        + xref_call["protocol_reply_bytes"]
        + sum(refs_result["protocol_bytes"])
    )
    effective_data_bytes = (
        file_call["effective_data_bytes"]
        + xref_call["effective_data_bytes"]
        + sum(refs_result["data_bytes"])
    )
    return {
        "repeat_index": repeat_index,
        "stage_ms": {
            "openxref_file": round(file_call["elapsed_ms"], 3),
            "openxref_xref": round(xref_call["elapsed_ms"], 3),
            "openxref_refs_pages": [round(value, 3) for value in refs_result["stage_ms"]],
            "openxref_refs_total": round(sum(refs_result["stage_ms"]), 3),
        },
        "workflow_ms": round(workflow_ms, 3),
        "validation_http_ms": round(file_http_ms + xref_http_ms + refs_result["http_ms"], 3),
        "refs_pages": len(refs_result["calls"]),
        "refs_page_sizes": refs_result["page_sizes"],
        "tool_calls": {
            "total": 2 + len(refs_result["calls"]),
            "openxref_file": 1,
            "openxref_xref": 1,
            "openxref_refs": len(refs_result["calls"]),
        },
        "returned_items": {
            "openxref_file_lines": len(window["lines"]),
            "openxref_xref_targets": len(xref_call["response_obj"]["targets"]),
            "openxref_refs_references": len(refs_result["references"]),
        },
        "refs_cursors_used": refs_result["cursors"],
        "protocol_reply_bytes": protocol_reply_bytes,
        "effective_data_bytes": effective_data_bytes,
        "bytes_breakdown": {
            "openxref_file": {
                "protocol_reply_bytes": file_call["protocol_reply_bytes"],
                "effective_data_bytes": file_call["effective_data_bytes"],
            },
            "openxref_xref": {
                "protocol_reply_bytes": xref_call["protocol_reply_bytes"],
                "effective_data_bytes": xref_call["effective_data_bytes"],
            },
            "openxref_refs_pages": [
                {"protocol_reply_bytes": p, "effective_data_bytes": d}
                for p, d in zip(refs_result["protocol_bytes"], refs_result["data_bytes"])
            ],
        },
        "elapsed_including_validation_ms": round(
            (time.perf_counter() - repeat_start) * 1000.0, 3
        ),
    }


def check_negative_tool_error(
    call: dict[str, Any],
    tool: str,
    base_url: str,
    http_path: str,
    http_params: dict[str, Any],
    timeout: float,
    label: str,
) -> dict[str, Any]:
    if call["is_error"] is not True:
        raise WorkflowError(
            "negative_control_failed",
            f"{label} {tool} was not an MCP error result (fallback/retry masked rejection)",
        )
    structured = call["structured"]
    if structured.get("code") != "snapshot_mismatch":
        raise WorkflowError(
            "negative_control_failed",
            f"{label} {tool} error code expected snapshot_mismatch, got {structured.get('code')!r}",
        )
    if structured.get("retryable") is not False:
        raise WorkflowError(
            "negative_control_failed",
            f"{label} {tool} snapshot_mismatch must be non-retryable",
        )
    if "response" in structured:
        raise WorkflowError(
            "negative_control_failed",
            f"{label} {tool} error envelope unexpectedly contains response data",
        )
    meta = call["result"].get("_meta")
    if not isinstance(meta, dict) or meta.get("http_status") != 409:
        raise WorkflowError(
            "negative_control_failed",
            f"{label} {tool} expected _meta.http_status=409, got {meta!r}",
        )
    hint = meta.get("hint", "")
    if "re-pin" not in str(hint):
        raise WorkflowError(
            "negative_control_failed",
            f"{label} {tool} missing re-pin hint: {meta!r}",
        )
    direct, http_ms = direct_http_check(base_url, http_path, http_params, 409, timeout)
    if direct != structured:
        raise WorkflowError(
            "negative_control_failed",
            f"{label} {tool} typed error differs from direct HTTP 409 body",
        )
    return {
        "tool": tool,
        "attempts": 1,
        "isError": True,
        "code": structured["code"],
        "retryable": structured["retryable"],
        "http_status": meta["http_status"],
        "hint": hint,
        "contains_response": False,
        "matches_direct_http_409": True,
        "tool_roundtrip_ms": round(call["elapsed_ms"], 3),
        "direct_http_ms": round(http_ms, 3),
    }


def run_non_hit_control(
    client: McpClient,
    manifest: dict[str, Any],
    pin: str,
    target_symbol_id: int,
    limit: int,
    base_url: str,
    timeout: float,
) -> dict[str, Any]:
    non_hit = manifest["non_hit"]
    definition = non_hit["definition"]
    start = time.perf_counter()
    file_call = client.success_payload(
        "openxref_file",
        {
            "arguments": {
                "snapshot_id": pin,
                "path": non_hit["path"],
                "start_line": 0,
                "end_line": FILE_END_LINE,
            },
            "label": "non_hit_control",
        },
    )
    structured = file_call["structured"]
    validate_snapshot_identity(structured, pin, "openxref_file", "/api/v1/file")
    file_response = file_call["response_obj"]
    if file_response.get("lines") != non_hit["lines"]:
        raise WorkflowError("validation_failed", "non-hit file content mismatch")
    if structured.get("limits", {}).get("complete") is not True:
        raise WorkflowError("validation_failed", "non-hit file window expected complete")
    direct_file, file_http_ms = direct_http_check(
        base_url,
        "/api/v1/file",
        {
            "path": non_hit["path"],
            "start_line": 0,
            "end_line": FILE_END_LINE,
            "snapshot_id": pin,
        },
        200,
        timeout,
    )
    if direct_file != file_response:
        raise WorkflowError("validation_failed", "non-hit openxref_file differs from HTTP")

    xref_call = client.success_payload(
        "openxref_xref",
        {
            "arguments": {
                "snapshot_id": pin,
                "path": definition["path"],
                "line": definition["start_line"],
                "character": definition["start_character"],
            },
            "label": "non_hit_control",
        },
    )
    structured = xref_call["structured"]
    validate_snapshot_identity(structured, pin, "openxref_xref", "/api/v1/xref")
    xref_response = xref_call["response_obj"]
    if xref_response.get("status") != "resolved":
        raise WorkflowError("validation_failed", "non-hit control xref expected resolved symbol")
    other_symbol_id = xref_response.get("refs_for")
    if not isinstance(other_symbol_id, int):
        raise WorkflowError("validation_failed", "non-hit control refs_for missing")
    if other_symbol_id == target_symbol_id:
        raise WorkflowError("negative_control_failed", "non-hit symbol collided with target symbol")
    targets = xref_response.get("targets", [])
    target = next((t for t in targets if t.get("symbol_id") == other_symbol_id), None)
    if target is None or target.get("name") != non_hit["symbol"]:
        raise WorkflowError("validation_failed", "non-hit control target symbol mismatch")
    direct_xref, xref_http_ms = direct_http_check(
        base_url,
        "/api/v1/xref",
        {
            "path": definition["path"],
            "line": definition["start_line"],
            "character": definition["start_character"],
            "snapshot_id": pin,
        },
        200,
        timeout,
    )
    if direct_xref != xref_response:
        raise WorkflowError("validation_failed", "non-hit openxref_xref differs from HTTP")

    refs_args = {"snapshot_id": pin, "symbol_id": other_symbol_id, "limit": limit}
    refs_call = client.success_payload(
        "openxref_refs",
        {"arguments": refs_args, "label": "non_hit_control"},
    )
    structured = refs_call["structured"]
    validate_snapshot_identity(structured, pin, "openxref_refs", "/api/v1/refs")
    refs_response = refs_call["response_obj"]
    if refs_response.get("references") != []:
        raise WorkflowError("negative_control_failed", "non-hit symbol unexpectedly has references")
    if refs_response.get("complete") is not True or refs_response.get("next_cursor") is not None:
        raise WorkflowError("validation_failed", "non-hit refs expected complete with no next_cursor")
    if refs_response.get("evidence_complete") is not True:
        raise WorkflowError("validation_failed", "non-hit refs evidence_complete expected true")
    if refs_response.get("evidence_budget_reached") is not False:
        raise WorkflowError("validation_failed", "non-hit refs evidence_budget_reached expected false")
    if refs_response.get("partial_reason") is not None:
        raise WorkflowError("validation_failed", "non-hit refs partial_reason expected null")
    direct_refs, refs_http_ms = direct_http_check(
        base_url,
        "/api/v1/refs",
        refs_args | {"snapshot_id": pin},
        200,
        timeout,
    )
    if direct_refs != refs_response:
        raise WorkflowError("validation_failed", "non-hit openxref_refs differs from HTTP")
    return {
        "passed": True,
        "path": non_hit["path"],
        "symbol": non_hit["symbol"],
        "target_symbol_id": other_symbol_id,
        "distinct_from_target_symbol": True,
        "references_returned": 0,
        "empty_complete_without_cursor": True,
        "http_parity": True,
        "tool_calls": {
            "openxref_file": 1,
            "openxref_xref": 1,
            "openxref_refs": 1,
        },
        "tool_roundtrip_ms": {
            "openxref_file": round(file_call["elapsed_ms"], 3),
            "openxref_xref": round(xref_call["elapsed_ms"], 3),
            "openxref_refs": round(refs_call["elapsed_ms"], 3),
        },
        "validation_http_ms": round(file_http_ms + xref_http_ms + refs_http_ms, 3),
        "control_wall_ms": round((time.perf_counter() - start) * 1000.0, 3),
    }


def summarize_ms(values: list[float]) -> dict[str, Any]:
    if not values:
        return {"samples": [], "min": None, "median": None, "max": None}
    return {
        "samples": [round(v, 3) for v in values],
        "min": round(min(values), 3),
        "median": round(statistics.median(values), 3),
        "max": round(max(values), 3),
    }


def negative_controls_for_pin(
    client: McpClient,
    manifest: dict[str, Any],
    pin_to_send: str,
    target_symbol_id: int,
    limit: int,
    base_url: str,
    timeout: float,
    label: str,
) -> dict[str, Any]:
    definition = manifest["definition"]
    file_args = {
        "snapshot_id": pin_to_send,
        "path": manifest["file_window"]["path"],
        "start_line": manifest["file_window"]["start_line"],
        "end_line": manifest["file_window"]["end_line"],
    }
    xref_args = {
        "snapshot_id": pin_to_send,
        "path": definition["path"],
        "line": definition["start_line"],
        "character": definition["start_character"],
    }
    refs_args = {
        "snapshot_id": pin_to_send,
        "symbol_id": target_symbol_id,
        "limit": limit,
    }
    file_call = client.call_tool("openxref_file", file_args, label)
    xref_call = client.call_tool("openxref_xref", xref_args, label)
    refs_call = client.call_tool("openxref_refs", refs_args, label)
    checks = [
        check_negative_tool_error(
            file_call,
            "openxref_file",
            base_url,
            "/api/v1/file",
            {"path": file_args["path"], "start_line": file_args["start_line"], "end_line": file_args["end_line"], "snapshot_id": pin_to_send},
            timeout,
            label,
        ),
        check_negative_tool_error(
            xref_call,
            "openxref_xref",
            base_url,
            "/api/v1/xref",
            {"path": xref_args["path"], "line": xref_args["line"], "character": xref_args["character"], "snapshot_id": pin_to_send},
            timeout,
            label,
        ),
        check_negative_tool_error(
            refs_call,
            "openxref_refs",
            base_url,
            "/api/v1/refs",
            {"symbol_id": refs_args["symbol_id"], "limit": limit, "snapshot_id": pin_to_send},
            timeout,
            label,
        ),
    ]
    return {
        "passed": True,
        "snapshot_id_sent": pin_to_send,
        "attempts_per_tool": 1,
        "automatic_retry": False,
        "fallback_to_current_snapshot": False,
        "typed_error_code": "snapshot_mismatch",
        "checks": checks,
    }


def build_report_preamble(args: argparse.Namespace) -> dict[str, Any]:
    report: dict[str, Any] = {
        "schema": SCHEMA,
        "ok": False,
        "status": "running",
        "fixture": None,
        "binary": None,
        "pin": None,
        "environment": {
            "platform": platform.platform(),
            "system": platform.system(),
            "machine": platform.machine(),
            "python": sys.version.split()[0],
            "cpu_count": os.cpu_count(),
        },
        "arguments": {
            "binary": str(args.binary) if args.binary else None,
            "page_limit": args.page_limit,
            "repeats": args.repeats,
            "max_pages": args.max_pages,
            "timeout_s": args.timeout,
        },
    }
    return report


def validate_numeric_arguments(args: argparse.Namespace) -> None:
    for field, flag in (
        ("repeats", "--repeats"),
        ("page_limit", "--page-limit"),
        ("max_pages", "--max-pages"),
    ):
        value = getattr(args, field, None)
        if isinstance(value, bool) or not isinstance(value, int) or value <= 0:
            raise WorkflowError("invalid_argument", f"{flag} must be a finite positive integer")
    timeout = getattr(args, "timeout", None)
    if (
        isinstance(timeout, bool)
        or not isinstance(timeout, (int, float))
        or not math.isfinite(timeout)
        or timeout <= 0
    ):
        raise WorkflowError("invalid_argument", "--timeout must be a finite positive number")


def run_benchmark(args: argparse.Namespace, report: dict[str, Any]) -> None:
    validate_numeric_arguments(args)

    binary = resolve_binary(args.binary)
    report["binary"] = binary_metadata(binary)
    report["binary"]["resolved_path"] = str(binary)

    temp_root = Path(tempfile.mkdtemp(prefix="openxref-mcp-workflow-"))
    servers: list[Server] = []
    clients: list[McpClient] = []
    try:
        fixture_root = temp_root / "fixture"
        index_dir = temp_root / "index"
        log_dir = temp_root / "logs"
        log_dir.mkdir(parents=True, exist_ok=True)
        fixture_start = time.perf_counter()
        manifest = generate_fixture(fixture_root)
        fixture_generation_ms = (time.perf_counter() - fixture_start) * 1000.0
        report["fixture"] = manifest

        index_result, index_ms = run_checked(
            [str(binary), "index", str(fixture_root), "-o", str(index_dir)],
            args.timeout,
        )
        if index_result.returncode != 0:
            raise WorkflowError(
                "index_failed",
                f"xref index failed with exit {index_result.returncode}",
                {
                    "stdout": _as_text(index_result.stdout)[-2000:],
                    "stderr": _as_text(index_result.stderr)[-2000:],
                },
            )
        pin_path = index_dir / "CURRENT"
        try:
            pin = pin_path.read_text(encoding="utf-8").strip()
        except OSError as exc:
            raise WorkflowError("index_failed", f"cannot read CURRENT generation: {exc}") from exc
        if not pin:
            raise WorkflowError("index_failed", "CURRENT generation is empty")
        report["pin"] = pin
        report["pins"] = {"workflow_pin": pin, "source": "index CURRENT"}

        server_a = Server(binary, index_dir, fixture_root, args.timeout, log_dir, "serve-a")
        servers.append(server_a)
        health = server_a.health or {}
        if health.get("snapshot_id") != pin:
            raise WorkflowError(
                "validation_failed",
                f"health snapshot_id {health.get('snapshot_id')!r} != pin {pin!r}",
            )
        stats_status, stats = http_get_json(f"{server_a.url}/api/v1/stats", args.timeout)
        if stats_status != 200 or stats.get("snapshot_id") != pin:
            raise WorkflowError(
                "validation_failed",
                f"stats snapshot mismatch: status={stats_status} snapshot={stats.get('snapshot_id')!r} pin={pin!r}",
            )
        # Confirm server reports the same readiness snapshot id.
        report["pins"]["health_snapshot_id"] = health.get("snapshot_id")
        report["pins"]["stats_snapshot_id"] = stats.get("snapshot_id")

        client_a = McpClient(binary, server_a.url, args.timeout)
        clients.append(client_a)
        init_info = client_a.initialize(args.timeout)

        file_window = manifest["file_window"]
        definition = manifest["definition"]

        # First xref once to discover the opaque symbol id used by refs. This
        # preflight is also validated against independent definitions and HTTP.
        preflight_xref_call = client_a.success_payload(
            "openxref_xref",
            {
                "arguments": {
                    "snapshot_id": pin,
                    "path": definition["path"],
                    "line": definition["start_line"],
                    "character": definition["start_character"],
                },
                "label": "preflight",
            },
        )
        target_symbol_id, preflight_xref_call, preflight_xref_http_ms = validate_xref_call(
            preflight_xref_call, manifest, pin, server_a.url, args.timeout
        )
        preflight_file_call = client_a.success_payload(
            "openxref_file",
            {
                "arguments": {
                    "snapshot_id": pin,
                    "path": file_window["path"],
                    "start_line": file_window["start_line"],
                    "end_line": file_window["end_line"],
                },
                "label": "preflight",
            },
        )
        validate_file_call(preflight_file_call, manifest, pin, server_a.url, args.timeout)
        non_hit = run_non_hit_control(
            client_a,
            manifest,
            pin,
            target_symbol_id,
            args.page_limit,
            server_a.url,
            args.timeout,
        )

        repeats: list[dict[str, Any]] = []
        for repeat_index in range(args.repeats):
            repeats.append(
                run_one_repeat(
                    client_a,
                    manifest,
                    pin,
                    args.page_limit,
                    args.max_pages,
                    server_a.url,
                    args.timeout,
                    repeat_index,
                )
            )

        wrong_pin = negative_controls_for_pin(
            client_a,
            manifest,
            WRONG_PIN,
            target_symbol_id,
            args.page_limit,
            server_a.url,
            args.timeout,
            "wrong_pin",
        )

        # Cross-generation negative control: build a new generation with one
        # extra caller file in a separate fixture/index and serve it. Old pin
        # requests must be typed snapshot_mismatch and never fall back.
        fixture_b = temp_root / "fixture-b"
        index_b = temp_root / "index-b"
        shutil.copytree(fixture_root, fixture_b)
        extra_caller = fixture_b / "src/callers/caller_06.c"
        extra_caller.write_bytes(
            (
                '#include "../../include/target_api.h"\n'
                "\n"
                "int caller_06(int value) {\n"
                "    return bench_target(value);\n"
                "}\n"
            ).encode("utf-8")
        )
        index_b_result, index_b_ms = run_checked(
            [str(binary), "index", str(fixture_b), "-o", str(index_b)],
            args.timeout,
        )
        if index_b_result.returncode != 0:
            raise WorkflowError(
                "index_failed",
                f"second-generation xref index failed with exit {index_b_result.returncode}",
                {
                    "stdout": _as_text(index_b_result.stdout)[-2000:],
                    "stderr": _as_text(index_b_result.stderr)[-2000:],
                },
            )
        pin_b = (index_b / "CURRENT").read_text(encoding="utf-8").strip()
        if not pin_b or pin_b == pin:
            raise WorkflowError(
                "negative_control_failed",
                f"cross-generation setup did not produce a distinct pin (old={pin!r}, new={pin_b!r})",
            )
        server_b = Server(binary, index_b, fixture_b, args.timeout, log_dir, "serve-b")
        servers.append(server_b)
        client_b = McpClient(binary, server_b.url, args.timeout)
        clients.append(client_b)
        init_b = client_b.initialize(args.timeout)
        # Positive control on the new server/pin proves the server is serving
        # the new generation; old-pin negative control follows.
        new_file_call = client_b.success_payload(
            "openxref_file",
            {
                "arguments": {
                    "snapshot_id": pin_b,
                    "path": file_window["path"],
                    "start_line": file_window["start_line"],
                    "end_line": file_window["end_line"],
                },
                "label": "cross_generation_positive_control",
            },
        )
        new_file_response = new_file_call["response_obj"]
        if (
            not isinstance(new_file_response, dict)
            or new_file_response.get("snapshot_id") != pin_b
            or new_file_response.get("lines") != file_window["lines"]
        ):
            raise WorkflowError(
                "negative_control_failed",
                "cross-generation new pin positive control failed",
            )
        cross_gen_old_pin = negative_controls_for_pin(
            client_b,
            manifest,
            pin,
            target_symbol_id,
            args.page_limit,
            server_b.url,
            args.timeout,
            "cross_generation_old_pin",
        )
        cross_gen = {
            "new_generation_pin": pin_b,
            "new_generation_index_ms": round(index_b_ms, 3),
            "new_generation_server_startup_ms": round(server_b.startup_ms or 0.0, 3),
            "new_generation_mcp_startup_ms": round(init_b["startup_ms"], 3),
            "pins_are_distinct": True,
            "new_pin_positive_control_passed": True,
            "old_pin_rejected_without_fallback": cross_gen_old_pin,
        }

        # Aggregate warm samples; raw samples remain in the per-repeat list.
        workflow_samples = [r["workflow_ms"] for r in repeats]
        file_samples = [r["stage_ms"]["openxref_file"] for r in repeats]
        xref_samples = [r["stage_ms"]["openxref_xref"] for r in repeats]
        refs_total_samples = [r["stage_ms"]["openxref_refs_total"] for r in repeats]
        page_samples = [
            value
            for r in repeats
            for value in r["stage_ms"]["openxref_refs_pages"]
        ]
        aggregate = {
            "repeats": len(repeats),
            "workflow_ms": summarize_ms(workflow_samples),
            "stage_openxref_file_ms": summarize_ms(file_samples),
            "stage_openxref_xref_ms": summarize_ms(xref_samples),
            "stage_openxref_refs_total_ms": summarize_ms(refs_total_samples),
            "stage_openxref_refs_pages_ms": summarize_ms(page_samples),
            "protocol_reply_bytes_per_repeat": summarize_ms(
                [float(r["protocol_reply_bytes"]) for r in repeats]
            ),
            "effective_data_bytes_per_repeat": summarize_ms(
                [float(r["effective_data_bytes"]) for r in repeats]
            ),
            "note": "Raw samples are retained above; median/min/max are descriptive only, not SLO claims.",
        }
        expected_pages = len(expected_page_slices(manifest["expected_refs"], args.page_limit))
        report["workflow"] = {
            "description": "openxref_file -> openxref_xref -> openxref_refs following server next_cursor verbatim to completion, repeated on one pinned snapshot and warm server/MCP session",
            "pin": pin,
            "page_limit": args.page_limit,
            "max_pages": args.max_pages,
            "repeats": args.repeats,
            "expected": {
                "references": manifest["expected_ref_count"],
                "distinct_paths": manifest["expected_distinct_paths"],
                "pages": expected_pages,
                "page_sizes": [
                    len(page) for page in expected_page_slices(manifest["expected_refs"], args.page_limit)
                ],
                "tool_calls_per_repeat": 2 + expected_pages,
            },
            "observed": {
                "references_per_repeat": repeats[0]["returned_items"]["openxref_refs_references"],
                "pages_per_repeat": repeats[0]["refs_pages"],
                "page_sizes_per_repeat": repeats[0]["refs_page_sizes"],
                "tool_calls_per_repeat": repeats[0]["tool_calls"]["total"],
                "tool_calls_total": sum(r["tool_calls"]["total"] for r in repeats),
                "returned_items_per_repeat": repeats[0]["returned_items"],
                "returned_items_total": {
                    "openxref_file_lines": sum(
                        r["returned_items"]["openxref_file_lines"] for r in repeats
                    ),
                    "openxref_xref_targets": sum(
                        r["returned_items"]["openxref_xref_targets"] for r in repeats
                    ),
                    "openxref_refs_references": sum(
                        r["returned_items"]["openxref_refs_references"] for r in repeats
                    ),
                },
                "all_repeats_used_server_cursor_verbatim": True,
                "all_repeats_validated_against_independent_oracle": True,
                "all_repeats_http_parity": True,
            },
            "samples": repeats,
            "aggregate": aggregate,
        }
        report["non_hit_control"] = non_hit
        report["negative_controls"] = {
            "wrong_pin": wrong_pin,
            "cross_generation": cross_gen,
        }
        report["one_time"] = {
            "fixture_generation_ms": round(fixture_generation_ms, 3),
            "index_build_ms": round(index_ms, 3),
            "server_startup_ms": round(server_a.startup_ms or 0.0, 3),
            "mcp_startup_ms": round(init_info["startup_ms"], 3),
            "mcp_discovery_ms": round(init_info["discovery_ms"], 3),
            "preflight_tool_calls": {
                "openxref_file": 1,
                "openxref_xref": 1,
                "note": "one-time preflight to discover target symbol id and warm/control validation; excluded from repeat timings",
            },
            "non_hit_control_wall_ms": non_hit["control_wall_ms"],
            "total_script_wall_ms": None,
            "mcp_protocol": {
                "protocolVersion": init_info["protocol"],
                "serverInfo": init_info["server_info"],
                "tools": init_info["tools"],
            },
        }
        report["second_generation_setup_ms"] = round(index_b_ms, 3)
        report["metric_definitions"] = metric_definitions()
        report["timing_definitions"] = timing_definitions()
        report["limitations"] = [
            "Single local synthetic C fixture; not a real-repository or production latency/SLO claim.",
            "No LLM, public network service, remote MCP transport, RPC batch continuation, or new HTTP/MCP feature is used.",
            "Warm in-process session reads only: OS page cache and SQLite/internal caches are not dropped or measured cold; no cold-cache claim.",
            "Tool round-trip timings are single-machine wall-clock samples (Python perf_counter around one JSON-RPC line write/read); no concurrency or load testing.",
            "Direct HTTP parity checks and independent validation run outside the measured tool round-trip timings; validation_http_ms is reported separately.",
            "No automatic retries are performed for tool calls or validation failures; errors/timeouts/page limits exit non-zero with ok=false.",
        ]
        client_b.close()
        client_a.close()
        report["ok"] = True
        report["status"] = "success"
    finally:
        for client in clients:
            try:
                client.kill()
            except Exception:
                pass
        for server in servers:
            try:
                server.stop()
            except Exception:
                pass
        shutil.rmtree(temp_root, ignore_errors=True)


def metric_definitions() -> dict[str, str]:
    return {
        "protocol_reply_bytes": "Sum of raw UTF-8 byte lengths of the newline-delimited JSON-RPC response lines read from xref mcp stdout for the workflow's tools/call requests, including trailing newline and all JSON-RPC/MCP envelope, content and structuredContent metadata; excludes initialize/tools/list, preflight, non-hit control and negative controls.",
        "effective_data_bytes": "Sum of UTF-8 byte lengths of compact canonical JSON (ensure_ascii=False, sort_keys=True, separators=(',',':')) of structuredContent.response (the v1 file/xref/refs payload) for the workflow's tools/call requests; excludes JSON-RPC/MCP envelopes and structuredContent metadata and is re-serialized from parsed JSON, so whitespace/key order can differ from raw wire bytes.",
        "returned_items": "openxref_file_lines = number of file lines returned; openxref_xref_targets = targets[] length in the point xref response; openxref_refs_references = total references returned across all refs pages of one workflow repeat.",
        "page_and_call_counts": "refs_pages counts openxref_refs tool calls from first page through the page whose response has next_cursor=null; tool_calls.total = 1 openxref_file + 1 openxref_xref + refs_pages openxref_refs.",
        "cursor_rule": "Every next page sends the previous response's server-issued next_cursor string verbatim; no offset reconstruction, cursor synthesis, hidden retry, or automatic re-pin.",
        "http_parity": "Every file/xref/refs page response object is compared exactly with a direct GET /api/v1/file, /api/v1/xref or /api/v1/refs request using the same pinned snapshot and parameters; refs also checks limits pass-through of complete/truncated/next_cursor/next_offset/evidence_complete/evidence_budget_reached/partial_reason.",
    }


def timing_definitions() -> dict[str, str]:
    return {
        "fixture_generation_ms": "Wall time to write the deterministic fixture files from the in-script generator (no child process).",
        "index_build_ms": "Wall time spawning the xref index subprocess through process exit; includes process startup and one-time index build, excludes fixture generation.",
        "server_startup_ms": "Wall time from spawning xref serve to the first HTTP 200 /api/v1/health with ready=true; includes process startup and snapshot opening/readiness checks.",
        "mcp_startup_ms": "Wall time from immediately before spawning xref mcp through receiving the initialize response; includes process spawn, stdout/stderr reader setup and the JSON-RPC initialize round-trip.",
        "mcp_discovery_ms": "Wall time from sending notifications/initialized through receiving the tools/list response.",
        "per_tool_roundtrip_ms": "Wall time from writing one JSON-RPC tools/call request line to receiving its matching response line on the already-started warm server/MCP session; excludes startup, preflight, validation, direct HTTP parity calls and Python parsing overhead outside that window.",
        "workflow_ms": "For one repeat, sum of the openxref_file round-trip, openxref_xref round-trip and every openxref_refs page round-trip; excludes validation/direct HTTP checks; raw per-repeat samples and median/min/max distributions are reported.",
        "validation_http_ms": "Sum of timed direct HTTP GET parity checks performed for one repeat; outside workflow tool timings.",
        "elapsed_including_validation_ms": "Whole repeat wall time including MCP tool calls, independent validation and direct HTTP parity checks.",
        "cache_state": "Warm session reads only; no cold OS page cache or cold database/cache state is forced or claimed. Timings are local wall-clock samples, not SLOs.",
    }


def resolve_binary(arg: str | None) -> Path:
    candidates: list[Path] = []
    if arg:
        candidates.append(Path(arg))
    elif os.environ.get("XREF_BIN"):
        candidates.append(Path(os.environ["XREF_BIN"]))
    else:
        found = shutil.which("xref")
        if found:
            candidates.append(Path(found))
        root = Path(__file__).resolve().parent.parent
        exe = "xref.exe" if os.name == "nt" else "xref"
        candidates.extend([root / "target" / "release" / exe, root / "target" / "debug" / exe])
    for candidate in candidates:
        if candidate.is_file():
            return candidate.resolve()
    raise WorkflowError(
        "binary_not_found",
        f"xref binary not found; pass --binary or set XREF_BIN (tried {[str(c) for c in candidates]})",
    )


class JsonArgumentParser(argparse.ArgumentParser):
    """Argument parser that reports bad numeric/CLI syntax as strict JSON."""

    def error(self, message: str) -> None:
        raise WorkflowError("invalid_argument", message)


def _minimal_error_text(
    code: str, message: str, report: dict[str, Any]
) -> str:
    fallback: dict[str, Any] = {
        "schema": SCHEMA,
        "ok": False,
        "status": "failed",
        "error": {"code": code, "message": message},
    }
    wall = report.get("total_script_wall_ms") if isinstance(report, dict) else None
    if (
        isinstance(wall, (int, float))
        and not isinstance(wall, bool)
        and math.isfinite(wall)
    ):
        fallback["total_script_wall_ms"] = round(wall, 3)
    return json.dumps(fallback, ensure_ascii=True, indent=2, allow_nan=False) + "\n"


def write_output(report: dict[str, Any], output: Path | None) -> bool:
    """Write the strict JSON report; return False if any serialization/write degraded."""
    serialization_ok = True
    try:
        text = (
            json.dumps(report, ensure_ascii=False, indent=2, sort_keys=False, allow_nan=False)
            + "\n"
        )
    except Exception as exc:
        # Never let a serialization problem erase the machine-readable report.
        serialization_ok = False
        text = _minimal_error_text(
            "report_serialization_failed",
            f"report serialization failed: {type(exc).__name__}: {_as_text(exc)}",
            report,
        )
    output_ok = True
    if output is not None:
        try:
            output.parent.mkdir(parents=True, exist_ok=True)
            output.write_text(text, encoding="utf-8")
        except Exception as exc:
            output_ok = False
            text = _minimal_error_text(
                "report_output_failed",
                f"failed to write output report {output}: {type(exc).__name__}: {_as_text(exc)}",
                report,
            )
    stdout_ok = True
    try:
        sys.stdout.write(text)
        sys.stdout.flush()
    except Exception as exc:
        stdout_ok = False
        error_text = _minimal_error_text(
            "report_output_failed",
            f"failed to write report to stdout: {type(exc).__name__}: {_as_text(exc)}",
            report,
        )
        try:
            sys.stderr.write(error_text)
            sys.stderr.flush()
        except Exception:
            pass
    return bool(serialization_ok and output_ok and stdout_ok)


def main(argv: list[str] | None = None) -> int:
    parser = JsonArgumentParser(
        description="Reproducible local OpenXref MCP file/xref/refs paging workflow benchmark (#76)"
    )
    parser.add_argument("--binary", help="path to xref binary (default: XREF_BIN, PATH or target/...)")
    parser.add_argument("--repeats", type=int, default=DEFAULT_REPEATS, help="fixed warm repeats (default 5)")
    parser.add_argument("--page-limit", type=int, default=DEFAULT_PAGE_LIMIT, help="openxref_refs page limit (default 3)")
    parser.add_argument("--max-pages", type=int, default=DEFAULT_MAX_PAGES, help="hard refs page limit; exceeding fails (default 20)")
    parser.add_argument("--timeout", type=float, default=DEFAULT_TIMEOUT, help="timeout seconds for subprocess/HTTP/MCP waits (default 30)")
    parser.add_argument("--output", type=Path, help="optional path to write the JSON report")
    started = time.perf_counter()
    args = None
    try:
        args = parser.parse_args(argv)
        validate_numeric_arguments(args)
    except WorkflowError as exc:
        report = {
            "schema": SCHEMA,
            "ok": False,
            "status": "failed",
            "error": exc.to_dict(),
            "total_script_wall_ms": round((time.perf_counter() - started) * 1000.0, 3),
        }
        output = args.output if args is not None else None
        write_output(report, output)
        return 1
    report = build_report_preamble(args)
    try:
        run_benchmark(args, report)
    except WorkflowError as exc:
        report["ok"] = False
        report["status"] = "failed"
        report["error"] = exc.to_dict()
    except Exception as exc:  # defensive: never report unexpected failures as success
        report["ok"] = False
        report["status"] = "failed"
        report["error"] = {"code": "internal_error", "message": f"{type(exc).__name__}: {exc}"}
    report["total_script_wall_ms"] = round((time.perf_counter() - started) * 1000.0, 3)
    if isinstance(report.get("one_time"), dict):
        report["one_time"]["total_script_wall_ms"] = report["total_script_wall_ms"]
    if report["status"] == "running":
        report["status"] = "failed"
        report["ok"] = False
        report["error"] = {"code": "internal_error", "message": "benchmark did not reach completion"}
    serialized = write_output(report, args.output)
    return 0 if (serialized and report["ok"] is True) else 1


if __name__ == "__main__":
    raise SystemExit(main())
