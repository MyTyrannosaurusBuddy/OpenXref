#!/usr/bin/env python3
"""Sanitized compile_commands readiness checker.

This tool validates a bounded compile-database entry closure without printing
raw paths, arguments, macro names/values, target values or compiler output.
It supports `arguments` entries and POSIX-quoted `command` strings, relative
working directories, spaces in paths, response files (recursively), macros,
target/sysroot config paths and generated headers under configured generated
roots. It does not execute a compiler and does not modify the fixture/root.
"""

from __future__ import annotations

import argparse
import errno
import json
import os
import re
import shlex
import shutil
import sys
from pathlib import Path
from typing import Any

CHECKER_NAME = "compile_db_readiness_v1"
MAX_RESPONSE_DEPTH = 8
MAX_SOURCE_BYTES = 2 * 1024 * 1024
ASSIGN_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*=.*$")
IDENT_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")
INCLUDE_RE = re.compile(
    r'^[ \t]*#[ \t]*include[ \t]*([<"])([^>"]+)[>"]', re.MULTILINE
)

PATH_FLAGS = {
    "-I": "include_dir",
    "-iquote": "include_dir",
    "-isystem": "include_dir",
    "-idirafter": "include_dir",
    "-include": "preinclude",
    "-imacros": "preinclude",
    "-isysroot": "target_config_input",
    "--sysroot": "target_config_input",
    "-resource-dir": "target_config_input",
    "-gcc-toolchain": "target_config_input",
}
JOINED_PATH_PREFIXES = (
    ("--sysroot=", "target_config_input"),
    ("-resource-dir=", "target_config_input"),
    ("-gcc-toolchain=", "target_config_input"),
    ("-isysroot", "target_config_input"),
    ("-isystem", "include_dir"),
    ("-iquote", "include_dir"),
    ("-idirafter", "include_dir"),
    ("-include", "preinclude"),
    ("-imacros", "preinclude"),
    ("-I", "include_dir"),
)
TARGET_FLAGS = {"-target", "--target"}
TARGET_JOINED_PREFIXES = ("--target=", "-target=")
OUTPUT_VALUE_FLAGS = {"-o", "-MF", "-MT", "-MQ"}
IGNORE_NEXT_FLAGS = {
    "-Xclang",
    "-Xlinker",
    "-Xpreprocessor",
    "-mllvm",
    "-arch",
    "-B",
    "-L",
    "-l",
    "-T",
    "-u",
    "-e",
}
FILE_CATEGORIES = (
    "source",
    "compiler",
    "include_dir",
    "generated_header",
    "preinclude",
    "response_file",
    "target_config_input",
)


class _PathInputFailure(RuntimeError):
    """Sanitized input-path failure; never carries raw path/error text."""

    def __init__(self, code: str) -> None:
        super().__init__(code)
        self.code = code


def _classify_input_exception(error: BaseException) -> str:
    if isinstance(error, _PathInputFailure):
        return error.code
    if isinstance(error, UnicodeError):
        return "invalid_path_encoding"
    if isinstance(error, ValueError) and "embedded null" in str(error):
        return "invalid_path_nul"
    return "invalid_input_path"


def _has_symlink_loop(path: Path) -> bool:
    # Python versions differ on whether Path.resolve(strict=False) raises for
    # symlink loops (and Windows may surface ELOOP as winerror 1921 / ENOENT
    # for a child below the loop). Probe os.stat on the path and ancestors so
    # every supported runtime maps loops to the same sanitized blocker.
    candidates = (path, *path.parents)
    for candidate in candidates:
        try:
            os.stat(candidate)
        except OSError as error:
            if (
                error.errno == errno.ELOOP
                or getattr(error, "winerror", None) == 1921
            ):
                return True
        except ValueError:
            continue
    return False


def _resolve_input_path(raw: str | Path, base: Path | None = None) -> Path:
    text = str(raw)
    if "\x00" in text:
        raise _PathInputFailure("invalid_path_nul")
    try:
        text.encode("utf-8", "strict")
    except UnicodeEncodeError as error:
        raise _PathInputFailure("invalid_path_encoding") from error
    try:
        path = Path(text)
        if base is not None and not path.is_absolute():
            path = base / path
        if _has_symlink_loop(path):
            raise _PathInputFailure("path_resolution_error")
        return path.resolve(strict=False)
    except _PathInputFailure:
        raise
    except (ValueError, UnicodeError, OSError, RuntimeError) as error:
        raise _PathInputFailure("path_resolution_error") from error


def _failure_only_result(failures: list[str]) -> dict[str, Any]:
    return {
        "checker": CHECKER_NAME,
        "entry_count": 0,
        "tu_count": 0,
        "typed_status": "typed_blocker",
        "failures": sorted(set(failures)),
        "argument_sources": {"arguments": 0, "command": 0},
        "command_parse_ok": False,
        "cwd_relative_path_check": False,
        "relative_paths_resolved_from_fixed_root": False,
        "counts": {
            category: {"present": 0, "missing": 0}
            for category in FILE_CATEGORIES
        },
        "macros": {"define_count": 0, "undef_count": 0},
        "macro_expectations": {"configured": False, "matched": None},
        "target": {
            "configured": False,
            "flag_present": False,
            "matched": None,
        },
        "ignored_output_arg_count": 0,
    }


class _ReadinessChecker:
    def __init__(
        self,
        root: Path,
        generated_roots: list[Path] | None = None,
        expected_macros: dict[str, str | None] | None = None,
        expected_target: str | None = None,
        max_tus: int = 3,
    ) -> None:
        self.root = _resolve_input_path(root)
        self.generated_roots = [
            _resolve_input_path(value, self.root)
            for value in (generated_roots or [])
        ]
        self.expected_macros = dict(expected_macros or {})
        self.expected_target = expected_target
        self.max_tus = max_tus
        self.counts = {
            category: {"present": 0, "missing": 0}
            for category in FILE_CATEGORIES
        }
        self.macro_define_count = 0
        self.macro_undef_count = 0
        self.output_arg_count = 0
        self.failures: set[str] = set()
        self.argument_sources = {"arguments": 0, "command": 0}
        self.command_parse_ok = True
        self.cwd_relative_path_check = True
        self.relative_paths_in_root = True
        self.target_flag_present = False
        self._macro_results: list[bool] = []
        self._target_results: list[bool] = []

    @staticmethod
    def _resolve_path(raw: str, base: Path) -> Path:
        return _resolve_input_path(raw, base)

    def _in_root(self, path: Path) -> bool:
        return path == self.root or self.root in path.parents

    def _under_generated(self, path: Path) -> bool:
        return any(
            path == generated or generated in path.parents
            for generated in self.generated_roots
        )

    def _add(self, category: str, missing: bool) -> None:
        key = "missing" if missing else "present"
        self.counts[category][key] += 1

    def _check_path_input(
        self,
        raw: str,
        base: Path,
        category: str,
        want_dir: bool,
    ) -> Path:
        path = self._resolve_path(raw, base)
        in_root = self._in_root(path)
        if not in_root:
            self.failures.add("path_outside_root")
            self.relative_paths_in_root = False
        exists = path.is_dir() if want_dir else path.is_file()
        self._add(category, missing=not exists)
        if not exists:
            self.failures.add(
                {
                    "source": "source_missing",
                    "compiler": "compiler_missing",
                    "include_dir": "include_dir_missing",
                    "preinclude": "preinclude_missing",
                    "response_file": "response_file_missing",
                    "target_config_input": "target_config_input_missing",
                }.get(category, f"{category}_missing")
            )
        return path

    def _expand_response_files(
        self,
        tokens: list[str],
        cwd: Path,
        stack: tuple[Path, ...] = (),
    ) -> list[str]:
        expanded: list[str] = []
        for token in tokens:
            if not (token.startswith("@") and len(token) > 1):
                expanded.append(token)
                continue
            raw_path = token[1:]
            path = self._resolve_path(raw_path, cwd)
            in_root = self._in_root(path)
            if not in_root:
                self.failures.add("path_outside_root")
                self.relative_paths_in_root = False
            exists = path.is_file()
            self._add("response_file", missing=not exists)
            if not exists:
                self.failures.add("response_file_missing")
                continue
            if not in_root:
                continue
            if len(stack) >= MAX_RESPONSE_DEPTH or path in stack:
                self.failures.add("response_file_cycle")
                continue
            try:
                data = path.read_bytes()
            except OSError:
                self.failures.add("response_file_unreadable")
                continue
            try:
                text = data.decode("utf-8")
            except UnicodeDecodeError:
                self.failures.add("response_file_invalid_utf8")
                continue
            try:
                subtokens = shlex.split(text, posix=True)
            except ValueError:
                self.failures.add("invalid_response_file_parse")
                continue
            expanded.extend(
                self._expand_response_files(
                    subtokens, cwd, stack + (path,)
                )
            )
        return expanded

    def _record_define(self, token: str, defines: dict[str, str]) -> None:
        self.macro_define_count += 1
        if "=" in token:
            name, value = token.split("=", 1)
        else:
            name, value = token, "1"
        if IDENT_RE.match(name):
            defines[name] = value

    def _record_undef(self, token: str, defines: dict[str, str]) -> None:
        self.macro_undef_count += 1
        name = token.split("=", 1)[0]
        if IDENT_RE.match(name):
            defines.pop(name, None)

    def _scan_generated_headers(
        self, source_paths: list[Path], include_dirs: list[Path]
    ) -> None:
        if not self.generated_roots:
            return
        for source in source_paths:
            if not source.is_file() or not self._in_root(source):
                continue
            try:
                size = source.stat().st_size
                if size > MAX_SOURCE_BYTES:
                    continue
                text = source.read_text(encoding="utf-8", errors="replace")
            except OSError:
                continue
            for delimiter, header in INCLUDE_RE.findall(text):
                candidates: list[Path] = []
                if delimiter == '"':
                    candidates.append((source.parent / header).resolve(strict=False))
                candidates.extend(
                    (include_dir / header).resolve(strict=False)
                    for include_dir in include_dirs
                )
                found=next((c for c in candidates if c.is_file()), None)
                if found is not None:
                    if self._under_generated(found):
                        self._add("generated_header", missing=False)
                    continue
                generated_include_dirs = [
                    include_dir
                    for include_dir in include_dirs
                    if self._under_generated(include_dir)
                ]
                if generated_include_dirs:
                    self._add("generated_header", missing=True)
                    self.failures.add("generated_header_missing")

    def _analyze_entry(self, entry: Any) -> None:
        if not isinstance(entry, dict):
            self.failures.add("invalid_entry_schema")
            self.command_parse_ok = False
            return
        directory = entry.get("directory")
        file_field = entry.get("file")
        if not isinstance(directory, str) or not directory.strip():
            self.failures.add("invalid_entry_schema")
            self.cwd_relative_path_check = False
            self.command_parse_ok = False
            return
        if not isinstance(file_field, str) or not file_field.strip():
            self.failures.add("invalid_entry_schema")
            self.command_parse_ok = False
            return
        cwd = self._resolve_path(directory, self.root)
        if not self._in_root(cwd):
            self.failures.add("path_outside_root")
            self.relative_paths_in_root = False
        if not cwd.is_dir():
            self.failures.add("cwd_missing")
            self.cwd_relative_path_check = False
        else:
            if not self._in_root(cwd):
                self.cwd_relative_path_check = False

        raw_arguments = entry.get("arguments")
        raw_command = entry.get("command")
        tokens: list[str]
        if "arguments" in entry:
            if not isinstance(raw_arguments, list) or not all(
                isinstance(token, str) for token in raw_arguments
            ):
                self.failures.add("invalid_entry_schema")
                self.command_parse_ok = False
                return
            tokens = list(raw_arguments)
            self.argument_sources["arguments"] += 1
        elif "command" in entry:
            if not isinstance(raw_command, str) or not raw_command.strip():
                self.failures.add("invalid_entry_schema")
                self.command_parse_ok = False
                return
            try:
                tokens = shlex.split(raw_command, posix=True)
            except ValueError:
                self.failures.add("invalid_command_parse")
                self.command_parse_ok = False
                return
            self.argument_sources["command"] += 1
        else:
            self.failures.add("invalid_entry_schema")
            self.command_parse_ok = False
            return

        tokens = self._expand_response_files(tokens, cwd)
        while tokens and ASSIGN_RE.match(tokens[0]):
            tokens.pop(0)
        if not tokens:
            self.failures.add("compiler_missing")
            self._add("compiler", missing=True)
            return
        compiler = tokens[0]
        rest = tokens[1:]
        if "/" in compiler or "\\" in compiler:
            compiler_path = self._resolve_path(compiler, cwd)
            if not self._in_root(compiler_path):
                self.failures.add("path_outside_root")
                self.relative_paths_in_root = False
            exists = compiler_path.is_file()
            self._add("compiler", missing=not exists)
            if not exists:
                self.failures.add("compiler_missing")
        else:
            exists = shutil.which(compiler) is not None
            self._add("compiler", missing=not exists)
            if not exists:
                self.failures.add("compiler_missing")

        positional: list[str] = []
        include_dirs: list[Path] = []
        defines: dict[str, str] = {}
        targets: list[str] = []
        index = 0

        def next_value(flag: str) -> str | None:
            nonlocal index
            if index + 1 >= len(rest):
                self.failures.add("missing_flag_value")
                index += 1
                return None
            index += 2
            return rest[index - 1]

        while index < len(rest):
            token = rest[index]
            if token == "--":
                positional.extend(rest[index + 1 :])
                break
            if token in ("-D", "-U"):
                value = next_value(token)
                if value is not None:
                    if token == "-D":
                        self._record_define(value, defines)
                    else:
                        self._record_undef(value, defines)
                continue
            if token.startswith("-D") and len(token) > 2:
                self._record_define(token[2:], defines)
                index += 1
                continue
            if token.startswith("-U") and len(token) > 2:
                self._record_undef(token[2:], defines)
                index += 1
                continue
            if token in PATH_FLAGS:
                category = PATH_FLAGS[token]
                value = next_value(token)
                if value is not None:
                    want_dir = category in ("include_dir", "target_config_input")
                    path = self._check_path_input(value, cwd, category, want_dir)
                    if category == "include_dir" and path.is_dir():
                        include_dirs.append(path)
                continue
            joined_handled = False
            for prefix, category in JOINED_PATH_PREFIXES:
                if token.startswith(prefix) and len(token) > len(prefix):
                    value = token[len(prefix) :]
                    want_dir = category in ("include_dir", "target_config_input")
                    path = self._check_path_input(value, cwd, category, want_dir)
                    if category == "include_dir" and path.is_dir():
                        include_dirs.append(path)
                    joined_handled = True
                    break
            if joined_handled:
                index += 1
                continue
            if token in TARGET_FLAGS:
                value = next_value(token)
                if value is not None:
                    targets.append(value)
                    self.target_flag_present = True
                continue
            target_joined = next(
                (
                    prefix
                    for prefix in TARGET_JOINED_PREFIXES
                    if token.startswith(prefix) and len(token) > len(prefix)
                ),
                None,
            )
            if target_joined is not None:
                targets.append(token[len(target_joined) :])
                self.target_flag_present = True
                index += 1
                continue
            if token in OUTPUT_VALUE_FLAGS:
                self.output_arg_count += 1
                next_value(token)
                continue
            if token in IGNORE_NEXT_FLAGS:
                next_value(token)
                continue
            if token.startswith("-"):
                index += 1
                continue
            positional.append(token)
            index += 1

        # The entry's declared TU (`file`) and the unique positional source in
        # the actual arguments/command must agree. Never synthesize a missing
        # compile input from `file` when the command has no source argument.
        declared_source = self._resolve_path(file_field, cwd)
        if not self._in_root(declared_source):
            self.failures.add("path_outside_root")
            self.relative_paths_in_root = False
        declared_exists = declared_source.is_file()
        self._add("source", missing=not declared_exists)
        if not declared_exists:
            self.failures.add("source_missing")
        if len(positional) == 0:
            self.failures.add("source_arg_missing")
        elif len(positional) > 1:
            self.failures.add("source_arg_multiple")
        else:
            arg_source = self._resolve_path(positional[0], cwd)
            if not self._in_root(arg_source):
                self.failures.add("path_outside_root")
                self.relative_paths_in_root = False
            if arg_source != declared_source:
                self.failures.add("declared_source_mismatch")
            if not arg_source.is_file():
                self.failures.add("source_missing")
        source_paths = [declared_source]

        self._scan_generated_headers(source_paths, include_dirs)

        if self.expected_macros:
            matched = True
            for name, expected_value in self.expected_macros.items():
                if name not in defines:
                    self.failures.add("macro_missing")
                    matched = False
                elif expected_value is not None and defines[name] != expected_value:
                    self.failures.add("macro_config_mismatch")
                    matched = False
            self._macro_results.append(matched)

        if self.expected_target is not None:
            matched = True
            if not targets:
                self.failures.add("target_config_missing")
                matched = False
            elif targets[-1] != self.expected_target:
                # The last target option is the effective one; membership in
                # earlier tokens must not mask a later conflicting target.
                self.failures.add("target_config_mismatch")
                matched = False
            self._target_results.append(matched)

    def analyze(self, compdb_path: Path) -> dict[str, Any]:
        result_base: dict[str, Any] = {
            "checker": CHECKER_NAME,
            "entry_count": 0,
            "tu_count": 0,
        }
        raw: Any = None
        loaded = False
        try:
            raw = json.loads(compdb_path.read_text(encoding="utf-8"))
            loaded = True
        except FileNotFoundError:
            self.failures.add("compdb_missing")
        except UnicodeDecodeError:
            self.failures.add("compdb_invalid_utf8")
        except (OSError, ValueError):
            self.failures.add("invalid_compdb_json")
        entries: list[Any] = []
        if loaded:
            if isinstance(raw, list):
                entries = raw
                if not entries:
                    self.failures.add("empty_compdb")
            elif isinstance(raw, dict):
                entries = [raw]
            else:
                # Includes valid JSON `null`: distinguish it from a read/parse
                # failure while still rejecting an invalid database root.
                self.failures.add("invalid_compdb_root")
        # Reject over-limit databases up front without traversing entries.
        if len(entries) > self.max_tus:
            self.failures.add("too_many_tus")
        elif entries:
            for entry in entries:
                try:
                    self._analyze_entry(entry)
                except (ValueError, UnicodeError, OSError, RuntimeError) as error:
                    # Input-driven resolve/stat/encoding/symlink-loop failures
                    # stay sanitized fixed typed blockers (no raw exception or
                    # path text can reach CLI output/stderr).
                    self.failures.add(_classify_input_exception(error))
        result_base["entry_count"] = len(entries)
        result_base["tu_count"] = len(entries)
        macro_configured = bool(self.expected_macros)
        target_configured = self.expected_target is not None
        result_base.update(
            {
                "typed_status": "passed"
                if not self.failures
                else "typed_blocker",
                "failures": sorted(self.failures),
                "argument_sources": self.argument_sources,
                "command_parse_ok": self.command_parse_ok,
                "cwd_relative_path_check": self.cwd_relative_path_check,
                "relative_paths_resolved_from_fixed_root": self.relative_paths_in_root,
                "counts": self.counts,
                "macros": {
                    "define_count": self.macro_define_count,
                    "undef_count": self.macro_undef_count,
                },
                "macro_expectations": {
                    "configured": macro_configured,
                    "matched": (
                        all(self._macro_results)
                        if macro_configured and self._macro_results
                        else None
                    ),
                },
                "target": {
                    "configured": target_configured,
                    "flag_present": self.target_flag_present,
                    "matched": (
                        all(self._target_results)
                        if target_configured and self._target_results
                        else None
                    ),
                },
                "ignored_output_arg_count": self.output_arg_count,
            }
        )
        return result_base


def check_compile_commands(
    compdb_path: Path | str,
    root: Path | str,
    *,
    generated_roots: list[Path | str] | None = None,
    expected_macros: dict[str, str | None] | None = None,
    expected_target: str | None = None,
    max_tus: int = 3,
) -> dict[str, Any]:
    try:
        resolved_root = _resolve_input_path(root)
        resolved_generated = [
            _resolve_input_path(value, resolved_root)
            for value in (generated_roots or [])
        ]
        checker = _ReadinessChecker(
            resolved_root,
            generated_roots=resolved_generated,
            expected_macros=expected_macros,
            expected_target=expected_target,
            max_tus=max_tus,
        )
        return checker.analyze(_resolve_input_path(compdb_path))
    except (ValueError, UnicodeError, OSError, RuntimeError) as error:
        return _failure_only_result([_classify_input_exception(error)])


def _parse_expected_macro(raw: str) -> tuple[str, str | None]:
    if "=" in raw:
        name, value = raw.split("=", 1)
    else:
        name, value = raw, None
    if not IDENT_RE.match(name):
        raise argparse.ArgumentTypeError("expected macro must be NAME or NAME=VALUE")
    return name, value


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Sanitized compile_commands input-closure readiness check"
    )
    parser.add_argument("--compdb", required=True, type=Path)
    parser.add_argument("--root", required=True, type=Path)
    parser.add_argument("--generated-root", action="append", default=[])
    parser.add_argument(
        "--expect-macro",
        action="append",
        default=[],
        type=_parse_expected_macro,
    )
    parser.add_argument("--expect-target")
    parser.add_argument("--max-tus", type=int, default=3)
    args = parser.parse_args(argv)
    try:
        result = check_compile_commands(
            args.compdb,
            args.root,
            generated_roots=args.generated_root,
            expected_macros=dict(args.expect_macro),
            expected_target=args.expect_target,
            max_tus=args.max_tus,
        )
    except (ValueError, UnicodeError, OSError, RuntimeError) as error:
        result = _failure_only_result([_classify_input_exception(error)])
    print(json.dumps(result, sort_keys=True, indent=2))
    return 0 if result["typed_status"] == "passed" else 2


if __name__ == "__main__":
    sys.exit(main())
