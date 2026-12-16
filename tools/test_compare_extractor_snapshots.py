#!/usr/bin/env python3
"""Unit regressions for tools/compare-extractor-snapshots.py."""

import importlib.util
import unittest
from collections import Counter
from pathlib import Path

path = Path(__file__).with_name("compare-extractor-snapshots.py")
spec = importlib.util.spec_from_file_location("compare_extractor_snapshots", path)
module = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(module)


class DummySource:
    def line(self, path, line):
        return {
            ("a.c", 1): "struct T { int *x; };",
            ("b.c", 1): "struct U { int *x; };",
        }.get((path, line), "")


def sym(name, kind="field"):
    return {
        "name": name,
        "kind": kind,
        "lang": "c",
        "container": "",
        "scope": "",
        "origin": "tree-sitter",
        "local": False,
        "linkage": False,
    }


class StatusCountsTest(unittest.TestCase):
    def test_multiplicity_is_not_deduplicated(self):
        refs = Counter(
            {
                ("a.c", 0, 1, "x", "function", "resolved", "l1", "l1", "k", -1, 0): 3,
                ("b.c", 0, 1, "x", "function", "unresolved", "l1", "", "", -1, 0): 1,
            }
        )
        self.assertEqual(module.status_counts(refs), Counter({"resolved": 3, "unresolved": 1}))
        self.assertEqual(
            sum(module.status_counts(refs).values()), 4, "status counts must sum to ref total"
        )


class ClassifyRemovedTest(unittest.TestCase):
    def classify(self, old_symbols, new_symbols, old_locations, new_locations):
        old_paths = module.symbol_paths(old_locations)
        new_paths = module.symbol_paths(new_locations)
        new_by_path_name = {}
        new_by_name_kind = {}
        new_by_name = {}
        for key, value in new_symbols.items():
            new_by_name.setdefault(value["name"], set()).add(key)
            new_by_name_kind.setdefault((value["name"], value["kind"]), set()).add(key)
            for path in new_paths.get(key, ()):
                new_by_path_name.setdefault((path, value["name"]), set()).add(key)
        old_key = next(iter(old_symbols))
        return module.classify_removed_identity(
            old_key,
            old_symbols,
            new_symbols,
            old_locations,
            new_locations,
            old_paths,
            new_by_path_name,
            new_by_name_kind,
            new_by_name,
            DummySource(),
        )

    def test_same_path_same_range_is_confirmed_reclassification(self):
        old_key, new_key = ("l1", "old"), ("l1", "new")
        label, confirmed = self.classify(
            {old_key: sym("x")},
            {new_key: sym("x", "variable")},
            {old_key: [{"path": "a.c", "start": 11, "end": 12, "line": 1}]},
            {new_key: [{"path": "a.c", "start": 11, "end": 12, "line": 1}]},
        )
        self.assertTrue(confirmed, label)
        self.assertIn("same byte range", label)

    def test_same_name_in_another_file_is_only_a_candidate(self):
        old_key, new_key = ("l1", "old"), ("l1", "new")
        label, confirmed = self.classify(
            {old_key: sym("x")},
            {new_key: sym("x")},
            {old_key: [{"path": "a.c", "start": 11, "end": 12, "line": 1}]},
            {new_key: [{"path": "b.c", "start": 11, "end": 12, "line": 1}]},
        )
        self.assertFalse(confirmed)
        self.assertIn("same name/kind elsewhere", label)

    def test_same_path_different_range_is_only_a_candidate(self):
        old_key, new_key = ("l1", "old"), ("l1", "new")
        label, confirmed = self.classify(
            {old_key: sym("x")},
            {new_key: sym("x", "struct")},
            {old_key: [{"path": "a.c", "start": 11, "end": 12, "line": 1}]},
            {new_key: [{"path": "a.c", "start": 30, "end": 40, "line": 2}]},
        )
        self.assertFalse(confirmed)
        self.assertIn("different range", label)

    def test_name_present_without_identity_is_a_candidate(self):
        old_key = ("l1", "old")
        label, confirmed = self.classify(
            {old_key: sym("x")},
            {},
            {old_key: [{"path": "a.c", "start": 22, "end": 23, "line": 1}]},
            {},
        )
        self.assertFalse(confirmed)
        self.assertIn("name present", label)


if __name__ == "__main__":
    unittest.main()
