#!/usr/bin/env python3
"""Unit and verifier negative-control tests for #161 Web reading benchmark."""

from __future__ import annotations

import copy
import hashlib
import importlib.util
import json
import subprocess
import tempfile
import unittest
from pathlib import Path

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
TASKS_PATH = TOOLS / "real-project-web-reading.tasks.json"
CORPUS_MANIFEST_PATH = ROOT / "docs" / "data" / "linux-v6.12-sched.manifest.json"
ARTIFACT_PATH = ROOT / "docs" / "data" / "web-reading-linux-v6.12-8dfdec5.results.json"
VERIFIER_PATH = TOOLS / "verify_web_reading_report.py"
BENCH_PATH = TOOLS / "bench-web-reading.mjs"

spec = importlib.util.spec_from_file_location("verify_web_reading_report", VERIFIER_PATH)
assert spec is not None and spec.loader is not None
V = importlib.util.module_from_spec(spec)
spec.loader.exec_module(V)


class TaskManifestTest(unittest.TestCase):
    def setUp(self):
        self.tasks = json.loads(TASKS_PATH.read_text(encoding="utf-8"))
        self.corpus = json.loads(CORPUS_MANIFEST_PATH.read_text(encoding="utf-8"))

    def test_manifest_matches_pinned_real_public_corpus(self):
        V.validate_manifest(self.tasks, self.corpus)
        self.assertEqual(len(self.tasks["tasks"]), 6)
        self.assertEqual(self.tasks["corpus"]["repository"], "torvalds/linux")
        self.assertEqual(self.tasks["corpus"]["commit"], "adc218676eef25575469234709c2d87185ca223a")
        self.assertEqual(self.tasks["corpus"]["file_count"], 7)
        self.assertEqual(self.tasks["corpus"]["total_bytes"], 801013)
        self.assertEqual(self.tasks["corpus"]["tag"], "v6.12")

    def test_frozen_truth_is_independent_and_internally_consistent(self):
        by_id = {t["id"]: t for t in self.tasks["tasks"]}
        w1 = by_id["search_definition_read"]["truth"]
        self.assertEqual(w1["line_text"][w1["start_character"]:w1["end_character"]], "sugov_update_single_freq")
        self.assertEqual(w1["start_byte"] + len("static void "), w1["start_byte"] + 12)
        w2 = by_id["long_file_outline_find"]["truth"]
        self.assertEqual(w2["find_outcome"], "truncated")
        self.assertEqual(w2["find_matches_seen"], 21)
        self.assertEqual(len(w2["find_entries"]), 20)
        self.assertEqual(w2["find_entries"][19]["line1"], 6085)
        self.assertEqual(w2["find_entries"][19]["start_character"], 2)
        self.assertEqual(
            V.sha256_json(w2["find_entries"]),
            w2["find_entries_sha256"],
        )
        w3 = by_id["ambiguous_candidate_selection"]
        self.assertEqual(w3["expected_status"], "partial")
        self.assertEqual(w3["expected_classification"], "partial_ambiguous_l1")
        self.assertEqual(len(w3["truth"]["candidate_definitions"]), 2)
        w4 = by_id["refs_preview_and_return"]["truth"]
        self.assertEqual([r["line1"] for r in w4["refs"]], [9481, 9596])
        self.assertEqual([line["line1"] for line in w4["preview"]["lines"]], [9479, 9480, 9481, 9482, 9483])
        w5 = by_id["permalink_new_page"]["truth"]
        self.assertEqual(w5["expected_permalink_params"], {"path": "kernel/sched/fair.c", "line": "9456", "char": "13"})
        w6 = by_id["negative_controls"]["truth"]
        self.assertIsNone(w6["coverage"]["active_origin"])
        self.assertEqual(w6["coverage"]["by_origin"], [])
        self.assertEqual(w6["partial_declaration_only"]["declaration_loc_label"], "kernel/sched/pelt.h:5:5")

    def test_manifest_truth_hashes_catch_tampering(self):
        tampered = copy.deepcopy(self.tasks)
        w2 = next(t for t in tampered["tasks"] if t["id"] == "long_file_outline_find")["truth"]
        w2["find_entries"][0]["line0"] += 1
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_manifest(tampered, self.corpus)
        self.assertEqual(ctx.exception.code, "truth_mismatch")


class ReportVerifierNegativeControlTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not ARTIFACT_PATH.exists():
            raise unittest.SkipTest(f"artifact missing: {ARTIFACT_PATH}")
        cls.tasks = json.loads(TASKS_PATH.read_text(encoding="utf-8"))
        cls.corpus_manifest = json.loads(CORPUS_MANIFEST_PATH.read_text(encoding="utf-8"))
        cls.report = json.loads(ARTIFACT_PATH.read_text(encoding="utf-8"))

    def mutate_and_expect(self, mutate, expected_code):
        report = copy.deepcopy(self.report)
        mutate(report)
        with self.assertRaises(V.VerifyError) as ctx:
            V.verify_report(report, self.tasks, self.corpus_manifest)
        self.assertEqual(ctx.exception.code, expected_code, ctx.exception.message)

    def test_real_artifact_passes_verification(self):
        result = V.verify_report(self.report, self.tasks, self.corpus_manifest)
        self.assertTrue(result["ok"])
        self.assertEqual(result["status"], "success")
        self.assertEqual(result["task_count"], 6)
        self.assertEqual(result["success_tasks"], 5)
        self.assertEqual(result["partial_tasks"], 1)
        self.assertEqual(result["checked_repeats"], 18)
        self.assertFalse(result["binary_dirty"])
        self.assertEqual(result["corpus_commit"], "adc218676eef25575469234709c2d87185ca223a")

    def test_missing_task_rejected(self):
        def mutate(r):
            r["tasks"].pop()
        self.mutate_and_expect(mutate, "task_set_mismatch")

    def test_extra_or_duplicate_task_rejected(self):
        def mutate(r):
            r["tasks"].append(copy.deepcopy(r["tasks"][0]))
        self.mutate_and_expect(mutate, "task_set_mismatch")

    def test_wrong_pin_rejected(self):
        def mutate(r):
            r["tasks"][0]["repeats"][0]["observed"]["pin"] = "gen-wrong-pin-negative-control"
        self.mutate_and_expect(mutate, "pin_mismatch")

    def test_wrong_report_index_pin_rejected(self):
        def mutate(r):
            r["index"]["pin"] = "gen-wrong-pin-negative-control"
        self.mutate_and_expect(mutate, "pin_mismatch")

    def test_wrong_w1_line_evidence_rejected(self):
        def mutate(r):
            r["tasks"][0]["repeats"][0]["observed"]["line_text"] += " tampered"
        self.mutate_and_expect(mutate, "evidence_mismatch")

    def test_wrong_w2_dom_entry_and_highlight_rejected(self):
        def first_entry(r):
            r["tasks"][1]["repeats"][0]["observed"]["find_entries"][0]["start_byte"] += 1
        self.mutate_and_expect(first_entry, "evidence_mismatch")

        def invisible_highlight(r):
            r["tasks"][1]["repeats"][0]["observed"]["highlight"]["visible"] = False
        self.mutate_and_expect(invisible_highlight, "evidence_mismatch")

    def test_forged_partial_as_success_rejected(self):
        def mutate(r):
            r["tasks"][2]["status"] = "success"
            r["tasks"][2]["classification"] = "success"
            for rep in r["tasks"][2]["repeats"]:
                rep["status"] = "success"
                rep["classification"] = "success"
        self.mutate_and_expect(mutate, "task_status_mismatch")

    def test_task_truth_mismatch_rejected(self):
        def mutate(r):
            r["tasks"][0]["truth"]["line_text"] = "fake truth"
        self.mutate_and_expect(mutate, "task_truth_mismatch")

    def test_http_request_count_mismatch_rejected(self):
        def mutate(r):
            r["tasks"][3]["repeats"][0]["http"]["task_operations"]["requests"] += 1
        self.mutate_and_expect(mutate, "http_count_mismatch")

    def test_forged_operation_endpoint_status_and_error_rejected(self):
        def forged_peer_case(r):
            ex = r["tasks"][0]["repeats"][0]["http"]["task_operations"]["exchanges"][0]
            ex["path"] = "/api/v1/not-a-real-endpoint"
            ex["status"] = 500
            ex["error"] = "body unavailable"
        self.mutate_and_expect(forged_peer_case, "http_evidence_mismatch")

        def wrong_known_route(r):
            ex = r["tasks"][0]["repeats"][0]["http"]["task_operations"]["exchanges"][0]
            ex["path"] = "/api/v1/refs"
        self.mutate_and_expect(wrong_known_route, "http_evidence_mismatch")

        def unexpected_500_success_body(r):
            ex = r["tasks"][0]["repeats"][0]["http"]["task_operations"]["exchanges"][0]
            ex["status"] = 500
        self.mutate_and_expect(unexpected_500_success_body, "http_evidence_mismatch")

        def failed_exchange(r):
            ex = r["tasks"][0]["repeats"][0]["http"]["task_operations"]["exchanges"][0]
            ex["failed"] = True
            ex["failure"] = "net::ERR_FAILED"
            ex["bytes"] = None
        self.mutate_and_expect(failed_exchange, "http_evidence_mismatch")

        def unknown_error_on_initial(r):
            ex = r["tasks"][0]["repeats"][0]["http"]["initial_load"]["exchanges"][0]
            ex["error"] = "response.body unavailable"
        self.mutate_and_expect(unknown_error_on_initial, "http_evidence_mismatch")

        def forged_initial_endpoint(r):
            ex = r["tasks"][0]["repeats"][0]["http"]["initial_load"]["exchanges"][-1]
            ex["path"] = "/api/v1/unknown"
        self.mutate_and_expect(forged_initial_endpoint, "http_evidence_mismatch")

    def test_expected_no_body_304_asset_semantics_validated(self):
        def wrong_304_bytes(r):
            for rep in r["tasks"][5]["repeats"]:
                for ex in rep["http"]["task_operations"]["exchanges"]:
                    if ex["status"] == 304:
                        ex["bytes"] = 5
                        return
            raise AssertionError("fixture has no 304 asset exchange")
        self.mutate_and_expect(wrong_304_bytes, "http_evidence_mismatch")

        def wrong_304_reason(r):
            for rep in r["tasks"][5]["repeats"]:
                for ex in rep["http"]["task_operations"]["exchanges"]:
                    if ex["status"] == 304:
                        ex["body_unavailable_reason"] = "unknown"
                        return
            raise AssertionError("fixture has no 304 asset exchange")
        self.mutate_and_expect(wrong_304_reason, "http_evidence_mismatch")

    def test_w5_actual_clipboard_and_new_page_urls_parsed_and_compared(self):
        def peer_wrong_url(r):
            r["tasks"][4]["repeats"][0]["observed"]["clipboard_url"] = "http://127.0.0.1:61670/?path=WRONG.c&snapshot_id=gen-other&line=9"
        self.mutate_and_expect(peer_wrong_url, "evidence_mismatch")

        def wrong_path_consistently(r):
            o = r["tasks"][4]["repeats"][0]["observed"]
            bad = "http://127.0.0.1:61670/?path=WRONG.c&line=9456&char=13&snapshot_id=" + r["index"]["pin"]
            o["clipboard_url"] = bad
            o["new_page_url"] = bad
            o["clipboard_url_params"]["path"] = "WRONG.c"
            o["new_page_url_params"]["path"] = "WRONG.c"
        self.mutate_and_expect(wrong_path_consistently, "evidence_mismatch")

        def wrong_url_pin_consistently(r):
            o = r["tasks"][4]["repeats"][0]["observed"]
            bad = "http://127.0.0.1:61670/?path=kernel%2Fsched%2Ffair.c&line=9456&char=13&snapshot_id=gen-other"
            o["clipboard_url"] = bad
            o["new_page_url"] = bad
            o["clipboard_url_params"]["snapshot_id"] = "gen-other"
            o["new_page_url_params"]["snapshot_id"] = "gen-other"
        self.mutate_and_expect(wrong_url_pin_consistently, "pin_mismatch")

        def new_page_url_differs(r):
            o = r["tasks"][4]["repeats"][0]["observed"]
            o["new_page_url"] = o["new_page_url"].replace("line=9456", "line=9457")
        self.mutate_and_expect(new_page_url_differs, "evidence_mismatch")

    def test_http_byte_sum_mismatch_rejected(self):
        def mutate(r):
            r["tasks"][3]["repeats"][0]["http"]["initial_load"]["total_response_bytes"] += 7
        self.mutate_and_expect(mutate, "http_count_mismatch")

    def test_action_count_mismatch_rejected(self):
        def mutate(r):
            r["tasks"][0]["repeats"][0]["actions"]["total_actions"] += 1
        self.mutate_and_expect(mutate, "action_count_mismatch")

    def test_timing_aggregate_mismatch_rejected(self):
        def mutate(r):
            r["tasks"][0]["aggregate"]["wall_ms"]["min_ms"] += 10
        self.mutate_and_expect(mutate, "aggregate_mismatch")

        def samples(r):
            r["tasks"][0]["aggregate"]["wall_ms"]["samples"][0] += 1
        self.mutate_and_expect(samples, "aggregate_mismatch")

    def test_repeat_total_mismatch_rejected(self):
        def mutate(r):
            r["warm_repeats"]["repeat_total_task_ms"]["samples"][0] += 50
        self.mutate_and_expect(mutate, "aggregate_mismatch")

    def test_dirty_binary_rejected(self):
        def mutate(r):
            r["binary"]["build_info"]["dirty"] = True
            r["binary"]["build_info"]["dirty_label"] = "true"
        self.mutate_and_expect(mutate, "binary_invalid")

    def test_corpus_hash_tamper_rejected(self):
        def mutate(r):
            r["corpus"]["files"][0]["sha256"] = "0" * 64
        self.mutate_and_expect(mutate, "corpus_mismatch")

    def test_forged_ok_false_rejected(self):
        def mutate(r):
            r["ok"] = False
            r["status"] = "failed"
        self.mutate_and_expect(mutate, "report_not_success")

    def test_cli_exit_codes_and_json(self):
        ok = subprocess.run(
            ["python", str(VERIFIER_PATH), "--report", str(ARTIFACT_PATH)],
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(ok.returncode, 0, ok.stderr)
        payload = json.loads(ok.stdout)
        self.assertTrue(payload["ok"])
        with tempfile.TemporaryDirectory() as tmp:
            bad = copy.deepcopy(self.report)
            bad["tasks"].pop()
            bad_path = Path(tmp) / "bad.json"
            bad_path.write_text(json.dumps(bad), encoding="utf-8")
            failed = subprocess.run(
                ["python", str(VERIFIER_PATH), "--report", str(bad_path)],
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertNotEqual(failed.returncode, 0)
            payload = json.loads(failed.stdout)
            self.assertFalse(payload["ok"])
            self.assertEqual(payload["error"]["code"], "task_set_mismatch")


class BenchmarkCliBoundaryTest(unittest.TestCase):
    def test_refuses_existing_output_and_invalid_repeats(self):
        with tempfile.TemporaryDirectory() as tmp:
            existing = Path(tmp) / "existing.json"
            existing.write_text("keep-me\n", encoding="utf-8")
            binary = ROOT / "target" / "release" / ("xref.exe" if Path("C:/Windows").exists() else "xref")
            if not binary.exists():
                binary = ROOT / "target" / "debug" / ("xref.exe" if Path("C:/Windows").exists() else "xref")
            if not binary.exists():
                self.skipTest("no built xref binary for CLI boundary test")
            result = subprocess.run(
                [
                    "node", str(BENCH_PATH),
                    "--binary", str(binary),
                    "--web-dist", str(ROOT / "web" / "dist"),
                    "--corpus", tmp,
                    "--out", str(existing),
                ],
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(existing.read_text(encoding="utf-8"), "keep-me\n")
            self.assertIn("output_exists", result.stdout)
            bad_repeats = subprocess.run(
                [
                    "node", str(BENCH_PATH),
                    "--binary", str(binary),
                    "--fetch",
                    "--repeats", "2",
                ],
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertNotEqual(bad_repeats.returncode, 0)
            self.assertIn("invalid_argument", bad_repeats.stdout)

    def test_script_has_output_boundary_and_no_production_writes(self):
        source = BENCH_PATH.read_text(encoding="utf-8")
        self.assertIn("flag: 'wx'", source)
        self.assertIn("refusing to overwrite existing output target", source)
        self.assertIn("worktree_dirty_after_index", source)
        self.assertIn("--fetch", source)
        self.assertIn("playwright", source)
        self.assertIn("requestfailed", source)
        self.assertIn("body_read_error", source)
        self.assertIn("browser_request_failed", source)

    def test_browser_meter_real_request_failures_and_fail_closed(self):
        harness = TOOLS / "test_browser_meter.mjs"
        playwright_entry = ROOT / "web" / "node_modules" / "playwright" / "index.mjs"
        if not playwright_entry.exists():
            self.skipTest("playwright is not installed in web/node_modules")
        result = subprocess.run(
            ["node", str(harness)],
            capture_output=True,
            text=True,
            timeout=120,
        )
        self.assertEqual(result.returncode, 0, result.stdout + "\n" + result.stderr)
        payload = json.loads(result.stdout.strip().splitlines()[-1])
        self.assertTrue(payload["ok"])
        self.assertEqual(payload["snapshot"]["requests"], 5)
        self.assertEqual(payload["snapshot"]["failed_requests"], 2)
        self.assertEqual(payload["snapshot"]["no_body_requests"], 1)
        self.assertEqual(payload["snapshot"]["api_requests"], 4)
        self.assertIsNone(payload["snapshot"]["total_response_bytes"])
        self.assertIsNone(payload["snapshot"]["api_response_bytes"])


if __name__ == "__main__":
    unittest.main()
