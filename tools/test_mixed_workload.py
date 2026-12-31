#!/usr/bin/env python3
"""Regression tests for tools/mixed-workload.py."""

from __future__ import annotations

import http.client
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
import urllib.error
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent
TOOL_PATH = Path(__file__).with_name("mixed-workload.py")
spec = importlib.util.spec_from_file_location("mixed_workload", TOOL_PATH)
module = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(module)

XREF_BIN = os.environ.get("XREF_BIN")


class UnitTest(unittest.TestCase):
    def test_generator_is_deterministic_and_has_light_points(self):
        one = module.content_for(0, 8, 20261216)
        two = module.content_for(0, 8, 20261216)
        other = module.content_for(1, 8, 20261216)
        self.assertEqual(one, two)
        self.assertNotEqual(one, other)
        lines = one.splitlines()
        self.assertGreaterEqual(len(lines), 8)
        self.assertEqual(lines[1][:4], "int ")
        self.assertTrue(lines[1][4:].startswith("helper_0000"))
        self.assertIn("helper_0000", lines[2])
        self.assertTrue(any("hot_signal" in line for line in lines[3:]))
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            a = module.generate_corpus(root / "a", 4, 8, 7)
            b = module.generate_corpus(root / "b", 4, 8, 7)
            c = module.generate_corpus(root / "c", 4, 8, 8)
            self.assertEqual(a, b)
            self.assertNotEqual(a["digest_sha256"], c["digest_sha256"])
            self.assertEqual(a["files"], 4)
            self.assertEqual((root / "a" / "src" / "file_0003.c").read_text().count("\n"), 8)

    def test_percentile_nearest_rank(self):
        values = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0]
        self.assertEqual(module.percentile(values, 0.50), 5.0)
        self.assertEqual(module.percentile(values, 0.95), 10.0)
        self.assertEqual(module.percentile([], 0.95), None)
        summary = module.latency_summary([1.0, 2.0, 3.0])
        self.assertEqual(summary["count"], 3)
        self.assertEqual(summary["p50_ms"], 2.0)

    def test_classification_separates_success_busy_partial_error(self):
        self.assertEqual(module.classify_response(200, {}, "/api/v1/file"), "success")
        self.assertEqual(
            module.classify_response(200, {"status": "resolved"}, "/api/v1/xref"),
            "success",
        )
        self.assertEqual(
            module.classify_response(
                200, {"complete": False, "truncated": True}, "search"
            ),
            "partial",
        )
        self.assertEqual(
            module.classify_response(
                200, {"complete": True, "spans_truncated": True}, "spans"
            ),
            "partial",
        )
        self.assertEqual(
            module.classify_response(503, {"code": "busy", "retryable": True}, "file"),
            "busy",
        )
        self.assertEqual(
            module.classify_response(200, {"code": "busy"}, "search"), "busy"
        )
        self.assertEqual(
            module.classify_response(500, {"error": "boom"}, "search"), "error"
        )
        self.assertEqual(module.classify_response(200, None, "search"), "error")

    def test_light_endpoint_mix_is_deterministic(self):
        endpoints = module.light_endpoints(4, 8)
        self.assertEqual(len(endpoints), 8)
        self.assertEqual(
            [kind for kind, _ in endpoints], ["file", "xref"] * 4
        )
        self.assertIn("path=src%2Ffile_0000.c", endpoints[0][1])
        self.assertIn("line=1", endpoints[1][1])
        self.assertIn("character=4", endpoints[1][1])
        self.assertIn("file_0003.c", endpoints[7][1].replace("%2F", "/"))

    def test_missing_binary_is_a_readable_failure_not_success(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "out"
            proc = subprocess.run(
                [
                    sys.executable,
                    str(TOOL_PATH),
                    "--binary",
                    str(Path(tmp) / "does-not-exist"),
                    "--out",
                    str(out),
                    "--smoke",
                ],
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertNotEqual(proc.returncode, 0)
            results = json.loads((out / "results.json").read_text(encoding="utf-8"))
            self.assertEqual(results["status"], "failed")
            self.assertFalse((out / "manifest.json").exists())

    def test_http_error_body_read_failure_is_an_explicit_error(self):
        class BrokenBodyHTTPError(urllib.error.HTTPError):
            def read(self, *args, **kwargs):
                raise http.client.IncompleteRead(b"partial")

            def close(self):
                pass

        def fail_once(url, timeout=None):
            raise BrokenBodyHTTPError(str(url), 503, "Service Unavailable", {}, None)

        with mock.patch.object(module.urllib.request, "urlopen", side_effect=fail_once):
            result = module.http_json(1, "/api/v1/file?path=a.c")
        self.assertEqual(result["status"], 503)
        self.assertIsNotNone(result["error"])
        self.assertIn("IncompleteRead", result["error"])
        record = module.make_record("file", result)
        self.assertEqual(record["outcome"], "error")

    def test_accounting_flags_missing_requests_and_worker_errors(self):
        planned = [("file", "/api/v1/file"), ("xref", "/api/v1/xref")]
        records = [
            {
                "kind": "file",
                "outcome": "success",
                "status": 200,
                "elapsed_ms": 1.0,
                "error": None,
            }
        ]
        accounting = module.accounting_for(planned, records, ["boom"])
        self.assertEqual(accounting["planned_requests"], 2)
        self.assertEqual(accounting["accounted_requests"], 1)
        self.assertEqual(accounting["missing_requests"], 1)
        self.assertEqual(accounting["missing_by_endpoint"], {"file": 0, "xref": 1})
        problems = module.accounting_problems(accounting)
        self.assertTrue(any("planned 2" in p for p in problems))
        self.assertTrue(any("worker" in p for p in problems))

    def test_light_worker_exception_is_counted_not_dropped(self):
        with mock.patch.object(
            module, "http_json", side_effect=RuntimeError("injected worker boom")
        ):
            summary = module.run_light_phase(
                1, [("file", "/api/v1/file"), ("xref", "/api/v1/xref")], 2
            )
        self.assertEqual(summary["planned_requests"], 2)
        self.assertEqual(summary["accounted_requests"], 2)
        self.assertEqual(summary["counts"]["error"], 2)
        self.assertEqual(len(summary["worker_errors"]), 2)
        self.assertTrue(module.accounting_problems(summary))


@unittest.skipUnless(XREF_BIN, "set XREF_BIN for the small harness smoke")
class SmokeTest(unittest.TestCase):
    def test_small_smoke_runs_and_records_counts_without_latency_gates(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "out"
            proc = subprocess.run(
                [
                    sys.executable,
                    str(TOOL_PATH),
                    "--binary",
                    XREF_BIN,
                    "--out",
                    str(out),
                    "--smoke",
                ],
                capture_output=True,
                text=True,
                timeout=120,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
            manifest = json.loads((out / "manifest.json").read_text(encoding="utf-8"))
            results = json.loads((out / "results.json").read_text(encoding="utf-8"))
            self.assertEqual(results["status"], "success")
            self.assertEqual(results["failed_reasons"], [])
            self.assertGreaterEqual(results["openxref"]["workers"], 1)
            self.assertIsInstance(results["openxref"]["queue_timeout_ms"], int)
            self.assertTrue(results["openxref"]["build_info"]["commit"])
            self.assertTrue(results["openxref"]["snapshot_id"])
            self.assertEqual(manifest["corpus"]["files"], 24)
            self.assertEqual(manifest["workload"]["light_requests_per_phase"], 24)
            light_alone = results["phases"]["light_alone"]["light"]
            self.assertEqual(light_alone["requests"], 24)
            self.assertEqual(light_alone["counts"]["success"], 24)
            self.assertEqual(light_alone["counts"]["busy"], 0)
            self.assertEqual(light_alone["counts"]["error"], 0)
            self.assertEqual(light_alone["xref_resolution_statuses"], {"resolved": 12})
            mixed_light = results["phases"]["mixed"]["light"]
            self.assertEqual(mixed_light["requests"], 24)
            self.assertEqual(
                sum(mixed_light["counts"].values()), mixed_light["requests"]
            )
            heavy = results["phases"]["mixed"]["heavy"]
            self.assertGreater(heavy["requests"], 0)
            self.assertEqual(sum(heavy["counts"].values()), heavy["requests"])
            self.assertEqual(heavy["counts"]["error"], 0)
            self.assertNotIn("approx_requests_per_s", heavy)
            overlap = heavy["overlap_evidence"]
            self.assertEqual(overlap["heavy_records_total"], heavy["requests"])
            self.assertGreaterEqual(overlap["heavy_completed_before_light"], 1)
            self.assertEqual(
                overlap["heavy_records_total"],
                overlap["heavy_completed_before_light"]
                + overlap["heavy_completed_during_light"]
                + overlap["heavy_completed_after_light"],
            )
            self.assertGreaterEqual(overlap["light_window_s"], 0)
            for light_phase in (
                light_alone,
                mixed_light,
                results["phases"]["recovery"]["light"],
            ):
                self.assertEqual(light_phase["planned_requests"], 24)
                self.assertEqual(light_phase["accounted_requests"], 24)
                self.assertEqual(light_phase["missing_requests"], 0)
                self.assertEqual(light_phase["extra_requests"], 0)
                self.assertEqual(light_phase["worker_errors"], [])
                self.assertEqual(
                    light_phase["missing_by_endpoint"], {"file": 0, "xref": 0}
                )
                self.assertEqual(module.accounting_problems(light_phase), [])
            self.assertTrue(results["summary"]["accounting_ok"])
            self.assertEqual(results["summary"]["failed_reasons"], [])
            recovery = results["phases"]["recovery"]
            self.assertEqual(recovery["light"]["counts"]["success"], 24)
            self.assertEqual(recovery["light"]["counts"]["busy"], 0)
            self.assertEqual(recovery["light"]["counts"]["error"], 0)
            self.assertTrue(recovery["drain"]["drained"])
            self.assertTrue(results["summary"]["recovered"])
            for phase in (
                light_alone,
                mixed_light,
                heavy,
                recovery["light"],
            ):
                self.assertEqual(phase["latency_ms"]["count"], phase["requests"])
                self.assertIsNotNone(phase["latency_ms"]["p50_ms"])
                self.assertIsNotNone(phase["latency_ms"]["p95_ms"])
                self.assertIsNotNone(phase["latency_ms"]["p99_ms"])

    def test_injected_http_error_read_interruption_in_mixed_phase_is_nonzero(self):
        class BrokenBodyHTTPError(urllib.error.HTTPError):
            def read(self, *args, **kwargs):
                raise http.client.IncompleteRead(b"partial")

            def close(self):
                pass

        original_urlopen = module.urllib.request.urlopen
        xref_calls = {"count": 0}

        def wrapped_urlopen(url, *args, **kwargs):
            if "/api/v1/xref?" in str(url):
                xref_calls["count"] += 1
                # 12 xref calls in light_alone; the 3rd mixed xref call fails.
                if xref_calls["count"] == 15:
                    raise BrokenBodyHTTPError(
                        str(url), 503, "Service Unavailable", {}, None
                    )
            return original_urlopen(url, *args, **kwargs)

        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "out"
            argv = [
                str(TOOL_PATH),
                "--binary",
                XREF_BIN,
                "--out",
                str(out),
                "--smoke",
            ]
            with mock.patch.object(
                module.urllib.request, "urlopen", side_effect=wrapped_urlopen
            ), mock.patch.object(sys, "argv", argv):
                rc = module.main()
            self.assertNotEqual(rc, 0)
            results = json.loads((out / "results.json").read_text(encoding="utf-8"))
            manifest = json.loads((out / "manifest.json").read_text(encoding="utf-8"))
            self.assertEqual(results["status"], "failed")
            self.assertEqual(manifest["corpus"]["files"], 24)
            mixed_light = results["phases"]["mixed"]["light"]
            self.assertEqual(mixed_light["planned_requests"], 24)
            self.assertEqual(mixed_light["accounted_requests"], 24)
            self.assertEqual(mixed_light["missing_requests"], 0)
            self.assertEqual(mixed_light["worker_errors"], [])
            self.assertEqual(mixed_light["counts"]["error"], 1)
            self.assertTrue(
                any(
                    "HTTP/transport errors" in reason
                    for reason in results["failed_reasons"]
                )
            )
            # Missing requests cannot hide in the percentile: accounting is
            # complete and the one injected failure is counted explicitly.
            self.assertEqual(
                sum(mixed_light["counts"].values()), mixed_light["requests"]
            )


if __name__ == "__main__":
    unittest.main(verbosity=2)
