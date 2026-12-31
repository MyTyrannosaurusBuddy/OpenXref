#!/usr/bin/env python3
"""Tests for tools/bench-mcp-workflow.py (#76)."""

from __future__ import annotations

import contextlib
import copy
import importlib.util
import io
import json
import os
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

path = Path(__file__).with_name("bench-mcp-workflow.py")
spec = importlib.util.spec_from_file_location("bench_mcp_workflow", path)
module = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(module)


class GeneratorTest(unittest.TestCase):
    def test_fixture_is_deterministic_and_expectations_come_from_source(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            one = module.generate_fixture(root / "one")
            two = module.generate_fixture(root / "two")
            self.assertEqual(one["fixture_id"], module.FIXTURE_ID)
            self.assertEqual(one["digest_sha256"], two["digest_sha256"])
            self.assertEqual(one["expected_refs"], two["expected_refs"])
            self.assertEqual(one["file_count"], 8)
            self.assertEqual(one["expected_ref_count"], 11)
            self.assertEqual(len(one["expected_distinct_paths"]), 5)
            self.assertEqual(
                one["expected_distinct_paths"],
                [
                    "src/callers/caller_01.c",
                    "src/callers/caller_02.c",
                    "src/callers/caller_03.c",
                    "src/callers/caller_04.c",
                    "src/callers/caller_05.c",
                ],
            )
            self.assertNotIn(module.NO_HIT_PATH, [r["path"] for r in one["expected_refs"]])

            pages = module.expected_page_slices(one["expected_refs"], module.DEFAULT_PAGE_LIMIT)
            self.assertEqual([len(p) for p in pages], [3, 3, 3, 2])
            self.assertGreaterEqual(len(pages), 4, "fixture must require >3 pages")

            keys = set()
            for expected in one["expected_refs"]:
                rel = expected["path"]
                data = (root / "one" / rel).read_bytes()
                self.assertNotIn(b"\r", data, "fixture must be LF-only")
                self.assertEqual(
                    data[expected["start_byte"] : expected["end_byte"]],
                    module.TARGET_SYMBOL.encode("utf-8"),
                )
                lines = data.decode("utf-8").split("\n")
                line_text = lines[expected["start_line"]]
                utf16_col = expected["start_character"]
                prefix = line_text.encode("utf-16-le")[: utf16_col * 2].decode("utf-16-le")
                self.assertTrue(line_text.startswith(prefix + module.TARGET_SYMBOL))
                key = (rel, expected["start_byte"], expected["end_byte"])
                self.assertNotIn(key, keys)
                keys.add(key)

            # Definition and explicit non-hit control are derived from source.
            self.assertEqual(one["definition"]["path"], module.TARGET_DEF_PATH)
            self.assertEqual(one["definition"]["start_line"], module.DEFINITION_LINE)
            self.assertEqual(one["definition"]["start_character"], module.DEFINITION_CHARACTER)
            self.assertEqual(one["non_hit"]["symbol"], module.NO_HIT_SYMBOL)
            self.assertNotEqual(one["non_hit"]["path"], module.TARGET_DEF_PATH)
            self.assertEqual(
                one["non_hit"]["lines"],
                (root / "one" / module.NO_HIT_PATH).read_text(encoding="utf-8").split("\n"),
            )


class ValidatorNegativeControlTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.manifest = module.generate_fixture(Path(self.temp.name))

    def tearDown(self):
        self.temp.cleanup()

    def test_missing_expected_reference_fails(self):
        expected = self.manifest["expected_refs"]
        actual = copy.deepcopy(expected[:-1])  # deliberately omit one expected ref
        with self.assertRaises(module.WorkflowError) as ctx:
            module.validate_refs_sequence(expected, actual)
        self.assertEqual(ctx.exception.code, "validation_failed")
        self.assertIn("count mismatch", ctx.exception.message)

    def test_wrong_range_and_duplicate_and_extra_fail(self):
        expected = self.manifest["expected_refs"]
        valid = copy.deepcopy(expected)
        module.validate_refs_sequence(expected, valid)  # baseline must pass

        wrong = copy.deepcopy(expected)
        wrong[0]["start_byte"] += 1
        with self.assertRaises(module.WorkflowError):
            module.validate_refs_sequence(expected, wrong)

        duplicate = copy.deepcopy(expected)
        duplicate[1] = copy.deepcopy(duplicate[0])
        with self.assertRaises(module.WorkflowError):
            module.validate_refs_sequence(expected, duplicate)

        extra = copy.deepcopy(expected) + [copy.deepcopy(expected[0])]
        with self.assertRaises(module.WorkflowError):
            module.validate_refs_sequence(expected, extra)


class ServerFailureRegressionTest(unittest.TestCase):
    """GPT review negative controls: failure paths must be typed, bounded and leak-free."""

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.log_dir = Path(self.temp.name) / "logs"
        self.log_dir.mkdir(parents=True, exist_ok=True)
        self.real_popen = subprocess.Popen
        self.procs: list[subprocess.Popen] = []
        self.handles: list[tuple[object, object]] = []

    def tearDown(self):
        for proc in self.procs:
            if proc.poll() is None:
                proc.kill()
                try:
                    proc.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    pass
        self.temp.cleanup()

    def fake_popen(self, args, **kwargs):
        # Spawn a real long-lived Python child so cleanup can be observed as
        # a real PID exiting, without needing a fake xref executable.
        del args
        self.handles.append((kwargs.get("stdout"), kwargs.get("stderr")))
        proc = self.real_popen(
            [sys.executable, "-c", "import time; time.sleep(60)"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        self.procs.append(proc)
        return proc

    def assert_child_cleaned(self):
        self.assertEqual(len(self.procs), 1, "Server constructor should have spawned one fake child")
        proc = self.procs[0]
        if proc.poll() is None:
            try:
                proc.wait(timeout=1)
            except subprocess.TimeoutExpired:
                pass
        self.assertIsNotNone(
            proc.poll(), f"serve child PID {proc.pid} still alive after constructor failure"
        )
        for stdout_handle, stderr_handle in self.handles:
            self.assertTrue(stdout_handle.closed, "server stdout log handle leaked")
            self.assertTrue(stderr_handle.closed, "server stderr log handle leaked")

    def test_never_ready_times_out_with_remaining_budget_and_cleans_child(self):
        timeouts_seen: list[float] = []
        calls = 0

        def fake_http(url, timeout_arg):
            nonlocal calls
            del url
            calls += 1
            timeouts_seen.append(timeout_arg)
            return 503, {"ready": False, "status": "starting"}

        started = time.monotonic()
        with mock.patch.object(module.subprocess, "Popen", side_effect=self.fake_popen), mock.patch.object(
            module, "http_get_json", side_effect=fake_http
        ):
            with self.assertRaises(module.WorkflowError) as ctx:
                module.Server(
                    Path("fake-xref"), Path("index"), Path("root"), 0.18, self.log_dir, "never-ready"
                )
        elapsed = time.monotonic() - started
        self.assertEqual(ctx.exception.code, "timeout")
        self.assertGreaterEqual(calls, 1, "must actually probe before timing out")
        self.assertLess(calls, 100, "must not busy-loop or run far past deadline")
        self.assertTrue(all(0 < value <= 0.18 + 0.001 for value in timeouts_seen))
        self.assertGreaterEqual(elapsed, 0.12)
        self.assertLess(elapsed, 2.0)
        self.assert_child_cleaned()

    def test_ready_after_deadline_is_timeout_not_success_and_cleans_child(self):
        def fake_http(url, timeout_arg):
            del url, timeout_arg
            time.sleep(0.25)  # return ready only after the 0.15s server deadline
            return 200, {"ready": True, "snapshot_id": "late"}

        with mock.patch.object(module.subprocess, "Popen", side_effect=self.fake_popen), mock.patch.object(
            module, "http_get_json", side_effect=fake_http
        ):
            with self.assertRaises(module.WorkflowError) as ctx:
                module.Server(
                    Path("fake-xref"), Path("index"), Path("root"), 0.15, self.log_dir, "late-ready"
                )
        self.assertEqual(ctx.exception.code, "timeout")
        self.assertIn("deadline", ctx.exception.message)
        self.assert_child_cleaned()

    def test_non_object_health_json_is_typed_error_and_cleans_child(self):
        def fake_http(url, timeout_arg):
            del url, timeout_arg
            return 200, []  # old code raised bare AttributeError on body.get

        with mock.patch.object(module.subprocess, "Popen", side_effect=self.fake_popen), mock.patch.object(
            module, "http_get_json", side_effect=fake_http
        ):
            with self.assertRaises(module.WorkflowError) as ctx:
                module.Server(
                    Path("fake-xref"), Path("index"), Path("root"), 1.0, self.log_dir, "bad-health"
                )
        self.assertIsInstance(ctx.exception, module.WorkflowError)
        self.assertEqual(ctx.exception.code, "health_invalid")
        self.assertIn("JSON object", ctx.exception.message)
        self.assert_child_cleaned()

    def test_invalid_numeric_arguments_return_strict_json(self):
        def reject_constant(value):
            raise ValueError(f"non-finite JSON constant: {value}")

        cases = [
            ["--timeout", "nan"],
            ["--timeout", "inf"],
            ["--timeout", "-inf"],
            ["--timeout", "1e309"],
            ["--timeout", "0"],
            ["--timeout", "-1"],
            ["--repeats", "0"],
            ["--repeats", "nan"],
            ["--page-limit", "-2"],
            ["--max-pages", "nan"],
        ]
        for case in cases:
            with self.subTest(case=case):
                output = io.StringIO()
                with contextlib.redirect_stdout(output):
                    rc = module.main(case)
                self.assertEqual(rc, 1)
                text = output.getvalue()
                self.assertNotIn("NaN", text)
                self.assertNotIn("Infinity", text)
                report = json.loads(text, parse_constant=reject_constant)
                self.assertFalse(report["ok"])
                self.assertEqual(report["status"], "failed")
                self.assertEqual(report["error"]["code"], "invalid_argument")


class SubprocessTimeoutReportTest(unittest.TestCase):
    """GPT review: partial output + timeout must still produce strict JSON reports."""

    @staticmethod
    def strict_loads(text: str):
        def reject_constant(value):
            raise ValueError(f"non-finite JSON constant: {value}")

        return json.loads(text, parse_constant=reject_constant)

    def test_as_text_handles_bytes_none_and_other(self):
        self.assertEqual(module._as_text(None), "")
        self.assertEqual(module._as_text(b"plain bytes"), "plain bytes")
        self.assertEqual(module._as_text(bytearray(b"abc")), "abc")
        self.assertIn("\ufffd", module._as_text(b"bad\xffutf8"))
        self.assertEqual(module._as_text(123), "123")

    def test_run_checked_timeout_with_partial_bytes_output_is_json_safe(self):
        script = (
            "import sys,time\n"
            "sys.stdout.write('partial stdout line\\n')\n"
            "sys.stdout.flush()\n"
            "sys.stderr.write('partial stderr line\\n')\n"
            "sys.stderr.flush()\n"
            "time.sleep(10)\n"
        )
        started = time.monotonic()
        with self.assertRaises(module.WorkflowError) as ctx:
            module.run_checked([sys.executable, "-c", script], 0.3)
        elapsed = time.monotonic() - started
        exc = ctx.exception
        self.assertEqual(exc.code, "timeout")
        self.assertIsInstance(exc.details["stdout"], str)
        self.assertIsInstance(exc.details["stderr"], str)
        self.assertIn("partial stdout line", exc.details["stdout"])
        self.assertIn("partial stderr line", exc.details["stderr"])
        self.assertLess(elapsed, 5.0)
        encoded = json.dumps(exc.to_dict(), ensure_ascii=False, allow_nan=False)
        parsed = self.strict_loads(encoded)
        self.assertEqual(parsed["code"], "timeout")
        self.assertIn("partial stdout line", parsed["details"]["stdout"])

    def test_index_timeout_with_partial_output_writes_strict_json_via_main(self):
        real_run_checked = module.run_checked
        script = (
            "import sys,time\n"
            "print('index partial stdout', flush=True)\n"
            "print('index partial stderr', file=sys.stderr, flush=True)\n"
            "time.sleep(10)\n"
        )

        def fake_run_checked(command, timeout, cwd=None):
            del timeout, cwd
            if len(command) >= 2 and command[1] == "index":
                return real_run_checked([sys.executable, "-c", script], 0.25)
            raise AssertionError(f"unexpected subprocess command: {command!r}")

        output = io.StringIO()
        with mock.patch.object(module, "resolve_binary", return_value=Path("fake-xref")), mock.patch.object(
            module,
            "binary_metadata",
            return_value={
                "path": "fake-xref",
                "build_info": {},
                "git_head": None,
                "git_dirty": None,
            },
        ), mock.patch.object(module, "run_checked", side_effect=fake_run_checked):
            with contextlib.redirect_stdout(output):
                rc = module.main(
                    [
                        "--binary",
                        "fake-xref",
                        "--repeats",
                        "1",
                        "--page-limit",
                        "3",
                        "--max-pages",
                        "20",
                        "--timeout",
                        "1",
                    ]
                )
        self.assertEqual(rc, 1)
        text = output.getvalue()
        self.assertNotIn("Traceback", text)
        report = self.strict_loads(text)
        self.assertFalse(report["ok"])
        self.assertEqual(report["status"], "failed")
        self.assertEqual(report["error"]["code"], "timeout")
        self.assertIsInstance(report["error"]["details"]["stdout"], str)
        self.assertIn("index partial stdout", report["error"]["details"]["stdout"])
        self.assertIn("index partial stderr", report["error"]["details"]["stderr"])

    def test_write_output_serialization_failure_falls_back_to_strict_json(self):
        for bad_report in (
            {"ok": True, "status": "success", "bad": b"\xff\xfe"},
            {"ok": True, "status": "success", "bad": float("nan")},
        ):
            with self.subTest(bad=type(bad_report["bad"]).__name__):
                output = io.StringIO()
                with contextlib.redirect_stdout(output):
                    ok = module.write_output(bad_report, None)
                self.assertFalse(ok)
                text = output.getvalue()
                self.assertNotIn("NaN", text)
                self.assertNotIn("Infinity", text)
                report = self.strict_loads(text)
                self.assertFalse(report["ok"])
                self.assertEqual(report["status"], "failed")
                self.assertEqual(report["error"]["code"], "report_serialization_failed")
        with tempfile.TemporaryDirectory() as tmp:
            out_path = Path(tmp) / "report.json"
            output = io.StringIO()
            with contextlib.redirect_stdout(output):
                ok = module.write_output({"ok": True, "bad": object()}, out_path)
            self.assertFalse(ok)
            file_report = self.strict_loads(out_path.read_text(encoding="utf-8"))
            self.assertEqual(file_report["error"]["code"], "report_serialization_failed")

    def test_main_subprocess_exit_nonzero_when_success_report_serialization_falls_back(self):
        with tempfile.TemporaryDirectory() as tmp:
            out_path = Path(tmp) / "report.json"
            driver = (
                "import importlib.util\n"
                f"spec = importlib.util.spec_from_file_location('bench', {str(path)!r})\n"
                "module = importlib.util.module_from_spec(spec)\n"
                "assert spec.loader is not None\n"
                "spec.loader.exec_module(module)\n"
                "def fake_run_benchmark(args, report):\n"
                "    report['ok'] = True\n"
                "    report['status'] = 'success'\n"
                "    report['bad'] = b'\\xff\\xfe'\n"
                "module.run_benchmark = fake_run_benchmark\n"
                f"raise SystemExit(module.main(['--binary', 'fake-xref', '--output', {str(out_path)!r}]))\n"
            )
            result = subprocess.run(
                [sys.executable, "-c", driver],
                capture_output=True,
                text=True,
                timeout=30,
                check=False,
            )
            self.assertNotEqual(result.returncode, 0)
            combined = result.stdout + result.stderr
            self.assertNotIn("Traceback", combined)
            self.assertNotIn("NaN", combined)
            self.assertNotIn("Infinity", combined)
            for text in (result.stdout, out_path.read_text(encoding="utf-8")):
                report = self.strict_loads(text)
                self.assertFalse(report["ok"])
                self.assertEqual(report["status"], "failed")
                self.assertEqual(report["error"]["code"], "report_serialization_failed")

    def test_write_output_io_failures_are_typed_nonzero_without_traceback(self):
        with tempfile.TemporaryDirectory() as tmp:
            output_dir = Path(tmp)  # writing a file over a directory fails
            stdout = io.StringIO()
            with contextlib.redirect_stdout(stdout):
                ok = module.write_output({"ok": True, "status": "success"}, output_dir)
            self.assertFalse(ok)
            report = self.strict_loads(stdout.getvalue())
            self.assertFalse(report["ok"])
            self.assertEqual(report["error"]["code"], "report_output_failed")

            # Through main: output write failure must exit non-zero and still
            # leave a typed strict JSON error report on stdout.
            with mock.patch.object(
                module,
                "run_benchmark",
                side_effect=lambda args, report: report.update(
                    {"ok": True, "status": "success"}
                ),
            ):
                stdout = io.StringIO()
                with contextlib.redirect_stdout(stdout):
                    rc = module.main(["--binary", "fake-xref", "--output", str(output_dir)])
            self.assertNotEqual(rc, 0)
            report = self.strict_loads(stdout.getvalue())
            self.assertFalse(report["ok"])
            self.assertEqual(report["error"]["code"], "report_output_failed")

        class BrokenStdout(io.StringIO):
            def write(self, value):
                raise OSError("stdout write failed")

        stderr = io.StringIO()
        with contextlib.redirect_stdout(BrokenStdout()), contextlib.redirect_stderr(stderr):
            ok = module.write_output({"ok": True, "status": "success"}, None)
        self.assertFalse(ok)
        error_report = self.strict_loads(stderr.getvalue())
        self.assertFalse(error_report["ok"])
        self.assertEqual(error_report["error"]["code"], "report_output_failed")


@unittest.skipUnless(os.environ.get("XREF_BIN"), "set XREF_BIN for end-to-end smoke")
class RealBinarySmokeTest(unittest.TestCase):
    def run_script(self, *args: str) -> tuple[subprocess.CompletedProcess, dict]:
        binary = os.environ["XREF_BIN"]
        result = subprocess.run(
            [sys.executable, str(path), "--binary", binary, *args],
            capture_output=True,
            text=True,
            timeout=90,
            check=False,
        )
        self.assertTrue(result.stdout.strip(), result.stderr)
        try:
            report = json.loads(result.stdout)
        except json.JSONDecodeError as exc:
            self.fail(f"stdout was not JSON: {exc}\nstdout:\n{result.stdout}\nstderr:\n{result.stderr}")
        return result, report

    def test_real_binary_workflow_passes_and_page_limit_failure_is_honest(self):
        result, report = self.run_script(
            "--repeats", "2", "--page-limit", "3", "--max-pages", "20", "--timeout", "30"
        )
        self.assertEqual(result.returncode, 0, report.get("error"))
        self.assertTrue(report["ok"])
        self.assertEqual(report["status"], "success")
        self.assertEqual(report["fixture"]["fixture_id"], module.FIXTURE_ID)
        self.assertEqual(report["fixture"]["expected_ref_count"], 11)
        self.assertEqual(report["workflow"]["observed"]["references_per_repeat"], 11)
        self.assertEqual(report["workflow"]["observed"]["pages_per_repeat"], 4)
        self.assertEqual(report["workflow"]["observed"]["tool_calls_per_repeat"], 6)
        self.assertEqual(report["workflow"]["observed"]["page_sizes_per_repeat"], [3, 3, 3, 2])
        self.assertEqual(len(report["workflow"]["samples"]), 2)
        self.assertEqual(report["workflow"]["aggregate"]["repeats"], 2)
        self.assertGreater(report["workflow"]["samples"][0]["protocol_reply_bytes"], 0)
        self.assertGreater(report["workflow"]["samples"][0]["effective_data_bytes"], 0)
        self.assertTrue(report["non_hit_control"]["passed"])
        self.assertEqual(report["non_hit_control"]["references_returned"], 0)
        self.assertTrue(report["negative_controls"]["wrong_pin"]["passed"])
        self.assertTrue(report["negative_controls"]["cross_generation"]["pins_are_distinct"])
        self.assertTrue(
            report["negative_controls"]["cross_generation"]["old_pin_rejected_without_fallback"]["passed"]
        )
        for check in report["negative_controls"]["wrong_pin"]["checks"]:
            self.assertEqual(check["code"], "snapshot_mismatch")
            self.assertEqual(check["attempts"], 1)
            self.assertFalse(check["contains_response"])

        failed, failed_report = self.run_script(
            "--repeats", "1", "--page-limit", "3", "--max-pages", "2", "--timeout", "30"
        )
        self.assertNotEqual(failed.returncode, 0)
        self.assertFalse(failed_report["ok"])
        self.assertEqual(failed_report["status"], "failed")
        self.assertEqual(failed_report["error"]["code"], "page_limit_exceeded")
        self.assertNotIn("workflow", failed_report)


if __name__ == "__main__":
    unittest.main()
