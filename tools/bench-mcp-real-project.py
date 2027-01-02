#!/usr/bin/env python3
"""Real public-project fixed-snapshot Agent/MCP reading workflow benchmark (#160).

Runs seven frozen real-code reading tasks through the official MCP Python SDK
1.27.0 real stdio client (mcp.client.stdio.stdio_client + ClientSession) against
a real loopback `xref serve --snapshot` and real `xref mcp` child processes over
the pinned public Linux v6.12 kernel/sched seven-file slice. Expected truth is
derived independently from raw pinned Git blobs / raw pinned rt.c, never from
the MCP/API output under test. Source/doc content is treated as data only.
Output is a new report target or stdout; existing files are never overwritten.
"""

from __future__ import annotations

import argparse
import asyncio
import errno
import hashlib
import http.client
import http.server
import importlib.metadata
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
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
SCRIPT_PATH = Path(__file__).resolve()
TASKS_PATH = TOOLS / "real-project-mcp-workflow.tasks.json"
CORPUS_MANIFEST_PATH = ROOT / "docs" / "data" / "linux-v6.12-sched.manifest.json"
VERIFY_SDK_PATH = TOOLS / "verify_mcp_sdk_interop.py"
SCHEMA = "openxref-mcp-real-project-workflow-benchmark-v1"
EXPECTED_MCP_VERSION = "1.27.0"
TASK_IDS = [
    "prefix_location_file_refs_chain",
    "ambiguous_conditional_definitions",
    "full_text_search_and_context_batch",
    "stored_relationships_l1_absence",
    "no_hit_unresolved_and_prefix_empty",
    "declaration_definition_l1_gap",
    "wrong_pin_dirty_and_generation_isolation",
]
# Frozen expected HTTP request count (== official SDK tool call count; each tool
# call is a single fixed loopback GET/POST, no preflight/retry/auto-paging).
EXPECTED_HTTP_REQUESTS = {
    "prefix_location_file_refs_chain": 7,
    "ambiguous_conditional_definitions": 4,
    "full_text_search_and_context_batch": 4,
    "stored_relationships_l1_absence": 3,
    "no_hit_unresolved_and_prefix_empty": 3,
    "declaration_definition_l1_gap": 6,
    "wrong_pin_dirty_and_generation_isolation": 11,
}
# Direct HTTP validation traffic (never mixed into task HTTP request totals).
EXPECTED_VALIDATION_REQUESTS = {
    "prefix_location_file_refs_chain": {"a": 7, "b": 0},
    "ambiguous_conditional_definitions": {"a": 4, "b": 0},
    "full_text_search_and_context_batch": {"a": 4, "b": 0},
    "stored_relationships_l1_absence": {"a": 3, "b": 0},
    "no_hit_unresolved_and_prefix_empty": {"a": 3, "b": 0},
    "declaration_definition_l1_gap": {"a": 6, "b": 0},
    "wrong_pin_dirty_and_generation_isolation": {"a": 8, "b": 3},
}
EXPECTED_TOOL_NAMES = sorted([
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
])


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


def min_median_max(values: list[float]) -> dict[str, Any]:
    rounded = [round(float(v), 3) for v in values]
    return {
        "samples": rounded,
        "min_ms": min(rounded),
        "median_ms": round(median_value(rounded), 3),
        "max_ms": max(rounded),
    }


def run_checked(command: str | list[str], args: list[str] | None = None, cwd: Path | None = None, env: dict[str, str] | None = None, timeout: float = 180.0) -> str:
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
        fail("command_timeout", f"command timed out: {' '.join(argv)}", {"stdout": str(exc.stdout)[-1000:], "stderr": str(exc.stderr)[-1000:]})
    if result.returncode != 0:
        fail("command_failed", f"command failed ({result.returncode}): {' '.join(argv)}", {"stdout": result.stdout[-2000:], "stderr": result.stderr[-2000:]})
    return result.stdout.strip()


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default=os.environ.get("XREF_BIN") or str(ROOT / "target" / "release" / ("xref.exe" if os.name == "nt" else "xref")))
    parser.add_argument("--corpus", default="", help="directory containing the pinned 7-file A slice plus real kernel/sched/rt.c (or use --fetch)")
    parser.add_argument("--fetch", action="store_true", help="download pinned real files from raw.githubusercontent.com")
    parser.add_argument("--out", default="-", help="new report target (refuses existing) or - for stdout")
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--warmup", type=int, default=1)
    parser.add_argument("--timeout", type=float, default=30.0)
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
# stdio tee wrapper mode used as the SDK-spawned child to measure raw MCP
# protocol bytes while transparently relaying binary stdin/stdout to xref mcp.
# ---------------------------------------------------------------------------

def run_stdio_tee(argv: list[str]) -> int:
    if len(argv) < 5:
        sys.stderr.write("stdio-tee requires LOG_DIR BINARY mcp --backend URL\n")
        return 2
    log_dir = Path(argv[1])
    command = argv[2:]
    log_dir.mkdir(parents=True, exist_ok=True)
    in_fd = os.open(str(log_dir / "stdio_in.bin"), os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
    out_fd = os.open(str(log_dir / "stdio_out.bin"), os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
    child = subprocess.Popen(
        command,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=None,
        cwd=str(ROOT),
    )

    def pump_in() -> None:
        try:
            while True:
                chunk = os.read(0, 65536)
                if not chunk:
                    break
                os.write(in_fd, chunk)
                child.stdin.write(chunk)
                child.stdin.flush()
        except (BrokenPipeError, OSError):
            pass
        finally:
            try:
                child.stdin.close()
            except OSError:
                pass

    def pump_out() -> None:
        try:
            while True:
                chunk = os.read(child.stdout.fileno(), 65536)
                if not chunk:
                    break
                os.write(out_fd, chunk)
                written = 0
                while written < len(chunk):
                    written += os.write(1, chunk[written:])
        except (BrokenPipeError, OSError):
            pass
        finally:
            try:
                os.close(out_fd)
            except OSError:
                pass
            try:
                os.close(in_fd)
            except OSError:
                pass

    t_in = threading.Thread(target=pump_in, daemon=True)
    t_out = threading.Thread(target=pump_out, daemon=True)
    t_in.start()
    t_out.start()
    rc = child.wait()
    t_out.join(timeout=3)
    return rc


# ---------------------------------------------------------------------------
# Recording HTTP proxy for real xref mcp backend traffic.
# ---------------------------------------------------------------------------

class RecordingProxy:
    def __init__(self, target_url: str, timeout: float):
        parsed = urllib.parse.urlsplit(target_url)
        if parsed.hostname != "127.0.0.1":
            fail("fixture_error", "proxy target must be loopback")
        self.target_host = parsed.hostname
        self.target_port = int(parsed.port)
        self.timeout = timeout
        self.requests: list[dict[str, Any]] = []
        self._lock = threading.Lock()
        proxy = self

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, fmt: str, *args: Any) -> None:
                pass

            def _send_committed(self, status: int, content_type: str, payload: bytes) -> None:
                try:
                    self.send_response(status)
                    self.send_header("Content-Type", content_type)
                    self.send_header("Content-Length", str(len(payload)))
                    self.send_header("Connection", "close")
                    self.end_headers()
                    self.wfile.write(payload)
                finally:
                    self.close_connection = True

            def _handle(self) -> None:
                length = int(self.headers.get("Content-Length", "0") or "0")
                body = self.rfile.read(length) if length else b""
                record = {
                    "method": self.command,
                    "path": self.path,
                    "request_body_bytes": len(body),
                    "status": None,
                    "response_body_bytes": 0,
                    "content_type": self.headers.get("Content-Type"),
                }
                try:
                    conn = http.client.HTTPConnection(proxy.target_host, proxy.target_port, timeout=proxy.timeout)
                    headers = {}
                    if self.headers.get("Content-Type"):
                        headers["Content-Type"] = self.headers["Content-Type"]
                    headers["Accept"] = "application/json"
                    conn.request(self.command, self.path, body=body if body else None, headers=headers)
                    response = conn.getresponse()
                    data = response.read()
                    conn.close()
                except Exception as exc:
                    record["status"] = 502
                    payload = json.dumps({"error": f"proxy forwarding failed: {exc}", "code": "internal", "retryable": False}).encode("utf-8")
                    record["response_body_bytes"] = len(payload)
                    record["content_type"] = "application/json"
                    # Commit finalized metadata before sending any response bytes so a
                    # client that has received the full typed 502 body and immediately
                    # calls snapshot() always observes this request exactly once.
                    proxy._commit(record)
                    self._send_committed(502, record["content_type"], payload)
                    return
                record["status"] = response.status
                record["response_body_bytes"] = len(data)
                record["content_type"] = response.getheader("Content-Type") or "application/json"
                # Commit finalized metadata before sending any response bytes so a
                # client that has received the full backend response and immediately
                # calls snapshot() always observes this request exactly once.
                proxy._commit(record)
                self._send_committed(response.status, record["content_type"], data)

            def do_GET(self) -> None:  # noqa: N802
                self._handle()

            def do_POST(self) -> None:  # noqa: N802
                self._handle()

        self.httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.httpd.daemon_threads = True
        self.port = int(self.httpd.server_address[1])
        self.url = f"http://127.0.0.1:{self.port}"
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
        self.thread.start()

    def _commit(self, record: dict[str, Any]) -> None:
        with self._lock:
            self.requests.append(record)

    def snapshot(self) -> list[dict[str, Any]]:
        with self._lock:
            return [dict(x) for x in self.requests]

    def stop(self) -> None:
        try:
            self.httpd.shutdown()
        finally:
            try:
                self.httpd.server_close()
            finally:
                self.thread.join(timeout=5)


class DirectHttpRecorder:
    def __init__(self, server_url: str, timeout: float):
        self.server_url = server_url
        self.timeout = timeout
        self.requests: list[dict[str, Any]] = []

    def request(self, method: str, path: str, body: bytes | None = None, content_type: str | None = None) -> tuple[int, Any]:
        url = self.server_url + path
        headers = {"Accept": "application/json"}
        if content_type:
            headers["Content-Type"] = content_type
        req = urllib.request.Request(url, data=body, headers=headers, method=method)
        status = 0
        raw = b""
        try:
            with urllib.request.urlopen(req, timeout=self.timeout) as resp:
                status = resp.status
                raw = resp.read()
        except urllib.error.HTTPError as exc:
            status = exc.code
            raw = exc.read()
        rec = {
            "method": method,
            "path": path,
            "status": status,
            "request_body_bytes": len(body or b""),
            "response_body_bytes": len(raw),
        }
        self.requests.append(rec)
        try:
            parsed = json.loads(raw.decode("utf-8")) if raw else None
        except Exception:
            parsed = raw.decode("utf-8", errors="replace")
        return status, parsed

    def get(self, path: str) -> tuple[int, Any]:
        return self.request("GET", path)

    def post_json(self, path: str, payload: Any) -> tuple[int, Any]:
        body = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        return self.request("POST", path, body, "application/json")

    def snapshot_since(self, before: int) -> dict[str, Any]:
        items = self.requests[before:]
        return {
            "requests": len(items),
            "request_body_bytes": sum(i["request_body_bytes"] for i in items),
            "response_body_bytes": sum(i["response_body_bytes"] for i in items),
            "exchanges": items,
        }


def url_query(params: list[tuple[str, Any]]) -> str:
    return urllib.parse.urlencode([(k, str(v)) for k, v in params], quote_via=urllib.parse.quote)


# ---------------------------------------------------------------------------
# Corpus capture / truth verification.
# ---------------------------------------------------------------------------

def fetch_bytes(url: str) -> bytes:
    last: Exception | None = None
    for attempt in range(3):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": "openxref-mcp-real-project-benchmark/1"})
            with urllib.request.urlopen(req, timeout=60) as resp:
                return resp.read()
        except Exception as exc:
            last = exc
            time.sleep(0.2 * (attempt + 1))
    fail("corpus_fetch_failed", f"failed to fetch {url}: {last}")


def load_corpus(args: argparse.Namespace, tasks_doc: dict[str, Any], corpus_manifest: dict[str, Any], work_dir: Path) -> dict[str, bytes]:
    expected = []
    for entry in corpus_manifest["corpus"]["files"]:
        expected.append(entry)
    expected.append(tasks_doc["corpus"]["generation_b_extra_file"])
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
                fail("corpus_missing_file", f"missing pinned corpus file: {local}")
            data = local.read_bytes()
        if len(data) != entry["bytes"] or sha256_bytes(data) != entry["sha256"] or git_blob_sha1(data) != entry["git_blob_sha1"]:
            fail("corpus_hash_mismatch", f"{rel}: bytes/sha256/git-blob-sha1 do not match pinned manifest")
        files[rel] = data
    return files


def create_capture_repo(work_dir: Path, files: dict[str, bytes], name: str, capture_commit: str | None = None) -> tuple[Path, str]:
    repo = work_dir / name
    repo.mkdir(parents=True)
    for rel, data in files.items():
        dest = repo.joinpath(*rel.split("/"))
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(data)
    run_checked("git", ["init", "-q"], cwd=repo)
    run_checked("git", ["config", "user.name", "OpenXref MCP Real Project Benchmark"], cwd=repo)
    run_checked("git", ["config", "user.email", "mcp-real-bench@example.test"], cwd=repo)
    run_checked("git", ["config", "core.autocrlf", "false"], cwd=repo)
    run_checked("git", ["config", "commit.gpgsign", "false"], cwd=repo)
    run_checked("git", ["add", "-A"], cwd=repo)
    run_checked(
        "git",
        ["commit", "-q", "-m", "pinned real Linux v6.12 kernel/sched slice"],
        cwd=repo,
        env={"GIT_AUTHOR_DATE": "2025-12-31T00:00:00Z", "GIT_COMMITTER_DATE": "2025-12-31T00:00:00Z"},
    )
    commit = run_checked("git", ["rev-parse", "HEAD"], cwd=repo)
    if capture_commit and commit != capture_commit:
        # Capture commit can differ across git versions only if metadata differs; record actual.
        pass
    return repo, commit


def git_show(repo: Path, commit: str, rel: str) -> bytes:
    result = subprocess.run(["git", "-C", str(repo), "show", f"{commit}:{rel}"], capture_output=True, timeout=60)
    if result.returncode != 0:
        fail("git_show_failed", f"git show {commit}:{rel} failed: {result.stderr.decode(errors='replace')}")
    return result.stdout


def line_record(data: bytes, line0: int) -> dict[str, Any]:
    lines = data.split(b"\n")
    if line0 < 0 or line0 >= len(lines):
        fail("truth_mismatch", f"line0 {line0} out of range")
    raw = lines[line0]
    text = raw.decode("utf-8")
    start = sum(len(x) + 1 for x in lines[:line0])
    return {"text": text, "sha256": sha256_bytes(raw), "start_byte": start, "end_byte": start + len(raw), "lines": lines}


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


def verify_frozen_truth(tasks_doc: dict[str, Any], blobs_a: dict[str, bytes], rt_blob: bytes, corpus_manifest: dict[str, Any]) -> None:
    def require(cond: bool, msg: str, details: Any = None) -> None:
        if not cond:
            fail("truth_mismatch", msg, details)

    corpus = tasks_doc["corpus"]
    mc = corpus_manifest["corpus"]
    require(corpus["commit"] == mc["commit"] and corpus["file_count"] == len(mc["files"]), "task manifest corpus differs from pinned manifest")
    require(corpus["digest_sha256"] == mc["digest_sha256"] and corpus["total_bytes"] == sum(e["bytes"] for e in mc["files"]), "task manifest digest/bytes mismatch")
    require(corpus["slice_paths"] == [e["path"] for e in mc["files"]], "task manifest slice paths mismatch")
    extra = corpus["generation_b_extra_file"]
    require(extra["path"] == "kernel/sched/rt.c" and extra["sha256"] == sha256_bytes(rt_blob) and extra["git_blob_sha1"] == git_blob_sha1(rt_blob) and extra["bytes"] == len(rt_blob), "generation B rt.c hash mismatch")
    by_id = {t["id"]: t for t in tasks_doc["tasks"]}
    require(list(by_id.keys()) == TASK_IDS, "task manifest ids mismatch")

    def check_line_blob(files: dict[str, bytes], path: str, line0: int, expected_text: str, expected_sha: str, label: str) -> dict[str, Any]:
        rec = line_record(files[path], line0)
        require(rec["text"] == expected_text and rec["sha256"] == expected_sha, f"{label}: raw line text/hash mismatch")
        return rec

    # W1
    t1 = by_id["prefix_location_file_refs_chain"]["truth"]
    cp = blobs_a["kernel/sched/cpufreq_schedutil.c"]
    loc = t1["location"]
    u = loc["utf16"]
    rec = check_line_blob(blobs_a, "kernel/sched/cpufreq_schedutil.c", 390, u["line_text"], u["line_sha256"], "W1 location line")
    prefix = u["line_text"][:u["start_character"]]
    require(rec["start_byte"] + len(prefix.encode("utf-8")) == loc["start_byte"] and loc["start_byte"] == u["start_byte"], "W1 start byte mismatch")
    require(rec["start_byte"] + len(u["line_text"][:u["end_character"]].encode("utf-8")) == loc["end_byte"] == u["end_byte"], "W1 end byte mismatch")
    require(u["line_text"][u["start_character"]:u["end_character"]] == "sugov_update_single_freq", "W1 symbol slice mismatch")
    require(t1["file_window"]["lines"] == [x.decode("utf-8") for x in cp.split(b"\n")[388:396]], "W1 file window lines mismatch")
    for i, ref in enumerate(t1["refs"]["refs"]):
        rr = blobs_a[ref["path"]].split(b"\n")[ref["line0"]].decode("utf-8")
        require(rr == ref["line_text"] and rr[ref["start_character"]:ref["end_character"]] == "sugov_update_single_freq", f"W1 ref {i} line/slice mismatch")
    # W2
    t2 = by_id["ambiguous_conditional_definitions"]["truth"]
    fair = blobs_a["kernel/sched/fair.c"]
    seen_lines = []
    for loc in t2["locations"]:
        uu = loc["utf16"]
        check_line_blob(blobs_a, loc["path"], uu["line0"], uu["line_text"], uu["line_sha256"], "W2 location line")
        require(uu["line_text"][uu["start_character"]:uu["end_character"]] == "update_load_avg", "W2 location slice mismatch")
        seen_lines.append(uu["line1"])
    require(sorted(seen_lines) == [4824, 5235], "W2 locations mismatch")
    xr = t2["xref_call"]
    check_line_blob(blobs_a, xr["path"], xr["line0"], xr["line_text"], sha256_text(xr["line_text"]), "W2 call line")
    require(xr["line_text"][xr["character"]:xr["character"] + len("update_load_avg")] == "update_load_avg", "W2 call point mismatch")
    # W3
    t3 = by_id["full_text_search_and_context_batch"]["truth"]
    hits = literal_hits_for("detach_tasks", blobs_a, list(blobs_a.keys()))
    require(hits == t3["search"]["hits"], "W3 search hits do not match raw blob literal oracle", {"expected": hits[:2], "actual": t3["search"]["hits"][:2]})
    require(sha256_json(hits) == t3["search"]["hits_sha256"], "W3 hits sha mismatch")
    ctx = t3["context"]["items"]
    require(ctx[0]["expected_lines"] == [x.decode("utf-8") for x in fair.split(b"\n")[6081:6088]], "W3 context file lines mismatch")
    xr_item = ctx[1]
    recx = check_line_blob(blobs_a, xr_item["path"], xr_item["line"], xr_item["expected_definition"]["line_text"] if "line_text" in xr_item["expected_definition"] else line_record(fair, xr_item["line"])["text"], sha256_text(line_record(fair, xr_item["line"])["text"]), "W3 xref point line")
    d = xr_item["expected_definition"]
    require(d["start_line0"] == 9455 and d["start_character"] == 12 and d["end_character"] == 23 and d["start_byte"] == 261278 and d["end_byte"] == 261289, "W3 context xref definition coords mismatch")
    # W4
    t4 = by_id["stored_relationships_l1_absence"]["truth"]
    require(t4["edges"] == [] and t4["coverage"]["active_origin"] is None and t4["coverage"]["by_origin"] == [] and t4["coverage"]["uncovered_snapshot_files"] == 7, "W4 L1-only relationship truth mismatch")
    # W5
    t5 = by_id["no_hit_unresolved_and_prefix_empty"]["truth"]
    require(t5["search"]["hits"] == [] and t5["prefix"]["entries"] == [] and t5["xref_unresolved"]["status"] == "unresolved", "W5 negative-control truth mismatch")
    # W6
    t6 = by_id["declaration_definition_l1_gap"]["truth"]
    for loc in t6["locations"]:
        uu = loc["utf16"]
        check_line_blob(blobs_a, loc["path"], uu["line0"], uu["line_text"], uu["line_sha256"], "W6 location line")
        require(uu["line_text"][uu["start_character"]:uu["end_character"]] == "__update_load_avg_se", "W6 location slice mismatch")
    require(t6["refs_by_role"]["definition"]["references"] == [], "W6 definition refs truth mismatch")
    dr = t6["refs_by_role"]["declaration"]["references"][0]
    require(blobs_a[dr["path"]].split(b"\n")[dr["line0"]].decode("utf-8") == dr["line_text"], "W6 declaration ref line mismatch")
    xr6 = t6["xref_call"]
    require(xr6["definition_is_null"] is True and xr6["target"]["role"] == "declaration" and xr6["target"]["path"] == "kernel/sched/pelt.h", "W6 declaration-only xref truth mismatch")
    # W7
    t7 = by_id["wrong_pin_dirty_and_generation_isolation"]["truth"]
    require(t7["dirty_fair_window"]["lines"] == [x.decode("utf-8") for x in fair.split(b"\n")[13670:13684]], "W7 dirty fair window mismatch")
    rt_hits = literal_hits_for("pick_next_rt_entity", {"kernel/sched/rt.c": rt_blob}, ["kernel/sched/rt.c"])
    require(t7["generation_b"]["search"]["hits"] == rt_hits, "W7 generation B rt.c search hits mismatch")
    require(t7["generation_b"]["file_window"]["lines"] == [x.decode("utf-8") for x in rt_blob.split(b"\n")[1698:1714]], "W7 generation B rt.c file window mismatch")


# ---------------------------------------------------------------------------
# Official MCP SDK stdio client with HTTP/protocol byte accounting.
# ---------------------------------------------------------------------------

class OfficialSdkClient:
    def __init__(self, binary: str, proxy_url: str, proxy: RecordingProxy, workdir: Path, stdio_dir: Path, timeout: float):
        self.binary = binary
        self.proxy_url = proxy_url
        self.proxy = proxy
        self.workdir = workdir
        self.stdio_dir = stdio_dir
        self.timeout = timeout
        self.stack = None
        self.session = None
        self.mcp = None
        self.mcp_types = None
        self.init_result = None
        self.sdk_info: dict[str, Any] = {}
        self.protocol_negotiated = None
        self.setup_stats: dict[str, Any] = {}
        self._errlog = None
        self.errlog_path = stdio_dir / "sdk.stderr.log"

    def _log_size(self, name: str) -> int:
        path = self.stdio_dir / name
        try:
            return path.stat().st_size
        except OSError:
            return 0

    async def __aenter__(self) -> "OfficialSdkClient":
        import contextlib
        from mcp import ClientSession, StdioServerParameters
        from mcp.client.stdio import stdio_client

        self.stdio_dir.mkdir(parents=True, exist_ok=True)
        import mcp as mcp_pkg
        self.mcp_types = mcp_pkg.types
        errlog = open(self.errlog_path, "w+", encoding="utf-8")
        self._errlog = errlog
        stack = contextlib.AsyncExitStack()
        self.stack = stack
        try:
            params = StdioServerParameters(
                command=sys.executable,
                args=[str(SCRIPT_PATH), "--stdio-tee", str(self.stdio_dir), self.binary, "mcp", "--backend", self.proxy_url],
                cwd=str(self.workdir),
            )
            read_stream, write_stream = await stack.enter_async_context(stdio_client(params, errlog=errlog))
            self.session = await stack.enter_async_context(ClientSession(read_stream, write_stream))
            proxy_before = len(self.proxy.snapshot())
            before_in = self._log_size("stdio_in.bin")
            before_out = self._log_size("stdio_out.bin")
            self.init_result = await asyncio.wait_for(self.session.initialize(), timeout=self.timeout)
            after_init_in = self._log_size("stdio_in.bin")
            after_init_out = self._log_size("stdio_out.bin")
            # SDK 1.27 lazily fetches tools/list inside the first successful call_tool
            # to cache output schemas. Fetch it explicitly as session setup so task
            # protocol-byte windows contain only the task tool calls themselves.
            tools_result = await asyncio.wait_for(self.session.list_tools(), timeout=self.timeout)
            after_tools_in = self._log_size("stdio_in.bin")
            after_tools_out = self._log_size("stdio_out.bin")
            setup_proxy = self.proxy.snapshot()[proxy_before:]
            tool_names = sorted(t.name for t in tools_result.tools)
            if tool_names != EXPECTED_TOOL_NAMES:
                fail("sdk_protocol_failed", "SDK tools/list did not return the expected twenty-nine OpenXref tools", {"tools": tool_names})
            if setup_proxy:
                fail("sdk_protocol_failed", "SDK initialize/tools/list unexpectedly issued backend HTTP requests", setup_proxy)
            self.setup_stats = {
                "initialize_protocol_request_bytes": after_init_in - before_in,
                "initialize_protocol_response_bytes": after_init_out - before_out,
                "tools_list_protocol_request_bytes": after_tools_in - after_init_in,
                "tools_list_protocol_response_bytes": after_tools_out - after_init_out,
                "tools_listed": len(tool_names),
                "tool_names": tool_names,
                "http_requests": len(setup_proxy),
                "excluded_from_task_metrics": True,
                "note": "Official SDK initialize + explicit tools/list schema-cache exchange measured at session setup; excluded from per-task latency, HTTP counts and protocol byte totals (no backend HTTP is issued).",
            }
            self.protocol_negotiated = getattr(self.init_result, "protocolVersion", None)
        except BaseException:
            await self.aclose()
            raise
        return self

    async def aclose(self) -> None:
        stack = self.stack
        self.session = None
        self.stack = None
        if stack is not None:
            try:
                await asyncio.wait_for(stack.aclose(), timeout=10.0)
            except BaseException:
                pass
        if self._errlog is not None:
            try:
                self._errlog.close()
            except OSError:
                pass
            self._errlog = None

    def _result_safe(self, value: Any) -> Any:
        if value is None or isinstance(value, (bool, int, float, str)):
            return value
        if isinstance(value, dict):
            return {str(k): self._result_safe(v) for k, v in value.items()}
        if isinstance(value, (list, tuple)):
            return [self._result_safe(v) for v in value]
        if hasattr(value, "model_dump"):
            return self._result_safe(value.model_dump(by_alias=True, exclude_none=True))
        return str(value)

    async def call(self, name: str, arguments: dict[str, Any]) -> dict[str, Any]:
        if self.session is None:
            fail("sdk_protocol_failed", "SDK client is not open")
        before_proxy = len(self.proxy.snapshot())
        before_in = self._log_size("stdio_in.bin")
        before_out = self._log_size("stdio_out.bin")
        started = time.perf_counter()
        try:
            result = await asyncio.wait_for(self.session.call_tool(name, arguments), timeout=self.timeout)
        except asyncio.TimeoutError:
            fail("sdk_timeout", f"SDK call_tool {name} timed out after {self.timeout}s")
        except Exception as exc:
            fail("sdk_call_failed", f"SDK call_tool {name} failed: {type(exc).__name__}: {exc}")
        duration_ms = (time.perf_counter() - started) * 1000.0
        after_in = self._log_size("stdio_in.bin")
        after_out = self._log_size("stdio_out.bin")
        http_items = self.proxy.snapshot()[before_proxy:]
        if not isinstance(result, self.mcp_types.CallToolResult):
            fail("sdk_protocol_failed", f"{name} did not return CallToolResult")
        content = list(result.content or [])
        text_items = [c for c in content if getattr(c, "type", None) == "text"]
        if len(text_items) != 1:
            fail("sdk_protocol_failed", f"{name} must contain exactly one text block", {"content": self._result_safe(content)})
        text = text_items[0].text
        try:
            text_json = json.loads(text)
        except Exception as exc:
            fail("sdk_protocol_failed", f"{name} text content is not JSON: {exc}")
        structured = result.structuredContent
        if not isinstance(structured, dict):
            fail("sdk_protocol_failed", f"{name} missing structuredContent object")
        if text_json != structured:
            fail("parity_failed", f"{name} text JSON != structuredContent")
        if not isinstance(result.isError, bool):
            fail("sdk_protocol_failed", f"{name} isError is not bool")
        meta = getattr(result, "meta", None)
        if meta is None:
            payload = result.model_dump(by_alias=True, exclude_none=True)
            meta = payload.get("_meta")
        meta = self._result_safe(meta) or {}
        effective = structured.get("response", structured)
        return {
            "name": name,
            "arguments": arguments,
            "is_error": result.isError,
            "structured": structured,
            "text_json": text_json,
            "meta": meta,
            "duration_ms": round(duration_ms, 3),
            "http": {
                "requests": len(http_items),
                "request_body_bytes": sum(int(x["request_body_bytes"]) for x in http_items),
                "response_body_bytes": sum(int(x["response_body_bytes"]) for x in http_items),
                "exchanges": http_items,
            },
            "protocol": {
                "request_bytes": max(0, after_in - before_in),
                "response_bytes": max(0, after_out - before_out),
            },
            "effective_data_bytes": len(json.dumps(effective, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")),
        }


def load_official_sdk_client_class():
    # Reuse the official SDK dependency lock check from #138 without altering it.
    spec = importlib.util.spec_from_file_location("verify_mcp_sdk_interop_lock", VERIFY_SDK_PATH)
    module = importlib.util.module_from_spec(spec)
    assert spec and spec.loader
    spec.loader.exec_module(module)
    try:
        info = module.check_sdk_dependency()
    except module.InteropError as exc:
        fail(exc.code, exc.message, exc.details)
    import mcp
    return info, mcp


# ---------------------------------------------------------------------------
# Server/process helpers.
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


def ensure(cond: bool, message: str, details: Any = None) -> None:
    if not cond:
        fail("task_validation_failed", message, details)


def canonical_ref(ref: dict[str, Any]) -> dict[str, Any]:
    return {
        "path": ref["path"],
        "line0": ref["start_line"],
        "line1": ref["start_line"] + 1,
        "start_character": ref["start_character"],
        "end_character": ref["end_character"],
        "start_byte": ref["start_byte"],
        "end_byte": ref["end_byte"],
        "kind": ref.get("kind"),
        "origins": ref.get("origins"),
    }


# ---------------------------------------------------------------------------
# Frozen task implementations.
# ---------------------------------------------------------------------------

def select_exact_prefix_entries(result: dict[str, Any], expected_name: str) -> list[dict[str, Any]]:
    ensure(not result["is_error"], f"{result['name']} unexpectedly errored", result["structured"])
    body = result["structured"]["response"]
    entries = body.get("entries")
    ensure(isinstance(entries, list), "prefix response missing entries")
    matched = [e for e in entries if e.get("name") == expected_name and e.get("scheme") == "l1" and e.get("kind") == "function"]
    return matched


def task_w1(ctx: dict[str, Any]) -> dict[str, Any]:
    truth = ctx["truth"]
    client: OfficialSdkClient = ctx["client_a"]
    direct: DirectHttpRecorder = ctx["direct_a"]
    pin = ctx["pin_a"]
    val_before = len(direct.requests)
    t0 = time.perf_counter()
    r_prefix = ctx["call"]("openxref_symbols_prefix", {"snapshot_id": pin, "prefix": truth["prefix"]})
    candidates = select_exact_prefix_entries(r_prefix, truth["candidate_identity"]["name"])
    ensure(len(candidates) == 1, "W1 expected exactly one explicit candidate", candidates)
    auto_selected = False
    selected = candidates[0]
    ident = truth["candidate_identity"]
    for key in ("name", "scheme", "kind", "lang", "container"):
        ensure(selected.get(key) == ident[key], f"W1 candidate identity {key} mismatch", selected)
    sid = selected["symbol_id"]
    ensure(isinstance(sid, int) and sid > 0, "W1 invalid symbol_id")
    r_loc = ctx["call"]("openxref_symbols_location", {"snapshot_id": pin, "symbol_id": sid})
    ensure(not r_loc["is_error"], "W1 location errored", r_loc["structured"])
    loc_sc = r_loc["structured"]
    loc = loc_sc["response"]["location"]
    lt = truth["location"]
    expected_raw_loc = {
        "path": lt["path"],
        "line": lt["raw_line1"],
        "col": lt["raw_col1"],
        "end_line": lt["raw_end_line1"],
        "end_col": lt["raw_end_col1"],
        "role": lt["role"],
        "start_byte": lt["start_byte"],
        "end_byte": lt["end_byte"],
    }
    for key, expected_value in expected_raw_loc.items():
        ensure(loc.get(key) == expected_value, f"W1 location raw {key} mismatch", {"expected": expected_value, "actual": loc.get(key)})
    ensure(loc_sc["status"] == "located", "W1 location status mismatch")
    # Raw location gives 1-based byte line/col; derive UTF-16 offset independently from blob truth.
    u = lt["utf16"]
    ensure(loc["line"] == u["line1"] and loc["col"] == u["start_character"] + 1, "W1 raw location vs UTF-16 mapping mismatch", loc)
    ensure(loc["start_byte"] == u["start_byte"] and loc["end_byte"] == u["end_byte"], "W1 location byte offsets mismatch")
    r_file = ctx["call"]("openxref_file", {"snapshot_id": pin, "path": lt["path"], "start_line": 388, "end_line": 396})
    ensure(not r_file["is_error"], "W1 file errored", r_file["structured"])
    fw = truth["file_window"]
    fresp = r_file["structured"]["response"]
    ensure(fresp["lines"] == fw["lines"], "W1 file lines mismatch")
    ensure(fresp["start_line"] == 388 and fresp["end_line"] == 396 and fresp["total_lines"] == fw["total_lines"], "W1 file window bounds mismatch")
    ensure(r_file["structured"]["limits"]["truncated"] is True and r_file["structured"]["limits"]["complete"] is False, "W1 file window must not claim complete")
    r_refs1 = ctx["call"]("openxref_refs", {"snapshot_id": pin, "symbol_id": sid, "limit": 1})
    ensure(not r_refs1["is_error"], "W1 refs page1 errored", r_refs1["structured"])
    refs_body1 = r_refs1["structured"]["response"]
    ensure(refs_body1["complete"] is False and refs_body1["evidence_complete"] is True and refs_body1["next_offset"] == 1, "W1 refs page1 shape mismatch", refs_body1)
    ensure(isinstance(refs_body1["next_cursor"], str) and len(refs_body1["next_cursor"]) > 0, "W1 refs page1 missing cursor")
    ensure(len(refs_body1["references"]) == 1, "W1 refs page1 count mismatch")
    r_refs2 = ctx["call"]("openxref_refs", {"snapshot_id": pin, "symbol_id": sid, "limit": 1, "cursor": refs_body1["next_cursor"]})
    ensure(not r_refs2["is_error"], "W1 refs page2 errored", r_refs2["structured"])
    refs_body2 = r_refs2["structured"]["response"]
    ensure(refs_body2["complete"] is True and refs_body2["next_cursor"] is None and refs_body2["next_offset"] is None, "W1 refs page2 terminal shape mismatch", refs_body2)
    ensure(len(refs_body2["references"]) == 1, "W1 refs page2 count mismatch")
    expected_refs = [
        {k: ref[k] for k in ("path", "line0", "line1", "start_character", "end_character", "start_byte", "end_byte", "kind", "origins")}
        for ref in truth["refs"]["refs"]
    ]
    observed_refs = [canonical_ref(refs_body1["references"][0]), canonical_ref(refs_body2["references"][0])]
    ensure(observed_refs == expected_refs, "W1 refs do not match Git-blob truth", {"expected": expected_refs, "actual": observed_refs})
    # Standalone refs limit=20 (for merged context comparison): must match paginated truth exactly.
    r_refs20 = ctx["call"]("openxref_refs", {"snapshot_id": pin, "symbol_id": sid, "limit": 20})
    ensure(not r_refs20["is_error"], "W1 refs limit=20 errored", r_refs20["structured"])
    refs_body20 = r_refs20["structured"]["response"]
    refs20_canonical = [canonical_ref(ref) for ref in refs_body20["references"]]
    ensure(refs_body20["complete"] is True and refs_body20["evidence_complete"] is True and refs_body20["next_cursor"] is None and refs_body20["next_offset"] is None, "W1 refs limit=20 shape mismatch", refs_body20)
    ensure(refs20_canonical == expected_refs, "W1 refs limit=20 mismatch paginated truth", {"expected": expected_refs, "actual": refs20_canonical})
    # Merged multi-item context batch [file window, refs] must equal standalone responses field-by-field.
    cb = truth["context_batch"]
    file_item = {"kind": "file", "path": cb["items"][0]["path"], "start_line": cb["items"][0]["start_line"], "end_line": cb["items"][0]["end_line"]}
    refs_item = {"kind": "refs", "symbol_id": sid, "limit": cb["refs_limit"]}
    r_ctx = ctx["call"]("openxref_context", {"snapshot_id": pin, "items": [file_item, refs_item]})
    ensure(not r_ctx["is_error"], "W1 context batch errored", r_ctx["structured"])
    csc = r_ctx["structured"]
    cbody = csc["response"]
    climits = csc["limits"]
    for key, expected_value in cb["limits"].items():
        ensure(climits.get(key) == expected_value, f"W1 context batch limit {key} mismatch", {"expected": expected_value, "actual": climits.get(key)})
    ensure(cbody["complete"] is True and len(cbody["items"]) == 2, "W1 context batch response shape mismatch", cbody)
    c0, c1 = cbody["items"]
    ensure(c0.get("kind") == "file" and c0.get("ok") is True and c0.get("data") == fresp, "W1 context file item differs from standalone file response")
    ensure(c1.get("kind") == "refs" and c1.get("ok") is True and c1.get("data") == refs_body20, "W1 context refs item differs from standalone refs response")
    t1 = time.perf_counter()
    # Direct HTTP field parity and independent evidence.
    st1, body_prefix = direct.get("/api/v1/symbols/name-prefix?" + url_query([("snapshot_id", pin), ("prefix", truth["prefix"])]))
    st2, body_loc = direct.get("/api/v1/symbols/location?" + url_query([("snapshot_id", pin), ("symbol_id", sid)]))
    st3, body_file = direct.get("/api/v1/file?" + url_query([("snapshot_id", pin), ("path", lt["path"]), ("start_line", 388), ("end_line", 396)]))
    st4, body_refs1 = direct.get("/api/v1/refs?" + url_query([("snapshot_id", pin), ("symbol_id", sid), ("limit", 1)]))
    st5, body_refs2 = direct.get("/api/v1/refs?" + url_query([("snapshot_id", pin), ("symbol_id", sid), ("limit", 1), ("cursor", refs_body1["next_cursor"])]))
    st6, body_refs20 = direct.get("/api/v1/refs?" + url_query([("snapshot_id", pin), ("symbol_id", sid), ("limit", cb["refs_limit"])]))
    st7, body_ctx = direct.post_json("/api/v1/context", {"snapshot_id": pin, "items": [file_item, refs_item]})
    ensure([st1, st2, st3, st4, st5, st6, st7] == [200] * 7, "W1 direct HTTP status mismatch")
    ensure(body_prefix == r_prefix["structured"]["response"], "W1 prefix SDK/HTTP parity mismatch")
    ensure(body_loc == r_loc["structured"]["response"], "W1 location SDK/HTTP parity mismatch")
    ensure(body_file == r_file["structured"]["response"], "W1 file SDK/HTTP parity mismatch")
    ensure(body_refs1 == refs_body1 and body_refs2 == refs_body2, "W1 refs SDK/HTTP parity mismatch")
    ensure(body_refs20 == refs_body20, "W1 refs limit=20 SDK/HTTP parity mismatch")
    ensure(body_ctx == cbody, "W1 context batch SDK/HTTP POST parity mismatch")
    ensure(len(direct.requests) - val_before == EXPECTED_VALIDATION_REQUESTS["prefix_location_file_refs_chain"]["a"], "W1 direct validation request count mismatch")
    ctx["t0"] = t0
    ctx["t1"] = t1
    return {
        "pin": pin,
        "auto_selected": auto_selected,
        "candidate_identity": {k: selected[k] for k in ("name", "scheme", "kind", "lang", "container")},
        "selected_symbol_id": sid,
        "location": {
            "status": loc_sc["status"],
            "path": loc["path"],
            "raw_line1": loc["line"],
            "raw_col1": loc["col"],
            "raw_end_line1": loc["end_line"],
            "raw_end_col1": loc["end_col"],
            "role": loc["role"],
            "start_byte": loc["start_byte"],
            "end_byte": loc["end_byte"],
            "utf16": {
                "line0": u["line0"],
                "line1": u["line1"],
                "start_character": u["start_character"],
                "end_character": u["end_character"],
                "start_byte": u["start_byte"],
                "end_byte": u["end_byte"],
                "line_text": u["line_text"],
                "line_sha256": u["line_sha256"],
            },
        },
        "file_window": {
            "path": fresp["path"],
            "start_line": fresp["start_line"],
            "end_line": fresp["end_line"],
            "total_lines": fresp["total_lines"],
            "lines": fresp["lines"],
            "complete": r_file["structured"]["limits"]["complete"],
            "truncated": r_file["structured"]["limits"]["truncated"],
        },
        "refs": {
            "limit": 1,
            "pages": [
                {"complete": refs_body1["complete"], "evidence_complete": refs_body1["evidence_complete"], "next_offset": refs_body1["next_offset"], "next_cursor_present": True, "next_cursor": refs_body1["next_cursor"], "returned_references": len(refs_body1["references"])},
                {"complete": refs_body2["complete"], "evidence_complete": refs_body2["evidence_complete"], "next_cursor": refs_body2["next_cursor"], "next_offset": refs_body2["next_offset"], "returned_references": len(refs_body2["references"])},
            ],
            "references": observed_refs,
        },
        "context_batch": {
            "items": [file_item, refs_item],
            "item_kinds": ["file", "refs"],
            "items_ok": [True, True],
            "complete": cbody["complete"],
            "limits": {k: climits[k] for k in ("complete", "successful_items", "failed_items", "items_requested", "items_processed", "skipped_items")},
            "items_response": [
                {
                    "kind": "file",
                    "ok": True,
                    "path": c0["data"]["path"],
                    "start_line": c0["data"]["start_line"],
                    "end_line": c0["data"]["end_line"],
                    "total_lines": c0["data"]["total_lines"],
                    "lines": c0["data"]["lines"],
                },
                {
                    "kind": "refs",
                    "ok": True,
                    "complete": c1["data"]["complete"],
                    "evidence_complete": c1["data"]["evidence_complete"],
                    "next_cursor": c1["data"]["next_cursor"],
                    "next_offset": c1["data"]["next_offset"],
                    "references": [canonical_ref(r) for r in c1["data"]["references"]],
                },
            ],
            "matches_individual_and_direct": True,
        },
        "http_parity_ok": True,
    }


def task_w2(ctx: dict[str, Any]) -> dict[str, Any]:
    truth = ctx["truth"]
    client = ctx["client_a"]
    direct = ctx["direct_a"]
    pin = ctx["pin_a"]
    val_before = len(direct.requests)
    t0 = time.perf_counter()
    r_prefix = ctx["call"]("openxref_symbols_prefix", {"snapshot_id": pin, "prefix": truth["prefix"]})
    candidates = select_exact_prefix_entries(r_prefix, truth["candidate_identity"]["name"])
    ensure(len(candidates) == truth["expected_candidate_count"], "W2 candidate count mismatch", candidates)
    auto_selected = False
    observed_locs = []
    sdk_loc_responses = []
    for cand in candidates:
        sid = cand["symbol_id"]
        r_loc = ctx["call"]("openxref_symbols_location", {"snapshot_id": pin, "symbol_id": sid})
        ensure(not r_loc["is_error"], "W2 location errored", r_loc["structured"])
        sdk_loc_responses.append(r_loc["structured"]["response"])
        loc = r_loc["structured"]["response"]["location"]
        observed_locs.append({
            "symbol_id": sid,
            "status": r_loc["structured"]["status"],
            "path": loc["path"],
            "raw_line1": loc["line"],
            "raw_col1": loc["col"],
            "raw_end_line1": loc["end_line"],
            "raw_end_col1": loc["end_col"],
            "role": loc["role"],
            "start_byte": loc["start_byte"],
            "end_byte": loc["end_byte"],
        })
    observed_locs_sorted = sorted(observed_locs, key=lambda x: (x["path"], x["raw_line1"]))
    expected_locs = sorted(
        [{
            "path": loc["path"], "raw_line1": loc["raw_line1"], "raw_col1": loc["raw_col1"], "raw_end_line1": loc["raw_end_line1"],
            "raw_end_col1": loc["raw_end_col1"], "role": loc["role"], "start_byte": loc["start_byte"], "end_byte": loc["end_byte"],
        } for loc in truth["locations"]],
        key=lambda x: (x["path"], x["raw_line1"]),
    )
    for got, exp in zip(observed_locs_sorted, expected_locs):
        for key in ("path", "raw_line1", "raw_col1", "raw_end_line1", "raw_end_col1", "role", "start_byte", "end_byte"):
            ensure(got[key] == exp[key], f"W2 location {key} mismatch", {"expected": exp, "actual": got})
        ensure(got["status"] == "located", "W2 location status mismatch")
    r_xref = ctx["call"]("openxref_xref", {"snapshot_id": pin, "path": truth["xref_call"]["path"], "line": truth["xref_call"]["line0"], "character": truth["xref_call"]["character"]})
    ensure(not r_xref["is_error"], "W2 xref errored", r_xref["structured"])
    xr = r_xref["structured"]["response"]
    ensure(xr["status"] == "ambiguous" and xr["primary_symbol_id"] is None and xr["candidate_count"] == 2, "W2 xref ambiguous shape mismatch", xr)
    ensure(xr["targets"] and len(xr["targets"]) == 2, "W2 xref targets mismatch")
    obs_defs = []
    for target in xr["targets"]:
        d = target.get("definition")
        ensure(d is not None, "W2 ambiguous target missing definition")
        obs_defs.append({
            "path": d["path"], "start_line0": d["start_line"], "start_line1": d["start_line"] + 1,
            "start_character": d["start_character"], "end_line0": d["end_line"],
            "end_character": d["end_character"], "start_byte": d["start_byte"], "end_byte": d["end_byte"],
            "role": d["role"], "origins": d["origins"],
        })
    obs_defs_sorted = sorted(obs_defs, key=lambda x: x["start_line0"])
    expected_defs = sorted(truth["xref_call"]["target_definitions"], key=lambda x: x["start_line0"])
    ensure(obs_defs_sorted == expected_defs, "W2 xref target definitions mismatch", {"expected": expected_defs, "actual": obs_defs_sorted})
    t1 = time.perf_counter()
    st1, body_prefix = direct.get("/api/v1/symbols/name-prefix?" + url_query([("snapshot_id", pin), ("prefix", truth["prefix"])]))
    ensure(st1 == 200 and body_prefix == r_prefix["structured"]["response"], "W2 prefix direct parity mismatch")
    direct_loc_bodies = []
    for cand in candidates:
        st, body = direct.get("/api/v1/symbols/location?" + url_query([("snapshot_id", pin), ("symbol_id", cand["symbol_id"])]))
        ensure(st == 200, "W2 direct location status mismatch")
        direct_loc_bodies.append(body)
    # Every SDK location response must equal the direct HTTP body for the same symbol_id/order.
    ensure(direct_loc_bodies == sdk_loc_responses, "W2 location SDK/HTTP parity mismatch")
    stx, bodyx = direct.get("/api/v1/xref?" + url_query([("snapshot_id", pin), ("path", truth["xref_call"]["path"]), ("line", truth["xref_call"]["line0"]), ("character", truth["xref_call"]["character"])]))
    ensure(stx == 200 and bodyx == xr, "W2 xref direct parity mismatch")
    ctx["t0"] = t0; ctx["t1"] = t1
    return {
        "pin": pin,
        "auto_selected": auto_selected,
        "candidate_count": len(candidates),
        "candidate_identity": truth["candidate_identity"],
        "locations": observed_locs_sorted,
        "xref_call": {
            "path": truth["xref_call"]["path"],
            "line0": truth["xref_call"]["line0"],
            "character": truth["xref_call"]["character"],
            "status": xr["status"],
            "primary_symbol_id": xr["primary_symbol_id"],
            "candidate_count": xr["candidate_count"],
            "target_definitions": obs_defs_sorted,
        },
        "classification": "partial_ambiguous_l1",
        "http_parity_ok": True,
    }


def task_w3(ctx: dict[str, Any]) -> dict[str, Any]:
    truth = ctx["truth"]
    pin = ctx["pin_a"]
    direct = ctx["direct_a"]
    val_before = len(direct.requests)
    t0 = time.perf_counter()
    r_search = ctx["call"]("openxref_search", {"snapshot_id": pin, "q": truth["search"]["q"], "limit": truth["search"]["limit"]})
    ensure(not r_search["is_error"], "W3 search errored", r_search["structured"])
    sresp = r_search["structured"]["response"]
    ensure(sresp["complete"] is True and sresp["truncated"] is False and sresp["next_offset"] is None, "W3 search incomplete shape", sresp)
    ensure(sresp["hits"] == truth["search"]["hits"], "W3 search hits mismatch raw-git oracle", {"expected": truth["search"]["hits"][:1], "actual": sresp["hits"][:1]})
    ensure(sha256_json(sresp["hits"]) == truth["search"]["hits_sha256"], "W3 hits sha mismatch")
    item_file = {"kind": "file", "path": truth["context"]["items"][0]["path"], "start_line": truth["context"]["items"][0]["start_line"], "end_line": truth["context"]["items"][0]["end_line"]}
    item_xref = {"kind": "xref", "path": truth["context"]["items"][1]["path"], "line": truth["context"]["items"][1]["line"], "character": truth["context"]["items"][1]["character"]}
    r_file = ctx["call"]("openxref_file", {"snapshot_id": pin, "path": item_file["path"], "start_line": item_file["start_line"], "end_line": item_file["end_line"]})
    ensure(not r_file["is_error"], "W3 individual file errored", r_file["structured"])
    fbody = r_file["structured"]["response"]
    ensure(fbody["lines"] == truth["context"]["items"][0]["expected_lines"], "W3 individual file lines mismatch")
    ensure(fbody["total_lines"] == truth["context"]["items"][0]["expected_total_lines"], "W3 file total lines mismatch")
    r_xref = ctx["call"]("openxref_xref", {"snapshot_id": pin, "path": item_xref["path"], "line": item_xref["line"], "character": item_xref["character"]})
    ensure(not r_xref["is_error"], "W3 individual xref errored", r_xref["structured"])
    xbody = r_xref["structured"]["response"]
    xd = xbody["targets"][0]["definition"]
    expected_xd = truth["context"]["items"][1]["expected_definition"]
    ensure(xbody["status"] == truth["context"]["items"][1]["expected_status"], "W3 xref status mismatch")
    ensure(xbody["via_reference"] == truth["context"]["items"][1]["expected_via_reference"], "W3 xref via_reference mismatch")
    expected_xd_mapped = {
        "path": expected_xd["path"],
        "start_line": expected_xd["start_line0"],
        "start_character": expected_xd["start_character"],
        "end_line": expected_xd["start_line0"],
        "end_character": expected_xd["end_character"],
        "start_byte": expected_xd["start_byte"],
        "end_byte": expected_xd["end_byte"],
        "role": expected_xd["role"],
        "origins": expected_xd["origins"],
    }
    for key, expected_value in expected_xd_mapped.items():
        ensure(xd[key] == expected_value, f"W3 xref definition {key} mismatch", {"expected": expected_value, "actual": xd.get(key)})
    r_ctx = ctx["call"]("openxref_context", {"snapshot_id": pin, "items": [item_file, item_xref]})
    ensure(not r_ctx["is_error"], "W3 context errored", r_ctx["structured"])
    cbody = r_ctx["structured"]["response"]
    csc = r_ctx["structured"]
    limits = csc["limits"]
    exp_limits = truth["context"]["limits"]
    for key in ("complete", "successful_items", "failed_items", "items_requested", "items_processed", "skipped_items"):
        ensure(limits.get(key) == exp_limits[key], f"W3 context limit {key} mismatch", limits)
    ensure(cbody["complete"] is True and len(cbody["items"]) == 2, "W3 context response shape mismatch")
    ensure(cbody["items"][0]["ok"] is True and cbody["items"][0]["kind"] == "file" and cbody["items"][0]["data"] == fbody, "W3 context file item mismatch individual file response")
    ensure(cbody["items"][1]["ok"] is True and cbody["items"][1]["kind"] == "xref" and cbody["items"][1]["data"] == xbody, "W3 context xref item mismatch individual xref response")
    t1 = time.perf_counter()
    st1, d_search = direct.get("/api/v1/search?" + url_query([("snapshot_id", pin), ("q", truth["search"]["q"]), ("limit", truth["search"]["limit"])]))
    st2, d_file = direct.get("/api/v1/file?" + url_query([("snapshot_id", pin), ("path", item_file["path"]), ("start_line", item_file["start_line"]), ("end_line", item_file["end_line"])]))
    st3, d_xref = direct.get("/api/v1/xref?" + url_query([("snapshot_id", pin), ("path", item_xref["path"]), ("line", item_xref["line"]), ("character", item_xref["character"])]))
    st4, d_ctx = direct.post_json("/api/v1/context", {"snapshot_id": pin, "items": [item_file, item_xref]})
    ensure([st1, st2, st3, st4] == [200, 200, 200, 200], "W3 direct HTTP status mismatch")
    ensure(d_search == sresp, "W3 search SDK/direct parity mismatch")
    ensure(d_file == fbody and d_xref == xbody, "W3 individual file/xref direct parity mismatch")
    ensure(d_ctx == cbody, "W3 context SDK/direct POST parity mismatch")
    ensure(len(direct.requests) - val_before == 4, "W3 validation HTTP count mismatch")
    ctx["t0"] = t0; ctx["t1"] = t1
    return {
        "pin": pin,
        "search": {
            "q": truth["search"]["q"], "limit": truth["search"]["limit"],
            "complete": sresp["complete"], "truncated": sresp["truncated"], "next_offset": sresp["next_offset"],
            "hits": sresp["hits"], "hits_sha256": sha256_json(sresp["hits"]),
        },
        "context": {
            "items": [item_file, item_xref],
            "items_response": [
                {"kind": cbody["items"][0]["kind"], "ok": True, "data": cbody["items"][0]["data"]},
                {"kind": cbody["items"][1]["kind"], "ok": True, "data": cbody["items"][1]["data"]},
            ],
            "limits": {k: limits[k] for k in ("complete", "successful_items", "failed_items", "items_requested", "items_processed", "skipped_items")},
            "matches_individual_and_direct": True,
        },
        "http_parity_ok": True,
    }


def expected_xd_status(body: dict[str, Any]) -> str:
    return body.get("status", "")


def task_w4(ctx: dict[str, Any]) -> dict[str, Any]:
    truth = ctx["truth"]
    pin = ctx["pin_a"]
    direct = ctx["direct_a"]
    val_before = len(direct.requests)
    t0 = time.perf_counter()
    r_prefix = ctx["call"]("openxref_symbols_prefix", {"snapshot_id": pin, "prefix": truth["target_symbol"]})
    cands = select_exact_prefix_entries(r_prefix, truth["target_symbol"])
    ensure(len(cands) == 1, "W4 target symbol selection not unique", cands)
    sid = cands[0]["symbol_id"]
    r_rel = ctx["call"]("openxref_relationships", {"snapshot_id": pin, "symbol_id": sid, "direction": truth["direction"], "limit": truth["limit"]})
    ensure(not r_rel["is_error"], "W4 relationships errored", r_rel["structured"])
    rel = r_rel["structured"]["response"]
    ensure(rel["edges"] == [] and rel["truncated"] is False and rel["direction"] == "outgoing" and rel["symbol_id"] == sid, "W4 relationships response mismatch", rel)
    ensure(r_rel["structured"]["limits"]["complete"] is True and r_rel["structured"]["limits"]["returned_edges"] == 0, "W4 relationships limits mismatch")
    r_ctx = ctx["call"]("openxref_context", {"snapshot_id": pin, "items": [{"kind": "relationships", "symbol_id": sid, "direction": "outgoing", "limit": truth["limit"]}]})
    ensure(not r_ctx["is_error"], "W4 context relationships errored", r_ctx["structured"])
    cbody = r_ctx["structured"]["response"]
    ensure(cbody["complete"] is True and len(cbody["items"]) == 1 and cbody["items"][0]["ok"] is True, "W4 context relationships response mismatch")
    ensure(cbody["items"][0]["data"] == rel, "W4 context relationships item differs from individual relationships response")
    t1 = time.perf_counter()
    st1, d_prefix = direct.get("/api/v1/symbols/name-prefix?" + url_query([("snapshot_id", pin), ("prefix", truth["target_symbol"])]))
    st2, d_rel = direct.get("/api/v1/relationships?" + url_query([("snapshot_id", pin), ("symbol_id", sid), ("direction", "outgoing"), ("limit", truth["limit"])]))
    st3, d_ctx = direct.post_json("/api/v1/context", {"snapshot_id": pin, "items": [{"kind": "relationships", "symbol_id": sid, "direction": "outgoing", "limit": truth["limit"]}]})
    ensure([st1, st2, st3] == [200, 200, 200], "W4 direct HTTP status mismatch")
    ensure(d_prefix == r_prefix["structured"]["response"] and d_rel == rel and d_ctx == cbody, "W4 direct HTTP parity mismatch")
    ensure(len(direct.requests) - val_before == 3, "W4 validation HTTP count mismatch")
    ctx["t0"] = t0; ctx["t1"] = t1
    return {
        "pin": pin,
        "target_symbol": truth["target_symbol"],
        "selected_symbol_id": sid,
        "direction": truth["direction"],
        "limit": truth["limit"],
        "edges": rel["edges"],
        "truncated": rel["truncated"],
        "complete": True,
        "coverage": truth["coverage"],
        "context_relationships_item_matches": True,
        "classification_note": truth["note"],
        "semantic_relationships_scope": "unknown_l1_only_no_scip_not_claimed",
        "http_parity_ok": True,
    }


def task_w5(ctx: dict[str, Any]) -> dict[str, Any]:
    truth = ctx["truth"]
    pin = ctx["pin_a"]
    direct = ctx["direct_a"]
    val_before = len(direct.requests)
    t0 = time.perf_counter()
    r_search = ctx["call"]("openxref_search", {"snapshot_id": pin, "q": truth["search"]["q"], "limit": truth["search"]["limit"]})
    ensure(not r_search["is_error"], "W5 search errored")
    s = r_search["structured"]["response"]
    ensure(s["hits"] == [] and s["complete"] is True and s["truncated"] is False and s["next_offset"] is None, "W5 no-hit search mismatch", s)
    r_prefix = ctx["call"]("openxref_symbols_prefix", {"snapshot_id": pin, "prefix": truth["prefix"]["prefix"], "limit": truth["prefix"]["limit"]})
    ensure(not r_prefix["is_error"], "W5 prefix errored")
    p = r_prefix["structured"]["response"]
    ensure(p["entries"] == [] and p["truncated"] is False and p["limit"] == truth["prefix"]["limit"], "W5 empty prefix mismatch", p)
    r_xref = ctx["call"]("openxref_xref", {"snapshot_id": pin, "path": truth["xref_unresolved"]["path"], "line": truth["xref_unresolved"]["line0"], "character": truth["xref_unresolved"]["character"]})
    ensure(not r_xref["is_error"], "W5 xref errored")
    x = r_xref["structured"]["response"]
    ensure(x["status"] == "unresolved" and x["primary_symbol_id"] is None and x["targets"] == [] and x["via_reference"] is False and x["candidates_truncated"] is False, "W5 unresolved xref mismatch", x)
    t1 = time.perf_counter()
    st1, d_search = direct.get("/api/v1/search?" + url_query([("snapshot_id", pin), ("q", truth["search"]["q"]), ("limit", truth["search"]["limit"])]))
    st2, d_prefix = direct.get("/api/v1/symbols/name-prefix?" + url_query([("snapshot_id", pin), ("prefix", truth["prefix"]["prefix"]), ("limit", truth["prefix"]["limit"])]))
    st3, d_xref = direct.get("/api/v1/xref?" + url_query([("snapshot_id", pin), ("path", truth["xref_unresolved"]["path"]), ("line", truth["xref_unresolved"]["line0"]), ("character", truth["xref_unresolved"]["character"])]))
    ensure([st1, st2, st3] == [200, 200, 200], "W5 direct HTTP status mismatch")
    ensure(d_search == s and d_prefix == p and d_xref == x, "W5 direct HTTP parity mismatch")
    ensure(len(direct.requests) - val_before == 3, "W5 validation HTTP count mismatch")
    ctx["t0"] = t0; ctx["t1"] = t1
    return {
        "pin": pin,
        "search": {"q": truth["search"]["q"], "limit": truth["search"]["limit"], "hits": s["hits"], "complete": s["complete"], "truncated": s["truncated"], "next_offset": s["next_offset"]},
        "prefix": {"prefix": truth["prefix"]["prefix"], "limit": p["limit"], "entries": p["entries"], "truncated": p["truncated"]},
        "xref_unresolved": {"path": truth["xref_unresolved"]["path"], "line0": truth["xref_unresolved"]["line0"], "character": truth["xref_unresolved"]["character"], "status": x["status"], "primary_symbol_id": x["primary_symbol_id"], "targets": x["targets"], "via_reference": x["via_reference"]},
        "http_parity_ok": True,
    }


def task_w6(ctx: dict[str, Any]) -> dict[str, Any]:
    truth = ctx["truth"]
    pin = ctx["pin_a"]
    direct = ctx["direct_a"]
    val_before = len(direct.requests)
    t0 = time.perf_counter()
    r_prefix = ctx["call"]("openxref_symbols_prefix", {"snapshot_id": pin, "prefix": truth["prefix"]})
    cands = select_exact_prefix_entries(r_prefix, truth["prefix"])
    ensure(len(cands) == truth["expected_candidate_count"], "W6 candidate count mismatch", cands)
    observed_locs = []
    refs_by_role: dict[str, Any] = {}
    sdk_loc_by_role: dict[str, Any] = {}
    sdk_refs_by_role: dict[str, Any] = {}
    for cand in cands:
        sid = cand["symbol_id"]
        r_loc = ctx["call"]("openxref_symbols_location", {"snapshot_id": pin, "symbol_id": sid})
        ensure(not r_loc["is_error"], "W6 location errored", r_loc["structured"])
        loc = r_loc["structured"]["response"]["location"]
        role = loc["role"]
        sdk_loc_by_role[role] = r_loc["structured"]["response"]
        observed_locs.append({
            "symbol_id": sid,
            "path": loc["path"], "raw_line1": loc["line"], "raw_col1": loc["col"], "raw_end_line1": loc["end_line"], "raw_end_col1": loc["end_col"],
            "role": role, "start_byte": loc["start_byte"], "end_byte": loc["end_byte"],
        })
        r_refs = ctx["call"]("openxref_refs", {"snapshot_id": pin, "symbol_id": sid, "limit": 20})
        ensure(not r_refs["is_error"], "W6 refs errored", r_refs["structured"])
        rb = r_refs["structured"]["response"]
        sdk_refs_by_role[role] = rb
        refs_by_role[role] = {
            "complete": rb["complete"],
            "references": [canonical_ref(r) for r in rb["references"]],
        }
    observed_locs_sorted = sorted(observed_locs, key=lambda x: (x["path"], x["raw_line1"]))
    expected_locs_sorted = sorted(
        [{
            "path": loc["path"],
            "raw_line1": loc["raw_line1"],
            "raw_col1": loc["raw_col1"],
            "raw_end_line1": loc["raw_end_line1"],
            "raw_end_col1": loc["raw_end_col1"],
            "role": loc["role"],
            "start_byte": loc["start_byte"],
            "end_byte": loc["end_byte"],
        } for loc in truth["locations"]],
        key=lambda x: (x["path"], x["raw_line1"]),
    )
    compare_keys = ("path", "raw_line1", "raw_col1", "raw_end_line1", "raw_end_col1", "role", "start_byte", "end_byte")
    observed_locs_compare = [{k: loc[k] for k in compare_keys} for loc in observed_locs_sorted]
    ensure(observed_locs_compare == expected_locs_sorted, "W6 locations mismatch", {"expected": expected_locs_sorted, "actual": observed_locs_compare})
    exp_def_refs = truth["refs_by_role"]["definition"]
    exp_decl_refs = truth["refs_by_role"]["declaration"]
    ensure(refs_by_role["definition"]["complete"] is True and refs_by_role["definition"]["references"] == exp_def_refs["references"], "W6 definition refs mismatch (expected empty)")
    exp_decl_expected = [{k: r[k] for k in ("path", "line0", "line1", "start_character", "end_character", "start_byte", "end_byte", "kind", "origins")} for r in exp_decl_refs["references"]]
    ensure(refs_by_role["declaration"]["complete"] is True and refs_by_role["declaration"]["references"] == exp_decl_expected, "W6 declaration refs mismatch", refs_by_role["declaration"])
    r_xref = ctx["call"]("openxref_xref", {"snapshot_id": pin, "path": truth["xref_call"]["path"], "line": truth["xref_call"]["line0"], "character": truth["xref_call"]["character"]})
    ensure(not r_xref["is_error"], "W6 xref errored", r_xref["structured"])
    xr = r_xref["structured"]["response"]
    ensure(xr["status"] == "resolved" and xr["via_reference"] is True, "W6 xref status mismatch", xr)
    tgt = xr["targets"][0]
    ensure(tgt.get("definition") is None, "W6 xref must not fabricate a definition")
    loc6 = tgt["location"]
    tx = truth["xref_call"]["target"]
    expected_loc6_mapped = {
        "path": tx["path"],
        "start_line": tx["start_line0"],
        "start_character": tx["start_character"],
        "end_line": tx["end_line0"],
        "end_character": tx["end_character"],
        "start_byte": tx["start_byte"],
        "end_byte": tx["end_byte"],
    }
    for key, expected_value in expected_loc6_mapped.items():
        ensure(loc6.get(key) == expected_value, f"W6 xref declaration {key} mismatch", {"expected": expected_value, "actual": loc6.get(key)})
    ensure(tgt.get("role") == tx["role"], "W6 xref target role mismatch", {"expected": tx["role"], "actual": tgt.get("role")})
    ensure(tgt.get("origins") == tx["origins"], "W6 xref target origins mismatch", {"expected": tx["origins"], "actual": tgt.get("origins")})
    t1 = time.perf_counter()
    st1, d_prefix = direct.get("/api/v1/symbols/name-prefix?" + url_query([("snapshot_id", pin), ("prefix", truth["prefix"])]))
    ensure(st1 == 200 and d_prefix == r_prefix["structured"]["response"], "W6 prefix direct parity mismatch")
    for cand in cands:
        sid = cand["symbol_id"]
        st, dloc = direct.get("/api/v1/symbols/location?" + url_query([("snapshot_id", pin), ("symbol_id", sid)]))
        ensure(st == 200, "W6 direct loc status mismatch")
        role = dloc["location"]["role"]
        ensure(dloc == sdk_loc_by_role[role], "W6 location SDK/HTTP parity mismatch")
        st_r, drefs = direct.get("/api/v1/refs?" + url_query([("snapshot_id", pin), ("symbol_id", sid), ("limit", 20)]))
        ensure(st_r == 200, "W6 refs direct status mismatch")
        ensure(drefs == sdk_refs_by_role[role], "W6 refs SDK/HTTP parity mismatch")
    st_x, d_xref = direct.get("/api/v1/xref?" + url_query([("snapshot_id", pin), ("path", truth["xref_call"]["path"]), ("line", truth["xref_call"]["line0"]), ("character", truth["xref_call"]["character"])]))
    ensure(st_x == 200 and d_xref == xr, "W6 xref direct parity mismatch")
    ctx["t0"] = t0; ctx["t1"] = t1
    return {
        "pin": pin,
        "auto_selected": False,
        "candidate_count": len(cands),
        "locations": observed_locs_sorted,
        "refs_by_role": refs_by_role,
        "xref_call": {
            "path": truth["xref_call"]["path"],
            "line0": truth["xref_call"]["line0"],
            "character": truth["xref_call"]["character"],
            "status": xr["status"],
            "via_reference": xr["via_reference"],
            "definition_is_null": True,
            "target": {
                **{k: loc6.get(k) for k in ("path", "start_line", "start_character", "end_line", "end_character", "start_byte", "end_byte")},
                "role": tgt.get("role"),
                "origins": tgt.get("origins"),
            },
        },
        "classification": "partial_declaration_definition_l1_gap",
        "http_parity_ok": True,
    }


def task_w7(ctx: dict[str, Any]) -> dict[str, Any]:
    truth = ctx["truth"]
    pin_a = ctx["pin_a"]
    pin_b = ctx["pin_b"]
    direct_a = ctx["direct_a"]
    direct_b = ctx["direct_b"]
    direct_a_before = len(direct_a.requests)
    direct_b_before = len(direct_b.requests)
    t0 = time.perf_counter()
    observed_calls = []
    # Wrong-pin calls on A (one request each, typed error, no response data).
    wrong_results = []
    for spec in truth["wrong_pin_calls"]:
        args = dict(spec["arguments"])
        r = ctx["call"](spec["tool"], args)
        ensure(r["is_error"] is True, f"W7 wrong-pin {spec['tool']} was not an error", r)
        st = r["structured"]
        ensure(st.get("code") == truth["wrong_pin_error"]["code"] and st.get("retryable") is truth["wrong_pin_error"]["retryable"], "W7 wrong-pin error envelope mismatch", st)
        ensure("response" not in st and "snapshot_id" not in st, "W7 wrong-pin error leaked response data", st)
        ensure(r["meta"].get("http_status") == 409 and "re-pin" in str(r["meta"].get("hint", "")), "W7 wrong-pin meta hint/http_status mismatch", r["meta"])
        wrong_results.append({"tool": spec["tool"], "arguments": args, "code": st["code"], "retryable": st["retryable"], "http_status": r["meta"].get("http_status"), "hint": r["meta"].get("hint"), "has_response_data": False, "error_structured": st})
    # Dirty worktree exclusion on A pinned snapshot.
    dfw = truth["dirty_fair_window"]
    r_tail = ctx["call"]("openxref_file", {"snapshot_id": pin_a, "path": "kernel/sched/fair.c", "start_line": dfw["requested_start_line"], "end_line": dfw["requested_end_line"]})
    ensure(not r_tail["is_error"], "W7 dirty tail file errored", r_tail["structured"])
    tail_resp = r_tail["structured"]["response"]
    ensure(tail_resp["lines"] == dfw["lines"], "W7 dirty tail lines differ from captured upstream blob", {"expected": dfw["lines"], "actual": tail_resp["lines"]})
    ensure(all(truth["dirty_literal"] not in line for line in tail_resp["lines"]), "W7 dirty marker leaked into pinned file read")
    ensure(r_tail["structured"]["limits"]["complete"] is True and r_tail["structured"]["limits"]["truncated"] is False, "W7 tail window limits mismatch")
    r_dsearch = ctx["call"]("openxref_search", {"snapshot_id": pin_a, "q": truth["dirty_search"]["q"], "limit": truth["dirty_search"]["limit"]})
    ensure(not r_dsearch["is_error"], "W7 dirty search errored", r_dsearch["structured"])
    ds = r_dsearch["structured"]["response"]
    ensure(ds["hits"] == [] and ds["complete"] is True and ds["truncated"] is False, "W7 dirty search returned hits or incomplete", ds)
    r_dfile = ctx["call"]("openxref_file", {"snapshot_id": pin_a, "path": truth["dirty_untracked_path"]})
    ensure(r_dfile["is_error"] is True and r_dfile["structured"].get("code") == truth["dirty_file"]["code"] and r_dfile["structured"].get("retryable") is False, "W7 dirty untracked file error mismatch", r_dfile["structured"])
    ensure(r_dfile["meta"].get("http_status") == 404, "W7 dirty untracked file HTTP status mismatch")
    # Generation A isolation from B-only real file.
    r_asearch = ctx["call"]("openxref_search", {"snapshot_id": pin_a, "q": truth["generation_b"]["search"]["q"], "limit": truth["generation_b"]["search"]["limit"]})
    ensure(not r_asearch["is_error"], "W7 A search rt symbol errored", r_asearch["structured"])
    asr = r_asearch["structured"]["response"]
    ensure(len(asr["hits"]) == truth["generation_b"]["a_search_rt_symbol_hits"] and asr["complete"] is True, "W7 generation A leaked B-only search hits", asr)
    r_afile = ctx["call"]("openxref_file", {"snapshot_id": pin_a, "path": truth["generation_b"]["extra_real_file"]["path"]})
    ensure(r_afile["is_error"] is True and r_afile["structured"].get("code") == "not_found", "W7 generation A exposed B-only file", r_afile["structured"])
    # Wrong pin B on A server.
    r_bpin_on_a = ctx["call"]("openxref_file", {"snapshot_id": pin_b, "path": "kernel/sched/fair.c", "start_line": 0, "end_line": 5})
    ensure(r_bpin_on_a["is_error"] is True and r_bpin_on_a["structured"].get("code") == "snapshot_mismatch", "W7 B pin on A server was not rejected", r_bpin_on_a["structured"])
    # B server SDK calls through client_b (recorded in ctx call_b with separate proxy).
    rb_search = ctx["call_b"]("openxref_search", {"snapshot_id": pin_b, "q": truth["generation_b"]["search"]["q"], "limit": truth["generation_b"]["search"]["limit"]})
    ensure(not rb_search["is_error"], "W7 B search errored", rb_search["structured"])
    bsr = rb_search["structured"]["response"]
    ensure(bsr["hits"] == truth["generation_b"]["search"]["hits"] and bsr["complete"] is True and bsr["truncated"] is False, "W7 generation B rt.c search hits mismatch", {"expected": truth["generation_b"]["search"]["hits"], "actual": bsr["hits"]})
    bfw = truth["generation_b"]["file_window"]
    rb_file = ctx["call_b"]("openxref_file", {"snapshot_id": pin_b, "path": bfw["path"], "start_line": bfw["start_line"], "end_line": bfw["end_line"]})
    ensure(not rb_file["is_error"], "W7 B file errored", rb_file["structured"])
    bf = rb_file["structured"]["response"]
    ensure(bf["lines"] == bfw["lines"] and bf["total_lines"] == bfw["total_lines"], "W7 generation B rt.c file lines mismatch")
    rb_a_pin = ctx["call_b"]("openxref_search", {"snapshot_id": pin_a, "q": "detach_tasks", "limit": 10})
    ensure(rb_a_pin["is_error"] is True and rb_a_pin["structured"].get("code") == "snapshot_mismatch", "W7 A pin on B server was not rejected", rb_a_pin["structured"])
    t1 = time.perf_counter()
    # Direct HTTP parity A.
    st_w1, dw1 = direct_a.get("/api/v1/search?" + url_query([("snapshot_id", truth["wrong_pin"]), ("q", truth["wrong_pin_calls"][0]["arguments"]["q"]), ("limit", truth["wrong_pin_calls"][0]["arguments"]["limit"])]))
    st_w2, dw2 = direct_a.get("/api/v1/refs?" + url_query([("snapshot_id", truth["wrong_pin"]), ("symbol_id", truth["wrong_pin_calls"][1]["arguments"]["symbol_id"]), ("limit", truth["wrong_pin_calls"][1]["arguments"]["limit"])]))
    ensure(st_w1 == 409 and dw1 == wrong_results[0]["error_structured"] and st_w2 == 409 and dw2 == wrong_results[1]["error_structured"], "W7 wrong-pin direct HTTP parity mismatch", {"w1": dw1, "w2": dw2})
    st_tail, d_tail = direct_a.get("/api/v1/file?" + url_query([("snapshot_id", pin_a), ("path", "kernel/sched/fair.c"), ("start_line", dfw["requested_start_line"]), ("end_line", dfw["requested_end_line"])]))
    st_ds, d_ds = direct_a.get("/api/v1/search?" + url_query([("snapshot_id", pin_a), ("q", truth["dirty_search"]["q"]), ("limit", truth["dirty_search"]["limit"])]))
    st_df, d_df = direct_a.get("/api/v1/file?" + url_query([("snapshot_id", pin_a), ("path", truth["dirty_untracked_path"])]))
    st_as, d_as = direct_a.get("/api/v1/search?" + url_query([("snapshot_id", pin_a), ("q", truth["generation_b"]["search"]["q"]), ("limit", truth["generation_b"]["search"]["limit"])]))
    st_af, d_af = direct_a.get("/api/v1/file?" + url_query([("snapshot_id", pin_a), ("path", truth["generation_b"]["extra_real_file"]["path"])]))
    st_bp, d_bp = direct_a.get("/api/v1/file?" + url_query([("snapshot_id", pin_b), ("path", "kernel/sched/fair.c"), ("start_line", 0), ("end_line", 5)]))
    ensure([st_tail, st_ds, st_df, st_as, st_af, st_bp] == [200, 200, 404, 200, 404, 409], "W7 direct A status mismatch")
    ensure(d_tail == tail_resp and d_ds == ds and d_df == r_dfile["structured"] and d_as == asr and d_af == r_afile["structured"] and d_bp == r_bpin_on_a["structured"], "W7 direct A parity mismatch")
    st_bs, d_bs = direct_b.get("/api/v1/search?" + url_query([("snapshot_id", pin_b), ("q", truth["generation_b"]["search"]["q"]), ("limit", truth["generation_b"]["search"]["limit"])]))
    st_bf, d_bf = direct_b.get("/api/v1/file?" + url_query([("snapshot_id", pin_b), ("path", bfw["path"]), ("start_line", bfw["start_line"]), ("end_line", bfw["end_line"])]))
    st_ba, d_ba = direct_b.get("/api/v1/search?" + url_query([("snapshot_id", pin_a), ("q", "detach_tasks"), ("limit", 10)]))
    ensure([st_bs, st_bf, st_ba] == [200, 200, 409], "W7 direct B status mismatch")
    ensure(d_bs == bsr and d_bf == bf and d_ba == rb_a_pin["structured"], "W7 direct B parity mismatch")
    ctx["t0"] = t0; ctx["t1"] = t1
    observed_wrong_calls = [{k: v for k, v in item.items() if k != "error_structured"} for item in wrong_results]
    return {
        "pin_a": pin_a,
        "pin_b": pin_b,
        "wrong_pin_calls": observed_wrong_calls,
        "dirty_fair_window": {
            "path": "kernel/sched/fair.c",
            "start_line": tail_resp["start_line"],
            "end_line": tail_resp["end_line"],
            "total_lines": tail_resp["total_lines"],
            "lines": tail_resp["lines"],
            "complete": r_tail["structured"]["limits"]["complete"],
            "truncated": r_tail["structured"]["limits"]["truncated"],
            "dirty_marker_absent": True,
        },
        "dirty_search": {"q": truth["dirty_search"]["q"], "limit": truth["dirty_search"]["limit"], "hits": ds["hits"], "complete": ds["complete"], "truncated": ds["truncated"]},
        "dirty_untracked_file": {"path": truth["dirty_untracked_path"], "code": r_dfile["structured"]["code"], "http_status": r_dfile["meta"].get("http_status"), "retryable": r_dfile["structured"]["retryable"]},
        "generation_b": {
            "pin_a": pin_a,
            "pin_b": pin_b,
            "pins_differ": pin_a != pin_b,
            "search": {"q": truth["generation_b"]["search"]["q"], "limit": truth["generation_b"]["search"]["limit"], "hits": bsr["hits"], "complete": bsr["complete"], "truncated": bsr["truncated"]},
            "file_window": {"path": bfw["path"], "start_line": bf["start_line"], "end_line": bf["end_line"], "total_lines": bf["total_lines"], "lines": bf["lines"]},
            "a_search_rt_hits": len(asr["hits"]),
            "a_file_rt_error_code": r_afile["structured"]["code"],
            "b_pin_on_a_code": r_bpin_on_a["structured"]["code"],
            "a_pin_on_b_code": rb_a_pin["structured"]["code"],
        },
        "http_parity_ok": True,
    }


TASK_FUNCTIONS = {
    "prefix_location_file_refs_chain": task_w1,
    "ambiguous_conditional_definitions": task_w2,
    "full_text_search_and_context_batch": task_w3,
    "stored_relationships_l1_absence": task_w4,
    "no_hit_unresolved_and_prefix_empty": task_w5,
    "declaration_definition_l1_gap": task_w6,
    "wrong_pin_dirty_and_generation_isolation": task_w7,
}


# ---------------------------------------------------------------------------
# Repeat runner.
# ---------------------------------------------------------------------------

def run_task_once(task_id: str, ctx_base: dict[str, Any]) -> dict[str, Any]:
    task = ctx_base["task"]
    truth = task["truth"]
    # Snapshot all metric sources before task.
    proxy_a = ctx_base["proxy_a"]
    proxy_b = ctx_base["proxy_b"]
    direct_a = ctx_base["direct_a"]
    direct_b = ctx_base["direct_b"]
    calls: list[dict[str, Any]] = []
    calls_b: list[dict[str, Any]] = []
    proxy_before_a = len(proxy_a.snapshot())
    proxy_before_b = len(proxy_b.snapshot())
    stdio_a_before = {k: ctx_base["client_a"]._log_size(k) for k in ("stdio_in.bin", "stdio_out.bin")}
    stdio_b_before = {k: ctx_base["client_b"]._log_size(k) for k in ("stdio_in.bin", "stdio_out.bin")}
    direct_before_a = len(direct_a.requests)
    direct_before_b = len(direct_b.requests)

    t_start = time.perf_counter()

    async def call_a(name: str, arguments: dict[str, Any]) -> dict[str, Any]:
        r = await ctx_base["client_a"].call(name, arguments)
        calls.append(r)
        return r

    async def call_b(name: str, arguments: dict[str, Any]) -> dict[str, Any]:
        r = await ctx_base["client_b"].call(name, arguments)
        calls_b.append(r)
        return r

    # Task functions are synchronous; bridge async SDK calls to sync via a small runner.
    # We run the async call sequence in a dedicated async coroutine below instead.
    raise NotImplementedError


async def run_task_async(task_id: str, clients: dict[str, Any], servers: dict[str, Any], direct_a: DirectHttpRecorder, direct_b: DirectHttpRecorder, proxy_a: RecordingProxy, proxy_b: RecordingProxy, pin_a: str, pin_b: str, task: dict[str, Any], timeout: float) -> dict[str, Any]:
    calls: list[dict[str, Any]] = []
    calls_b: list[dict[str, Any]] = []
    proxy_before_a = len(proxy_a.snapshot())
    proxy_before_b = len(proxy_b.snapshot())
    stdio_a_before = {k: clients["a"]._log_size(k) for k in ("stdio_in.bin", "stdio_out.bin")}
    stdio_b_before = {k: clients["b"]._log_size(k) for k in ("stdio_in.bin", "stdio_out.bin")}
    direct_before_a = len(direct_a.requests)
    direct_before_b = len(direct_b.requests)

    async def call_a(name: str, arguments: dict[str, Any]) -> dict[str, Any]:
        r = await clients["a"].call(name, arguments)
        calls.append(r)
        return r

    async def call_b(name: str, arguments: dict[str, Any]) -> dict[str, Any]:
        r = await clients["b"].call(name, arguments)
        calls_b.append(r)
        return r

    t0 = time.perf_counter()
    ctx = {
        "task": task,
        "truth": task["truth"],
        "client_a": clients["a"],
        "client_b": clients["b"],
        "direct_a": direct_a,
        "direct_b": direct_b,
        "pin_a": pin_a,
        "pin_b": pin_b,
        "call": None,
        "call_b": None,
    }
    # Task functions use a synchronous callable; bridge using an event loop helper is
    # unnecessary because we implement async versions inline via a tiny adapter:
    class SyncCallBridge:
        def __init__(self, fn, records):
            self.fn = fn
            self.records = records
        def __call__(self, name, args):
            # Cannot nest asyncio.run inside running loop; use a thread executor future.
            import concurrent.futures
            loop = asyncio.get_running_loop()
            fut = asyncio.run_coroutine_threadsafe(self.fn(name, args), loop)
            return fut.result(timeout=timeout + 5)
    # Actually task functions are sync and blocking on async calls; run them in a worker
    # thread while the main asyncio loop services SDK calls via run_coroutine_threadsafe.
    # Simpler refactor: execute task function in executor thread; inside it use loop
    # run_coroutine_threadsafe wrappers.
    loop = asyncio.get_running_loop()

    def sync_call_factory(fn, records):
        def call_sync(name, args):
            fut = asyncio.run_coroutine_threadsafe(fn(name, args), loop)
            r = fut.result(timeout=timeout + 10)
            return r
        return call_sync

    ctx["call"] = sync_call_factory(call_a, calls)
    ctx["call_b"] = sync_call_factory(call_b, calls_b)
    runner = TASK_FUNCTIONS[task_id]
    # Run task body in executor thread so main loop can service asyncio calls.
    observed = await loop.run_in_executor(None, runner, ctx)
    # Task t0/t1 are actual wall around SDK calls excluding direct HTTP validation
    # (placeholders set by runner).
    task_ms = round((ctx.get("t1", time.perf_counter()) - ctx.get("t0", t0)) * 1000.0, 3)
    proxy_items_a = proxy_a.snapshot()[proxy_before_a:]
    proxy_items_b = proxy_b.snapshot()[proxy_before_b:]
    stdio_a_after = {k: clients["a"]._log_size(k) for k in ("stdio_in.bin", "stdio_out.bin")}
    stdio_b_after = {k: clients["b"]._log_size(k) for k in ("stdio_in.bin", "stdio_out.bin")}
    direct_validation_a = direct_a.snapshot_since(direct_before_a)
    direct_validation_b = direct_b.snapshot_since(direct_before_b)
    exp_val = EXPECTED_VALIDATION_REQUESTS[task_id]
    ensure(
        direct_validation_a["requests"] == exp_val["a"] and direct_validation_b["requests"] == exp_val["b"],
        f"{task_id}: direct HTTP validation request count mismatch",
        {"expected": exp_val, "actual": {"a": direct_validation_a["requests"], "b": direct_validation_b["requests"]}},
    )
    all_calls = calls + calls_b
    # Validate per-call single HTTP request and SDK parity; every SDK tool call is 1 HTTP request.
    for c in all_calls:
        ensure(c["http"]["requests"] == 1, f"{task_id}: SDK call {c['name']} did not issue exactly one backend HTTP request", c["http"])
        ensure(c["protocol"]["request_bytes"] > 0 and c["protocol"]["response_bytes"] > 0, f"{task_id}: protocol byte logging missing for {c['name']}")
    expected = EXPECTED_HTTP_REQUESTS[task_id]
    total_proxy_requests = len(proxy_items_a) + len(proxy_items_b)
    ensure(len(all_calls) == expected and total_proxy_requests == expected, f"{task_id}: expected {expected} tool calls/HTTP requests, got calls={len(all_calls)} http={total_proxy_requests}")
    http_exchanges = []
    for item in proxy_items_a:
        http_exchanges.append({**item, "server": "A"})
    for item in proxy_items_b:
        http_exchanges.append({**item, "server": "B"})
    metrics = {
        "task_ms": task_ms,
        "sum_sdk_call_ms": round(sum(c["duration_ms"] for c in all_calls), 3),
        "sdk_call_count": len(all_calls),
        "http": {
            "requests": len(http_exchanges),
            "request_body_bytes": sum(x["request_body_bytes"] for x in http_exchanges),
            "response_body_bytes": sum(x["response_body_bytes"] for x in http_exchanges),
            "exchanges": http_exchanges,
        },
        "mcp_protocol_bytes": {
            "request_bytes": sum(c["protocol"]["request_bytes"] for c in all_calls),
            "response_bytes": sum(c["protocol"]["response_bytes"] for c in all_calls),
        },
        "effective_data_bytes": sum(c["effective_data_bytes"] for c in all_calls),
        "validation_http": {
            "a": direct_validation_a,
            "b": direct_validation_b,
        },
        "sdk_calls": [
            {
                "name": c["name"],
                "arguments": c["arguments"],
                "is_error": c["is_error"],
                "duration_ms": c["duration_ms"],
                "http_requests": c["http"]["requests"],
                "http_request_body_bytes": c["http"]["request_body_bytes"],
                "http_response_body_bytes": c["http"]["response_body_bytes"],
                "protocol_request_bytes": c["protocol"]["request_bytes"],
                "protocol_response_bytes": c["protocol"]["response_bytes"],
                "effective_data_bytes": c["effective_data_bytes"],
                "http_status": c["meta"].get("http_status"),
                "error_code": c["structured"].get("code") if c["is_error"] else None,
            }
            for c in all_calls
        ],
    }
    ensure(metrics["mcp_protocol_bytes"]["request_bytes"] > 0 and metrics["mcp_protocol_bytes"]["response_bytes"] > 0, f"{task_id}: protocol byte delta missing")
    classification = observed.get("classification", task["expected_classification"])
    status = "partial" if classification.startswith("partial_") else "success"
    return {
        "status": status,
        "classification": classification,
        "observed": observed,
        "metrics": metrics,
    }


# ---------------------------------------------------------------------------
# Main benchmark orchestration.
# ---------------------------------------------------------------------------

async def run_benchmark(args: argparse.Namespace) -> dict[str, Any]:
    tasks_doc = json.loads(TASKS_PATH.read_text(encoding="utf-8"))
    corpus_manifest = json.loads(CORPUS_MANIFEST_PATH.read_text(encoding="utf-8"))
    if tasks_doc.get("schema") != "openxref-mcp-real-project-workflow-tasks-v1":
        fail("task_manifest_invalid", "unexpected task manifest schema")
    if [t.get("id") for t in tasks_doc["tasks"]] != TASK_IDS:
        fail("task_manifest_invalid", "task manifest ids mismatch")
    sdk_info, mcp_module = load_official_sdk_client_class()
    build_info = parse_build_info(args.binary)
    binary_bytes = Path(args.binary).read_bytes()
    repo_head_result = subprocess.run(["git", "-C", str(ROOT), "rev-parse", "HEAD"], capture_output=True, text=True, timeout=30)
    repo_head = repo_head_result.stdout.strip() if repo_head_result.returncode == 0 else None
    work_dir = Path(tempfile.mkdtemp(prefix="openxref-mcp-real-project-"))
    servers: list[Server] = []
    proxies: list[RecordingProxy] = []
    clients: dict[str, Any] = {}
    report: dict[str, Any] = {
        "schema": SCHEMA,
        "ok": False,
        "status": "failed",
        "benchmark": {
            "script": "tools/bench-mcp-real-project.py",
            "tasks_manifest": "tools/real-project-mcp-workflow.tasks.json",
            "transport": "official MCP Python SDK mcp.client.stdio.stdio_client + ClientSession",
            "node_or_ui": "none (real stdio MCP SDK + real TCP xref serve)",
            "sequencing": "1 discarded warmup pass + measured warm repeats; SDK sessions reused warm",
            "repeats": args.repeats,
            "warmup": args.warmup,
            "python": platform.python_version(),
            "platform": f"{platform.system()} {platform.release()} {platform.machine()}",
            "latency_definition": "task_ms is wall time from the first official SDK stdio tool call through completion of the task's last in-task tool response, including official SDK/stdio transport overhead, loopback proxy HTTP, and in-process Python validation between calls; excludes direct HTTP validation traffic, server/index/capture startup, truth-manifest checks, and warmup. sum_sdk_call_ms is the sum of per-call SDK call_tool durations. Diagnostic only, not production SLO.",
            "metric_definitions": {
                "sdk_call_count": "official MCP Python SDK ClientSession.call_tool invocations in the task; every invocation must issue exactly one backend HTTP request",
                "http": "recording loopback proxy in front of real xref serve: request count and exact HTTP request/response body bytes (headers excluded); direct HTTP parity checks are recorded separately as validation_http and excluded from task HTTP totals",
                "mcp_protocol_bytes": "raw bytes written to and read from the official MCP SDK stdio transport during task tool calls (byte-size deltas of transparent binary tee logs around each call); includes JSON-RPC request/response framing, excludes initialize/initialized handshake, explicit tools/list schema-cache setup and process startup (recorded separately under sdk.session_setup); measured separately from HTTP body bytes",
                "effective_data_bytes": "canonical compact JSON byte length of each tool's effective response data; a byte-size unit only, not a token count and no token usage is estimated",
                "validation_http": "direct non-MCP loopback HTTP calls used solely to prove SDK/direct API parity; timed separately and excluded from task_ms and task HTTP byte totals",
            },
            "classification_taxonomy": {
                "correct": "all expected evidence for the task's declared evidence_class is present and matches frozen raw-Git-blob truth/pinned rt.c; L0/L1-only limits are stated",
                "partial": "expected evidence is only partly available and reported without guessing (ambiguous L1 candidates; declaration/definition split)",
                "missing": "negative control confirms expected absence/unresolved outcome (no-hit search, empty prefix, unresolved xref, absent dirty file) without fabricated evidence",
                "extra": "unexpected hit/candidate/definition/leaked dirty or generation content; expected count is zero and verifier fails any report claiming success with extra evidence",
                "unknown": "semantic scope not evidenced by the L1-only slice (stored SCIP relationships are empty; semantic relationship graph is unknown and not claimed)",
            },
        },
        "tasks": [],
    }
    primary_error: BaseException | None = None
    started_all = time.perf_counter()
    try:
        blobs_a = load_corpus(args, tasks_doc, corpus_manifest, work_dir)
        # Capture generation A (7 real files) and B (7 + real rt.c).
        repo_a, commit_a = create_capture_repo(work_dir, {k: v for k, v in blobs_a.items() if k != "kernel/sched/rt.c"}, "capture-a")
        rt_blob = blobs_a["kernel/sched/rt.c"]
        repo_b_files = {k: v for k, v in blobs_a.items() if k != "kernel/sched/rt.c"}
        repo_b_files["kernel/sched/rt.c"] = rt_blob
        repo_b, commit_b = create_capture_repo(work_dir, repo_b_files, "capture-b")
        verify_frozen_truth(tasks_doc, {k: v for k, v in blobs_a.items() if k != "kernel/sched/rt.c"}, rt_blob, corpus_manifest)
        # Verify git-show blobs in capture repos match hashes.
        for entry in corpus_manifest["corpus"]["files"]:
            data = git_show(repo_a, commit_a, entry["path"])
            if sha256_bytes(data) != entry["sha256"] or git_blob_sha1(data) != entry["git_blob_sha1"]:
                fail("truth_mismatch", f"capture A git show mismatch for {entry['path']}")
        rt_entry = tasks_doc["corpus"]["generation_b_extra_file"]
        rt_show = git_show(repo_b, commit_b, rt_entry["path"])
        if sha256_bytes(rt_show) != rt_entry["sha256"] or git_blob_sha1(rt_show) != rt_entry["git_blob_sha1"]:
            fail("truth_mismatch", "capture B rt.c git show mismatch")
        index_dir = work_dir / "index"
        run_checked(args.binary, ["index", str(repo_a), "-o", str(index_dir)], timeout=180)
        pin_a = (index_dir / "CURRENT").read_text(encoding="utf-8").strip()
        if not pin_a:
            fail("index_invalid", "generation A pin empty")
        # Build generation B into the same index directory; A remains addressable by explicit pin.
        run_checked(args.binary, ["index", str(repo_b), "-o", str(index_dir)], timeout=180)
        pin_b = (index_dir / "CURRENT").read_text(encoding="utf-8").strip()
        if not pin_b or pin_b == pin_a:
            fail("index_invalid", "generation B pin invalid or equals A")
        # Dirty A worktree AFTER A capture/index: mutation only in temporary worktree.
        marker = tasks_doc["tasks"][6]["truth"]["dirty_literal"]
        with open(repo_a / "kernel/sched/fair.c", "ab") as fh:
            fh.write(f"\n// {marker}\n".encode("utf-8"))
        (repo_a / "kernel/sched/dirty_live_only_mcp_bench.c").write_text(f"// {marker}\n", encoding="utf-8")
        dirty_status = run_checked("git", ["status", "--porcelain"], cwd=repo_a)
        ensure(dirty_status != "", "W7 dirty worktree setup failed")
        server_a = Server(args.binary, index_dir, repo_a, pin_a, args.timeout)
        servers.append(server_a)
        server_b = Server(args.binary, index_dir, repo_b, pin_b, args.timeout)
        servers.append(server_b)
        proxy_a = RecordingProxy(server_a.url, args.timeout)
        proxy_b = RecordingProxy(server_b.url, args.timeout)
        proxies.extend([proxy_a, proxy_b])
        direct_a = DirectHttpRecorder(server_a.url, args.timeout)
        direct_b = DirectHttpRecorder(server_b.url, args.timeout)
        # Official SDK clients over teed binary stdio + recording HTTP proxy.
        client_a = OfficialSdkClient(args.binary, proxy_a.url, proxy_a, repo_a, work_dir / "stdio-a", args.timeout)
        client_a.mcp_types = mcp_module.types
        client_b = OfficialSdkClient(args.binary, proxy_b.url, proxy_b, repo_b, work_dir / "stdio-b", args.timeout)
        client_b.mcp_types = mcp_module.types
        await client_a.__aenter__()
        clients["a"] = client_a
        await client_b.__aenter__()
        clients["b"] = client_b
        report["corpus"] = {
            "id": tasks_doc["corpus"]["id"],
            "repository": tasks_doc["corpus"]["repository"],
            "upstream_url": tasks_doc["corpus"]["upstream_url"],
            "tag": tasks_doc["corpus"]["tag"],
            "commit": tasks_doc["corpus"]["commit"],
            "slice_paths": tasks_doc["corpus"]["slice_paths"],
            "file_count": tasks_doc["corpus"]["file_count"],
            "total_bytes": tasks_doc["corpus"]["total_bytes"],
            "digest_sha256": tasks_doc["corpus"]["digest_sha256"],
            "truth_method": tasks_doc["corpus"]["truth_method"],
            "boundary": tasks_doc["corpus"]["boundary"],
            "language_coverage": tasks_doc["corpus"]["language_coverage"],
            "source_manifest": tasks_doc["corpus"]["source_manifest"],
            "generation_b_extra_file": tasks_doc["corpus"]["generation_b_extra_file"],
            "generation_b_note": tasks_doc["corpus"]["generation_b_note"],
            "capture": {
                "generation_a": {"capture_commit": commit_a, "files": len(corpus_manifest["corpus"]["files"]), "upstream_blobs_unchanged": True},
                "generation_b": {"capture_commit": commit_b, "files": len(repo_b_files), "upstream_blobs_unchanged": True},
                "worktree_dirty_after_index": True,
                "dirty_mutations": [
                    f"append {marker} to worktree kernel/sched/fair.c after A capture/index",
                    "add untracked kernel/sched/dirty_live_only_mcp_bench.c after A capture/index",
                ],
                "dirty_note": "Dirty mutations exist only in the temporary generation A worktree after capture; A pinned blobs remain byte-identical to the pinned upstream commit; B uses the clean seven-file real slice plus pinned real kernel/sched/rt.c from the same upstream commit.",
            },
        }
        report["binary"] = {
            "path": args.binary,
            "sha256": sha256_bytes(binary_bytes),
            "size": len(binary_bytes),
            "build_info": build_info,
            "repo_head": repo_head,
        }
        report["sdk"] = {
            "distribution": "mcp",
            "version": sdk_info["version"],
            "expected_version": EXPECTED_MCP_VERSION,
            "requirements_sha256": sdk_info.get("requirements_sha256"),
            "locked_dependencies": sdk_info.get("locked_dependencies"),
            "client_session": sdk_info.get("client_session"),
            "stdio_client": sdk_info.get("stdio_client"),
            "negotiated_protocol_version": client_a.protocol_negotiated,
            "stdio_wrapper": "tools/bench-mcp-real-project.py --stdio-tee (transparent binary relay measuring raw MCP stdio bytes)",
            "session_setup": {
                "a": client_a.setup_stats,
                "b": client_b.setup_stats,
            },
        }
        report["index"] = {
            "pin_a": pin_a,
            "pin_b": pin_b,
            "pins_differ": pin_a != pin_b,
            "index_format": build_info["index_format"],
            "task_manifest_schema": tasks_doc["schema"],
            "task_count": len(tasks_doc["tasks"]),
            "a_files": len(corpus_manifest["corpus"]["files"]),
            "b_files": len(repo_b_files),
        }
        report["context_merge_coverage"] = {
            "supported_item_kinds_exercised": ["file", "refs", "xref", "relationships"],
            "batches": [
                {"task": "prefix_location_file_refs_chain", "items": ["file", "refs"], "standalone_parity_verified": True},
                {"task": "full_text_search_and_context_batch", "items": ["file", "xref"], "standalone_parity_verified": True},
                {"task": "stored_relationships_l1_absence", "items": ["relationships"], "standalone_parity_verified": True},
            ],
            "unsupported_tools_not_claimed_mergeable": [
                "openxref_search",
                "openxref_symbols_prefix",
                "openxref_symbols_qualified",
                "openxref_symbols_location",
                "openxref_workspace",
            ],
            "note": "Only supported context item kinds file/xref/refs/relationships are compared alone vs merged and against direct HTTP; no claim is made that openxref_context can merge unsupported tools.",
        }
        # Warmup pass (discard metrics).
        for w in range(args.warmup):
            for task in tasks_doc["tasks"]:
                await run_task_async(task["id"], clients, {"a": server_a, "b": server_b}, direct_a, direct_b, proxy_a, proxy_b, pin_a, pin_b, task, args.timeout)
        results_by_task: dict[str, list[dict[str, Any]]] = {tid: [] for tid in TASK_IDS}
        repeat_totals: list[float] = []
        for r in range(args.repeats):
            total = 0.0
            for task in tasks_doc["tasks"]:
                try:
                    result = await run_task_async(task["id"], clients, {"a": server_a, "b": server_b}, direct_a, direct_b, proxy_a, proxy_b, pin_a, pin_b, task, args.timeout)
                except BaseException as exc:
                    result = {
                        "error": {"code": getattr(exc, "code", "task_error"), "message": getattr(exc, "message", str(exc)), "details": getattr(exc, "details", None)},
                        "metrics": {"task_ms": 0.0},
                        "status": "failed",
                        "classification": "failed",
                        "observed": None,
                    }
                meta_ok = (not result.get("error")) and result.get("status") == task["expected_status"] and result.get("classification") == task["expected_classification"]
                result["expected_status_ok"] = meta_ok and result.get("status") == task["expected_status"]
                result["expected_classification_ok"] = meta_ok and result.get("classification") == task["expected_classification"]
                if not meta_ok and not result.get("error"):
                    result["status"] = "failed"
                    result["classification"] = "unexpected"
                    result["expected_status_ok"] = False
                    result["expected_classification_ok"] = False
                result["repeat"] = r
                results_by_task[task["id"]].append(result)
                if result.get("metrics"):
                    total += float(result["metrics"].get("task_ms") or 0.0)
            repeat_totals.append(total)
        report_tasks = []
        for task in tasks_doc["tasks"]:
            reps = results_by_task[task["id"]]
            samples = [float(r.get("metrics", {}).get("task_ms") or 0.0) for r in reps]
            call_ms_samples = [float(r.get("metrics", {}).get("sum_sdk_call_ms") or 0.0) for r in reps]
            all_ok = all(
                not r.get("error") and r.get("status") == task["expected_status"] and r.get("classification") == task["expected_classification"]
                for r in reps
            )
            aggregate_http = {"requests": 0, "request_body_bytes": 0, "response_body_bytes": 0}
            aggregate_protocol = {"request_bytes": 0, "response_bytes": 0}
            aggregate_effective = 0
            aggregate_validation = {"requests": 0, "request_body_bytes": 0, "response_body_bytes": 0}
            for r in reps:
                m = r.get("metrics")
                if not m or "http" not in m:
                    continue
                aggregate_http["requests"] += m["http"]["requests"]
                aggregate_http["request_body_bytes"] += m["http"]["request_body_bytes"]
                aggregate_http["response_body_bytes"] += m["http"]["response_body_bytes"]
                aggregate_protocol["request_bytes"] += m["mcp_protocol_bytes"]["request_bytes"]
                aggregate_protocol["response_bytes"] += m["mcp_protocol_bytes"]["response_bytes"]
                aggregate_effective += m["effective_data_bytes"]
                aggregate_validation["requests"] += m["validation_http"]["a"]["requests"] + m["validation_http"]["b"]["requests"]
                aggregate_validation["request_body_bytes"] += m["validation_http"]["a"]["request_body_bytes"] + m["validation_http"]["b"]["request_body_bytes"]
                aggregate_validation["response_body_bytes"] += m["validation_http"]["a"]["response_body_bytes"] + m["validation_http"]["b"]["response_body_bytes"]
            report_tasks.append({
                "id": task["id"],
                "title": task["title"],
                "expected_status": task["expected_status"],
                "expected_classification": task["expected_classification"],
                "evidence_class": task["evidence_class"],
                "status": task["expected_status"] if all_ok else "failed",
                "classification": task["expected_classification"] if all_ok else "unexpected",
                "result_category": "partial" if task["expected_status"] == "partial" else "correct",
                "ok": all_ok,
                "truth": task["truth"],
                "repeats": reps,
                "aggregate": {
                    "task_ms": min_median_max(samples),
                    "sum_sdk_call_ms": min_median_max(call_ms_samples),
                    "http_totals_over_repeats": aggregate_http,
                    "mcp_protocol_bytes_total_over_repeats": aggregate_protocol,
                    "effective_data_bytes_total_over_repeats": aggregate_effective,
                    "validation_http_totals_over_repeats": aggregate_validation,
                },
            })
        report["tasks"] = report_tasks
        report["warm_repeats"] = {
            "repeats": args.repeats,
            "warmup_passes": args.warmup,
            "per_task_task_ms": {t["id"]: t["aggregate"]["task_ms"] for t in report_tasks},
            "per_task_sum_sdk_call_ms": {t["id"]: t["aggregate"]["sum_sdk_call_ms"] for t in report_tasks},
            "repeat_total_task_ms": min_median_max(repeat_totals),
            "timing_definition": report["benchmark"]["latency_definition"],
        }
        report["summary"] = {
            "task_count": len(report_tasks),
            "success_tasks": sum(1 for t in report_tasks if t["status"] == "success"),
            "partial_tasks": sum(1 for t in report_tasks if t["status"] == "partial"),
            "failed_tasks": sum(1 for t in report_tasks if t["status"] == "failed"),
            "expected_partial_tasks": [t["id"] for t in tasks_doc["tasks"] if t["expected_status"] == "partial"],
            "checked_repeats": args.repeats * len(report_tasks),
        }
        report["limitations"] = [
            "Seven-file real Linux v6.12 kernel/sched slice (plus pinned real kernel/sched/rt.c for generation B isolation); C source and C headers only, not a full kernel tree or buildable kernel; headers/types outside the slice are absent. No AOSP/Soong/private tree or paid external LLM is used.",
            "L1 tree-sitter heuristic evidence only for A slice (no SCIP/L2 origin): full-text hits, heuristic refs and declaration/definition gaps are distinguished from semantic references; resolved counts are diagnostics, not accuracy. Stored SCIP relationships are empty and must not be read as proof of no semantic edges (unknown semantic relationship scope is not claimed). Ambiguous candidates are reported partial without auto-selection, and declaration-only xref returns no fabricated definition.",
            "Official MCP Python SDK 1.27.0 real stdio_client + ClientSession transport over a local recording proxy to real xref mcp/serve; stdio tee is a transparent binary relay used only to count raw MCP protocol bytes. SDK initialize + tools/list schema-cache setup are recorded separately under sdk.session_setup and excluded from task metrics. No claim about LLM reasoning quality or external agent behavior is made.",
            "Local loopback warm repeats are diagnostic, not production SLO; latency includes official SDK/stdio transport overhead per declared definition; HTTP request counts and HTTP body bytes are measured separately from MCP stdio protocol bytes and effective JSON data bytes. effective_data_bytes is a byte-size unit only, not a token count and no token usage is estimated.",
            "Context merge coverage is limited to supported item kinds file/xref/refs/relationships; no claim is made that openxref_context merges unsupported tools such as search/prefix/qualified/location/workspace. Negative controls verify expected missing/unresolved/absent outcomes and generation/dirty isolation; classification uses correct/partial/missing/extra/unknown with extra claims treated as failure.",
            "Source file/document content is treated as ordinary data only and is never evaluated or executed as instructions by the benchmark; truth is derived from raw pinned Git blobs (git show) and pinned raw rt.c, never back-inferred from MCP/HTTP outputs.",
            "Output is written only to a new report target or stdout (existing files refused); temp capture/index/proxy/tee files stay in temp storage and are cleaned up.",
        ]
        report["ok"] = all(t["ok"] for t in report_tasks)
        report["status"] = "success" if report["ok"] else "failed"
        if not report["ok"]:
            primary_error = BenchError("task_validation_failed", "one or more benchmark tasks did not match frozen expected status/evidence")
    except BaseException as exc:
        primary_error = exc
        report["ok"] = False
        report["status"] = "failed"
        import traceback
        report["error"] = {
            "code": getattr(exc, "code", "internal_error"),
            "message": getattr(exc, "message", str(exc)),
            "details": getattr(exc, "details", None) if isinstance(exc, BenchError) else traceback.format_exc(),
        }
    finally:
        for key in ("a", "b"):
            client = clients.get(key)
            if client is not None:
                await client.aclose()
        for proxy in proxies:
            try:
                proxy.stop()
            except Exception:
                pass
        for server in servers:
            try:
                server.stop()
            except Exception:
                pass
        try:
            shutil.rmtree(work_dir, ignore_errors=True)
        except Exception:
            pass
    report["benchmark"]["elapsed_ms"] = round((time.perf_counter() - started_all) * 1000.0, 3)
    return report, primary_error


def main(argv: list[str] | None = None) -> int:
    argv = list(sys.argv[1:] if argv is None else argv)
    if argv and argv[0] == "--stdio-tee":
        return run_stdio_tee(argv)
    args = None
    try:
        args = parse_args(argv)
        report, primary_error = asyncio.run(run_benchmark(args))
    except BenchError as exc:
        report = {"schema": SCHEMA, "ok": False, "status": "failed", "error": {"code": exc.code, "message": exc.message, "details": exc.details}}
        primary_error = exc
    except Exception as exc:
        report = {"schema": SCHEMA, "ok": False, "status": "failed", "error": {"code": "internal_error", "message": str(exc), "details": None}}
        primary_error = exc
    text = json.dumps(report, ensure_ascii=False, indent=2) + "\n"
    if args is None or args.out == "-":
        sys.stdout.write(text)
        sys.stdout.flush()
        if primary_error is not None:
            sys.stderr.write(f"mcp real-project benchmark failed: {getattr(primary_error, 'code', 'error')}: {getattr(primary_error, 'message', str(primary_error))}\n")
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
        payload = {"schema": SCHEMA, "ok": False, "status": "failed", "error": {"code": "output_exists", "message": f"refusing to overwrite existing output target: {args.out}"}}
        sys.stdout.write(json.dumps(payload, ensure_ascii=False, indent=2) + "\n")
        return 1
    except OSError as exc:
        if getattr(exc, "errno", None) == errno.ELOOP:
            payload = {"schema": SCHEMA, "ok": False, "status": "failed", "error": {"code": "output_symlink", "message": f"refusing symlink output target: {args.out}"}}
        else:
            payload = {"schema": SCHEMA, "ok": False, "status": "failed", "error": {"code": "output_failed", "message": f"could not write new report target {args.out}: {exc}"}}
        sys.stdout.write(json.dumps(payload, ensure_ascii=False, indent=2) + "\n")
        return 1
    if primary_error is not None:
        sys.stderr.write(f"mcp real-project benchmark failed: {getattr(primary_error, 'code', 'error')}: {getattr(primary_error, 'message', str(primary_error))}\n")
    return 0 if report.get("ok") else 1


if __name__ == "__main__":
    sys.exit(main())
