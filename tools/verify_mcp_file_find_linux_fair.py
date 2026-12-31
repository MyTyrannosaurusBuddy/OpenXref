#!/usr/bin/env python3
"""Real public Linux v6.12 fair.c check for #163 MCP openxref_file_find.

Reads the pinned public kernel/sched/fair.c from the frozen Linux v6.12 slice
manifest, builds a temporary Git repo/index, starts real loopback `xref serve`
plus `xref mcp`, calls the MCP tool with an explicit pin, and compares the
first 20 `update_load_avg` entries (0-based half-open UTF-16 + UTF-8 bytes)
against an independent raw `git show` blob oracle and direct pinned HTTP.
"""

from __future__ import annotations

import argparse
import hashlib
import http.client
import http.server
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
FAIR_URL = "https://raw.githubusercontent.com/torvalds/linux/adc218676eef25575469234709c2d87185ca223a/kernel/sched/fair.c"
FAIR_SHA256 = "48c485811e4d20cca0204ea75a24da71777e42a66b6ce158f8ece09132635d7d"
FAIR_BYTES = 373040
FAIR_PATH = "kernel/sched/fair.c"
NEEDLE = "update_load_avg"
LIMIT = 20


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def utf16_units(text: str) -> int:
    return len(text.encode("utf-16-le")) // 2


def oracle_entries(blob: bytes, needle: str, limit: int) -> dict[str, Any]:
    needle_bytes = needle.encode("utf-8")
    entries: list[dict[str, int]] = []
    matches_seen = 0
    outcome = "complete"
    start = 0
    while True:
        index = blob.find(needle_bytes, start)
        if index < 0:
            break
        matches_seen += 1
        if len(entries) < limit:
            line = blob.count(b"\n", 0, index)
            line_start = blob.rfind(b"\n", 0, index) + 1
            prefix = blob[line_start:index].decode("utf-8")
            character = utf16_units(prefix)
            entries.append(
                {
                    "line": line,
                    "character": character,
                    "end_line": line,
                    "end_character": character + utf16_units(needle),
                    "byte_start": index,
                    "byte_end": index + len(needle_bytes),
                }
            )
        else:
            outcome = "truncated"
            break
        start = index + 1
    return {"entries": entries, "outcome": outcome, "matches_seen": matches_seen}


class RecordingProxy:
    def __init__(self, target_port: int):
        self.requests: list[dict[str, Any]] = []
        self.lock = threading.Lock()
        proxy = self

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, fmt: str, *args: Any) -> None:  # noqa: A003
                pass

            def do_GET(self) -> None:  # noqa: N802
                with proxy.lock:
                    proxy.requests.append({"method": "GET", "target": self.path})
                try:
                    conn = http.client.HTTPConnection("127.0.0.1", target_port, timeout=30)
                    conn.request("GET", self.path, headers={"Accept": "application/json"})
                    response = conn.getresponse()
                    data = response.read()
                    status = response.status
                    content_type = response.getheader("Content-Type") or "application/json"
                    conn.close()
                except Exception as exc:  # pragma: no cover - diagnostic only
                    data = json.dumps({"error": str(exc), "code": "internal", "retryable": False}).encode()
                    status = 502
                    content_type = "application/json"
                self.send_response(status)
                self.send_header("Content-Type", content_type)
                self.send_header("Content-Length", str(len(data)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(data)
                self.close_connection = True

        self.httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.httpd.daemon_threads = True
        self.port = int(self.httpd.server_address[1])
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
        self.thread.start()

    def close(self) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()
        self.thread.join(timeout=5)


class RawMcp:
    def __init__(self, binary: str, backend: str):
        self.proc = subprocess.Popen(
            [binary, "mcp", "--backend", backend],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
        )
        self.next_id = 0
        self._closed = False

    def request(self, method: str, params: dict[str, Any] | None = None) -> dict[str, Any]:
        self.next_id += 1
        message: dict[str, Any] = {"jsonrpc": "2.0", "id": self.next_id, "method": method}
        if params is not None:
            message["params"] = params
        assert self.proc.stdin and self.proc.stdout
        self.proc.stdin.write(json.dumps(message, ensure_ascii=False) + "\n")
        self.proc.stdin.flush()
        line = self.proc.stdout.readline()
        if not line:
            err = self.proc.stderr.read() if self.proc.stderr else ""
            raise RuntimeError(f"xref mcp closed stdout: {err[-1000:]}")
        parsed = json.loads(line)
        if parsed.get("id") != self.next_id:
            raise RuntimeError(f"unexpected response id: {parsed}")
        return parsed

    def notify(self, method: str, params: dict[str, Any] | None = None) -> None:
        message: dict[str, Any] = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            message["params"] = params
        assert self.proc.stdin
        self.proc.stdin.write(json.dumps(message) + "\n")
        self.proc.stdin.flush()

    def close(self) -> str:
        if self._closed:
            return ""
        self._closed = True
        stdin = self.proc.stdin
        if stdin is not None:
            try:
                if not stdin.closed:
                    stdin.close()
            finally:
                # Popen.communicate() must not touch an already-closed stream.
                self.proc.stdin = None
        try:
            _, stderr = self.proc.communicate(timeout=10)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            _, stderr = self.proc.communicate(timeout=10)
        return stderr or ""


def http_get_json(port: int, path: str, timeout: float = 20.0) -> tuple[int, Any]:
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    conn.request("GET", path, headers={"Accept": "application/json"})
    response = conn.getresponse()
    raw = response.read()
    conn.close()
    return response.status, json.loads(raw.decode("utf-8"))


def remove_tree_with_retry(root: Path, attempts: int = 10) -> None:
    """Remove a temporary work tree, tolerating read-only Git object files."""
    for _ in range(attempts):
        if not root.exists():
            return

        def _onerror(func, failed_path, _exc_info):
            try:
                os.chmod(failed_path, 0o700)
                func(failed_path)
            except Exception:
                pass

        shutil.rmtree(root, onerror=_onerror)
        if not root.exists():
            return
        time.sleep(0.05)
    if root.exists():
        raise OSError(f"temporary directory still exists: {root}")


def load_fair(path: str | None) -> bytes:
    if path:
        data = Path(path).read_bytes()
    else:
        with urllib.request.urlopen(FAIR_URL, timeout=60) as response:
            data = response.read()
    if len(data) != FAIR_BYTES or sha256_bytes(data) != FAIR_SHA256:
        raise SystemExit(
            f"fair.c mismatch: bytes={len(data)} sha256={sha256_bytes(data)} expected={FAIR_BYTES}/{FAIR_SHA256}"
        )
    return data


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default=os.environ.get("XREF_BIN") or str(ROOT / "target" / "debug" / ("xref.exe" if os.name == "nt" else "xref")))
    parser.add_argument("--fair-c", default="", help="optional local pinned fair.c path (otherwise fetched from pinned raw URL)")
    args = parser.parse_args(argv)
    binary = str(Path(args.binary).resolve())
    work: Path | None = None
    server = None
    proxy = None
    mcp = None
    report: dict[str, Any] | None = None
    failure: dict[str, str] | None = None
    cleanup_errors: list[str] = []
    try:
        fair = load_fair(args.fair_c or None)
        work = Path(tempfile.mkdtemp(prefix="openxref-mcp-file-find-fair-"))
        repo = work / "repo"
        index = work / "index"
        target = repo / FAIR_PATH
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(fair)
        def git(*git_args: str) -> str:
            result = subprocess.run(["git", "-C", str(repo), *git_args], capture_output=True, text=True, timeout=60)
            if result.returncode != 0:
                raise RuntimeError(f"git {git_args} failed: {result.stderr}")
            return result.stdout.strip()
        subprocess.run(["git", "init", "-q", str(repo)], check=True, timeout=60)
        git("config", "user.email", "file-find-fair@example.test")
        git("config", "user.name", "File Find Fair Test")
        git("config", "core.autocrlf", "false")
        git("add", "-A")
        git("commit", "-q", "-m", "linux v6.12 fair.c fixture")
        commit = git("rev-parse", "HEAD")
        blob = subprocess.check_output(["git", "-C", str(repo), "show", f"{commit}:{FAIR_PATH}"], timeout=60)
        if blob != fair:
            raise RuntimeError("raw git blob differs from downloaded fair.c")
        oracle = oracle_entries(blob, NEEDLE, LIMIT)
        index_result = subprocess.run([binary, "index", str(repo), "-o", str(index)], capture_output=True, text=True, timeout=120)
        if index_result.returncode != 0:
            raise RuntimeError(f"xref index failed: {index_result.stderr[-1000:]}")
        pin = (index / "CURRENT").read_text(encoding="utf-8").strip()
        port = free_port()
        server = subprocess.Popen(
            [binary, "serve", "-i", str(index), "-r", str(repo), "--snapshot", pin, "-p", str(port), "--bind", "127.0.0.1"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            text=True,
        )
        deadline = time.monotonic() + 30
        while True:
            if server.poll() is not None:
                raise RuntimeError(f"xref serve exited early: {server.stderr.read() if server.stderr else ''}")
            try:
                status, health = http_get_json(port, "/api/v1/health", timeout=2)
                if status == 200 and health.get("ready") is True:
                    break
            except OSError:
                pass
            if time.monotonic() > deadline:
                raise RuntimeError("xref serve did not become ready")
            time.sleep(0.05)
        proxy = RecordingProxy(port)
        mcp = RawMcp(binary, f"http://127.0.0.1:{proxy.port}")
        init = mcp.request("initialize", {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "file-find-fair", "version": "1.0"}})
        instructions = init["result"]["instructions"]
        if "openxref_file_find" not in instructions:
            raise RuntimeError("instructions missing openxref_file_find")
        mcp.notify("notifications/initialized", {})
        tool_args = {"snapshot_id": pin, "path": FAIR_PATH, "needle": NEEDLE, "limit": LIMIT}
        response = mcp.request("tools/call", {"name": "openxref_file_find", "arguments": tool_args})
        result = response["result"]
        if result.get("isError") is not False:
            raise RuntimeError(f"MCP file_find failed: {result}")
        structured = result["structuredContent"]
        text_json = json.loads(result["content"][0]["text"])
        if text_json != structured:
            raise RuntimeError("text JSON != structuredContent")
        query = "&".join(
            f"{urllib.parse.quote(k, safe='')}={urllib.parse.quote(str(v), safe='')}"
            for k, v in tool_args.items()
        )
        direct_status, direct = http_get_json(port, "/api/v1/file/find?" + query)
        if direct_status != 200:
            raise RuntimeError(f"direct HTTP failed: {direct_status} {direct}")
        find_response = structured["response"]
        if find_response != direct:
            raise RuntimeError("MCP response differs from direct pinned HTTP")
        if set(find_response.keys()) != {"snapshot_id", "path", "needle", "limit", "entries", "outcome", "work"}:
            raise RuntimeError(f"unexpected response fields: {sorted(find_response.keys())}")
        if find_response["snapshot_id"] != pin or find_response["path"] != FAIR_PATH or find_response["needle"] != NEEDLE or find_response["limit"] != LIMIT:
            raise RuntimeError("response identity mismatch")
        if find_response["entries"] != oracle["entries"] or find_response["outcome"] != oracle["outcome"]:
            raise RuntimeError(f"oracle mismatch: response={find_response} oracle={oracle}")
        work_obj = find_response["work"]
        if (
            work_obj.get("matches_seen") != oracle["matches_seen"]
            or work_obj.get("entries_returned") != len(oracle["entries"])
            or work_obj.get("files_read") != 1
            or work_obj.get("files_scanned") != 1
            or work_obj.get("scan_budget_bytes") != 8388608
            or work_obj.get("bytes_read") != len(blob)
        ):
            raise RuntimeError(f"work mismatch: {work_obj}")
        if find_response["outcome"] != "truncated" or len(find_response["entries"]) != 20 or work_obj["matches_seen"] != 21:
            raise RuntimeError("fair.c update_load_avg is expected to be bounded at exactly first 20 entries with K+1 lookahead")
        if len(proxy.requests) != 1:
            raise RuntimeError(f"expected exactly one backend request, got {proxy.requests}")
        parsed = urllib.parse.urlsplit(proxy.requests[0]["target"])
        if proxy.requests[0]["method"] != "GET" or parsed.path != "/api/v1/file/find":
            raise RuntimeError(f"unexpected backend request: {proxy.requests[0]}")
        qs = urllib.parse.parse_qs(parsed.query, keep_blank_values=True)
        if qs != {"snapshot_id": [pin], "path": [FAIR_PATH], "needle": [NEEDLE], "limit": [str(LIMIT)]}:
            raise RuntimeError(f"query mismatch: {qs}")
        entries = find_response["entries"]
        report = {
            "ok": True,
            "schema": "openxref-mcp-file-find-linux-fair-check-v1",
            "public_corpus": {
                "repository": "torvalds/linux",
                "tag": "v6.12",
                "commit": "adc218676eef25575469234709c2d87185ca223a",
                "path": FAIR_PATH,
                "bytes": len(fair),
                "sha256": sha256_bytes(fair),
                "url": FAIR_URL,
            },
            "pin": pin,
            "tool": "openxref_file_find",
            "arguments": tool_args,
            "outcome": find_response["outcome"],
            "entry_count": len(entries),
            "first_entry": entries[0],
            "last_entry": entries[-1],
            "entries_sha256": sha256_bytes(json.dumps(entries, separators=(",", ":")).encode()),
            "entries_match_raw_git_blob_oracle": True,
            "http_response_parity": True,
            "text_equals_structured_content": True,
            "work": work_obj,
            "backend_requests": len(proxy.requests),
            "backend_request_method_path": f"{proxy.requests[0]['method']} {parsed.path}",
            "query_values_match_literal": True,
            "source_auto_read_requests": 0,
            "limitation": "Single public fair.c file from the pinned Linux v6.12 sched slice; not a full kernel tree, not a latency/SLO claim, no source content read by the adapter beyond the fixed /api/v1/file/find backend route.",
        }
    except Exception as exc:
        failure = {"code": "fair_check_failed", "message": type(exc).__name__}
    finally:
        # Staged cleanup: a failure in one step must not skip the others.
        if mcp is not None:
            try:
                mcp.close()
            except Exception as exc:
                cleanup_errors.append(f"mcp:{type(exc).__name__}")
        if proxy is not None:
            try:
                proxy.close()
            except Exception as exc:
                cleanup_errors.append(f"proxy:{type(exc).__name__}")
        if server is not None:
            try:
                if server.poll() is None:
                    server.kill()
                server.wait(timeout=10)
                if server.stderr is not None:
                    server.stderr.close()
            except Exception as exc:
                cleanup_errors.append(f"server:{type(exc).__name__}")
        if work is not None:
            try:
                remove_tree_with_retry(work)
            except Exception as exc:
                cleanup_errors.append(f"workdir:{type(exc).__name__}")
            if work.exists():
                cleanup_errors.append("workdir:still_exists")
    if report is not None and failure is None and not cleanup_errors:
        print(json.dumps(report, ensure_ascii=False, indent=2))
        return 0
    payload = {
        "ok": False,
        "status": "failed",
        "schema": "openxref-mcp-file-find-linux-fair-check-v1",
        "error": {
            "code": "cleanup_failed" if cleanup_errors else (failure or {}).get("code", "fair_check_failed"),
            "message": "cleanup did not complete cleanly" if cleanup_errors else (failure or {}).get("message", "fair check failed"),
            "cleanup_error_count": len(cleanup_errors),
        },
    }
    print(json.dumps(payload, ensure_ascii=False, indent=2))
    return 1


if __name__ == "__main__":
    sys.exit(main())
