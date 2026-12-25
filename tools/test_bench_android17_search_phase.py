#!/usr/bin/env python3
"""Regression/negative-control tests for tools/bench-android17-search-phase.py (#171)."""

from __future__ import annotations

import contextlib
import copy
import hashlib
import importlib.util
import io
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
BENCH = HERE / "bench-android17-search-phase.py"
spec = importlib.util.spec_from_file_location("bench_android17_search_phase", BENCH)
assert spec is not None and spec.loader is not None
B = importlib.util.module_from_spec(spec)
sys.modules["bench_android17_search_phase"] = B
spec.loader.exec_module(B)


def find_probe_binary() -> Path:
    env = os.environ.get("XREF_PROBE_BIN", "")
    candidates: list[Path] = []
    if env:
        candidates.append(Path(env))
    candidates.extend(
        [
            HERE.parent / "target" / "release" / "examples" / "search_phase_probe.exe",
            HERE.parent / "target" / "release" / "examples" / "search_phase_probe",
        ]
    )
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    raise unittest.SkipTest("XREF_PROBE_BIN / target/release/examples/search_phase_probe not found for #171 synthetic tests")


def find_xref_binary() -> Path:
    env = os.environ.get("XREF_BIN", "")
    candidates: list[Path] = []
    if env:
        candidates.append(Path(env))
    candidates.extend(
        [
            HERE.parent / "target" / "release" / "xref.exe",
            HERE.parent / "target" / "release" / "xref",
        ]
    )
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    raise unittest.SkipTest("XREF_BIN / target/release/xref not found for #171 synthetic tests")


def fake_elf(markers: bytes, *, interp: bool = False) -> bytes:
    header = bytearray(64 + 56)
    header[0:4] = b"\x7fELF"
    header[4] = 2
    header[5] = 1
    header[16:18] = (3).to_bytes(2, "little")
    header[18:20] = (62).to_bytes(2, "little")
    header[32:40] = (64).to_bytes(8, "little")
    header[54:56] = (56).to_bytes(2, "little")
    header[56:58] = (1).to_bytes(2, "little")
    header[64 : 64 + 4] = (3 if interp else 1).to_bytes(4, "little")
    return bytes(header) + markers


def fake_index(
    root: Path,
    pin: str = "gen-test",
    *,
    mounts: int = 3,
    scale: tuple[int, int, int] = (103033, 2866954, 19139032),
) -> Path:
    gens = root / "generations" / pin
    gens.mkdir(parents=True)
    (root / "CURRENT").write_text(pin + "\n", encoding="utf-8")
    manifest = {
        "generation": pin,
        "format": 22,
        "files": scale[0],
        "symbols": scale[1],
        "refs": scale[2],
        "workspace_repositories": {
            "kind": "openxref-workspace-repositories",
            "mode": "repo_manifest_mounts",
            "schema_version": 1,
            "repositories": [{"mount": f"m{i}"} for i in range(mounts)],
            "selection": {"selected_mounts": [f"m{i}" for i in range(mounts)]},
        },
    }
    (gens / "manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    (gens / "content.bin").write_bytes(b"immutable")
    return root


def rederive_report(report: dict) -> None:
    report["summary"] = B.build_summary(report["events"])
    controls = report["controls"]
    controls["normal_instrumented_parity_ok"] = all(
        e["normal_instrumented_parity_ok"] is True for e in report["events"]
    )
    controls["oracle_all_ok"] = all(e["oracle_ok"] is True for e in report["events"])
    controls["result_parity_ok"] = all(e["parity_ok"] is True for e in report["events"])
    controls["schedule_interleaved_ok"] = True
    controls["all_runs_bounded"] = B._all_events_bounded(
        report["events"], report["workload"]["probe_timeout_s"]
    )
    controls["phase_sum_within_tolerance_ok"] = B._all_phase_sum_within_tolerance(
        report["events"]
    )
    measurement_valid = all(controls.get(k) is True for k in B.CONTROL_KEYS) and all(
        e["oracle_ok"] is True
        and e["normal_instrumented_parity_ok"] is True
        and e["parity_ok"] is True
        for e in report["events"]
    )
    report["status"] = "passed" if measurement_valid else "failed"


def make_authorized_fixture_from_synthetic(base: dict) -> dict:
    report = copy.deepcopy(base)
    report.pop("fixture")
    report["fixture_kind"] = "authorized_existing_fixed_snapshot"
    labels = B.EXPECTED_LABELS["authorized_existing_fixed_snapshot"]
    report["workload"].update(
        {
            "public_workload_id": labels["public_workload_id"],
            "pin_alias": labels["pin_alias"],
            "mount_aliases": list(labels["mount_aliases"]),
        }
    )
    for side, commit, sha in (
        ("baseline", B.BASELINE_COMMIT, "1" * 64),
        ("candidate", B.CANDIDATE_COMMIT, "2" * 64),
    ):
        report[side].update(
            {
                "code_commit": commit,
                "version": "0.1.0",
                "static_elf": True,
                "musl_release": True,
                "probe_binary_sha256": sha,
                "dirty": "false",
                "index_format": 22,
            }
        )
    report["artifact"] = {
        "reused_existing_immutable_artifact": True,
        "index_rebuilt": False,
        "capture_performed": False,
        "probe_immutable_read_only": True,
        "reader_used_temporary_copy": True,
        "reader_copies_independent": True,
        "reader_copies_realpath_distinct": True,
        "reader_no_shared_hardlinks": True,
        "reader_matches_source_artifact": True,
        "artifact_identity_unchanged": True,
        "full_tree_fingerprint_unchanged": True,
        "no_wal_shm_current_created": True,
        "manifest_mounts_verified": True,
        "reference_report_validated": True,
        "reference_counts_matched": True,
    }
    report["snapshot_aggregate"] = {
        "files": 103033,
        "symbols": 2866954,
        "refs": 19139032,
        "mounts": 3,
    }
    for event in report["events"]:
        if event["class"] == "search_unique":
            cand = 8187 if event["slot"] == 0 else 8194
            hits = 1
            matched = 1
        else:
            cand = 8184
            hits = 0
            matched = 0
        event["counts"].update(
            {
                "candidate_files": cand,
                "scanned_files": cand,
                "content_read_files": cand,
                "content_read_bytes": cand * 4,
                "files_matched": matched,
                "hits_returned": hits,
                "non_ascii_files": 8184,
                "non_ascii_superset_applied": True,
                "full_scan": False,
                "truncated": False,
            }
        )
        event["outcome"] = {
            "complete": True,
            "truncated": False,
            "degraded": False,
            "full_scan": False,
            "hits_returned": hits,
        }
        event["oracle_ok"] = True
        event["normal_instrumented_parity_ok"] = True
        event["parity_ok"] = True
    rederive_report(report)
    return report


def minimal_authorized_config() -> dict:
    labels = B.EXPECTED_LABELS["authorized_existing_fixed_snapshot"]

    def unique(alias: str, q: str, path: str, start_line: int, text: str) -> dict:
        return {
            "alias": alias,
            "opcode": "search_unique",
            "endpoint": "/api/v1/search",
            "params": {"q": q, "limit": 20},
            "oracle": {
                "kind": "search_unique",
                "path": path,
                "start_line": start_line,
                "text_sha256": hashlib.sha256(text.encode("utf-8")).hexdigest(),
                "expected_hits": 1,
                "expected_complete": True,
                "expected_truncated": False,
                "expected_outcome": "success",
            },
        }

    no_hit = {
        "alias": "L03",
        "opcode": "search_no_hit",
        "endpoint": "/api/v1/search",
        "params": {"q": "PRIVATE_SENTINEL_NO_HIT_171", "limit": 20},
        "oracle": {"kind": "search_no_hit", "expected_outcome": "success"},
    }
    file_window = {
        "alias": "L04",
        "opcode": "file_window",
        "endpoint": "/api/v1/file",
        "params": {"path": "src/a.c", "start_line": 1, "end_line": 2},
        "oracle": {"kind": "file_window", "expected_outcome": "success"},
    }
    return {
        "schema": B.B164.CONFIG_SCHEMA,
        "public_workload_id": labels["public_workload_id"],
        "pin_alias": labels["pin_alias"],
        "mount_aliases": list(labels["mount_aliases"]),
        "pin": "gen-fixed-171",
        "wrong_pin": "wrong-pin-171-fixed",
        "light_queries": [
            unique("L01", "PRIVATE_SENTINEL_UNIQUE_ONE", "src/a.c", 0, "alpha line"),
            file_window,
            no_hit,
            unique("L02", "PRIVATE_SENTINEL_UNIQUE_TWO", "src/b.c", 2, "beta line"),
        ],
        "repeats": 3,
        "warmup_passes": 1,
        "light_rounds_per_block": 4,
        "http_timeout_s": 30,
        "phase_timeout_s": 30,
    }


class SearchPhaseAttributionTests(unittest.TestCase):
    report: dict
    private: dict
    probe: Path
    binary: Path
    temp_root: Path
    report_path: Path
    private_path: Path

    @classmethod
    def setUpClass(cls) -> None:
        cls.probe = find_probe_binary()
        cls.binary = find_xref_binary()
        cls.temp_root = Path(tempfile.mkdtemp(prefix="openxref-171-test-"))
        cls.addClassCleanup(shutil.rmtree, cls.temp_root, ignore_errors=True)
        cls.report_path = cls.temp_root / "synthetic-report.json"
        cls.private_path = cls.temp_root / "synthetic-private.json"
        completed = subprocess.run(
            [
                sys.executable,
                str(BENCH),
                "--fixture",
                "synthetic",
                "--baseline-probe",
                str(cls.probe),
                "--candidate-probe",
                str(cls.probe),
                "--binary",
                str(cls.binary),
                "--synthetic-size",
                "12",
                "--out",
                str(cls.report_path),
                "--private-out",
                str(cls.private_path),
            ],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=180,
        )
        if completed.returncode != 0:
            raise AssertionError(
                f"synthetic #171 fixture run failed rc={completed.returncode}: "
                f"stdout={completed.stdout[-3000:]!r} stderr={completed.stderr[-3000:]!r}"
            )
        cls.report = json.loads(cls.report_path.read_text(encoding="utf-8"))
        cls.private = json.loads(cls.private_path.read_text(encoding="utf-8"))

    def test_synthetic_end_to_end_report_verifier_and_privacy(self) -> None:
        report = self.report
        B.validate_public_report(report, require_passed=True)
        self.assertEqual(report["schema"], "openxref-android17-search-phase-attribution-v1")
        self.assertEqual(report["schema_version"], 1)
        self.assertEqual(report["tool"], "tools/bench-android17-search-phase.py")
        self.assertEqual(report["tool_sha256"], B.current_tool_sha256())
        self.assertEqual(report["kind"], KIND := "public-environment-diagnostic")
        self.assertEqual(report["fixture_kind"], "public_synthetic_git_ab")
        self.assertEqual(report["status"], "passed")
        self.assertEqual(report["workload"]["selected_classes"], ["search_no_hit", "search_unique"])
        self.assertEqual(report["workload"]["class_counts"], {"search_no_hit": 1, "search_unique": 2})
        self.assertEqual(
            report["workload"]["query_order"],
            [
                {"class": "search_unique", "slot": 0},
                {"class": "search_unique", "slot": 1},
                {"class": "search_no_hit", "slot": 0},
            ],
        )
        self.assertEqual(report["workload"]["groups"], 3)
        self.assertEqual(report["workload"]["measured_repeats_per_probe"], 3)
        self.assertEqual(report["workload"]["warmup_runs_per_probe"], 1)
        self.assertEqual(report["workload"]["probe_timeout_s"], 180)
        self.assertEqual(report["workload"]["measurement_order"], "normal_then_instrumented")
        self.assertEqual(
            report["workload"]["schedule"],
            [["baseline", "candidate"], ["candidate", "baseline"], ["baseline", "candidate"]],
        )
        self.assertEqual(len(report["events"]), 54)
        self.assertEqual(report["fixture"]["files"], 12)
        self.assertEqual(report["fixture"]["non_ascii_files"], 3)
        self.assertEqual(report["fixture"]["manifest_sha256"], "40c690d69f3c3a8df6d3aaeb5fb43340f314cc2bf0acc65eb5820c08c5e65c21")
        for key in ("single_generation", "original_repo_unchanged", "git_index_unchanged", "index_tree_unchanged", "no_wal_shm_current_created"):
            self.assertTrue(report["fixture"][key], key)
        for event in report["events"]:
            self.assertTrue(event["oracle_ok"])
            self.assertTrue(event["normal_instrumented_parity_ok"])
            self.assertTrue(event["parity_ok"])
            self.assertLessEqual(event["phase_sum_ns"], event["wall_ns"] + B.phase_tolerance_ns(event["wall_ns"]))
            self.assertEqual(event["residual_ns"], event["wall_ns"] - event["phase_sum_ns"])
        unique0 = next(
            e for e in report["events"] if e["side"] == "baseline" and e["class"] == "search_unique" and e["slot"] == 0
        )
        unique1 = next(
            e for e in report["events"] if e["side"] == "baseline" and e["class"] == "search_unique" and e["slot"] == 1
        )
        nohit = next(
            e for e in report["events"] if e["side"] == "baseline" and e["class"] == "search_no_hit"
        )
        # Finite ASCII-unique candidate, Unicode superset candidate, and zero-candidate no-hit.
        self.assertEqual(unique0["counts"]["candidate_files"], 1)
        self.assertFalse(unique0["counts"]["non_ascii_superset_applied"])
        self.assertEqual(unique1["counts"]["candidate_files"], 3)
        self.assertTrue(unique1["counts"]["non_ascii_superset_applied"])
        self.assertEqual(nohit["counts"]["candidate_files"], 0)
        self.assertEqual(nohit["counts"]["scanned_files"], 0)
        self.assertEqual(nohit["counts"]["hits_returned"], 0)
        self.assertFalse(nohit["counts"]["full_scan"])
        for key in ("binary_identity_ok", "probe_identity_bound", "probe_schema_v2_ok", "normal_instrumented_parity_ok", "oracle_all_ok", "result_parity_ok", "schedule_interleaved_ok", "all_runs_bounded", "phase_sum_within_tolerance_ok", "wrong_pin_rejected", "probe_immutable_read_only", "redaction_self_check_ok"):
            self.assertTrue(report["controls"][key], key)
        self.assertTrue(report["redaction"]["self_check_ok"])
        self.assertGreaterEqual(report["redaction"]["private_markers_checked"], 1)

        # Privacy boundary: no private pin/query/path/source/hit/key markers in public JSON.
        public_text = json.dumps(report, ensure_ascii=True, sort_keys=True)
        private = self.private
        self.assertEqual(private["schema"], "openxref-android17-search-phase-attribution-private-evidence-v1")
        self.assertEqual(len(private["invocations"]), 18)
        self.assertTrue(private["pin"])
        for marker in [
            private["pin"],
            private["wrong_pin"],
            str(self.temp_root),
            str(self.probe.resolve()),
            str(self.binary.resolve()),
            "case:yes",
            "ZQX166UNIQUEMARKER",
            "zqx166uniquemarker",
            "kelvin166marker",
            "no_such_171token",
            "127.0.0.1",
            "http://",
            "https://",
        ]:
            self.assertNotIn(marker, public_text, marker)
        for forbidden_key in (
            '"hits":',
            '"query":',
            '"pin":',
            '"path":',
            '"oracle":',
            '"text_sha256":',
            '"hits_sha256":',
            '"start_line":',
            '"start_byte":',
            '"end_line":',
            '"text":',
        ):
            self.assertNotIn(forbidden_key, public_text)
        # Private evidence really holds raw probe stdout/hits/query/pin/oracles.
        first_invocation = private["invocations"][0]
        self.assertIn("raw_stdout", first_invocation)
        parsed_raw = json.loads(first_invocation["raw_stdout"])
        self.assertEqual(parsed_raw["schema"], B.PROBE_SCHEMA)
        self.assertIn("hits", parsed_raw)
        self.assertIn("query", parsed_raw)
        self.assertTrue(private["queries"])
        self.assertTrue(private["queries"][0]["oracle"]["hits"])
        if os.name != "nt":
            self.assertEqual(stat.S_IMODE(self.private_path.stat().st_mode), 0o600)
            self.assertEqual(stat.S_IMODE(self.report_path.stat().st_mode), 0o644)

        verify = subprocess.run(
            [sys.executable, str(BENCH), "--verify-report", str(self.report_path)],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=60,
        )
        self.assertEqual(verify.returncode, 0, verify.stdout + verify.stderr)
        payload = json.loads(verify.stdout)
        self.assertTrue(payload["ok"])
        self.assertEqual(payload["fixture_kind"], "public_synthetic_git_ab")
        self.assertEqual(payload["events"], 54)

    def test_synthetic_wrong_pin_and_original_inputs_unchanged(self) -> None:
        with tempfile.TemporaryDirectory(prefix="openxref-171-wrongpin-") as tmp:
            work = Path(tmp)
            fixture = B.create_synthetic_fixture_and_index(self.binary, work, 6)
            repo = fixture["repo"]
            index_dir = fixture["index_dir"]
            index_before = B.full_tree_fingerprint(index_dir)
            repo_before = B.full_tree_fingerprint(repo)
            git_index = repo / ".git" / "index"
            git_index_before = B.B164.sha256_file(git_index)
            query = B._synthetic_queries(fixture)[0]
            result = B._run_probe_process(
                self.probe,
                index_dir,
                fixture["wrong_pin"],
                query["query"],
                query["limit"],
                1,
                1,
                timeout=60,
            )
            self.assertNotEqual(result.returncode, 0)
            try:
                parsed = json.loads(result.stdout.decode("utf-8", errors="replace"))
            except Exception:
                parsed = None
            self.assertFalse(isinstance(parsed, dict) and parsed.get("schema") == B.PROBE_SCHEMA)
            index_after = B.full_tree_fingerprint(index_dir)
            repo_after = B.full_tree_fingerprint(repo)
            self.assertEqual(B._fingerprint_digest(index_before), B._fingerprint_digest(index_after))
            self.assertEqual(B._fingerprint_digest(repo_before), B._fingerprint_digest(repo_after))
            self.assertEqual(git_index_before, B.B164.sha256_file(git_index))
            self.assertFalse(B._sidecar_or_current_changed(index_before, index_after))
            before_paths = {entry["rel"] for entry in index_before["entries"]}
            after_paths = {entry["rel"] for entry in index_after["entries"]}
            self.assertEqual(before_paths, after_paths)
            for rel in after_paths:
                base = rel.rsplit("/", 1)[-1]
                if base in ("CURRENT", "index.sqlite-wal", "index.sqlite-shm"):
                    pass
            # If a probe wrongly accepts a wrong pin it is a typed failure, never a report.
            fake_ok = subprocess.CompletedProcess(
                [], 0, json.dumps({"schema": B.PROBE_SCHEMA}).encode("utf-8"), b""
            )
            with mock.patch.object(B, "_run_probe_process", return_value=fake_ok):
                with self.assertRaises(B.BenchError) as ctx:
                    B.run_probe_expect_wrong_pin_failure(
                        self.probe, index_dir, fixture["wrong_pin"], query["query"], query["limit"]
                    )
                self.assertEqual(ctx.exception.code, "wrong_pin_control_failed")

    def test_output_guard_private_mode_and_protected_roots(self) -> None:
        with tempfile.TemporaryDirectory(prefix="openxref-171-output-") as tmp:
            root = Path(tmp)
            existing = root / "existing.json"
            existing.write_text("keep-me\n", encoding="utf-8")
            with self.assertRaises(B.BenchError) as ctx:
                B.output_guard(str(existing))
            self.assertEqual(ctx.exception.code, "output_exists")
            self.assertEqual(existing.read_text(encoding="utf-8"), "keep-me\n")
            for bad_text, expected_code in (
                ("-", "bad_arguments"),
                ("", "bad_arguments"),
                (str(root / "missing" / "report.json"), "output_parent_missing"),
                (str(root / "CON"), "output_reserved_name"),
                (str(root / "NUL"), "output_reserved_name"),
                (str(root / "con.txt"), "output_reserved_name"),
                (str(root / "AUX.json"), "output_reserved_name"),
                (str(root / "LPT1"), "output_reserved_name"),
                (str(root / "COM9.log"), "output_reserved_name"),
                (str(root / "NUL "), "output_reserved_name"),
                (str(root / "PRN."), "output_reserved_name"),
            ):
                with self.assertRaises(B.BenchError) as ctx:
                    B.output_guard(bad_text)
                self.assertEqual(ctx.exception.code, expected_code, bad_text)
            for target_name, target_exists in (("dangling.json", False), ("leaf-link.json", True)):
                link = root / target_name
                if target_exists:
                    (root / "target.json").write_text("target\n", encoding="utf-8")
                    target = root / "target.json"
                else:
                    target = root / "no-target.json"
                try:
                    link.symlink_to(target)
                except (OSError, NotImplementedError):
                    continue
                with self.assertRaises(B.BenchError) as ctx:
                    B.output_guard(str(link))
                self.assertEqual(ctx.exception.code, "output_symlink")
                self.assertFalse((root / "no-target.json").exists())
            protected = root / "protected-index"
            protected.mkdir()
            with self.assertRaises(B.BenchError) as ctx:
                B.output_guard(str(protected / "report.json"), [protected])
            self.assertEqual(ctx.exception.code, "output_inside_protected_tree")
            with self.assertRaises(B.BenchError) as ctx:
                B.output_guard(str(HERE.parent / "never-171-output.json"), [HERE.parent])
            self.assertEqual(ctx.exception.code, "output_inside_protected_tree")
            self.assertFalse((HERE.parent / "never-171-output.json").exists())
            with self.assertRaises(B.BenchError) as ctx:
                B.ensure_private_work_dir(str(protected), [protected])
            self.assertEqual(ctx.exception.code, "output_inside_protected_tree")
            # Default temporary work directory whose temp parent is protected is
            # rejected before mkdtemp creates any directory/file.
            protected_tmp = root / "protected-tmp"
            protected_tmp.mkdir()
            with mock.patch.object(B.tempfile, "gettempdir", return_value=str(protected_tmp)), mock.patch.object(
                B.tempfile, "mkdtemp", side_effect=AssertionError("mkdtemp must not be called")
            ):
                with self.assertRaises(B.BenchError) as ctx:
                    B.ensure_private_work_dir(None, [protected_tmp])
                self.assertEqual(ctx.exception.code, "output_inside_protected_tree")
            self.assertEqual(list(protected_tmp.iterdir()), [])

            def fake_mkdtemp(prefix: str) -> str:
                leaked = protected_tmp / "leaked-work-dir"
                leaked.mkdir()
                return str(leaked)

            with mock.patch.object(B.tempfile, "gettempdir", return_value=str(root)), mock.patch.object(
                B.tempfile, "mkdtemp", side_effect=fake_mkdtemp
            ):
                with self.assertRaises(B.BenchError) as ctx:
                    B.ensure_private_work_dir(None, [protected_tmp])
                self.assertEqual(ctx.exception.code, "output_inside_protected_tree")
            self.assertFalse((protected_tmp / "leaked-work-dir").exists())

            modes = []
            real_open = os.open

            def spy_open(path, flags, mode=0o777):
                modes.append(mode)
                return real_open(path, flags, mode)

            out_dir = root / "outputs"
            out_dir.mkdir()
            with mock.patch("os.open", side_effect=spy_open):
                B.write_json_new(out_dir / "private.json", {"p": 1}, private=True)
                B.write_json_new(out_dir / "public.json", {"p": 1}, private=False)
            self.assertEqual(modes, [0o600, 0o644])
            with self.assertRaises(B.BenchError) as ctx:
                B.write_json_new(out_dir / "public.json", {"p": 2})
            self.assertEqual(ctx.exception.code, "output_exists")
            self.assertEqual(json.loads((out_dir / "public.json").read_text(encoding="utf-8")), {"p": 1})
            if os.name != "nt":
                self.assertEqual(stat.S_IMODE((out_dir / "private.json").stat().st_mode), 0o600)
                self.assertEqual(stat.S_IMODE((out_dir / "public.json").stat().st_mode), 0o644)
            # CLI refuses existing output before measurement; --baseline-binary is accepted as index binary alias.
            self.assertEqual(B.parse_args(["--baseline-binary", "x"]).baseline_binary, "x")
            cli_out = root / "already.json"
            cli_out.write_text("keep\n", encoding="utf-8")
            completed = subprocess.run(
                [
                    sys.executable,
                    str(BENCH),
                    "--fixture",
                    "synthetic",
                    "--baseline-probe",
                    str(self.probe),
                    "--candidate-probe",
                    str(self.probe),
                    "--baseline-binary",
                    str(self.binary),
                    "--out",
                    str(cli_out),
                ],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=60,
            )
            self.assertEqual(completed.returncode, 2, completed.stdout + completed.stderr)
            self.assertEqual(json.loads(completed.stdout)["error"]["code"], "output_exists")
            self.assertEqual(cli_out.read_text(encoding="utf-8"), "keep\n")

    def test_probe_elf_musl_provenance_and_identity_validation(self) -> None:
        with tempfile.TemporaryDirectory(prefix="openxref-171-elf-") as tmp:
            root = Path(tmp)
            stage2 = root / "musl-stage2.elf"
            stage2.write_bytes(fake_elf(b"rustc 1.99 libc_start_main_stage2 __libc_start_init __libc_start_main"))
            elf = B.inspect_probe_elf(stage2)
            self.assertTrue(elf["static_elf"])
            self.assertTrue(elf["probe_musl_markers"])
            self.assertFalse(elf["glibc_markers"])
            self.assertTrue(elf["musl_release"])
            self.assertTrue(B.probe_musl_release_ok(stage2))
            literal_musl = root / "musl-literal.elf"
            literal_musl.write_bytes(fake_elf(b"musl libc marker libc_start_main_stage2"))
            self.assertTrue(B.probe_musl_release_ok(literal_musl))
            gnu_bin = root / "gnu-static.elf"
            gnu_bin.write_bytes(fake_elf(b"GNU C Library glibc-2.41 GLIBC_TUNABLES __libc_start_main_impl"))
            gnu_elf = B.inspect_probe_elf(gnu_bin)
            self.assertTrue(gnu_elf["static_elf"])
            self.assertTrue(gnu_elf["glibc_markers"])
            self.assertFalse(gnu_elf["musl_release"])
            self.assertFalse(B.probe_musl_release_ok(gnu_bin))
            gnu_with_musl_word = root / "gnu-with-musl-word.elf"
            gnu_with_musl_word.write_bytes(fake_elf(b"GNU C Library glibc musl-like-string"))
            self.assertFalse(B.probe_musl_release_ok(gnu_with_musl_word))
            interp_bin = root / "dynamic-musl.elf"
            interp_bin.write_bytes(fake_elf(b"musl libc marker libc_start_main_stage2", interp=True))
            self.assertFalse(B.probe_musl_release_ok(interp_bin))
            non_elf = root / "not-elf.exe"
            non_elf.write_bytes(b"MZ this is a PE/script not ELF")
            self.assertFalse(B.probe_musl_release_ok(non_elf))

            actual_sha = B.B164.sha256_file(stage2)
            provenance = {
                "schema": B.PROVENANCE_SCHEMA,
                "code_commit": B.BASELINE_COMMIT,
                "version": "0.1.0",
                "index_format": 22,
                "dirty": "false",
                "target": "x86_64-unknown-linux-musl",
                "profile": "release",
                "cargo_locked": True,
                "binary_sha256": actual_sha,
                "rustc_version": "rustc 1.99.1",
            }
            self.assertEqual(
                B.validate_authorized_provenance_data(provenance, actual_sha, "baseline"),
                provenance,
            )
            for key, value in (
                ("target", "x86_64-unknown-linux-gnu"),
                ("profile", "dev"),
                ("cargo_locked", False),
                ("dirty", "true"),
                ("index_format", 21),
                ("version", "9.9.9"),
                ("binary_sha256", "b" * 64),
                ("code_commit", B.CANDIDATE_COMMIT),
                ("rustc_version", ""),
            ):
                bad = dict(provenance)
                bad[key] = value
                with self.assertRaises(B.BenchError) as ctx:
                    B.validate_authorized_provenance_data(bad, actual_sha, "baseline")
                self.assertEqual(ctx.exception.code, "build_provenance_invalid", key)
            bad = dict(provenance)
            bad["extra"] = 1
            with self.assertRaises(B.BenchError) as ctx:
                B.validate_authorized_provenance_data(bad, actual_sha, "baseline")
            self.assertEqual(ctx.exception.code, "build_provenance_invalid")
            with self.assertRaises(B.BenchError) as ctx:
                B.validate_authorized_provenance_data(provenance, actual_sha, "candidate")
            self.assertEqual(ctx.exception.code, "build_provenance_invalid")

            prov_path = root / "baseline-provenance.json"
            prov_path.write_text(json.dumps(provenance), encoding="utf-8")
            identity = B.read_authorized_probe_identity(
                str(stage2), "baseline", str(prov_path), actual_sha
            )
            self.assertEqual(identity["sha256"], actual_sha)
            self.assertTrue(identity["static_elf"] and identity["musl_release"])
            self.assertEqual(identity["expected_build_info"]["commit"], B.BASELINE_COMMIT)
            with self.assertRaises(B.BenchError) as ctx:
                B.read_authorized_probe_identity(str(stage2), "baseline", "", None)
            self.assertEqual(ctx.exception.code, "build_provenance_missing")
            with self.assertRaises(B.BenchError) as ctx:
                B.read_authorized_probe_identity(str(stage2), "baseline", str(prov_path), "0" * 64)
            self.assertEqual(ctx.exception.code, "binary_identity_mismatch")
            with self.assertRaises(B.BenchError) as ctx:
                B.read_authorized_probe_identity(str(gnu_bin), "baseline", str(prov_path), None)
            self.assertEqual(ctx.exception.code, "binary_identity_mismatch")
            with self.assertRaises(B.BenchError) as ctx:
                B.read_authorized_probe_identity(str(root / "missing"), "baseline", str(prov_path), None)
            self.assertEqual(ctx.exception.code, "binary_not_found")
            # Authorized binary public info must carry exact provenance identity.
            with self.assertRaises(B.BenchError) as ctx:
                B._public_binary_info(identity, provenance, {"version": "0.1.0", "commit": B.CANDIDATE_COMMIT, "dirty": "false", "index_format": 22})
            self.assertEqual(ctx.exception.code, "probe_identity_mismatch")

    def test_relative_probe_path_is_resolved_before_exec(self) -> None:
        rel = os.path.relpath(self.probe, Path.cwd())
        identity = B.read_synthetic_probe_identity(Path(rel), "baseline")
        self.assertTrue(identity["path"].is_absolute())
        self.assertEqual(identity["sha256"], B.B164.sha256_file(self.probe))
        with tempfile.TemporaryDirectory(prefix="openxref-171-rel-") as tmp:
            result = B._run_probe_process(
                Path(rel), Path(tmp), "not-a-pin", "x", 20, 1, 1, timeout=30
            )
        self.assertNotEqual(result.returncode, 0)

    def test_probe_payload_malformed_out_of_order_and_process_errors(self) -> None:
        invocation = self.private["invocations"][0]
        payload = json.loads(invocation["raw_stdout"])
        probe_sha = self.report["baseline"]["probe_binary_sha256"]
        pin = self.private["pin"]
        query = invocation["query"]
        limit = invocation["limit"]
        observation, meta = B.validate_probe_payload(
            payload,
            probe_sha256=probe_sha,
            snapshot=pin,
            query=query,
            limit=limit,
            repeats=3,
            warmup=1,
            expected_build_info=None,
        )
        self.assertEqual(meta["tool"]["commit"], self.report["baseline"]["code_commit"])
        self.assertEqual(observation["repeats"], 3)
        self.assertEqual(len(observation["runs"]), 3)
        expected_tool = dict(payload["tool"])
        B.validate_probe_payload(
            copy.deepcopy(payload),
            probe_sha256=probe_sha,
            snapshot=pin,
            query=query,
            limit=limit,
            repeats=3,
            warmup=1,
            expected_build_info=expected_tool,
        )
        mutations = [
            (lambda p: p.update({"schema": "openxref-search-phase-probe-v1"}), "probe_identity_mismatch"),
            (lambda p: p.pop("hits"), "probe_identity_mismatch"),
            (lambda p: p.update({"extra": 1}), "probe_identity_mismatch"),
            (lambda p: p["tool"].update({"dirty": "true"}), "probe_identity_mismatch"),
            (lambda p: p["tool"].update({"commit": "not-a-commit"}), "probe_identity_mismatch"),
            (lambda p: p["tool"].update({"index_format": 21}), "probe_identity_mismatch"),
            (lambda p: p.update({"probe_binary_sha256": "0" * 64}), "probe_identity_mismatch"),
            (lambda p: p.update({"snapshot_id": "wrong-pin"}), "probe_identity_mismatch"),
            (lambda p: p.update({"query": "other query"}), "probe_identity_mismatch"),
            (lambda p: p.update({"limit": limit + 1}), "probe_identity_mismatch"),
            (lambda p: p.update({"warmup": 2}), "probe_identity_mismatch"),
            (lambda p: p.update({"repeats": 2}), "probe_identity_mismatch"),
            (lambda p: p.update({"hits_sha256": "0" * 64}), "probe_identity_mismatch"),
            (lambda p: p["runs"][0].update({"run": 1}), "probe_identity_mismatch"),
            (lambda p: p["runs"][1].update({"run": 0}), "probe_identity_mismatch"),
            (lambda p: p["runs"][0].update({"wall_ns": 10**15}), "probe_failed"),
            (lambda p: p["runs"][0]["phase_ns"].pop("final_sort_ns"), "oracle_mismatch"),
            (lambda p: p["runs"][0]["phase_ns"].update({"regex_compile_ns": p["runs"][0]["phase_ns"]["regex_compile_ns"] + 10**9}), "phase_counters_inconsistent"),
            (lambda p: p["runs"][0]["counts"].update({"candidate_files": -1}), "probe_identity_mismatch"),
            (lambda p: p.update({"outcome": {"bad": True}}), "probe_failed"),
        ]
        for mutate, expected_code in mutations:
            bad = copy.deepcopy(payload)
            mutate(bad)
            with self.assertRaises(B.BenchError) as ctx:
                B.validate_probe_payload(
                    bad,
                    probe_sha256=probe_sha,
                    snapshot=pin,
                    query=query,
                    limit=limit,
                    repeats=3,
                    warmup=1,
                    expected_build_info=None,
                )
            self.assertEqual(ctx.exception.code, expected_code)
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_probe_payload(
                copy.deepcopy(payload),
                probe_sha256=probe_sha,
                snapshot=pin,
                query=query,
                limit=limit,
                repeats=3,
                warmup=1,
                expected_build_info={**expected_tool, "commit": B.BASELINE_COMMIT},
            )
        self.assertEqual(ctx.exception.code, "probe_identity_mismatch")

        proc = B.subprocess.CompletedProcess
        with mock.patch.object(B.subprocess, "run", return_value=proc([], 0, b"not json", b"")):
            with self.assertRaises(B.BenchError) as ctx:
                B.run_probe_measured(
                    self.probe, probe_sha, Path("."), pin, query, limit,
                    expected_build_info=None, timeout=10,
                )
            self.assertEqual(ctx.exception.code, "probe_failed")
        with mock.patch.object(B.subprocess, "run", return_value=proc([], 7, b"", b"private stderr /secret query")):
            with self.assertRaises(B.BenchError) as ctx:
                B.run_probe_measured(
                    self.probe, probe_sha, Path("."), pin, query, limit,
                    expected_build_info=None, timeout=10,
                )
            self.assertEqual(ctx.exception.code, "probe_failed")
            self.assertNotIn("private stderr", ctx.exception.message)
            self.assertNotIn("/secret", ctx.exception.message)
        with mock.patch.object(
            B.subprocess, "run", side_effect=subprocess.TimeoutExpired("search_phase_probe", 1)
        ):
            with self.assertRaises(B.BenchError) as ctx:
                B.run_probe_measured(
                    self.probe, probe_sha, Path("."), pin, query, limit,
                    expected_build_info=None, timeout=1,
                )
            self.assertEqual(ctx.exception.code, "probe_timeout")

    def test_authorized_config_reference_and_oracle_checks(self) -> None:
        config = minimal_authorized_config()
        selected = B.validate_authorized_workload(config, "gen-fixed-171")
        self.assertEqual(
            [(q["class"], q["slot"]) for q in selected],
            [("search_unique", 0), ("search_no_hit", 0), ("search_unique", 1)],
        )
        self.assertEqual(selected[0]["query"], "PRIVATE_SENTINEL_UNIQUE_ONE")
        self.assertEqual(selected[0]["limit"], 20)
        self.assertEqual(selected[2]["query"], "PRIVATE_SENTINEL_UNIQUE_TWO")
        sentinel = "PRIVATE_SENTINEL_UNIQUE_ONE"
        bad = copy.deepcopy(config)
        bad["pin"] = "other-pin"
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_authorized_workload(bad, "gen-fixed-171")
        self.assertEqual(ctx.exception.code, "pin_mismatch")
        bad = copy.deepcopy(config)
        bad["light_queries"][0]["params"]["mode"] = "x"
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_authorized_workload(bad, "gen-fixed-171")
        self.assertEqual(ctx.exception.code, "probe_unsupported_parameter")
        self.assertNotIn(sentinel, ctx.exception.message)
        bad = copy.deepcopy(config)
        bad["light_queries"][0]["params"]["snapshot_id"] = "gen-fixed-171"
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_authorized_workload(bad, "gen-fixed-171")
        self.assertEqual(ctx.exception.code, "config_invalid")
        self.assertNotIn(sentinel, ctx.exception.message)
        bad = copy.deepcopy(config)
        bad["light_queries"][0]["oracle"]["kind"] = "search_no_hit"
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_authorized_workload(bad, "gen-fixed-171")
        self.assertEqual(ctx.exception.code, "config_invalid")
        self.assertNotIn(sentinel, ctx.exception.message)
        bad = copy.deepcopy(config)
        bad["light_queries"][0]["oracle"]["expected_hits"] = 2
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_authorized_workload(bad, "gen-fixed-171")
        self.assertEqual(ctx.exception.code, "config_invalid")
        bad = copy.deepcopy(config)
        bad["light_queries"][0]["oracle"]["text_sha256"] = "bad"
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_authorized_workload(bad, "gen-fixed-171")
        self.assertEqual(ctx.exception.code, "config_invalid")
        bad = copy.deepcopy(config)
        bad["light_queries"] = [q for q in bad["light_queries"] if q["opcode"] != "search_no_hit"]
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_authorized_workload(bad, "gen-fixed-171")
        self.assertEqual(ctx.exception.code, "config_invalid")
        bad = copy.deepcopy(config)
        bad["public_workload_id"] = "PRIVATE_SENTINEL_WORKLOAD"
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_authorized_workload(bad, "gen-fixed-171")
        self.assertEqual(ctx.exception.code, "config_invalid")
        self.assertNotIn("PRIVATE_SENTINEL_WORKLOAD", ctx.exception.message)

        archived = HERE.parent / "docs" / "data" / "android17-search-ab-169.results.json"
        reference = B.load_reference_counts(str(archived))
        self.assertEqual(reference[("baseline", "search_unique", 0)]["candidate_files"], 8187)
        self.assertEqual(reference[("baseline", "search_unique", 1)]["candidate_files"], 8194)
        self.assertEqual(reference[("baseline", "search_no_hit", 0)]["candidate_files"], 8184)
        self.assertEqual(reference[("candidate", "search_no_hit", 0)]["result_count"], 0)
        with self.assertRaises(B.BenchError) as ctx:
            B.load_reference_counts("")
        self.assertEqual(ctx.exception.code, "reference_report_missing")
        with tempfile.TemporaryDirectory(prefix="openxref-171-ref-") as tmp:
            root = Path(tmp)
            with self.assertRaises(B.BenchError) as ctx:
                B.load_reference_counts(str(root / "missing.json"))
            self.assertEqual(ctx.exception.code, "reference_report_missing")
            invalid = root / "invalid.json"
            invalid.write_text("{not json", encoding="utf-8")
            with self.assertRaises(B.BenchError) as ctx:
                B.load_reference_counts(str(invalid))
            self.assertEqual(ctx.exception.code, "reference_report_invalid")
            tampered = json.loads(archived.read_text(encoding="utf-8"))
            tampered["events"] = [e for e in tampered["events"] if e["class"] != "search_no_hit"]
            invalid_tampered = root / "tampered.json"
            invalid_tampered.write_text(json.dumps(tampered), encoding="utf-8")
            with self.assertRaises(B.BenchError) as ctx:
                B.load_reference_counts(str(invalid_tampered))
            self.assertEqual(ctx.exception.code, "reference_report_invalid")
            self.assertNotIn(str(root), ctx.exception.message)

        text = "alpha line"
        oracle = {
            "kind": "search_unique",
            "path": "src/a.c",
            "start_line": 0,
            "text_sha256": hashlib.sha256(text.encode("utf-8")).hexdigest(),
            "expected_hits": 1,
            "expected_complete": True,
            "expected_truncated": False,
            "expected_outcome": "success",
        }
        q = {"class": "search_unique", "slot": 0, "oracle": oracle}
        counts = {
            "candidate_files": 8187,
            "scanned_files": 8187,
            "content_read_files": 8187,
            "content_read_bytes": 32748,
            "files_matched": 1,
            "hits_returned": 1,
            "non_ascii_files": 8184,
            "non_ascii_superset_applied": True,
            "full_scan": False,
            "truncated": False,
        }
        obs = {
            "hits": [{"path": "src/a.c", "start_line": 0, "text": text}],
            "counters": counts,
            "outcome": {"complete": True, "truncated": False, "next_offset": None, "hits_returned": 1},
        }
        payload = {
            "outcome": {
                "candidate_files": 8187,
                "scanned_files": 8187,
                "files_matched": 1,
                "hits_returned": 1,
                "full_scan": False,
                "truncated": False,
                "degraded": False,
            }
        }
        ref_counts = {
            ("baseline", "search_unique", 0): {
                "candidate_files": 8187,
                "scanned_files": 8187,
                "full_scan": False,
                "result_count": 1,
                "response_complete": True,
                "response_truncated": False,
            }
        }
        aggregate = {"files": 103033, "symbols": 2866954, "refs": 19139032, "mounts": 3}
        self.assertTrue(
            B._authorized_oracle_check(
                q, obs, payload, side="baseline", reference_counts=ref_counts, snapshot_aggregate=aggregate
            )
        )
        # Oracle/reference/frozen constraint rejections.
        cases = []
        bad_obs = copy.deepcopy(obs)
        bad_obs["hits"][0]["path"] = "src/other.c"
        cases.append((bad_obs, copy.deepcopy(payload), copy.deepcopy(ref_counts), "oracle_mismatch"))
        bad_obs = copy.deepcopy(obs)
        bad_obs["hits"][0]["text"] = "different line"
        cases.append((bad_obs, copy.deepcopy(payload), copy.deepcopy(ref_counts), "oracle_mismatch"))
        bad_obs = copy.deepcopy(obs)
        bad_obs["hits"] = []
        cases.append((bad_obs, copy.deepcopy(payload), copy.deepcopy(ref_counts), "oracle_mismatch"))
        bad_obs = copy.deepcopy(obs)
        bad_obs["outcome"]["complete"] = False
        bad_obs["outcome"]["truncated"] = True
        cases.append((bad_obs, copy.deepcopy(payload), copy.deepcopy(ref_counts), "oracle_mismatch"))
        bad_payload = copy.deepcopy(payload)
        bad_payload["outcome"]["degraded"] = True
        cases.append((copy.deepcopy(obs), bad_payload, copy.deepcopy(ref_counts), "oracle_mismatch"))
        bad_ref = copy.deepcopy(ref_counts)
        bad_ref[("baseline", "search_unique", 0)]["candidate_files"] = 8188
        cases.append((copy.deepcopy(obs), copy.deepcopy(payload), bad_ref, "reference_counts_mismatch"))
        bad_ref = copy.deepcopy(ref_counts)
        bad_ref[("baseline", "search_unique", 0)]["result_count"] = 0
        cases.append((copy.deepcopy(obs), copy.deepcopy(payload), bad_ref, "reference_counts_mismatch"))
        bad_obs = copy.deepcopy(obs)
        bad_obs["counters"]["full_scan"] = True
        bad_payload = copy.deepcopy(payload)
        bad_payload["outcome"]["full_scan"] = True
        bad_ref = copy.deepcopy(ref_counts)
        bad_ref[("baseline", "search_unique", 0)]["full_scan"] = True
        cases.append((bad_obs, bad_payload, bad_ref, "oracle_mismatch"))
        bad_obs = copy.deepcopy(obs)
        bad_obs["counters"]["candidate_files"] = 0
        bad_obs["counters"]["scanned_files"] = 0
        bad_payload = copy.deepcopy(payload)
        bad_payload["outcome"]["candidate_files"] = 0
        bad_payload["outcome"]["scanned_files"] = 0
        bad_ref = copy.deepcopy(ref_counts)
        bad_ref[("baseline", "search_unique", 0)]["candidate_files"] = 0
        bad_ref[("baseline", "search_unique", 0)]["scanned_files"] = 0
        cases.append((bad_obs, bad_payload, bad_ref, "oracle_mismatch"))
        bad_obs = copy.deepcopy(obs)
        bad_obs["counters"]["scanned_files"] = 8186
        bad_payload = copy.deepcopy(payload)
        bad_payload["outcome"]["scanned_files"] = 8186
        bad_ref = copy.deepcopy(ref_counts)
        bad_ref[("baseline", "search_unique", 0)]["scanned_files"] = 8186
        cases.append((bad_obs, bad_payload, bad_ref, "oracle_mismatch"))
        for obs_case, payload_case, ref_case, expected_code in cases:
            with self.assertRaises(B.BenchError) as ctx:
                B._authorized_oracle_check(
                    q,
                    obs_case,
                    payload_case,
                    side="baseline",
                    reference_counts=ref_case,
                    snapshot_aggregate=aggregate,
                )
            self.assertEqual(ctx.exception.code, expected_code)

    def test_full_tree_fingerprint_layout_and_manifest_protections(self) -> None:
        with tempfile.TemporaryDirectory(prefix="openxref-171-fp-") as tmp:
            root = Path(tmp)
            source = fake_index(root / "source", "gen-t", mounts=3)
            base = fake_index(root / "base", "gen-t", mounts=3)
            cand = fake_index(root / "cand", "gen-t", mounts=3)
            fp_source = B.full_tree_fingerprint(source)
            fp_base = B.full_tree_fingerprint(base)
            fp_cand = B.full_tree_fingerprint(cand)
            self.assertEqual(B._fingerprint_digest(fp_source), B._fingerprint_digest(fp_base))
            self.assertEqual(B._fingerprint_digest(fp_source), B._fingerprint_digest(fp_cand))
            self.assertFalse(B._sidecar_or_current_changed(fp_source, fp_base))
            # New sqlite-shm/wal or changed CURRENT is detected and changes full-tree fingerprint.
            (base / "generations" / "gen-t" / "index.sqlite-shm").write_bytes(b"shm")
            fp_base_shm = B.full_tree_fingerprint(base)
            self.assertNotEqual(B._fingerprint_digest(fp_source), B._fingerprint_digest(fp_base_shm))
            self.assertTrue(B._sidecar_or_current_changed(fp_source, fp_base_shm))
            (base / "generations" / "gen-t" / "index.sqlite-shm").unlink()
            (cand / "generations" / "gen-t" / "index.sqlite-wal").write_bytes(b"wal")
            fp_cand_wal = B.full_tree_fingerprint(cand)
            self.assertTrue(B._sidecar_or_current_changed(fp_source, fp_cand_wal))
            (cand / "generations" / "gen-t" / "index.sqlite-wal").unlink()
            (source / "CURRENT").write_text("gen-other\n", encoding="utf-8")
            fp_source_current = B.full_tree_fingerprint(source)
            self.assertTrue(B._sidecar_or_current_changed(fp_source, fp_source_current))
            (source / "CURRENT").write_text("gen-t\n", encoding="utf-8")
            self.assertEqual(B._fingerprint_digest(fp_source), B._fingerprint_digest(B.full_tree_fingerprint(source)))
            # Modified/added/deleted file detection.
            (base / "generations" / "gen-t" / "content.bin").write_bytes(b"changed")
            self.assertNotEqual(B._fingerprint_digest(fp_base), B._fingerprint_digest(B.full_tree_fingerprint(base)))
            (base / "generations" / "gen-t" / "content.bin").write_bytes(b"immutable")
            (base / "extra.bin").write_bytes(b"x")
            self.assertNotEqual(B._fingerprint_digest(fp_base), B._fingerprint_digest(B.full_tree_fingerprint(base)))
            (base / "extra.bin").unlink()
            self.assertEqual(B._fingerprint_digest(fp_base), B._fingerprint_digest(B.full_tree_fingerprint(base)))
            # Symlinked file is rejected by full-tree fingerprint/layout checks.
            link = base / "generations" / "gen-t" / "link.bin"
            try:
                link.symlink_to(base / "generations" / "gen-t" / "content.bin")
            except (OSError, NotImplementedError):
                link = None
            if link is not None:
                with self.assertRaises(B.BenchError) as ctx:
                    B.full_tree_fingerprint(base)
                self.assertEqual(ctx.exception.code, "reader_not_independent")
                link.unlink()
            # Reader layout and manifest observations used by authorized preflight.
            layout = B.B169._validate_reader_layout(source, {"baseline": base, "candidate": cand})
            self.assertTrue(layout["reader_copies_independent"])
            manifest = B.B169._manifest_identity(source, "gen-t")
            self.assertEqual(manifest["mounts"], 3)
            self.assertEqual({k: manifest[k] for k in B.AUTHORIZED_SNAPSHOT_FIXED_SCALE}, B.AUTHORIZED_SNAPSHOT_FIXED_SCALE)
            bad_manifest = fake_index(root / "badman", "gen-t", mounts=3)
            mp = bad_manifest / "generations" / "gen-t" / "manifest.json"
            data = json.loads(mp.read_text(encoding="utf-8"))
            data["workspace_repositories"]["selection"]["selected_mounts"] = ["m0"]
            mp.write_text(json.dumps(data), encoding="utf-8")
            with self.assertRaises(B.BenchError) as ctx:
                B.B169._manifest_identity(bad_manifest, "gen-t")
            self.assertEqual(ctx.exception.code, "artifact_aggregate_mismatch")

    def test_validator_tampering_allowlist_privacy_and_tolerance(self) -> None:
        base = self.report
        B.validate_public_report(base, require_passed=True)

        def expect_reject(report: dict, label: str) -> B.BenchError:
            with self.assertRaises(B.BenchError, msg=label) as ctx:
                B.validate_public_report(report, require_passed=True)
            return ctx.exception

        mutations = []
        mutations.append(("tool sha zeros", lambda r: r.update({"tool_sha256": "0" * 64})))
        mutations.append(("old schema", lambda r: r.update({"schema": "openxref-android17-search-phase-attribution-v0"})))
        mutations.append(("schema version", lambda r: r.update({"schema_version": 2})))
        mutations.append(("extra top field", lambda r: r.update({"extra_field": True})))
        mutations.append(("extra event field", lambda r: r["events"][0].update({"extra": 1})))
        mutations.append(("extra nested phase", lambda r: r["events"][0]["phase_ns"].update({"other_ns": 0})))
        mutations.append(("phase sum wrong", lambda r: r["events"][0].update({"phase_sum_ns": r["events"][0]["phase_sum_ns"] + 1})))
        mutations.append(("residual wrong", lambda r: r["events"][0].update({"residual_ns": r["events"][0]["residual_ns"] + 1})))
        mutations.append(("phase field bool", lambda r: r["events"][0]["phase_ns"].update({"final_sort_ns": True})))
        mutations.append(("observer overhead", lambda r: r["summary"]["baseline"]["search_unique"]["observer_overhead"].update({"delta_p50_ns": 123})))
        mutations.append(("summary wall", lambda r: r["summary"]["baseline"]["search_unique"]["wall_ns"].update({"p50": 1})))
        mutations.append(("summary phase", lambda r: r["summary"]["baseline"]["search_unique"]["phase_ns"]["regex_compile_ns"].update({"p50": 1})))
        mutations.append(("comparison delta", lambda r: r["summary"]["comparison"]["search_unique"].update({"wall_ns": {"bad": 1}})))
        mutations.append(("parity summary", lambda r: r["summary"]["parity"]["by_class"].update({"search_unique": False})))
        mutations.append(("controls flip", lambda r: r["controls"].update({"oracle_all_ok": False})))
        mutations.append(("status failed", lambda r: r.update({"status": "failed"})))
        mutations.append(("limitations changed", lambda r: r.update({"limitations": ["changed"]})))
        mutations.append(("redaction false", lambda r: r["redaction"].update({"self_check_ok": False})))
        mutations.append(("redaction count", lambda r: r["redaction"].update({"private_markers_checked": 0})))
        mutations.append(("fixture flag", lambda r: r["fixture"].update({"no_wal_shm_current_created": False})))
        mutations.append(("fixture manifest", lambda r: r["fixture"].update({"manifest_sha256": "0" * 64})))
        mutations.append(("binary dirty", lambda r: r["baseline"].update({"dirty": "true"})))
        mutations.append(("binary format", lambda r: r["baseline"].update({"index_format": 21})))
        mutations.append(("binary musl w/o static", lambda r: r["baseline"].update({"static_elf": False, "musl_release": True})))
        mutations.append(("binary version empty", lambda r: r["candidate"].update({"version": ""})))
        mutations.append(("binary probe schema", lambda r: r["baseline"].update({"probe_schema": "other"})))
        mutations.append(("workload schedule", lambda r: r["workload"].update({"schedule": [["candidate", "baseline"], ["baseline", "candidate"], ["baseline", "candidate"]]})))
        mutations.append(("workload labels", lambda r: r["workload"].update({"public_workload_id": "other"})))
        mutations.append(("workload query order", lambda r: r["workload"].update({"query_order": [{"class": "search_unique", "slot": 1}, {"class": "search_unique", "slot": 0}, {"class": "search_no_hit", "slot": 0}]})))
        mutations.append(("workload measurement order", lambda r: r["workload"].update({"measurement_order": "other_order"})))
        mutations.append(("summary baseline swap", lambda r: r["summary"].update({"baseline": copy.deepcopy(r["summary"]["candidate"])})))

        def swap_labels(r: dict) -> None:
            r["baseline"], r["candidate"] = r["candidate"], r["baseline"]
            for event in r["events"]:
                event["side"] = "candidate" if event["side"] == "baseline" else "baseline"
            rederive_report(r)

        mutations.append(("full baseline/candidate label swap", swap_labels))
        mutations.append(("event sequence", lambda r: r["events"][1].update({"sequence": 7})))
        mutations.append(("event side", lambda r: r["events"][0].update({"side": "candidate"})))
        mutations.append(("event repeat", lambda r: r["events"][0].update({"repeat": 2})))
        mutations.append(("event wall huge", lambda r: r["events"][0].update({"wall_ns": B.MAX_DURATION_NS + 1})))
        mutations.append(("event wall > timeout", lambda r: r["events"][0].update({"wall_ns": B.MAX_RUN_NS + 1})))
        mutations.append(("event counts negative", lambda r: r["events"][0]["counts"].update({"candidate_files": -1})))
        mutations.append(("event counts extra", lambda r: r["events"][0]["counts"].update({"extra": 1})))
        mutations.append(("event outcome flag", lambda r: r["events"][0]["outcome"].update({"truncated": True})))
        mutations.append(("event parity false", lambda r: r["events"][0].update({"parity_ok": False})))
        mutations.append(("event normal parity false", lambda r: r["events"][0].update({"normal_instrumented_parity_ok": False})))
        mutations.append(("event oracle false", lambda r: r["events"][0].update({"oracle_ok": False})))
        for label, mutate in mutations:
            bad = copy.deepcopy(base)
            mutate(bad)
            expect_reject(bad, label)

        # Re-derived summaries/controls still reject normal-parity false (old/new).
        bad = copy.deepcopy(base)
        bad["events"][0]["normal_instrumented_parity_ok"] = False
        rederive_report(bad)
        expect_reject(bad, "recomputed normal parity false")

        # Privacy sentinel in extra key cannot be echoed in error text.
        sentinel = "PRIVATE_SENTINEL_171_REPORT_DO_NOT_ECHO"
        bad = copy.deepcopy(base)
        bad[sentinel] = sentinel
        err = expect_reject(bad, "privacy sentinel top key")
        self.assertEqual(err.code, "report_allowlist_violation")
        self.assertNotIn(sentinel, err.message)
        bad = copy.deepcopy(base)
        bad["events"][0][sentinel] = sentinel
        err = expect_reject(bad, "privacy sentinel nested key")
        self.assertEqual(err.code, "report_allowlist_violation")
        self.assertNotIn(sentinel, err.message)
        bad = copy.deepcopy(base)
        bad["limitations"] = [sentinel]
        err = expect_reject(bad, "privacy sentinel in limitations")
        self.assertEqual(err.code, "report_consistency_violation")
        self.assertNotIn(sentinel, err.message)
        bad = copy.deepcopy(base)
        bad["environment"]["python"] = sentinel
        err = expect_reject(bad, "privacy sentinel in environment")
        self.assertEqual(err.code, "report_schema_invalid")
        self.assertNotIn(sentinel, err.message)
        bad = copy.deepcopy(base)
        bad["baseline"]["version"] = sentinel
        err = expect_reject(bad, "privacy sentinel in synthetic version")
        self.assertEqual(err.code, "report_schema_invalid")
        self.assertNotIn(sentinel, err.message)

        # Phase sum tolerance boundary: exact wall + tolerance is accepted as
        # jitter residual; one nanosecond beyond is rejected.
        good = copy.deepcopy(base)
        event = good["events"][0]
        wall = event["wall_ns"]
        tolerance = B.phase_tolerance_ns(wall)
        self.assertEqual(tolerance, max(1000, wall // 1000))
        for field in B.PHASE_FIELDS:
            event["phase_ns"][field] = 0
        event["phase_ns"]["regex_compile_ns"] = wall + tolerance
        event["phase_sum_ns"] = wall + tolerance
        event["residual_ns"] = -tolerance
        rederive_report(good)
        B.validate_public_report(good, require_passed=True)
        bad = copy.deepcopy(good)
        bad["events"][0]["phase_ns"]["regex_compile_ns"] += 1
        bad["events"][0]["phase_sum_ns"] += 1
        bad["events"][0]["residual_ns"] -= 1
        rederive_report(bad)
        err = expect_reject(bad, "phase tolerance overflow")
        self.assertEqual(err.code, "report_consistency_violation")

        # Bound > timeout but <= 24h is structurally bounded yet fails all_runs_bounded;
        # even with recomputed controls/status it cannot pass require_passed.
        bad = copy.deepcopy(base)
        bad["events"][0]["wall_ns"] = B.MAX_RUN_NS + 1
        rederive_report(bad)
        self.assertEqual(bad["status"], "failed")
        expect_reject(bad, "wall over probe timeout")

    def test_validator_synthetic_and_authorized_frozen_class_constraints(self) -> None:
        base = self.report
        # Synthetic: both-side result count tampering with recomputed summaries still rejected.
        for label, cls, hits_value, expected_text in (
            ("synthetic unique hits=0", "search_unique", 0, "search_unique result_count must be 1"),
            ("synthetic nohit hits=1", "search_no_hit", 1, "search_no_hit result_count must be 0"),
        ):
            bad = copy.deepcopy(base)
            for event in bad["events"]:
                if event["class"] == cls:
                    event["counts"]["hits_returned"] = hits_value
                    event["outcome"]["hits_returned"] = hits_value
            rederive_report(bad)
            with self.assertRaises(B.BenchError) as ctx:
                B.validate_public_report(bad, require_passed=True)
            self.assertIn(expected_text, ctx.exception.message, label)
        # Synthetic scanned_files > candidate_files both sides rejected.
        bad = copy.deepcopy(base)
        for event in bad["events"]:
            event["counts"]["scanned_files"] = event["counts"]["candidate_files"] + 1
        rederive_report(bad)
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_public_report(bad, require_passed=True)
        self.assertEqual(ctx.exception.code, "report_consistency_violation")

        # Authorized transformed public fixture validates; authorized-only
        # finite-candidate constraints then reject both-side tampering.
        authorized = make_authorized_fixture_from_synthetic(base)
        B.validate_public_report(authorized, require_passed=True)
        for label, mutate, expected_text in (
            (
                "authorized unique result count 0",
                lambda e: (
                    e["counts"].update({"hits_returned": 0}),
                    e["outcome"].update({"hits_returned": 0}),
                ),
                "search_unique result_count must be 1",
            ),
            (
                "authorized no_hit result count 1",
                lambda e: (
                    e["counts"].update({"hits_returned": 1, "files_matched": 1}),
                    e["outcome"].update({"hits_returned": 1}),
                ),
                "search_no_hit result_count must be 0",
            ),
            (
                "authorized full_scan true",
                lambda e: (
                    e["counts"].update({"full_scan": True}),
                    e["outcome"].update({"full_scan": True}),
                    e["counts"].update({"candidate_files": 103033, "scanned_files": 103033, "content_read_files": 103033}),
                ),
                "must not be full_scan",
            ),
            (
                "authorized candidate zero",
                lambda e: (
                    e["counts"].update({"candidate_files": 0, "scanned_files": 0, "content_read_files": 0, "content_read_bytes": 0, "files_matched": 0}),
                    e["outcome"].update({"hits_returned": 0}),
                    e["counts"].update({"hits_returned": 0}),
                ),
                "search_unique result_count must be 1",
            ),
            (
                "authorized scanned != candidate",
                lambda e: e["counts"].update({"scanned_files": e["counts"]["candidate_files"] - 1, "content_read_files": e["counts"]["candidate_files"] - 1}),
                "scanned_files must equal candidate_files",
            ),
        ):
            bad = copy.deepcopy(authorized)
            cls = "search_unique" if "unique" in label or "full_scan" in label else "search_no_hit"
            if "full_scan" in label:
                selected = [e for e in bad["events"] if e["class"] == "search_unique" and e["slot"] == 0]
            elif "scanned != candidate" in label:
                selected = [e for e in bad["events"] if e["class"] == "search_unique" and e["slot"] == 0]
            elif "no_hit" in label:
                selected = [e for e in bad["events"] if e["class"] == "search_no_hit"]
            else:
                selected = [e for e in bad["events"] if e["class"] == "search_unique" and e["slot"] == 0]
            for event in selected:
                mutate(event)
            rederive_report(bad)
            with self.assertRaises(B.BenchError) as ctx:
                B.validate_public_report(bad, require_passed=True)
            self.assertIn(expected_text, ctx.exception.message, label)
        # Authorized candidate_files zero for no-hit with valid constraints gets candidate>0.
        bad = copy.deepcopy(authorized)
        for event in bad["events"]:
            if event["class"] == "search_no_hit":
                event["counts"].update({"candidate_files": 0, "scanned_files": 0, "content_read_files": 0, "content_read_bytes": 0})
        rederive_report(bad)
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_public_report(bad, require_passed=True)
        self.assertIn("candidate_files must be positive", ctx.exception.message)

        for label, mutate in (
            ("artifact flag false", lambda r: r["artifact"].update({"artifact_identity_unchanged": False})),  # noqa: E501
            ("artifact index rebuilt", lambda r: r["artifact"].update({"index_rebuilt": True})),
            ("artifact reference false", lambda r: r["artifact"].update({"reference_counts_matched": False})),
            ("snapshot mounts", lambda r: r["snapshot_aggregate"].update({"mounts": 2})),
            ("snapshot scale", lambda r: r["snapshot_aggregate"].update({"files": 103032})),
            ("authorized baseline commit", lambda r: r["baseline"].update({"code_commit": B.CANDIDATE_COMMIT})),
            ("authorized version", lambda r: r["baseline"].update({"version": "9.9.9"})),
            ("authorized static gnu", lambda r: r["baseline"].update({"musl_release": False})),
            ("authorized fixture extra", lambda r: r.update({"fixture": {"synthetic_public": True}})),
        ):
            bad = copy.deepcopy(authorized)
            mutate(bad)
            with self.assertRaises(B.BenchError, msg=label):
                B.validate_public_report(bad, require_passed=True)
        # Synthetic fixture without authorized extra artifact validates; wrong schema/old archive rejected.
        bad = copy.deepcopy(base)
        bad["schema"] = "openxref-android17-search-ab-v1"
        with self.assertRaises(B.BenchError):
            B.validate_public_report(bad, require_passed=True)

    def test_offline_verifier_binds_frozen_169_and_exact_legacy_digest(self) -> None:
        archived_path = HERE.parent / "docs" / "data" / "android17-search-phase-attribution-171.results.json"
        reference_path = HERE.parent / "docs" / "data" / "android17-search-ab-169.results.json"
        archived_bytes = archived_path.read_bytes()
        self.assertEqual(hashlib.sha256(archived_bytes).hexdigest(), B.SOURCE_171_SHA256)
        self.assertEqual(
            hashlib.sha256(reference_path.read_bytes()).hexdigest(),
            B.REFERENCE_169_SHA256,
        )
        original = json.loads(archived_bytes.decode("utf-8"))
        self.assertEqual(original["tool_sha256"], B.LEGACY_TOOL_SHA256)
        B.validate_public_report(original, require_passed=True)
        verify = subprocess.run(
            [sys.executable, str(BENCH), "--verify-report", str(archived_path)],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=60,
        )
        self.assertEqual(verify.returncode, 0, verify.stdout + verify.stderr)
        payload = json.loads(verify.stdout)
        self.assertTrue(payload["ok"])
        self.assertEqual(payload["events"], 54)
        self.assertEqual(payload["fixture_kind"], "authorized_existing_fixed_snapshot")

        def expect_reject(report: dict, label: str, *, ref_path=None) -> B.BenchError:
            with self.assertRaises(B.BenchError, msg=label) as ctx:
                B.validate_public_report(
                    report, require_passed=True, reference_report_path=ref_path
                )
            return ctx.exception

        # Symmetric +1 forgery of all 18 search_no_hit events with rebuilt summaries/status.
        bad = copy.deepcopy(original)
        for event in bad["events"]:
            if event["class"] == "search_no_hit":
                for field in ("candidate_files", "scanned_files", "content_read_files"):
                    event["counts"][field] += 1
        rederive_report(bad)
        err = expect_reject(bad, "symmetric +1 no-hit forgery")
        self.assertEqual(err.code, "report_consistency_violation")

        # Per-slot/per-side absolute count mismatch with rebuilt summaries/status.
        for side, cls, slot, delta in (
            ("baseline", "search_unique", 0, 1),
            ("candidate", "search_unique", 1, -1),
            ("baseline", "search_no_hit", 0, 1),
        ):
            bad = copy.deepcopy(original)
            for event in bad["events"]:
                if event["side"] == side and event["class"] == cls and event["slot"] == slot:
                    for field in ("candidate_files", "scanned_files", "content_read_files"):
                        event["counts"][field] += delta
            rederive_report(bad)
            expect_reject(bad, f"per slot/side count mismatch {side}:{cls}:{slot}")

        # Read_files semantics: content_read_files must equal candidate/scanned and #169 counts.
        bad = copy.deepcopy(original)
        for event in bad["events"]:
            if event["class"] == "search_unique" and event["slot"] == 0:
                event["counts"]["content_read_files"] -= 1
        rederive_report(bad)
        err = expect_reject(bad, "content_read_files != scanned_files")
        self.assertIn("read_files", err.message)
        bad = copy.deepcopy(original)
        for event in bad["events"]:
            if event["class"] == "search_unique" and event["slot"] == 0:
                event["counts"]["content_read_bytes"] = 0
        rederive_report(bad)
        err = expect_reject(bad, "content_read_bytes zero with read files")
        self.assertIn("content_read_bytes", err.message)
        bad = copy.deepcopy(original)
        for event in bad["events"]:
            event["counts"]["non_ascii_files"] = 8183
        rederive_report(bad)
        err = expect_reject(bad, "non_ascii_files mismatch")
        self.assertIn("non_ascii_files", err.message)
        bad = copy.deepcopy(original)
        for event in bad["events"]:
            event["counts"]["non_ascii_superset_applied"] = False
        rederive_report(bad)
        expect_reject(bad, "non_ascii_superset_applied false")

        # Wrong/zero/unknown/loose legacy tool digest all rejected; exact legacy accepted above.
        for label, digest in (
            ("zero digest", "0" * 64),
            ("unknown digest", "a" * 64),
            ("loose legacy digest", B.LEGACY_TOOL_SHA256[:-1] + ("1" if B.LEGACY_TOOL_SHA256[-1] != "1" else "2")),
            ("uppercase legacy digest", B.LEGACY_TOOL_SHA256.upper()),
        ):
            bad = copy.deepcopy(original)
            bad["tool_sha256"] = digest
            expect_reject(bad, label)
        # Exact legacy digest is not accepted for a synthetic report.
        bad = copy.deepcopy(self.report)
        bad["tool_sha256"] = B.LEGACY_TOOL_SHA256
        expect_reject(bad, "legacy digest on synthetic report")

        # Legacy digest is only accepted for the exact archived #171 bytes;
        # a payload that otherwise passes phase/parity/summary checks but
        # mutates archived fields while keeping the old tool digest is rejected.
        forged_legacy = copy.deepcopy(original)
        for event in forged_legacy["events"]:
            if event["class"] == "search_no_hit":
                event["counts"]["content_read_bytes"] += 1000
                event["phase_ns"]["candidate_order_ns"] += 1000
                event["phase_sum_ns"] += 1000
                event["wall_ns"] += 1000
        rederive_report(forged_legacy)
        self.assertEqual(forged_legacy["tool_sha256"], B.LEGACY_TOOL_SHA256)
        err = expect_reject(forged_legacy, "legacy digest mutated archived payload")
        self.assertEqual(err.code, "report_consistency_violation")
        self.assertIn("legacy tool_sha256", err.message)
        with tempfile.TemporaryDirectory(prefix="openxref-171-legacy-") as tmp:
            forged_path = Path(tmp) / "forged-legacy.json"
            forged_path.write_text(
                json.dumps(forged_legacy, ensure_ascii=False, indent=2) + "\n",
                encoding="utf-8",
            )
            proc = subprocess.run(
                [sys.executable, str(BENCH), "--verify-report", str(forged_path)],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=60,
            )
            self.assertNotEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            self.assertFalse(json.loads(proc.stdout)["ok"])

        # Wrong #169 archive hash with semantically identical JSON bytes rejected.
        with tempfile.TemporaryDirectory(prefix="openxref-171-refhash-") as tmp:
            tampered_ref = Path(tmp) / "tampered-169.json"
            tampered_ref.write_bytes(reference_path.read_bytes() + b"\n")
            self.assertNotEqual(
                hashlib.sha256(tampered_ref.read_bytes()).hexdigest(),
                B.REFERENCE_169_SHA256,
            )
            with self.assertRaises(B.BenchError) as ctx:
                B.load_reference_counts(str(tampered_ref))
            self.assertEqual(ctx.exception.code, "reference_report_invalid")
            err = expect_reject(
                copy.deepcopy(original),
                "wrong #169 archive explicit path",
                ref_path=tampered_ref,
            )
            self.assertEqual(err.code, "reference_report_invalid")
            with mock.patch.object(B, "FROZEN_REFERENCE_169_PATH", tampered_ref):
                err = expect_reject(copy.deepcopy(original), "wrong #169 archive default path")
                self.assertEqual(err.code, "reference_report_invalid")

        # Synthetic verification does not need the #169 archive.
        with mock.patch.object(B, "FROZEN_REFERENCE_169_PATH", Path("missing-169-archive.json")):
            B.validate_public_report(self.report, require_passed=True)

    def test_group_deltas_derived_report_and_tamper_controls(self) -> None:
        derived_path = (
            HERE.parent
            / "docs"
            / "data"
            / "android17-search-phase-attribution-171.group-deltas.json"
        )
        self.assertTrue(derived_path.is_file())
        derived = json.loads(derived_path.read_text(encoding="utf-8"))
        B.validate_group_deltas_report(derived)
        self.assertEqual(derived["schema"], B.GROUP_DELTAS_SCHEMA)
        self.assertEqual(derived["tool_sha256"], B.current_tool_sha256())
        self.assertEqual(derived["source_report"]["sha256"], B.SOURCE_171_SHA256)
        self.assertEqual(derived["source_report"]["tool_sha256"], B.LEGACY_TOOL_SHA256)
        self.assertEqual(derived["reference_report"]["sha256"], B.REFERENCE_169_SHA256)
        self.assertEqual(derived["source_report"]["events"], 54)
        unique_groups = derived["by_class"]["search_unique"]["groups"]
        nohit_groups = derived["by_class"]["search_no_hit"]["groups"]
        self.assertEqual(derived["by_class"]["search_unique"]["pairs_total"], 18)
        self.assertEqual(derived["by_class"]["search_no_hit"]["pairs_total"], 9)
        self.assertEqual(
            [unique_groups[str(g)]["metrics"]["wall_ns"]["paired_median_delta_ns"] for g in range(3)],
            [6131238.5, 11731944, 7178655.5],
        )
        self.assertEqual(
            [nohit_groups[str(g)]["metrics"]["wall_ns"]["paired_median_delta_ns"] for g in range(3)],
            [10983114, 6876272, 10351186],
        )
        self.assertEqual(
            [
                unique_groups[str(g)]["metrics"]["phase_ns"]["candidate_order_ns"]["paired_median_delta_ns"]
                for g in range(3)
            ],
            [-8630490, -8339678.5, -8455880],
        )
        self.assertEqual(
            [
                nohit_groups[str(g)]["metrics"]["phase_ns"]["content_read_ns"]["paired_median_delta_ns"]
                for g in range(3)
            ],
            [18894298, 15610354, 18335164],
        )
        self.assertEqual(
            sum(
                unique_groups[str(g)]["metrics"]["wall_ns"]["delta_positive_pairs"]
                for g in range(3)
            ),
            18,
        )
        self.assertEqual(
            sum(
                nohit_groups[str(g)]["metrics"]["wall_ns"]["delta_positive_pairs"]
                for g in range(3)
            ),
            9,
        )
        verify = subprocess.run(
            [sys.executable, str(BENCH), "--verify-group-deltas", str(derived_path)],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=60,
        )
        self.assertEqual(verify.returncode, 0, verify.stdout + verify.stderr)
        payload = json.loads(verify.stdout)
        self.assertTrue(payload["ok"])
        self.assertEqual(payload["source_report_sha256"], B.SOURCE_171_SHA256)
        self.assertEqual(payload["reference_report_sha256"], B.REFERENCE_169_SHA256)
        self.assertEqual(payload["pairs"], 27)

        def expect_reject(report: dict, label: str, **kwargs) -> B.BenchError:
            with self.assertRaises(B.BenchError, msg=label) as ctx:
                B.validate_group_deltas_report(report, **kwargs)
            return ctx.exception

        for label, mutate in (
            ("derived delta", lambda d: d["by_class"]["search_unique"]["groups"]["0"]["metrics"]["wall_ns"].update({"paired_median_delta_ns": 1})),
            ("derived ceiling", lambda d: d["by_class"]["search_no_hit"]["groups"]["1"]["metrics"]["phase_ns"]["content_read_ns"].update({"delta_positive_pairs": 0})),
            ("derived source binding", lambda d: d["source_report"].update({"sha256": "0" * 64})),
            ("derived reference binding", lambda d: d["reference_report"].update({"sha256": "0" * 64})),
            ("derived tool legacy", lambda d: d.update({"tool_sha256": B.LEGACY_TOOL_SHA256})),
            ("derived tool zero", lambda d: d.update({"tool_sha256": "0" * 64})),
            ("derived method", lambda d: d.update({"method": "changed"})),
            ("derived limitations", lambda d: d.update({"limitations": ["changed"]})),
            ("derived extra top", lambda d: d.update({"extra": 1})),
            ("derived extra metric", lambda d: d["by_class"]["search_unique"]["groups"]["0"]["metrics"]["wall_ns"].update({"extra": 1})),
            ("derived extra phase", lambda d: d["by_class"]["search_unique"]["groups"]["0"]["metrics"]["phase_ns"].update({"extra": {"x": 1}})),
            ("derived descriptive false", lambda d: d.update({"descriptive_only": False})),
        ):
            bad = copy.deepcopy(derived)
            mutate(bad)
            expect_reject(bad, label)

        archived_path = HERE.parent / "docs" / "data" / "android17-search-phase-attribution-171.results.json"
        reference_path = HERE.parent / "docs" / "data" / "android17-search-ab-169.results.json"
        with tempfile.TemporaryDirectory(prefix="openxref-171-derived-") as tmp:
            root = Path(tmp)
            tampered_source = root / "tampered-171.json"
            tampered_source.write_bytes(archived_path.read_bytes() + b"\n")
            self.assertNotEqual(
                hashlib.sha256(tampered_source.read_bytes()).hexdigest(),
                B.SOURCE_171_SHA256,
            )
            err = expect_reject(copy.deepcopy(derived), "derived wrong archived source hash", archive_path=tampered_source)
            self.assertEqual(err.code, "report_consistency_violation")
            tampered_ref = root / "tampered-169.json"
            tampered_ref.write_bytes(reference_path.read_bytes() + b"\n")
            self.assertNotEqual(
                hashlib.sha256(tampered_ref.read_bytes()).hexdigest(),
                B.REFERENCE_169_SHA256,
            )
            err = expect_reject(copy.deepcopy(derived), "derived wrong #169 archive hash", reference_report_path=tampered_ref)
            self.assertEqual(err.code, "reference_report_invalid")

    def test_authorized_flow_simulated_layout_reference_and_private_evidence(self) -> None:
        with tempfile.TemporaryDirectory(prefix="openxref-171-auth-") as tmp:
            root = Path(tmp)
            source = fake_index(root / "source", "pin-171")
            base = fake_index(root / "base", "pin-171")
            cand = fake_index(root / "cand", "pin-171")
            baseline_probe = root / "baseline-probe"
            candidate_probe = root / "candidate-probe"
            baseline_probe.write_bytes(fake_elf(b"libc_start_main_stage2 __libc_start_init"))
            candidate_probe.write_bytes(fake_elf(b"libc_start_main_stage2 __libc_start_init candidate"))
            archive = HERE.parent / "docs" / "data" / "android17-search-ab-169.results.json"

            def provenance(path: Path, commit: str) -> dict:
                return {
                    "schema": B.PROVENANCE_SCHEMA,
                    "code_commit": commit,
                    "version": "0.1.0",
                    "index_format": 22,
                    "dirty": "false",
                    "target": "x86_64-unknown-linux-musl",
                    "profile": "release",
                    "cargo_locked": True,
                    "binary_sha256": B.B164.sha256_file(path),
                    "rustc_version": "rustc 1.99.1",
                }

            bp = root / "bprov.json"
            cp = root / "cprov.json"
            bp.write_text(json.dumps(provenance(baseline_probe, B.BASELINE_COMMIT)), encoding="utf-8")
            cp.write_text(json.dumps(provenance(candidate_probe, B.CANDIDATE_COMMIT)), encoding="utf-8")
            labels = B.EXPECTED_LABELS["authorized_existing_fixed_snapshot"]
            text1 = "alpha line"
            text2 = "beta line"

            def qitem(alias: str, opcode: str, params: dict, oracle: dict) -> dict:
                return {
                    "alias": alias,
                    "opcode": opcode,
                    "endpoint": B.B169.CLASS_ENDPOINTS[opcode],
                    "params": params,
                    "oracle": oracle,
                }

            config = {
                "schema": B.B164.CONFIG_SCHEMA,
                "public_workload_id": labels["public_workload_id"],
                "pin_alias": labels["pin_alias"],
                "mount_aliases": list(labels["mount_aliases"]),
                "pin": "pin-171",
                "wrong_pin": "wrong-pin-171",
                "light_queries": [
                    qitem(
                        "L01",
                        "search_unique",
                        {"q": "PRIVATE_Q1", "limit": 20},
                        {
                            "kind": "search_unique",
                            "path": "src/a.c",
                            "start_line": 0,
                            "text_sha256": hashlib.sha256(text1.encode("utf-8")).hexdigest(),
                            "expected_hits": 1,
                            "expected_complete": True,
                            "expected_truncated": False,
                            "expected_outcome": "success",
                        },
                    ),
                    qitem(
                        "L02",
                        "file_window",
                        {"path": "src/a.c", "start_line": 1, "end_line": 2},
                        {"kind": "file_window", "expected_outcome": "success"},
                    ),
                    qitem(
                        "L03",
                        "search_no_hit",
                        {"q": "PRIVATE_Q3", "limit": 20},
                        {"kind": "search_no_hit", "expected_outcome": "success"},
                    ),
                    qitem(
                        "L04",
                        "search_unique",
                        {"q": "PRIVATE_Q4", "limit": 20},
                        {
                            "kind": "search_unique",
                            "path": "src/b.c",
                            "start_line": 2,
                            "text_sha256": hashlib.sha256(text2.encode("utf-8")).hexdigest(),
                            "expected_hits": 1,
                            "expected_complete": True,
                            "expected_truncated": False,
                            "expected_outcome": "success",
                        },
                    ),
                ],
                "repeats": 3,
                "warmup_passes": 1,
                "light_rounds_per_block": 4,
                "http_timeout_s": 30,
                "phase_timeout_s": 30,
            }
            cfg = root / "config.json"
            cfg.write_text(json.dumps(config), encoding="utf-8")
            selected = B.validate_authorized_workload(config, "pin-171")
            qmap = {q["query"]: q for q in selected}
            ref_counts = B.load_reference_counts(str(archive))

            def fake_run_probe_measured(
                probe: Path,
                probe_sha: str,
                index_dir: Path,
                snapshot: str,
                query: str,
                limit: int,
                *,
                expected_build_info: dict | None = None,
                repeats: int = 3,
                warmup: int = 1,
                timeout: int = 180,
            ):
                q = qmap[query]
                side = "baseline" if probe == baseline_probe else "candidate"
                ref = ref_counts[(side, q["class"], q["slot"])]
                if q["class"] == "search_unique":
                    oracle = q["oracle"]
                    text = text1 if oracle["path"] == "src/a.c" else text2
                    hits = [
                        {
                            "path": oracle["path"],
                            "start_line": oracle["start_line"],
                            "text": text,
                            "line": 1,
                            "col": 1,
                            "start_byte": 0,
                            "end_byte": 1,
                            "start_character": 0,
                            "end_character": 1,
                            "end_line": 0,
                            "end_character": 1,
                            "kind": "match",
                            "highlight_start": 0,
                            "highlight_end": 1,
                        }
                    ]
                    matched = 1
                    hit_count = 1
                else:
                    hits = []
                    matched = 0
                    hit_count = 0
                counts = {
                    "candidate_files": ref["candidate_files"],
                    "scanned_files": ref["scanned_files"],
                    "content_read_files": ref["scanned_files"],
                    "content_read_bytes": ref["scanned_files"] * 4,
                    "files_matched": matched,
                    "hits_returned": hit_count,
                    "non_ascii_files": 8184,
                    "non_ascii_superset_applied": True,
                    "full_scan": False,
                    "truncated": False,
                }
                raw_outcome = {
                    "candidate_files": counts["candidate_files"],
                    "scanned_files": counts["scanned_files"],
                    "files_matched": matched,
                    "hits_returned": hit_count,
                    "full_scan": False,
                    "truncated": False,
                    "degraded": False,
                }
                page_outcome = B.B166.page_envelope(limit, False, len(hits))
                digest = hashlib.sha256((q["class"] + str(q["slot"])).encode("utf-8")).hexdigest()
                runs = []
                for run_index in range(repeats):
                    phase = {field: 100 for field in B.PHASE_FIELDS}
                    runs.append(
                        {
                            "run": run_index,
                            "wall_ns": 1000 + run_index * 10,
                            "normal_wall_ns": 950 + run_index * 10,
                            "phase_ns": phase,
                            "phase_sum_ns": 900,
                            "counts": dict(counts),
                            "outcome": dict(page_outcome),
                            "hits_sha256": digest,
                        }
                    )
                observation = {
                    "timing_method": "probe_in_process",
                    "measurement_order": "normal_then_instrumented",
                    "repeats": repeats,
                    "warmup": warmup,
                    "phase_ns": {field: 100 for field in B.PHASE_FIELDS},
                    "phase_sum_ns": 900,
                    "wall_samples_ns": [run["wall_ns"] for run in runs],
                    "normal_wall_samples_ns": [run["normal_wall_ns"] for run in runs],
                    "runs": runs,
                    "counters": dict(counts),
                    "outcome": dict(page_outcome),
                    "hits": hits,
                    "hits_sha256": digest,
                    "probe_outcome": dict(raw_outcome),
                    "probe_identity": {
                        "schema": B.PROBE_SCHEMA,
                        "schema_version": 2,
                        "probe_binary_sha256": probe_sha,
                        "build_info": expected_build_info or {},
                        "measurement_order": "normal_then_instrumented",
                    },
                }
                meta = {
                    "observation": observation,
                    "tool": expected_build_info,
                    "hits": hits,
                    "hits_sha256": digest,
                    "counts": dict(counts),
                    "outcome": dict(raw_outcome),
                    "probe_binary_sha256": probe_sha,
                }
                raw_stdout = json.dumps(
                    {"schema": B.PROBE_SCHEMA, "query": query, "hits": hits, "tool": expected_build_info}
                )
                return {"outcome": dict(raw_outcome)}, meta, raw_stdout

            out = root / "report.json"
            priv = root / "private.json"
            workdir = root / "work"
            workdir.mkdir()
            stdout = io.StringIO()
            with mock.patch.object(B, "run_probe_measured", side_effect=fake_run_probe_measured), mock.patch.object(
                B, "run_probe_expect_wrong_pin_failure", return_value=True
            ), contextlib.redirect_stdout(stdout):
                rc = B.main(
                    [
                        "--fixture",
                        "authorized",
                        "--baseline-probe",
                        str(baseline_probe),
                        "--candidate-probe",
                        str(candidate_probe),
                        "--baseline-provenance",
                        str(bp),
                        "--candidate-provenance",
                        str(cp),
                        "--baseline-index",
                        str(base),
                        "--candidate-index",
                        str(cand),
                        "--identity-index",
                        str(source),
                        "--snapshot",
                        "pin-171",
                        "--config",
                        str(cfg),
                        "--reference-report",
                        str(archive),
                        "--work-dir",
                        str(workdir),
                        "--out",
                        str(out),
                        "--private-out",
                        str(priv),
                    ]
                )
            self.assertEqual(rc, 0, stdout.getvalue())
            report = json.loads(out.read_text(encoding="utf-8"))
            B.validate_public_report(report, require_passed=True)
            self.assertEqual(report["fixture_kind"], "authorized_existing_fixed_snapshot")
            self.assertEqual(report["baseline"]["code_commit"], B.BASELINE_COMMIT)
            self.assertEqual(report["candidate"]["code_commit"], B.CANDIDATE_COMMIT)
            self.assertTrue(report["baseline"]["static_elf"] and report["baseline"]["musl_release"])
            self.assertTrue(report["candidate"]["static_elf"] and report["candidate"]["musl_release"])
            self.assertEqual(report["snapshot_aggregate"], {"files": 103033, "symbols": 2866954, "refs": 19139032, "mounts": 3})
            self.assertTrue(all(v is True for k, v in report["artifact"].items() if k not in ("index_rebuilt", "capture_performed")))
            self.assertFalse(report["artifact"]["index_rebuilt"])
            self.assertFalse(report["artifact"]["capture_performed"])
            self.assertEqual(len(report["events"]), 54)
            self.assertEqual(report["events"][0]["counts"]["candidate_files"], 8187)
            self.assertEqual(report["events"][3]["class"], "search_no_hit")
            self.assertEqual(report["events"][3]["counts"]["candidate_files"], 8184)
            self.assertEqual(report["events"][6]["class"], "search_unique")
            self.assertEqual(report["events"][6]["slot"], 1)
            self.assertEqual(report["events"][6]["counts"]["candidate_files"], 8194)
            private = json.loads(priv.read_text(encoding="utf-8"))
            self.assertEqual(private["pin"], "pin-171")
            self.assertIn("frozen_workload_config", private)
            self.assertIn("oracles", private)
            self.assertEqual(len(private["invocations"]), 18)
            self.assertIn("raw_stdout", private["invocations"][0])
            public_text = json.dumps(report, ensure_ascii=True, sort_keys=True)
            for marker in ("pin-171", "wrong-pin-171", "PRIVATE_Q1", "PRIVATE_Q3", "src/a.c", "src/b.c", str(root)):
                self.assertNotIn(marker, public_text)
            if os.name != "nt":
                self.assertEqual(stat.S_IMODE(priv.stat().st_mode), 0o600)

            # Fail-closed: a new sqlite-shm in a reader copy during measurement is detected
            # and writes neither public nor private output.
            out2 = root / "report2.json"
            priv2 = root / "private2.json"
            mutated_once = {"done": False}

            def fake_run_probe_measured_mutating(*args, **kwargs):
                result = fake_run_probe_measured(*args, **kwargs)
                if not mutated_once["done"]:
                    mutated_once["done"] = True
                    (base / "generations" / "pin-171" / "index.sqlite-shm").write_bytes(b"shm")
                return result

            stdout = io.StringIO()
            with mock.patch.object(B, "run_probe_measured", side_effect=fake_run_probe_measured_mutating), mock.patch.object(
                B, "run_probe_expect_wrong_pin_failure", return_value=True
            ), contextlib.redirect_stdout(stdout):
                rc = B.main(
                    [
                        "--fixture",
                        "authorized",
                        "--baseline-probe",
                        str(baseline_probe),
                        "--candidate-probe",
                        str(candidate_probe),
                        "--baseline-provenance",
                        str(bp),
                        "--candidate-provenance",
                        str(cp),
                        "--baseline-index",
                        str(base),
                        "--candidate-index",
                        str(cand),
                        "--identity-index",
                        str(source),
                        "--snapshot",
                        "pin-171",
                        "--config",
                        str(cfg),
                        "--reference-report",
                        str(archive),
                        "--work-dir",
                        str(workdir),
                        "--out",
                        str(out2),
                        "--private-out",
                        str(priv2),
                    ]
                )
            self.assertEqual(rc, 1)
            self.assertEqual(json.loads(stdout.getvalue())["error"]["code"], "artifact_identity_changed")
            self.assertFalse(out2.exists())
            self.assertFalse(priv2.exists())

    def test_missing_inputs_typed_errors_and_no_output(self) -> None:
        with tempfile.TemporaryDirectory(prefix="openxref-171-missing-") as tmp:
            root = Path(tmp)
            out = root / "out.json"
            priv = root / "priv.json"
            completed = subprocess.run(
                [
                    sys.executable,
                    str(BENCH),
                    "--fixture",
                    "synthetic",
                    "--baseline-probe",
                    str(root / "no-such-probe"),
                    "--candidate-probe",
                    str(root / "no-such-probe"),
                    "--out",
                    str(out),
                    "--private-out",
                    str(priv),
                ],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=60,
            )
            self.assertEqual(completed.returncode, 2, completed.stdout + completed.stderr)
            self.assertEqual(json.loads(completed.stdout)["error"]["code"], "binary_not_found")
            self.assertFalse(out.exists())
            self.assertFalse(priv.exists())

            # Missing reference report is a typed blocker before any output.
            completed = subprocess.run(
                [
                    sys.executable,
                    str(BENCH),
                    "--fixture",
                    "authorized",
                    "--config",
                    str(root / "missing-config.json"),
                    "--baseline-probe",
                    str(self.probe),
                    "--candidate-probe",
                    str(self.probe),
                    "--baseline-index",
                    str(root / "b"),
                    "--candidate-index",
                    str(root / "c"),
                    "--identity-index",
                    str(root / "i"),
                    "--snapshot",
                    "pin",
                    "--out",
                    str(out),
                    "--private-out",
                    str(priv),
                ],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=60,
            )
            self.assertEqual(completed.returncode, 2, completed.stdout + completed.stderr)
            self.assertEqual(json.loads(completed.stdout)["error"]["code"], "reference_report_missing")
            self.assertFalse(out.exists())
            self.assertFalse(priv.exists())

            # Missing config with a valid #169 reference report -> config_invalid, no output.
            archived = HERE.parent / "docs" / "data" / "android17-search-ab-169.results.json"
            completed = subprocess.run(
                [
                    sys.executable,
                    str(BENCH),
                    "--fixture",
                    "authorized",
                    "--config",
                    str(root / "missing-config.json"),
                    "--reference-report",
                    str(archived),
                    "--baseline-probe",
                    str(self.probe),
                    "--candidate-probe",
                    str(self.probe),
                    "--baseline-index",
                    str(root / "b"),
                    "--candidate-index",
                    str(root / "c"),
                    "--identity-index",
                    str(root / "i"),
                    "--snapshot",
                    "pin",
                    "--out",
                    str(out),
                    "--private-out",
                    str(priv),
                ],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=60,
            )
            self.assertEqual(completed.returncode, 2, completed.stdout + completed.stderr)
            self.assertEqual(json.loads(completed.stdout)["error"]["code"], "config_invalid")
            self.assertFalse(out.exists())
            self.assertFalse(priv.exists())

            # Wrong-pin accepted failure leaves no public/private report (end-to-end fail-closed).
            stdout = io.StringIO()
            with mock.patch.object(
                B,
                "run_probe_expect_wrong_pin_failure",
                side_effect=B.BenchError("wrong_pin_control_failed", "probe unexpectedly succeeded with wrong snapshot pin"),
            ), contextlib.redirect_stdout(stdout):
                code = B.main(
                    [
                        "--fixture",
                        "synthetic",
                        "--baseline-probe",
                        str(self.probe),
                        "--candidate-probe",
                        str(self.probe),
                        "--binary",
                        str(self.binary),
                        "--synthetic-size",
                        "4",
                        "--out",
                        str(out),
                        "--private-out",
                        str(priv),
                    ]
                )
            self.assertEqual(code, 1)
            self.assertEqual(json.loads(stdout.getvalue())["error"]["code"], "wrong_pin_control_failed")
            self.assertFalse(out.exists())
            self.assertFalse(priv.exists())


if __name__ == "__main__":
    unittest.main()
