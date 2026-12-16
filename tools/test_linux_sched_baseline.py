#!/usr/bin/env python3
"""Regression tests for tools/bench-linux-sched.py and its archived result."""

from __future__ import annotations

import importlib.util
import json
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOOL_PATH = Path(__file__).with_name("bench-linux-sched.py")
spec = importlib.util.spec_from_file_location("bench_linux_sched", TOOL_PATH)
module = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(module)

ARCHIVE_MANIFEST = ROOT / "docs" / "data" / "linux-v6.12-sched.manifest.json"
ARCHIVE_RESULTS = ROOT / "docs" / "data" / "linux-v6.12-sched.results.json"


def item(**overrides):
    base = {
        "id": "test.item",
        "group": "test",
        "path": "kernel/sched/fair.c",
        "line": 10,
        "line0": 9,
        "symbol": "foo",
        "start_byte": 100,
        "end_byte": 103,
        "start_character": 4,
        "end_character": 7,
        "expected_role": "direct_call",
        "expected_target": {
            "kind": "definition",
            "path": "kernel/sched/fair.c",
            "line": 2,
            "symbol": "foo",
        },
        "enclosing": "caller",
        "branch": "unconditional",
    }
    base.update(overrides)
    return base


def span(**overrides):
    base = {
        "name": "foo",
        "kind": "function",
        "role": "reference",
        "status": "resolved",
        "symbol_id": 7,
        "start_line": 9,
        "start_character": 4,
        "payload": {},
    }
    base.update(overrides)
    return base


def span_payload(spans):
    return {
        "spans": spans,
        "complete": True,
        "truncated": False,
        "partial_reason": None,
        "includes_truncated": False,
        "spans_truncated": False,
        "work": {},
    }


def target(symbol_id=7, name="foo", kind="function", role="definition", rank=0, definition=None):
    return {
        "symbol_id": symbol_id,
        "name": name,
        "kind": kind,
        "role": role,
        "rank": rank,
        "origins": ["l1"],
        "definition": definition,
    }


def xref_payload(status="resolved", primary=7, targets=None, candidate_count=1):
    return {
        "status": status,
        "primary_symbol_id": primary,
        "candidate_count": candidate_count,
        "candidate_count_raw": candidate_count,
        "candidates_truncated": False,
        "via_reference": True,
        "targets": targets or [],
    }


class ConstantsTest(unittest.TestCase):
    def test_pinned_corpus_manifest(self):
        self.assertEqual(module.LINUX_TAG, "v6.12")
        self.assertEqual(len(module.LINUX_COMMIT), 40)
        self.assertEqual(len(module.CORPUS_FILES), 7)
        paths = [entry["path"] for entry in module.CORPUS_FILES]
        self.assertEqual(len(paths), len(set(paths)))
        self.assertTrue(all(path.startswith("kernel/sched/") for path in paths))
        self.assertEqual(sum(entry["bytes"] for entry in module.CORPUS_FILES), 801013)
        for entry in module.CORPUS_FILES:
            self.assertEqual(len(entry["sha256"]), 64)
            self.assertEqual(len(entry["git_blob_sha1"]), 40)

    def test_golden_manifest_shape(self):
        ids = [item["id"] for item in module.GOLDEN]
        self.assertEqual(len(ids), 23)
        self.assertEqual(len(ids), len(set(ids)))
        groups = {}
        for entry in module.GOLDEN:
            groups[entry["group"]] = groups.get(entry["group"], 0) + 1
            self.assertIn(
                entry["expected_role"],
                {"definition", "declaration", "direct_call", "function_pointer_assignment"},
            )
            self.assertTrue(entry["branch"])
            self.assertTrue(entry["enclosing"])
        self.assertEqual(
            groups,
            {
                "update_load_avg_to___update_load_avg_se": 6,
                "migration_attach_detach": 14,
                "schedutil_update_util": 3,
            },
        )
        definitions = {
            (entry["path"], entry["line"], entry["symbol"])
            for entry in module.GOLDEN
            if entry["expected_role"] == "definition"
        }
        definitions.add(("kernel/sched/pelt.h", 5, "__update_load_avg_se"))
        for entry in module.GOLDEN:
            expected = entry["expected_target"]
            if expected["kind"] == "definition":
                key = (expected["path"], expected["line"], expected["symbol"])
                self.assertIn(key, definitions, entry["id"])
        required_ids = {
            "pelt.update_load_avg.def.smp",
            "pelt.__update_load_avg_se.call_in_update_load_avg",
            "pelt.__update_load_avg_se.def",
            "migration.detach_task.call_in_detach_one_task",
            "migration.detach_task.call_in_detach_tasks",
            "migration.attach_task.call_in_attach_one_task",
            "migration.attach_task.call_in_attach_tasks",
            "schedutil.sugov_update_single_freq.def",
            "schedutil.sugov_update_single_freq.direct_call",
            "schedutil.sugov_update_single_freq.function_pointer_assignment",
        }
        self.assertTrue(required_ids.issubset(set(ids)))

    def test_verify_corpus_rejects_missing_or_mismatched_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaises(RuntimeError) as missing:
                module.verify_corpus(Path(tmp), fetch=False)
            self.assertIn("--fetch", str(missing.exception))
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "kernel/sched/core.c"
            path.parent.mkdir(parents=True)
            path.write_bytes(b"not the pinned file")
            with self.assertRaises(RuntimeError) as mismatch:
                module.verify_corpus(Path(tmp), fetch=False)
            self.assertIn("does not match pinned Linux v6.12", str(mismatch.exception))


class ClassificationTest(unittest.TestCase):
    def test_self_definition_hit_and_miss(self):
        golden = item(
            expected_role="definition",
            expected_target={"kind": "self"},
        )
        payload = module.apply_span_and_xref(
            golden,
            span_payload([span(role="definition")]),
            xref_payload(targets=[target(definition={"path": "kernel/sched/fair.c", "start_line": 9})]),
        )
        self.assertEqual(payload["verdict"], "hit")
        missing = module.apply_span_and_xref(
            golden, span_payload([]), xref_payload(targets=[target()])
        )
        self.assertEqual(missing["verdict"], "miss")
        self.assertIsNone(missing["span"])

    def test_reference_hit_incomplete_and_ambiguous(self):
        golden = item()
        definition = {
            "path": "kernel/sched/fair.c",
            "start_line": 1,
            "start_character": 0,
        }
        hit = module.apply_span_and_xref(
            golden,
            span_payload([span()]),
            xref_payload(targets=[target(definition=definition)]),
        )
        self.assertEqual(hit["verdict"], "hit")

        incomplete = module.apply_span_and_xref(
            golden,
            span_payload([span(symbol_id=9)]),
            xref_payload(
                primary=9,
                targets=[
                    target(
                        symbol_id=9,
                        role="declaration",
                        definition=None,
                    )
                ],
            ),
        )
        self.assertEqual(incomplete["verdict"], "incomplete_declaration_only")

        ambiguous = module.apply_span_and_xref(
            golden,
            span_payload([span(status="ambiguous", symbol_id=None)]),
            xref_payload(
                status="ambiguous",
                primary=None,
                candidate_count=2,
                targets=[
                    target(symbol_id=3, rank=0, definition={"path": "other.c", "start_line": 0}),
                    target(symbol_id=7, rank=1, definition=definition),
                ],
            ),
        )
        self.assertEqual(ambiguous["verdict"], "ambiguous")
        self.assertEqual(ambiguous["expected_present_ranks"], [1])

    def test_role_contract_uses_refs_kind(self):
        direct = item(expected_role="direct_call")
        direct_measurement = {
            "id": direct["id"],
            "span": {"role": "reference", "kind": "function"},
            "xref": {"targets": [{"symbol_id": 1627}]},
        }
        refs = {
            "1627": {
                "references": [
                    {
                        "path": direct["path"],
                        "start_line": direct["line0"],
                        "start_character": direct["start_character"],
                        "kind": "call",
                        "status": "resolved",
                        "relation": "primary",
                        "target_rank": 0,
                    }
                ]
            }
        }
        self.assertEqual(
            module.reference_role_contract(direct, direct_measurement, refs)["verdict"],
            "call_labeled",
        )

        assignment = item(
            id="assignment",
            expected_role="function_pointer_assignment",
        )
        refs_reference = {
            "1627": {
                "references": [
                    {
                        "path": assignment["path"],
                        "start_line": assignment["line0"],
                        "start_character": assignment["start_character"],
                        "kind": "reference",
                        "status": "resolved",
                        "relation": "primary",
                        "target_rank": 0,
                    }
                ]
            }
        }
        contract = module.reference_role_contract(
            assignment, direct_measurement, refs_reference
        )
        self.assertEqual(contract["verdict"], "reference_labeled_not_call")

        refs_call = {
            "1627": {
                "references": [
                    {
                        "path": assignment["path"],
                        "start_line": assignment["line0"],
                        "start_character": assignment["start_character"],
                        "kind": "call",
                        "status": "resolved",
                        "relation": "primary",
                        "target_rank": 0,
                    }
                ]
            }
        }
        contract = module.reference_role_contract(
            assignment, direct_measurement, refs_call
        )
        self.assertEqual(contract["verdict"], "indistinguishable_from_call")


class ArchiveTest(unittest.TestCase):
    @unittest.skipUnless(
        ARCHIVE_MANIFEST.is_file() and ARCHIVE_RESULTS.is_file(),
        "archive not generated yet; run tools/bench-linux-sched.py first",
    )
    def test_archived_manifest_and_results_match_tool(self):
        self.assertTrue(ARCHIVE_MANIFEST.is_file(), "run the baseline and archive docs/data")
        self.assertTrue(ARCHIVE_RESULTS.is_file(), "run the baseline and archive docs/data")
        manifest = json.loads(ARCHIVE_MANIFEST.read_text(encoding="utf-8"))
        results = json.loads(ARCHIVE_RESULTS.read_text(encoding="utf-8"))
        self.assertEqual(manifest["schema_version"], 1)
        self.assertEqual(results["schema_version"], 1)
        self.assertEqual(results["status"], "success")
        self.assertEqual(manifest["corpus"]["tag"], "v6.12")
        self.assertEqual(manifest["corpus"]["commit"], module.LINUX_COMMIT)
        self.assertEqual(
            [
                (entry["path"], entry["bytes"], entry["sha256"], entry["git_blob_sha1"])
                for entry in manifest["corpus"]["files"]
            ],
            [
                (
                    entry["path"],
                    entry["bytes"],
                    entry["sha256"],
                    entry["git_blob_sha1"],
                )
                for entry in module.CORPUS_FILES
            ],
        )
        self.assertEqual(
            [(g["id"], g["line"], g["symbol"], g["expected_role"]) for g in manifest["golden"]],
            [(g["id"], g["line"], g["symbol"], g["expected_role"]) for g in module.GOLDEN],
        )
        self.assertEqual(manifest["openxref"]["build_info"]["dirty"], "false")
        self.assertEqual(manifest["openxref"]["build_info"]["index_format"], "21")
        self.assertEqual(len(manifest["golden"]), 23)
        self.assertEqual(results["summary"]["golden_points"], 23)
        self.assertEqual(
            results["summary"]["verdict_counts"],
            {"ambiguous": 1, "hit": 21, "incomplete_declaration_only": 1},
        )
        self.assertEqual(
            results["summary"]["span_status_counts"], {"ambiguous": 1, "resolved": 22}
        )
        self.assertTrue(results["summary"]["span_window_complete_all"])
        self.assertFalse(results["summary"]["span_window_truncated_any"])
        self.assertFalse(results["summary"]["span_incomplete_any"])
        self.assertTrue(results["summary"]["refs_complete_all"])
        self.assertTrue(
            results["summary"]["call_vs_function_pointer_assignment_distinguishable"]
        )
        self.assertEqual(len(results["measurements"]), 23)
        for measurement, golden in zip(results["measurements"], manifest["golden"]):
            self.assertEqual(measurement["id"], golden["id"])
            self.assertEqual(measurement["start_byte"], golden["start_byte"])
            self.assertEqual(measurement["end_byte"], golden["end_byte"])
            self.assertEqual(measurement["start_character"], golden["start_character"])
            self.assertEqual(measurement["end_character"], golden["end_character"])
            self.assertTrue(measurement["spans_window"]["complete"])
        stats = results["openxref"]["stats"]
        self.assertEqual(stats["files"], 7)
        self.assertEqual(stats["coverage"]["uncovered_snapshot_files"], 7)
        self.assertEqual(stats["coverage"]["by_origin"], [])
        gap_ids = {gap["id"] for gap in results["gaps"]}
        self.assertIn("declaration_definition_not_linked", gap_ids)
        self.assertIn("conditional_duplicate_definitions", gap_ids)
        self.assertNotIn("call_vs_function_pointer_assignment_indistinguishable", gap_ids)
        self.assertEqual(results["refs_by_symbol"]["3727"]["ref_count"], 0)
        self.assertEqual(results["refs_by_symbol"]["3759"]["ref_count"], 1)
        self.assertEqual(results["refs_by_symbol"]["3759"]["kind_counts"], {"call": 1})
        self.assertEqual(results["refs_by_symbol"]["1627"]["kind_counts"], {"call": 1, "reference": 1})
        for symbol_id in ("2498", "2564"):
            refs = results["refs_by_symbol"][symbol_id]
            self.assertEqual(refs["ref_count"], 16)
            self.assertEqual(refs["status_counts"], {"ambiguous": 16})
        roles = {
            m["id"]: m["role_contract"]["verdict"] for m in results["measurements"]
        }
        self.assertEqual(
            roles["schedutil.sugov_update_single_freq.direct_call"], "call_labeled"
        )
        self.assertEqual(
            roles["schedutil.sugov_update_single_freq.function_pointer_assignment"],
            "reference_labeled_not_call",
        )


if __name__ == "__main__":
    unittest.main(verbosity=2)
