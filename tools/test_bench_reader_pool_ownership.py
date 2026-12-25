#!/usr/bin/env python3
"""Unit, real-server smoke and negative-control tests for #173 pool stress tool."""

from __future__ import annotations

import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
BENCH = TOOLS / "bench-reader-pool-ownership.py"


def load_module(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


B = load_module("bench_reader_pool_ownership", BENCH)


def default_binary() -> str | None:
    if os.environ.get("XREF_BIN"):
        return os.environ["XREF_BIN"]
    for rel in ("target/release/xref.exe", "target/debug/xref.exe", "target/release/xref", "target/debug/xref"):
        candidate = ROOT / rel
        if candidate.is_file():
            return str(candidate)
    return None


def healthy_admission(total: int, workers: int) -> dict[str, int]:
    return {
        "queue_entries_total": total,
        "queue_acquired_total": total,
        "queue_timeouts_total": 0,
        "queue_cancelled_total": 0,
        "queue_closed_total": 0,
        "waiting_now": 0,
        "available_permits": workers,
        "in_flight_now": 0,
        "executing_now": 0,
        "executions_never_started_total": 0,
        "executions_started_total": total,
        "executions_finished_total": total,
        "executions_succeeded_total": total,
        "executions_errored_total": 0,
        "executions_panicked_total": 0,
    }


def healthy_http(total: int) -> dict:
    return {
        "expected_total": total,
        "search_requests": total // 2,
        "file_requests": total - total // 2,
        "status_200": total,
        "status_500": 0,
        "status_503": 0,
        "status_other": 0,
        "exceptions": 0,
        "no_idle_connection": 0,
        "typed_internal_other": 0,
        "oracle_ok": total,
        "oracle_fail": 0,
    }


class EvaluateAndGuardTest(unittest.TestCase):
    def test_evaluation_accepts_only_conserved_all_200_idle_state(self):
        before = healthy_admission(0, 2)
        total = 60
        after = healthy_admission(total, 2)
        http = healthy_http(total)
        result = B.evaluate(before, after, http, observed_workers=2)
        self.assertTrue(all(result.values()), result)

        # Baseline bug signature: HTTP500 no idle connection and never_started > 0.
        broken_http = dict(http)
        broken_http.update(status_200=48, status_500=12, no_idle_connection=12)
        broken_after = dict(after)
        broken_after.update(
            executions_never_started_total=12,
            executions_started_total=48,
            executions_finished_total=48,
            executions_succeeded_total=48,
        )
        broken = B.evaluate(before, broken_after, broken_http, observed_workers=2)
        self.assertFalse(broken["all_http_200"])
        self.assertFalse(broken["no_http_500"])
        self.assertFalse(broken["no_no_idle_connection"])
        self.assertFalse(broken["zero_never_started"])
        self.assertFalse(broken["admission_conserved"])

        # Busy 503 / timeout / panic / leftover gauge / permit leak are never masked.
        for key, mutate_after, mutate_http in [
            ("queue_timeout", lambda a: a.update(queue_timeouts_total=1), lambda h: h.update(status_200=59, status_503=1)),
            ("panic", lambda a: a.update(executions_panicked_total=1), None),
            ("idle", lambda a: a.update(executing_now=1, in_flight_now=1), None),
            ("permits", lambda a: a.update(available_permits=1), None),
            ("oracle", None, lambda h: h.update(oracle_fail=1, oracle_ok=59)),
            ("retry_counted_500", None, lambda h: h.update(status_500=1, status_200=59)),
        ]:
            a = dict(after)
            h = dict(http)
            if mutate_after:
                mutate_after(a)
            if mutate_http:
                mutate_http(h)
            ev = B.evaluate(before, a, h, observed_workers=2)
            self.assertFalse(all(ev.values()), key)

    def test_report_schema_and_redaction_are_strict(self):
        self.assertEqual(
            B.PUBLIC_TOP_KEYS,
            {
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
            },
        )
        report = {"status": "passed", "http": {"total_requests": 60}}
        self.assertTrue(B.redaction_self_check(report, ["private-marker"])["self_check_ok"])
        with self.assertRaises(B.StressError) as ctx:
            B.redaction_self_check({"status": "passed"}, ["passed"])
        self.assertEqual(ctx.exception.code, "redaction_self_check_failed")
        self.assertNotIn("passed", ctx.exception.message)

    def test_output_guard_new_tree_external_reserved_and_symlinks(self):
        with tempfile.TemporaryDirectory(prefix="openxref-173-guard-") as tmp:
            root = Path(tmp)
            protected = root / "protected"
            protected.mkdir()
            existing = root / "existing.json"
            existing.write_text("keep", encoding="utf-8")
            with self.assertRaises(B.StressError):
                B.output_guard(str(existing))
            self.assertEqual(existing.read_text(encoding="utf-8"), "keep")
            for name in ("CON", "NUL", "aux.txt", "LPT1", "COM9.log", "PRN."):
                with self.assertRaises(B.StressError):
                    B.output_guard(str(root / name))
            with self.assertRaises(B.StressError):
                B.output_guard(str(protected / "inside.json"), [protected])
            with self.assertRaises(B.StressError):
                B.output_guard(str(root / "missing-parent" / "out.json"))
            link = root / "dangling.json"
            try:
                link.symlink_to(root / "no-target.json")
            except (OSError, NotImplementedError):
                link = None
            if link is not None:
                with self.assertRaises(B.StressError):
                    B.output_guard(str(link))
                ancestor = root / "link-dir"
                ancestor.symlink_to(protected, target_is_directory=True)
                with self.assertRaises(B.StressError):
                    B.output_guard(str(ancestor / "out.json"), [protected])
            out = root / "fresh-report.json"
            path = B.output_guard(str(out))
            self.assertEqual(path, out)
            B.write_json_new(path, {"ok": True})
            with self.assertRaises(B.StressError) as ctx:
                B.write_json_new(path, {"ok": False})
            self.assertEqual(ctx.exception.code, "output_exists")


class RealServerSmokeTest(unittest.TestCase):
    def test_real_server_small_stress_passes_with_public_report(self):
        binary = default_binary()
        if not binary or not Path(binary).is_file():
            self.skipTest("XREF_BIN not available for #173 real server smoke")
        with tempfile.TemporaryDirectory(prefix="openxref-173-smoke-") as tmp:
            root = Path(tmp)
            out = root / "report.json"
            workers = 1 if (os.name != "nt" and hasattr(os, "sched_setaffinity")) else 0
            proc = subprocess.run(
                [
                    sys.executable,
                    str(BENCH),
                    "--binary",
                    binary,
                    "--workers",
                    str(workers),
                    "--search-threads",
                    "1",
                    "--file-threads",
                    "2",
                    "--requests-per-thread",
                    "4",
                    "--timeout",
                    "10",
                    "--out",
                    str(out),
                ],
                capture_output=True,
                text=True,
                timeout=120,
            )
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            report = json.loads(out.read_text(encoding="utf-8"))
            self.assertEqual(report["schema"], B.SCHEMA)
            self.assertEqual(set(report), B.PUBLIC_TOP_KEYS)
            self.assertEqual(report["status"], "passed")
            self.assertTrue(all(report["evaluation"].values()), report["evaluation"])
            self.assertEqual(report["http"]["total_requests"], 12)
            self.assertEqual(report["http"]["status_200"], 12)
            self.assertEqual(report["http"]["status_500"], 0)
            self.assertEqual(report["http"]["no_idle_connection_500"], 0)
            self.assertEqual(report["http"]["retries"], 0)
            self.assertTrue(report["redaction"]["self_check_ok"])
            after = report["admission_after"]
            self.assertEqual(after["queue_entries_total"], 12)
            self.assertEqual(after["queue_acquired_total"], 12)
            self.assertEqual(after["executions_never_started_total"], 0)
            self.assertEqual(after["executions_started_total"], 12)
            self.assertEqual(after["executions_finished_total"], 12)
            self.assertEqual(after["executions_succeeded_total"], 12)
            self.assertEqual(after["executing_now"], 0)
            self.assertEqual(after["in_flight_now"], 0)
            self.assertEqual(
                after["available_permits"], report["workers"]["observed_health_workers"]
            )
            public_text = out.read_text(encoding="utf-8")
            for forbidden in ("hot_signal", "unique_tok", "src/file_", "snapshot_id"):
                self.assertNotIn(forbidden, public_text)
            self.assertEqual(proc.stdout.strip(), proc.stdout.strip().splitlines()[0])
            summary = json.loads(proc.stdout)
            self.assertTrue(summary["ok"])


if __name__ == "__main__":
    unittest.main()
