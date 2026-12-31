#!/usr/bin/env python3
"""Regression tests for tools/bench-incremental-semantics.py (#32)."""

import hashlib
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCRIPT = HERE / "bench-incremental-semantics.py"
GOLDEN = HERE.parent / "docs" / "data" / "incremental-mutations.golden.json"

spec = importlib.util.spec_from_file_location("bench_incremental_semantics", SCRIPT)
assert spec is not None and spec.loader is not None
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


class FixtureGoldenTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.golden = json.loads(GOLDEN.read_text(encoding="utf-8"))

    def test_golden_shape_and_recorded_versions(self):
        module.check_golden_shape(self.golden)
        self.assertEqual(
            self.golden["expected_versions"],
            {"index_format": 22, "extractor_version": 43},
        )
        bump = self.golden["extractor_bump"]
        self.assertEqual(bump["from"]["extractor_version"], 42)
        self.assertEqual(bump["to"]["extractor_version"], 43)
        self.assertEqual(bump["symbols"]["old_total"], 405202)
        self.assertEqual(bump["symbols"]["new_total"], 399018)
        self.assertEqual(bump["symbols"]["delta_total"], -6184)
        self.assertEqual(bump["symbols"]["delta_by_kind"]["variable"], -6184)
        self.assertEqual(bump["refs"]["old_total"], 2201798)
        self.assertEqual(bump["refs"]["new_total"], 2215111)
        self.assertEqual(bump["refs"]["delta_total"], 13313)
        self.assertIn("unnamed C/C++ parameter type", bump["reason"])
        self.assertEqual(
            bump["verification_generation"]["symbols"], bump["symbols"]["new_total"]
        )
        self.assertEqual(
            bump["verification_generation"]["refs"], bump["refs"]["new_total"]
        )

    def test_extractor_bump_delta_validation_rejects_inconsistent_records(self):
        base = self.golden["extractor_bump"]

        def mutated(change):
            copy = json.loads(json.dumps(base))
            change(copy)
            return copy

        valid = mutated(lambda _: None)
        module.validate_extractor_bump(valid)

        cases = [
            mutated(lambda b: b["symbols"]["delta_by_kind"].__setitem__("variable", -1)),
            mutated(lambda b: b["refs"]["delta_by_status"].__setitem__("resolved", 0)),
            mutated(lambda b: b["refs"]["new_by_kind_status"]["type"].__setitem__("ambiguous", 1)),
            mutated(lambda b: b.__setitem__("reason", "too short")),
            mutated(lambda b: b["verification_generation"].__setitem__("refs", 1)),
            mutated(lambda b: b["corpus"].__setitem__("source_commit", "short")),
        ]
        for case in cases:
            with self.assertRaises(ValueError):
                module.validate_extractor_bump(case)
        missing = mutated(lambda b: b.pop("refs"))
        with self.assertRaises(ValueError):
            module.validate_extractor_bump(missing)

    def test_fixture_is_seed_deterministic_and_mutations_match_golden(self):
        generator = self.golden["generator"]
        seed = generator["seed"]
        initial = module.initial_fixture(seed)
        self.assertEqual(initial, module.initial_fixture(seed))
        self.assertEqual(sorted(initial), self.golden["expected_files"]["initial"])
        self.assertNotEqual(
            module.mod_content(0, seed), module.mod_content(0, seed + 1)
        )
        self.assertEqual(module.mutation_operations(), generator["mutations"])

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            one = root / "one"
            two = root / "two"
            first = module.write_initial_corpus(one, seed)
            second = module.write_initial_corpus(two, seed)
            self.assertEqual(first, second)
            self.assertEqual(first["paths"], self.golden["expected_files"]["initial"])
            self.assertEqual(first["files"], generator["initial_file_count"])
            self.assertEqual(first["files"], 15)

            mutations = module.apply_mutations(one)
            self.assertEqual(
                mutations["deleted_files"], self.golden["expected_files"]["deleted"]
            )
            self.assertEqual(
                mutations["added_files"], self.golden["expected_files"]["added"]
            )
            self.assertEqual(
                [
                    {"old": item["old_path"], "new": item["new_path"]}
                    for item in mutations["renamed_files"]
                ],
                self.golden["expected_files"]["renamed"],
            )
            self.assertEqual(mutations["operations"], generator["mutations"])
            self.assertEqual(
                mutations["corpus"]["paths"], self.golden["expected_files"]["final"]
            )
            self.assertEqual(
                mutations["corpus"]["files"], generator["final_file_count"]
            )
            for path in self.golden["expected_files"]["removed"]:
                self.assertFalse((one / path).exists(), path)
            for path in self.golden["expected_files"]["added"]:
                self.assertTrue((one / path).is_file(), path)
            for rename in self.golden["expected_files"]["renamed"]:
                self.assertFalse((one / rename["old"]).exists(), rename)
                self.assertTrue((one / rename["new"]).is_file(), rename)
            self.assertEqual(module.corpus_digest(one), mutations["corpus"])
            self.assertEqual(module.corpus_digest(two), first)
            self.assertEqual(module.write_initial_corpus(root / "again", seed), first)

    def test_search_and_point_check_helpers_detect_mismatches(self):
        summary = {
            "hit_count": 2,
            "paths": ["src/a.c"],
            "complete": True,
            "truncated": False,
        }
        spec = {
            "expected_paths": ["src/a.c"],
            "expected_hit_count": 2,
            "expected_complete": True,
        }
        self.assertEqual(module.check_search_summary(summary, spec), [])
        errors = module.check_search_summary(
            {"hit_count": 1, "paths": ["src/old.c"], "complete": False, "truncated": False},
            {
                "expected_paths": ["src/new.c"],
                "expected_hit_count": 2,
                "expected_complete": True,
            },
        )
        self.assertTrue(any("paths" in error for error in errors))
        self.assertTrue(any("hit_count" in error for error in errors))
        self.assertTrue(any("complete" in error for error in errors))

        payload = {
            "status": "resolved",
            "targets": [
                {
                    "name": "mutation_keep_symbol",
                    "kind": "function",
                    "definition": {
                        "path": "src/keep.c",
                        "start_line": 0,
                        "start_character": 0,
                    },
                }
            ],
        }
        point_spec = {
            "symbol": "mutation_keep_symbol",
            "expected_status": "resolved",
            "expected_definition_path": "src/keep.c",
            "expected_definition_line": 0,
        }
        self.assertEqual(module.check_point_payload(payload, point_spec), [])
        self.assertTrue(
            any(
                "status" in error
                for error in module.check_point_payload(
                    {"status": "unresolved", "targets": []}, point_spec
                )
            )
        )
        wrong = {
            "status": "resolved",
            "targets": [
                {
                    "name": "mutation_keep_symbol",
                    "kind": "function",
                    "definition": {
                        "path": "src/keep.c",
                        "start_line": 5,
                        "start_character": 0,
                    },
                }
            ],
        }
        self.assertTrue(
            any("start_line" in error for error in module.check_point_payload(wrong, point_spec))
        )
        self.assertEqual(
            module.normalize_query_payload(
                {"snapshot_id": "a", "generation": "g", "hits": [1]}
            ),
            {"hits": [1]},
        )

    def test_seed_mismatch_is_rejected_before_building(self):
        with tempfile.TemporaryDirectory() as tmp:
            result = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPT),
                    "--out",
                    str(Path(tmp) / "out"),
                    "--binary",
                    sys.executable,
                    "--seed",
                    "1",
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("must match golden seed", result.stderr)
            self.assertFalse((Path(tmp) / "out").exists())

    @unittest.skipUnless(os.environ.get("XREF_BIN"), "set XREF_BIN for end-to-end smoke")
    def test_real_binary_smoke(self):
        binary = str(Path(os.environ["XREF_BIN"]).resolve())
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "out"
            result = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPT),
                    "--out",
                    str(out),
                    "--binary",
                    binary,
                    "--smoke",
                    "--force",
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            manifest = json.loads((out / "manifest.json").read_text(encoding="utf-8"))
            results = json.loads((out / "results.json").read_text(encoding="utf-8"))
            self.assertEqual(results["status"], "success")
            self.assertEqual(results["golden_checks"]["failures"], [])
            self.assertEqual(results["file_set_checks"]["errors"], [])
            self.assertTrue(results["versions"]["matches_golden"])
            self.assertEqual(
                results["versions"]["golden"], self.golden["expected_versions"]
            )
            comparison = results["comparison"]
            self.assertTrue(comparison["incremental_vs_clean_manifest_equal"])
            self.assertTrue(comparison["incremental_vs_clean_logical_digest_equal"])
            self.assertEqual(comparison["query_mismatches"], [])
            self.assertEqual(comparison["point_mismatches"], [])
            self.assertEqual(comparison["facts"]["incremental_mutations"]["misses"], 2)
            self.assertEqual(comparison["facts"]["incremental_mutations"]["hits"], 13)
            self.assertEqual(comparison["facts"]["clean_rebuild"]["misses"], 15)

            old = results["old_generation"]
            self.assertTrue(old["retained_serve_started"])
            self.assertTrue(old["manifest_unchanged"])
            self.assertTrue(old["payload_unchanged"])
            self.assertTrue(old["current_unchanged_by_retained_serve"])
            self.assertNotEqual(
                old["generation"], results["index_after_incremental"]["generation"]
            )
            self.assertEqual(old["generation"], results["index_after_full"]["generation"])

            queries = results["golden_checks"]["queries"]
            self.assertEqual(len(queries), len(self.golden["queries"]))
            self.assertTrue(all(item["ok"] for item in queries))
            points = {item["id"]: item for item in results["golden_checks"]["points"]}
            self.assertEqual(len(points), len(self.golden["point_xrefs"]))
            self.assertTrue(all(item["ok"] for item in points.values()))
            self.assertEqual(points["deleted_point_new_absent"]["expected"], "missing")
            self.assertEqual(points["rename_before_point_new_absent"]["expected"], "missing")
            self.assertEqual(points["added_point_old_absent"]["expected"], "missing")
            self.assertEqual(points["added_point_old_absent"]["status"], 404)
            old_files = results["golden_checks"]["old_files"]
            self.assertTrue(all(item["ok"] for item in old_files))

            self.assertEqual(
                manifest["golden"]["sha256"],
                hashlib.sha256(GOLDEN.read_bytes()).hexdigest(),
            )
            bump = results["extractor_bump_record"]
            self.assertEqual(bump["from_extractor_version"], 42)
            self.assertEqual(bump["to_extractor_version"], 43)
            self.assertEqual(bump["symbols_delta_by_kind"]["variable"], -6184)
            self.assertEqual(bump["refs_delta_by_status"]["unresolved"], 6656)
            self.assertFalse((out / "corpus").exists())
            self.assertFalse((out / "index-incremental").exists())
            self.assertFalse((out / "index-clean").exists())


if __name__ == "__main__":
    unittest.main()
