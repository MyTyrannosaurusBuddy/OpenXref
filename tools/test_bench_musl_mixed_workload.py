#!/usr/bin/env python3
"""Unit, synthetic-fixture and negative-control tests for #164 mixed workload."""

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

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
BENCH = TOOLS / "bench-musl-mixed-workload.py"
VERIFIER = TOOLS / "verify_musl_mixed_report.py"
ARCHIVE = ROOT / "docs" / "data" / "musl-mixed-workload-164.results.json"


def load_module(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


B = load_module("bench_musl_mixed", BENCH)
V = load_module("verify_musl_mixed", VERIFIER)


def default_binary() -> str | None:
    if os.environ.get("XREF_BIN"):
        return os.environ["XREF_BIN"]
    for rel in ("target/release/xref.exe", "target/debug/xref.exe", "target/release/xref", "target/debug/xref"):
        candidate = ROOT / rel
        if candidate.is_file():
            return str(candidate)
    return None


class UnitTest(unittest.TestCase):
    def test_percentile_and_latency_summary(self):
        values = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0]
        self.assertEqual(B.percentile(values, 0.50), 5.0)
        self.assertEqual(B.percentile(values, 0.95), 10.0)
        self.assertIsNone(B.percentile([], 0.95))
        summary = B.latency_summary([1.0, 2.0, 3.0])
        self.assertEqual(summary["count"], 3)
        self.assertEqual(summary["p50_ms"], 2.0)
        self.assertEqual(V.latency_summary([1.0, 2.0, 3.0]), summary)

    def test_classification_separates_partial_busy_error_and_success(self):
        outcome, partial = B.classify_outcome(
            "/api/v1/search", 200, {"complete": False, "truncated": True}, "none"
        )
        self.assertEqual((outcome, partial), ("partial", True))
        outcome, partial = B.classify_outcome(
            "/api/v1/search", 200, {"complete": True, "truncated": False}, "none"
        )
        self.assertEqual((outcome, partial), ("success", False))
        outcome, partial = B.classify_outcome(
            "/api/v1/refs", 200, {"complete": False, "truncated": False}, "none"
        )
        self.assertEqual((outcome, partial), ("partial", True))
        outcome, partial = B.classify_outcome("/api/v1/search", 503, {"code": "busy"}, "busy")
        self.assertEqual((outcome, partial), ("busy", None))
        outcome, partial = B.classify_outcome("/api/v1/search", 0, None, "timeout")
        self.assertEqual((outcome, partial), ("error", None))
        outcome, partial = B.classify_outcome("/api/v1/search", 500, {"code": "internal"}, "http_error")
        self.assertEqual((outcome, partial), ("error", None))
        # Verifier classification invariant matches the benchmark classifier.
        self.assertEqual(V.expected_outcome(200, "none", True), "partial")
        self.assertEqual(V.expected_outcome(200, "none", False), "success")
        self.assertEqual(V.expected_outcome(503, "busy", None), "busy")
        self.assertEqual(V.expected_outcome(0, "timeout", None), "error")

    def test_oracle_evaluator_accepts_raw_truth_and_rejects_mismatch(self):
        pin = "gen-test"
        file_q = {
            "oracle": {
                "kind": "file_window",
                "path": "src/a.c",
                "start_line": 0,
                "end_line": 2,
                "total_lines": 3,
                "lines": ["aa", "bb"],
                "expected_outcome": "success",
            }
        }
        ok = B.evaluate_oracle(
            file_q,
            pin,
            {
                "status": 200,
                "outcome": "success",
                "payload": {
                    "snapshot_id": pin,
                    "path": "src/a.c",
                    "start_line": 0,
                    "end_line": 2,
                    "total_lines": 3,
                    "lines": ["aa", "bb"],
                },
            },
        )
        self.assertTrue(ok)
        bad = copy.deepcopy(
            {
                "status": 200,
                "outcome": "success",
                "payload": {
                    "snapshot_id": pin,
                    "path": "src/a.c",
                    "start_line": 0,
                    "end_line": 2,
                    "total_lines": 3,
                    "lines": ["aa", "WRONG"],
                },
            }
        )
        self.assertFalse(B.evaluate_oracle(file_q, pin, bad))
        heavy_q = {
            "oracle": {
                "kind": "heavy_search_partial",
                "expected_limit": 2,
                "expected_hits_count": 2,
                "hits_digest_sha256": B.canonical_digest([{"path": "a"}, {"path": "b"}]),
                "expected_outcome": "partial",
            }
        }
        heavy_ok = B.evaluate_oracle(
            heavy_q,
            pin,
            {
                "status": 200,
                "outcome": "partial",
                "payload": {
                    "snapshot_id": pin,
                    "hits": [{"path": "a"}, {"path": "b"}],
                    "complete": False,
                    "truncated": True,
                    "candidate_files": 1,
                    "scanned_files": 1,
                },
            },
        )
        self.assertTrue(heavy_ok)
        heavy_as_success = {
            "status": 200,
            "outcome": "success",
            "payload": {
                "snapshot_id": pin,
                "hits": [{"path": "a"}, {"path": "b"}],
                "complete": False,
                "truncated": True,
                "candidate_files": 1,
                "scanned_files": 1,
            },
        }
        self.assertFalse(B.evaluate_oracle(heavy_q, pin, heavy_as_success))

    def test_redaction_self_check_rejects_leak_and_output_guard_refuses_overwrite(self):
        with self.assertRaises(B.BenchError) as ctx:
            B.redaction_self_check({"a": "secret_private_path"}, {"secret_private_path"})
        self.assertEqual(ctx.exception.code, "redaction_self_check_failed")
        self.assertTrue(B.redaction_self_check({"a": "safe"}, {"secret_private_path"})["self_check_ok"])
        with tempfile.TemporaryDirectory() as tmp:
            existing = Path(tmp) / "existing.json"
            existing.write_text("keep\n", encoding="utf-8")
            with self.assertRaises(B.BenchError) as ctx:
                B.output_guard(str(existing))
            self.assertEqual(ctx.exception.code, "output_exists")
            self.assertEqual(existing.read_text(encoding="utf-8"), "keep\n")
            dangling = Path(tmp) / "dangling.json"
            try:
                dangling.symlink_to(Path(tmp) / "missing-target.json")
            except (OSError, NotImplementedError) as exc:
                self.skipTest(f"symlink unavailable: {exc}")
            with self.assertRaises(B.BenchError) as ctx:
                B.output_guard(str(dangling))
            self.assertEqual(ctx.exception.code, "output_symlink")
            self.assertFalse((Path(tmp) / "missing-target.json").exists())

    def test_config_validation_rejects_warmup_repeat_and_oversized_workload(self):
        base = {
            "schema": B.CONFIG_SCHEMA,
            "light_queries": [
                {
                    "alias": "L01",
                    "opcode": "file_window",
                    "endpoint": "/api/v1/file",
                    "params": {"path": "x", "start_line": 0, "end_line": 1},
                    "oracle": {"kind": "file_window"},
                }
            ],
            "heavy_query": {
                "opcode": "heavy_search",
                "endpoint": "/api/v1/search",
                "params": {"q": "x", "limit": 5},
                "oracle": {"kind": "heavy_search_partial"},
            },
            "wrong_pin": "wrong",
            "repeats": 3,
            "warmup_passes": 1,
            "light_concurrency": 2,
            "heavy_concurrency": 2,
            "light_rounds_per_block": 2,
            "heavy_max_requests_per_worker": 2,
        }
        B.validate_config(base)
        for mutate in (
            lambda c: c.update({"repeats": 2}),
            lambda c: c.update({"warmup_passes": 0}),
            lambda c: c.update({"light_queries": []}),
            lambda c: c.update({"heavy_max_requests_per_worker": 0}),
        ):
            bad = copy.deepcopy(base)
            mutate(bad)
            with self.assertRaises(B.BenchError) as ctx:
                B.validate_config(bad)
            self.assertEqual(ctx.exception.code, "config_invalid")

    def test_collect_forbidden_strings_excludes_public_enums_but_keeps_private(self):
        config = {
            "schema": B.CONFIG_SCHEMA,
            "public_workload_id": "public-id",
            "pin_alias": "pin-current",
            "mount_aliases": ["repo-a"],
            "light_queries": [
                {
                    "alias": "L01",
                    "opcode": "file_window",
                    "endpoint": "/api/v1/file",
                    "params": {"path": "/private/src/x.c"},
                    "oracle": {"kind": "file_window", "lines": ["secret line"]},
                }
            ],
        }
        forbidden = B.collect_forbidden_strings(config, ["gen-actual-pin"])
        self.assertIn("/private/src/x.c", forbidden)
        self.assertIn("secret line", forbidden)
        self.assertIn("gen-actual-pin", forbidden)
        self.assertNotIn("public-id", forbidden)
        self.assertNotIn("pin-current", forbidden)
        self.assertNotIn("repo-a", forbidden)
        self.assertNotIn("file_window", forbidden)


class SyntheticFixtureTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.binary = default_binary()
        if not cls.binary or not Path(cls.binary).is_file():
            raise unittest.SkipTest("XREF_BIN not available for synthetic mixed workload smoke")
        cls.tmp = tempfile.TemporaryDirectory(prefix="openxref-164-test-")
        root = Path(cls.tmp.name)
        cls.report_path = root / "public-report.json"
        cls.private_path = root / "private-evidence.json"
        result = subprocess.run(
            [
                sys.executable,
                str(BENCH),
                "--fixture",
                "synthetic",
                "--binary",
                cls.binary,
                "--out",
                str(cls.report_path),
                "--private-out",
                str(cls.private_path),
            ],
            capture_output=True,
            text=True,
            timeout=180,
        )
        if result.returncode != 0:
            raise AssertionError(
                f"synthetic benchmark failed rc={result.returncode}: {result.stdout[-2000:]} {result.stderr[-1000:]}"
            )
        cls.report = json.loads(cls.report_path.read_text(encoding="utf-8"))
        cls.private = json.loads(cls.private_path.read_text(encoding="utf-8"))

    @classmethod
    def tearDownClass(cls):
        temp_dir = getattr(cls, "tmp", None)
        if temp_dir is not None:
            temp_dir.cleanup()

    def test_synthetic_report_passes_verifier_and_has_required_public_shape(self):
        result = V.validate_report(self.report)
        self.assertTrue(result["ok"])
        self.assertEqual(result["fixture_kind"], "public_synthetic_git_ab")
        self.assertEqual(result["repeats"], 3)
        self.assertGreaterEqual(result["light_query_count"], 6)
        self.assertLessEqual(result["light_query_count"], 12)
        self.assertIs(result["actual_overlap_all_mixed_repeats"], True)
        self.assertGreater(result["total_heavy_overlapping_light"], 0)
        self.assertEqual(result["outcomes"]["mixed_heavy"]["success"], 0)
        self.assertGreater(result["outcomes"]["mixed_heavy"]["partial"], 0)
        self.assertEqual(result["outcomes"]["light_alone"]["error"], 0)
        self.assertEqual(result["outcomes"]["mixed_light"]["error"], 0)
        self.assertIs(result["artifact_reused"], False)
        self.assertIs(self.report["controls"]["cross_generation_isolation_ok"], True)
        self.assertIs(self.report["controls"]["wrong_pin_typed_409"], True)
        self.assertIs(self.report["fixture"]["cross_generation_content_differs"], True)
        # Public output is allowlisted and carries no private paths/tokens/pins.
        public_text = self.report_path.read_text(encoding="utf-8")
        for forbidden in (
            "src/file_0000.c",
            "unique_tok_",
            "hot_signal",
            "pin-a",
            "pin-b",
            "gen-",
        ):
            if forbidden == "pin-a" or forbidden == "pin-b":
                # Aliases are public opaque tokens and allowed in metadata.
                continue
            self.assertNotIn(forbidden, public_text)
        # Private evidence is optional and stays separate.
        self.assertIn("config", self.private)

    def test_fake_overlap_mutations_rejected(self):
        report = copy.deepcopy(self.report)
        # Move all heavy events after the light window; leave summary claiming overlap.
        for event in report["phases"]["events"]["mixed_heavy"]:
            shift = 100_000.0
            event["start_ms"] += shift
            event["end_ms"] += shift
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(report)
        self.assertEqual(ctx.exception.code, "overlap_invalid")

        report2 = copy.deepcopy(self.report)
        for event in report2["phases"]["events"]["mixed_heavy"]:
            shift = 100_000.0
            event["start_ms"] += shift
            event["end_ms"] += shift
        for item in report2["phases"]["overlap"]["by_repeat"]:
            item.update(
                {
                    "heavy_window_start_ms": item["heavy_window_start_ms"] + 100_000.0,
                    "heavy_window_end_ms": item["heavy_window_end_ms"] + 100_000.0,
                    "heavy_overlapping_light_count": 0,
                    "heavy_started_during_light_count": 0,
                    "heavy_completed_during_light_count": 0,
                    "actual_overlap": False,
                }
            )
        report2["phases"]["overlap"]["all_mixed_repeats_actual_overlap"] = False
        report2["phases"]["overlap"]["total_heavy_overlapping_light"] = 0
        report2["phases"]["overlap"]["total_heavy_completed_during_light"] = 0
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(report2)
        self.assertEqual(ctx.exception.code, "no_actual_overlap")

    def test_swapped_or_mutated_counts_rejected(self):
        report = copy.deepcopy(self.report)
        report["phases"]["summary"]["light_alone"]["requests"] += 1
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(report)
        self.assertEqual(ctx.exception.code, "aggregate_mismatch")

        swapped = copy.deepcopy(self.report)
        swapped["phases"]["summary"]["mixed_light"], swapped["phases"]["summary"]["mixed_heavy"] = (
            swapped["phases"]["summary"]["mixed_heavy"],
            swapped["phases"]["summary"]["mixed_light"],
        )
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(swapped)
        self.assertEqual(ctx.exception.code, "aggregate_mismatch")

        class_swap = copy.deepcopy(self.report)
        class_swap["phases"]["events"]["mixed_heavy"][0]["workload_class"] = "light"
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(class_swap)
        self.assertEqual(ctx.exception.code, "class_mismatch")

        opcode_swap = copy.deepcopy(self.report)
        opcode_swap["phases"]["events"]["mixed_light"][0]["opcode"] = "heavy_search"
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(opcode_swap)
        self.assertEqual(ctx.exception.code, "class_mismatch")

        latency = copy.deepcopy(self.report)
        latency["phases"]["summary"]["light_alone"]["latency_ms"]["p95_ms"] += 1.0
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(latency)
        self.assertEqual(ctx.exception.code, "aggregate_mismatch")

        overlap = copy.deepcopy(self.report)
        overlap["phases"]["overlap"]["by_repeat"][0]["heavy_overlapping_light_count"] += 1
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(overlap)
        self.assertEqual(ctx.exception.code, "overlap_invalid")

    def test_partial_or_error_counted_as_success_rejected(self):
        # Heavy event partial flag flipped to success.
        report = copy.deepcopy(self.report)
        report["phases"]["events"]["mixed_heavy"][0]["outcome"] = "success"
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(report)
        self.assertEqual(ctx.exception.code, "classification_invalid")

        # Heavy partial all fields flipped to success while keeping oracle true.
        report2 = copy.deepcopy(self.report)
        event = report2["phases"]["events"]["mixed_heavy"][0]
        event["response_partial"] = False
        event["outcome"] = "success"
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(report2)
        self.assertEqual(ctx.exception.code, "classification_invalid")

        # Summary moves partial into success without changing events.
        report3 = copy.deepcopy(self.report)
        mixed = report3["phases"]["summary"]["mixed_heavy"]
        mixed["outcomes"]["success"] += mixed["outcomes"]["partial"]
        mixed["outcomes"]["partial"] = 0
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(report3)
        self.assertEqual(ctx.exception.code, "aggregate_mismatch")

        # Error event cannot claim oracle_ok=true.
        report4 = copy.deepcopy(self.report)
        event = report4["phases"]["events"]["mixed_heavy"][0]
        event["http_status"] = 500
        event["error_class"] = "http_error"
        event["response_partial"] = None
        event["outcome"] = "error"
        event["oracle_ok"] = True
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(report4)
        self.assertEqual(ctx.exception.code, "classification_invalid")

        # Verdict tamper.
        report5 = copy.deepcopy(self.report)
        report5["verdict"]["actual_overlap_all_mixed_repeats"] = False
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(report5)
        self.assertEqual(ctx.exception.code, "verdict_mismatch")

    def test_sensitive_field_or_unknown_key_rejected(self):
        for mutate in (
            lambda r: r.update({"private_path": "/tmp/secret"}),
            lambda r: r["workload"].update({"query": "private query"}),
            lambda r: r["phases"]["events"]["light_alone"][0].update({"target": "/api/v1/file?path=x"}),
            lambda r: r["controls"].update({"raw_error": "boom"}),
        ):
            report = copy.deepcopy(self.report)
            mutate(report)
            with self.assertRaises(V.VerifyError) as ctx:
                V.validate_report(report)
            self.assertEqual(ctx.exception.code, "sensitive_field_or_schema_error")

    def test_cli_output_refuses_existing_and_dangling_symlink(self):
        with tempfile.TemporaryDirectory() as tmp:
            existing = Path(tmp) / "existing.json"
            existing.write_text("keep\n", encoding="utf-8")
            result = subprocess.run(
                [
                    sys.executable,
                    str(BENCH),
                    "--fixture",
                    "synthetic",
                    "--binary",
                    self.binary,
                    "--out",
                    str(existing),
                ],
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(result.returncode, 2)
            self.assertEqual(json.loads(result.stdout)["error"]["code"], "output_exists")
            self.assertEqual(existing.read_text(encoding="utf-8"), "keep\n")

            dangling = Path(tmp) / "dangling.json"
            try:
                dangling.symlink_to(Path(tmp) / "missing.json")
            except (OSError, NotImplementedError) as exc:
                self.skipTest(f"symlink unavailable: {exc}")
            result = subprocess.run(
                [
                    sys.executable,
                    str(BENCH),
                    "--fixture",
                    "synthetic",
                    "--binary",
                    self.binary,
                    "--out",
                    str(dangling),
                ],
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(result.returncode, 2)
            self.assertEqual(json.loads(result.stdout)["error"]["code"], "output_symlink")
            self.assertFalse((Path(tmp) / "missing.json").exists())

            verifier_existing = Path(tmp) / "verify-existing.json"
            verifier_existing.write_text("keep-v\n", encoding="utf-8")
            result = subprocess.run(
                [
                    sys.executable,
                    str(VERIFIER),
                    "--report",
                    str(self.report_path),
                    "--out",
                    str(verifier_existing),
                ],
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(result.returncode, 1)
            self.assertEqual(json.loads(result.stdout)["error"]["code"], "output_exists")
            self.assertEqual(verifier_existing.read_text(encoding="utf-8"), "keep-v\n")

    def test_authorized_mode_missing_artifact_fails_typed_without_indexing(self):
        with tempfile.TemporaryDirectory() as tmp:
            report_path = Path(tmp) / "out.json"
            result = subprocess.run(
                [
                    sys.executable,
                    str(BENCH),
                    "--fixture",
                    "authorized",
                    "--binary",
                    self.binary,
                    "--index",
                    str(Path(tmp) / "does-not-exist"),
                    "--root",
                    str(Path(tmp) / "root"),
                    "--snapshot",
                    "gen-does-not-exist",
                    "--config",
                    str(Path(tmp) / "missing-config.json"),
                    "--out",
                    str(report_path),
                ],
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertNotEqual(result.returncode, 0)
            payload = json.loads(result.stdout)
            self.assertFalse(payload["ok"])
            self.assertEqual(payload["error"]["code"], "config_invalid")
            self.assertFalse(report_path.exists())

    def test_archive_report_if_present_passes_verifier(self):
        if not ARCHIVE.exists():
            self.skipTest("authorized public archive not generated")
        result = V.validate_report(json.loads(ARCHIVE.read_text(encoding="utf-8")))
        self.assertTrue(result["ok"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
