#!/usr/bin/env python3
"""Tests for tools/bench-mcp-workflow.py (#76)."""

from __future__ import annotations

import copy
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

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
