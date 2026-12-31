#!/usr/bin/env python3
"""Public synthetic stress/regression probe for reader-pool permit ownership (#173).

Builds a fixed four-file public Git fixture, starts a real `xref serve` read-only
loopback server, then sends concurrent fixed-pin `/api/v1/search` and
`/api/v1/file` GETs from a single barrier (no retries). It reports only
allowlisted aggregate counters and typed failure classes; source paths, query
text, snapshot pin, raw responses/errors and host paths never enter the public
report.
"""

from __future__ import annotations

import argparse
import hashlib
import http.client
import json
import os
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

TOOL = "tools/bench-reader-pool-ownership.py"
SCHEMA = "openxref-reader-pool-ownership-stress-v1"
DEFAULT_WORKERS = 2
DEFAULT_SEARCH_THREADS = 8
DEFAULT_FILE_THREADS = 24
DEFAULT_REQUESTS_PER_THREAD = 200

SEARCH_QUERY = "hot_signal"
FILE_PATHS = [f"src/file_{index:04d}.c" for index in range(4)]

PUBLIC_LIMITATIONS = [
    "Public synthetic four-file single-generation Git fixture only; not the private Android17 or full-tree workload.",
    "Loopback warm in-process HTTP stress from one Python barrier; no retries, no hidden pooling/capacity changes, no production SLO claim.",
    "Public report contains only public code/tool SHA-256, aggregate request/admission counters and typed failure-class counts; source paths/query/pin/raw responses are excluded.",
    "Admission counters are independent relaxed atomics sampled via /api/v1/health; the pass criteria use exact aggregate conservation for this fixed no-retry workload.",
]

PUBLIC_TOP_KEYS = {
    "schema",
    "schema_version",
    "tool",
    "tool_sha256",
    "status",
    "binary",
    "workers",
    "workload",
    "http",
    "admission_before",
    "admission_after",
    "evaluation",
    "limitations",
    "redaction",
}
ADMISSION_KEYS = {
    "queue_entries_total",
    "queue_acquired_total",
    "queue_timeouts_total",
    "queue_cancelled_total",
    "queue_closed_total",
    "waiting_now",
    "available_permits",
    "in_flight_now",
    "executing_now",
    "executions_never_started_total",
    "executions_started_total",
    "executions_finished_total",
    "executions_succeeded_total",
    "executions_errored_total",
    "executions_panicked_total",
}


class StressError(Exception):
    def __init__(self, code: str, message: str):
        super().__init__(message)
        self.code = code
        self.message = message


def fail(code: str, message: str) -> None:
    raise StressError(code, message)


def tool_sha256() -> str:
    raw = Path(__file__).resolve().read_bytes().replace(b"\r\n", b"\n")
    return hashlib.sha256(raw).hexdigest()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _reserved_name(name: str) -> bool:
    base = name.rstrip(" .").split(".", 1)[0].upper()
    if base in {"CON", "PRN", "AUX", "NUL"}:
        return True
    return len(base) == 4 and base[:3] in {"COM", "LPT"} and base[3] in "123456789"


def _within(child: Path, parent: Path) -> bool:
    try:
        child.resolve().relative_to(parent.resolve())
        return True
    except ValueError:
        return False


def output_guard(path_text: str, protected_roots: list[Path] | tuple[Path, ...] = ()) -> Path:
    if not isinstance(path_text, str) or not path_text or path_text == "-":
        fail("output_invalid", "output must be a new file path")
    raw = Path(path_text)
    if str(raw) in ("", ".") or raw.name in ("", ".", ".."):
        fail("output_invalid", "invalid output path")
    for part in raw.parts:
        if part not in ("/", "\\") and _reserved_name(part):
            fail("output_reserved_name", "reserved output device name")
    if os.path.lexists(str(raw)):
        fail("output_exists", "refusing to overwrite existing or symlink output")
    probe = raw.absolute()
    current = Path(probe.anchor) if probe.anchor else Path()
    for part in probe.parts[len(current.parts) if current.anchor else 0 :]:
        current = current / part
        if os.path.islink(str(current)):
            fail("output_symlink", "refusing symlink output or ancestor")
        if current.exists() and current != probe and not current.is_dir():
            fail("output_parent_invalid", "output ancestor is not a directory")
    if not raw.parent.is_dir():
        fail("output_parent_missing", "output parent directory missing")
    resolved = raw.absolute().resolve()
    for root in protected_roots:
        if root is not None and _within(resolved, Path(root)):
            fail("output_protected_tree", "refusing output inside protected tree")
    return raw


def write_json_new(path: Path, obj: Any) -> None:
    text = json.dumps(obj, ensure_ascii=True, indent=2, sort_keys=True) + "\n"
    try:
        fd = os.open(str(path), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
    except FileExistsError:
        fail("output_exists", "refusing to overwrite existing output")
    with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as handle:
        handle.write(text)


def build_info(binary: Path) -> dict[str, Any]:
    if not binary.is_file():
        fail("binary_not_found", "xref binary not found")
    result = subprocess.run(
        [str(binary), "build-info"],
        capture_output=True,
        text=True,
        timeout=30,
        encoding="utf-8",
        errors="replace",
    )
    if result.returncode != 0:
        fail("binary_identity_mismatch", "xref build-info failed")
    info: dict[str, Any] = {}
    for line in result.stdout.splitlines():
        if ":" in line:
            key, value = line.split(":", 1)
            info[key.strip()] = value.strip()
    if info.get("dirty") != "false":
        fail("binary_not_clean", "xref binary build-info dirty is not false")
    try:
        info["index_format"] = int(info.get("index_format", ""))
    except ValueError:
        fail("binary_identity_mismatch", "xref build-info index_format invalid")
    if info["index_format"] != 22:
        fail("binary_identity_mismatch", "xref index_format must be 22")
    if not re.fullmatch(r"[0-9a-f]{40}", info.get("commit", "")):
        fail("binary_identity_mismatch", "xref build-info commit invalid")
    if not info.get("version"):
        fail("binary_identity_mismatch", "xref build-info version missing")
    return info


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def http_json(port: int, target: str, timeout: float) -> tuple[int, Any, bytes]:
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        conn.request("GET", target, headers={"Accept": "application/json", "Connection": "close"})
        response = conn.getresponse()
        data = response.read()
        status = response.status
    finally:
        conn.close()
    try:
        payload = json.loads(data.decode("utf-8"))
    except Exception:
        payload = None
    return status, payload, data


def write_fixture_repo(root: Path) -> None:
    src = root / "src"
    src.mkdir(parents=True, exist_ok=True)
    for index in range(4):
        lines = [
            f"int helper_{index:04d}(int x) {{ return x + {index + 1}; }}",
            f"int caller_{index:04d}(int x) {{ return helper_{index:04d}(x) + 2; }}",
            f"int caller2_{index:04d}(int x) {{ return helper_{index:04d}(x) + 3; }}",
            f"int use_many_{index:04d}(int x) {{ return helper_{index:04d}(x) + caller_{index:04d}(x); }}",
            f'const char *unique_marker_{index:04d} = "unique_tok_{index:04d}";',
        ]
        for n in range(6):
            lines.append(
                f"int worker_{index:04d}_{n:02d}(int x) {{ return x + {n}; }} "
                f"/* hot_signal_{index:04d}_{n:02d} */"
            )
        lines.append(f'const char *hot_marker_{index:04d} = "hot_signal";')
        (src / f"file_{index:04d}.c").write_bytes(("\n".join(lines) + "\n").encode("utf-8"))


def git(root: Path, *args: str) -> str:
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


def prepare_fixture(binary: Path, work: Path) -> tuple[Path, Path, str, str]:
    repo = work / "repo"
    index = work / "index"
    repo.mkdir()
    write_fixture_repo(repo)
    git(repo, "init", "-q")
    git(repo, "config", "user.email", "pool-stress@example.invalid")
    git(repo, "config", "user.name", "Pool Stress Fixture")
    git(repo, "config", "core.autocrlf", "false")
    git(repo, "config", "core.precomposeunicode", "false")
    git(repo, "add", "-A")
    git(repo, "commit", "-q", "-m", "pool stress fixture")
    commit = git(repo, "rev-parse", "HEAD")
    if not re.fullmatch(r"[0-9a-f]{40}", commit):
        fail("fixture_git_failed", "fixture HEAD commit invalid")
    indexed = subprocess.run(
        [str(binary), "index", str(repo), "-o", str(index)],
        capture_output=True,
        text=True,
        timeout=120,
        encoding="utf-8",
        errors="replace",
    )
    if indexed.returncode != 0:
        fail("fixture_index_failed", "xref index failed")
    pin = (index / "CURRENT").read_text(encoding="utf-8").strip()
    if not pin:
        fail("fixture_index_failed", "CURRENT pin empty")
    return repo, index, pin, commit


def raw_git_blob(repo: Path, commit: str, rel: str) -> bytes:
    result = subprocess.run(
        ["git", "-C", str(repo), "cat-file", "blob", f"{commit}:{rel}"],
        capture_output=True,
        timeout=30,
    )
    if result.returncode != 0:
        fail("fixture_git_failed", "git cat-file blob failed for oracle")
    return result.stdout


def _utf16_col(line: str, byte_col: int) -> int:
    prefix = line.encode("utf-8")[:byte_col].decode("utf-8")
    return len(prefix.encode("utf-16-le")) // 2


def compute_expected_responses(
    repo: Path, commit: str, pin: str
) -> tuple[dict[str, Any], dict[str, Any]]:
    """Independent oracle from frozen Git raw blobs (never calls HTTP)."""
    query = SEARCH_QUERY.encode("utf-8")
    ordered_hits: list[dict[str, Any]] = []
    total_matches = 0
    files_with_matches = 0
    expected_files: dict[str, Any] = {}
    scan_limit = 5
    for rel in sorted(FILE_PATHS):
        raw = raw_git_blob(repo, commit, rel)
        text = raw.decode("utf-8")
        all_lines = text.split("\n")
        # Exact fixed file-window response for [1,5): lines[1:5].
        expected_files[rel] = {
            "snapshot_id": pin,
            "path": rel,
            "lang": "c",
            "encoding": "utf-8-lossy",
            "start_line": 1,
            "end_line": 5,
            "total_lines": len(all_lines),
            "lines": all_lines[1:5],
        }
        file_matches = 0
        offset = 0
        line_start = 0
        for line_index, line in enumerate(all_lines):
            line_bytes = line.encode("utf-8")
            search_from = 0
            while True:
                byte_col = line_bytes.find(query, search_from)
                if byte_col < 0:
                    break
                file_matches += 1
                total_matches += 1
                start_byte = line_start + byte_col
                end_byte = start_byte + len(query)
                start_char = _utf16_col(line, byte_col)
                end_char = _utf16_col(line, byte_col + len(query))
                ordered_hits.append(
                    {
                        "path": rel,
                        "kind": "match",
                        "text": line,
                        "start_byte": start_byte,
                        "end_byte": end_byte,
                        "start_line": line_index,
                        "start_character": start_char,
                        "end_line": line_index,
                        "end_character": end_char,
                        "highlight_start": start_char,
                        "highlight_end": end_char,
                    }
                )
                search_from = byte_col + len(query)
            line_start += len(line_bytes) + (1 if line_index < len(all_lines) - 1 else 0)
            offset = line_start
        if file_matches:
            files_with_matches += 1
    del offset
    if total_matches <= scan_limit:
        fail("fixture_git_failed", "fixed fixture must exceed search page limit")
    # Fixed public search page: first scan_limit ordered raw-blob hits.
    want = scan_limit + 1
    scanned = 0
    seen = 0
    for rel in sorted(FILE_PATHS):
        raw = raw_git_blob(repo, commit, rel)
        matches_in_file = raw.count(query)
        scanned += 1
        seen += matches_in_file
        if seen >= want:
            break
    expected_search = {
        "snapshot_id": pin,
        "hits": ordered_hits[:scan_limit],
        "next_offset": scan_limit,
        "complete": False,
        "truncated": True,
        "candidate_files": files_with_matches,
        "scanned_files": scanned,
        "full_scan": False,
    }
    return expected_search, expected_files


def response_matches_expected(actual: Any, expected: dict[str, Any]) -> bool:
    """Exact full-field/ordered-oracle response comparison (no partial checks)."""
    return isinstance(actual, dict) and actual == expected


def child_affinity(workers: int):
    if workers <= 0 or os.name == "nt" or not hasattr(os, "sched_setaffinity"):
        return None, None
    try:
        available = sorted(os.sched_getaffinity(0))
    except OSError:
        return None, None
    if len(available) < workers:
        fail("workers_unavailable", "requested worker affinity exceeds available CPUs")
    selected = set(available[:workers])

    def apply() -> None:
        os.sched_setaffinity(0, selected)

    return apply, selected


def start_server(binary: Path, repo: Path, index: Path, port: int, workers: int, log_dir: Path):
    preexec, _ = child_affinity(workers)
    stdout_path = log_dir / "serve.stdout.log"
    stderr_path = log_dir / "serve.stderr.log"
    out = stdout_path.open("wb")
    err = stderr_path.open("wb")
    command = [
        str(binary),
        "serve",
        "-i",
        str(index),
        "-r",
        str(repo),
        "--port",
        str(port),
        "--bind",
        "127.0.0.1",
    ]
    try:
        proc = subprocess.Popen(
            command,
            stdin=subprocess.DEVNULL,
            stdout=out,
            stderr=err,
            preexec_fn=preexec if preexec is not None else None,
        )
    except OSError:
        out.close()
        err.close()
        fail("server_start_failed", "failed to start xref serve")
    return proc, (out, err)


def stop_server(proc: subprocess.Popen[bytes] | None, handles) -> None:
    if proc is not None:
        try:
            proc.terminate()
            proc.wait(timeout=5)
        except Exception:
            try:
                proc.kill()
                proc.wait(timeout=5)
            except Exception:
                pass
    for handle in handles or ():
        try:
            handle.close()
        except Exception:
            pass


def wait_health(port: int, proc: subprocess.Popen[bytes], expected_workers: int, timeout: float) -> dict[str, Any]:
    deadline = time.monotonic() + timeout
    last_error = "unavailable"
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            fail("server_exited", "xref serve exited before health check")
        try:
            status, payload, _ = http_json(port, "/api/v1/health", 2.0)
            if status == 200 and isinstance(payload, dict):
                workers = payload.get("workers")
                if isinstance(workers, int) and workers >= 1:
                    if expected_workers > 0 and workers != expected_workers:
                        fail("worker_affinity_mismatch", "observed workers differs from pinned worker count")
                    return payload
                last_error = "health workers invalid"
        except Exception:
            last_error = "health request failed"
        time.sleep(0.05)
    fail("server_timeout", f"server health timed out ({last_error})")


def admission_subset(health: dict[str, Any]) -> dict[str, int]:
    raw = health.get("admission")
    if not isinstance(raw, dict):
        fail("health_invalid", "health admission object missing")
    out: dict[str, int] = {}
    for key in sorted(ADMISSION_KEYS):
        value = raw.get(key)
        if not isinstance(value, int) or isinstance(value, bool) or value < 0:
            fail("health_invalid", f"health admission field invalid: {key}")
        out[key] = value
    return out


def run_requests(
    port: int,
    pin: str,
    search_threads: int,
    file_threads: int,
    requests_per_thread: int,
    timeout: float,
    expected_search: dict[str, Any],
    expected_files: dict[str, Any],
) -> dict[str, Any]:
    total_threads = search_threads + file_threads
    barrier = threading.Barrier(total_threads)
    lock = threading.Lock()
    counts = {
        "status_200": 0,
        "status_500": 0,
        "status_503": 0,
        "status_other": 0,
        "exceptions": 0,
        "no_idle_connection": 0,
        "typed_internal_other": 0,
        "oracle_ok": 0,
        "oracle_fail": 0,
    }
    def record(status: int, payload: Any) -> None:
        with lock:
            if status == 200:
                counts["status_200"] += 1
            elif status == 500:
                counts["status_500"] += 1
                if isinstance(payload, dict) and payload.get("code") == "internal":
                    if payload.get("error") == "no idle connection":
                        counts["no_idle_connection"] += 1
                    else:
                        counts["typed_internal_other"] += 1
            elif status == 503:
                counts["status_503"] += 1
            else:
                counts["status_other"] += 1

    def record_oracle(ok: bool) -> None:
        with lock:
            counts["oracle_ok" if ok else "oracle_fail"] += 1

    def worker(kind: str, worker_index: int) -> None:
        try:
            barrier.wait(timeout=30)
        except threading.BrokenBarrierError:
            with lock:
                counts["exceptions"] += 1
            return
        for request_index in range(requests_per_thread):
            try:
                if kind == "search":
                    target = "/api/v1/search?" + urllib.parse.urlencode(
                        {"q": SEARCH_QUERY, "limit": 5, "snapshot_id": pin}
                    )
                else:
                    rel = FILE_PATHS[(worker_index + request_index) % 4]
                    target = "/api/v1/file?" + urllib.parse.urlencode(
                        {
                            "path": rel,
                            "start_line": 1,
                            "end_line": 5,
                            "snapshot_id": pin,
                        }
                    )
                status, payload, _ = http_json(port, target, timeout)
                record(status, payload)
                if status == 200:
                    expected = expected_search if kind == "search" else expected_files[rel]
                    record_oracle(response_matches_expected(payload, expected))
            except Exception:
                with lock:
                    counts["exceptions"] += 1

    threads: list[threading.Thread] = []
    for index in range(search_threads):
        threads.append(threading.Thread(target=worker, args=("search", index), daemon=True))
    for index in range(file_threads):
        threads.append(threading.Thread(target=worker, args=("file", index), daemon=True))
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(timeout=60 + requests_per_thread * timeout)
        if thread.is_alive():
            fail("stress_timeout", "stress worker did not finish")
    expected_total = total_threads * requests_per_thread
    return {
        "expected_total": expected_total,
        "search_requests": search_threads * requests_per_thread,
        "file_requests": file_threads * requests_per_thread,
        **counts,
    }


def evaluate(
    before: dict[str, int],
    after: dict[str, int],
    http: dict[str, Any],
    observed_workers: int,
) -> dict[str, bool]:
    total = int(http["expected_total"])
    conservation = (
        after["queue_entries_total"] - before["queue_entries_total"] == total
        and after["queue_acquired_total"] - before["queue_acquired_total"] == total
        and after["queue_timeouts_total"] == before["queue_timeouts_total"]
        and after["queue_cancelled_total"] == before["queue_cancelled_total"]
        and after["queue_closed_total"] == before["queue_closed_total"]
        and after["executions_started_total"] - before["executions_started_total"] == total
        and after["executions_finished_total"] - before["executions_finished_total"] == total
        and after["executions_succeeded_total"] - before["executions_succeeded_total"] == total
        and after["executions_errored_total"] == before["executions_errored_total"]
        and after["executions_panicked_total"] == before["executions_panicked_total"]
    )
    return {
        "all_http_200": http["status_200"] == total,
        "no_http_500": http["status_500"] == 0,
        "no_no_idle_connection": http["no_idle_connection"] == 0,
        "no_other_status": http["status_503"] == 0 and http["status_other"] == 0,
        "no_exceptions": http["exceptions"] == 0,
        "oracle_all_ok": http["oracle_ok"] == total and http["oracle_fail"] == 0,
        "zero_never_started": after["executions_never_started_total"] == before["executions_never_started_total"] == 0,
        "zero_queue_timeout": after["queue_timeouts_total"] == 0,
        "zero_cancel_closed": after["queue_cancelled_total"] == 0 and after["queue_closed_total"] == 0,
        "zero_panic_or_error": after["executions_panicked_total"] == 0 and after["executions_errored_total"] == 0,
        "admission_conserved": conservation,
        "idle_at_end": after["executing_now"] == 0 and after["in_flight_now"] == 0 and after["waiting_now"] == 0,
        "permits_restored": after["available_permits"] == observed_workers,
    }


def redaction_self_check(report: dict[str, Any], forbidden: list[str]) -> dict[str, Any]:
    text = json.dumps(report, ensure_ascii=False, sort_keys=True)
    leaked = [marker for marker in forbidden if marker and len(marker) >= 4 and marker in text]
    if leaked:
        fail("redaction_self_check_failed", "public report contains private marker(s)")
    return {"self_check_ok": True, "private_markers_checked": len(forbidden)}


def run(args: argparse.Namespace) -> tuple[dict[str, Any], int]:
    binary = Path(args.binary or os.environ.get("XREF_BIN", ""))
    if not str(binary):
        fail("binary_not_found", "--binary or XREF_BIN is required")
    binary = binary.resolve()
    if not binary.is_file():
        fail("binary_not_found", "xref binary not found")
    actual_sha = sha256_file(binary)
    if args.expect_sha256 and actual_sha != args.expect_sha256:
        fail("binary_identity_mismatch", "binary sha256 differs from expected")
    info = build_info(binary)
    if args.expect_commit and info["commit"] != args.expect_commit:
        fail("binary_identity_mismatch", "binary commit differs from expected")
    if args.search_threads < 1 or args.file_threads < 1 or args.requests_per_thread < 1:
        fail("arguments_invalid", "thread and request counts must be positive")
    if args.workers < 0:
        fail("arguments_invalid", "workers must be >= 0")
    if args.workers > 0 and os.name != "nt" and hasattr(os, "sched_setaffinity"):
        try:
            available = sorted(os.sched_getaffinity(0))
        except OSError:
            available = []
        if len(available) < args.workers:
            fail("workers_unavailable", "requested worker affinity exceeds available CPUs")

    protected_roots = [Path.cwd().resolve()]
    out_path = output_guard(args.out, protected_roots)
    work = Path(tempfile.mkdtemp(prefix="openxref-173-stress-"))
    proc: subprocess.Popen[bytes] | None = None
    handles = None
    try:
        # Output must stay outside the temporary fixture/index/work tree.
        if _within(out_path, work):
            fail("output_protected_tree", "refusing output inside temporary work tree")
        repo, index, pin, commit = prepare_fixture(binary, work)
        expected_search, expected_files = compute_expected_responses(repo, commit, pin)
        port = free_port()
        proc, handles = start_server(binary, repo, index, port, args.workers, work)
        health_before = wait_health(
            port, proc, args.workers if args.workers > 0 else 0, args.timeout + 5
        )
        observed_workers = int(health_before["workers"])
        before = admission_subset(health_before)
        if (
            any(value != 0 for key, value in before.items() if key != "available_permits")
            or before["available_permits"] != observed_workers
        ):
            fail("health_not_idle_before", "server admission counters not idle before stress")
        http_counts = run_requests(
            port,
            pin,
            args.search_threads,
            args.file_threads,
            args.requests_per_thread,
            args.timeout,
            expected_search,
            expected_files,
        )
        status, health_after_raw, _ = http_json(port, "/api/v1/health", args.timeout)
        if status != 200 or not isinstance(health_after_raw, dict):
            fail("health_invalid", "post-stress health check failed")
        after = admission_subset(health_after_raw)
        evaluation = evaluate(before, after, http_counts, observed_workers)
        passed = all(evaluation.values())
        public_info = {
            "commit": info["commit"],
            "version": info["version"],
            "index_format": info["index_format"],
            "dirty": info["dirty"],
            "binary_sha256": actual_sha,
        }
        public_http = {
            "total_requests": http_counts["expected_total"],
            "search_requests": http_counts["search_requests"],
            "file_requests": http_counts["file_requests"],
            "status_200": http_counts["status_200"],
            "status_500": http_counts["status_500"],
            "status_503": http_counts["status_503"],
            "status_other": http_counts["status_other"],
            "exceptions": http_counts["exceptions"],
            "no_idle_connection_500": http_counts["no_idle_connection"],
            "typed_internal_other_500": http_counts["typed_internal_other"],
            "oracle_ok": http_counts["oracle_ok"],
            "oracle_fail": http_counts["oracle_fail"],
            "retries": 0,
        }
        report: dict[str, Any] = {
            "schema": SCHEMA,
            "schema_version": 1,
            "tool": TOOL,
            "tool_sha256": tool_sha256(),
            "status": "passed" if passed else "failed",
            "binary": public_info,
            "workers": {
                "requested_affinity_workers": args.workers if args.workers > 0 else None,
                "observed_health_workers": observed_workers,
                "affinity_pinned": bool(args.workers > 0 and os.name != "nt" and hasattr(os, "sched_setaffinity")),
            },
            "workload": {
                "fixture_files": 4,
                "single_generation": True,
                "search_threads": args.search_threads,
                "file_threads": args.file_threads,
                "requests_per_thread": args.requests_per_thread,
                "barrier_start": True,
                "search_query_class": "high_frequency_literal",
                "search_limit": 5,
                "file_window_start_line": 1,
                "file_window_end_line": 5,
                "file_window_returned_lines": 4,
                "oracle_kind": "independent_raw_git_blob_exact_response",
            },
            "http": public_http,
            "admission_before": before,
            "admission_after": after,
            "evaluation": evaluation,
            "limitations": list(PUBLIC_LIMITATIONS),
        }
        forbidden = [
            pin,
            str(binary),
            str(repo),
            str(index),
            str(work),
            SEARCH_QUERY,
            *FILE_PATHS,
            "hot_signal",
            "unique_tok_",
        ]
        report["redaction"] = redaction_self_check(report, forbidden)
        # Final strict key check before writing.
        if set(report) != PUBLIC_TOP_KEYS:
            fail("report_schema_invalid", "public report top-level key mismatch")
        write_json_new(out_path, report)
        return report, 0 if passed else 1
    finally:
        stop_server(proc, handles)
        shutil.rmtree(work, ignore_errors=True)


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default=os.environ.get("XREF_BIN", ""))
    parser.add_argument("--workers", type=int, default=DEFAULT_WORKERS)
    parser.add_argument("--search-threads", type=int, default=DEFAULT_SEARCH_THREADS)
    parser.add_argument("--file-threads", type=int, default=DEFAULT_FILE_THREADS)
    parser.add_argument(
        "--requests-per-thread", type=int, default=DEFAULT_REQUESTS_PER_THREAD
    )
    parser.add_argument("--timeout", type=float, default=10.0)
    parser.add_argument("--out", required=True)
    parser.add_argument("--expect-commit", default="")
    parser.add_argument("--expect-sha256", default="")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    try:
        args = parse_args(argv)
        report, code = run(args)
        summary = {
            "ok": code == 0,
            "schema": report["schema"],
            "status": report["status"],
            "total_requests": report["http"]["total_requests"],
            "status_200": report["http"]["status_200"],
            "status_500": report["http"]["status_500"],
            "no_idle_connection_500": report["http"]["no_idle_connection_500"],
            "executions_never_started_total": report["admission_after"][
                "executions_never_started_total"
            ],
        }
        sys.stdout.write(json.dumps(summary, ensure_ascii=True, sort_keys=True) + "\n")
        return code
    except StressError as exc:
        sys.stdout.write(
            json.dumps(
                {"ok": False, "status": "failed", "schema": SCHEMA, "error": {"code": exc.code, "message": exc.message}},
                ensure_ascii=True,
                sort_keys=True,
            )
            + "\n"
        )
        return 2 if exc.code.startswith("output_") else 1
    except Exception as exc:
        sys.stdout.write(
            json.dumps(
                {"ok": False, "status": "failed", "schema": SCHEMA, "error": {"code": "internal_error", "message": type(exc).__name__}},
                ensure_ascii=True,
                sort_keys=True,
            )
            + "\n"
        )
        return 1


if __name__ == "__main__":
    sys.exit(main())
