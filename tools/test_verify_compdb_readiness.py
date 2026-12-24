import json
import os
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


    def test_json_null_empty_invalid_root_and_bad_entries_are_typed_blockers(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = self.copy_fixture(tmp)
            cases = [
                ("null.json", b"null", "invalid_compdb_root"),
                ("empty.json", b"[]", "empty_compdb"),
                ("string.json", b'"x"', "invalid_compdb_root"),
                ("malformed.json", b"{", "invalid_compdb_json"),
                ("invalid-utf8.json", b"\xff\xfe", "compdb_invalid_utf8"),
                ("entry-null.json", b"[null]", "invalid_entry_schema"),
                ("entry-empty.json", b"[{}]", "invalid_entry_schema"),
            ]
            for name, content, expected in cases:
                with self.subTest(name=name):
                    path = root / name
                    path.write_bytes(content)
                    result = check_compile_commands(path, root)
                    self.assertEqual(result["typed_status"], "typed_blocker", result)
                    self.assertIn(expected, result["failures"])
                    self.assertNotIn("passed", result["typed_status"])
            null_result = check_compile_commands(root / "null.json", root)
            self.assertEqual(null_result["failures"], ["invalid_compdb_root"])
            self.assertEqual(null_result["entry_count"], 0)
            self.assertEqual(null_result["tu_count"], 0)
            empty_result = check_compile_commands(root / "empty.json", root)
            self.assertEqual(empty_result["failures"], ["empty_compdb"])

    def test_too_many_tus_rejects_before_traversing_entries(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = self.copy_fixture(tmp)
            path = root / "too-many.json"
            path.write_text(
                json.dumps([{"invalid": 1}, {"invalid": 2}, {"invalid": 3}]),
                encoding="utf-8",
            )
            result = check_compile_commands(path, root, max_tus=2)
            self.assertEqual(result["typed_status"], "typed_blocker")
            self.assertEqual(result["failures"], ["too_many_tus"])
            self.assertEqual(result["entry_count"], 3)
            self.assertEqual(result["tu_count"], 3)
            self.assertTrue(result["command_parse_ok"])
            for category in result["counts"].values():
                self.assertEqual(category, {"present": 0, "missing": 0})
            self.assertEqual(
                result["argument_sources"], {"arguments": 0, "command": 0}
            )
            self.assertNotIn("invalid_entry_schema", result["failures"])

    def test_declared_tu_must_match_unique_argument_source(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = self.copy_fixture(tmp)
            path = root / "compile_commands.arguments.json"
            entries = json.loads(path.read_text(encoding="utf-8"))
            entries[0]["file"] = "MISSING.c"
            path.write_text(json.dumps(entries), encoding="utf-8")
            result = check_compile_commands(
                path, root, **self.positive_kwargs(root)
            )
            self.assertEqual(result["typed_status"], "typed_blocker")
            self.assertIn("source_missing", result["failures"])
            self.assertIn("declared_source_mismatch", result["failures"])
            self.assertEqual(
                result["counts"]["source"], {"present": 0, "missing": 1}
            )

        with tempfile.TemporaryDirectory() as tmp:
            root = self.copy_fixture(tmp)
            path = root / "compile_commands.arguments.json"
            entries = json.loads(path.read_text(encoding="utf-8"))
            entries[0]["arguments"] = [
                arg
                for arg in entries[0]["arguments"]
                if arg != "src dir/main file.c"
            ]
            path.write_text(json.dumps(entries), encoding="utf-8")
            result = check_compile_commands(
                path, root, **self.positive_kwargs(root)
            )
            self.assertEqual(result["typed_status"], "typed_blocker")
            self.assertIn("source_arg_missing", result["failures"])
            self.assertEqual(
                result["counts"]["source"], {"present": 1, "missing": 0}
            )

        with tempfile.TemporaryDirectory() as tmp:
            root = self.copy_fixture(tmp)
            command_path = root / "compile_commands.command.json"
            entries = json.loads(command_path.read_text(encoding="utf-8"))
            entries[0]["command"] = entries[0]["command"].replace(
                " 'src dir/main file.c'", ""
            )
            command_path.write_text(json.dumps(entries), encoding="utf-8")
            result = check_compile_commands(
                command_path, root, **self.positive_kwargs(root)
            )
            self.assertEqual(result["typed_status"], "typed_blocker")
            self.assertIn("source_arg_missing", result["failures"])

        with tempfile.TemporaryDirectory() as tmp:
            root = self.copy_fixture(tmp)
            (root / "src dir" / "other file.c").write_text(
                "int other(void) { return 1; }\n", encoding="utf-8"
            )
            path = root / "compile_commands.arguments.json"
            entries = json.loads(path.read_text(encoding="utf-8"))
            entries[0]["file"] = "src dir/other file.c"
            path.write_text(json.dumps(entries), encoding="utf-8")
            result = check_compile_commands(
                path, root, **self.positive_kwargs(root)
            )
            self.assertEqual(result["typed_status"], "typed_blocker")
            self.assertIn("declared_source_mismatch", result["failures"])

        with tempfile.TemporaryDirectory() as tmp:
            root = self.copy_fixture(tmp)
            (root / "src dir" / "other file.c").write_text(
                "int other(void) { return 1; }\n", encoding="utf-8"
            )
            path = root / "compile_commands.arguments.json"
            entries = json.loads(path.read_text(encoding="utf-8"))
            entries[0]["arguments"] = entries[0]["arguments"][:-2] + [
                "src dir/other file.c",
                "-o",
                "out/main.o",
            ]
            path.write_text(json.dumps(entries), encoding="utf-8")
            result = check_compile_commands(
                path, root, **self.positive_kwargs(root)
            )
            self.assertEqual(result["typed_status"], "typed_blocker")
            self.assertIn("source_arg_multiple", result["failures"])

    def test_effective_target_uses_last_option_and_rejects_trailing_conflict(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = self.copy_fixture(tmp)
            rsp = root / "src dir" / "args.rsp"
            rsp.write_text(
                rsp.read_text(encoding="utf-8") + "--target=x86_64-linux-gnu\n",
                encoding="utf-8",
            )
            result = check_compile_commands(
                root / "compile_commands.arguments.json",
                root,
                **self.positive_kwargs(root),
            )
            self.assertEqual(result["typed_status"], "typed_blocker")
            self.assertIn("target_config_mismatch", result["failures"])
            self.assertEqual(
                result["target"],
                {"configured": True, "flag_present": True, "matched": False},
            )

        with tempfile.TemporaryDirectory() as tmp:
            root = self.copy_fixture(tmp)
            path = root / "compile_commands.arguments.json"
            entries = json.loads(path.read_text(encoding="utf-8"))
            args = entries[0]["arguments"]
            rsp_index = args.index("@src dir/args.rsp")
            args.insert(rsp_index, "--target=x86_64-linux-gnu")
            path.write_text(json.dumps(entries), encoding="utf-8")
            result = check_compile_commands(
                path, root, **self.positive_kwargs(root)
            )
            self.assertEqual(result["typed_status"], "passed", result)
            self.assertEqual(
                result["target"],
                {"configured": True, "flag_present": True, "matched": True},
            )

    def test_invalid_utf8_response_file_and_cli_errors_are_sanitized_json(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = self.copy_fixture(tmp)
            rsp = root / "src dir" / "args.rsp"
            rsp.write_bytes(b"\xff\xfe-DMODE=1\n")
            result = check_compile_commands(
                root / "compile_commands.arguments.json",
                root,
                **self.positive_kwargs(root),
            )
            self.assertEqual(result["typed_status"], "typed_blocker")
            self.assertIn("response_file_invalid_utf8", result["failures"])
            self.assertEqual(
                result["counts"]["response_file"], {"present": 1, "missing": 0}
            )
            cmd = [
                sys.executable,
                str(TOOL),
                "--compdb",
                str(root / "compile_commands.arguments.json"),
                "--root",
                str(root),
                "--generated-root",
                "gen",
            ]
            proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
            self.assertEqual(proc.returncode, 2, proc.stderr)
            self.assertEqual(proc.stderr, "")
            self.assertNotIn("Traceback", proc.stdout)
            parsed = json.loads(proc.stdout)
            self.assertEqual(parsed["typed_status"], "typed_blocker")
            self.assertIn("response_file_invalid_utf8", parsed["failures"])
            self.assertNotIn(str(root), proc.stdout)
            self.assertNotIn("MODE", proc.stdout)

        with tempfile.TemporaryDirectory() as tmp:
            root = self.copy_fixture(tmp)
            null_path = root / "null.json"
            null_path.write_bytes(b"null")
            proc = subprocess.run(
                [
                    sys.executable,
                    str(TOOL),
                    "--compdb",
                    str(null_path),
                    "--root",
                    str(root),
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc.returncode, 2, proc.stderr)
            self.assertEqual(proc.stderr, "")
            self.assertNotIn("Traceback", proc.stdout)
            parsed = json.loads(proc.stdout)
            self.assertEqual(parsed["typed_status"], "typed_blocker")
            self.assertIn("invalid_compdb_root", parsed["failures"])

            too_many = root / "too-many.json"
            too_many.write_text(
                json.dumps([{"bad": 1}, {"bad": 2}]), encoding="utf-8"
            )
            proc = subprocess.run(
                [
                    sys.executable,
                    str(TOOL),
                    "--compdb",
                    str(too_many),
                    "--root",
                    str(root),
                    "--max-tus",
                    "1",
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc.returncode, 2, proc.stderr)
            self.assertEqual(proc.stderr, "")
            parsed = json.loads(proc.stdout)
            self.assertEqual(parsed["typed_status"], "typed_blocker")
            self.assertEqual(parsed["failures"], ["too_many_tus"])

    def _run_cli(
        self,
        compdb: Path,
        root: Path,
        *extra: str,
    ) -> tuple[subprocess.CompletedProcess[str], dict]:
        proc = subprocess.run(
            [
                sys.executable,
                str(TOOL),
                "--compdb",
                str(compdb),
                "--root",
                str(root),
                *extra,
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 2, proc.stderr)
        self.assertEqual(proc.stderr, "")
        self.assertNotIn("Traceback", proc.stdout)
        self.assertNotIn(str(root), proc.stdout)
        self.assertNotIn(str(root), proc.stderr)
        return proc, json.loads(proc.stdout)

    def test_nul_and_surrogate_paths_are_typed_blockers_without_traceback(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = self.copy_fixture(tmp)
            base_path = root / "compile_commands.arguments.json"
            original = json.loads(base_path.read_text(encoding="utf-8"))

            def mutate_file_nul(entries: list) -> None:
                entries[0]["file"] = "src dir/main \x00 file.c"

            def mutate_directory_nul(entries: list) -> None:
                entries[0]["directory"] = "src dir\x00"

            def mutate_response_nul(entries: list) -> None:
                entries[0]["arguments"] = [
                    "@src dir/args\x00.rsp"
                    if isinstance(arg, str) and arg.startswith("@")
                    else arg
                    for arg in entries[0]["arguments"]
                ]

            def mutate_compiler_nul(entries: list) -> None:
                entries[0]["arguments"][1] = "toolchain/\x00clang++"

            def mutate_file_surrogate(entries: list) -> None:
                entries[0]["file"] = "src dir/main \ud800 file.c"

            def mutate_directory_surrogate(entries: list) -> None:
                entries[0]["directory"] = "src dir\udfff"

            def mutate_include_surrogate(entries: list) -> None:
                entries[0]["arguments"].append("-Ibad\ud800include")

            cases = [
                ("file_nul", mutate_file_nul, "invalid_path_nul"),
                ("directory_nul", mutate_directory_nul, "invalid_path_nul"),
                ("response_nul", mutate_response_nul, "invalid_path_nul"),
                ("compiler_nul", mutate_compiler_nul, "invalid_path_nul"),
                ("file_surrogate", mutate_file_surrogate, "invalid_path_encoding"),
                (
                    "directory_surrogate",
                    mutate_directory_surrogate,
                    "invalid_path_encoding",
                ),
                (
                    "include_surrogate",
                    mutate_include_surrogate,
                    "invalid_path_encoding",
                ),
            ]
            for name, mutate, expected in cases:
                with self.subTest(name=name):
                    entries = json.loads(json.dumps(original))
                    mutate(entries)
                    path = root / f"{name}.json"
                    path.write_text(
                        json.dumps(entries, ensure_ascii=True), encoding="utf-8"
                    )
                    result = check_compile_commands(path, root)
                    self.assertEqual(
                        result["typed_status"], "typed_blocker", result
                    )
                    self.assertIn(expected, result["failures"])
                    proc, parsed = self._run_cli(path, root)
                    self.assertEqual(parsed["typed_status"], "typed_blocker")
                    self.assertIn(expected, parsed["failures"])
                    for forbidden in (
                        "main file.c",
                        "src dir",
                        "clang++",
                        "args.rsp",
                        "\x00",
                        "Traceback",
                    ):
                        self.assertNotIn(forbidden, proc.stdout)
                        self.assertNotIn(forbidden, proc.stderr)

    def test_symlink_loop_paths_are_typed_blockers_sanitized(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = self.copy_fixture(tmp)
            try:
                os.symlink("loop_b", root / "loop_a", target_is_directory=True)
                os.symlink("loop_a", root / "loop_b", target_is_directory=True)
            except (OSError, NotImplementedError) as error:
                self.skipTest(f"symlink creation unavailable: {error}")
            if not (root / "loop_a").is_symlink():
                self.skipTest("symlink creation did not produce a symlink")
            base_path = root / "compile_commands.arguments.json"
            original = json.loads(base_path.read_text(encoding="utf-8"))

            def mutate_directory_loop(entries: list) -> None:
                entries[0]["directory"] = "loop_a"

            def mutate_file_loop(entries: list) -> None:
                entries[0]["file"] = "loop_a"

            def mutate_response_loop(entries: list) -> None:
                entries[0]["arguments"] = [
                    "@loop_a"
                    if isinstance(arg, str) and arg.startswith("@")
                    else arg
                    for arg in entries[0]["arguments"]
                ]

            def mutate_include_loop(entries: list) -> None:
                entries[0]["arguments"].append("-Iloop_a")

            cases = [
                ("directory_loop", mutate_directory_loop),
                ("file_loop", mutate_file_loop),
                ("response_loop", mutate_response_loop),
                ("include_loop", mutate_include_loop),
            ]
            for name, mutate in cases:
                with self.subTest(name=name):
                    entries = json.loads(json.dumps(original))
                    mutate(entries)
                    path = root / f"{name}.json"
                    path.write_text(json.dumps(entries), encoding="utf-8")
                    result = check_compile_commands(path, root)
                    self.assertEqual(
                        result["typed_status"], "typed_blocker", result
                    )
                    self.assertIn("path_resolution_error", result["failures"])
                    proc, parsed = self._run_cli(path, root)
                    self.assertEqual(parsed["typed_status"], "typed_blocker")
                    self.assertIn("path_resolution_error", parsed["failures"])
                    for forbidden in (
                        "loop_a",
                        "loop_b",
                        "main file.c",
                        "args.rsp",
                        "Traceback",
                    ):
                        self.assertNotIn(forbidden, proc.stdout)
                        self.assertNotIn(forbidden, proc.stderr)

            # Generated-root and root resolution also use the same sanitized
            # boundary instead of raising pathlib's raw RuntimeError.
            generated_result = check_compile_commands(
                base_path, root, generated_roots=[root / "loop_a"]
            )
            self.assertEqual(generated_result["typed_status"], "typed_blocker")
            self.assertIn("path_resolution_error", generated_result["failures"])
            root_result = check_compile_commands(base_path, root / "loop_a")
            self.assertEqual(root_result["typed_status"], "typed_blocker")
            self.assertIn("path_resolution_error", root_result["failures"])

            for extra, root_arg in (
                (("--generated-root", "loop_a"), root),
                ((), root / "loop_a"),
            ):
                proc = subprocess.run(
                    [
                        sys.executable,
                        str(TOOL),
                        "--compdb",
                        str(base_path),
                        "--root",
                        str(root_arg),
                        *extra,
                    ],
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(proc.returncode, 2, proc.stderr)
                self.assertEqual(proc.stderr, "")
                self.assertNotIn("Traceback", proc.stdout)
                self.assertNotIn(str(root), proc.stdout)
                self.assertNotIn(str(root), proc.stderr)
                self.assertNotIn("loop_a", proc.stdout)
                parsed = json.loads(proc.stdout)
                self.assertEqual(parsed["typed_status"], "typed_blocker")
                self.assertIn("path_resolution_error", parsed["failures"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
