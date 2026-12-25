#!/usr/bin/env python3
"""Unit, synthetic-fixture and negative-control tests for #164 mixed workload."""

from __future__ import annotations

import copy
import http.server
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
BENCH = TOOLS / "bench-musl-mixed-workload.py"
VERIFIER = TOOLS / "verify_musl_mixed_report.py"
ARCHIVE = ROOT / "docs" / "data" / "musl-mixed-workload-164.results.json"


def load_module(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


B = load_module("bench_musl_mixed", BENCH)
V = load_module("verify_musl_mixed", VERIFIER)


def default_binary() -> str | None:
    if os.environ.get("XREF_BIN"):
        return os.environ["XREF_BIN"]
    for rel in ("target/release/xref.exe", "target/debug/xref.exe", "target/release/xref", "target/debug/xref"):
        candidate = ROOT / rel
        if candidate.is_file():
            return str(candidate)
    return None


def base_config() -> dict:
    queries = [
        {
            "alias": f"L{i:02d}",
            "opcode": "file_window",
            "endpoint": "/api/v1/file",
            "params": {"path": f"src/file_{i}.c", "start_line": 0, "end_line": 1},
            "oracle": {"kind": "file_window"},
        }
        for i in range(1, 7)
    ]
    return {
        "schema": B.CONFIG_SCHEMA,
        "light_queries": queries,
        "heavy_query": {
            "opcode": "heavy_search",
            "endpoint": "/api/v1/search",
            "params": {"q": "x", "limit": 5},
            "oracle": {"kind": "heavy_search_partial"},
        },
        "wrong_pin": "wrong",
        "repeats": 3,
        "warmup_passes": 1,
        "light_concurrency": 2,
        "heavy_concurrency": 2,
        "light_rounds_per_block": 2,
        "heavy_max_requests_per_worker": 2,
        "phase_timeout_s": 30,
        "http_timeout_s": 30,
    }


DIAGNOSTIC_KIND = "openxref-mixed-synthetic-failure-diagnostic-v1"
DIAGNOSTIC_VERDICT_KEYS = (
    "actual_overlap_all_mixed_repeats",
    "light_alone_oracle_all_ok",
    "mixed_light_oracle_all_ok",
    "light_parity_ok",
    "heavy_partial_oracle_ok",
    "wrong_pin_control_ok",
    "artifact_identity_ok",
    "reader_matches_source_artifact",
    "cross_generation_isolation_ok",
    "redaction_self_check_ok",
)
DIAGNOSTIC_CONTROL_KEYS = (
    "wrong_pin_control_ok",
    "cross_generation_isolation_ok",
    "artifact_identity_unchanged",
    "reader_matches_source_artifact",
    "artifact_identity_checked",
)
DIAGNOSTIC_OVERLAP_BY_REPEAT_KEYS = (
    "actual_overlap",
    "heavy_requests",
    "heavy_overlapping_light_count",
    "heavy_light_overlapping_pairs",
    "light_events_overlapped_by_heavy_count",
    "heavy_completed_during_light_count",
)
DIAGNOSTIC_PHASES = ("light_alone", "mixed_light", "mixed_heavy")
DIAGNOSTIC_MAX_BY_REPEAT = 64
DIAGNOSTIC_MAX_FAILING_EVENTS = 16
SAFE_OPCODES = {
    "file_window",
    "search_unique",
    "search_no_hit",
    "xref_point",
    "file_symbols",
    "refs_page",
    "heavy_search",
}
SAFE_OUTCOMES = {"success", "partial", "busy", "error"}
SAFE_ERROR_CLASSES = {"none", "transport", "timeout", "invalid_json", "busy", "http_error"}
SAFE_WORKLOAD_CLASSES = {"light", "heavy"}
SAFE_SUBPROCESS_ERROR_TYPES = {"TimeoutExpired", "OSError", "FileNotFoundError", "PermissionError", "ValueError"}


def _diag_bool(value):
    return value if isinstance(value, bool) else None


def _diag_int(value):
    return value if isinstance(value, int) and not isinstance(value, bool) else None


def _diag_safe_string(value, allowed):
    return value if isinstance(value, str) and value in allowed else None


def _safe_outcomes(summary):
    outcomes = summary.get("outcomes") if isinstance(summary, dict) else None
    return {
        key: _diag_int(outcomes.get(key)) if isinstance(outcomes, dict) else None
        for key in ("success", "partial", "busy", "error")
    }


def _extract_diagnostic_fields(report):
    verdict_raw = report.get("verdict") if isinstance(report.get("verdict"), dict) else {}
    verdict = {key: _diag_bool(verdict_raw.get(key)) for key in DIAGNOSTIC_VERDICT_KEYS}
    controls_raw = report.get("controls") if isinstance(report.get("controls"), dict) else {}
    controls = {
        key: _diag_bool(controls_raw.get(key))
        for key in DIAGNOSTIC_CONTROL_KEYS
        if isinstance(controls_raw.get(key), bool)
    }
    phases = report.get("phases") if isinstance(report.get("phases"), dict) else {}
    overlap_raw = phases.get("overlap") if isinstance(phases.get("overlap"), dict) else {}
    by_repeat = []
    raw_by_repeat = overlap_raw.get("by_repeat")
    if isinstance(raw_by_repeat, list):
        for index, item in enumerate(raw_by_repeat[:DIAGNOSTIC_MAX_BY_REPEAT]):
            if not isinstance(item, dict):
                continue
            entry = {"repeat": index}
            for key in DIAGNOSTIC_OVERLAP_BY_REPEAT_KEYS:
                if key == "actual_overlap":
                    entry[key] = _diag_bool(item.get(key))
                else:
                    entry[key] = _diag_int(item.get(key))
            by_repeat.append(entry)
    overlap = {
        "all_mixed_repeats_actual_overlap": _diag_bool(
            overlap_raw.get("all_mixed_repeats_actual_overlap")
        ),
        "total_heavy_overlapping_light": _diag_int(overlap_raw.get("total_heavy_overlapping_light")),
        "total_heavy_light_overlapping_pairs": _diag_int(
            overlap_raw.get("total_heavy_light_overlapping_pairs")
        ),
        "total_light_events_overlapped_by_heavy": _diag_int(
            overlap_raw.get("total_light_events_overlapped_by_heavy")
        ),
        "total_heavy_completed_during_light": _diag_int(
            overlap_raw.get("total_heavy_completed_during_light")
        ),
        "by_repeat": by_repeat,
    }
    summaries_raw = phases.get("summary") if isinstance(phases.get("summary"), dict) else {}
    phase_summaries = []
    for phase in DIAGNOSTIC_PHASES:
        summary = summaries_raw.get(phase) if isinstance(summaries_raw.get(phase), dict) else {}
        phase_summaries.append(
            {
                "phase": phase,
                "requests": _diag_int(summary.get("requests")),
                "outcomes": _safe_outcomes(summary),
                "oracle_all_ok": _diag_bool(summary.get("oracle_all_ok")),
            }
        )
    events_raw = phases.get("events") if isinstance(phases.get("events"), dict) else {}
    failing_events = []
    failing_count = 0
    for phase in DIAGNOSTIC_PHASES:
        events = events_raw.get(phase) if isinstance(events_raw.get(phase), list) else []
        for event in events:
            if not isinstance(event, dict):
                continue
            if event.get("oracle_ok") is not True:
                failing_count += 1
                if len(failing_events) < DIAGNOSTIC_MAX_FAILING_EVENTS:
                    failing_events.append(
                        {
                            "phase": phase,
                            "repeat": _diag_int(event.get("repeat")),
                            "workload_class": _diag_safe_string(
                                event.get("workload_class"), SAFE_WORKLOAD_CLASSES
                            ),
                            "opcode": _diag_safe_string(event.get("opcode"), SAFE_OPCODES),
                            "outcome": _diag_safe_string(event.get("outcome"), SAFE_OUTCOMES),
                            "http_status": _diag_int(event.get("http_status")),
                            "error_class": _diag_safe_string(
                                event.get("error_class"), SAFE_ERROR_CLASSES
                            ),
                            "oracle_ok": _diag_bool(event.get("oracle_ok")),
                        }
                    )
    failing_overlap_repeats = [
        item["repeat"]
        for item in by_repeat
        if item.get("actual_overlap") is not True
    ]
    return {
        "verdict": verdict,
        "controls": controls,
        "overlap": overlap,
        "phase_summaries": phase_summaries,
        "failing_events": failing_events,
        "failing_event_count": failing_count,
        "failing_overlap_repeats": failing_overlap_repeats,
    }


def _safe_stdout_error(stdout):
    text = stdout if isinstance(stdout, str) else ""
    if not text.strip():
        return "empty", None
    try:
        parsed = json.loads(text)
    except Exception:
        return "non_json", None
    if isinstance(parsed, dict) and parsed.get("ok") is False and isinstance(parsed.get("error"), dict):
        code = parsed["error"].get("code")
        if isinstance(code, str) and code and len(code) <= 64 and code.isascii() and all(
            ch.isalnum() or ch == "_" for ch in code
        ):
            return "typed_error", code
        return "json_other", None
    return "json_other", None


def _safe_stderr_state(stderr):
    return "empty" if not stderr else "nonempty"


def synthetic_failure_diagnostic(
    *,
    returncode,
    report_path,
    stdout="",
    stderr="",
    subprocess_error=None,
    report=None,
):
    stdout_state, error_code = _safe_stdout_error(stdout)
    base = {
        "kind": DIAGNOSTIC_KIND,
        "returncode": _diag_int(returncode),
        "report_state": "not_read",
        "reasons": [],
        "status": None,
        "verdict": {},
        "controls": {},
        "overlap": {},
        "phase_summaries": [],
        "failed_verdict_keys": [],
        "failing_events": [],
        "failing_event_count": 0,
        "failing_overlap_repeats": [],
        "error_state": "none",
        "error_code": error_code,
        "subprocess_error": None,
        "stdout_state": stdout_state,
        "stderr_state": _safe_stderr_state(stderr),
    }
    if subprocess_error is not None:
        exc_type = type(subprocess_error).__name__
        safe_type = exc_type if exc_type in SAFE_SUBPROCESS_ERROR_TYPES else "Exception"
        timeout_value = getattr(subprocess_error, "timeout", None)
        safe_timeout = None
        if isinstance(timeout_value, (int, float)) and not isinstance(timeout_value, bool):
            safe_timeout = timeout_value
        base["report_state"] = "not_read"
        base["reasons"] = ["subprocess_error"]
        base["error_state"] = "subprocess_error"
        base["error_code"] = None
        base["subprocess_error"] = {"type": safe_type, "timeout_s": safe_timeout}
        return base
    if report is None:
        path = Path(report_path) if report_path else None
        if path is None or not path.exists():
            base["report_state"] = "missing"
            base["reasons"] = ["missing_report"]
            if error_code is not None:
                base["error_state"] = "typed_error"
                base["reasons"].append("harness_error")
            return base
        try:
            report = json.loads(path.read_text(encoding="utf-8"))
        except Exception:
            base["report_state"] = "invalid_json"
            base["reasons"] = ["invalid_report"]
            if error_code is not None:
                base["error_state"] = "typed_error"
                base["reasons"].append("harness_error")
            return base
    if not isinstance(report, dict):
        base["report_state"] = "invalid_report"
        base["reasons"] = ["invalid_report"]
        if error_code is not None:
            base["error_state"] = "typed_error"
            base["reasons"].append("harness_error")
        return base
    fields = _extract_diagnostic_fields(report)
    base.update(fields)
    status = report.get("status")
    if status not in ("passed", "failed"):
        base["report_state"] = "invalid_report"
        base["reasons"] = ["invalid_report"]
        return base
    base["status"] = status
    if status != "failed":
        base["report_state"] = "unexpected_status"
        base["reasons"] = ["unexpected_report_status"]
        return base
    base["report_state"] = "status_failed"
    reasons = []
    verdict = fields["verdict"]
    overlap = fields["overlap"]
    overlap_failed = (
        verdict.get("actual_overlap_all_mixed_repeats") is False
        or overlap.get("all_mixed_repeats_actual_overlap") is False
        or bool(fields["failing_overlap_repeats"])
    )
    if overlap_failed:
        reasons.append("overlap_missing")
    oracle_failed = (
        any(
            verdict.get(key) is False
            for key in (
                "light_alone_oracle_all_ok",
                "mixed_light_oracle_all_ok",
                "light_parity_ok",
                "heavy_partial_oracle_ok",
            )
        )
        or fields["failing_event_count"] > 0
        or any(item.get("oracle_all_ok") is False for item in fields["phase_summaries"])
    )
    if oracle_failed:
        reasons.append("oracle_failed")
    failed_verdict_keys = [
        key
        for key in DIAGNOSTIC_VERDICT_KEYS
        if verdict.get(key) is False
        and key
        not in {
            "actual_overlap_all_mixed_repeats",
            "light_alone_oracle_all_ok",
            "mixed_light_oracle_all_ok",
            "light_parity_ok",
            "heavy_partial_oracle_ok",
        }
    ]
    base["failed_verdict_keys"] = failed_verdict_keys
    if not reasons:
        reasons.append("report_status_failed")
    base["reasons"] = reasons
    return base


def format_failure_diagnostic(diag):
    return (
        "synthetic benchmark failure diagnostic: "
        f"rc={diag.get('returncode')} report_state={diag.get('report_state')} "
        f"reasons={','.join(diag.get('reasons') or [])} "
        f"diagnostic={json.dumps(diag, ensure_ascii=True, sort_keys=True, separators=(',', ':'))}"
    )


def _redaction_violation(text, forbidden_markers):
    for marker in forbidden_markers or ():
        if isinstance(marker, str) and marker and marker in text:
            return True
    return False


def assert_synthetic_result(
    returncode,
    report_path,
    *,
    stdout="",
    stderr="",
    forbidden_markers=(),
):
    if returncode == 0:
        return
    diag = synthetic_failure_diagnostic(
        returncode=returncode,
        report_path=report_path,
        stdout=stdout,
        stderr=stderr,
    )
    text = format_failure_diagnostic(diag)
    if _redaction_violation(text, forbidden_markers):
        raise AssertionError("synthetic benchmark failure diagnostic redaction violation")
    raise AssertionError(text)


def format_subprocess_exception(exc, *, forbidden_markers=()):
    diag = synthetic_failure_diagnostic(
        returncode=getattr(exc, "returncode", None),
        report_path=None,
        stdout=getattr(exc, "stdout", ""),
        stderr=getattr(exc, "stderr", ""),
        subprocess_error=exc,
    )
    text = format_failure_diagnostic(diag)
    if _redaction_violation(text, forbidden_markers):
        raise AssertionError("synthetic benchmark failure diagnostic redaction violation")
    return text


def _is_windows_reserved_name(name: str) -> bool:
    base = name.rstrip(" .").split(".", 1)[0].upper()
    if base in {"CON", "PRN", "AUX", "NUL"}:
        return True
    return len(base) == 4 and base[:3] in ("COM", "LPT") and base[3] in "123456789"


def _path_within(child: Path, parent: Path) -> bool:
    try:
        child.resolve().relative_to(parent.resolve())
        return True
    except ValueError:
        return False


def write_controlled_report_new(path_text: str, obj, protected_roots=()) -> Path:
    if not isinstance(path_text, str) or not path_text or path_text == "-":
        raise AssertionError("controlled report output must be a new file path")
    raw = Path(path_text)
    if str(raw) in ("", ".") or raw.name in ("", ".", ".."):
        raise AssertionError("invalid controlled report output path")
    for part in raw.parts:
        if part not in ("/", "\\") and _is_windows_reserved_name(part):
            raise AssertionError("reserved output name")
    if os.path.lexists(str(raw)):
        if os.path.islink(str(raw)):
            raise AssertionError("symlink output path")
        raise AssertionError("output path exists")
    if raw.is_symlink():
        raise AssertionError("symlink output path")
    probe = raw.absolute()
    current = Path(probe.anchor) if probe.anchor else Path()
    for part in probe.parts[len(current.parts) if current.anchor else 0 :]:
        current = current / part
        if os.path.islink(str(current)):
            raise AssertionError("symlink output ancestor")
        if current.exists() and current != probe and not current.is_dir():
            raise AssertionError("output ancestor is not a directory")
    if not raw.parent.is_dir():
        raise AssertionError("output parent missing")
    resolved = raw.absolute().resolve()
    for root in protected_roots:
        if root is not None and _path_within(resolved, Path(root)):
            raise AssertionError("output inside protected tree")
    data = json.dumps(obj, ensure_ascii=True, indent=2) + "\n"
    try:
        fd = os.open(str(raw), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    except FileExistsError:
        raise AssertionError("output path exists")
    with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as handle:
        handle.write(data)
    return raw


class UnitTest(unittest.TestCase):
    def test_percentile_and_latency_summary(self):
        values = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0]
        self.assertEqual(B.percentile(values, 0.50), 5.0)
        self.assertEqual(B.percentile(values, 0.95), 10.0)
        self.assertIsNone(B.percentile([], 0.95))
        summary = B.latency_summary([1.0, 2.0, 3.0])
        self.assertEqual(summary["count"], 3)
        self.assertEqual(summary["p50_ms"], 2.0)
        self.assertEqual(V.latency_summary([1.0, 2.0, 3.0]), summary)

    def test_classification_separates_partial_busy_error_and_success(self):
        outcome, partial = B.classify_outcome(
            "/api/v1/search", 200, {"complete": False, "truncated": True}, "none"
        )
        self.assertEqual((outcome, partial), ("partial", True))
        outcome, partial = B.classify_outcome(
            "/api/v1/search", 200, {"complete": True, "truncated": False}, "none"
        )
        self.assertEqual((outcome, partial), ("success", False))
        outcome, partial = B.classify_outcome(
            "/api/v1/refs", 200, {"complete": False, "truncated": False}, "none"
        )
        self.assertEqual((outcome, partial), ("partial", True))
        outcome, partial = B.classify_outcome("/api/v1/search", 503, {"code": "busy"}, "busy")
        self.assertEqual((outcome, partial), ("busy", None))
        outcome, partial = B.classify_outcome("/api/v1/search", 0, None, "timeout")
        self.assertEqual((outcome, partial), ("error", None))
        outcome, partial = B.classify_outcome("/api/v1/search", 500, {"code": "internal"}, "http_error")
        self.assertEqual((outcome, partial), ("error", None))
        # Verifier classification invariant matches the benchmark classifier.
        self.assertEqual(V.expected_outcome(200, "none", True), "partial")
        self.assertEqual(V.expected_outcome(200, "none", False), "success")
        self.assertEqual(V.expected_outcome(503, "busy", None), "busy")
        self.assertEqual(V.expected_outcome(0, "timeout", None), "error")

    def test_oracle_evaluator_accepts_raw_truth_and_rejects_mismatch(self):
        pin = "gen-test"
        file_q = {
            "oracle": {
                "kind": "file_window",
                "path": "src/a.c",
                "start_line": 0,
                "end_line": 2,
                "total_lines": 3,
                "lines": ["aa", "bb"],
                "expected_outcome": "success",
            }
        }
        ok = B.evaluate_oracle(
            file_q,
            pin,
            {
                "status": 200,
                "outcome": "success",
                "payload": {
                    "snapshot_id": pin,
                    "path": "src/a.c",
                    "start_line": 0,
                    "end_line": 2,
                    "total_lines": 3,
                    "lines": ["aa", "bb"],
                },
            },
        )
        self.assertTrue(ok)
        bad = copy.deepcopy(
            {
                "status": 200,
                "outcome": "success",
                "payload": {
                    "snapshot_id": pin,
                    "path": "src/a.c",
                    "start_line": 0,
                    "end_line": 2,
                    "total_lines": 3,
                    "lines": ["aa", "WRONG"],
                },
            }
        )
        self.assertFalse(B.evaluate_oracle(file_q, pin, bad))
        heavy_q = {
            "oracle": {
                "kind": "heavy_search_partial",
                "expected_limit": 2,
                "expected_hits_count": 2,
                "hits_digest_sha256": B.canonical_digest([{"path": "a"}, {"path": "b"}]),
                "expected_outcome": "partial",
            }
        }
        heavy_ok = B.evaluate_oracle(
            heavy_q,
            pin,
            {
                "status": 200,
                "outcome": "partial",
                "payload": {
                    "snapshot_id": pin,
                    "hits": [{"path": "a"}, {"path": "b"}],
                    "complete": False,
                    "truncated": True,
                    "candidate_files": 1,
                    "scanned_files": 1,
                },
            },
        )
        self.assertTrue(heavy_ok)
        heavy_as_success = {
            "status": 200,
            "outcome": "success",
            "payload": {
                "snapshot_id": pin,
                "hits": [{"path": "a"}, {"path": "b"}],
                "complete": False,
                "truncated": True,
                "candidate_files": 1,
                "scanned_files": 1,
            },
        }
        self.assertFalse(B.evaluate_oracle(heavy_q, pin, heavy_as_success))

    def test_redaction_self_check_rejects_leak_and_output_guard_refuses_overwrite(self):
        with self.assertRaises(B.BenchError) as ctx:
            B.redaction_self_check({"a": "secret_private_path"}, {"secret_private_path"})
        self.assertEqual(ctx.exception.code, "redaction_self_check_failed")
        self.assertTrue(B.redaction_self_check({"a": "safe"}, {"secret_private_path"})["self_check_ok"])
        with tempfile.TemporaryDirectory() as tmp:
            existing = Path(tmp) / "existing.json"
            existing.write_text("keep\n", encoding="utf-8")
            with self.assertRaises(B.BenchError) as ctx:
                B.output_guard(str(existing))
            self.assertEqual(ctx.exception.code, "output_exists")
            self.assertEqual(existing.read_text(encoding="utf-8"), "keep\n")
            dangling = Path(tmp) / "dangling.json"
            try:
                dangling.symlink_to(Path(tmp) / "missing-target.json")
            except (OSError, NotImplementedError) as exc:
                self.skipTest(f"symlink unavailable: {exc}")
            with self.assertRaises(B.BenchError) as ctx:
                B.output_guard(str(dangling))
            self.assertEqual(ctx.exception.code, "output_symlink")
            self.assertFalse((Path(tmp) / "missing-target.json").exists())

    def test_config_validation_rejects_warmup_repeat_and_oversized_workload(self):
        base = base_config()
        B.validate_config(base)
        for mutate in (
            lambda c: c.update({"repeats": 2}),
            lambda c: c.update({"repeats": 6}),
            lambda c: c.update({"warmup_passes": 0}),
            lambda c: c.update({"warmup_passes": 4}),
            lambda c: c.update({"light_queries": c["light_queries"][:5]}),
            lambda c: c.update({"light_queries": c["light_queries"] * 3}),
            lambda c: c.update({"heavy_max_requests_per_worker": 0}),
            lambda c: c.update({"heavy_max_requests_per_worker": 17}),
            lambda c: c.update({"light_concurrency": 9}),
            lambda c: c.update({"heavy_concurrency": 9}),
            lambda c: c.update({"light_concurrency": 7, "heavy_concurrency": 7}),
            lambda c: c.update({"light_rounds_per_block": 9}),
            lambda c: c.update({"phase_timeout_s": 0.001}),
            lambda c: c.update({"phase_timeout_s": 61}),
            lambda c: c.update({"http_timeout_s": 0}),
            lambda c: c.update({"http_timeout_s": 61}),
        ):
            bad = copy.deepcopy(base)
            mutate(bad)
            with self.assertRaises(B.BenchError) as ctx:
                B.validate_config(bad)
            self.assertEqual(ctx.exception.code, "config_invalid", ctx.exception.message)

    def test_public_workload_labels_are_fixed_and_sentinel_rejected(self):
        marker = "/synthetic/private/sentinel-123"
        for fixture_kind, labels in B.FIXED_PUBLIC_LABELS.items():
            good = base_config()
            good.update(copy.deepcopy(labels))
            B.validate_config(good, fixture_kind)
            for key in ("public_workload_id", "pin_alias"):
                bad = copy.deepcopy(good)
                bad[key] = marker
                with self.assertRaises(B.BenchError) as ctx:
                    B.validate_config(bad, fixture_kind)
                self.assertEqual(ctx.exception.code, "config_invalid")
                self.assertNotIn(marker, ctx.exception.message)
            bad = copy.deepcopy(good)
            bad["mount_aliases"] = [marker]
            with self.assertRaises(B.BenchError) as ctx:
                B.validate_config(bad, fixture_kind)
            self.assertEqual(ctx.exception.code, "config_invalid")
            self.assertNotIn(marker, ctx.exception.message)
        # Private params sentinel is collected for leak checking; redaction
        # failure never echoes the leaked marker.
        good = base_config()
        good.update(copy.deepcopy(B.FIXED_PUBLIC_LABELS["authorized_existing_fixed_snapshot"]))
        good["light_queries"][0]["params"]["path"] = marker
        forbidden = B.collect_forbidden_strings(good, [])
        self.assertIn(marker, forbidden)
        with self.assertRaises(B.BenchError) as ctx:
            B.redaction_self_check({"public": marker}, forbidden)
        self.assertEqual(ctx.exception.code, "redaction_self_check_failed")
        self.assertNotIn(marker, ctx.exception.message)
        self.assertIn("redaction_self_check_failed", ctx.exception.code)

    def test_reader_source_artifact_content_fingerprint_good_and_changed_copy(self):
        def write_index(root: Path, manifest_text: str, sqlite_bytes: bytes) -> None:
            gen = root / "generations" / "gen-x"
            gen.mkdir(parents=True)
            (root / "CURRENT").write_text("gen-x\n", encoding="utf-8")
            (gen / "manifest.json").write_text(manifest_text, encoding="utf-8")
            (gen / "index.sqlite").write_bytes(sqlite_bytes)
            (gen / "index.sqlite-wal").write_bytes(b"wal")
            (gen / "index.sqlite-shm").write_bytes(b"transient-shm")
            (gen / "content.bin").write_bytes(b"pack-bytes")
            (gen / "seg-0.xtg").write_bytes(b"segment")
            (root / ".reader-leases").mkdir()

        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "source"
            reader = Path(tmp) / "reader"
            write_index(source, '{"generation":"gen-x"}\n', b"sqlite-source")
            shutil.copytree(source, reader)
            # Different mtimes/inodes must not matter; relativepath+size+sha does.
            source_fp, reader_fp = B.validate_reader_artifact_identity(source, reader)
            self.assertEqual(source_fp, reader_fp)
            # Transient shm/leases differences are excluded from immutable content.
            (reader / "generations" / "gen-x" / "index.sqlite-shm").write_bytes(b"changed-shm")
            (reader / ".reader-leases" / "stale.lease").write_text("x", encoding="utf-8")
            self.assertTrue(B.compare_reader_and_source_fingerprint(B.artifact_content_fingerprint(source), B.artifact_content_fingerprint(reader)))
            # Changing any immutable file (manifest/sqlite/wal/pack/segment) must
            # be a typed blocker before a reader can start.
            for rel, data in (
                ("manifest.json", b'{"generation":"gen-x","tampered":true}\n'),
                ("index.sqlite", b"sqlite-tampered"),
                ("index.sqlite-wal", b"wal-tampered"),
                ("content.bin", b"pack-tampered"),
                ("seg-0.xtg", b"segment-tampered"),
            ):
                changed = Path(tmp) / f"changed-{rel.replace('.', '-')}"
                shutil.copytree(reader, changed)
                (changed / "generations" / "gen-x" / rel).write_bytes(data)
                with self.assertRaises(B.BenchError) as ctx:
                    B.validate_reader_artifact_identity(source, changed)
                self.assertEqual(ctx.exception.code, "reader_artifact_mismatch")

    def test_collect_forbidden_strings_excludes_public_enums_but_keeps_private(self):
        config = {
            "schema": B.CONFIG_SCHEMA,
            "public_workload_id": "public-id",
            "pin_alias": "pin-current",
            "mount_aliases": ["repo-a"],
            "light_queries": [
                {
                    "alias": "L01",
                    "opcode": "file_window",
                    "endpoint": "/api/v1/file",
                    "params": {"path": "/private/src/x.c"},
                    "oracle": {"kind": "file_window", "lines": ["secret line"]},
                }
            ],
        }
        forbidden = B.collect_forbidden_strings(config, ["gen-actual-pin"])
        self.assertIn("/private/src/x.c", forbidden)
        self.assertIn("secret line", forbidden)
        self.assertIn("gen-actual-pin", forbidden)
        self.assertNotIn("public-id", forbidden)
        self.assertNotIn("pin-current", forbidden)
        self.assertNotIn("repo-a", forbidden)
        self.assertNotIn("file_window", forbidden)


class FailureDiagnosticTest(unittest.TestCase):
    def _run_gate_subprocess(self, report_path, returncode, *, sentinel, stdout="", stderr="", forbidden=()):
        code = (
            "import sys; sys.path.insert(0, sys.argv[1]); "
            "import test_bench_musl_mixed_workload as T; "
            "T.assert_synthetic_result(int(sys.argv[3]), sys.argv[2], stdout=sys.argv[4], "
            "stderr=sys.argv[5], forbidden_markers=sys.argv[6:])"
        )
        proc = subprocess.run(
            [
                sys.executable,
                "-c",
                code,
                str(TOOLS),
                str(report_path),
                str(returncode),
                stdout,
                stderr,
                sentinel,
                *[str(item) for item in forbidden],
            ],
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertNotEqual(proc.returncode, 0)
        combined = proc.stdout + proc.stderr
        self.assertNotIn(sentinel, combined)
        for marker in forbidden:
            self.assertNotIn(str(marker), combined)
        return combined

    def _report(self, *, overlap=True, oracle=True):
        verdict = {
            "actual_overlap_all_mixed_repeats": bool(overlap),
            "light_alone_oracle_all_ok": True,
            "mixed_light_oracle_all_ok": True,
            "light_parity_ok": True,
            "heavy_partial_oracle_ok": bool(oracle),
            "wrong_pin_control_ok": True,
            "artifact_identity_ok": True,
            "reader_matches_source_artifact": True,
            "cross_generation_isolation_ok": True,
            "redaction_self_check_ok": True,
        }
        by_repeat = [
            {
                "actual_overlap": bool(overlap),
                "heavy_requests": 32,
                "heavy_overlapping_light_count": 32 if overlap else 0,
                "heavy_light_overlapping_pairs": 240 if overlap else 0,
                "light_events_overlapped_by_heavy_count": 32 if overlap else 0,
                "heavy_completed_during_light_count": 31 if overlap else 0,
            }
            for _ in range(3)
        ]
        events = {
            "light_alone": [{"opcode": "file_window", "repeat": 0, "oracle_ok": True}],
            "mixed_light": [{"opcode": "search_unique", "repeat": 0, "oracle_ok": True}],
            "mixed_heavy": [
                {
                    "opcode": "heavy_search",
                    "repeat": 1,
                    "workload_class": "heavy",
                    "outcome": "partial",
                    "http_status": 200,
                    "error_class": "none",
                    "oracle_ok": bool(oracle),
                }
            ],
        }
        return {
            "schema": B.SCHEMA,
            "status": "failed",
            "verdict": verdict,
            "controls": {
                "wrong_pin_control_ok": True,
                "cross_generation_isolation_ok": True,
                "artifact_identity_unchanged": True,
                "reader_matches_source_artifact": True,
                "artifact_identity_checked": True,
            },
            "phases": {
                "overlap": {
                    "all_mixed_repeats_actual_overlap": bool(overlap),
                    "total_heavy_overlapping_light": 96 if overlap else 0,
                    "total_heavy_light_overlapping_pairs": 719 if overlap else 0,
                    "total_light_events_overlapped_by_heavy": 96 if overlap else 0,
                    "total_heavy_completed_during_light": 93 if overlap else 0,
                    "by_repeat": by_repeat,
                },
                "summary": {
                    "light_alone": {"requests": 144, "outcomes": {"success": 144, "partial": 0, "busy": 0, "error": 0}, "oracle_all_ok": True},
                    "mixed_light": {"requests": 144, "outcomes": {"success": 144, "partial": 0, "busy": 0, "error": 0}, "oracle_all_ok": True},
                    "mixed_heavy": {"requests": 96, "outcomes": {"success": 0, "partial": 96, "busy": 0, "error": 0}, "oracle_all_ok": bool(oracle)},
                },
                "events": events,
            },
        }

    def test_overlap_missing_and_oracle_failed_reports_are_readable_and_nonzero(self):
        sentinel = "PRIVATE_EVIDENCE_SENTINEL_172_DO_NOT_ECHO"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            overlap_report = self._report(overlap=False, oracle=True)
            overlap_report["private_evidence"] = sentinel
            overlap_report["phases"]["events"]["mixed_heavy"][0]["private_path"] = sentinel
            overlap_path = root / "overlap-failed.json"
            write_controlled_report_new(str(overlap_path), overlap_report)
            with self.assertRaises(AssertionError) as ctx:
                assert_synthetic_result(1, overlap_path, stdout="", stderr=sentinel, forbidden_markers=(sentinel, str(root)))
            text = str(ctx.exception)
            self.assertIn("report_state=status_failed", text)
            self.assertIn("overlap_missing", text)
            self.assertIn('"actual_overlap_all_mixed_repeats":false', text)
            self.assertIn('"heavy_requests":32', text)
            self.assertNotIn(sentinel, text)
            self.assertNotIn(str(root), text)
            combined = self._run_gate_subprocess(
                overlap_path, 1, sentinel=sentinel, stderr=sentinel, forbidden=(root,)
            )
            self.assertIn("overlap_missing", combined)
            self.assertIn("report_state=status_failed", combined)
            oracle_report = self._report(overlap=True, oracle=False)
            oracle_report["private_evidence"] = sentinel
            oracle_report["phases"]["events"]["mixed_heavy"][0]["raw_response"] = sentinel
            oracle_path = root / "oracle-failed.json"
            write_controlled_report_new(str(oracle_path), oracle_report)
            with self.assertRaises(AssertionError) as ctx:
                assert_synthetic_result(1, oracle_path, stdout="", stderr="", forbidden_markers=(sentinel, str(root)))
            text = str(ctx.exception)
            self.assertIn("report_state=status_failed", text)
            self.assertIn("oracle_failed", text)
            self.assertIn('"heavy_partial_oracle_ok":false', text)
            self.assertIn('"failing_event_count":1', text)
            self.assertIn('"repeat":1', text)
            self.assertNotIn(sentinel, text)
            combined = self._run_gate_subprocess(
                oracle_path, 1, sentinel=sentinel, forbidden=(root,)
            )
            self.assertIn("oracle_failed", combined)
            self.assertIn("report_state=status_failed", combined)
            self.assertIn('"repeat":1', combined)

    def test_missing_invalid_report_and_typed_subprocess_error_branches(self):
        sentinel = "PRIVATE_SENTINEL_172_PATH_OR_OUTPUT"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            missing = root / "missing-report.json"
            with self.assertRaises(AssertionError) as ctx:
                assert_synthetic_result(1, missing, stdout="", stderr="", forbidden_markers=(str(root), sentinel))
            text = str(ctx.exception)
            self.assertIn("report_state=missing", text)
            self.assertIn("reasons=missing_report", text)
            self.assertIn('"stdout_state":"empty"', text)
            self.assertIn('"stderr_state":"empty"', text)
            self.assertNotIn(sentinel, text)
            combined = self._run_gate_subprocess(
                missing, 1, sentinel=sentinel, forbidden=(root,)
            )
            self.assertIn("report_state=missing", combined)
            self.assertIn("missing_report", combined)
            invalid = root / "invalid-report.json"
            invalid.write_text(sentinel, encoding="utf-8")
            with self.assertRaises(AssertionError) as ctx:
                assert_synthetic_result(1, invalid, stdout="", stderr=sentinel, forbidden_markers=(sentinel, str(root)))
            text = str(ctx.exception)
            self.assertIn("report_state=invalid_json", text)
            self.assertIn("reasons=invalid_report", text)
            self.assertNotIn(sentinel, text)
            combined = self._run_gate_subprocess(
                invalid, 1, sentinel=sentinel, stderr=sentinel, forbidden=(root,)
            )
            self.assertIn("report_state=invalid_json", combined)
            self.assertIn("invalid_report", combined)
            typed_stdout = json.dumps({"ok": False, "status": "failed", "schema": B.SCHEMA, "error": {"code": "fixture_index_failed", "message": sentinel}})
            with self.assertRaises(AssertionError) as ctx:
                assert_synthetic_result(2, missing, stdout=typed_stdout, stderr="", forbidden_markers=(sentinel, str(root)))
            text = str(ctx.exception)
            self.assertIn("report_state=missing", text)
            self.assertIn("harness_error", text)
            self.assertIn('"error_state":"typed_error"', text)
            self.assertIn('"error_code":"fixture_index_failed"', text)
            self.assertNotIn(sentinel, text)
            combined = self._run_gate_subprocess(
                missing, 2, sentinel=sentinel, stdout=typed_stdout, forbidden=(root,)
            )
            self.assertIn("typed_error", combined)
            self.assertIn("fixture_index_failed", combined)
            passed = root / "rc1-passed.json"
            passed_report = self._report(overlap=True, oracle=True)
            passed_report["status"] = "passed"
            write_controlled_report_new(str(passed), passed_report)
            with self.assertRaises(AssertionError) as ctx:
                assert_synthetic_result(1, passed, stdout="", stderr="", forbidden_markers=(sentinel, str(root)))
            text = str(ctx.exception)
            self.assertIn("report_state=unexpected_status", text)
            self.assertIn("unexpected_report_status", text)
            combined = self._run_gate_subprocess(
                passed, 1, sentinel=sentinel, forbidden=(root,)
            )
            self.assertIn("report_state=unexpected_status", combined)
            self.assertIn("unexpected_report_status", combined)
            exc = subprocess.TimeoutExpired(cmd=[str(root / sentinel)], timeout=7, output=sentinel.encode())
            typed = format_subprocess_exception(exc, forbidden_markers=(sentinel, str(root)))
            self.assertIn("subprocess_error", typed)
            self.assertIn('"type":"TimeoutExpired"', typed)
            self.assertIn('"timeout_s":7', typed)
            self.assertNotIn(sentinel, typed)
            self.assertNotIn(str(root), typed)

    def test_controlled_report_output_guard_new_tree_external_and_reserved(self):
        import stat
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            report = self._report(overlap=False, oracle=True)
            protected = root / "protected-tree"
            protected.mkdir()
            existing = root / "existing.json"
            existing.write_text("keep", encoding="utf-8")
            with self.assertRaises(AssertionError):
                write_controlled_report_new(str(existing), report)
            self.assertEqual(existing.read_text(encoding="utf-8"), "keep")
            for name in ("CON", "NUL", "aux.txt", "LPT1", "COM9.log", "PRN."):
                with self.assertRaises(AssertionError):
                    write_controlled_report_new(str(root / name), report)
            with self.assertRaises(AssertionError):
                write_controlled_report_new(str(protected / "inside.json"), report, [protected])
            link = root / "dangling.json"
            try:
                link.symlink_to(root / "no-target.json")
            except (OSError, NotImplementedError):
                link = None
            if link is not None:
                with self.assertRaises(AssertionError):
                    write_controlled_report_new(str(link), report)
            out = root / "fresh-controlled-report.json"
            written = write_controlled_report_new(str(out), report)
            self.assertEqual(written, out)
            self.assertEqual(json.loads(out.read_text(encoding="utf-8")), report)
            if os.name != "nt":
                self.assertEqual(stat.S_IMODE(out.stat().st_mode), 0o600)
            with self.assertRaises(AssertionError):
                write_controlled_report_new(str(out), {"status": "passed"})
            self.assertEqual(json.loads(out.read_text(encoding="utf-8")), report)


class SyntheticFixtureTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.binary = default_binary()
        if not cls.binary or not Path(cls.binary).is_file():
            raise unittest.SkipTest("XREF_BIN not available for synthetic mixed workload smoke")
        cls.tmp = tempfile.TemporaryDirectory(prefix="openxref-164-test-")
        root = Path(cls.tmp.name)
        cls.report_path = root / "public-report.json"
        cls.private_path = root / "private-evidence.json"
        forbidden_markers = (str(root), str(cls.private_path), str(cls.binary))
        try:
            result = subprocess.run(
                [
                    sys.executable,
                    str(BENCH),
                    "--fixture",
                    "synthetic",
                    "--binary",
                    cls.binary,
                    "--out",
                    str(cls.report_path),
                    "--private-out",
                    str(cls.private_path),
                ],
                capture_output=True,
                text=True,
                timeout=180,
            )
        except (subprocess.TimeoutExpired, OSError) as exc:
            raise AssertionError(
                format_subprocess_exception(exc, forbidden_markers=forbidden_markers)
            ) from None
        if result.returncode != 0:
            assert_synthetic_result(
                result.returncode,
                cls.report_path,
                stdout=result.stdout or "",
                stderr=result.stderr or "",
                forbidden_markers=forbidden_markers,
            )
        try:
            cls.report = json.loads(cls.report_path.read_text(encoding="utf-8"))
            cls.private = json.loads(cls.private_path.read_text(encoding="utf-8"))
        except Exception:
            diag = synthetic_failure_diagnostic(
                returncode=result.returncode,
                report_path=cls.report_path,
                stdout=result.stdout or "",
                stderr=result.stderr or "",
            )
            text = format_failure_diagnostic(diag)
            if _redaction_violation(text, forbidden_markers):
                raise AssertionError("synthetic benchmark failure diagnostic redaction violation") from None
            raise AssertionError(text) from None

    @classmethod
    def tearDownClass(cls):
        temp_dir = getattr(cls, "tmp", None)
        if temp_dir is not None:
            temp_dir.cleanup()

    def test_synthetic_report_passes_verifier_and_has_required_public_shape(self):
        result = V.validate_report(self.report)
        self.assertTrue(result["ok"])
        exceeded_wall = copy.deepcopy(self.report)
        exceeded_wall["phase_wall_ms"][0]["wall_ms"] = (
            self.report["workload"]["phase_timeout_s"]
            + B.PHASE_CLEANUP_GRACE_S
            + B.PHASE_DEADLINE_TIMING_TOLERANCE_S
        ) * 1000.0 + 1.0
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(exceeded_wall)
        self.assertEqual(ctx.exception.code, "phase_deadline_exceeded")
        self.assertEqual(result["fixture_kind"], "public_synthetic_git_ab")
        self.assertEqual(result["repeats"], 3)
        self.assertGreaterEqual(result["light_query_count"], 6)
        self.assertLessEqual(result["light_query_count"], 12)
        self.assertIs(result["actual_overlap_all_mixed_repeats"], True)
        self.assertGreater(result["total_heavy_overlapping_light"], 0)
        self.assertEqual(result["outcomes"]["mixed_heavy"]["success"], 0)
        self.assertGreater(result["outcomes"]["mixed_heavy"]["partial"], 0)
        self.assertEqual(result["outcomes"]["light_alone"]["error"], 0)
        self.assertEqual(result["outcomes"]["mixed_light"]["error"], 0)
        self.assertIs(result["artifact_reused"], False)
        self.assertIs(self.report["controls"]["cross_generation_isolation_ok"], True)
        self.assertIs(self.report["controls"]["wrong_pin_typed_409"], True)
        self.assertIs(self.report["fixture"]["cross_generation_content_differs"], True)
        # Public output is allowlisted and carries no private paths/tokens/pins.
        public_text = self.report_path.read_text(encoding="utf-8")
        for forbidden in (
            "src/file_0000.c",
            "unique_tok_",
            "hot_signal",
            "pin-a",
            "pin-b",
            "gen-",
        ):
            if forbidden == "pin-a" or forbidden == "pin-b":
                # Aliases are public opaque tokens and allowed in metadata.
                continue
            self.assertNotIn(forbidden, public_text)
        # Private evidence is optional and stays separate.
        self.assertIn("config", self.private)

    def _recompute_overlap_in_report(self, report: dict) -> None:
        repeats = report["workload"]["repeats"]
        items = []
        for repeat_index in range(repeats):
            light = [
                e
                for e in report["phases"]["events"]["mixed_light"]
                if e["repeat"] == repeat_index
            ]
            heavy = [
                e
                for e in report["phases"]["events"]["mixed_heavy"]
                if e["repeat"] == repeat_index
            ]
            items.append(B.compute_overlap(light, heavy))
        report["phases"]["overlap"] = {
            "by_repeat": items,
            "all_mixed_repeats_actual_overlap": all(x["actual_overlap"] for x in items),
            "total_heavy_overlapping_light": sum(x["heavy_overlapping_light_count"] for x in items),
            "total_heavy_light_overlapping_pairs": sum(x["heavy_light_overlapping_pairs"] for x in items),
            "total_light_events_overlapped_by_heavy": sum(
                x["light_events_overlapped_by_heavy_count"] for x in items
            ),
            "total_heavy_completed_during_light": sum(
                x["heavy_completed_during_light_count"] for x in items
            ),
        }

    def test_fake_overlap_mutations_rejected(self):
        report = copy.deepcopy(self.report)
        # Move all heavy events after the light envelope; leave overlap claiming overlap.
        for event in report["phases"]["events"]["mixed_heavy"]:
            shift = 100_000.0
            event["start_ms"] += shift
            event["end_ms"] += shift
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(report)
        self.assertEqual(ctx.exception.code, "overlap_invalid")

        report2 = copy.deepcopy(self.report)
        for event in report2["phases"]["events"]["mixed_heavy"]:
            shift = 100_000.0
            event["start_ms"] += shift
            event["end_ms"] += shift
        self._recompute_overlap_in_report(report2)
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(report2)
        self.assertEqual(ctx.exception.code, "no_actual_overlap")

        # Envelope-overlap-but-zero-pairwise-overlap negative control: split
        # repeat 0 light events into two clusters with a large empty middle gap,
        # then move all heavy repeat-0 events into the gap. The light envelope
        # still spans the heavy interval, but pairwise positive-length overlap
        # with any actual light event is zero; verifier must reject.
        gap = copy.deepcopy(self.report)
        light_r0 = [
            e for e in gap["phases"]["events"]["mixed_light"] if e["repeat"] == 0
        ]
        heavy_r0 = [
            e for e in gap["phases"]["events"]["mixed_heavy"] if e["repeat"] == 0
        ]
        for i, event in enumerate(light_r0):
            duration = float(event["duration_ms"])
            if i < len(light_r0) // 2:
                start = 10.0 + i * 0.01
            else:
                start = 5000.0 + (i - len(light_r0) // 2) * 0.01
            event["start_ms"] = round(start, 3)
            event["end_ms"] = round(start + duration, 3)
            event["duration_ms"] = round(event["end_ms"] - event["start_ms"], 3)
        for event in heavy_r0:
            duration = float(event["duration_ms"])
            start = 1000.0
            event["start_ms"] = round(start, 3)
            event["end_ms"] = round(start + duration, 3)
            event["duration_ms"] = round(event["end_ms"] - event["start_ms"], 3)
        self._recompute_overlap_in_report(gap)
        item0 = gap["phases"]["overlap"]["by_repeat"][0]
        self.assertFalse(item0["actual_overlap"])
        self.assertEqual(item0["heavy_overlapping_light_count"], 0)
        self.assertEqual(item0["heavy_light_overlapping_pairs"], 0)
        self.assertGreaterEqual(item0["heavy_requests"], 1)
        self.assertLessEqual(
            item0["heavy_window_start_ms"], item0["light_window_end_ms"]
        )
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(gap)
        self.assertEqual(ctx.exception.code, "no_actual_overlap")

        # Pairwise count tamper alone is rejected.
        tampered_pairs = copy.deepcopy(self.report)
        tampered_pairs["phases"]["overlap"]["by_repeat"][0][
            "heavy_light_overlapping_pairs"
        ] += 1
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(tampered_pairs)
        self.assertEqual(ctx.exception.code, "overlap_invalid")

    def test_swapped_or_mutated_counts_rejected(self):
        report = copy.deepcopy(self.report)
        report["phases"]["summary"]["light_alone"]["requests"] += 1
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(report)
        self.assertEqual(ctx.exception.code, "aggregate_mismatch")

        swapped = copy.deepcopy(self.report)
        swapped["phases"]["summary"]["mixed_light"], swapped["phases"]["summary"]["mixed_heavy"] = (
            swapped["phases"]["summary"]["mixed_heavy"],
            swapped["phases"]["summary"]["mixed_light"],
        )
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(swapped)
        self.assertEqual(ctx.exception.code, "aggregate_mismatch")

        class_swap = copy.deepcopy(self.report)
        class_swap["phases"]["events"]["mixed_heavy"][0]["workload_class"] = "light"
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(class_swap)
        self.assertEqual(ctx.exception.code, "class_mismatch")

        opcode_swap = copy.deepcopy(self.report)
        opcode_swap["phases"]["events"]["mixed_light"][0]["opcode"] = "heavy_search"
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(opcode_swap)
        self.assertEqual(ctx.exception.code, "class_mismatch")

        latency = copy.deepcopy(self.report)
        latency["phases"]["summary"]["light_alone"]["latency_ms"]["p95_ms"] += 1.0
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(latency)
        self.assertEqual(ctx.exception.code, "aggregate_mismatch")

        overlap = copy.deepcopy(self.report)
        overlap["phases"]["overlap"]["by_repeat"][0]["heavy_overlapping_light_count"] += 1
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(overlap)
        self.assertEqual(ctx.exception.code, "overlap_invalid")

    def test_partial_or_error_counted_as_success_rejected(self):
        # Heavy event partial flag flipped to success.
        report = copy.deepcopy(self.report)
        report["phases"]["events"]["mixed_heavy"][0]["outcome"] = "success"
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(report)
        self.assertEqual(ctx.exception.code, "classification_invalid")

        # Heavy partial all fields flipped to success while keeping oracle true.
        report2 = copy.deepcopy(self.report)
        event = report2["phases"]["events"]["mixed_heavy"][0]
        event["response_partial"] = False
        event["outcome"] = "success"
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(report2)
        self.assertEqual(ctx.exception.code, "classification_invalid")

        # Summary moves partial into success without changing events.
        report3 = copy.deepcopy(self.report)
        mixed = report3["phases"]["summary"]["mixed_heavy"]
        mixed["outcomes"]["success"] += mixed["outcomes"]["partial"]
        mixed["outcomes"]["partial"] = 0
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(report3)
        self.assertEqual(ctx.exception.code, "aggregate_mismatch")

        # Error event cannot claim oracle_ok=true.
        report4 = copy.deepcopy(self.report)
        event = report4["phases"]["events"]["mixed_heavy"][0]
        event["http_status"] = 500
        event["error_class"] = "http_error"
        event["response_partial"] = None
        event["outcome"] = "error"
        event["oracle_ok"] = True
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(report4)
        self.assertEqual(ctx.exception.code, "classification_invalid")

        # Verdict tamper.
        report5 = copy.deepcopy(self.report)
        report5["verdict"]["actual_overlap_all_mixed_repeats"] = False
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_report(report5)
        self.assertEqual(ctx.exception.code, "verdict_mismatch")

    def test_sensitive_field_or_unknown_key_rejected(self):
        for mutate in (
            lambda r: r.update({"private_path": "/tmp/secret"}),
            lambda r: r["workload"].update({"query": "private query"}),
            lambda r: r["phases"]["events"]["light_alone"][0].update({"target": "/api/v1/file?path=x"}),
            lambda r: r["controls"].update({"raw_error": "boom"}),
        ):
            report = copy.deepcopy(self.report)
            mutate(report)
            with self.assertRaises(V.VerifyError) as ctx:
                V.validate_report(report)
            self.assertEqual(ctx.exception.code, "sensitive_field_or_schema_error")

    def test_cli_output_refuses_existing_and_dangling_symlink(self):
        with tempfile.TemporaryDirectory() as tmp:
            existing = Path(tmp) / "existing.json"
            existing.write_text("keep\n", encoding="utf-8")
            result = subprocess.run(
                [
                    sys.executable,
                    str(BENCH),
                    "--fixture",
                    "synthetic",
                    "--binary",
                    self.binary,
                    "--out",
                    str(existing),
                ],
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(result.returncode, 2)
            self.assertEqual(json.loads(result.stdout)["error"]["code"], "output_exists")
            self.assertEqual(existing.read_text(encoding="utf-8"), "keep\n")

            dangling = Path(tmp) / "dangling.json"
            try:
                dangling.symlink_to(Path(tmp) / "missing.json")
            except (OSError, NotImplementedError) as exc:
                self.skipTest(f"symlink unavailable: {exc}")
            result = subprocess.run(
                [
                    sys.executable,
                    str(BENCH),
                    "--fixture",
                    "synthetic",
                    "--binary",
                    self.binary,
                    "--out",
                    str(dangling),
                ],
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(result.returncode, 2)
            self.assertEqual(json.loads(result.stdout)["error"]["code"], "output_symlink")
            self.assertFalse((Path(tmp) / "missing.json").exists())

            verifier_existing = Path(tmp) / "verify-existing.json"
            verifier_existing.write_text("keep-v\n", encoding="utf-8")
            result = subprocess.run(
                [
                    sys.executable,
                    str(VERIFIER),
                    "--report",
                    str(self.report_path),
                    "--out",
                    str(verifier_existing),
                ],
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(result.returncode, 1)
            self.assertEqual(json.loads(result.stdout)["error"]["code"], "output_exists")
            self.assertEqual(verifier_existing.read_text(encoding="utf-8"), "keep-v\n")

    def test_sentinel_in_public_labels_rejected_without_stdout_or_report_leak(self):
        marker = "/synthetic/private/sentinel-123"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            idx = root / "idx"
            src = root / "root"
            idx.mkdir()
            src.mkdir()
            for idx_field, mutate in (
                ("public_workload_id", lambda c: c.update({"public_workload_id": marker})),
                ("pin_alias", lambda c: c.update({"pin_alias": marker})),
                ("mount_aliases", lambda c: c.update({"mount_aliases": [marker]})),
            ):
                cfg = base_config()
                cfg.update(copy.deepcopy(B.FIXED_PUBLIC_LABELS["authorized_existing_fixed_snapshot"]))
                cfg["pin"] = "gen-test"
                mutate(cfg)
                cfg_path = root / f"cfg-{idx_field}.json"
                cfg_path.write_text(json.dumps(cfg), encoding="utf-8")
                out_path = root / f"out-{idx_field}.json"
                result = subprocess.run(
                    [
                        sys.executable,
                        str(BENCH),
                        "--fixture",
                        "authorized",
                        "--binary",
                        str(root / "missing-binary"),
                        "--index",
                        str(idx),
                        "--root",
                        str(src),
                        "--snapshot",
                        "gen-test",
                        "--config",
                        str(cfg_path),
                        "--out",
                        str(out_path),
                    ],
                    capture_output=True,
                    text=True,
                    timeout=60,
                )
                self.assertNotEqual(result.returncode, 0)
                payload = json.loads(result.stdout)
                self.assertEqual(payload["error"]["code"], "config_invalid")
                self.assertNotIn(marker, result.stdout)
                self.assertNotIn(marker, result.stderr)
                self.assertFalse(out_path.exists())
                self.assertNotIn(marker, payload.get("error", {}).get("message", ""))

    def test_phase_deadline_stops_light_and_mixed_requests_typed_incomplete(self):
        class SlowServer:
            def __init__(self, delay: float):
                self.delay = delay
                self.arrivals: list[float] = []
                slow = self

                class Handler(http.server.BaseHTTPRequestHandler):
                    protocol_version = "HTTP/1.1"

                    def log_message(self, fmt, *args):  # noqa: A003
                        pass

                    def do_GET(self):  # noqa: N802
                        slow.arrivals.append(time.monotonic())
                        time.sleep(slow.delay)
                        body = b"{}"
                        try:
                            self.send_response(200)
                            self.send_header("Content-Type", "application/json")
                            self.send_header("Content-Length", str(len(body)))
                            self.end_headers()
                            self.wfile.write(body)
                        except Exception:
                            pass

                class QuietServer(http.server.ThreadingHTTPServer):
                    daemon_threads = True
                    block_on_close = False

                    def handle_error(self, request, client_address):
                        pass

                self.httpd = QuietServer(("127.0.0.1", 0), Handler)
                self.port = int(self.httpd.server_address[1])
                self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
                self.thread.start()

            def close(self):
                self.httpd.shutdown()
                self.httpd.server_close()
                self.thread.join(timeout=2)

        slow = SlowServer(0.4)
        try:
            config = base_config()
            config.update(
                {
                    "light_concurrency": 2,
                    "heavy_concurrency": 2,
                    "phase_timeout_s": 0.05,
                    "http_timeout_s": 1.0,
                }
            )
            before = time.monotonic()
            with self.assertRaises(B.BenchError) as ctx:
                B.run_light_alone(slow.port, "pin", config, 0, rounds=2)
            self.assertEqual(ctx.exception.code, "phase_timeout_incomplete")
            light_arrivals = list(slow.arrivals)
            self.assertGreaterEqual(len(light_arrivals), 1)
            self.assertLessEqual(len(light_arrivals), 4)
            self.assertLessEqual(max(t - before for t in light_arrivals), 0.3)

            slow.arrivals.clear()
            before_mixed = time.monotonic()
            with self.assertRaises(B.BenchError) as ctx:
                B.run_mixed(slow.port, "pin", config, 0, rounds=2)
            self.assertEqual(ctx.exception.code, "phase_timeout_incomplete")
            mixed_arrivals = list(slow.arrivals)
            self.assertGreaterEqual(len(mixed_arrivals), 1)
            # 2 light + 2 heavy workers max, no full 6-query*2-round fan-out.
            self.assertLessEqual(len(mixed_arrivals), 8)
            self.assertLessEqual(max(t - before_mixed for t in mixed_arrivals), 0.3)
        finally:
            slow.close()

    def test_trickle_body_deadline_bounds_wall_and_cleanup_grace_is_shared(self):
        class TrickleServer:
            def __init__(self, chunk: bytes = b"   ", interval: float = 0.02, chunks: int = 100):
                self.arrivals: list[float] = []
                self.bytes_written = 0
                self.chunk = chunk
                self.interval = interval
                self.chunks = chunks
                server = self

                class Handler(http.server.BaseHTTPRequestHandler):
                    protocol_version = "HTTP/1.1"

                    def log_message(self, fmt, *args):  # noqa: A003
                        pass

                    def do_GET(self):  # noqa: N802
                        server.arrivals.append(time.monotonic())
                        try:
                            self.send_response(200)
                            self.send_header("Content-Type", "application/json")
                            self.send_header("Content-Length", str(len(server.chunk) * server.chunks))
                            self.end_headers()
                            for _ in range(server.chunks):
                                self.wfile.write(server.chunk)
                                self.wfile.flush()
                                server.bytes_written += len(server.chunk)
                                time.sleep(server.interval)
                        except Exception:
                            pass

                class QuietServer(http.server.ThreadingHTTPServer):
                    daemon_threads = True
                    block_on_close = False

                    def handle_error(self, request, client_address):
                        pass

                self.httpd = QuietServer(("127.0.0.1", 0), Handler)
                self.port = int(self.httpd.server_address[1])
                self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
                self.thread.start()

            def close(self):
                self.httpd.shutdown()
                self.httpd.server_close()
                self.thread.join(timeout=2)

        deadline_s = 0.05
        tolerance_s = 0.30  # platform scheduling/timer tolerance beyond grace
        max_wall_s = deadline_s + B.PHASE_CLEANUP_GRACE_S + tolerance_s
        trickle = TrickleServer()
        try:
            config = base_config()
            config.update(
                {
                    "light_concurrency": 2,
                    "heavy_concurrency": 2,
                    "phase_timeout_s": deadline_s,
                    "http_timeout_s": 1.0,
                }
            )
            # Direct request: trickle interval 20ms < idle timeout 50ms, so a
            # socket-idle-only timeout would never fire; absolute deadline must.
            before = time.monotonic()
            res = B.http_json_request(
                trickle.port,
                "/api/v1/search",
                {"q": "x"},
                timeout=1.0,
                deadline=time.monotonic() + deadline_s,
            )
            elapsed = time.monotonic() - before
            self.assertEqual(res["error_class"], "timeout")
            self.assertLess(elapsed, max_wall_s)

            # Light-alone phase must stop reading trickle body at deadline and
            # exit within deadline + shared cleanup grace.
            trickle.arrivals.clear()
            before = time.monotonic()
            with self.assertRaises(B.BenchError) as ctx:
                B.run_light_alone(trickle.port, "pin", config, 0, rounds=2)
            elapsed_light = time.monotonic() - before
            self.assertEqual(ctx.exception.code, "phase_timeout_incomplete")
            light_arrivals = list(trickle.arrivals)
            self.assertGreaterEqual(len(light_arrivals), 1)
            self.assertLessEqual(len(light_arrivals), 4)
            self.assertLess(elapsed_light, max_wall_s)
            self.assertLessEqual(max(t - before for t in light_arrivals), 0.25)

            trickle.arrivals.clear()
            before = time.monotonic()
            with self.assertRaises(B.BenchError) as ctx:
                B.run_mixed(trickle.port, "pin", config, 0, rounds=2)
            elapsed_mixed = time.monotonic() - before
            self.assertEqual(ctx.exception.code, "phase_timeout_incomplete")
            mixed_arrivals = list(trickle.arrivals)
            self.assertGreaterEqual(len(mixed_arrivals), 1)
            self.assertLessEqual(len(mixed_arrivals), 8)
            self.assertLess(elapsed_mixed, max_wall_s)
            self.assertLessEqual(max(t - before for t in mixed_arrivals), 0.25)
        finally:
            trickle.close()

        # Shared cleanup deadline: N stuck threads must not add N independent
        # join(timeout) waits. Four 0.6s sleepers joined against one shared
        # 0.12s deadline must return near 0.12s, not 4 * 0.12s or 0.6s.
        stuck = [
            threading.Thread(target=time.sleep, args=(0.6,), daemon=True)
            for _ in range(4)
        ]
        for thread in stuck:
            thread.start()
        before = time.monotonic()
        joined = B.join_threads_bounded(stuck, time.monotonic() + 0.12)
        elapsed_stuck = time.monotonic() - before
        self.assertFalse(joined)
        self.assertLess(elapsed_stuck, 0.35)

    def test_authorized_mode_missing_artifact_fails_typed_without_indexing(self):
        with tempfile.TemporaryDirectory() as tmp:
            report_path = Path(tmp) / "out.json"
            result = subprocess.run(
                [
                    sys.executable,
                    str(BENCH),
                    "--fixture",
                    "authorized",
                    "--binary",
                    self.binary,
                    "--index",
                    str(Path(tmp) / "does-not-exist"),
                    "--root",
                    str(Path(tmp) / "root"),
                    "--snapshot",
                    "gen-does-not-exist",
                    "--config",
                    str(Path(tmp) / "missing-config.json"),
                    "--out",
                    str(report_path),
                ],
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertNotEqual(result.returncode, 0)
            payload = json.loads(result.stdout)
            self.assertFalse(payload["ok"])
            self.assertEqual(payload["error"]["code"], "config_invalid")
            self.assertFalse(report_path.exists())

    def test_archive_report_if_present_passes_verifier(self):
        if not ARCHIVE.exists():
            self.skipTest("authorized public archive not generated")
        archive = json.loads(ARCHIVE.read_text(encoding="utf-8"))
        result = V.validate_report(archive)
        self.assertTrue(result["ok"])

        def expect(mutate, code):
            changed = copy.deepcopy(archive)
            mutate(changed)
            with self.assertRaises(V.VerifyError) as ctx:
                V.validate_report(changed)
            self.assertEqual(ctx.exception.code, code, ctx.exception.message)

        expect(lambda r: r["binary"].update({"code_commit": "0" * 40}), "binary_identity_mismatch")
        expect(lambda r: r["binary"].update({"index_format": 1}), "binary_identity_mismatch")
        expect(lambda r: r["binary"].update({"binary_sha256": "0" * 64}), "binary_identity_mismatch")
        expect(lambda r: r["binary"].update({"static_musl": False}), "binary_identity_mismatch")
        expect(lambda r: r["snapshot_aggregate"].update({"files": 103034}), "artifact_aggregate_mismatch")
        expect(lambda r: r["controls"].update({"reader_matches_source_artifact": False}), "control_failed")
        expect(lambda r: r["controls"].update({"artifact_identity_unchanged": False}), "control_failed")
        expect(lambda r: r["workload"].update({"public_workload_id": "/synthetic/private/sentinel"}), "public_label_invalid")
        expect(lambda r: r["workload"].update({"pin_alias": "/synthetic/private/sentinel"}), "public_label_invalid")
        expect(lambda r: r["workload"].update({"mount_aliases": ["/synthetic/private/sentinel"]}), "public_label_invalid")
        expect(lambda r: r["limitations"].__setitem__(0, "/synthetic/private/sentinel"), "public_label_invalid")
        expect(lambda r: r["environment"].update({"os_family": "/synthetic/private/sentinel"}), "public_label_invalid")
        expect(lambda r: r["workload"].update({"phase_timeout_s": 61}), "config_bound_violation")
        expect(lambda r: r["workload"].update({"light_concurrency": 9}), "config_bound_violation")
        expect(lambda r: r["controls"].update({"cross_generation_isolation_ok": True}), "control_failed")

    def test_authorized_changed_reader_copy_blocked_before_server_start(self):
        marker_cfg = base_config()
        marker_cfg.update(copy.deepcopy(B.FIXED_PUBLIC_LABELS["authorized_existing_fixed_snapshot"]))
        marker_cfg["pin"] = "gen-x"

        def write_index(root: Path, manifest_text: str) -> None:
            gen = root / "generations" / "gen-x"
            gen.mkdir(parents=True)
            (root / "CURRENT").write_text("gen-x\n", encoding="utf-8")
            (gen / "manifest.json").write_text(manifest_text, encoding="utf-8")
            (gen / "index.sqlite").write_bytes(b"sqlite")
            (gen / "index.sqlite-wal").write_bytes(b"")
            (gen / "content.bin").write_bytes(b"pack")

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "source"
            good_copy = root / "good-copy"
            bad_copy = root / "bad-copy"
            src_root = root / "src-root"
            work = root / "work"
            cfg_path = root / "cfg.json"
            dummy_binary = root / "dummy-xref"
            write_index(source, '{"generation":"gen-x"}\n')
            shutil.copytree(source, good_copy)
            shutil.copytree(source, bad_copy)
            (bad_copy / "generations" / "gen-x" / "manifest.json").write_text(
                '{"generation":"gen-x","tampered":true}\n', encoding="utf-8"
            )
            src_root.mkdir()
            work.mkdir()
            dummy_binary.write_bytes(b"dummy")
            cfg_path.write_text(json.dumps(marker_cfg), encoding="utf-8")
            args = type(
                "Args",
                (),
                {
                    "config": str(cfg_path),
                    "index": str(good_copy),
                    "identity_index": str(source),
                    "root": str(src_root),
                    "snapshot": "gen-x",
                    "binary": str(dummy_binary),
                    "work_dir": str(work),
                    "expect_code_commit": "",
                    "expect_binary_sha256": "",
                },
            )()
            fake_info = {
                "version": "0.1.0",
                "commit": "2c658d05d2aef609acf6c93ad8f0c3abb22d72b3",
                "dirty": "false",
                "index_format": 22,
            }
            real_sha = B.sha256_file

            def sha_wrapper(path):
                if Path(path) == dummy_binary:
                    return B.AUTHORIZED_BINARY_SHA256
                return real_sha(path)

            with mock.patch.object(B, "read_build_info", return_value=fake_info), mock.patch.object(
                B, "sha256_file", side_effect=sha_wrapper
            ), mock.patch.object(B, "start_server", side_effect=AssertionError("server must not start")):
                args.index = str(bad_copy)
                with self.assertRaises(B.BenchError) as ctx:
                    B.run_authorized(args)
            self.assertEqual(ctx.exception.code, "reader_artifact_mismatch")


if __name__ == "__main__":
    unittest.main(verbosity=2)
