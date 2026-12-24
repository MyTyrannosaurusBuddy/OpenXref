import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from verify_compdb_readiness import check_compile_commands

TOOLS_DIR = Path(__file__).resolve().parent
FIXTURE = TOOLS_DIR / "compdb-fixture-method"
TOOL = TOOLS_DIR / "verify_compdb_readiness.py"


class CompdbReadinessTest(unittest.TestCase):
    def copy_fixture(self, tmp: str) -> Path:
        root = Path(tmp) / "fixture"
        shutil.copytree(FIXTURE, root)
        return root

    def positive_kwargs(self, root: Path) -> dict:
        return {
            "generated_roots": [root / "gen"],
            "expected_macros": {"MODE": "1", "PLATFORM_MODE": "2"},
            "expected_target": "aarch64-linux-android",
        }

    def test_arguments_and_command_positive_with_spaces_relative_paths_generated_header_and_rsp(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = self.copy_fixture(tmp)
            for name, source in (
                ("compile_commands.arguments.json", "arguments"),
                ("compile_commands.command.json", "command"),
            ):
                with self.subTest(name=name):
                    result = check_compile_commands(
                        root / name, root, **self.positive_kwargs(root)
                    )
                    self.assertEqual(result["typed_status"], "passed", result)
                    self.assertEqual(result["failures"], [])
                    self.assertEqual(result["tu_count"], 1)
                    self.assertEqual(result["entry_count"], 1)
                    self.assertEqual(
                        result["argument_sources"],
                        {
                            "arguments": 1 if source == "arguments" else 0,
                            "command": 1 if source == "command" else 0,
                        },
                    )
                    self.assertTrue(result["command_parse_ok"])
                    self.assertTrue(result["cwd_relative_path_check"])
                    self.assertTrue(
                        result["relative_paths_resolved_from_fixed_root"]
                    )
                    counts = result["counts"]
                    self.assertEqual(
                        counts["source"], {"present": 1, "missing": 0}
                    )
                    self.assertEqual(
                        counts["compiler"], {"present": 1, "missing": 0}
                    )
                    self.assertEqual(
                        counts["include_dir"], {"present": 2, "missing": 0}
                    )
                    self.assertEqual(
                        counts["generated_header"],
                        {"present": 1, "missing": 0},
                    )
                    self.assertEqual(
                        counts["preinclude"], {"present": 0, "missing": 0}
                    )
                    self.assertEqual(
                        counts["response_file"],
                        {"present": 1, "missing": 0},
                    )
                    self.assertEqual(
                        counts["target_config_input"],
                        {"present": 1, "missing": 0},
                    )
                    self.assertEqual(
                        result["macros"],
                        {"define_count": 2, "undef_count": 1},
                    )
                    self.assertEqual(
                        result["macro_expectations"],
                        {"configured": True, "matched": True},
                    )
                    self.assertEqual(
                        result["target"],
                        {"configured": True, "flag_present": True, "matched": True},
                    )
                    self.assertEqual(result["ignored_output_arg_count"], 1)

    def test_missing_generated_header_is_typed_blocker_and_not_fabricated(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = self.copy_fixture(tmp)
            header = root / "gen" / "include" / "generated.h"
            header.unlink()
            result = check_compile_commands(
                root / "compile_commands.arguments.json",
                root,
                **self.positive_kwargs(root),
            )
            self.assertEqual(result["typed_status"], "typed_blocker")
            self.assertIn("generated_header_missing", result["failures"])
            self.assertEqual(
                result["counts"]["generated_header"],
                {"present": 0, "missing": 1},
            )
            self.assertFalse(header.exists())

    def test_wrong_macro_and_target_config_are_typed_blockers(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = self.copy_fixture(tmp)
            rsp = root / "src dir" / "args.rsp"
            text = rsp.read_text(encoding="utf-8")
            text = text.replace("-DMODE=1", "-DMODE=0")
            text = text.replace(
                "--target=aarch64-linux-android", "--target=x86_64-linux-gnu"
            )
            rsp.write_text(text, encoding="utf-8")
            result = check_compile_commands(
                root / "compile_commands.arguments.json",
                root,
                **self.positive_kwargs(root),
            )
            self.assertEqual(result["typed_status"], "typed_blocker")
            self.assertIn("macro_config_mismatch", result["failures"])
            self.assertIn("target_config_mismatch", result["failures"])
            self.assertNotIn("macro_missing", result["failures"])
            self.assertEqual(
                result["macro_expectations"],
                {"configured": True, "matched": False},
            )
            self.assertEqual(
                result["target"],
                {"configured": True, "flag_present": True, "matched": False},
            )

            # A missing expected macro is a distinct typed blocker.
            entries_path = root / "compile_commands.arguments.json"
            entries = json.loads(entries_path.read_text(encoding="utf-8"))
            entries[0]["arguments"] = [
                arg
                for arg in entries[0]["arguments"]
                if arg != "-DPLATFORM_MODE=2"
            ]
            entries_path.write_text(json.dumps(entries), encoding="utf-8")
            missing_macro = check_compile_commands(
                entries_path,
                root,
                **self.positive_kwargs(root),
            )
            self.assertEqual(missing_macro["typed_status"], "typed_blocker")
            self.assertIn("macro_missing", missing_macro["failures"])

    def test_missing_response_file_is_typed_blocker_without_fallback(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = self.copy_fixture(tmp)
            rsp = root / "src dir" / "args.rsp"
            rsp.unlink()
            result = check_compile_commands(
                root / "compile_commands.arguments.json",
                root,
                generated_roots=[root / "gen"],
            )
            self.assertEqual(result["typed_status"], "typed_blocker")
            self.assertEqual(result["failures"], ["response_file_missing"])
            self.assertEqual(
                result["counts"]["response_file"], {"present": 0, "missing": 1}
            )
            self.assertFalse(rsp.exists())

    def test_missing_source_include_dir_and_invalid_entry_are_typed_blockers(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = self.copy_fixture(tmp)
            (root / "src dir" / "main file.c").unlink()
            result = check_compile_commands(
                root / "compile_commands.arguments.json",
                root,
                generated_roots=[root / "gen"],
            )
            self.assertEqual(result["typed_status"], "typed_blocker")
            self.assertIn("source_missing", result["failures"])
            self.assertEqual(
                result["counts"]["source"], {"present": 0, "missing": 1}
            )

        with tempfile.TemporaryDirectory() as tmp:
            root = self.copy_fixture(tmp)
            shutil.rmtree(root / "gen" / "include" / "extra")
            result = check_compile_commands(
                root / "compile_commands.arguments.json",
                root,
                generated_roots=[root / "gen"],
            )
            self.assertEqual(result["typed_status"], "typed_blocker")
            self.assertIn("include_dir_missing", result["failures"])

        with tempfile.TemporaryDirectory() as tmp:
            root = self.copy_fixture(tmp)
            bad = root / "bad.json"
            bad.write_text(json.dumps([{"directory": ".", "file": "x.c"}]), encoding="utf-8")
            result = check_compile_commands(bad, root)
            self.assertEqual(result["typed_status"], "typed_blocker")
            self.assertIn("invalid_entry_schema", result["failures"])
            self.assertFalse(result["command_parse_ok"])

    def test_cli_is_sanitized_and_positive_negative_exit_codes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = self.copy_fixture(tmp)
            compdb = root / "compile_commands.command.json"
            cmd = [
                sys.executable,
                str(TOOL),
                "--compdb",
                str(compdb),
                "--root",
                str(root),
                "--generated-root",
                "gen",
                "--expect-macro",
                "MODE=1",
                "--expect-macro",
                "PLATFORM_MODE=2",
                "--expect-target",
                "aarch64-linux-android",
            ]
            proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            result = json.loads(proc.stdout)
            self.assertEqual(result["typed_status"], "passed")
            # Sanitized public output: no raw paths, file/compiler names,
            # arguments, macro names/values or target/config values.
            for forbidden in (
                str(root),
                str(Path.home()),
                "src dir",
                "main file.c",
                "generated.h",
                "clang++",
                "args.rsp",
                "PLATFORM_MODE",
                "OLD_MACRO",
                "aarch64",
                "sysroot",
                "gen/include",
            ):
                self.assertNotIn(forbidden, proc.stdout)

            (root / "gen" / "include" / "generated.h").unlink()
            failed = subprocess.run(cmd, capture_output=True, text=True, check=False)
            self.assertEqual(failed.returncode, 2, failed.stderr)
            bad_result = json.loads(failed.stdout)
            self.assertEqual(bad_result["typed_status"], "typed_blocker")
            self.assertIn("generated_header_missing", bad_result["failures"])
            self.assertNotIn(str(root), failed.stdout)


if __name__ == "__main__":
    unittest.main(verbosity=2)
