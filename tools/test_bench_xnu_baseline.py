#!/usr/bin/env python3
"""Regression tests for tools/bench-xnu-baseline.py and its archived result."""

from __future__ import annotations

import copy
import hashlib
import importlib.util
import json
import subprocess
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent
TOOL_PATH = Path(__file__).with_name("bench-xnu-baseline.py")
spec = importlib.util.spec_from_file_location("bench_xnu_baseline", TOOL_PATH)
module = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(module)

ARCHIVE_MANIFEST = ROOT / "docs" / "data" / "xnu-reading.manifest.json"
ARCHIVE_RESULTS = ROOT / "docs" / "data" / "xnu-reading.results.json"
MIXED_MANIFEST = ROOT / "docs" / "data" / "xnu-mixed-workload.manifest.json"
MIXED_RESULTS = ROOT / "docs" / "data" / "xnu-mixed-workload.results.json"
SNAPSHOT = "gen-test"


def point(
    path: str = "a.c",
    line0: int = 9,
    sc: int = 4,
    ec: int = 7,
    sb: int = 100,
    eb: int = 103,
) -> dict:
    return {
        "path": path,
        "start_line": line0,
        "end_line": line0,
        "start_character": sc,
        "end_character": ec,
        "start_byte": sb,
        "end_byte": eb,
    }


def sample_task() -> dict:
    return {
        "id": "sample",
        "description": "sample task",
        "search": {
            "query": "foo",
            "limit": 100,
            "hit": {**point(), "symbol": "foo", "line": 10, "line0": 9},
        },
        "file": {
            **point(),
            "line": 10,
            "line0": 9,
            "symbol": "foo",
            "line_text": "    foo();",
        },
        "point": {**point(), "line": 10, "line0": 9, "symbol": "foo"},
        "xref": {
            "expected_status": "resolved",
            "expected_via_reference": True,
            "target": {
                "name": "foo",
                "kind": "function",
                "role": "definition",
                "definition": point("b.c", 1, 0, 3, 10, 13),
            },
        },
        "refs": {
            "limit": 100,
            "expected": [{**point(), "kind": "call", "status": "resolved"}],
        },
    }


def search_payload() -> dict:
    return {
        "snapshot_id": SNAPSHOT,
        "complete": True,
        "truncated": False,
        "next_offset": None,
        "hits": [{**point(), "text": "    foo();"}],
        "candidate_files": 1,
        "scanned_files": 1,
        "full_scan": False,
    }


def file_payload() -> dict:
    lines = [""] * 20
    lines[9] = "    foo();"
    return {
        "snapshot_id": SNAPSHOT,
        "path": "a.c",
        "start_line": 0,
        "end_line": 20,
        "total_lines": 30,
        "lang": "c",
        "lines": lines,
    }


def xref_payload() -> dict:
    return {
        "snapshot_id": SNAPSHOT,
        "status": "resolved",
        "primary_symbol_id": 7,
        "candidates_truncated": False,
        "via_reference": True,
        "candidate_count": 1,
        "targets": [
            {
                "symbol_id": 7,
                "rank": 0,
                "name": "foo",
                "kind": "function",
                "role": "definition",
                "definition": point("b.c", 1, 0, 3, 10, 13),
            }
        ],
    }


def refs_payload() -> dict:
    return {
        "snapshot_id": SNAPSHOT,
        "requested_symbol_id": 7,
        "complete": True,
        "evidence_complete": True,
        "partial_reason": None,
        "next_cursor": None,
        "references": [{**point(), "kind": "call", "status": "resolved"}],
    }


class ConstantsTest(unittest.TestCase):
    def test_pinned_public_revision_and_tasks(self):
        self.assertEqual(module.XNU_REPOSITORY, "apple-oss-distributions/xnu")
        self.assertEqual(len(module.XNU_COMMIT), 40)
        self.assertEqual(module.XNU_COMMIT, module.XNU_COMMIT.lower())
        self.assertEqual(module.XNU_REVISION_SUBJECT, "xnu-12377.1.9")
        self.assertEqual(len(module.TASK_SPECS), 4)
        ids = [task["id"] for task in module.TASK_SPECS]
        self.assertEqual(len(ids), len(set(ids)))
        self.assertEqual(
            set(ids),
            {
                "throttle_lowpri_io_call_to_definition",
                "und_reply_struct_definition",
                "kernel_thread_create_call_to_definition",
                "vn_open_definition_and_refs",
            },
        )
        for task in module.TASK_SPECS:
            self.assertTrue(task["description"])
            self.assertTrue(task["search"]["query"])
            self.assertTrue(task["refs"]["expected"])
            self.assertIn(task["xref"]["expected_status"], {"resolved"})
            self.assertEqual(task["xref"]["target"]["role"], "definition")
            for loc in (task["search"]["hit"], task["file"], task["point"]):
                self.assertTrue(loc["path"])
                self.assertGreater(loc["line"], 0)
                self.assertTrue(loc["symbol"])
            for ref in task["refs"]["expected"]:
                self.assertIn(ref["kind"], {"call", "type", "reference"})
                self.assertEqual(ref["status"], "resolved")

    def test_point_from_line_computes_utf16_and_byte_ranges(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            line = "/* 😀 */ int foo(void) {\n"
            (root / "a.c").write_bytes(line.encode("utf-8"))
            loc = module.point_from_line(
                root, {"path": "a.c", "line": 1, "symbol": "foo"}
            )
            # UTF-16: "/* " (3) + emoji surrogate pair (2) + " */ int " (8) = 13.
            self.assertEqual(loc["line0"], 0)
            self.assertEqual(loc["start_character"], 13)
            self.assertEqual(loc["end_character"], 16)
            # UTF-8 bytes: prefix is 15 bytes because emoji is 4 bytes.
            self.assertEqual(loc["start_byte"], 15)
            self.assertEqual(loc["end_byte"], 18)
            self.assertEqual(loc["line_text"], line.rstrip("\n"))

            (root / "dup.c").write_text("foo foo\n", encoding="utf-8")
            with self.assertRaises(module.BaselineMismatch):
                module.point_from_line(
                    root, {"path": "dup.c", "line": 1, "symbol": "foo"}
                )
            with self.assertRaises(module.BaselineMismatch):
                module.point_from_line(
                    root, {"path": "dup.c", "line": 2, "symbol": "foo"}
                )

    def test_percentiles_and_latency_summary(self):
        values = [5.0, 1.0, 4.0, 2.0, 3.0]
        self.assertEqual(module.nearest_rank_percentile(values, 0.50), 3.0)
        self.assertEqual(module.nearest_rank_percentile(values, 0.95), 5.0)
        self.assertEqual(module.nearest_rank_percentile(values, 0.99), 5.0)
        self.assertIsNone(module.nearest_rank_percentile([], 0.5))
        summary = module.latency_summary(values)
        self.assertEqual(summary["count"], 5)
        self.assertEqual(summary["min_ms"], 1.0)
        self.assertEqual(summary["p50_ms"], 3.0)
        self.assertEqual(summary["p95_ms"], 5.0)
        self.assertEqual(summary["max_ms"], 5.0)
        empty = module.latency_summary([])
        self.assertEqual(empty["count"], 0)
        self.assertIsNone(empty["p50_ms"])


class ValidationTest(unittest.TestCase):
    def test_exact_expected_workflow_is_accepted(self):
        task = sample_task()
        hit = module.validate_search(task, search_payload(), SNAPSHOT)
        self.assertEqual(hit["path"], "a.c")
        info = module.validate_file(task, file_payload(), SNAPSHOT, 0, 20)
        self.assertEqual(info["line"], "    foo();")
        primary, target = module.validate_xref(task, xref_payload(), SNAPSHOT)
        self.assertEqual(primary, 7)
        self.assertEqual(target["definition"], task["xref"]["target"]["definition"])
        refs = module.validate_refs(task, refs_payload(), SNAPSHOT, 7)
        self.assertEqual(refs["reference_count"], 1)
        for endpoint, payload in (
            ("search", search_payload()),
            ("file", file_payload()),
            ("xref", xref_payload()),
            ("refs", refs_payload()),
        ):
            self.assertEqual(module.classify_response(endpoint, payload), "success")

    def test_wrong_expected_path_or_point_fails(self):
        base = sample_task()

        # Wrong expected search path, line, character, or end range.
        for mutate in (
            lambda t: t["search"]["hit"].update(path="wrong.c"),
            lambda t: t["search"]["hit"].update(start_line=10),
            lambda t: t["search"]["hit"].update(start_character=5),
            lambda t: t["search"]["hit"].update(end_character=8),
            lambda t: t["search"]["hit"].update(start_byte=101),
        ):
            task = copy.deepcopy(base)
            mutate(task)
            with self.assertRaises(module.BaselineMismatch):
                module.validate_search(task, search_payload(), SNAPSHOT)

        # Wrong expected file path / line / point.
        for mutate in (
            lambda t: t["file"].update(path="wrong.c"),
            lambda t: t["file"].update(line_text="    bar();"),
            lambda t: t["file"].update(start_character=5),
            lambda t: t["file"].update(line0=10),
        ):
            task = copy.deepcopy(base)
            mutate(task)
            with self.assertRaises(module.BaselineMismatch):
                module.validate_file(task, file_payload(), SNAPSHOT, 0, 20)

        # Wrong expected target definition path or point, or role.
        for mutate in (
            lambda t: t["xref"]["target"]["definition"].update(path="wrong.c"),
            lambda t: t["xref"]["target"]["definition"].update(start_line=2),
            lambda t: t["xref"]["target"]["definition"].update(start_character=1),
            lambda t: t["xref"]["target"]["definition"].update(end_character=4),
            lambda t: t["xref"]["target"]["definition"].update(start_byte=11),
            lambda t: t["xref"]["target"].update(role="declaration"),
            lambda t: t["xref"]["target"].update(name="bar"),
        ):
            task = copy.deepcopy(base)
            mutate(task)
            with self.assertRaises(module.BaselineMismatch):
                module.validate_xref(task, xref_payload(), SNAPSHOT)

        # Wrong expected reference path or point, or kind/status.
        for mutate in (
            lambda t: t["refs"]["expected"][0].update(path="wrong.c"),
            lambda t: t["refs"]["expected"][0].update(start_line=10),
            lambda t: t["refs"]["expected"][0].update(start_character=5),
            lambda t: t["refs"]["expected"][0].update(end_byte=104),
            lambda t: t["refs"]["expected"][0].update(kind="reference"),
            lambda t: t["refs"]["expected"][0].update(status="ambiguous"),
        ):
            task = copy.deepcopy(base)
            mutate(task)
            with self.assertRaises(module.BaselineMismatch):
                module.validate_refs(task, refs_payload(), SNAPSHOT, 7)

    def test_server_wrong_points_or_partial_responses_fail(self):
        task = sample_task()

        bad_hit = search_payload()
        bad_hit["hits"][0] = {**bad_hit["hits"][0], "path": "wrong.c"}
        with self.assertRaises(module.BaselineMismatch):
            module.validate_search(task, bad_hit, SNAPSHOT)
        for field, value in (
            ("start_line", 10),
            ("start_character", 5),
            ("end_character", 8),
            ("start_byte", 101),
        ):
            bad_hit = search_payload()
            bad_hit["hits"][0][field] = value
            with self.assertRaises(module.BaselineMismatch):
                module.validate_search(task, bad_hit, SNAPSHOT)

        partial_search = search_payload()
        partial_search["complete"] = False
        self.assertEqual(module.classify_response("search", partial_search), "partial")
        with self.assertRaises(module.BaselineMismatch):
            module.validate_search(task, partial_search, SNAPSHOT)
        truncated_search = search_payload()
        truncated_search["truncated"] = True
        with self.assertRaises(module.BaselineMismatch):
            module.validate_search(task, truncated_search, SNAPSHOT)

        wrong_file = file_payload()
        wrong_file["lines"][9] = "    bar();"
        with self.assertRaises(module.BaselineMismatch):
            module.validate_file(task, wrong_file, SNAPSHOT, 0, 20)
        wrong_file_char = file_payload()
        wrong_file_char["lines"][9] = "     foo();"
        with self.assertRaises(module.BaselineMismatch):
            module.validate_file(task, wrong_file_char, SNAPSHOT, 0, 20)

        wrong_target = xref_payload()
        wrong_target["targets"][0]["definition"]["start_character"] = 1
        with self.assertRaises(module.BaselineMismatch):
            module.validate_xref(task, wrong_target, SNAPSHOT)
        wrong_role = xref_payload()
        wrong_role["targets"][0]["role"] = "declaration"
        wrong_role["targets"][0]["definition"] = None
        with self.assertRaises(module.BaselineMismatch):
            module.validate_xref(task, wrong_role, SNAPSHOT)
        truncated_xref = xref_payload()
        truncated_xref["candidates_truncated"] = True
        self.assertEqual(module.classify_response("xref", truncated_xref), "partial")
        with self.assertRaises(module.BaselineMismatch):
            module.validate_xref(task, truncated_xref, SNAPSHOT)

        wrong_ref = refs_payload()
        wrong_ref["references"][0]["start_character"] = 5
        with self.assertRaises(module.BaselineMismatch):
            module.validate_refs(task, wrong_ref, SNAPSHOT, 7)
        partial_refs = refs_payload()
        partial_refs["complete"] = False
        self.assertEqual(module.classify_response("refs", partial_refs), "partial")
        with self.assertRaises(module.BaselineMismatch):
            module.validate_refs(task, partial_refs, SNAPSHOT, 7)
        incomplete_evidence = refs_payload()
        incomplete_evidence["evidence_complete"] = False
        with self.assertRaises(module.BaselineMismatch):
            module.validate_refs(task, incomplete_evidence, SNAPSHOT, 7)
        wrong_symbol = refs_payload()
        wrong_symbol["requested_symbol_id"] = 8
        with self.assertRaises(module.BaselineMismatch):
            module.validate_refs(task, wrong_symbol, SNAPSHOT, 7)


class MixedArchiveTest(unittest.TestCase):
    def test_archived_mixed_manifest_results_and_accounting(self):
        manifest = json.loads(MIXED_MANIFEST.read_text(encoding="utf-8"))
        results = json.loads(MIXED_RESULTS.read_text(encoding="utf-8"))
        self.assertEqual(manifest["kind"], "openxref-xnu-mixed-workload-manifest")
        self.assertEqual(results["kind"], "openxref-xnu-mixed-workload")
        self.assertEqual(results["status"], "success")
        self.assertEqual(results["failed_reasons"], [])
        self.assertEqual(manifest["corpus"]["digest_sha256"], module.XNU_CORPUS_DIGEST)
        self.assertEqual(manifest["corpus"]["file_count"], 5698)
        self.assertEqual(manifest["golden"]["light_task_id"], module.XNU_MIXED_LIGHT_TASK_ID)
        measurement = manifest["measurement"]
        self.assertEqual(measurement["light_task_id"], module.XNU_MIXED_LIGHT_TASK_ID)
        self.assertEqual(measurement["light_chain_steps"], list(module.XNU_MIXED_LIGHT_STEPS))
        self.assertEqual(measurement["light_chains"], 40)
        self.assertEqual(measurement["light_chains"], module.DEFAULT_MIXED_LIGHT_CHAINS)
        self.assertEqual(measurement["light_concurrency"], 1)
        self.assertEqual(measurement["heavy_query"], module.DEFAULT_MIXED_HEAVY_QUERY)
        self.assertEqual(measurement["heavy_limit"], module.DEFAULT_MIXED_HEAVY_LIMIT)
        self.assertEqual(
            measurement["heavy_concurrency"], module.DEFAULT_MIXED_HEAVY_CONCURRENCY
        )
        self.assertEqual(measurement["heavy_alone_requests"], 64)
        self.assertEqual(
            measurement["heavy_alone_requests"], module.DEFAULT_MIXED_HEAVY_ALONE_REQUESTS
        )
        self.assertFalse(measurement["cancellation"]["tested"])
        self.assertFalse(results["cancellation"]["tested"])
        self.assertEqual(results["measurement"], measurement)
        self.assertIn(
            "light.started_s < heavy.completed_s", measurement["overlap_rule"]
        )
        self.assertIn("coarse phase window", measurement["phase_overlap_rule"])
        self.assertIn(
            "simultaneous server-side execution", measurement["overlap_scope_note"]
        )
        self.assertIn(
            "request_id", measurement["accounting_reconciliation"]
        )

        light_alone = results["phases"]["light_alone"]
        heavy_alone = results["phases"]["heavy_alone"]
        mixed = results["phases"]["mixed"]
        mixed_light = mixed["light"]
        mixed_heavy = mixed["heavy"]
        for name, phase, expected_requests in (
            ("light_alone", light_alone, 160),
            ("mixed_light", mixed_light, 160),
            ("heavy_alone", heavy_alone, 64),
            ("mixed_heavy", mixed_heavy, None),
        ):
            self.assertEqual(module.mixed_accounting_problems(phase["accounting"]), [], name)
            self.assertEqual(
                phase["accounting"]["reconciliation"],
                "request_id_registered_before_dispatch",
                name,
            )
            self.assertEqual(phase["counts"]["error"], 0, name)
            self.assertEqual(phase["counts"]["busy"], 0, name)
            self.assertEqual(phase["validation_failures"], 0, name)
            if expected_requests is not None:
                self.assertEqual(phase["requests"], expected_requests, name)
                self.assertEqual(phase["accounting"]["planned_requests"], expected_requests)
            self.assertEqual(phase["accounting"]["missing_requests"], 0, name)
            self.assertEqual(phase["accounting"]["extra_requests"], 0, name)
            self.assertEqual(phase["accounting"]["missing_request_ids"], [], name)
            self.assertEqual(phase["accounting"]["extra_request_ids"], [], name)
            self.assertEqual(phase["accounting"]["duplicate_request_ids"], [], name)
            self.assertEqual(phase["accounting"]["worker_errors"], [], name)
            self.assertTrue(phase["latency_ms"]["count"] == phase["requests"], name)
            self.assertTrue(phase["rss_kb"]["available"], name)
            self.assertGreater(phase["rss_kb"]["max_kb"], 0, name)
            intervals = phase["request_intervals"]
            self.assertEqual(len(intervals), phase["requests"], name)
            ids = [entry["request_id"] for entry in intervals]
            self.assertEqual(len(ids), len(set(ids)), name)
            self.assertTrue(
                all(
                    isinstance(entry["started_s"], (int, float))
                    and isinstance(entry["completed_s"], (int, float))
                    and entry["started_s"] <= entry["completed_s"]
                    for entry in intervals
                ),
                name,
            )
        self.assertEqual(light_alone["counts"]["success"], 160)
        self.assertEqual(mixed_light["counts"]["success"], 160)
        self.assertEqual(light_alone["chain_latency_ms"]["count"], 40)
        self.assertEqual(mixed_light["chain_latency_ms"]["count"], 40)
        self.assertEqual(heavy_alone["counts"]["partial"], 64)
        self.assertEqual(mixed_heavy["counts"]["partial"], mixed_heavy["requests"])
        self.assertEqual(heavy_alone["throughput"]["requests"], 64)
        self.assertEqual(
            mixed_heavy["throughput"]["requests"], mixed_heavy["requests"]
        )
        overlap = mixed_heavy["overlap_evidence"]
        self.assertTrue(overlap["overlap_observed"])
        self.assertGreater(overlap["heavy_overlapping_light"], 0)
        self.assertGreater(overlap["light_overlapping_heavy"], 0)
        self.assertGreater(overlap["overlapping_request_pairs"], 0)
        self.assertTrue(overlap["phase_overlap_observed"])
        self.assertIn("strict inequality", overlap["overlap_rule"])
        self.assertIn("coarse phase window", overlap["phase_overlap_rule"])
        self.assertFalse(overlap["server_execution_simultaneity_measured"])
        self.assertIn("server-side execution", overlap["server_execution_simultaneity_note"])
        self.assertEqual(
            overlap["heavy_records_total"],
            overlap["heavy_completed_before_light"]
            + overlap["heavy_completed_during_light"]
            + overlap["heavy_completed_after_light"],
        )
        self.assertEqual(overlap["heavy_records_total"], mixed_heavy["requests"])
        self.assertEqual(overlap["light_requests_total"], mixed_light["requests"])
        recomputed = module.mixed_overlap_evidence(
            0.0,
            0.0,
            0.0,
            mixed_light["request_intervals"],
            mixed_heavy["request_intervals"],
        )
        for key in (
            "light_requests_total",
            "heavy_records_total",
            "light_overlapping_heavy",
            "heavy_overlapping_light",
            "overlapping_request_pairs",
            "overlap_observed",
        ):
            self.assertEqual(recomputed[key], overlap[key], key)
        summary = results["summary"]
        self.assertEqual(summary["light_alone_p50_ms"], light_alone["latency_ms"]["p50_ms"])
        self.assertEqual(summary["light_alone_p95_ms"], light_alone["latency_ms"]["p95_ms"])
        self.assertEqual(summary["mixed_light_p50_ms"], mixed_light["latency_ms"]["p50_ms"])
        self.assertEqual(summary["mixed_light_p95_ms"], mixed_light["latency_ms"]["p95_ms"])
        self.assertEqual(
            summary["heavy_alone_requests_per_s"],
            heavy_alone["throughput"]["requests_per_s"],
        )
        self.assertEqual(
            summary["mixed_heavy_requests_per_s"],
            mixed_heavy["throughput"]["requests_per_s"],
        )
        self.assertEqual(
            summary["heavy_overlapping_light"], overlap["heavy_overlapping_light"]
        )
        self.assertEqual(
            summary["server_rss_peak_kb"], results["openxref"]["server_rss_peak_kb"]
        )
        self.assertFalse(summary["cancellation_tested"])


class CorpusIdentityTest(unittest.TestCase):
    def git(self, repo: Path, *args: str) -> str:
        proc = subprocess.run(
            ["git", "-C", str(repo), *args],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return proc.stdout.strip()

    def test_clean_pinned_checkout_digest_and_rejections(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "xnu"
            repo.mkdir()
            self.git(repo, "init", "-q")
            self.git(repo, "config", "user.email", "test@example.invalid")
            self.git(repo, "config", "user.name", "OpenXref Test")
            self.git(repo, "config", "commit.gpgsign", "false")
            self.git(repo, "config", "core.autocrlf", "false")
            (repo / "a.c").write_bytes(b"int foo(void) { return 0; }\n")
            (repo / "sub").mkdir()
            (repo / "sub" / "b.txt").write_bytes(b"hello\n")
            self.git(repo, "add", ".")
            self.git(repo, "commit", "-q", "-m", "fixture")
            commit = self.git(repo, "rev-parse", "HEAD")

            original_commit = module.XNU_COMMIT
            original_subject = module.XNU_REVISION_SUBJECT
            try:
                module.XNU_COMMIT = commit
                module.XNU_REVISION_SUBJECT = "fixture"
                manifest = module.verify_corpus(repo)
                self.assertTrue(manifest["clean"])
                self.assertEqual(manifest["commit"], commit)
                self.assertEqual(manifest["tracked_files"], 2)
                self.assertEqual(manifest["total_bytes"], 34)
                expected_digest = hashlib.sha256()
                for path, data in (
                    (b"a.c", b"int foo(void) { return 0; }\n"),
                    (b"sub/b.txt", b"hello\n"),
                ):
                    expected_digest.update(path)
                    expected_digest.update(b"\0")
                    expected_digest.update(hashlib.sha256(data).hexdigest().encode())
                    expected_digest.update(b"\n")
                self.assertEqual(manifest["digest_sha256"], expected_digest.hexdigest())

                # Dirty working tree must fail.
                (repo / "a.c").write_bytes(b"changed\n")
                with self.assertRaises(RuntimeError) as dirty:
                    module.verify_corpus(repo)
                self.assertIn("not clean", str(dirty.exception))

                # Untracked file must fail too.
                (repo / "a.c").write_bytes(b"int foo(void) { return 0; }\n")
                (repo / "untracked.c").write_bytes(b"x\n")
                with self.assertRaises(RuntimeError) as untracked:
                    module.verify_corpus(repo)
                self.assertIn("not clean", str(untracked.exception))

                # Wrong pinned commit must fail even on a clean checkout.
                (repo / "untracked.c").unlink()
                module.XNU_COMMIT = "0" * 40
                with self.assertRaises(RuntimeError) as wrong_head:
                    module.verify_corpus(repo)
                self.assertIn("pinned", str(wrong_head.exception))
            finally:
                module.XNU_COMMIT = original_commit
                module.XNU_REVISION_SUBJECT = original_subject


@unittest.skipUnless(
    ARCHIVE_MANIFEST.is_file() and ARCHIVE_RESULTS.is_file(),
    "archive not generated yet; run tools/bench-xnu-baseline.py first",
)
class ArchiveTest(unittest.TestCase):
    def test_archived_manifest_results_and_recomputed_percentiles(self):
        manifest = json.loads(ARCHIVE_MANIFEST.read_text(encoding="utf-8"))
        results = json.loads(ARCHIVE_RESULTS.read_text(encoding="utf-8"))
        self.assertEqual(manifest["schema_version"], 1)
        self.assertEqual(results["schema_version"], 1)
        self.assertEqual(manifest["kind"], "openxref-xnu-reading-baseline-manifest")
        self.assertEqual(results["kind"], "openxref-xnu-reading-baseline")
        self.assertEqual(results["status"], "success")
        self.assertEqual(results["tool"], module.TOOL)

        corpus = manifest["corpus"]
        self.assertEqual(corpus["repository"], module.XNU_REPOSITORY)
        self.assertEqual(corpus["commit"], module.XNU_COMMIT)
        self.assertTrue(corpus["clean"])
        self.assertEqual(corpus["file_count"], 5698)
        self.assertEqual(corpus["tracked_files"], 5698)
        self.assertEqual(results["corpus"]["file_count"], 5698)
        self.assertEqual(corpus["total_bytes"], 81_118_870)
        self.assertEqual(len(corpus["digest_sha256"]), 64)
        self.assertEqual(results["corpus"]["commit"], module.XNU_COMMIT)
        self.assertEqual(results["corpus"]["digest_sha256"], corpus["digest_sha256"])

        golden = manifest["golden"]
        self.assertEqual([task["id"] for task in golden], [spec["id"] for spec in module.TASK_SPECS])
        self.assertEqual(len(golden), 4)
        self.assertEqual(results["summary"]["task_count"], 4)
        self.assertEqual(results["summary"]["workflow_samples"], 80)
        self.assertEqual(results["summary"]["errors"], 0)
        self.assertEqual(results["summary"]["partial"], 0)
        self.assertEqual(results["summary"]["validation_failures"], 0)
        self.assertTrue(results["summary"]["search_complete_all"])
        self.assertTrue(results["summary"]["refs_complete_all"])
        self.assertEqual(
            results["summary"]["workflow_classification_counts"], {"success": 80}
        )

        openxref = manifest["openxref"]
        self.assertEqual(openxref["build_info"]["dirty"], "false")
        self.assertEqual(openxref["build_info"]["index_format"], "21")
        self.assertEqual(len(openxref["build_info"]["commit"]), 40)
        self.assertEqual(len(openxref["binary_sha256"]), 64)
        self.assertEqual(openxref["index_summary"]["kind"], "openxref-index-summary")
        self.assertEqual(openxref["index_summary"]["noop"], False)
        diagnostics = openxref["index_summary"]["diagnostics"]
        self.assertEqual(diagnostics["counts_consistent"], True)
        self.assertEqual(diagnostics["discovered_files"], 5696)
        self.assertEqual(diagnostics["captured_files"], 5683)
        self.assertEqual(diagnostics["skipped_files_total"], 13)
        self.assertEqual(diagnostics["skip_by_reason"]["nul"], 12)
        self.assertEqual(diagnostics["skip_by_reason"]["encoding"], 1)
        self.assertEqual(diagnostics["skip_by_reason"]["size"], 0)
        self.assertEqual(diagnostics["captured_l0_only_files"], 1336)
        self.assertEqual(
            diagnostics["captured_files"] + diagnostics["skipped_files_total"],
            diagnostics["discovered_files"],
        )
        self.assertEqual(
            openxref["index_summary"]["files"], openxref["stats_summary"]["files"]
        )
        self.assertEqual(openxref["index_manifest"]["format"], 21)
        self.assertEqual(
            results["openxref"]["snapshot_id"],
            openxref["stats_summary"]["snapshot_id"],
        )
        self.assertEqual(
            results["openxref"]["extractor_version"],
            openxref["index_manifest"]["extractor_version"],
        )

        repeats = manifest["measurement"]["repeats_per_task"]
        self.assertEqual(repeats, 20)
        self.assertEqual(manifest["measurement"]["concurrency"], 1)
        self.assertFalse(manifest["measurement"]["os_page_cache_dropped"])
        self.assertGreaterEqual(manifest["measurement"]["warmup_passes"], 1)

        all_workflow = []
        all_steps = {"search_ms": [], "file_ms": [], "point_ms": [], "refs_ms": []}
        self.assertEqual(len(results["tasks"]), 4)
        for task, golden_task in zip(results["tasks"], golden):
            self.assertEqual(task["id"], golden_task["id"])
            samples = task["samples"]
            self.assertEqual(samples["count"], repeats)
            self.assertEqual(len(samples["workflow_ms"]), repeats)
            for key in all_steps:
                self.assertEqual(len(samples["steps_ms"][key]), repeats)
                all_steps[key].extend(samples["steps_ms"][key])
            all_workflow.extend(samples["workflow_ms"])
            self.assertEqual(
                task["summary"]["workflow_ms"],
                module.latency_summary(samples["workflow_ms"]),
            )
            for key, values in samples["steps_ms"].items():
                self.assertEqual(
                    task["summary"]["steps_ms"][key],
                    module.latency_summary(values),
                )
            self.assertEqual(
                task["summary"]["workflow_classification_counts"], {"success": repeats}
            )
            self.assertEqual(task["summary"]["validation_failures"], 0)
            self.assertEqual(
                task["cold_first_pass"].keys(),
                {"steps_ms", "workflow_ms"},
            )
            observed = task["observed"]
            self.assertEqual(
                observed["search"]["matched_hit"],
                module.point_fields(golden_task["search"]["hit"]),
            )
            self.assertEqual(
                observed["point"]["target"]["definition"],
                golden_task["xref"]["target"]["definition"],
            )
            self.assertEqual(
                observed["point"]["target"]["role"], "definition"
            )
            self.assertEqual(observed["point"]["status"], "resolved")
            self.assertEqual(observed["file"]["path"], golden_task["file"]["path"])
            self.assertTrue(observed["refs"]["complete"])
            self.assertTrue(observed["refs"]["evidence_complete"])
            self.assertIsNone(observed["refs"]["partial_reason"])

        self.assertEqual(
            results["summary"]["workflow_ms"], module.latency_summary(all_workflow)
        )
        for key, values in all_steps.items():
            self.assertEqual(
                results["summary"]["steps_ms"][key], module.latency_summary(values)
            )


class MixedWorkloadFixtureTest(unittest.TestCase):
    def test_mixed_accounting_detects_missing_extra_and_worker_errors(self):
        planned = [
            {"request_id": f"light-{index}", "kind": kind}
            for index, kind in enumerate(list(module.XNU_MIXED_LIGHT_STEPS) * 2)
        ]
        records = [
            {
                "request_id": "light-0",
                "kind": "search",
                "outcome": "success",
                "elapsed_ms": 1.0,
                "validation_error": None,
            },
            {
                "request_id": "light-1",
                "kind": "file",
                "outcome": "success",
                "elapsed_ms": 2.0,
                "validation_error": None,
            },
        ]
        accounting = module.mixed_accounting(planned, records, ["worker boom"])
        self.assertEqual(
            accounting["reconciliation"], "request_id_registered_before_dispatch"
        )
        self.assertEqual(accounting["planned_requests"], 8)
        self.assertEqual(accounting["accounted_requests"], 2)
        self.assertEqual(accounting["missing_requests"], 6)
        self.assertEqual(
            accounting["missing_request_ids"],
            ["light-2", "light-3", "light-4", "light-5", "light-6", "light-7"],
        )
        self.assertEqual(
            accounting["missing_by_endpoint"],
            {"file": 1, "refs": 2, "search": 1, "xref": 2},
        )
        problems = module.mixed_accounting_problems(accounting)
        self.assertTrue(any("planned 8" in problem for problem in problems))
        self.assertTrue(any("missing requests" in problem for problem in problems))
        self.assertTrue(any("worker exception" in problem for problem in problems))

        # Legacy kind-only callers remain count-reconciled and still detect an
        # extra endpoint record.
        extra = module.mixed_accounting(
            ["search", "search"],
            [
                {"kind": "search", "outcome": "success", "elapsed_ms": 1.0, "validation_error": None},
                {"kind": "search", "outcome": "success", "elapsed_ms": 1.0, "validation_error": None},
                {"kind": "file", "outcome": "success", "elapsed_ms": 1.0, "validation_error": None},
            ],
            [],
        )
        self.assertEqual(extra["reconciliation"], "kind_counts_legacy")
        self.assertEqual(extra["extra_requests"], 1)
        self.assertEqual(extra["extra_by_endpoint"], {"file": 1, "search": 0})
        self.assertTrue(any("extra requests" in p for p in module.mixed_accounting_problems(extra)))

    def test_mixed_accounting_reconciles_independent_request_ids_for_missing_and_extra(self):
        registered = [
            {"request_id": "req-1", "kind": "search"},
            {"request_id": "req-2", "kind": "file"},
        ]
        first = {
            "request_id": "req-1",
            "kind": "search",
            "outcome": "success",
            "elapsed_ms": 1.0,
            "validation_error": None,
        }

        # Independently registered 2 requests, only one terminal record: the
        # planned count must not shrink to len(records).
        missing = module.mixed_accounting(registered, [first], [])
        self.assertEqual(
            (
                missing["planned_requests"],
                missing["accounted_requests"],
                missing["missing_requests"],
                missing["extra_requests"],
            ),
            (2, 1, 1, 0),
        )
        self.assertEqual(missing["missing_request_ids"], ["req-2"])
        self.assertEqual(missing["missing_by_endpoint"], {"file": 1, "search": 0})
        missing_problems = module.mixed_accounting_problems(missing)
        self.assertTrue(any("missing requests" in p for p in missing_problems))

        # One duplicated terminal record is an extra, not a second accounted
        # request.
        duplicate = module.mixed_accounting(registered[:1], [first, dict(first)], [])
        self.assertEqual(
            (
                duplicate["planned_requests"],
                duplicate["accounted_requests"],
                duplicate["missing_requests"],
                duplicate["extra_requests"],
            ),
            (1, 2, 0, 1),
        )
        self.assertEqual(duplicate["duplicate_request_ids"], ["req-1"])
        self.assertEqual(duplicate["extra_request_ids"], ["req-1"])
        self.assertEqual(duplicate["extra_by_endpoint"], {"search": 1})
        duplicate_problems = module.mixed_accounting_problems(duplicate)
        self.assertTrue(any("extra requests" in p for p in duplicate_problems))
        self.assertTrue(any("duplicate terminal" in p for p in duplicate_problems))

        # Unknown terminal ID with a missing registered ID is both missing and
        # extra even though the raw counts happen to match.
        unknown = {
            "request_id": "req-3",
            "kind": "file",
            "outcome": "success",
            "elapsed_ms": 1.0,
            "validation_error": None,
        }
        swapped = module.mixed_accounting(registered, [first, unknown], [])
        self.assertEqual(
            (
                swapped["planned_requests"],
                swapped["accounted_requests"],
                swapped["missing_requests"],
                swapped["extra_requests"],
            ),
            (2, 2, 1, 1),
        )
        self.assertEqual(swapped["missing_request_ids"], ["req-2"])
        self.assertEqual(swapped["extra_request_ids"], ["req-3"])
        swapped_problems = module.mixed_accounting_problems(swapped)
        self.assertTrue(any("missing requests" in p for p in swapped_problems))
        self.assertTrue(any("extra requests" in p for p in swapped_problems))

    def test_mixed_accounting_rejects_swapped_kinds_for_registered_ids(self):
        registered = [
            {"request_id": "a", "kind": "file"},
            {"request_id": "b", "kind": "spans"},
        ]
        swapped_records = [
            {
                "request_id": "a",
                "kind": "spans",
                "outcome": "success",
                "elapsed_ms": 1.0,
                "validation_error": None,
            },
            {
                "request_id": "b",
                "kind": "file",
                "outcome": "success",
                "elapsed_ms": 2.0,
                "validation_error": None,
            },
        ]
        swapped = module.mixed_accounting(registered, swapped_records, [])
        self.assertEqual(
            (
                swapped["planned_requests"],
                swapped["accounted_requests"],
            ),
            (2, 2),
        )
        self.assertEqual(swapped["missing_requests"], 2)
        self.assertEqual(swapped["extra_requests"], 2)
        self.assertEqual(swapped["kind_mismatch_requests"], 2)
        self.assertEqual(swapped["kind_mismatch_request_ids"], ["a", "b"])
        self.assertEqual(
            swapped["missing_by_endpoint"], {"file": 1, "spans": 1}
        )
        self.assertEqual(
            swapped["extra_by_endpoint"], {"file": 1, "spans": 1}
        )
        problems = module.mixed_accounting_problems(swapped)
        self.assertTrue(any("kind mismatch" in p for p in problems))
        self.assertTrue(any("missing requests" in p for p in problems))
        self.assertTrue(any("extra requests" in p for p in problems))

    def test_mixed_request_ledger_registers_before_terminal_records(self):
        ledger = module.MixedRequestLedger()
        first_id = ledger.register("search")
        second_id = ledger.register("file")
        registered, records, errors = ledger.snapshot()
        self.assertEqual(len(registered), 2)
        self.assertEqual(records, [])
        self.assertEqual(errors, [])
        self.assertTrue(
            all(
                isinstance(entry["registered_s"], float)
                for entry in registered
            )
        )
        self.assertEqual([entry["request_id"] for entry in registered], [first_id, second_id])

        ledger.finish(
            first_id,
            {
                "kind": "search",
                "outcome": "success",
                "elapsed_ms": 1.0,
                "validation_error": None,
                "started_s": 1.0,
                "completed_s": 2.0,
            },
        )
        registered, records, errors = ledger.snapshot()
        accounting = module.mixed_accounting(registered, records, errors)
        self.assertEqual(accounting["planned_requests"], 2)
        self.assertEqual(accounting["accounted_requests"], 1)
        self.assertEqual(accounting["missing_request_ids"], [second_id])

        ledger.finish(
            first_id,
            {
                "kind": "search",
                "outcome": "success",
                "elapsed_ms": 1.0,
                "validation_error": None,
                "started_s": 1.0,
                "completed_s": 2.0,
            },
        )
        registered, records, errors = ledger.snapshot()
        duplicate = module.mixed_accounting(registered, records, errors)
        self.assertEqual(duplicate["duplicate_request_ids"], [first_id])
        self.assertEqual(duplicate["missing_request_ids"], [second_id])

    def test_mixed_overlap_uses_real_light_request_gaps_and_true_overlap(self):
        light = [
            {"request_id": "light-1", "kind": "search", "started_s": 0.0, "completed_s": 1.0},
            {"request_id": "light-2", "kind": "file", "started_s": 3.0, "completed_s": 4.0},
        ]
        gap_heavy = [{"request_id": "heavy-1", "started_s": 1.4, "completed_s": 2.6}]
        gap = module.mixed_overlap_evidence(0.0, 0.0, 4.0, light, gap_heavy)
        self.assertEqual(gap["light_requests_total"], 2)
        self.assertEqual(gap["heavy_records_total"], 1)
        self.assertEqual(gap["heavy_completed_during_light"], 1)
        # The coarse light phase window overlaps the heavy request, but no
        # individual light HTTP request has an interval intersection.
        self.assertEqual(gap["phase_heavy_overlapping_light"], 1)
        self.assertTrue(gap["phase_overlap_observed"])
        self.assertEqual(gap["heavy_overlapping_light"], 0)
        self.assertEqual(gap["light_overlapping_heavy"], 0)
        self.assertEqual(gap["overlapping_request_pairs"], 0)
        self.assertFalse(gap["overlap_observed"])
        self.assertFalse(gap["server_execution_simultaneity_measured"])
        self.assertIn("strict inequality", gap["overlap_rule"])
        self.assertIn("coarse phase window", gap["phase_overlap_rule"])
        self.assertIn("server-side execution", gap["server_execution_simultaneity_note"])

        heavy = [
            {"request_id": "heavy-1", "started_s": 0.5, "completed_s": 1.5},  # overlaps light-1
            {"request_id": "heavy-2", "started_s": 1.0, "completed_s": 1.5},  # touches light-1 end
            {"request_id": "heavy-3", "started_s": 2.5, "completed_s": 2.9},  # inside gap
            {"request_id": "heavy-4", "started_s": 3.5, "completed_s": 4.5},  # overlaps light-2
            {"request_id": "heavy-5", "started_s": 4.0, "completed_s": 5.0},  # touches light-2 end
        ]
        evidence = module.mixed_overlap_evidence(0.0, 0.0, 4.0, light, heavy)
        self.assertEqual(evidence["light_overlapping_heavy"], 2)
        self.assertEqual(evidence["heavy_overlapping_light"], 2)
        self.assertEqual(evidence["overlapping_request_pairs"], 2)
        self.assertTrue(evidence["overlap_observed"])
        self.assertEqual(evidence["heavy_completed_before_light"], 0)
        self.assertEqual(evidence["heavy_completed_during_light"], 3)
        self.assertEqual(evidence["heavy_completed_after_light"], 2)
        self.assertEqual(evidence["phase_heavy_overlapping_light"], 4)
        self.assertTrue(evidence["phase_overlap_observed"])
        self.assertEqual(
            evidence["heavy_records_total"],
            evidence["heavy_completed_before_light"]
            + evidence["heavy_completed_during_light"]
            + evidence["heavy_completed_after_light"],
        )

        # Completely outside the coarse phase window and outside detail
        # requests: neither phase nor request overlap is observed.
        no_overlap = module.mixed_overlap_evidence(
            0.0,
            10.0,
            20.0,
            [{"started_s": 10.0, "completed_s": 15.0}],
            [
                {"started_s": 0.0, "completed_s": 5.0},
                {"started_s": 30.0, "completed_s": 35.0},
            ],
        )
        self.assertEqual(no_overlap["light_overlapping_heavy"], 0)
        self.assertEqual(no_overlap["heavy_overlapping_light"], 0)
        self.assertFalse(no_overlap["overlap_observed"])
        self.assertFalse(no_overlap["phase_overlap_observed"])
        self.assertEqual(no_overlap["heavy_completed_before_light"], 1)
        self.assertEqual(no_overlap["heavy_completed_after_light"], 1)
        self.assertEqual(no_overlap["heavy_completed_during_light"], 0)

    def test_mixed_phase_registers_dynamic_heavy_before_dispatch_and_detects_lost_terminal(self):
        heavy_started = threading.Event()
        dropped = {"done": False}
        original_finish = module.MixedRequestLedger.finish

        def drop_first_finish(ledger, request_id, record):
            if not dropped["done"]:
                dropped["done"] = True
                return
            original_finish(ledger, request_id, record)

        def fake_heavy(server, snapshot_id, query, limit):
            heavy_started.set()
            time.sleep(0.003)
            now = time.perf_counter()
            return {
                "kind": "search",
                "endpoint": "/api/v1/search",
                "params": {"q": query, "limit": limit, "snapshot_id": snapshot_id},
                "outcome": "success",
                "status": 200,
                "elapsed_ms": 1.0,
                "started_s": now,
                "completed_s": now + 0.001,
                "body_bytes": 1,
                "error": None,
                "validation_error": None,
                "hits_count": 1,
                "complete": True,
                "truncated": False,
                "response_snapshot_id": snapshot_id,
            }

        def fake_light(server, snapshot_id, task, symbol_id, chains):
            self.assertTrue(heavy_started.wait(2.0))
            time.sleep(0.02)
            now = time.perf_counter()
            return {
                "request_intervals": [
                    {
                        "request_id": "light-1",
                        "kind": "search",
                        "started_s": now,
                        "completed_s": now + 0.001,
                    }
                ]
            }

        dummy_server = type("DummyServer", (), {"proc": None})()
        with mock.patch.object(
            module.MixedRequestLedger, "finish", new=drop_first_finish
        ), mock.patch.object(
            module, "mixed_heavy_request", side_effect=fake_heavy
        ), mock.patch.object(
            module, "run_mixed_light_chains", side_effect=fake_light
        ):
            result = module.run_mixed_phase(
                dummy_server, SNAPSHOT, sample_task(), 7, 1, 1, "panic", 50
            )
        accounting = result["heavy"]["accounting"]
        self.assertTrue(dropped["done"])
        self.assertEqual(
            accounting["reconciliation"], "request_id_registered_before_dispatch"
        )
        self.assertGreaterEqual(accounting["planned_requests"], 1)
        self.assertEqual(accounting["missing_requests"], 1)
        self.assertEqual(len(accounting["missing_request_ids"]), 1)
        self.assertEqual(accounting["extra_requests"], 0)
        self.assertEqual(
            accounting["accounted_requests"], accounting["planned_requests"] - 1
        )
        self.assertTrue(
            any(
                "missing requests" in problem
                for problem in module.mixed_accounting_problems(accounting)
            )
        )
        self.assertEqual(result["worker_errors"], [])

    def test_mixed_classification_summary_and_validation_errors(self):
        self.assertEqual(
            module.classify_mixed_kind(
                "search",
                {"status": 503, "payload": {"code": "busy"}, "error": None},
            ),
            "busy",
        )
        self.assertEqual(
            module.classify_mixed_kind(
                "search",
                {
                    "status": 200,
                    "payload": {"complete": False, "truncated": True},
                    "error": None,
                },
            ),
            "partial",
        )
        self.assertEqual(
            module.classify_mixed_kind(
                "search", {"status": 200, "payload": None, "error": "bad json"}
            ),
            "error",
        )
        registered = [
            {"request_id": f"req-{index}", "kind": "search"} for index in range(4)
        ]
        records = [
            {
                "request_id": "req-0",
                "kind": "search",
                "outcome": "success",
                "elapsed_ms": 10.0,
                "validation_error": None,
                "started_s": 1.0,
                "completed_s": 1.01,
            },
            {
                "request_id": "req-1",
                "kind": "search",
                "outcome": "partial",
                "elapsed_ms": 20.0,
                "validation_error": None,
                "started_s": 1.02,
                "completed_s": 1.04,
            },
            {
                "request_id": "req-2",
                "kind": "search",
                "outcome": "busy",
                "elapsed_ms": 30.0,
                "validation_error": None,
                "started_s": 1.05,
                "completed_s": 1.08,
            },
            {
                "request_id": "req-3",
                "kind": "search",
                "outcome": "error",
                "elapsed_ms": 40.0,
                "error": "boom",
                "validation_error": "golden mismatch",
                "started_s": 1.09,
                "completed_s": 1.13,
            },
        ]
        summary = module.summarize_mixed_records(records, registered, [])
        self.assertEqual(summary["requests"], 4)
        self.assertEqual(
            summary["counts"],
            {"success": 1, "busy": 1, "partial": 1, "error": 1},
        )
        self.assertEqual(summary["latency_ms"]["p50_ms"], 20.0)
        self.assertEqual(summary["latency_ms"]["p95_ms"], 40.0)
        self.assertEqual(summary["validation_failures"], 1)
        self.assertEqual(summary["error_samples"], ["boom"])
        self.assertEqual(len(summary["request_intervals"]), 4)
        self.assertEqual(module.mixed_accounting_problems(summary["accounting"]), [])

        # A fixture light request with a mismatched response records a
        # validation failure while still accounting for the request.
        task = sample_task()
        step = {
            "kind": "search",
            "endpoint": "/api/v1/search",
            "params": {"q": "foo", "limit": 100, "snapshot_id": SNAPSHOT},
        }
        wrong = dict(search_payload())
        wrong["snapshot_id"] = "other"
        with mock.patch.object(
            module,
            "mixed_http_json",
            return_value={
                "endpoint": "/api/v1/search",
                "params": step["params"],
                "status": 200,
                "started_s": 1.0,
                "completed_s": 1.01,
                "elapsed_ms": 10.0,
                "body_bytes": 10,
                "payload": wrong,
                "error": None,
            },
        ):
            record = module.mixed_light_request(
                None, SNAPSHOT, task, 7, step, 0, 0
            )
        self.assertIsNotNone(record["validation_error"])
        self.assertIn("snapshot_id", record["validation_error"])

    def test_mixed_light_specs_use_golden_task_and_pin(self):
        task = sample_task()
        specs = module.mixed_light_request_specs(task, SNAPSHOT, 7)
        self.assertEqual([spec["kind"] for spec in specs], list(module.XNU_MIXED_LIGHT_STEPS))
        for spec in specs:
            self.assertEqual(spec["params"]["snapshot_id"], SNAPSHOT)
        self.assertEqual(specs[0]["params"]["q"], "foo")
        self.assertEqual(specs[1]["params"]["path"], "a.c")
        self.assertEqual(specs[2]["params"]["line"], 9)
        self.assertEqual(specs[2]["params"]["character"], 4)
        self.assertEqual(specs[3]["params"]["symbol_id"], 7)

    def test_process_rss_sampler_handles_available_and_unavailable(self):
        with mock.patch.object(module, "read_process_rss_kb", side_effect=[100, 120]):
            sampler = module.ProcessRssSampler(123, interval_s=10.0)
            sampler._sample()
            sampler._sample()
        summary = sampler.summary()
        self.assertTrue(summary["available"])
        self.assertEqual(summary["samples"], 2)
        self.assertEqual(summary["min_kb"], 100)
        self.assertEqual(summary["max_kb"], 120)
        self.assertEqual(summary["first_kb"], 100)
        self.assertEqual(summary["last_kb"], 120)
        with mock.patch.object(module, "read_process_rss_kb", return_value=None):
            sampler = module.ProcessRssSampler(123)
            sampler._sample()
        self.assertFalse(sampler.summary()["available"])
        self.assertEqual(sampler.summary()["samples"], 0)


if __name__ == "__main__":
    unittest.main(verbosity=2)
