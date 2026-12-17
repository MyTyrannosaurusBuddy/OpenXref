#!/usr/bin/env python3
"""Regression tests for tools/bench-xnu-baseline.py and its archived result."""

from __future__ import annotations

import copy
import hashlib
import importlib.util
import json
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOOL_PATH = Path(__file__).with_name("bench-xnu-baseline.py")
spec = importlib.util.spec_from_file_location("bench_xnu_baseline", TOOL_PATH)
module = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(module)

ARCHIVE_MANIFEST = ROOT / "docs" / "data" / "xnu-reading.manifest.json"
ARCHIVE_RESULTS = ROOT / "docs" / "data" / "xnu-reading.results.json"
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


if __name__ == "__main__":
    unittest.main(verbosity=2)
