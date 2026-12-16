#!/usr/bin/env python3
"""Regression tests for tools/bench-scale.py."""

import importlib.util
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

path = Path(__file__).with_name("bench-scale.py")
spec = importlib.util.spec_from_file_location("bench_scale", path)
module = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(module)


class GeneratorTest(unittest.TestCase):
    def test_generator_is_seed_deterministic_and_covers_features(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            one = module.generate(root / "a", 40, 7)
            two = module.generate(root / "b", 40, 7)
            other = module.generate(root / "c", 40, 8)
            self.assertEqual(one, two)
            self.assertNotEqual(one["digest_sha256"], other["digest_sha256"])
            self.assertEqual(one["files"], 40)
            self.assertEqual(one["large_files"], 1)
            self.assertEqual(one["duplicate_definitions"], 4)
            self.assertEqual(one["unicode_files"], 2)
            self.assertTrue((root / "a" / module.path_for(5)).is_file())

    def test_one_percent_change_selection_is_deterministic(self):
        self.assertEqual(module.changed_indices(10_000), list(range(0, 10_000, 100)))
        self.assertEqual(len(module.changed_indices(100_000)), 1000)
        self.assertEqual(module.changed_indices(40), [0])
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            module.generate(root, 40, 7)
            before = {i: (root / module.path_for(i)).read_bytes() for i in range(40)}
            info = module.apply_one_percent_change(root, 40, 7)
            self.assertEqual(info["changed_files"], 1)
            for i in range(40):
                after = (root / module.path_for(i)).read_bytes()
                if i == 0:
                    self.assertNotEqual(before[i], after)
                else:
                    self.assertEqual(before[i], after)

    def test_representative_queries_include_golden_expectations(self):
        queries = {item["name"]: item for item in module.queries_for(1000)}
        self.assertIn("中文标记", queries["unicode"]["query"])
        self.assertEqual(queries["no_hit"]["expect"], "max_hits")
        self.assertIn("shared_handler", queries["duplicate_symbol"]["query"])

    @unittest.skipUnless(os.environ.get("XREF_BIN"), "set XREF_BIN for end-to-end smoke")
    def test_small_binary_smoke(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "smoke"
            result = subprocess.run(
                [
                    sys.executable,
                    str(path),
                    "--files",
                    "50",
                    "--out",
                    str(out),
                    "--binary",
                    os.environ["XREF_BIN"],
                    "--smoke",
                    "--force",
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
            self.assertTrue((out / "manifest.json").is_file())
            self.assertTrue((out / "results.json").is_file())


if __name__ == "__main__":
    unittest.main()
