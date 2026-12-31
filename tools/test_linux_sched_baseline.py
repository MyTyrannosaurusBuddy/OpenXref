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
        "end_line0": 9,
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
            "start_line": 1,
            "end_line": 1,
            "start_character": 0,
            "end_character": 3,
            "start_byte": 10,
            "end_byte": 13,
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
        "end_line": 9,
        "end_character": 7,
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


def point(path="kernel/sched/fair.c", start_line=9, start_character=4, end_character=7, start_byte=100, end_byte=103):
    return {
        "path": path,
        "start_line": start_line,
        "end_line": start_line,
        "start_character": start_character,
        "end_character": end_character,
        "start_byte": start_byte,
        "end_byte": end_byte,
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
            xref_payload(targets=[target(definition=point())]),
        )
        self.assertEqual(payload["verdict"], "hit")
        missing = module.apply_span_and_xref(
            golden, span_payload([]), xref_payload(targets=[target()])
        )
        self.assertEqual(missing["verdict"], "miss")
        self.assertIsNone(missing["span"])

    def test_reference_hit_incomplete_and_ambiguous(self):
        golden = item()
        definition = point(path="kernel/sched/fair.c", start_line=1, start_character=0, end_character=3, start_byte=10, end_byte=13)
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
                    target(symbol_id=3, rank=0, definition=point(path="other.c", start_line=0, start_character=0, end_character=1, start_byte=0, end_byte=1)),
                    target(symbol_id=7, rank=1, definition=definition),
                ],
            ),
        )
        self.assertEqual(ambiguous["verdict"], "ambiguous")
        self.assertEqual(ambiguous["expected_present_ranks"], [1])

    def test_span_and_definition_points_require_complete_half_open_range(self):
        # Real fair.c:4824 coordinates from the Linux v6.12 slice.
        golden_def = item(
            id="fair.update_load_avg.def",
            path="kernel/sched/fair.c",
            line=4824,
            line0=4823,
            end_line0=4823,
            symbol="update_load_avg",
            start_byte=133789,
            end_byte=133804,
            start_character=19,
            end_character=34,
            expected_role="definition",
            expected_target={"kind": "self"},
        )
        base_span = span(
            name="update_load_avg",
            role="definition",
            start_line=4823,
            start_character=19,
            end_line=4823,
            end_character=34,
        )
        def_point = point(
            path="kernel/sched/fair.c",
            start_line=4823,
            start_character=19,
            end_character=34,
            start_byte=133789,
            end_byte=133804,
        )
        good = module.apply_span_and_xref(
            golden_def,
            span_payload([base_span]),
            xref_payload(
                primary=7,
                targets=[target(name="update_load_avg", definition=def_point)],
            ),
        )
        self.assertEqual(good["verdict"], "hit")

        # Start unchanged, end_character +1: must not be accepted as a hit.
        wrong_end_span = dict(base_span, end_character=35)
        wrong_end = module.apply_span_and_xref(
            golden_def,
            span_payload([wrong_end_span]),
            xref_payload(
                primary=7,
                targets=[target(name="update_load_avg", definition=def_point)],
            ),
        )
        self.assertNotEqual(wrong_end["verdict"], "hit")
        self.assertEqual(wrong_end["verdict"], "span_range_mismatch")
        self.assertEqual(wrong_end["span_start_match_count"], 1)
        self.assertEqual(wrong_end["span_match_count"], 0)

        # Same path/line/name but definition start shifted one character.
        golden_call = item(
            id="migration.detach_task.call_in_detach_one_task",
            path="kernel/sched/fair.c",
            line=9481,
            line0=9480,
            end_line0=9480,
            symbol="detach_task",
            start_byte=261912,
            end_byte=261923,
            start_character=2,
            end_character=13,
            expected_role="direct_call",
            expected_target={
                "kind": "definition",
                "path": "kernel/sched/fair.c",
                "line": 9456,
                "symbol": "detach_task",
                "start_line": 9455,
                "end_line": 9455,
                "start_character": 12,
                "end_character": 23,
                "start_byte": 261278,
                "end_byte": 261289,
            },
        )
        call_span = span(
            name="detach_task",
            start_line=9480,
            start_character=2,
            end_line=9480,
            end_character=13,
        )
        shifted = dict(def_point)
        shifted.update(
            path="kernel/sched/fair.c",
            start_line=9455,
            end_line=9455,
            start_character=13,
            end_character=24,
            start_byte=261279,
            end_byte=261290,
        )
        shifted_target = target(name="detach_task", definition=shifted)
        self.assertFalse(
            module.expected_target_match(shifted_target, golden_call["expected_target"])
        )
        shifted_result = module.apply_span_and_xref(
            golden_call,
            span_payload([call_span]),
            xref_payload(primary=7, targets=[shifted_target]),
        )
        self.assertNotEqual(shifted_result["verdict"], "hit")
        self.assertEqual(shifted_result["verdict"], "resolved_other_target")

        # Full target point is accepted.
        good_target = dict(shifted)
        good_target.update(start_character=12, end_character=23, start_byte=261278, end_byte=261289)
        good_call = module.apply_span_and_xref(
            golden_call,
            span_payload([call_span]),
            xref_payload(primary=7, targets=[target(name="detach_task", definition=good_target)]),
        )
        self.assertEqual(good_call["verdict"], "hit")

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
