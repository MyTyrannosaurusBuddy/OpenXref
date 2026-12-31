#!/usr/bin/env python3
"""Unit regressions for tools/compare-extractor-snapshots.py."""

import importlib.util
import json
import os
import sqlite3
import subprocess
import sys
import tempfile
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


class KindDistributionTest(unittest.TestCase):
    def test_kind_distribution_requires_range_and_role_for_confirmed(self):
        old_key, new_key = ("l1", "old"), ("l1", "new")
        old_symbols = {old_key: sym("x")}
        new_symbols = {new_key: sym("x", "struct")}
        old_locations = {
            old_key: [
                {
                    "path": "a.c",
                    "start": 11,
                    "end": 12,
                    "role": "definition",
                    "line": 1,
                }
            ]
        }
        new_locations = {
            new_key: [
                {
                    "path": "a.c",
                    "start": 30,
                    "end": 31,
                    "role": "definition",
                    "line": 1,
                }
            ]
        }
        new_by_path_name = {("a.c", "x"): {new_key}}
        confirmed = module.field_kind_distribution(
            {old_key},
            old_symbols,
            old_locations,
            new_symbols,
            new_locations,
            new_by_path_name,
            True,
        )
        candidate = module.field_kind_distribution(
            {old_key},
            old_symbols,
            old_locations,
            new_symbols,
            new_locations,
            new_by_path_name,
            False,
        )
        self.assertEqual(confirmed, Counter(), "no range/role overlap")
        self.assertEqual(candidate, Counter({"struct": 1}))


class CompareCliTest(unittest.TestCase):
    def make_index(self, root: Path, name: str, file_hash: str):
        index = root / name
        gen = index / "generations" / f"gen-{name}"
        gen.mkdir(parents=True)
        (index / "CURRENT").write_text(f"gen-{name}\n", encoding="utf-8")
        (gen / "manifest.json").write_text(
            '{"builder":{"version":"test"},"extractor_version":21}\n',
            encoding="utf-8",
        )
        conn = sqlite3.connect(gen / "index.sqlite")
        conn.executescript(
            """
            CREATE TABLE files(id INTEGER PRIMARY KEY, path TEXT, hash TEXT, lang TEXT,
                               repo TEXT, size INTEGER);
            CREATE TABLE symbols(id INTEGER PRIMARY KEY, scheme TEXT, key TEXT, name TEXT,
                                 kind TEXT, lang TEXT, container TEXT, scope TEXT,
                                 origin TEXT, is_local INTEGER, internal_linkage INTEGER);
            CREATE TABLE symbol_locations(id INTEGER PRIMARY KEY, symbol_id INTEGER,
                                 file_id INTEGER, start_byte INTEGER, end_byte INTEGER,
                                 line INTEGER, col INTEGER, end_line INTEGER, end_col INTEGER,
                                 role TEXT, origin TEXT);
            CREATE TABLE refs(id INTEGER PRIMARY KEY, file_id INTEGER, start_byte INTEGER,
                              end_byte INTEGER, name TEXT, kind TEXT, resolution_status TEXT,
                              origin TEXT, enclosing_symbol_id INTEGER,
                              candidate_count INTEGER, candidates_truncated INTEGER);
            """
        )
        conn.execute(
            "INSERT INTO files(id,path,hash,lang,repo,size) VALUES(1,'a.c',?,'c','',1)",
            (file_hash,),
        )
        conn.commit()
        conn.close()

    def test_corpus_mismatch_warns_and_output_is_seed_stable(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.make_index(root, "old", "hash-old")
            self.make_index(root, "new", "hash-new")
            script = Path(__file__).with_name("compare-extractor-snapshots.py")
            outputs = []
            for seed in ("1", "2", "3"):
                report = root / f"report-{seed}.json"
                env = dict(os.environ, PYTHONHASHSEED=seed)
                result = subprocess.run(
                    [
                        sys.executable,
                        str(script),
                        str(root / "old"),
                        str(root / "new"),
                        "--json",
                        str(report),
                    ],
                    capture_output=True,
                    text=True,
                    env=env,
                    check=False,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("WARNING: corpus digest/count mismatch", result.stderr)
                data = json.loads(report.read_text(encoding="utf-8"))
                self.assertFalse(data["corpus"]["match"])
                self.assertIsNotNone(data["corpus"]["warning"])
                outputs.append((result.stdout, report.read_bytes()))
            self.assertEqual(outputs[0], outputs[1])
            self.assertEqual(outputs[1], outputs[2])


    def add_symbol(self, root: Path, name: str, kind: str):
        conn = sqlite3.connect(root / name / "generations" / f"gen-{name}" / "index.sqlite")
        conn.execute(
            "INSERT INTO symbols(id,scheme,key,name,kind,lang,container,scope,origin,"
            "is_local,internal_linkage) VALUES(1,'l1',?,'x',?,'c','','','tree-sitter',0,0)",
            (f"key-{name}", kind),
        )
        conn.execute(
            "INSERT INTO symbol_locations(id,symbol_id,file_id,start_byte,end_byte,line,col,"
            "end_line,end_col,role,origin) VALUES(1,1,1,11,12,1,1,1,1,'definition','l1')"
        )
        conn.commit()
        conn.close()

    def test_corpus_mismatch_does_not_confirm_field_kind_distribution(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.make_index(root, "old", "hash-old")
            self.make_index(root, "new", "hash-new")
            self.add_symbol(root, "old", "field")
            self.add_symbol(root, "new", "struct")
            report = root / "report.json"
            script = Path(__file__).with_name("compare-extractor-snapshots.py")
            result = subprocess.run(
                [
                    sys.executable,
                    str(script),
                    str(root / "old"),
                    str(root / "new"),
                    "--json",
                    str(report),
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            data = json.loads(report.read_text(encoding="utf-8"))
            self.assertFalse(data["corpus"]["match"])
            self.assertEqual(data["symbols"]["confirmed_by_class"], {})
            self.assertEqual(data["symbols"]["confirmed_field_kind_distribution"], {})
            labels = data["symbols"]["removed_by_class"]
            self.assertEqual(len(labels), 1, labels)
            self.assertTrue(next(iter(labels)).startswith("candidate (corpus mismatch):"))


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
        def normalize(locations):
            return {
                key: [
                    {
                        **location,
                        "role": location.get("role", "definition"),
                        "origin": location.get("origin", "l1"),
                    }
                    for location in values
                ]
                for key, values in locations.items()
            }

        old_locations = normalize(old_locations)
        new_locations = normalize(new_locations)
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
        self.assertIn("same path/name/range and role", label)

    def test_same_range_different_role_is_only_a_candidate(self):
        old_key, new_key = ("l1", "old"), ("l1", "new")
        label, confirmed = self.classify(
            {old_key: sym("x")},
            {new_key: sym("x", "struct")},
            {
                old_key: [
                    {"path": "a.c", "start": 11, "end": 12, "line": 1, "role": "definition"}
                ]
            },
            {
                new_key: [
                    {"path": "a.c", "start": 11, "end": 12, "line": 1, "role": "declaration"}
                ]
            },
        )
        self.assertFalse(confirmed)
        self.assertIn("role changed", label)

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

    def test_one_old_location_is_confirmed_at_most_once(self):
        old_key = ("l1", "old")
        new_keys = {("l1", "new"), ("scip", "new")}
        label, confirmed = self.classify(
            {old_key: sym("x")},
            {key: sym("x", "struct") for key in new_keys},
            {
                old_key: [
                    {
                        "path": "a.c",
                        "start": 11,
                        "end": 12,
                        "line": 1,
                        "role": "definition",
                    }
                ]
            },
            {
                key: [
                    {
                        "path": "a.c",
                        "start": 11,
                        "end": 12,
                        "line": 1,
                        "role": "definition",
                    }
                ]
                for key in new_keys
            },
        )
        self.assertTrue(confirmed, label)
        self.assertIn("(1 of 1 old locations)", label)


if __name__ == "__main__":
    unittest.main()
