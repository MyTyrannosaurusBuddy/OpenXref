#!/usr/bin/env python3
"""Regression tests for tools/bench-frozen-api.py (no private data)."""

from __future__ import annotations

import importlib.util
import json
import subprocess
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlparse

TOOL_PATH = Path(__file__).with_name("bench-frozen-api.py")
spec = importlib.util.spec_from_file_location("bench_frozen_api", TOOL_PATH)
module = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(module)


class MockHandler(BaseHTTPRequestHandler):
    status_override = None
    requests_seen = 0
    lock = threading.Lock()

    def log_message(self, format, *args):  # noqa: A002 - silence test server
        return

    def do_GET(self):  # noqa: N802
        parsed = urlparse(self.path)
        with self.lock:
            type(self).requests_seen += 1
        if self.status_override is not None:
            status = self.status_override
            payload = {"error": "forced failure", "code": "internal", "retryable": False}
        elif parsed.path == "/api/v1/health":
            status = 200
            payload = {
                "status": "ok",
                "ready": True,
                "active_jobs": 0,
                "available_workers": 4,
                "overloaded": False,
                "failed_checks": [],
            }
        elif parsed.path == "/api/v1/tree":
            status = 200
            payload = {"entries": [{"path": "src", "dir": True}], "snapshot_id": "snap"}
        elif parsed.path == "/api/v1/file":
            status = 200
            payload = {"lines": ["int value = 1;"], "start_line": 0, "end_line": 1, "snapshot_id": "snap"}
        elif parsed.path == "/api/v1/search":
            status = 200
            payload = {
                "hits": [{"path": "src/sample.c", "line": 1}],
                "complete": True,
                "truncated": False,
                "snapshot_id": "snap",
            }
        else:
            status = 404
            payload = {"error": "not found", "code": "not_found", "retryable": False}
        body = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def start_server(status_override=None):
    handler = type(
        "ConfiguredHandler",
        (MockHandler,),
        {"status_override": status_override, "requests_seen": 0, "lock": threading.Lock()},
    )
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, handler


def write_config(directory: Path, base_url: str | None = None) -> Path:
    config = {
        "snapshot_label": "fixed-pin-test",
        "health_path": "/api/v1/health",
        "light": [
            {"label": "path-01", "kind": "tree", "path": "/api/v1/tree?path=src&snapshot_id=snap"},
            {"label": "window-01", "kind": "file", "path": "/api/v1/file?path=src/a.c&snapshot_id=snap"},
        ],
        "heavy": [
            {"label": "search-01", "kind": "search", "path": "/api/v1/search?q=sample&snapshot_id=snap"},
        ],
    }
    path = directory / "config.json"
    path.write_text(json.dumps(config), encoding="utf-8")
    return path


class BenchFrozenApiTests(unittest.TestCase):
    def test_percentile_and_latency_summary(self):
        values = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0]
        self.assertEqual(module.percentile(values, 0.50), 5.0)
        self.assertEqual(module.percentile(values, 0.95), 10.0)
        self.assertIsNone(module.percentile([], 0.95))
        summary = module.latency_summary([1.0, 2.0, 3.0])
        self.assertEqual(summary["count"], 3)
        self.assertEqual(summary["p50_ms"], 2.0)
        self.assertEqual(summary["min_ms"], 1.0)
        self.assertEqual(summary["max_ms"], 3.0)
        self.assertEqual(module.latency_summary([])["p50_ms"], None)

    def test_classification_separates_success_busy_partial_error(self):
        self.assertEqual(module.classify_response(200, {"entries": []}, "tree"), "success")
        self.assertEqual(
            module.classify_response(200, {"complete": True, "truncated": False}, "search"),
            "success",
        )
        self.assertEqual(
            module.classify_response(200, {"complete": False, "truncated": True}, "search"),
            "partial",
        )
        # refs first-page pagination is normal; only evidence/budget flags are partial.
        self.assertEqual(
            module.classify_response(
                200, {"complete": False, "next_cursor": "c1", "evidence_partial": False}, "refs"
            ),
            "success",
        )
        self.assertEqual(
            module.classify_response(
                200, {"complete": False, "evidence_partial": True, "partial_reason": "budget"}, "refs"
            ),
            "partial",
        )
        self.assertEqual(
            module.classify_response(200, {"candidates_truncated": True}, "xref"), "partial"
        )
        self.assertEqual(module.classify_response(503, {"code": "busy"}, "search"), "busy")
        self.assertEqual(module.classify_response(200, {"code": "busy"}, "search"), "busy")
        self.assertEqual(module.classify_response(500, {"error": "boom"}, "search"), "error")
        self.assertEqual(module.classify_response(200, None, "search"), "error")

    def test_load_config_validation(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            config = write_config(directory)
            loaded = module.load_config(config)
            self.assertEqual(len(loaded["light"]), 2)
            self.assertEqual(len(loaded["heavy"]), 1)
            for bad in (
                {"light": [], "heavy": [{"label": "x", "kind": "search", "path": "/api/v1/search"}]},
                {"light": [{"label": "x", "kind": "tree", "path": "/v1/tree"}], "heavy": [{"label": "y", "kind": "search", "path": "/api/v1/search"}]},
                {"light": [{"label": "x", "kind": "tree"}], "heavy": [{"label": "y", "kind": "search", "path": "/api/v1/search"}]},
            ):
                path = directory / "bad.json"
                path.write_text(json.dumps(bad), encoding="utf-8")
                with self.assertRaises(ValueError):
                    module.load_config(path)

    def test_end_to_end_smoke_against_local_http_server(self):
        server, handler = start_server()
        try:
            base = f"http://127.0.0.1:{server.server_address[1]}"
            with tempfile.TemporaryDirectory() as tmp:
                directory = Path(tmp)
                config = write_config(directory)
                out = directory / "results.json"
                command = [
                    sys.executable,
                    str(TOOL_PATH),
                    "--base-url",
                    base,
                    "--config",
                    str(config),
                    "--out",
                    str(out),
                    "--light-rounds",
                    "2",
                    "--heavy-rounds",
                    "2",
                    "--mixed-light-rounds",
                    "2",
                    "--recovery-rounds",
                    "1",
                    "--light-concurrency",
                    "1",
                    "--heavy-concurrency",
                    "1",
                    "--mixed-light-concurrency",
                    "2",
                    "--mixed-heavy-concurrency",
                    "2",
                    "--health-interval-ms",
                    "5",
                    "--env-condition",
                    "unit-test",
                ]
                result = subprocess.run(command, capture_output=True, text=True, timeout=30)
                self.assertEqual(result.returncode, 0, result.stderr)
                payload = json.loads(out.read_text(encoding="utf-8"))
                self.assertEqual(payload["status"], "passed")
                self.assertTrue(payload["accounting_ok"])
                self.assertEqual(payload["worker_errors"], [])
                phases = payload["phases"]
                self.assertEqual(phases["light_alone"]["total_requests"], 4)
                self.assertEqual(phases["light_alone"]["success"], 4)
                self.assertEqual(phases["heavy_alone"]["total_requests"], 2)
                self.assertEqual(phases["heavy_alone"]["success"], 2)
                self.assertEqual(phases["mixed_light"]["total_requests"], 4)
                self.assertEqual(phases["mixed_light"]["success"], 4)
                self.assertGreater(phases["mixed_heavy"]["success"], 0)
                self.assertEqual(phases["recovery"]["total_requests"], 2)
                self.assertEqual(phases["recovery"]["success"], 2)
                self.assertTrue(payload["health_after"]["ready"])
                overlap = payload["mixed_overlap"]
                self.assertEqual(
                    overlap["heavy_completed_before_light"]
                    + overlap["heavy_completed_during_light"]
                    + overlap["heavy_completed_after_light"],
                    overlap["heavy_total"],
                )
                self.assertEqual(overlap["heavy_total"], phases["mixed_heavy"]["total_requests"])
        finally:
            server.shutdown()
            server.server_close()

    def test_http_failures_are_counted_and_fail_status(self):
        server, handler = start_server(status_override=500)
        try:
            base = f"http://127.0.0.1:{server.server_address[1]}"
            with tempfile.TemporaryDirectory() as tmp:
                directory = Path(tmp)
                config = write_config(directory)
                out = directory / "results.json"
                command = [
                    sys.executable,
                    str(TOOL_PATH),
                    "--base-url",
                    base,
                    "--config",
                    str(config),
                    "--out",
                    str(out),
                    "--light-rounds",
                    "1",
                    "--heavy-rounds",
                    "1",
                    "--mixed-light-rounds",
                    "0",
                    "--recovery-rounds",
                    "0",
                ]
                result = subprocess.run(command, capture_output=True, text=True, timeout=30)
                self.assertNotEqual(result.returncode, 0)
                payload = json.loads(out.read_text(encoding="utf-8"))
                self.assertEqual(payload["status"], "failed")
                self.assertTrue(payload["accounting_ok"])
                self.assertEqual(payload["phases"]["light_alone"]["error"], 2)
                self.assertEqual(payload["phases"]["light_alone"]["success"], 0)
                self.assertEqual(payload["phases"]["heavy_alone"]["error"], 1)
                # planned==accounted even when every request fails
                self.assertEqual(payload["phases"]["light_alone"]["total_requests"], 2)
        finally:
            server.shutdown()
            server.server_close()


if __name__ == "__main__":
    unittest.main()
