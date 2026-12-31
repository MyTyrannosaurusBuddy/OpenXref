#!/usr/bin/env python3
"""Regression tests for tools/bench-scale.py."""

import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import textwrap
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


@unittest.skipIf(os.name == "nt", "fake binary uses a POSIX shebang")
class HarnessGateTest(unittest.TestCase):
    def make_fake_binary(self, root: Path, mode: str) -> Path:
        script = root / "fake-xref"
        script.write_text(
            textwrap.dedent(
                """\
                #!/usr/bin/env python3
                import json
                import os
                import sys
                from pathlib import Path

                args = sys.argv[1:]
                mode = os.environ.get("FAKE_XREF_MODE", "")
                if args and args[0] == "build-info":
                    print("version: fake")
                    print("commit: fake")
                    print("dirty: false")
                    print("index_format: 21")
                    raise SystemExit(0)
                if args and args[0] == "index":
                    if mode == "fail_index":
                        print("simulated index failure", file=sys.stderr)
                        raise SystemExit(1)
                    if mode == "missing_artifacts":
                        raise SystemExit(0)
                    out = Path(args[args.index("-o") + 1])
                    counter_file = out / "fake_counter"
                    count = int(counter_file.read_text()) if counter_file.exists() else 0
                    count += 1
                    out.mkdir(parents=True, exist_ok=True)
                    counter_file.parent.mkdir(parents=True, exist_ok=True)
                    counter_file.write_text(str(count))
                    generation = (
                        f"gen-fake-{count}"
                        if mode == "noop_new_gen"
                        else "gen-fake-1"
                    )
                    gen_dir = out / "generations" / generation
                    gen_dir.mkdir(parents=True, exist_ok=True)
                    manifest_text = (
                        "[]"
                        if mode == "list_manifest"
                        else json.dumps(
                            {
                                "format": 21,
                                "extractor_version": 36,
                                "files": 50,
                                "symbols": 100,
                                "refs": 10,
                                "builder": {"commit": "fake"},
                            }
                        )
                    )
                    (gen_dir / "manifest.json").write_text(manifest_text)
                    (out / "CURRENT").write_text(generation)
                    print("facts:      0 hits, 50 misses")
                    raise SystemExit(0)
                if args and args[0] == "search":
                    query = args[1] if len(args) > 1 else ""
                    hits = [] if "definitely_absent" in query else [{"text": "hit"}]
                    print(
                        json.dumps(
                            {
                                "snapshot_id": "fake",
                                "hits": hits,
                                "candidate_files": 1,
                                "scanned_files": 1,
                                "truncated": False,
                                "complete": True,
                            }
                        )
                    )
                    raise SystemExit(0)
                raise SystemExit(2)
                """
            ).lstrip(),
            encoding="utf-8",
        )
        script.chmod(0o755)
        return script

    def run_harness(self, tmp: Path, mode: str) -> tuple[int, dict, str]:
        out = tmp / f"out-{mode}"
        env = dict(os.environ, FAKE_XREF_MODE=mode)
        result = subprocess.run(
            [
                sys.executable,
                str(path),
                "--files",
                "50",
                "--out",
                str(out),
                "--binary",
                str(tmp / "fake-xref"),
                "--force",
            ],
            capture_output=True,
            text=True,
            env=env,
            check=False,
        )
        results = json.loads((out / "results.json").read_text(encoding="utf-8"))
        return result.returncode, results, result.stderr

    def test_noop_publishing_new_generation_is_failed_gate(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.make_fake_binary(root, "noop_new_gen")
            code, results, stderr = self.run_harness(root, "noop_new_gen")
            self.assertNotEqual(code, 0)
            self.assertEqual(results["status"], "failed")
            self.assertIn("no-op index published a new generation", results["error"])
            self.assertFalse(results["index_after_noop"]["generation_unchanged"])

    def test_change_without_new_generation_is_failed_gate(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.make_fake_binary(root, "change_same_gen")
            code, results, stderr = self.run_harness(root, "change_same_gen")
            self.assertNotEqual(code, 0)
            self.assertEqual(results["status"], "failed")
            self.assertIn("1% change index kept generation", results["error"])
            self.assertFalse(results["index_after_change_1pct"]["generation_changed"])

    def test_index_failure_is_reported_without_traceback(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.make_fake_binary(root, "fail_index")
            code, results, stderr = self.run_harness(root, "fail_index")
            self.assertNotEqual(code, 0)
            self.assertEqual(results["status"], "failed")
            self.assertIn("full index failed with exit code 1", results["error"])

    def test_missing_index_artifacts_are_reported_readably(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.make_fake_binary(root, "missing_artifacts")
            code, results, stderr = self.run_harness(root, "missing_artifacts")
            self.assertNotEqual(code, 0)
            self.assertEqual(results["status"], "failed")
            self.assertIn("did not publish usable artifacts", results["error"])


    def test_non_object_manifest_is_readable_failure(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.make_fake_binary(root, "list_manifest")
            code, results, stderr = self.run_harness(root, "list_manifest")
            self.assertNotEqual(code, 0)
            self.assertEqual(results["status"], "failed")
            self.assertIn("expected JSON object", results["error"])
            self.assertNotIn("Traceback", stderr)

if __name__ == "__main__":
    unittest.main()
