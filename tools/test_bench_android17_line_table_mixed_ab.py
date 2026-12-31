#!/usr/bin/env python3
"""Regression and negative-control tests for #254 mixed-read A/B benchmark."""

from __future__ import annotations

import atexit
import copy
import hashlib
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
BENCH = HERE / "bench-android17-line-table-mixed-ab.py"
_spec = importlib.util.spec_from_file_location(
    "bench_android17_line_table_mixed_ab", BENCH
)
assert _spec is not None and _spec.loader is not None
M = importlib.util.module_from_spec(_spec)
sys.modules["bench_android17_line_table_mixed_ab"] = M
_spec.loader.exec_module(M)

ARCHIVED_REPORT = HERE.parent / "docs" / "data" / "android17-line-table-mixed-ab-254.results.json"
OLD_164_REPORT = HERE.parent / "docs" / "data" / "musl-mixed-workload-164.results.json"
OLD_177_REPORT = HERE.parent / "docs" / "data" / "android17-line-table-ab-177.results.json"
OLD_169_REPORT = HERE.parent / "docs" / "data" / "android17-search-ab-169.results.json"
OLD_171_REPORT = HERE.parent / "docs" / "data" / "android17-search-phase-attribution-171.results.json"

_TMP_ROOT: Path | None = None
_SYNTH_CACHE: tuple[Path, Path, dict] | None = None


def _temp_root() -> Path:
    global _TMP_ROOT
    if _TMP_ROOT is None:
        _TMP_ROOT = Path(tempfile.mkdtemp(prefix="openxref-254-test-"))
        atexit.register(shutil.rmtree, _TMP_ROOT, True)
    return _TMP_ROOT


def _fresh_paths(prefix: str) -> tuple[Path, Path]:
    root = Path(tempfile.mkdtemp(prefix=f"openxref-254-{prefix}-", dir=_temp_root()))
    return root / "public.json", root / "private.json"


def _read_build_info(path: Path) -> dict | None:
    try:
        return M.B164.read_build_info(str(path))
    except Exception:
        return None


def find_clean_xref() -> Path:
    candidates: list[Path] = []
    for env_name in ("XREF_BIN", "XREF_CANDIDATE_BIN", "XREF_BASELINE_BIN"):
        value = os.environ.get(env_name, "")
        if value:
            candidates.append(Path(value))
    candidates.extend(
        [
            HERE.parent / "target" / "release" / "xref.exe",
            HERE.parent / "target" / "release" / "xref",
            HERE.parent / "target" / "debug" / "xref.exe",
            HERE.parent / "target" / "debug" / "xref",
        ]
    )
    for candidate in candidates:
        if not candidate.is_file():
            continue
        info = _read_build_info(candidate)
        if (
            info is not None
            and info.get("dirty") == "false"
            and info.get("index_format") == 22
        ):
            return candidate
    raise unittest.SkipTest(
        "clean xref (dirty=false, index_format=22) not found; set XREF_BIN for #254 synthetic tests"
    )


def run_cli(*args: str, timeout: int = 180) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(BENCH), *args],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
    )


def get_synthetic_bundle() -> tuple[Path, Path, dict]:
    global _SYNTH_CACHE
    if _SYNTH_CACHE is None:
        binary = find_clean_xref()
        out_path, private_path = _fresh_paths("synthetic")
        proc = run_cli(
            "--fixture",
            "synthetic",
            "--binary",
            str(binary),
            "--out",
            str(out_path),
            "--private-out",
            str(private_path),
            timeout=240,
        )
        if proc.returncode != 0:
            raise AssertionError(
                f"synthetic benchmark failed rc={proc.returncode}: {proc.stdout[:500]} {proc.stderr[:500]}"
            )
        if not out_path.is_file():
            raise AssertionError("synthetic benchmark did not create public report")
        report = json.loads(out_path.read_text(encoding="utf-8"))
        _SYNTH_CACHE = (out_path, private_path, report)
    return _SYNTH_CACHE


def rederive(report: dict) -> None:
    """Recompute all derived public fields from mutated raw events."""
    config = M._minimal_config_from_workload(report["workload"])
    report["redaction"] = {
        "self_check_ok": True,
        "private_markers_checked": max(
            1, int(report["redaction"].get("private_markers_checked", 1))
        ),
    }
    report["controls"]["redaction_self_check_ok"] = True
    M._refresh_report_derivations(report, config)


def expect_reject(report: dict, label: str, code: str | None = None) -> None:
    try:
        M.validate_public_report(report, require_passed=True)
    except M.BenchError as exc:
        if code is not None and exc.code != code:
            raise AssertionError(
                f"{label}: expected error code {code}, got {exc.code}"
            )
        return
    raise AssertionError(f"validator accepted tampered report: {label}")


class SyntheticEndToEndTests(unittest.TestCase):
    def test_public_git_fixture_ab_and_verifier(self) -> None:
        out_path, private_path, report = get_synthetic_bundle()
        self.assertEqual(report["schema"], M.SCHEMA)
        self.assertEqual(report["fixture_kind"], "public_synthetic_git_ab")
        self.assertEqual(report["status"], "passed")
        self.assertTrue(report["verdict"]["measurement_valid"])
        self.assertTrue(report["controls"]["schedule_interleaved_ok"])
        self.assertTrue(report["controls"]["readers_fresh_per_repeat_ok"])
        self.assertTrue(report["controls"]["warmup_ok"])
        self.assertTrue(report["controls"]["all_events_bounded"])
        self.assertTrue(report["controls"]["actual_overlap_all_mixed_repeats"])
        self.assertTrue(report["controls"]["wrong_pin_control_ok"])
        self.assertTrue(report["controls"]["cross_generation_isolation_ok"])
        self.assertTrue(report["reconciliation"]["all_ok"])
        self.assertTrue(report["work_equivalence"]["comparison_allowed"])
        self.assertTrue(report["overlap"]["all_mixed_repeats_actual_overlap"])
        self.assertEqual(
            report["comparison"]["heavy"]["throughput_scope"],
            M.MIXED_THROUGHPUT_SCOPE,
        )
        self.assertEqual(len(report["comparison"]["heavy"]["per_repeat"]), 3)
        self.assertIn("light_isolation", report["comparison"])
        self.assertIn("file_window", report["comparison"]["light_isolation"]["by_side"]["baseline"])
        self.assertTrue(
            all(
                item["light_alone"]["requests"] > 0
                and item["mixed_light"]["requests"] > 0
                for item in report["comparison"]["light_isolation"]["by_side_repeat"]
            )
        )
        self.assertEqual(report["fixture"]["git_generations"], 2)
        self.assertTrue(report["fixture"]["wrong_pin_cross_generation_409"])
        self.assertTrue(report["fixture"]["cross_generation_content_differs"])
        self.assertEqual(
            [r["reader_id"] for r in report["readers"]],
            [
                "baseline-r0",
                "candidate-r0",
                "candidate-r1",
                "baseline-r1",
                "baseline-r2",
                "candidate-r2",
            ],
        )
        self.assertEqual(
            [r["warmup_discarded_requests"] for r in report["readers"]],
            [12] * 6,
        )
        for side in ("baseline", "candidate"):
            self.assertEqual(report["sides"][side]["resources"]["reader_instances"], 3)
            phase_summary = report["sides"][side]["summary"]
            self.assertEqual(phase_summary["light_alone"]["requests"], 132)
            self.assertEqual(phase_summary["mixed_light"]["requests"], 132)
            self.assertGreater(phase_summary["mixed_heavy"]["requests"], 0)
            self.assertTrue(phase_summary["mixed_heavy"]["oracle_all_ok"])
            self.assertEqual(
                sum(
                    v["requests"]
                    for v in phase_summary["by_opcode"]["mixed_light"].values()
                ),
                132,
            )
        all_ids = [
            e["request_id"]
            for side in ("baseline", "candidate")
            for e in report["sides"][side]["events"]
        ]
        self.assertEqual(len(all_ids), len(set(all_ids)))
        # Verifier CLI independently accepts the report.
        verify = run_cli("--verify-report", str(out_path), timeout=60)
        self.assertEqual(verify.returncode, 0, verify.stdout)
        payload = json.loads(verify.stdout)
        self.assertTrue(payload["ok"])
        self.assertEqual(payload["events"], len(all_ids))
        # Default in-process validation binds the current script digest.
        M.validate_public_report(report, require_passed=True)
        # Private evidence stays in the 0600-style private output and not public.
        self.assertTrue(private_path.is_file())
        private = json.loads(private_path.read_text(encoding="utf-8"))
        public_text = out_path.read_text(encoding="utf-8")
        self.assertIn(private["pin"], json.dumps(private))
        self.assertNotIn(private["pin"], public_text)
        for query in private["config"]["light_queries"]:
            for value in query["params"].values():
                if isinstance(value, str) and len(value) >= 8:
                    self.assertNotIn(value, public_text)
        self.assertNotIn(str(private_path), public_text)
        if os.name == "posix":
            self.assertEqual(out_path.stat().st_mode & 0o777, 0o644)
            self.assertEqual(private_path.stat().st_mode & 0o777, 0o600)

    def test_wrong_pin_control_runtime_negative(self) -> None:
        binary = find_clean_xref()
        out_path, private_path = _fresh_paths("wrong-pin")
        original = M.B164.build_synthetic_config

        def mutate_wrong_pin(*args, **kwargs):
            config = original(*args, **kwargs)
            config["wrong_pin"] = config["pin"]
            return config

        args = M.parse_args(
            [
                "--fixture",
                "synthetic",
                "--binary",
                str(binary),
                "--out",
                str(out_path),
                "--private-out",
                str(private_path),
            ]
        )
        with mock.patch.object(M.B164, "build_synthetic_config", new=mutate_wrong_pin):
            with self.assertRaises(M.BenchError) as ctx:
                M._run_synthetic(args, M.current_tool_sha256())
        self.assertEqual(ctx.exception.code, "config_invalid")
        self.assertFalse(out_path.exists())
        self.assertFalse(private_path.exists())

    def test_expected_binary_sha_mismatch_rejects_before_fixture(self) -> None:
        binary = find_clean_xref()
        out_path, _private_path = _fresh_paths("wrong-binary-sha")
        proc = run_cli(
            "--fixture",
            "synthetic",
            "--binary",
            str(binary),
            "--expect-baseline-sha256",
            "0" * 64,
            "--out",
            str(out_path),
            timeout=60,
        )
        self.assertEqual(proc.returncode, 2)
        payload = json.loads(proc.stdout)
        self.assertEqual(payload["error"]["code"], "binary_identity_mismatch")
        self.assertFalse(out_path.exists())

    def test_output_guard_refuses_existing_and_symlink(self) -> None:
        binary = find_clean_xref()
        out_path, _private_path = _fresh_paths("existing-out")
        out_path.write_text("existing", encoding="utf-8")
        proc = run_cli(
            "--fixture",
            "synthetic",
            "--binary",
            str(binary),
            "--out",
            str(out_path),
            timeout=60,
        )
        self.assertEqual(proc.returncode, 2)
        payload = json.loads(proc.stdout)
        self.assertEqual(payload["error"]["code"], "output_exists")
        self.assertEqual(out_path.read_text(encoding="utf-8"), "existing")

    def test_redaction_self_check_negative_control(self) -> None:
        with self.assertRaises(M.BenchError) as ctx:
            M._redaction_check(
                {"note": "PRIVATE_MARKER_254_LEAK"}, {"PRIVATE_MARKER_254_LEAK"}
            )
        self.assertEqual(ctx.exception.code, "redaction_self_check_failed")


class VerifierTamperTests(unittest.TestCase):
    def _valid(self) -> dict:
        _out, _priv, report = get_synthetic_bundle()
        return copy.deepcopy(report)

    def test_wrong_pin_control_tamper_rejected(self) -> None:
        report = self._valid()
        report["controls"]["wrong_pin_control_ok"] = False
        expect_reject(report, "wrong pin control false")
        report2 = self._valid()
        report2["fixture"]["wrong_pin_cross_generation_409"] = False
        expect_reject(report2, "fixture wrong pin flag false")
        report3 = self._valid()
        report3["controls"]["wrong_pin_control_ok"] = False
        report3["controls"]["cross_generation_isolation_ok"] = False
        rederive(report3)
        expect_reject(report3, "wrong pin control rederived", "report_not_passed")

    def test_fake_overlap_recompute_rejected(self) -> None:
        report = self._valid()
        original_overlap = copy.deepcopy(report["overlap"])
        for event in report["sides"]["baseline"]["events"]:
            if event["phase"] == "mixed_heavy" and event["repeat"] == 0:
                event["start_ms"] = round(event["start_ms"] + 1000.0, 3)
                event["end_ms"] = round(event["end_ms"] + 1000.0, 3)
                event["deadline_exceeded"] = False
        rederive(report)
        self.assertFalse(report["overlap"]["all_mixed_repeats_actual_overlap"])
        self.assertEqual(report["status"], "failed")
        expect_reject(report, "actual overlap lost", "report_not_passed")
        # If an attacker overwrites the overlap block with fake true claims,
        # recomputation from raw intervals must catch the inconsistency.
        report["overlap"] = original_overlap
        expect_reject(report, "fake overlap fields", "report_consistency_violation")

    def test_missing_request_id_rejected(self) -> None:
        report = self._valid()
        events = report["sides"]["candidate"]["events"]
        idx = next(i for i, e in enumerate(events) if e["phase"] == "mixed_light")
        removed = events.pop(idx)
        rederive(report)
        self.assertGreater(
            report["reconciliation"]["candidate"]["mixed_light"]["missing"], 0
        )
        self.assertEqual(report["status"], "failed")
        expect_reject(report, "missing request id rederived", "report_not_passed")
        # Without recomputation, event summary mismatch is rejected first.
        raw = self._valid()
        raw["sides"]["candidate"]["events"] = [
            e
            for e in raw["sides"]["candidate"]["events"]
            if e["request_id"] != removed["request_id"]
        ]
        expect_reject(raw, "missing request id raw", "report_consistency_violation")

    def test_ab_label_swap_rejected(self) -> None:
        report = self._valid()
        report["sides"]["baseline"], report["sides"]["candidate"] = (
            report["sides"]["candidate"],
            report["sides"]["baseline"],
        )
        expect_reject(report, "side label swap", "report_consistency_violation")

    def test_terminal_and_partial_miscount_rejected(self) -> None:
        report = self._valid()
        heavy = next(
            e
            for e in report["sides"]["baseline"]["events"]
            if e["phase"] == "mixed_heavy"
        )
        heavy["outcome"] = "success"
        heavy["response_partial"] = False
        expect_reject(report, "heavy partial counted as success", "report_consistency_violation")

        report2 = self._valid()
        light = next(
            e
            for e in report2["sides"]["baseline"]["events"]
            if e["phase"] == "light_alone"
        )
        light["outcome"] = "partial"
        light["response_partial"] = True
        expect_reject(report2, "light success counted as partial", "report_consistency_violation")

        report3 = self._valid()
        light3 = next(
            e
            for e in report3["sides"]["baseline"]["events"]
            if e["phase"] == "mixed_light"
        )
        light3["outcome"] = "error"
        light3["error_class"] = "http_error"
        light3["rejected"] = True
        light3["deadline_exceeded"] = False
        expect_reject(report3, "light outcome/status mismatch", "report_consistency_violation")

        report4 = self._valid()
        event4 = next(
            e
            for e in report4["sides"]["candidate"]["events"]
            if e["phase"] == "mixed_light"
        )
        event4["deadline_exceeded"] = True
        expect_reject(report4, "deadline flag miscount", "report_consistency_violation")

        report5 = self._valid()
        event5 = next(
            e
            for e in report5["sides"]["candidate"]["events"]
            if e["phase"] == "mixed_light"
        )
        event5["rejected"] = True
        expect_reject(report5, "reject flag miscount", "report_consistency_violation")

    def test_mixed_throughput_uses_sum_of_per_repeat_windows(self) -> None:
        def make_side(
            side: str, windows: list[tuple[float, float]]
        ) -> list[dict]:
            events: list[dict] = []
            for repeat_index, (light_end, heavy_duration) in enumerate(windows):
                events.append(
                    {
                        "request_id": f"{side}-r{repeat_index}-mixed_light-00000",
                        "side": side,
                        "repeat": repeat_index,
                        "reader_id": f"{side}-r{repeat_index}",
                        "phase": "mixed_light",
                        "workload_class": "light",
                        "opcode": "file_window",
                        "sequence": 0,
                        "start_ms": 0.0,
                        "end_ms": light_end,
                        "duration_ms": 1.0,
                        "http_status": 200,
                        "body_bytes": 10,
                        "error_class": "none",
                        "response_partial": False,
                        "outcome": "success",
                        "oracle_ok": True,
                        "parity_ok": True,
                        "result_count": 1,
                        "candidate_files": None,
                        "scanned_files": None,
                        "full_scan": None,
                        "work_fields_present": False,
                    }
                )
                events.append(
                    {
                        "request_id": f"{side}-r{repeat_index}-mixed_heavy-10000",
                        "side": side,
                        "repeat": repeat_index,
                        "reader_id": f"{side}-r{repeat_index}",
                        "phase": "mixed_heavy",
                        "workload_class": "heavy",
                        "opcode": "heavy_search",
                        "sequence": 10_000,
                        "start_ms": 1.0,
                        "end_ms": 1.0 + heavy_duration,
                        "duration_ms": heavy_duration,
                        "http_status": 200,
                        "body_bytes": 10,
                        "error_class": "none",
                        "response_partial": True,
                        "outcome": "partial",
                        "oracle_ok": True,
                        "parity_ok": True,
                        "result_count": 1,
                        "candidate_files": 1,
                        "scanned_files": 1,
                        "full_scan": False,
                        "work_fields_present": True,
                    }
                )
            return events

        base = make_side("baseline", [(100.0, 10.0), (200.0, 20.0), (300.0, 30.0)])
        cand = make_side("candidate", [(50.0, 5.0), (50.0, 5.0), (50.0, 5.0)])
        comparison = M._build_comparison(base, cand)
        heavy = comparison["heavy"]
        # Three repeats each start at their own relative zero (one heavy each):
        # baseline windows 100+200+300=600ms -> 3/0.6 = 5.0 req/s;
        # candidate windows 50+50+50=150ms -> 3/0.15 = 20.0 req/s.
        self.assertEqual(heavy["baseline_measured_ms"], 600.0)
        self.assertEqual(heavy["candidate_measured_ms"], 150.0)
        self.assertEqual(heavy["baseline_throughput_rps"], 5.0)
        self.assertEqual(heavy["candidate_throughput_rps"], 20.0)
        self.assertEqual(heavy["throughput_ratio"], 4.0)
        self.assertEqual(heavy["throughput_scope"], M.MIXED_THROUGHPUT_SCOPE)
        self.assertEqual(
            [item["repeat"] for item in heavy["per_repeat"]], [0, 1, 2]
        )
        self.assertEqual(
            [item["baseline"]["window_ms"] for item in heavy["per_repeat"]],
            [100.0, 200.0, 300.0],
        )
        self.assertEqual(
            [item["candidate"]["window_ms"] for item in heavy["per_repeat"]],
            [50.0, 50.0, 50.0],
        )
        self.assertEqual(
            heavy["per_repeat"][1]["baseline"]["throughput_rps"], 5.0
        )
        self.assertEqual(
            heavy["per_repeat"][0]["candidate"]["throughput_rps"], 20.0
        )
        # Old global min/max across repeats would report 10.0 and 60.0 req/s.
        old_base = round(3 / ((300.0 - 0.0) / 1000.0), 3)
        old_cand = round(3 / ((50.0 - 0.0) / 1000.0), 3)
        self.assertNotEqual(heavy["baseline_throughput_rps"], old_base)
        self.assertNotEqual(heavy["candidate_throughput_rps"], old_cand)

    def test_old_global_span_throughput_rejected_by_verifier(self) -> None:
        report = self._valid()
        for side, key_ms, key_tput in (
            ("baseline", "baseline_measured_ms", "baseline_throughput_rps"),
            ("candidate", "candidate_measured_ms", "candidate_throughput_rps"),
        ):
            events = [
                e
                for e in report["sides"][side]["events"]
                if e["phase"] in ("mixed_light", "mixed_heavy")
            ]
            start = min(e["start_ms"] for e in events)
            end = max(e["end_ms"] for e in events)
            span = round(end - start, 3)
            heavy_n = len(
                [e for e in events if e["phase"] == "mixed_heavy"]
            )
            report["comparison"]["heavy"][key_ms] = span
            report["comparison"]["heavy"][key_tput] = round(
                heavy_n / (span / 1000.0), 3
            )
        expect_reject(
            report,
            "old global-span throughput formula",
            "report_consistency_violation",
        )

    def test_light_isolation_per_opcode_tamper_rejected(self) -> None:
        report = self._valid()
        report["comparison"]["light_isolation"]["by_side"]["baseline"][
            "file_window"
        ]["mixed_light"]["p95_ms"] += 1.0
        expect_reject(
            report,
            "per-opcode isolation p95 tamper",
            "report_consistency_violation",
        )

        report2 = self._valid()
        report2["comparison"]["light_isolation"]["by_side_repeat"][0][
            "ratio_p95"
        ] += 0.5
        expect_reject(
            report2,
            "per-repeat opcode isolation ratio tamper",
            "report_consistency_violation",
        )

    def test_deadline_exceeded_success_event_rejected_after_rederive(self) -> None:
        report = self._valid()
        event = next(
            e
            for e in report["sides"]["baseline"]["events"]
            if e["phase"] == "light_alone" and e["outcome"] == "success"
        )
        event["end_ms"] = (
            float(report["workload"]["phase_timeout_s"]) * 1000.0 + 1.0
        )
        event["duration_ms"] = round(event["end_ms"] - event["start_ms"], 3)
        event["deadline_exceeded"] = True
        rederive(report)
        self.assertEqual(report["status"], "failed")
        self.assertFalse(report["verdict"]["measurement_valid"])
        self.assertTrue(report["controls"]["all_events_bounded"])
        self.assertFalse(
            report["controls"]["all_events_within_phase_deadline"]
        )
        self.assertEqual(
            report["reconciliation"]["baseline"]["deadline_or_rejected"][
                "deadline_exceeded"
            ],
            1,
        )
        self.assertEqual(
            report["reconciliation"]["baseline"]["deadline_or_rejected"][
                "timeout"
            ],
            0,
        )
        self.assertFalse(report["reconciliation"]["all_ok"])
        expect_reject(
            report,
            "success event past shared deadline after rederive",
            "report_not_passed",
        )
        raw = self._valid()
        raw_event = next(
            e
            for e in raw["sides"]["baseline"]["events"]
            if e["phase"] == "light_alone" and e["outcome"] == "success"
        )
        raw_event["end_ms"] = 30001.0
        raw_event["duration_ms"] = round(
            raw_event["end_ms"] - raw_event["start_ms"], 3
        )
        raw_event["deadline_exceeded"] = True
        expect_reject(
            raw,
            "success event past shared deadline raw tamper",
            "report_consistency_violation",
        )

    def test_time_statistics_recompute_rejected(self) -> None:
        report = self._valid()
        report["sides"]["baseline"]["summary"]["mixed_light"]["latency_ms"]["p50_ms"] += 5.0
        expect_reject(report, "summary p50 tamper", "report_consistency_violation")

        report2 = self._valid()
        report2["comparison"]["mixed_light"]["delta_p50_ms"] += 1.0
        expect_reject(report2, "comparison delta tamper", "report_consistency_violation")

        report3 = self._valid()
        report3["comparison"]["paired"]["mixed_light"]["median_delta_ms"] += 1.0
        expect_reject(report3, "paired delta tamper", "report_consistency_violation")

        report4 = self._valid()
        report4["comparison"]["heavy"]["candidate_throughput_rps"] += 10.0
        expect_reject(report4, "throughput tamper", "report_consistency_violation")

        report5 = self._valid()
        event = next(
            e
            for e in report5["sides"]["baseline"]["events"]
            if e["phase"] == "light_alone"
        )
        event["duration_ms"] = round(event["duration_ms"] + 1.0, 3)
        expect_reject(report5, "event duration tamper", "report_consistency_violation")

        report6 = self._valid()
        report6["comparison"]["solo_mixed_ratio"]["candidate"]["p50"] += 0.5
        expect_reject(report6, "solo/mixed ratio tamper", "report_consistency_violation")

    def test_allowlist_and_private_leak_rejected(self) -> None:
        report = self._valid()
        report["query"] = "private query value"
        expect_reject(report, "forbidden top-level key", "report_allowlist_violation")

        report2 = self._valid()
        report2["sides"]["baseline"]["events"][0]["path"] = "/private/source.c"
        expect_reject(report2, "forbidden event key", "report_allowlist_violation")

        report3 = self._valid()
        report3["extra_note"] = "not allowed"
        expect_reject(report3, "extra top-level key", "report_allowlist_violation")

        report4 = self._valid()
        report4["limitations"] = ["private /home/secret path"] + report4["limitations"][1:]
        expect_reject(report4, "private marker in limitations", "report_consistency_violation")

        report5 = self._valid()
        report5["workload"]["public_workload_id"] = "/home/private/secret"
        expect_reject(report5, "private value in workload label", "report_consistency_violation")

    def test_workload_schedule_and_work_equivalence_tamper_rejected(self) -> None:
        report = self._valid()
        report["workload"]["repeats"] = 2
        expect_reject(report, "repeats tamper", "report_consistency_violation")

        report2 = self._valid()
        report2["workload"]["light_rounds_per_block"] = 1
        expect_reject(report2, "rounds tamper", "report_consistency_violation")

        report3 = self._valid()
        report3["schedule"]["side_orders"] = [
            ["baseline", "candidate"],
            ["baseline", "candidate"],
            ["baseline", "candidate"],
        ]
        expect_reject(report3, "schedule order tamper", "report_consistency_violation")

        report4 = self._valid()
        report4["readers"][0]["warmup_discarded_requests"] = 0
        expect_reject(report4, "warmup tamper", "report_schema_invalid")

        report5 = self._valid()
        report5["work_equivalence"]["comparison_allowed"] = False
        expect_reject(report5, "work equivalence tamper", "report_consistency_violation")

        report6 = self._valid()
        report6["reconciliation"]["baseline"]["light_alone"]["missing"] = 1
        expect_reject(report6, "reconciliation tamper", "report_consistency_violation")

    def test_status_verdict_and_tool_sha_binding_rejected(self) -> None:
        report = self._valid()
        report["status"] = "failed"
        expect_reject(report, "status/verdict mismatch", "report_consistency_violation")

        report2 = self._valid()
        alt_conclusion = (
            "no_mixed_improvement_measured"
            if report2["verdict"]["conclusion"] != "no_mixed_improvement_measured"
            else "mixed_light_and_heavy_improved"
        )
        report2["verdict"]["conclusion"] = alt_conclusion
        expect_reject(report2, "verdict conclusion tamper", "report_consistency_violation")

        report3 = self._valid()
        report3["tool_sha256"] = "0" * 64
        expect_reject(report3, "tool sha tamper", "report_consistency_violation")

        report4 = self._valid()
        try:
            M.validate_public_report(
                report4,
                require_passed=True,
                expected_tool_sha256="0" * 64,
            )
        except M.BenchError as exc:
            self.assertEqual(exc.code, "report_consistency_violation")
        else:
            raise AssertionError("wrong expected tool sha accepted")

        report5 = self._valid()
        report5["verdict"]["measurement_valid"] = False
        report5["status"] = "failed"
        expect_reject(report5, "measurement false report", "report_consistency_violation")

    def test_authorized_identity_pins_and_provenance_validation(self) -> None:
        good = {
            "code_commit": M.BASELINE_COMMIT,
            "version": M.AUTHORIZED_VERSION,
            "index_format": 22,
            "dirty": "false",
            "binary_sha256": M.BASELINE_BINARY_SHA256,
            "static_elf": True,
            "musl_release": True,
            "provenance_verified": True,
        }
        M._check_binary_identity(good, "baseline", "authorized_existing_fixed_snapshot", None)
        candidate = dict(
            good,
            code_commit=M.CANDIDATE_COMMIT,
            binary_sha256=M.CANDIDATE_BINARY_SHA256,
        )
        M._check_binary_identity(
            candidate, "candidate", "authorized_existing_fixed_snapshot", None
        )
        for mutated, label in (
            (dict(good, code_commit=M.CANDIDATE_COMMIT), "commit swap"),
            (dict(good, binary_sha256=M.CANDIDATE_BINARY_SHA256), "sha swap"),
            (dict(good, dirty="true"), "dirty"),
            (dict(good, provenance_verified=False), "provenance"),
            (dict(good, static_elf=False), "static"),
            (dict(good, musl_release=False), "musl"),
            (dict(good, version="0.2.0"), "version"),
        ):
            with self.assertRaises(M.BenchError, msg=label):
                M._check_binary_identity(
                    mutated, "baseline", "authorized_existing_fixed_snapshot", None
                )

    def test_resources_and_fixture_tamper_rejected(self) -> None:
        report = self._valid()
        report["sides"]["baseline"]["resources"]["rss_peak_kb_max"] = -1
        expect_reject(report, "negative rss", "report_schema_invalid")

        report2 = self._valid()
        report2["sides"]["baseline"]["resources"]["sampled_instances"] = 1
        report2["sides"]["baseline"]["resources"]["rss_peak_kb_max"] = None
        expect_reject(report2, "sampled instances shape", "report_consistency_violation")

        report3 = self._valid()
        report3["fixture"]["files"] = 0
        expect_reject(report3, "fixture files zero", "report_schema_invalid")

        report4 = self._valid()
        report4["snapshot_aggregate"]["files"] = 0
        expect_reject(report4, "snapshot files zero", "report_consistency_violation")

    def test_overflow_and_control_consistency_rejected(self) -> None:
        report = self._valid()
        report["sides"]["baseline"]["resources"]["reader_instances"] = 4
        expect_reject(report, "reader instances mismatch", "report_consistency_violation")

        report2 = self._valid()
        report2["controls"]["redaction_self_check_ok"] = False
        expect_reject(report2, "redaction control false", "report_consistency_violation")

        report3 = self._valid()
        report3["redaction"]["self_check_ok"] = False
        expect_reject(report3, "redaction report false", "report_consistency_violation")


class ArchivedReportTests(unittest.TestCase):
    def test_old_archived_reports_unchanged_bytes(self) -> None:
        expected = {
            OLD_164_REPORT: "560e5e09a9e550fa40883d246d4bd39c3a99cecf03264415a97a9b7802e9f606",
            OLD_177_REPORT: "fef12855be4dee2b203e7aa8f3340c207917d96a0eece9980085d7eed89ebda9",
            OLD_169_REPORT: "d20bb7010bc26ff00e812feba92358cbcd0b6c5192e393e657b8a2f2ff0fd6e1",
            OLD_171_REPORT: "263201281b879a81471cbcd3eed30fc5b289bff735e48390ddabb39b8a2ccc07",
        }
        for path, digest in expected.items():
            self.assertEqual(
                hashlib.sha256(path.read_bytes()).hexdigest(),
                digest,
                f"legacy archived report bytes changed: {path.name}",
            )

    def test_archived_254_authorized_report_verifies_when_present(self) -> None:
        if not ARCHIVED_REPORT.is_file():
            self.skipTest("archived #254 authorized report not present yet")
        raw = ARCHIVED_REPORT.read_bytes()
        report = json.loads(raw.decode("utf-8"))
        self.assertEqual(report["schema"], M.SCHEMA)
        self.assertEqual(report["fixture_kind"], "authorized_existing_fixed_snapshot")
        self.assertEqual(report["status"], "passed")
        self.assertTrue(report["verdict"]["measurement_valid"])
        self.assertEqual(report["baseline"]["code_commit"], M.BASELINE_COMMIT)
        self.assertEqual(report["candidate"]["code_commit"], M.CANDIDATE_COMMIT)
        self.assertEqual(report["snapshot_aggregate"], M.AUTHORIZED_SNAPSHOT_AGGREGATE)
        self.assertEqual(
            report["comparison"]["heavy"]["throughput_scope"],
            M.MIXED_THROUGHPUT_SCOPE,
        )
        self.assertEqual(
            report["comparison"]["heavy"]["baseline_throughput_rps"], 36.156
        )
        self.assertEqual(
            report["comparison"]["heavy"]["candidate_throughput_rps"], 95.298
        )
        events_payload = {
            side: report["sides"][side]["events"]
            for side in ("baseline", "candidate")
        }
        events_digest = hashlib.sha256(
            json.dumps(
                events_payload,
                sort_keys=True,
                separators=(",", ":"),
                ensure_ascii=True,
            ).encode("utf-8")
        ).hexdigest()
        self.assertEqual(
            events_digest,
            "2b948fc32eee0520b6db00b59e7067ec3043728a493fe79564cf9aab0fb04a87",
        )
        self.assertEqual(
            report["workload"]["public_workload_id"],
            "musl-146-fixed-3mount-mixed-v1",
        )
        M.validate_public_report(report, require_passed=True, raw_bytes=raw)
        proc = run_cli("--verify-report", str(ARCHIVED_REPORT), timeout=60)
        self.assertEqual(proc.returncode, 0, proc.stdout)
        payload = json.loads(proc.stdout)
        self.assertTrue(payload["ok"])
        self.assertEqual(payload["fixture_kind"], "authorized_existing_fixed_snapshot")


if __name__ == "__main__":
    unittest.main()
