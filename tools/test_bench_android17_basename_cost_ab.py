#!/usr/bin/env python3
"""Regression and negative-control tests for #280 basename cost A/B harness."""

from __future__ import annotations

import atexit
import contextlib
import copy
import hashlib
import io
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
BENCH = HERE / "bench-android17-basename-cost-ab.py"
_spec = importlib.util.spec_from_file_location("bench_android17_basename_cost_ab", BENCH)
assert _spec is not None and _spec.loader is not None
M = importlib.util.module_from_spec(_spec)
sys.modules["bench_android17_basename_cost_ab"] = M
_spec.loader.exec_module(M)

ARCHIVED_PREFLIGHT = HERE.parent / "docs" / "data" / "android17-basename-cost-ab-280.preflight.json"
_TMP_ROOT: Path | None = None
_SYNTHETIC_CACHE: dict | None = None


def _temp_root() -> Path:
    global _TMP_ROOT
    if _TMP_ROOT is None:
        _TMP_ROOT = Path(tempfile.mkdtemp(prefix="openxref-280-test-"))
        atexit.register(shutil.rmtree, _TMP_ROOT, True)
    return _TMP_ROOT


def _fresh(prefix: str) -> Path:
    return _temp_root() / f"{prefix}-{os.urandom(4).hex()}"


def _read_xref_info(path: Path) -> dict[str, str] | None:
    try:
        proc = subprocess.run(
            [str(path), "build-info"],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=30,
        )
    except Exception:
        return None
    if proc.returncode != 0:
        return None
    out = {}
    for line in proc.stdout.splitlines():
        if ":" in line:
            k, v = line.split(":", 1)
            out[k.strip()] = v.strip()
    return out


def find_xref_binary() -> Path:
    candidates: list[Path] = []
    for env_name in ("XREF_BIN", "XREF_CANDIDATE_BIN", "XREF_BASELINE_BIN"):
        value = os.environ.get(env_name)
        if value:
            candidates.append(Path(value))
    candidates.extend([
        HERE.parent / "target" / "release" / "xref.exe",
        HERE.parent / "target" / "release" / "xref",
    ])
    for candidate in candidates:
        if not candidate.is_file():
            continue
        info = _read_xref_info(candidate)
        if info and info.get("dirty") == "false" and info.get("index_format") == "22" and len(info.get("commit", "")) == 40:
            return candidate
    raise unittest.SkipTest("clean release xref binary not found; set XREF_BIN")


def _meter_candidates(side: str) -> list[Path]:
    env_name = "XREF_BASENAME_COST_METER_" + side.upper()
    candidates: list[Path] = []
    value = os.environ.get(env_name)
    if value:
        candidates.append(Path(value))
    name = f"xref-basename-cost-meter-{side}"
    candidates.extend([
        HERE.parent / "target" / "release" / (name + ".exe"),
        HERE.parent / "target" / "release" / name,
    ])
    return candidates


def find_exact_meters() -> tuple[Path, Path]:
    baseline = None
    candidate = None
    for path in _meter_candidates("baseline"):
        if not path.is_file():
            continue
        info = M.meter_print_build_info(path)
        if (
            info.get("commit") == M.BASELINE_COMMIT
            and info.get("dirty") == "false"
            and info.get("supports_mount_scoped") is False
        ):
            baseline = path
            break
    for path in _meter_candidates("candidate"):
        if not path.is_file():
            continue
        info = M.meter_print_build_info(path)
        if (
            info.get("commit") == M.CANDIDATE_COMMIT
            and info.get("dirty") == "false"
            and info.get("supports_mount_scoped") is True
        ):
            candidate = path
            break
    if baseline is None or candidate is None:
        raise unittest.SkipTest(
            "exact baseline/candidate meters not found; build with --build-meters "
            "and set XREF_BASENAME_COST_METER_BASELINE/CANDIDATE"
        )
    return baseline, candidate


def run_cli(*args: str, timeout: int = 300) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(BENCH), *args],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
    )


def get_synthetic_report() -> dict:
    global _SYNTHETIC_CACHE
    if _SYNTHETIC_CACHE is None:
        xref = find_xref_binary()
        baseline_meter, candidate_meter = find_exact_meters()
        out_path = _fresh("synthetic-report") / "public.json"
        out_path.parent.mkdir(parents=True)
        work_dir = _fresh("synthetic-work")
        proc = run_cli(
            "--fixture",
            "synthetic",
            "--xref-bin",
            str(xref),
            "--baseline-meter",
            str(baseline_meter),
            "--candidate-meter",
            str(candidate_meter),
            "--work-dir",
            str(work_dir),
            "--out",
            str(out_path),
        )
        if proc.returncode != 0 or not out_path.is_file():
            raise AssertionError(
                f"synthetic harness failed rc={proc.returncode}: {proc.stderr[:500]}"
            )
        report = json.loads(out_path.read_text(encoding="utf-8"))
        verified = run_cli("--verify-report", str(out_path))
        if verified.returncode != 0:
            raise AssertionError(f"synthetic report verifier failed: {verified.stderr[:500]}")
        _SYNTHETIC_CACHE = {
            "report": report,
            "out_path": out_path,
            "work_dir": work_dir,
            "raw_text": out_path.read_text(encoding="utf-8"),
            "xref": xref,
            "baseline_meter": baseline_meter,
            "candidate_meter": candidate_meter,
        }
    return _SYNTHETIC_CACHE


class UnitTests(unittest.TestCase):
    def test_nearest_rank_latency_summary(self) -> None:
        values = [10, 20, 30, 40, 50, 60, 70, 80, 90, 100]
        self.assertEqual(M.nearest_rank(values, 50), 50)
        self.assertEqual(M.nearest_rank(values, 95), 100)
        self.assertEqual(M.latency_summary([5, 1, 3])["median_ns"], 3)
        self.assertEqual(M.latency_summary([5, 1, 3])["p95_ns"], 5)
        self.assertEqual(M.ratio(5, 2), 2.5)
        self.assertIsNone(M.ratio(5, 0))

    def test_oracle_longest_mount_ownership_sorting_and_probes(self) -> None:
        rows = [
            {"file_id": 7, "path": "a2/x.c", "lang": "c", "size": 1, "mtime": 1},
            {"file_id": 2, "path": "a/nested/x.c", "lang": "c", "size": 1, "mtime": 1},
            {"file_id": 3, "path": "a/tools/x.c", "lang": "c", "size": 1, "mtime": 1},
            {"file_id": 4, "path": "a/tools/y/x.c", "lang": "c", "size": 1, "mtime": 1},
            {"file_id": 5, "path": "a/tools2/x.c", "lang": "c", "size": 1, "mtime": 1},
            {"file_id": 6, "path": "a/x.c", "lang": "c", "size": 1, "mtime": 1},
            {"file_id": 1, "path": "root.c", "lang": "c", "size": 1, "mtime": 1},
        ]
        meta = {
            "generation": "gen-test",
            "dir": Path("."),
            "gen_dir": Path("."),
            "manifest": {"files": 7, "symbols": 0, "refs": 0},
            "sqlite_path": Path("index.sqlite"),
            "mounts": ["a", "a/tools", "a2"],
            "repo_counts": {"a": 3, "a/tools": 2, "a2": 1},
            "selected_mounts": None,
            "selection_present": False,
            "aggregate": {"files": 7, "symbols": 0, "refs": 0, "mounts": 3},
        }
        oracle = M.Oracle(meta, rows)
        self.assertEqual(M.longest_mount_owner("a/tools/x.c", ["a", "a/tools", "a2"]), "a/tools")
        self.assertEqual(M.longest_mount_owner("a/tools2/x.c", ["a", "a/tools", "a2"]), "a")
        self.assertEqual(M.longest_mount_owner("a2/x.c", ["a", "a/tools", "a2"]), "a2")
        self.assertIsNone(M.longest_mount_owner("root.c", ["a", "a/tools", "a2"]))
        self.assertEqual(oracle.mount_owned_files, 6)
        self.assertEqual(oracle.non_empty_path_files, 7)
        self.assertEqual(oracle.unowned_matches_for_basename("x.c"), 0)
        self.assertEqual(oracle.unowned_matches_for_basename("root.c"), 1)
        unscoped = oracle.unscoped_expected("x.c", 1)
        self.assertTrue(unscoped["truncated"])
        self.assertEqual(unscoped["total"], 6)
        self.assertEqual(unscoped["work"]["candidate_entries_accessed"], 2)
        self.assertEqual(unscoped["entries"][0]["path"], "a/nested/x.c")
        self.assertEqual(
            [row["path"] for row in oracle.unscoped_expected("x.c", 20)["entries"]],
            [
                "a/nested/x.c",
                "a/tools/x.c",
                "a/tools/y/x.c",
                "a/tools2/x.c",
                "a/x.c",
                "a2/x.c",
            ],
        )
        scoped = oracle.scoped_expected("a", "x.c", 20)
        self.assertEqual(
            [row["path"] for row in scoped["entries"]],
            ["a/nested/x.c", "a/tools2/x.c", "a/x.c"],
        )
        self.assertFalse(scoped["truncated"])
        self.assertEqual(scoped["work"]["selector_validation_probes"], 2)
        no_hit = oracle.scoped_expected("a/tools", "no.c", 20)
        self.assertEqual(no_hit["total"], 0)
        self.assertEqual(no_hit["work"]["selector_validation_probes"], 1)
        self.assertEqual(no_hit["work"]["candidate_entries_accessed"], 0)
        # selection present searches selected + catalog (2x).
        self.assertEqual(
            M.selector_probes_expected("a", ["a", "a/tools", "a2"], ["a", "a/tools", "a2"]),
            (None, 4),
        )
        self.assertEqual(M.max_probes_per_search(3), 2)
        self.assertEqual(M.max_probes_per_search(0), 0)

    def test_meter_source_digest_changes_with_source(self) -> None:
        root = _fresh("meter-src")
        root.mkdir(parents=True)
        src = HERE / "bench-android17-basename-cost-meter"
        shutil.copyfile(src / "Cargo.toml", root / "Cargo.toml")
        (root / "src").mkdir()
        shutil.copyfile(src / "src" / "main.rs", root / "src" / "main.rs")
        baseline = M.meter_source_sha256(root)
        (root / "src" / "main.rs").write_text("// changed\n", encoding="utf-8")
        self.assertNotEqual(baseline, M.meter_source_sha256(root))

    def test_meter_manifest_rewrite_keeps_feature_and_escapes_windows_path(self) -> None:
        original = (HERE / "bench-android17-basename-cost-meter" / "Cargo.toml").read_text(encoding="utf-8")
        rewritten = M._rewrite_meter_manifest(original, Path(r"C:\checkout\crates\xref-index"))
        self.assertIn('path = "C:/checkout/crates/xref-index"', rewritten)
        self.assertIn("mount_scoped = []", rewritten)
        with self.assertRaises(M.BenchError) as ctx:
            M._rewrite_meter_manifest("[package]\nname='x'\n", Path("x"))
        self.assertEqual(ctx.exception.code, "build_meters_failed")

    def test_meter_identity_negative_controls(self) -> None:
        good = {
            "meter_package": "xref-basename-cost-meter",
            "meter_version": "0.1.0",
            "supports_mount_scoped": True,
            "version": "0.1.0",
            "commit": M.CANDIDATE_COMMIT,
            "dirty": "false",
            "index_format": 22,
            "meter_sha256": "a" * 64,
        }
        M.validate_meter_identity(good, "candidate", expected_commit=M.CANDIDATE_COMMIT, expect_scoped=True)
        for mutation, code in (
            (lambda d: d.update({"dirty": "true"}), "meter_identity_mismatch"),
            (lambda d: d.update({"dirty": "unknown"}), "meter_identity_mismatch"),
            (lambda d: d.update({"commit": "0" * 40}), "meter_identity_mismatch"),
            (lambda d: d.update({"commit": M.BASELINE_COMMIT}), "meter_identity_mismatch"),
            (lambda d: d.update({"supports_mount_scoped": False}), "meter_identity_mismatch"),
            (lambda d: d.update({"index_format": 21}), "meter_identity_mismatch"),
            (lambda d: d.update({"version": "9.9.9"}), "meter_identity_mismatch"),
            (lambda d: d.update({"meter_sha256": "xyz"}), "meter_identity_mismatch"),
        ):
            bad = copy.deepcopy(good)
            mutation(bad)
            with self.assertRaises(M.BenchError) as ctx:
                M.validate_meter_identity(bad, "candidate", expected_commit=M.CANDIDATE_COMMIT, expect_scoped=True)
            self.assertEqual(ctx.exception.code, code)

    def test_adaptation_evidence_decision_positive_and_negative(self) -> None:
        queries = [{
            "unscoped": {"baseline_p95_ns": 1000, "candidate_p95_ns": 1000},
            "scoped_by_mount": [{"p95_ns": 1500}],
        }]
        load = {
            "baseline": {"load_elapsed_ns_median": 1000},
            "candidate": {"load_elapsed_ns_median": 1200},
        }
        inc = {"baseline_estimated_heap_bytes": 10000, "mount_basename_estimated_heap_bytes": 2000}
        evidence, rec = M.adaptation_evidence_decision(queries, load, inc, True)
        self.assertTrue(evidence)
        self.assertEqual(rec, "evidence_favors_continuing_http_web_adaptation")
        evidence, rec = M.adaptation_evidence_decision(queries, load, inc, False)
        self.assertFalse(evidence)
        self.assertEqual(rec, "invalid_measurement")
        slow_query = copy.deepcopy(queries)
        slow_query[0]["scoped_by_mount"][0]["p95_ns"] = 2500
        self.assertFalse(M.adaptation_evidence_decision(slow_query, load, inc, True)[0])
        slow_load = copy.deepcopy(load)
        slow_load["candidate"]["load_elapsed_ns_median"] = 1600
        self.assertFalse(M.adaptation_evidence_decision(queries, slow_load, inc, True)[0])
        big_heap = copy.deepcopy(inc)
        big_heap["mount_basename_estimated_heap_bytes"] = 3000
        self.assertFalse(M.adaptation_evidence_decision(queries, load, big_heap, True)[0])

    def test_redaction_scanner_rejects_private_marker_and_paths(self) -> None:
        report = {"a": "ok", "b": ["plain"]}
        with self.assertRaises(M.BenchError) as ctx:
            M._redaction_scan(report, ["plain"])
        self.assertEqual(ctx.exception.code, "redaction_self_check_failed")
        with self.assertRaises(M.BenchError) as ctx:
            M._validate_no_private_strings({"x": "/home/secret/file"})
        self.assertEqual(ctx.exception.code, "private_value_leak")
        with self.assertRaises(M.BenchError) as ctx:
            M._validate_no_private_strings({"source": "bad"})
        self.assertEqual(ctx.exception.code, "private_key_leak")

    def test_preflight_blocked_and_missing_artifact(self) -> None:
        out = _fresh("preflight") / "preflight.json"
        out.parent.mkdir(parents=True)
        proc = run_cli("--preflight", "--out", str(out))
        self.assertEqual(proc.returncode, 2)
        self.assertIn("preflight_blocked", proc.stderr)
        self.assertTrue(out.is_file())
        report = json.loads(out.read_text(encoding="utf-8"))
        M.validate_preflight_report(report)
        self.assertEqual(report["status"], "blocked")
        self.assertEqual(report["blocker"], "authorized_android17_artifact_unavailable")
        self.assertFalse(report["measurement_executed"])
        self.assertFalse(report["index_rebuilt"])
        verify = run_cli("--verify-preflight-report", str(out))
        self.assertEqual(verify.returncode, 0, verify.stderr)
        # Explicit missing path still yields blocked typed preflight, no fake measurement.
        out2 = _fresh("preflight-missing") / "preflight.json"
        out2.parent.mkdir(parents=True)
        missing = _fresh("missing-artifact")
        proc2 = run_cli("--preflight", "--identity-index", str(missing), "--out", str(out2))
        self.assertEqual(proc2.returncode, 2)
        report2 = json.loads(out2.read_text(encoding="utf-8"))
        M.validate_preflight_report(report2)
        self.assertTrue(report2["artifact_checks"]["artifact_root_provided"])
        self.assertFalse(report2["artifact_checks"]["artifact_exists"])
        self.assertFalse(report2["measurement_executed"])
        # Wrong-scale/wrong-format artifact is rejected as blocked identity/scale.
        fake_root = _fresh("fake-artifact")
        (fake_root / "generations" / "gen-x").mkdir(parents=True)
        (fake_root / "CURRENT").write_text("gen-x", encoding="utf-8")
        manifest = {
            "generation": "gen-x",
            "format": 22,
            "files": 1,
            "symbols": 0,
            "refs": 0,
            "workspace_repositories": {
                "schema_version": 1,
                "kind": "openxref-workspace-repositories",
                "mode": "repo_manifest_mounts",
                "repositories": [{
                    "name": "fixture",
                    "mount": "a",
                    "files": 1,
                    "source_revision": {},
                }],
            },
        }
        (fake_root / "generations" / "gen-x" / "manifest.json").write_text(
            json.dumps(manifest), encoding="utf-8"
        )
        (fake_root / "generations" / "gen-x" / "index.sqlite").write_bytes(b"")
        out3 = _fresh("preflight-wrong") / "preflight.json"
        out3.parent.mkdir(parents=True)
        proc3 = run_cli("--preflight", "--identity-index", str(fake_root), "--out", str(out3))
        self.assertEqual(proc3.returncode, 2)
        report3 = json.loads(out3.read_text(encoding="utf-8"))
        M.validate_preflight_report(report3)
        self.assertEqual(report3["status"], "blocked")
        self.assertEqual(report3["blocker"], "artifact_identity_or_scale_mismatch")
        self.assertTrue(report3["artifact_checks"]["artifact_exists"])
        self.assertTrue(report3["artifact_checks"]["index_format_22"])
        self.assertFalse(report3["artifact_checks"]["aggregate_scale_match"])
        self.assertNotIn(str(fake_root), out3.read_text(encoding="utf-8"))

    def test_preflight_negative_controls(self) -> None:
        out = _fresh("preflight-neg") / "preflight.json"
        out.parent.mkdir(parents=True)
        proc = run_cli("--preflight", "--out", str(out))
        self.assertEqual(proc.returncode, 2)
        report = json.loads(out.read_text(encoding="utf-8"))

        def rejected(mutator) -> None:
            bad = copy.deepcopy(report)
            mutator(bad)
            with self.assertRaises(M.BenchError):
                M.validate_preflight_report(bad)

        rejected(lambda r: r.update({"tool_sha256": "0" * 64}))
        rejected(lambda r: r.update({"measurement_executed": True}))
        rejected(lambda r: r.update({"index_rebuilt": True}))
        rejected(lambda r: r.update({"capture_performed": True}))
        rejected(lambda r: r.update({"private_environment_accessed": True}))
        rejected(lambda r: r.update({"new_permissions_requested": True}))
        rejected(lambda r: r.update({"status": "ready"}))
        rejected(lambda r: r.update({"blocker": "made_up_blocker"}))
        rejected(lambda r: r.update({"baseline_commit": "0" * 40}))
        rejected(lambda r: r["required_snapshot_aggregate"].update({"files": 1}))
        rejected(lambda r: r["intended_launch_schedule"].__setitem__(0, ["candidate", "baseline"]))
        rejected(lambda r: r["intended_launch_schedule"].__setitem__(0, ["baseline", "baseline"]))
        rejected(lambda r: r.update({"intended_stage_order": ["candidate_scoped_extra", "paired_unscoped_common"]}))
        rejected(lambda r: r.pop("intended_launch_schedule"))
        rejected(lambda r: r.pop("intended_stage_order"))
        rejected(lambda r: r["artifact_checks"].update({"artifact_exists": "yes"}))
        rejected(lambda r: r["headroom"].update({"headroom_ok": False}))
        rejected(lambda r: r["headroom"].update({"headroom_basis": "other"}))
        rejected(lambda r: r["limitations"].append("C:\\sentinel\\private\\artifact"))
        rejected(lambda r: r["limitations"].append("see https://example.test/x"))
        rejected(lambda r: r.update({"extra": "leak"}))
        rejected(lambda r: r["redaction"].update({"self_check_ok": False}))

    def test_archived_preflight_report_verifies(self) -> None:
        self.assertTrue(ARCHIVED_PREFLIGHT.is_file(), "archived preflight report missing")
        report = json.loads(ARCHIVED_PREFLIGHT.read_text(encoding="utf-8"))
        M.validate_preflight_report(report)
        self.assertEqual(report["status"], "blocked")
        self.assertEqual(report["blocker"], "authorized_android17_artifact_unavailable")
        self.assertFalse(report["measurement_executed"])
        self.assertEqual(report["tool_sha256"], M.current_tool_sha256())
        self.assertEqual(report["meter_source_sha256"], M.meter_source_sha256())
        # Archive must contain no paths/user/markers.
        text = ARCHIVED_PREFLIGHT.read_text(encoding="utf-8")
        for marker in ("/home/", "C:\\", "Users", "http://", "https://"):
            if marker == "Users":
                self.assertNotIn("Users", text)
            else:
                self.assertNotIn(marker, text)
        verify = run_cli("--verify-preflight-report", str(ARCHIVED_PREFLIGHT))
        self.assertEqual(verify.returncode, 0, verify.stderr)


class SyntheticEndToEndTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.bundle = get_synthetic_report()
        cls.report = cls.bundle["report"]

    def test_valid_synthetic_report_contract(self) -> None:
        report = self.report
        M.validate_public_report(report)
        self.assertEqual(report["schema"], M.SCHEMA)
        self.assertEqual(report["fixture_kind"], "public_synthetic_git_ab")
        self.assertEqual(report["measurement_mode"], "public_synthetic_method_validation")
        self.assertEqual(report["status"], "passed")
        self.assertFalse(report["authorized_android17_claim"])
        self.assertEqual(report["baseline"]["code_commit"], M.BASELINE_COMMIT)
        self.assertEqual(report["candidate"]["code_commit"], M.CANDIDATE_COMMIT)
        self.assertEqual(report["baseline"]["meter_variant"], M.BASELINE_VARIANT)
        self.assertEqual(report["candidate"]["meter_variant"], M.CANDIDATE_VARIANT)
        self.assertNotEqual(report["baseline"]["meter_sha256"], report["candidate"]["meter_sha256"])
        self.assertEqual(report["snapshot_aggregate"]["files"], 387)
        self.assertEqual(report["snapshot_aggregate"]["mounts"], 3)
        self.assertEqual(report["fixture"]["file_count"], 387)
        self.assertEqual(report["fixture"]["mount_count"], 3)
        self.assertEqual(report["query_distribution"]["categories_missing"], [])
        self.assertEqual(report["query_distribution"]["categories_covered"], list(M.QUERY_CATEGORIES))
        self.assertEqual(report["query_distribution"]["k_values_covered"], [1, 20, 100])
        self.assertEqual(report["query_distribution"]["exact_k_limits_present"], [1, 20, 100])
        self.assertEqual(report["query_distribution"]["k_plus_1_limits_present"], [1, 20, 100])
        self.assertEqual(report["query_distribution"]["samples_per_query_per_side"], 60)
        self.assertEqual(len(report["load_pairs"]), 3)
        self.assertEqual([p["order"] for p in report["load_pairs"]], [
            ["baseline", "candidate"],
            ["candidate", "baseline"],
            ["baseline", "candidate"],
        ])
        self.assertEqual(
            report["launch_transcript"],
            [
                {"execution_index": 0, "pair_index": 0, "position_in_pair": 0, "side": "baseline", "reader_id": "baseline-p0"},
                {"execution_index": 1, "pair_index": 0, "position_in_pair": 1, "side": "candidate", "reader_id": "candidate-p0"},
                {"execution_index": 2, "pair_index": 1, "position_in_pair": 0, "side": "candidate", "reader_id": "candidate-p1"},
                {"execution_index": 3, "pair_index": 1, "position_in_pair": 1, "side": "baseline", "reader_id": "baseline-p1"},
                {"execution_index": 4, "pair_index": 2, "position_in_pair": 0, "side": "baseline", "reader_id": "baseline-p2"},
                {"execution_index": 5, "pair_index": 2, "position_in_pair": 1, "side": "candidate", "reader_id": "candidate-p2"},
            ],
        )
        self.assertEqual(
            report["extra_launch_transcript"],
            [
                {"execution_index": i, "pair_index": i, "side": "candidate", "stage": "candidate_scoped_extra", "reader_id": f"candidate-extra-p{i}"}
                for i in range(3)
            ],
        )
        self.assertEqual(len(report["extra_stage_readers"]), 3)
        for i, rec in enumerate(report["extra_stage_readers"]):
            self.assertFalse(rec["paired_load_metrics_included"])
            self.assertEqual(rec["stage"], "candidate_scoped_extra")
            self.assertEqual(rec["reader_id"], f"candidate-extra-p{i}")
            self.assertEqual(rec["warmup_samples_discarded"], 36)
            self.assertEqual(rec["measured_scoped_samples"], 720)
            self.assertEqual(rec["control_queries_executed"], 5)
        for pair in report["load_pairs"]:
            for side in ("baseline", "candidate"):
                rec = pair[side]
                self.assertEqual(rec["warmup_samples_discarded"], 12)
                self.assertEqual(rec["measured_unscoped_samples"], 240)
                self.assertEqual(rec["measured_scoped_samples"], 0)
                self.assertEqual(rec["control_queries_executed"], 0)
        sc = report["stage_contract"]
        self.assertTrue(sc["paired_unscoped_common"]["paired_load_metrics_included"])
        self.assertTrue(sc["paired_unscoped_common"]["included_in_load_pairs"])
        self.assertTrue(sc["paired_unscoped_common"]["unscoped_sequence_identical"])
        self.assertEqual(sc["paired_unscoped_common"]["scoped_queries_in_stage"], 0)
        self.assertEqual(sc["paired_unscoped_common"]["scoped_controls_in_stage"], 0)
        self.assertFalse(sc["candidate_scoped_extra"]["paired_load_metrics_included"])
        self.assertFalse(sc["candidate_scoped_extra"]["included_in_load_pairs"])
        self.assertTrue(sc["candidate_scoped_extra"]["candidate_only"])
        self.assertEqual(sc["candidate_scoped_extra"]["unscoped_queries_in_stage"], 0)
        self.assertTrue(sc["candidate_scoped_extra"]["scoped_latency_diagnostic_only"])
        self.assertTrue(report["controls"]["launch_transcript_ok"])
        self.assertTrue(report["controls"]["stage_isolation_ok"])
        self.assertTrue(report["controls"]["unscoped_sequence_identity_ok"])
        inc = report["incremental_build"]
        self.assertTrue(inc["delta_equals_scoped_estimate"])
        self.assertEqual(inc["estimated_heap_bytes_delta"], inc["mount_basename_estimated_heap_bytes"])
        self.assertEqual(inc["mount_basename_file_links"], 387)
        self.assertEqual(inc["mount_basename_keys"], 15)
        self.assertEqual(inc["oracle_mount_owned_non_empty_path_files"], 387)
        self.assertEqual(report["selector_controls"]["unknown_mount"]["error_kind"], "UnknownMount")
        self.assertEqual(report["selector_controls"]["wrong_pin"]["error_kind"], "SnapshotMismatch")
        self.assertEqual(report["selector_controls"]["wrong_pin"]["selector_validation_probes"], 0)
        self.assertEqual(report["selector_controls"]["invalid_limit"]["selector_validation_probes"], 2)
        self.assertEqual(report["verdict"]["conclusion"], "synthetic_method_validated")
        self.assertFalse(report["verdict"]["evidence_sufficient_for_http_web_adaptation"])
        self.assertEqual(report["verdict"]["recommendation"], "not_applicable_synthetic_method_validation")
        # Raw samples are preserved; no best-of selection.
        for q in report["queries"]:
            self.assertEqual(len(q["unscoped"]["baseline_latency_ns"]), 60)
            self.assertEqual(len(q["unscoped"]["candidate_latency_ns"]), 60)
            for s in q["scoped_by_mount"]:
                self.assertEqual(len(s["latency_ns"]), 60)
                self.assertTrue(s["diagnostic_only"])
                self.assertNotIn("baseline_scoped_latency", s)

    def test_actual_meter_launch_order_is_interleaved_and_transcript_matches(self) -> None:
        """Independent Popen recorder must observe the real physical launch order.

        The old two-phase implementation launched baseline, baseline, baseline,
        then candidate, candidate, candidate (A,A,A,B,B,B) while reporting an
        execution_index derived from the plan. This test records real launches
        and was written first to fail against that implementation.
        """
        baseline_meter = self.bundle["baseline_meter"].resolve()
        candidate_meter = self.bundle["candidate_meter"].resolve()
        baseline_key = os.path.normcase(str(baseline_meter))
        candidate_key = os.path.normcase(str(candidate_meter))
        real_popen = M.subprocess.Popen
        real_run_meter = M.run_meter_process
        observed_launches: list[tuple[str, str]] = []
        observed_batches: list[dict] = []

        def recording_popen(cmd, *args, **kwargs):
            try:
                exe = os.path.normcase(str(Path(str(cmd[0])).resolve()))
            except Exception:
                exe = ""
            is_measurement_launch = "--print-build-info" not in [str(part) for part in cmd[1:]]
            if is_measurement_launch and exe in (baseline_key, candidate_key):
                side = "baseline" if exe == baseline_key else "candidate"
                env = kwargs.get("env") or os.environ
                stage = env.get("OPENXREF_BENCH_METER_STAGE", "paired_unscoped_common")
                observed_launches.append((stage, side))
            return real_popen(cmd, *args, **kwargs)

        def recording_run_meter(meter, index_dir, pin, queries, **kwargs):
            side = "baseline" if Path(str(meter)).resolve() == baseline_meter else "candidate"
            stage = kwargs.get("stage", "paired_unscoped_common")
            observed_batches.append(
                {
                    "stage": stage,
                    "side": side,
                    "queries": copy.deepcopy(queries),
                }
            )
            return real_run_meter(meter, index_dir, pin, queries, **kwargs)

        out = _fresh("launch-order") / "public.json"
        out.parent.mkdir(parents=True)
        work_dir = _fresh("launch-order-work")
        stdout = io.StringIO()
        stderr = io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            original_popen = M.subprocess.Popen
            original_run_meter = M.run_meter_process
            M.subprocess.Popen = recording_popen
            M.run_meter_process = recording_run_meter
            try:
                rc = M.main([
                    "--fixture", "synthetic",
                    "--xref-bin", str(self.bundle["xref"]),
                    "--baseline-meter", str(baseline_meter),
                    "--candidate-meter", str(candidate_meter),
                    "--work-dir", str(work_dir),
                    "--out", str(out),
                ])
            finally:
                M.subprocess.Popen = original_popen
                M.run_meter_process = original_run_meter
        self.assertEqual(rc, 0, stderr.getvalue())
        expected_sides = ["baseline", "candidate", "candidate", "baseline", "baseline", "candidate"]
        expected_launches = [("paired_unscoped_common", side) for side in expected_sides] + [
            ("candidate_scoped_extra", "candidate")
        ] * 3
        self.assertEqual(
            observed_launches,
            expected_launches,
            "actual physical meter launch order/stages were not paired-common AB/BA/AB followed by candidate scoped extra only",
        )
        self.assertEqual(
            [(batch["stage"], batch["side"]) for batch in observed_batches],
            expected_launches,
        )
        # P2: paired common stage uses the exact same unscoped-only sequence on
        # both sides for each pair, and all scoped work happens only after it.
        common_batches = [b for b in observed_batches if b["stage"] == "paired_unscoped_common"]
        extra_batches = [b for b in observed_batches if b["stage"] == "candidate_scoped_extra"]
        self.assertEqual(len(common_batches), 6)
        self.assertEqual(len(extra_batches), 3)
        self.assertTrue(all(b["stage"] == "paired_unscoped_common" for b in observed_batches[:6]))
        self.assertTrue(all(b["stage"] == "candidate_scoped_extra" for b in observed_batches[6:]))
        for batch in common_batches:
            self.assertTrue(batch["queries"])
            self.assertTrue(all(q["kind"] == "unscoped" and "mount" not in q for q in batch["queries"]))
        for pair_index in range(3):
            pair_batches = common_batches[pair_index * 2 : pair_index * 2 + 2]
            self.assertEqual(len(pair_batches), 2)
            self.assertEqual({b["side"] for b in pair_batches}, {"baseline", "candidate"})
            by_side = {b["side"]: b["queries"] for b in pair_batches}
            self.assertEqual(by_side["baseline"], by_side["candidate"], "paired unscoped work sequences differ between sides")
        for batch in extra_batches:
            self.assertEqual(batch["side"], "candidate")
            self.assertTrue(batch["queries"])
            self.assertTrue(all(q["kind"] == "scoped" for q in batch["queries"]))
            self.assertFalse(any(q["kind"] == "unscoped" for q in batch["queries"]))

        report = json.loads(out.read_text(encoding="utf-8"))
        transcript = report["launch_transcript"]
        self.assertEqual([(e["side"], e["pair_index"]) for e in transcript], [
            ("baseline", 0), ("candidate", 0), ("candidate", 1),
            ("baseline", 1), ("baseline", 2), ("candidate", 2),
        ])
        self.assertEqual([entry["side"] for entry in transcript], expected_sides)
        self.assertEqual([entry["execution_index"] for entry in transcript], list(range(6)))
        self.assertEqual(
            [(entry["pair_index"], entry["position_in_pair"], entry["side"]) for entry in transcript],
            [
                (0, 0, "baseline"),
                (0, 1, "candidate"),
                (1, 0, "candidate"),
                (1, 1, "baseline"),
                (2, 0, "baseline"),
                (2, 1, "candidate"),
            ],
        )
        self.assertEqual(
            [entry["reader_id"] for entry in transcript],
            ["baseline-p0", "candidate-p0", "candidate-p1", "baseline-p1", "baseline-p2", "candidate-p2"],
        )
        self.assertEqual(
            [(e["execution_index"], e["pair_index"], e["side"], e["stage"]) for e in report["extra_launch_transcript"]],
            [(0, 0, "candidate", "candidate_scoped_extra"), (1, 1, "candidate", "candidate_scoped_extra"), (2, 2, "candidate", "candidate_scoped_extra")],
        )
        # Pair records must bind their execution_index/reader_id/position to the actual transcript.
        by_pair_side = {(entry["pair_index"], entry["side"]): entry for entry in transcript}
        for pair in report["load_pairs"]:
            for side in ("baseline", "candidate"):
                rec = pair[side]
                entry = by_pair_side[(pair["pair_index"], side)]
                self.assertEqual(rec["execution_index"], entry["execution_index"])
                self.assertEqual(rec["reader_id"], entry["reader_id"])
                self.assertEqual(rec["position_in_pair"], entry["position_in_pair"])
        M.validate_public_report(report)

    def test_public_report_contains_no_private_paths_or_names(self) -> None:
        text = self.bundle["raw_text"]
        work_dir = str(self.bundle["work_dir"])
        self.assertNotIn(work_dir, text)
        for marker in (
            "common.c",
            "rare.c",
            "exact20.c",
            "exact100.c",
            "over100.c",
            "m-a",
            "m-a/tools",
            "m-a2",
            "fixture_workspace",
            "reader_baseline",
            "reader_candidate",
            "openxref-280-",
            "C:\\",
            "/home/",
            "http://",
            "https://",
        ):
            self.assertNotIn(marker, text, f"private marker leaked: {marker}")
        pin_sha = self.bundle["report"]["fixture"]["pin_sha256"]
        self.assertIn(pin_sha, text)  # only hash digest is public
        self.assertEqual(len(pin_sha), 64)
        raw_pin = (self.bundle["work_dir"] / "fixture_index" / "CURRENT").read_text(encoding="utf-8").strip()
        self.assertTrue(raw_pin)
        self.assertNotIn(raw_pin, text)

    def test_verifier_rejects_launch_transcript_and_stage_isolation_negatives(self) -> None:
        # Old pre-transcript report shape must fail closed.
        self._assert_mutation_rejected(
            lambda r: r.pop("launch_transcript"),
            "report_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r.pop("stage_contract"),
            "report_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r.pop("extra_launch_transcript"),
            "report_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r.pop("extra_stage_readers"),
            "report_invalid",
        )
        # Legacy non-interleaved A,A,A,B,B,B actual launch transcript.
        old_style = [
            {"execution_index": 0, "pair_index": 0, "position_in_pair": 0, "side": "baseline", "reader_id": "baseline-p0"},
            {"execution_index": 1, "pair_index": 1, "position_in_pair": 0, "side": "baseline", "reader_id": "baseline-p1"},
            {"execution_index": 2, "pair_index": 2, "position_in_pair": 0, "side": "baseline", "reader_id": "baseline-p2"},
            {"execution_index": 3, "pair_index": 0, "position_in_pair": 1, "side": "candidate", "reader_id": "candidate-p0"},
            {"execution_index": 4, "pair_index": 1, "position_in_pair": 1, "side": "candidate", "reader_id": "candidate-p1"},
            {"execution_index": 5, "pair_index": 2, "position_in_pair": 1, "side": "candidate", "reader_id": "candidate-p2"},
        ]
        self._assert_mutation_rejected(
            lambda r: r.update({"launch_transcript": copy.deepcopy(old_style)}),
            "schedule_invalid",
        )
        # Non-monotonic execution index, duplicate/missing entries, wrong position/side/reader.
        self._assert_mutation_rejected(
            lambda r: r["launch_transcript"][1].update({"execution_index": 0}),
            "schedule_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["launch_transcript"][1].update({"execution_index": 9}),
            "schedule_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["launch_transcript"].pop(),
            "schedule_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["launch_transcript"].append(copy.deepcopy(r["launch_transcript"][-1])),
            "schedule_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["launch_transcript"][0].update({"position_in_pair": 1}),
            "schedule_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["launch_transcript"][0].update({"side": "candidate"}),
            "schedule_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["launch_transcript"][0].update({"reader_id": "baseline-p9"}),
            "schedule_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["launch_transcript"][0].update({"extra_key": "x"}),
            "report_invalid",
        )
        # Reader execution index/position/reader id must bind to the actual transcript,
        # not be derived from the planned schedule.
        self._assert_mutation_rejected(
            lambda r: r["load_pairs"][0]["baseline"].update({"execution_index": 9}),
            "schedule_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["load_pairs"][0]["candidate"].update({"position_in_pair": 0}),
            "schedule_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["load_pairs"][0]["baseline"].update({"reader_id": "baseline-p9"}),
            "schedule_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["load_pairs"][0]["baseline"].pop("position_in_pair"),
            "report_invalid",
        )
        # Candidate scoped extra transcript/readers and stage boundary.
        self._assert_mutation_rejected(
            lambda r: r["extra_launch_transcript"][0].update({"pair_index": 1}),
            "schedule_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["extra_launch_transcript"][0].update({"stage": "paired_unscoped_common"}),
            "schedule_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["extra_launch_transcript"][0].update({"side": "baseline"}),
            "schedule_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["extra_launch_transcript"].pop(),
            "schedule_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["extra_stage_readers"][0].update({"paired_load_metrics_included": True}),
            "stage_isolation_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["extra_stage_readers"][0].update({"stage": "paired_unscoped_common"}),
            "schedule_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["extra_stage_readers"][0].update({"reader_id": "candidate-p0"}),
            "schedule_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["extra_stage_readers"][0].update({"measured_scoped_samples": 1}),
            "sample_count_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["extra_stage_readers"][0].update({"warmup_samples_discarded": 1}),
            "sample_count_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["extra_stage_readers"][0].update({"control_queries_executed": 0}),
            "sample_count_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["extra_stage_readers"].pop(),
            "stage_isolation_invalid",
        )
        # Stage contract + policy + controls recomputation.
        self._assert_mutation_rejected(
            lambda r: r["stage_contract"]["paired_unscoped_common"].update({"scoped_queries_in_stage": 1}),
            "stage_isolation_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["stage_contract"]["paired_unscoped_common"].update({"paired_load_metrics_included": False}),
            "stage_isolation_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["stage_contract"]["paired_unscoped_common"].update({"unscoped_sequence_identical": False}),
            "stage_isolation_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["stage_contract"]["paired_unscoped_common"].update({"unscoped_sequence_baseline_sha256": "0" * 64}),
            "stage_isolation_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["stage_contract"]["candidate_scoped_extra"].update({"included_in_load_pairs": True}),
            "stage_isolation_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["stage_contract"]["candidate_scoped_extra"].update({"unscoped_queries_in_stage": 1}),
            "stage_isolation_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["stage_contract"]["candidate_scoped_extra"].update({"scoped_sequence_sha256": "0" * 64}),
            "stage_isolation_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["measurement_policy"].update({"stage_contract": "other"}),
            "report_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["measurement_policy"].update({"warmup_scope": "other"}),
            "report_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["measurement_policy"].update({"launch_transcript_source": "plan_derived"}),
            "report_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["controls"].update({"launch_transcript_ok": False}),
            "control_failed",
        )
        self._assert_mutation_rejected(
            lambda r: r["controls"].update({"stage_isolation_ok": False}),
            "control_failed",
        )
        self._assert_mutation_rejected(
            lambda r: r["controls"].update({"unscoped_sequence_identity_ok": False}),
            "control_failed",
        )
        # Common-stage reader fields must never contain scoped work/controls.
        self._assert_mutation_rejected(
            lambda r: r["load_pairs"][0]["candidate"].update({"measured_scoped_samples": 1}),
            "stage_isolation_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["load_pairs"][0]["candidate"].update({"control_queries_executed": 1}),
            "stage_isolation_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["load_pairs"][0]["baseline"].update({"warmup_samples_discarded": 36}),
            "report_invalid",
        )

    def _assert_mutation_rejected(self, mutator, expected_code: str | None = None) -> None:
        bad = copy.deepcopy(self.report)
        mutator(bad)
        with self.assertRaises(M.BenchError) as ctx:
            M.validate_public_report(bad)
        if expected_code is not None:
            self.assertEqual(ctx.exception.code, expected_code)

    def test_verifier_rejects_wrong_pin_identity_and_selector_probes(self) -> None:
        self._assert_mutation_rejected(
            lambda r: r["load_pairs"][0]["candidate"].update({"loaded_snapshot_matches_requested": False}),
            "identity_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["selector_controls"]["wrong_pin"].update({"error_kind": "UnknownMount"}),
            "selector_probe_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["selector_controls"]["wrong_pin"].update({"selector_validation_probes": 1}),
            "selector_probe_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["selector_controls"]["unknown_mount"].update({"selector_validation_probes": 99}),
            "selector_probe_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["selector_controls"]["unknown_mount"].update({"error_kind": "EmptyMountSelector"}),
            "selector_probe_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["selector_controls"]["invalid_limit"].update({"selector_validation_probes": 0}),
            "selector_probe_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["selector_controls"].update({"successful_query_probes_ok": False}),
            "selector_probe_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["queries"][0]["scoped_by_mount"][0]["work"].update({"selector_validation_probes": 99}),
            "work_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["queries"][0]["scoped_by_mount"][0].update({"identity_echo_ok": False}),
            "identity_mismatch",
        )

    def test_verifier_rejects_workload_count_and_truncation_errors(self) -> None:
        self._assert_mutation_rejected(
            lambda r: r["queries"][0]["unscoped"]["baseline"]["work"].update({"candidate_entries_accessed": 999}),
            "work_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["queries"][0]["unscoped"]["candidate"]["work"].update({"bucket_lookups": 2}),
            "work_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["queries"][0]["scoped_by_mount"][0]["work"].update({"candidate_entries_accessed": 999}),
            "work_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["queries"][0]["scoped_by_mount"][0]["expected_work"].update({"entries_returned": 999}),
            "work_mismatch",
        )
        # exact K (q06 limit 1) / K+1 (q07 limit 1) truncation exactness.
        q06 = next(q for q in self.report["queries"] if q["category"] == "exact_k" and q["limit"] == 1)
        q07 = next(q for q in self.report["queries"] if q["category"] == "k_plus_1" and q["limit"] == 1)
        self._assert_mutation_rejected(
            lambda r: next(q for q in r["queries"] if q["query_id"] == q06["query_id"])["scoped_by_mount"][0].update({"truncated": True}),
            "oracle_truncation_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: next(q for q in r["queries"] if q["query_id"] == q07["query_id"])["scoped_by_mount"][1].update({"truncated": False}),
            "oracle_truncation_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["queries"][0]["unscoped"]["expected"].update({"truncated": False}),
            "oracle_truncation_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["queries"][0]["unscoped"]["candidate"].update({"rows_sha256": "0" * 64}),
            "result_parity_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["queries"][0]["scoped_by_mount"][0].update({"rows_sha256": "0" * 64}),
            "result_parity_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["queries"][0].update({"oracle_total_files": 999}),
            "oracle_mismatch",
        )

    def test_verifier_rejects_fixture_identity_and_counts(self) -> None:
        self._assert_mutation_rejected(
            lambda r: r["fixture"].update({"fixture_identity_sha256": "0" * 64}),
            "fixture_identity_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["fixture"].update({"file_count": 999}),
            "fixture_identity_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["fixture"].update({"seed": 123}),
            "fixture_identity_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["fixture"]["expected_snapshot_aggregate"].update({"files": 1}),
            "fixture_identity_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["fixture"].update({"oracle_metadata_sha256": "0" * 64}),
            "fixture_identity_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["artifact"].update({"mount_count": 2}),
            "artifact_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["artifact"].update({"capture_performed": True}),
            "artifact_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["artifact"].update({"source_fingerprint_after_sha256": "1" * 64}),
            "artifact_identity_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["snapshot_aggregate"].update({"files": 386}),
            "oracle_counts_mismatch",
        )

    def test_verifier_rejects_wrong_ab_sha_and_dirty_builds(self) -> None:
        self._assert_mutation_rejected(
            lambda r: r["baseline"].update({"meter_variant": M.CANDIDATE_VARIANT}),
            "wrong_ab",
        )
        self._assert_mutation_rejected(
            lambda r: r["candidate"].update({"meter_sha256": r["baseline"]["meter_sha256"]}),
            "wrong_ab",
        )
        self._assert_mutation_rejected(
            lambda r: r["candidate"].update({"supports_mount_scoped": False}),
            "wrong_ab",
        )
        self._assert_mutation_rejected(
            lambda r: r.update({"measurement_mode": "authorized_existing_fixed_snapshot_measurement"}),
            "wrong_ab",
        )
        self._assert_mutation_rejected(
            lambda r: r.update({"authorized_android17_claim": True}),
            "wrong_ab",
        )
        self._assert_mutation_rejected(
            lambda r: r.update({"fixture_kind": "authorized_existing_fixed_snapshot"}),
            "wrong_ab",
        )
        self._assert_mutation_rejected(
            lambda r: r["baseline"].update({"dirty": "true"}),
            "wrong_build",
        )
        self._assert_mutation_rejected(
            lambda r: r["baseline"].update({"build_tree_clean": False}),
            "wrong_ab",
        )
        self._assert_mutation_rejected(
            lambda r: r["baseline"].update({"code_commit": "0" * 40}),
            "wrong_sha",
        )
        self._assert_mutation_rejected(
            lambda r: r["load_pairs"][0]["baseline"].update({"dirty": "true"}),
            "wrong_build",
        )
        self._assert_mutation_rejected(
            lambda r: r["load_pairs"][0]["candidate"].update({"code_commit": M.BASELINE_COMMIT}),
            "wrong_ab",
        )
        # Authorized mode fixed exact commits and artifact identity.
        self._assert_mutation_rejected(
            lambda r: (
                r.update({
                    "fixture_kind": "authorized_existing_fixed_snapshot",
                    "measurement_mode": "authorized_existing_fixed_snapshot_measurement",
                    "authorized_android17_claim": True,
                }),
                r.update({"fixture": None}),
                r["baseline"].update({"code_commit": M.CANDIDATE_COMMIT}),
            ),
            "wrong_sha",
        )

    def test_verifier_rejects_forged_or_inconsistent_derived_values(self) -> None:
        self._assert_mutation_rejected(
            lambda r: r["queries"][0]["unscoped"].update({"baseline_median_ns": r["queries"][0]["unscoped"]["baseline_median_ns"] + 1}),
            "derived_stat_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["queries"][0]["unscoped"].update({"candidate_p95_ns": 0}),
            "derived_stat_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["queries"][0]["unscoped"].update({"median_delta_ns": 123456}),
            "derived_stat_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["queries"][0]["scoped_by_mount"][0].update({"p95_ns": 0}),
            "derived_stat_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["queries"][0]["unscoped"]["baseline_latency_ns"].pop(),
            "sample_count_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["queries"][0]["scoped_by_mount"][0]["latency_ns"].pop(),
            "sample_count_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["load_summary"]["baseline"].update({"load_elapsed_ns_median": 1}),
            "derived_summary_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["load_pairs"].pop(),
            "paired_load_count_ok",
        )
        self._assert_mutation_rejected(
            lambda r: r["load_pairs"][0]["order"].reverse(),
            "schedule_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["query_distribution"].update({"negative_p95_delta_queries": 99}),
            "derived_summary_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["incremental_build"].update({"estimated_heap_bytes_delta": 1}),
            "incremental_stats_inconsistent",
        )
        self._assert_mutation_rejected(
            lambda r: r["incremental_build"].update({"mount_basename_file_links": 1}),
            "incremental_stats_inconsistent",
        )
        self._assert_mutation_rejected(
            lambda r: r["load_pairs"][0]["candidate"]["directory_index_stats"].update({"mount_basename_keys": 1}),
            "incremental_stats_inconsistent",
        )
        self._assert_mutation_rejected(
            lambda r: r["verdict"].update({"measurement_valid": False}),
            "verdict_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["verdict"].update({"conclusion": "authorized_measurement_completed"}),
            "verdict_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["verdict"].update({"limitations": ["forged"]}),
            "verdict_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r.update({"status": "failed"}),
            "report_failed",
        )

    def test_verifier_rejects_cache_slo_claims_and_scoped_baseline_fake(self) -> None:
        for mutator in (
            lambda r: r["measurement_policy"].update({"os_cache_controlled": True}),
            lambda r: r["measurement_policy"].update({"cache_state": "cold_disk"}),
            lambda r: r["measurement_policy"].update({"cold_disk_claim": True}),
            lambda r: r["measurement_policy"].update({"production_slo_claim": True}),
        ):
            bad = copy.deepcopy(self.report)
            mutator(bad)
            with self.assertRaises(M.BenchError) as ctx:
                M.validate_public_report(bad)
            self.assertEqual(ctx.exception.code, "cache_claim_invalid")
        self._assert_mutation_rejected(
            lambda r: r["measurement_policy"].update({"http_latency_claim": True}),
            "report_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["measurement_policy"].update({"scoped_latency_diagnostic_only": False}),
            "scoped_comparison_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["queries"][0]["scoped_by_mount"][0].update({"diagnostic_only": False}),
            "scoped_comparison_invalid",
        )
        self._assert_mutation_rejected(
            lambda r: r["queries"][0]["scoped_by_mount"][0].update({"baseline_scoped_latency": [1]}),
            "private_key_leak",
        )

    def test_verifier_rejects_private_leaks_and_wrong_tool_binding(self) -> None:
        self._assert_mutation_rejected(
            lambda r: r.update({"source_root": "/home/secret"}),
            "private_key_leak",
        )
        self._assert_mutation_rejected(
            lambda r: r["verdict"]["limitations"].__setitem__(0, "C:\\sentinel\\private\\artifact"),
            "private_value_leak",
        )
        self._assert_mutation_rejected(
            lambda r: r["verdict"]["limitations"].append("official SLO measured at http://127.0.0.1"),
            "private_value_leak",
        )
        self._assert_mutation_rejected(
            lambda r: r.update({"tool_sha256": "0" * 64}),
            "tool_sha256_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r.update({"meter_source_sha256": "0" * 64}),
            "meter_source_sha256_mismatch",
        )
        self._assert_mutation_rejected(
            lambda r: r["redaction"].update({"self_check_ok": False}),
            "redaction_self_check_failed",
        )
        self._assert_mutation_rejected(
            lambda r: r["controls"].update({"artifact_identity_unchanged": False}),
            "control_failed",
        )

    def test_cli_rejects_tampered_report_and_identical_meters(self) -> None:
        tampered = copy.deepcopy(self.report)
        tampered["queries"][0]["unscoped"]["baseline_median_ns"] += 1
        path = _fresh("tampered") / "report.json"
        path.parent.mkdir(parents=True)
        path.write_text(json.dumps(tampered), encoding="utf-8")
        proc = run_cli("--verify-report", str(path))
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("derived_stat_mismatch", proc.stderr)
        # Same meter on both sides must fail before measurement (wrong A/B).
        out = _fresh("identical-ab") / "public.json"
        out.parent.mkdir(parents=True)
        proc2 = run_cli(
            "--fixture",
            "synthetic",
            "--xref-bin",
            str(self.bundle["xref"]),
            "--baseline-meter",
            str(self.bundle["candidate_meter"]),
            "--candidate-meter",
            str(self.bundle["candidate_meter"]),
            "--out",
            str(out),
        )
        self.assertNotEqual(proc2.returncode, 0)
        self.assertIn("meter_identity_mismatch", proc2.stderr)
        self.assertFalse(out.exists())


if __name__ == "__main__":
    unittest.main()
