#!/usr/bin/env python3
"""Regression tests for tools/bench-frozen-api.py (no private data)."""

from __future__ import annotations

import importlib.util
import json
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

TOOL_PATH = Path(__file__).with_name("bench-frozen-api.py")
spec = importlib.util.spec_from_file_location("bench_frozen_api", TOOL_PATH)
module = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(module)

PIN = "gen-test"


class MockHandler(BaseHTTPRequestHandler):
    config: dict = {}

    def log_message(self, format, *args):  # noqa: A002 - silence test server
        return

    def do_GET(self):  # noqa: N802
        cfg = type(self).config
        parsed = urlparse(self.path)
        query = parse_qs(parsed.query, keep_blank_values=True)
        status_override = cfg.get("status_override")
        if status_override is not None:
            self._send(
                status_override,
                {"error": "forced failure", "code": cfg.get("override_code", "internal"), "retryable": False},
            )
            return
        pin = cfg.get("pin", PIN)
        if parsed.path == "/api/v1/health":
            self._send(
                200,
                {
                    "status": "ok",
                    "ready": cfg.get("health_ready", True),
                    "snapshot_id": pin if cfg.get("health_pin_ok", True) else "other-pin",
                    "failed_checks": [],
                    "active_jobs": 0,
                    "available_workers": 64,
                    "overloaded": False,
                },
            )
            return
        if parsed.path == "/api/v1/tree":
            response_pin = "other-pin" if cfg.get("wrong_tree_pin") else pin
            self._send(200, {"snapshot_id": response_pin, "entries": [{"path": "src", "dir": True}]})
            return
        if parsed.path == "/api/v1/file":
            self._send(
                200,
                {
                    "snapshot_id": pin,
                    "path": "src/sample.c",
                    "lines": ["int value = 1;"],
                    "start_line": 0,
                    "end_line": 1,
                    "total_lines": 1,
                    "lang": "c",
                },
            )
            return
        if parsed.path == "/api/v1/xref":
            self._send(
                200,
                {
                    "snapshot_id": pin,
                    "status": "resolved",
                    "primary_symbol_id": 11,
                    "targets": [{"symbol_id": 11}],
                    "candidates_truncated": False,
                },
            )
            return
        if parsed.path == "/api/v1/refs":
            evidence_complete = cfg.get("refs_evidence_complete", True)
            origins_truncated = cfg.get("refs_origins_truncated", False)
            requested = int((query.get("symbol_id") or ["0"])[0])
            payload = {
                "snapshot_id": pin,
                "references": [{"path": "src/sample.c"}],
                "complete": False,
                "evidence_complete": evidence_complete,
                "evidence_budget_reached": False,
                "requested_symbol_id": requested,
                "next_cursor": "refs1:test",
            }
            if origins_truncated:
                payload["origins_truncated"] = True
            cursor_mode = cfg.get("refs_cursor_mode")
            if cursor_mode == "missing":
                payload.pop("next_cursor", None)
            elif cursor_mode == "null":
                payload["next_cursor"] = None
            elif cursor_mode == "empty":
                payload["next_cursor"] = ""
            self._send(200, payload)
            return
        if parsed.path == "/api/v1/search":
            self._send(
                200,
                {
                    "snapshot_id": pin,
                    "hits": [{"path": "src/sample.c"}],
                    "complete": cfg.get("search_complete", True),
                    "truncated": cfg.get("search_truncated", False),
                },
            )
            return
        self._send(404, {"error": "not found", "code": "not_found", "retryable": False})

    def _send(self, status: int, payload: object):
        body = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def start_server(**config):
    handler = type("ConfiguredHandler", (MockHandler,), {"config": dict(config, pin=PIN)})
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server


def build_config(
    pin: str = PIN,
    light_kinds: tuple[str, ...] = ("tree", "file", "refs", "xref"),
    heavy_kinds: tuple[str, ...] = ("search",),
    sentinel: str = "",
    overrides: dict | None = None,
) -> dict:
    query_suffix = f"&probe={sentinel}" if sentinel else ""
    light_by_kind = {
        "tree": {
            "label": f"LabelSentinel{sentinel}" if sentinel else "path-01",
            "kind": "tree",
            "path": f"/api/v1/tree?path=src{sentinel}&depth=1&snapshot_id={pin}{query_suffix}",
        },
        "file": {
            "label": f"FileSentinel{sentinel}" if sentinel else "window-01",
            "kind": "file",
            "path": f"/api/v1/file?path=src/sample{sentinel}.c&start_line=0&end_line=1&snapshot_id={pin}{query_suffix}",
        },
        "xref": {
            "label": f"XrefSentinel{sentinel}" if sentinel else "xref-01",
            "kind": "xref",
            "path": f"/api/v1/xref?path=src/sample.c&line=0&character=0&snapshot_id={pin}{query_suffix}",
        },
        "refs": {
            "label": f"RefsSentinel{sentinel}" if sentinel else "refs-01",
            "kind": "refs",
            "path": f"/api/v1/refs?symbol_id=7&limit=20&snapshot_id={pin}{query_suffix}",
        },
    }
    heavy_by_kind = {
        "search": {
            "label": f"SearchSentinel{sentinel}" if sentinel else "search-01",
            "kind": "search",
            "path": f"/api/v1/search?q=frozen{sentinel}&limit=50&snapshot_id={pin}{query_suffix}",
        },
    }
    config = {
        "expected_snapshot_id": pin,
        "health_path": "/api/v1/health",
        "light": [light_by_kind[kind] for kind in light_kinds],
        "heavy": [heavy_by_kind[kind] for kind in heavy_kinds],
    }
    if overrides:
        config.update(overrides)
    return config


def write_config(directory: Path, name: str = "config.json", **kwargs) -> Path:
    path = directory / name
    path.write_text(json.dumps(build_config(**kwargs)), encoding="utf-8")
    return path


def run_tool(base_url: str, config: Path, directory: Path, extra: list[str] | None = None, name: str = "run") -> subprocess.CompletedProcess:
    out = directory / f"{name}-raw.json"
    public_out = directory / f"{name}-public.json"
    command = [
        sys.executable,
        str(TOOL_PATH),
        "--base-url",
        base_url,
        "--config",
        str(config),
        "--out",
        str(out),
        "--public-out",
        str(public_out),
    ]
    if extra:
        command.extend(extra)
    result = subprocess.run(command, capture_output=True, text=True, timeout=30)
    return result


SMALL_ARGS = [
    "--light-rounds", "1",
    "--heavy-rounds", "1",
    "--mixed-light-rounds", "1",
    "--recovery-rounds", "1",
    "--light-concurrency", "1",
    "--heavy-concurrency", "1",
    "--mixed-light-concurrency", "1",
    "--mixed-heavy-concurrency", "1",
    "--health-interval-ms", "5",
]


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

    def test_classification_with_pin_and_minimal_payload(self):
        good_tree = {"snapshot_id": PIN, "entries": [{"path": "src", "dir": True}]}
        good_file = {"snapshot_id": PIN, "lines": ["x"], "start_line": 0, "end_line": 1, "total_lines": 1}
        good_xref = {"snapshot_id": PIN, "status": "resolved", "targets": []}
        good_refs = {
            "snapshot_id": PIN,
            "references": [],
            "complete": False,
            "next_cursor": "refs1:test",
            "evidence_complete": True,
            "evidence_budget_reached": False,
            "requested_symbol_id": 7,
        }
        good_search = {"snapshot_id": PIN, "hits": [], "complete": True, "truncated": False}
        self.assertEqual(module.classify_response(200, good_tree, "tree", PIN), ("success", None, None))
        self.assertEqual(module.classify_response(200, good_file, "file", PIN), ("success", None, None))
        self.assertEqual(module.classify_response(200, good_xref, "xref", PIN), ("success", None, None))
        self.assertEqual(module.classify_response(200, good_refs, "refs", PIN, 7), ("success", None, None))
        self.assertEqual(module.classify_response(200, good_search, "search", PIN), ("success", None, None))

        # Wrong or missing pin is an error, never success.
        wrong_pin = dict(good_tree, snapshot_id="other")
        self.assertEqual(module.classify_response(200, wrong_pin, "tree", PIN)[0], "error")
        self.assertEqual(module.classify_response(200, wrong_pin, "tree", PIN)[1], "pin_mismatch")
        missing_pin = {"entries": []}
        self.assertEqual(module.classify_response(200, missing_pin, "tree", PIN)[0], "error")
        # Wrong/missing payload structure is an error.
        self.assertEqual(module.classify_response(200, {"snapshot_id": PIN}, "tree", PIN)[0], "error")
        self.assertEqual(module.classify_response(200, {"snapshot_id": PIN, "status": "resolved"}, "xref", PIN)[0], "error")
        no_evidence_complete = dict(good_refs)
        no_evidence_complete.pop("evidence_complete")
        self.assertEqual(module.classify_response(200, no_evidence_complete, "refs", PIN, 7)[0], "error")
        self.assertEqual(module.classify_response(200, dict(good_refs, requested_symbol_id=8), "refs", PIN, 7)[1], "symbol_id_mismatch")

        # refs: evidence_complete=false / origins_truncated=true are partial;
        # normal first-page pagination with evidence_complete=true is success.
        partial_refs = dict(good_refs, evidence_complete=False)
        outcome, _, code = module.classify_response(200, partial_refs, "refs", PIN, 7)
        self.assertEqual(outcome, "partial")
        self.assertEqual(code, "refs_evidence_partial")
        partial_origins = dict(good_refs, origins_truncated=True)
        self.assertEqual(module.classify_response(200, partial_origins, "refs", PIN, 7)[0], "partial")
        partial_ref_origins = dict(good_refs, references=[{"origins_truncated": True}])
        self.assertEqual(module.classify_response(200, partial_ref_origins, "refs", PIN, 7)[0], "partial")
        partial_budget = dict(good_refs, evidence_budget_reached=True)
        self.assertEqual(module.classify_response(200, partial_budget, "refs", PIN, 7)[0], "partial")
        self.assertEqual(module.classify_response(200, good_refs, "refs", PIN, 7)[0], "success")
        # complete=false without recognized partial evidence requires a
        # non-empty string cursor; missing/null/empty are invalid payloads.
        for cursor_case in ("missing", "null", "empty"):
            bad_refs = dict(good_refs)
            if cursor_case == "missing":
                bad_refs.pop("next_cursor")
            elif cursor_case == "null":
                bad_refs["next_cursor"] = None
            else:
                bad_refs["next_cursor"] = ""
            outcome, error_code, _ = module.classify_response(200, bad_refs, "refs", PIN, 7)
            self.assertEqual(outcome, "error", cursor_case)
            self.assertEqual(error_code, "invalid_payload", cursor_case)

        # xref/search partial flags are partial, not success.
        self.assertEqual(
            module.classify_response(200, dict(good_xref, candidates_truncated=True), "xref", PIN)[0],
            "partial",
        )
        self.assertEqual(
            module.classify_response(200, dict(good_search, complete=False, truncated=True), "search", PIN)[0],
            "partial",
        )
        self.assertEqual(
            module.classify_response(200, dict(good_search, complete=True, truncated=True), "search", PIN)[0],
            "partial",
        )
        self.assertEqual(
            module.classify_response(200, dict(good_search, hits=[1]), "search", PIN)[0],
            "error",
        )
        # busy / error codes.
        self.assertEqual(module.classify_response(503, {"code": "busy"}, "search", PIN)[0], "busy")
        self.assertEqual(module.classify_response(200, {"code": "busy"}, "search", PIN)[0], "busy")
        self.assertEqual(module.classify_response(500, {"error": "boom"}, "search", PIN)[0], "error")
        self.assertEqual(module.classify_response(200, None, "search", PIN)[0], "error")

    def test_load_config_validation_and_safe_errors(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            path = write_config(directory)
            loaded = module.load_config(path)
            self.assertEqual(loaded["expected_snapshot_id"], PIN)
            self.assertEqual(len(loaded["light"]), 4)
            self.assertEqual(len(loaded["heavy"]), 1)

            sentinel = "SentinelSecretPath42"
            bad_cases = []
            c = build_config()
            c["unknown_top"] = sentinel
            bad_cases.append(c)
            c = build_config()
            c["expected_snapshot_id"] = f"bad/{sentinel}"
            bad_cases.append(c)
            c = build_config()
            c["light"][0]["label"] = f"bad/{sentinel}"
            bad_cases.append(c)
            c = build_config()
            c["light"][0]["path"] = f"/api/v1/{sentinel}?snapshot_id={PIN}"
            bad_cases.append(c)
            c = build_config()
            c["light"][0]["path"] = f"/api/v1/search?q=x&snapshot_id={PIN}"
            bad_cases.append(c)
            c = build_config()
            c["light"][0]["kind"] = "search"
            c["light"][0]["path"] = f"/api/v1/search?q=x&snapshot_id={PIN}"
            bad_cases.append(c)
            c = build_config(light_kinds=("refs",))
            c["light"][0]["path"] = f"/api/v1/refs?symbol_id={sentinel}&snapshot_id={PIN}"
            bad_cases.append(c)
            c = build_config()
            c["light"][0]["path"] = "/api/v1/tree?snapshot_id=OtherPinSentinel"
            bad_cases.append(c)
            c = build_config()
            c["light"][0]["path"] = f"http://host/{sentinel}?snapshot_id={PIN}"
            bad_cases.append(c)
            c = build_config(light_kinds=("file",))
            c["light"][0]["path"] = f"/api/v1/file?start_line=0&snapshot_id={PIN}"
            bad_cases.append(c)
            for bad in bad_cases:
                bad_path = directory / "bad.json"
                bad_path.write_text(json.dumps(bad), encoding="utf-8")
                with self.assertRaises(module.ConfigError) as ctx:
                    module.load_config(bad_path)
                self.assertNotIn(sentinel, str(ctx.exception))
                self.assertNotIn("OtherPinSentinel", str(ctx.exception))

    def test_timing_includes_json_decode(self):
        server = start_server()
        try:
            base = f"http://127.0.0.1:{server.server_address[1]}"
            with tempfile.TemporaryDirectory() as tmp:
                item = module.load_config(write_config(Path(tmp)))["light"][0]
            original_loads = module.json.loads

            def slow_loads(raw, *args, **kwargs):
                time.sleep(0.12)
                return original_loads(raw, *args, **kwargs)

            module.json.loads = slow_loads
            try:
                record = module.request_once(base, item, PIN, 5.0)
            finally:
                module.json.loads = original_loads
            self.assertEqual(record["outcome"], "success")
            # 120ms decode delay must be included in reported wall time.
            self.assertGreaterEqual(record["ms"], 110.0, record)
        finally:
            server.shutdown()
            server.server_close()

    def test_end_to_end_smoke_public_whitelist_and_sentinel_absence(self):
        server = start_server()
        try:
            base = f"http://127.0.0.1:{server.server_address[1]}"
            with tempfile.TemporaryDirectory() as tmp:
                directory = Path(tmp)
                sentinel = "SENTINELQuery9"
                config = write_config(directory, sentinel=sentinel)
                result = run_tool(
                    base,
                    config,
                    directory,
                    SMALL_ARGS + [
                        "--light-rounds", "2",
                        "--heavy-rounds", "2",
                        "--mixed-light-rounds", "2",
                        "--mixed-light-concurrency", "2",
                        "--mixed-heavy-concurrency", "2",
                    ],
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                raw = json.loads((directory / "run-raw.json").read_text(encoding="utf-8"))
                public = json.loads((directory / "run-public.json").read_text(encoding="utf-8"))
                self.assertEqual(raw["visibility"], "private-authorized-environment-only")
                self.assertEqual(public["visibility"], "public-safe")
                self.assertEqual(raw["status"], "passed")
                self.assertTrue(raw["accounting_ok"])
                self.assertEqual(raw["worker_errors"], [])
                self.assertEqual(public["status"], "passed")
                self.assertTrue(public["health_after_ok"])
                self.assertTrue(raw["health_after"]["ok"])
                phases = raw["phases"]
                self.assertEqual(phases["light_alone"]["planned_requests"], 8)
                self.assertEqual(phases["light_alone"]["success"], 8)
                self.assertEqual(phases["heavy_alone"]["success"], 2)
                self.assertEqual(phases["mixed_light"]["success"], 8)
                self.assertGreater(phases["mixed_heavy"]["success"], 0)
                self.assertEqual(phases["recovery"]["success"], 4)
                self.assertEqual(public["phases"]["light_alone"]["latency_ms"]["count"], 8)
                expected_public_keys = {
                    "schema_version",
                    "tool",
                    "visibility",
                    "status",
                    "accounting_ok",
                    "worker_error_count",
                    "health_after_ok",
                    "phases",
                    "mixed_overlap",
                    "mixed_health",
                }
                self.assertEqual(set(public.keys()), expected_public_keys)
                for text in (
                    result.stdout,
                    result.stderr,
                    (directory / "run-raw.json").read_text(encoding="utf-8"),
                    (directory / "run-public.json").read_text(encoding="utf-8"),
                ):
                    self.assertNotIn(sentinel, text)
                    self.assertNotIn("LabelSentinel", text)
                    self.assertNotIn(PIN, text)
                    self.assertNotIn("src/sample", text)
        finally:
            server.shutdown()
            server.server_close()

    def test_public_summary_default_deny_whitelist(self):
        raw = {
            "schema_version": 1,
            "tool": "tools/bench-frozen-api.py",
            "visibility": "private-authorized-environment-only",
            "status": "passed",
            "accounting_ok": True,
            "worker_errors": [],
            "sentinel_extra_top": "SENTINEL_TOP",
            "config": {"sentinel": "SENTINEL_CONFIG"},
            "phases": {
                "light_alone": {
                    "total_requests": 1,
                    "planned_requests": 1,
                    "accounted_requests": 1,
                    "missing_requests": 0,
                    "extra_requests": 0,
                    "success": 1,
                    "busy": 0,
                    "partial": 0,
                    "error": 0,
                    "sentinel_phase_field": "SENTINEL_PHASE",
                    "latency": {
                        "count": 1,
                        "min_ms": 1.0,
                        "p50_ms": 1.0,
                        "p95_ms": 1.0,
                        "p99_ms": 1.0,
                        "max_ms": 1.0,
                        "sentinel_latency_field": "SENTINEL_LATENCY",
                    },
                    "by_kind": {
                        "tree": {"count": 1, "latency": {"count": 1}, "sentinel_kind": "SENTINEL_KIND"},
                        "secret_kind": {"count": 1, "latency": {"count": 1}},
                    },
                },
                "extra_phase": {"total_requests": 1},
            },
            "mixed_overlap": {
                "light_window_ms": 1.0,
                "heavy_completed_before_light": 0,
                "heavy_completed_during_light": 1,
                "heavy_completed_after_light": 0,
                "heavy_total": 1,
                "sentinel_overlap": "SENTINEL_OVERLAP",
            },
            "mixed_health": {
                "samples": 1,
                "active_jobs_max": 1,
                "available_workers_min": 1,
                "overloaded_samples": 0,
                "ready_false_samples": 0,
                "sentinel_health": "SENTINEL_HEALTH",
            },
            "health_after": {
                "ok": True,
                "sentinel_health_detail": "SENTINEL_HEALTH_DETAIL",
            },
            "sentinel_list": ["SENTINEL_LIST"],
        }
        public = module.build_public_summary(raw)
        text = json.dumps(public)
        for sentinel in (
            "SENTINEL_TOP",
            "SENTINEL_CONFIG",
            "SENTINEL_PHASE",
            "SENTINEL_LATENCY",
            "SENTINEL_KIND",
            "sentinel_kind",
            "extra_phase",
            "secret_kind",
            "SENTINEL_OVERLAP",
            "SENTINEL_HEALTH",
            "SENTINEL_HEALTH_DETAIL",
            "SENTINEL_LIST",
            "sentinel_",
        ):
            self.assertNotIn(sentinel, text)
        self.assertEqual(
            set(public.keys()),
            {
                "schema_version",
                "tool",
                "visibility",
                "status",
                "accounting_ok",
                "worker_error_count",
                "health_after_ok",
                "phases",
                "mixed_overlap",
                "mixed_health",
            },
        )
        self.assertEqual(public["phases"]["light_alone"]["by_kind"].keys(), {"tree"})
        self.assertEqual(
            set(public["phases"]["light_alone"]["latency_ms"].keys()),
            {"count", "min_ms", "p50_ms", "p95_ms", "p99_ms", "max_ms"},
        )

    def test_refs_partial_and_wrong_pin_fail_status(self):
        for case, server_cfg, light_kinds, expected_code, expected_key in [
            ("refs_partial", {"refs_evidence_complete": False}, ("refs",), "refs_evidence_partial", "partial"),
            ("refs_origins_partial", {"refs_origins_truncated": True}, ("refs",), "refs_evidence_partial", "partial"),
            ("refs_cursor_missing", {"refs_cursor_mode": "missing"}, ("refs",), "invalid_payload", "error"),
            ("refs_cursor_null", {"refs_cursor_mode": "null"}, ("refs",), "invalid_payload", "error"),
            ("refs_cursor_empty", {"refs_cursor_mode": "empty"}, ("refs",), "invalid_payload", "error"),
            ("wrong_pin", {"wrong_tree_pin": True}, ("tree",), "pin_mismatch", "error"),
        ]:
            server = start_server(**server_cfg)
            try:
                base = f"http://127.0.0.1:{server.server_address[1]}"
                with tempfile.TemporaryDirectory() as tmp:
                    directory = Path(tmp)
                    config = write_config(directory, light_kinds=light_kinds)
                    result = run_tool(base, config, directory, SMALL_ARGS, name=case)
                    self.assertNotEqual(result.returncode, 0, case)
                    raw = json.loads((directory / f"{case}-raw.json").read_text(encoding="utf-8"))
                    public = json.loads((directory / f"{case}-public.json").read_text(encoding="utf-8"))
                    self.assertEqual(raw["status"], "failed", case)
                    self.assertEqual(public["status"], "failed", case)
                    phase = raw["phases"]["light_alone"]
                    self.assertEqual(phase[expected_key], phase["planned_requests"], case)
                    self.assertEqual(phase["success"], 0, case)
                    codes = {
                        item.get("error_code") or item.get("partial_code")
                        for item in phase["non_success"]
                    }
                    self.assertIn(expected_code, codes, case)
                    self.assertEqual(public["phases"]["light_alone"]["success"], 0, case)
                    self.assertGreater(public["phases"]["light_alone"][expected_key], 0, case)
            finally:
                server.shutdown()
                server.server_close()

    def test_busy_and_http_errors_are_separate_and_fail(self):
        for status, expected_key, code in ((500, "error", "internal"), (503, "busy", "busy")):
            server = start_server(status_override=status, override_code=code)
            try:
                base = f"http://127.0.0.1:{server.server_address[1]}"
                with tempfile.TemporaryDirectory() as tmp:
                    directory = Path(tmp)
                    config = write_config(directory, light_kinds=("tree",))
                    result = run_tool(base, config, directory, SMALL_ARGS, name=str(status))
                    self.assertNotEqual(result.returncode, 0)
                    raw = json.loads((directory / f"{status}-raw.json").read_text(encoding="utf-8"))
                    public = json.loads((directory / f"{status}-public.json").read_text(encoding="utf-8"))
                    self.assertEqual(raw["status"], "failed")
                    phase = raw["phases"]["light_alone"]
                    self.assertEqual(phase[expected_key], phase["planned_requests"])
                    self.assertEqual(phase["success"], 0)
                    self.assertTrue(phase["accounting_ok"])
                    self.assertEqual(phase["planned_requests"], phase["accounted_requests"])
                    self.assertEqual(public["status"], "failed")
                    self.assertEqual(public["phases"]["light_alone"][expected_key], 1)
            finally:
                server.shutdown()
                server.server_close()

    def test_rejects_zero_negative_samples_bad_concurrency_and_unsafe_config(self):
        server = start_server()
        try:
            base = f"http://127.0.0.1:{server.server_address[1]}"
            with tempfile.TemporaryDirectory() as tmp:
                directory = Path(tmp)
                config = write_config(directory)
                for args in (
                    ["--light-rounds", "0"],
                    ["--heavy-rounds", "0"],
                    ["--mixed-light-rounds", "0"],
                    ["--recovery-rounds", "-1"],
                    ["--light-concurrency", "0"],
                    ["--mixed-heavy-concurrency", "0"],
                ):
                    result = run_tool(base, config, directory, SMALL_ARGS + args, name="zero")
                    self.assertNotEqual(result.returncode, 0, args)
                    self.assertIn("must be a positive integer", result.stderr)
                    self.assertFalse((directory / "zero-raw.json").exists())
                    self.assertFalse((directory / "zero-public.json").exists())

                sentinel = "SentinelCfgLeak77"
                bad_config = directory / "bad.json"
                bad_config.write_text(
                    json.dumps(
                        build_config(
                            overrides={
                                "light": [
                                    {
                                        "label": f"bad/{sentinel}",
                                        "kind": "tree",
                                        "path": f"/api/v1/tree?snapshot_id={PIN}&x={sentinel}",
                                    }
                                ]
                            }
                        )
                    ),
                    encoding="utf-8",
                )
                out = directory / "bad-raw.json"
                public_out = directory / "bad-public.json"
                result = subprocess.run(
                    [
                        sys.executable,
                        str(TOOL_PATH),
                        "--base-url",
                        base,
                        "--config",
                        str(bad_config),
                        "--out",
                        str(out),
                        "--public-out",
                        str(public_out),
                    ],
                    capture_output=True,
                    text=True,
                    timeout=30,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertNotIn(sentinel, result.stdout)
                self.assertNotIn(sentinel, result.stderr)
                self.assertFalse(out.exists())
                self.assertFalse(public_out.exists())
        finally:
            server.shutdown()
            server.server_close()

    def test_output_write_failure_is_sanitized_report_write_failed(self):
        server = start_server()
        try:
            base = f"http://127.0.0.1:{server.server_address[1]}"
            with tempfile.TemporaryDirectory() as tmp:
                directory = Path(tmp)
                config = write_config(directory)
                for blocked in ("raw", "public"):
                    sentinel = f"SentinelOutBlock{blocked.capitalize()}99"
                    blocker = directory / sentinel
                    blocker.write_text("not a directory", encoding="utf-8")
                    raw_out = directory / "ok-raw.json"
                    public_out = directory / "ok-public.json"
                    if raw_out.exists():
                        raw_out.unlink()
                    if public_out.exists():
                        public_out.unlink()
                    command = [
                        sys.executable,
                        str(TOOL_PATH),
                        "--base-url",
                        base,
                        "--config",
                        str(config),
                        "--out",
                        str(blocker / "raw.json") if blocked == "raw" else str(raw_out),
                        "--public-out",
                        str(blocker / "public.json") if blocked == "public" else str(public_out),
                    ] + SMALL_ARGS
                    result = subprocess.run(command, capture_output=True, text=True, timeout=30)
                    self.assertNotEqual(result.returncode, 0, blocked)
                    self.assertEqual(result.stderr.strip(), "report_write_failed", blocked)
                    self.assertEqual(result.stdout, "", blocked)
                    self.assertNotIn(sentinel, result.stdout)
                    self.assertNotIn(sentinel, result.stderr)
                    if blocked == "raw":
                        self.assertFalse(raw_out.exists())
                        self.assertFalse(public_out.exists())
                    else:
                        self.assertTrue(raw_out.exists())
                        self.assertFalse(public_out.exists())
        finally:
            server.shutdown()
            server.server_close()

    def test_transport_error_has_no_raw_error_or_sentinel(self):
        sentinel = "SentinelBasePath88"
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            config = write_config(directory)
            result = run_tool(
                f"http://127.0.0.1:1/{sentinel}",
                config,
                directory,
                SMALL_ARGS + ["--timeout", "1"],
                name="transport",
            )
            self.assertNotEqual(result.returncode, 0)
            raw = json.loads((directory / "transport-raw.json").read_text(encoding="utf-8"))
            public = json.loads((directory / "transport-public.json").read_text(encoding="utf-8"))
            self.assertEqual(raw["status"], "failed")
            self.assertFalse(public["health_after_ok"])
            phase = raw["phases"]["light_alone"]
            self.assertEqual(phase["error"], phase["planned_requests"])
            self.assertTrue(phase["accounting_ok"])
            codes = {item["error_code"] for item in phase["non_success"]}
            self.assertEqual(codes, {"transport_error"})
            for text in (
                result.stdout,
                result.stderr,
                (directory / "transport-raw.json").read_text(encoding="utf-8"),
                (directory / "transport-public.json").read_text(encoding="utf-8"),
            ):
                self.assertNotIn(sentinel, text)
                self.assertNotIn("127.0.0.1:1", text)


if __name__ == "__main__":
    unittest.main()
