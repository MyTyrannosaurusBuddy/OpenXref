#!/usr/bin/env python3
"""Regression tests for tools/verify_mcp_file_find_linux_fair.py cleanup path."""

from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
SCRIPT = TOOLS / "verify_mcp_file_find_linux_fair.py"
spec = importlib.util.spec_from_file_location("verify_fair_file_find", SCRIPT)
assert spec is not None and spec.loader is not None
M = importlib.util.module_from_spec(spec)
spec.loader.exec_module(M)


def find_binary() -> str | None:
    if os.environ.get("XREF_BIN"):
        return os.environ["XREF_BIN"]
    for rel in ("target/release/xref.exe", "target/debug/xref.exe", "target/release/xref", "target/debug/xref"):
        p = ROOT / rel
        if p.is_file():
            return str(p)
    return None


def find_fair_c() -> str | None:
    candidates = [
        os.environ.get("OPENXREF_FAIR_C"),
        r"C:\Users\wxj\AppData\Local\Temp\opencode\linux-v6.12-fair.c",
        "/tmp/linux-v6.12-fair.c",
    ]
    for candidate in candidates:
        if candidate and Path(candidate).is_file():
            return candidate
    return None


class FairCleanupTest(unittest.TestCase):
    def test_raw_mcp_close_is_idempotent_and_does_not_raise_value_error(self):
        binary = find_binary()
        if not binary:
            self.skipTest("xref binary not available")
        client = M.RawMcp(binary, "http://127.0.0.1:9")
        try:
            first = client.close()
            second = client.close()
            self.assertIsInstance(first, str)
            self.assertEqual(second, "")
        finally:
            try:
                client.proc.kill()
                client.proc.wait(timeout=5)
            except Exception:
                pass

    def test_fair_script_real_run_exits_zero_and_leaves_no_temp_dir(self):
        binary = find_binary()
        fair_c = find_fair_c()
        if not binary or not fair_c:
            self.skipTest("xref binary or pinned local fair.c unavailable")
        temp_root = Path(tempfile.gettempdir())
        before = {p.name for p in temp_root.glob("openxref-mcp-file-find-fair-*")}
        result = subprocess.run(
            [sys.executable, str(SCRIPT), "--binary", binary, "--fair-c", fair_c],
            capture_output=True,
            text=True,
            timeout=120,
        )
        self.assertEqual(result.returncode, 0, result.stdout + "\n" + result.stderr)
        payload = json.loads(result.stdout)
        self.assertTrue(payload["ok"])
        self.assertEqual(payload["backend_requests"], 1)
        self.assertEqual(payload["entry_count"], 20)
        after = {p.name for p in temp_root.glob("openxref-mcp-file-find-fair-*")}
        self.assertEqual(before, after, "fair check left temp directories behind")

    def test_cleanup_failure_never_reports_success_and_still_cleans_other_steps(self):
        binary = find_binary()
        fair_c = find_fair_c()
        if not binary or not fair_c:
            self.skipTest("xref binary or pinned local fair.c unavailable")
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp) / "work"
            real_close = M.RawMcp.close

            def failing_close(self):
                real_close(self)
                raise RuntimeError("simulated mcp close failure")

            out = io.StringIO()
            with mock.patch.object(M.RawMcp, "close", failing_close), mock.patch.object(
                M.tempfile, "mkdtemp", return_value=str(work)
            ), contextlib.redirect_stdout(out):
                rc = M.main(["--binary", binary, "--fair-c", fair_c])
            self.assertEqual(rc, 1)
            payload = json.loads(out.getvalue())
            self.assertFalse(payload["ok"])
            self.assertEqual(payload["status"], "failed")
            self.assertEqual(payload["error"]["code"], "cleanup_failed")
            self.assertGreaterEqual(payload["error"]["cleanup_error_count"], 1)
            self.assertFalse(work.exists(), "workdir cleanup must run even after mcp.close failure")

    def test_missing_fair_file_fails_nonzero_without_success_report(self):
        binary = find_binary()
        if not binary:
            self.skipTest("xref binary not available")
        result = subprocess.run(
            [
                sys.executable,
                str(SCRIPT),
                "--binary",
                binary,
                "--fair-c",
                str(Path(tempfile.gettempdir()) / "definitely-missing-fair-164.c"),
            ],
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertNotEqual(result.returncode, 0)
        payload = json.loads(result.stdout)
        self.assertFalse(payload["ok"])
        self.assertIn("error", payload)


if __name__ == "__main__":
    unittest.main(verbosity=2)
