#!/usr/bin/env python3
"""Regression/negative-control tests for tools/bench-android17-search-ab.py (#169)."""

from __future__ import annotations

import contextlib
import copy
import importlib.util
import io
import json
import os
import socket
import stat
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
BENCH = HERE / "bench-android17-search-ab.py"
spec = importlib.util.spec_from_file_location("bench_android17_search_ab", BENCH)
assert spec is not None and spec.loader is not None
B = importlib.util.module_from_spec(spec)
sys.modules["bench_android17_search_ab"] = B
spec.loader.exec_module(B)


def find_binary() -> Path:
    env = os.environ.get("XREF_BIN", "")
    candidates = []
    if env:
        candidates.append(Path(env))
    candidates.extend([HERE.parent / "target" / "release" / "xref.exe", HERE.parent / "target" / "release" / "xref"])
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    raise unittest.SkipTest("XREF_BIN / target/release/xref not found for synthetic #169 tests")


def minimal_config() -> dict:
    labels = B.EXPECTED_LABELS["public_synthetic_git_ab"]

    def q(alias: str, opcode: str) -> dict:
        return {
            "alias": alias,
            "opcode": opcode,
            "endpoint": B.CLASS_ENDPOINTS[opcode],
            "params": {"path": f"p-{alias}"} if opcode == "file_window" else {"q": f"q-{alias}", "limit": 20},
            "oracle": {"kind": opcode, "expected_outcome": "success"},
        }

    return {
        "schema": "openxref-musl-mixed-private-workload-v1",
        "public_workload_id": labels["public_workload_id"],
        "pin_alias": labels["pin_alias"],
        "mount_aliases": list(labels["mount_aliases"]),
        "pin": "pin-a",
        "wrong_pin": "wrong-pin-test",
        "light_queries": [
            q("L01", "file_window"),
            q("L02", "file_window"),
            q("L03", "search_unique"),
            q("L04", "search_unique"),
            q("L05", "search_no_hit"),
        ],
        "repeats": 3,
        "warmup_passes": 1,
        "light_rounds_per_block": 4,
        "http_timeout_s": 30,
        "phase_timeout_s": 30,
    }


def serve_once(response: bytes, *, delay_before_send: float = 0.0, delay_after_send: float = 0.0, send_response: bool = True) -> tuple[int, threading.Thread, threading.Event]:
    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    listener.bind(("127.0.0.1", 0))
    listener.listen(1)
    port = int(listener.getsockname()[1])
    done = threading.Event()

    def run() -> None:
        try:
            conn, _ = listener.accept()
            try:
                conn.settimeout(2.0)
                try:
                    conn.recv(65536)
                except Exception:
                    pass
                if delay_before_send:
                    time.sleep(delay_before_send)
                if send_response:
                    conn.sendall(response)
                if delay_after_send:
                    time.sleep(delay_after_send)
            finally:
                try:
                    conn.close()
                except Exception:
                    pass
        except Exception:
            pass
        finally:
            try:
                listener.close()
            except Exception:
                pass
            done.set()

    thread = threading.Thread(target=run, daemon=True)
    thread.start()
    return port, thread, done


def fake_index(root: Path, pin: str = "gen-test", *, mounts: int = 3, scale=(103033, 2866954, 19139032)) -> Path:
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


def rederive_report(report: dict) -> None:
    events = report["events"]
    for side in ("baseline", "candidate"):
        for cls in ("file_window", "search_no_hit", "search_unique"):
            report["summary"][side][cls] = B._summary_side_class(
                [e for e in events if e["side"] == side and e["class"] == cls]
            )
    comparisons = {
        cls: B._comparison(report["summary"]["baseline"][cls], report["summary"]["candidate"][cls])
        for cls in ("file_window", "search_no_hit", "search_unique")
    }
    report["summary"]["comparison"] = comparisons
    by_class = {
        cls: all(e["parity_ok"] is True for e in events if e["class"] == cls)
        for cls in ("file_window", "search_no_hit", "search_unique")
    }
    report["summary"]["parity"] = {
        "all_classes_parity_ok": all(by_class.values()),
        "by_class": by_class,
    }
    unique_imp = comparisons["search_unique"]["candidate_p50_ms"] < comparisons["search_unique"]["baseline_p50_ms"]
    nohit_imp = comparisons["search_no_hit"]["candidate_p50_ms"] < comparisons["search_no_hit"]["baseline_p50_ms"]
    file_imp = comparisons["file_window"]["candidate_p50_ms"] < comparisons["file_window"]["baseline_p50_ms"]
    if unique_imp and nohit_imp:
        conclusion = "both_search_classes_p50_improved"
    elif unique_imp or nohit_imp:
        conclusion = "one_search_class_p50_improved"
    else:
        conclusion = "no_search_class_p50_improved_measured"
    report["verdict"].update(
        {
            "search_unique_p50_improved": unique_imp,
            "search_no_hit_p50_improved": nohit_imp,
            "file_window_p50_improved": file_imp,
            "improvement_established": bool(unique_imp and nohit_imp),
            "conclusion": conclusion,
        }
    )


class HarnessTests(unittest.TestCase):
    report: dict
    private: dict
    binary: Path
    report_path: Path
    temp_root: Path

    @classmethod
    def setUpClass(cls) -> None:
        cls.binary = find_binary()
        cls.temp_root = Path(tempfile.mkdtemp(prefix="openxref-169-test-"))
        cls.report_path = cls.temp_root / "synthetic-report.json"
        cls.private_path = cls.temp_root / "synthetic-private.json"
        completed = subprocess.run(
            [
                sys.executable,
                str(BENCH),
                "--fixture",
                "synthetic",
                "--baseline-binary",
                str(cls.binary),
                "--candidate-binary",
                str(cls.binary),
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
                f"synthetic #169 fixture run failed rc={completed.returncode}: stdout={completed.stdout[-2000:]!r} stderr={completed.stderr[-2000:]!r}"
            )
        cls.report = json.loads(cls.report_path.read_text(encoding="utf-8"))
        cls.private = json.loads(cls.private_path.read_text(encoding="utf-8"))

    def test_synthetic_fixture_end_to_end_schedule_parity_and_privacy(self) -> None:
        report = self.report
        B.validate_public_report(report, require_passed=True)
        self.assertEqual(report["schema"], "openxref-android17-search-ab-v2")
        self.assertEqual(report["schema_version"], 2)
        self.assertEqual(report["tool_sha256"], B.current_tool_sha256())
        self.assertIn("static_elf", report["baseline"])
        self.assertIn("musl_release", report["baseline"])
        self.assertEqual(report["fixture_kind"], "public_synthetic_git_ab")
        self.assertEqual(report["status"], "passed")
        self.assertEqual(report["workload"]["selected_classes"], ["file_window", "search_no_hit", "search_unique"])
        counts = report["workload"]["class_counts"]
        self.assertEqual(counts["search_unique"], 2)
        self.assertEqual(counts["search_no_hit"], 1)
        self.assertGreaterEqual(counts["file_window"], 1)
        self.assertEqual(report["workload"]["schedule"], [["baseline", "candidate"], ["candidate", "baseline"], ["baseline", "candidate"]])
        self.assertTrue(report["workload"]["single_read"])
        self.assertFalse(report["workload"]["mixed_heavy_included"])
        self.assertTrue(report["fixture"]["cross_generation_content_differs"])
        self.assertTrue(report["fixture"]["wrong_pin_cross_generation_409"])
        self.assertTrue(report["fixture"]["generations_distinct"])
        expected_events = 2 * report["workload"]["measured_repeats"] * report["workload"]["rounds_per_query_per_block"] * sum(counts.values())
        self.assertEqual(len(report["events"]), expected_events)
        for event in report["events"]:
            self.assertTrue(event["oracle_ok"], event)
            self.assertTrue(event["parity_ok"], event)
            self.assertIn(event["outcome"], ("success", "partial"))
        for side in ("baseline", "candidate"):
            for cls in ("file_window", "search_no_hit", "search_unique"):
                summary = report["summary"][side][cls]
                self.assertEqual(summary["requests"] * 2, 2 * counts[cls] * report["workload"]["measured_repeats"] * report["workload"]["rounds_per_query_per_block"])
                self.assertTrue(summary["oracle_all_ok"])
                self.assertTrue(summary["parity_all_ok"])
                self.assertEqual(summary["outcomes"]["error"], 0)
        for cls in ("file_window", "search_no_hit", "search_unique"):
            comp = report["summary"]["comparison"][cls]
            self.assertEqual(comp["p50_delta_ms"], round(comp["candidate_p50_ms"] - comp["baseline_p50_ms"], 3))
        self.assertTrue(report["controls"]["wrong_pin_typed_409"])
        self.assertTrue(report["controls"]["wrong_pin_no_fallback_success"])
        self.assertTrue(report["controls"]["wrong_pin_control_ok"])
        self.assertTrue(report["controls"]["all_requests_bounded"])
        self.assertTrue(report["redaction"]["self_check_ok"])
        # Public report must not leak temp paths, URLs/IPs, or private pin/token markers.
        text = json.dumps(report, ensure_ascii=True, sort_keys=True)
        for marker in (
            str(self.temp_root),
            str(self.binary.resolve()),
            "127.0.0.1",
            "http://",
            "https://",
            self.private.get("pin", "gen-never-present"),
            self.private.get("pin_b", "gen-never-present-b"),
        ):
            if marker:
                self.assertNotIn(marker, text)
        for forbidden_key in ("pin", "wrong_pin", "queries", "oracle", "path", "query"):
            self.assertNotIn(forbidden_key, report["workload"])
        # Running the verifier CLI independently accepts the report.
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

    def test_output_guard_refuses_existing_symlink_reserved_and_writes_new(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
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
            out = root / "fresh.json"
            B.write_json_new(out, {"ok": True})
            self.assertEqual(json.loads(out.read_text(encoding="utf-8")), {"ok": True})
            with self.assertRaises(B.BenchError) as ctx:
                B.write_json_new(out, {"ok": False})
            self.assertEqual(ctx.exception.code, "output_exists")
            self.assertEqual(json.loads(out.read_text(encoding="utf-8")), {"ok": True})

    def test_workload_selection_validation_and_no_sentinel_echo(self) -> None:
        config = minimal_config()
        selected = B.validate_workload(config, "public_synthetic_git_ab")
        self.assertEqual(len(selected), 5)
        sentinel = "PRIVATE_SENTINEL_169_DO_NOT_ECHO"
        bad = copy.deepcopy(config)
        bad["public_workload_id"] = sentinel
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_workload(bad, "public_synthetic_git_ab")
        self.assertEqual(ctx.exception.code, "config_invalid")
        self.assertNotIn(sentinel, ctx.exception.message)
        bad = copy.deepcopy(config)
        bad["light_queries"] = [q for q in bad["light_queries"] if q["opcode"] != "search_unique"]
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_workload(bad, "public_synthetic_git_ab")
        self.assertEqual(ctx.exception.code, "config_invalid")
        bad = copy.deepcopy(config)
        bad["light_queries"][2]["endpoint"] = "/api/v1/file"
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_workload(bad, "public_synthetic_git_ab")
        self.assertEqual(ctx.exception.code, "config_invalid")
        bad = copy.deepcopy(config)
        bad["wrong_pin"] = bad["pin"]
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_workload(bad, "public_synthetic_git_ab")
        self.assertEqual(ctx.exception.code, "config_invalid")
        for field, value in (("repeats", 2), ("warmup_passes", 0), ("light_rounds_per_block", 9), ("http_timeout_s", 99), ("phase_timeout_s", 0.001)):
            bad = copy.deepcopy(config)
            bad[field] = value
            with self.assertRaises(B.BenchError) as ctx:
                B.validate_workload(bad, "public_synthetic_git_ab")
            self.assertEqual(ctx.exception.code, "config_invalid", field)
        # Authorized identity enforcement rejects a binary whose clean commit is the candidate, not baseline.
        with self.assertRaises(B.BenchError) as ctx:
            B.read_binary_identity(str(self.binary), "baseline", "authorized_existing_fixed_snapshot")
        self.assertEqual(ctx.exception.code, "binary_identity_mismatch")

    def test_label_swap_aggregation_parity_and_result_difference_rejected(self) -> None:
        base = self.report
        B.validate_public_report(base)
        # Swap baseline/candidate summary and comparison without matching events.
        bad = copy.deepcopy(base)
        bad["summary"]["baseline"], bad["summary"]["candidate"] = bad["summary"]["candidate"], bad["summary"]["baseline"]
        with self.assertRaises(B.BenchError):
            B.validate_public_report(bad)
        # Swap labels everywhere without changing the fixed schedule: block order now violates schedule.
        bad = copy.deepcopy(base)
        bad["baseline"], bad["candidate"] = bad["candidate"], bad["baseline"]
        bad["summary"]["baseline"], bad["summary"]["candidate"] = bad["summary"]["candidate"], bad["summary"]["baseline"]
        for event in bad["events"]:
            event["side"] = "candidate" if event["side"] == "baseline" else "baseline"
        with self.assertRaises(B.BenchError):
            B.validate_public_report(bad)
        # Result difference: mutate candidate result count and/or parity flag.
        bad = copy.deepcopy(base)
        target = next(e for e in bad["events"] if e["side"] == "candidate" and e["class"] == "search_unique")
        target["result_count"] += 1
        with self.assertRaises(B.BenchError):
            B.validate_public_report(bad)
        bad = copy.deepcopy(base)
        target = next(e for e in bad["events"] if e["class"] == "search_no_hit" and e["side"] == "baseline")
        target["parity_ok"] = False
        with self.assertRaises(B.BenchError):
            B.validate_public_report(bad)
        # Detailed pair_parity helper directly detects differing result/digest/counters.
        b_event = copy.deepcopy(base["events"][0])
        c_event = copy.deepcopy(next(e for e in base["events"] if e["side"] != b_event["side"] and e["class"] == b_event["class"] and e["repeat"] == b_event["repeat"] and e["round"] == b_event["round"] and e["slot"] == b_event["slot"]))
        b_event.update({"side": "baseline", "oracle_ok": True, "parity_ok": False})
        c_event.update({"side": "candidate", "oracle_ok": True, "parity_ok": False})
        self.assertTrue(B.pair_parity(b_event, c_event, {"response_digest": "a" * 64}, {"response_digest": "a" * 64}))
        differing = copy.deepcopy(c_event)
        differing["result_count"] += 1
        self.assertFalse(B.pair_parity(b_event, differing, {"response_digest": "a" * 64}, {"response_digest": "a" * 64}))
        self.assertFalse(B.pair_parity(b_event, c_event, {"response_digest": "a" * 64}, {"response_digest": "b" * 64}))
        # Aggregation/timing/comparison tampering.
        for mutate in (
            lambda r: r["events"][0].update({"duration_ms": r["events"][0]["duration_ms"] + 1.0}),
            lambda r: r["events"][0].update({"body_bytes": r["events"][0]["body_bytes"] + 1}),
            lambda r: r["events"][0].update({"candidate_files": (r["events"][0]["candidate_files"] or 0) + 1}),
            lambda r: r["summary"]["baseline"]["search_unique"].update({"total_body_bytes": 1}),
            lambda r: r["summary"]["baseline"]["search_unique"]["latency_ms"].update({"p50_ms": 1.0}),
            lambda r: r["summary"]["comparison"]["search_unique"].update({"p50_delta_ms": 123.456}),
            lambda r: r["summary"]["parity"]["by_class"].update({"search_unique": False}),
            lambda r: r["verdict"].update({"improvement_established": not r["verdict"]["improvement_established"]}),
            lambda r: r["verdict"].update({"conclusion": "no_search_class_p50_improved_measured" if r["verdict"]["conclusion"] != "no_search_class_p50_improved_measured" else "one_search_class_p50_improved"}),
            lambda r: r["controls"].update({"result_parity_ok": False}),
            lambda r: r["controls"].update({"all_requests_bounded": False}),
            lambda r: r["resources"]["baseline"].update({"sampled": False, "rss_start_kb": 1}),
            lambda r: r["resources"]["baseline"].update({"sampled": True, "rss_start_kb": 10, "rss_peak_kb": 5, "rss_end_kb": 5, "cpu_ticks_delta": 0}),
            lambda r: r.update({"tool_sha256": "0" * 64}),
            lambda r: r["candidate"].update({"musl_release": "yes"}),
            lambda r: r["redaction"].update({"self_check_ok": False}),
            lambda r: r.update({"limitations": ["changed limitation"]}),
            lambda r: r.update({"extra_field": True}),
            lambda r: r["baseline"].update({"dirty": "true"}),
            lambda r: r["baseline"].update({"index_format": 21}),
            lambda r: r["candidate"].update({"static_musl": False}) if r["fixture_kind"] == "authorized_existing_fixed_snapshot" else r["candidate"].update({"version": ""}),
            lambda r: r["workload"].update({"schedule": [["candidate", "baseline"], ["baseline", "candidate"], ["baseline", "candidate"]]}),
            lambda r: r["fixture"].update({"cross_generation_content_differs": False}),
            lambda r: r.update({"status": "failed"}),
        ):
            bad = copy.deepcopy(base)
            mutate(bad)
            with self.assertRaises(B.BenchError):
                B.validate_public_report(bad)
        # Privacy marker in an extra key is not echoed in the error message.
        sentinel = "PRIVATE_REPORT_SENTINEL_169"
        bad = copy.deepcopy(base)
        bad[sentinel] = sentinel
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_public_report(bad)
        self.assertEqual(ctx.exception.code, "report_allowlist_violation")
        self.assertNotIn(sentinel, ctx.exception.message)

    def test_missing_artifact_binary_and_config_typed_errors_without_output(self) -> None:
        import types
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dummy_info = {"code_commit": "0" * 40, "version": "0.1.0", "index_format": 22, "dirty": "false", "binary_sha256": "0" * 64, "static_musl": True}
            base_args = dict(
                config=str(root / "missing-config.json"),
                baseline_index=str(root / "missing-base"),
                candidate_index=str(root / "missing-cand"),
                identity_index=str(root / "missing-source"),
                root=str(root),
                snapshot="gen-missing",
                work_dir="",
                private_out="",
                baseline_binary=str(self.binary),
                candidate_binary=str(self.binary),
            )
            with self.assertRaises(B.BenchError) as ctx:
                B._run_authorized(types.SimpleNamespace(**base_args), dummy_info, dummy_info, "0" * 64)
            self.assertEqual(ctx.exception.code, "config_invalid")
            cfg = minimal_config()
            labels = B.EXPECTED_LABELS["authorized_existing_fixed_snapshot"]
            cfg.update(labels)
            cfg["pin"] = "gen-missing"
            cfg_path = root / "authorized.json"
            cfg_path.write_text(json.dumps(cfg), encoding="utf-8")
            args2 = dict(base_args)
            args2["config"] = str(cfg_path)
            with self.assertRaises(B.BenchError) as ctx:
                B._run_authorized(types.SimpleNamespace(**args2), dummy_info, dummy_info, "0" * 64)
            self.assertEqual(ctx.exception.code, "artifact_invalid")
            out = root / "should-not-exist.json"
            result = subprocess.run(
                [
                    sys.executable,
                    str(BENCH),
                    "--fixture",
                    "synthetic",
                    "--baseline-binary",
                    str(self.binary),
                    "--candidate-binary",
                    str(self.binary),
                    "--out",
                    str(out),
                ],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=180,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertTrue(out.exists())
            out2 = root / "missing-bin.json"
            result = subprocess.run(
                [
                    sys.executable,
                    str(BENCH),
                    "--fixture",
                    "synthetic",
                    "--baseline-binary",
                    str(root / "no-such-binary"),
                    "--candidate-binary",
                    str(self.binary),
                    "--out",
                    str(out2),
                ],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=60,
            )
            self.assertEqual(result.returncode, 2)
            self.assertEqual(json.loads(result.stdout)["error"]["code"], "binary_not_found")
            self.assertFalse(out2.exists())
            # Existing output path is refused before any benchmark work.
            result = subprocess.run(
                [
                    sys.executable,
                    str(BENCH),
                    "--fixture",
                    "synthetic",
                    "--baseline-binary",
                    str(self.binary),
                    "--candidate-binary",
                    str(self.binary),
                    "--out",
                    str(self.report_path),
                ],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=60,
            )
            self.assertEqual(result.returncode, 2)
            self.assertEqual(json.loads(result.stdout)["error"]["code"], "output_exists")

    def test_timeout_and_failure_bytes_are_actual_not_fabricated(self) -> None:
        # Timeout before response headers: status 0, zero body bytes genuinely received.
        port, thread, done = serve_once(b"", delay_before_send=0.5, send_response=True)
        started = time.perf_counter()
        res = B.http_json_request(port, "/api/v1/search", {"q": "x"}, timeout=0.15)
        elapsed = time.perf_counter() - started
        done.wait(timeout=2.0)
        thread.join(timeout=2.0)
        self.assertEqual(res["error_class"], "timeout")
        self.assertEqual(res["status"], 0)
        self.assertEqual(res["body_bytes"], 0)
        self.assertLess(elapsed, 0.5)
        # HTTP 500 failure body bytes are counted exactly (never forced to zero).
        port, thread, done = serve_once(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 5\r\nConnection: close\r\n\r\nerror")
        query = {
            "alias": "L01",
            "opcode": "search_unique",
            "endpoint": "/api/v1/search",
            "params": {"q": "x", "limit": 20},
            "oracle": {"kind": "search_unique", "expected_outcome": "success"},
        }
        event, private = B.perform_request(port, query, "pin", timeout=2.0, deadline=None)
        done.wait(timeout=2.0)
        thread.join(timeout=2.0)
        self.assertEqual(event["http_status"], 500)
        self.assertEqual(event["error_class"], "http_error")
        self.assertEqual(event["outcome"], "error")
        self.assertEqual(event["body_bytes"], 5)
        self.assertFalse(event["oracle_ok"])
        self.assertEqual(private["body_bytes"], 5)
        # Partial body then timeout: actual 4 received body bytes are reported, not 0.
        port, thread, done = serve_once(
            b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\nabcd",
            delay_after_send=0.8,
        )
        res = B.http_json_request(port, "/api/v1/search", {"q": "x"}, timeout=0.2)
        done.wait(timeout=2.0)
        thread.join(timeout=2.0)
        self.assertEqual(res["error_class"], "timeout")
        self.assertEqual(res["status"], 200)
        self.assertEqual(res["body_bytes"], 4)
        # ELF static/musl vs static-gnu distinction is tested deterministically below.


    def test_legacy_archived_report_and_frozen_class_work_constraints(self) -> None:
        archived = HERE.parent / "docs" / "data" / "android17-search-ab-169.results.json"
        report = json.loads(archived.read_text(encoding="utf-8"))
        self.assertEqual(report["schema"], "openxref-android17-search-ab-v1")
        self.assertEqual(report["tool_sha256"], B.LEGACY_TOOL_SHA256)
        B.validate_public_report(report, require_passed=True)
        # Tool digest is bound to the archived script version, never all-zero/arbitrary.
        bad = copy.deepcopy(report)
        bad["tool_sha256"] = "0" * 64
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_public_report(bad)
        self.assertEqual(ctx.exception.code, "report_consistency_violation")
        # Mutate BOTH sides and recompute summaries/comparisons/verdict: direct frozen
        # class result/work constraints must still reject.
        for label, mutate, expected_text in (
            (
                "search_unique result_count=0",
                lambda e: e.update({"result_count": 0}),
                "result_count must be 1",
            ),
            (
                "search_no_hit result_count=1",
                lambda e: e.update({"result_count": 1}),
                "result_count must be 0",
            ),
            (
                "scanned_files=candidate_files+1",
                lambda e: e.update({"scanned_files": e["candidate_files"] + 1}),
                "scanned_files must not exceed candidate_files",
            ),
        ):
            bad = copy.deepcopy(report)
            cls = "search_unique" if "unique" in label else ("search_no_hit" if "no_hit" in label else "search_unique")
            for event in bad["events"]:
                if event["class"] == cls:
                    mutate(event)
            # Recompute the report-level derived fields so only the new direct
            # event-level frozen-work constraint can catch the tamper.
            for side in ("baseline", "candidate"):
                for c in ("file_window", "search_no_hit", "search_unique"):
                    bad["summary"][side][c] = B._summary_side_class(
                        [e for e in bad["events"] if e["side"] == side and e["class"] == c]
                    )
            bad["summary"]["comparison"] = {
                c: B._comparison(bad["summary"]["baseline"][c], bad["summary"]["candidate"][c])
                for c in ("file_window", "search_no_hit", "search_unique")
            }
            with self.assertRaises(B.BenchError) as ctx:
                B.validate_public_report(bad)
            self.assertEqual(ctx.exception.code, "report_consistency_violation", label)
            self.assertIn(expected_text, ctx.exception.message, label)
        # v2 synthetic report also validates, but with the current tool digest only.
        self.assertEqual(B.validate_public_report(self.report, require_passed=True), None)
        bad = copy.deepcopy(self.report)
        bad["tool_sha256"] = B.LEGACY_TOOL_SHA256
        with self.assertRaises(B.BenchError):
            B.validate_public_report(bad)
        # v2 synthetic report must also reject both-side forged class result
        # counts after summaries/comparisons/verdict are recomputed, while not
        # imposing authorized-only non-zero candidate/full_scan constraints.
        for label, cls, new_value, expected_text in (
            ("synthetic search_unique result_count=0", "search_unique", 0, "result_count must be 1"),
            ("synthetic search_no_hit result_count=1", "search_no_hit", 1, "result_count must be 0"),
        ):
            bad = copy.deepcopy(self.report)
            for event in bad["events"]:
                if event["class"] == cls:
                    event["result_count"] = new_value
            rederive_report(bad)
            with self.assertRaises(B.BenchError) as ctx:
                B.validate_public_report(bad)
            self.assertEqual(ctx.exception.code, "report_consistency_violation", label)
            self.assertIn(expected_text, ctx.exception.message, label)

    def test_reader_independence_manifest_mounts_stats_identity_and_protected_roots(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = fake_index(root / "source", "gen-t", mounts=3)
            base = fake_index(root / "base", "gen-t", mounts=3)
            cand = fake_index(root / "cand", "gen-t", mounts=3)
            layout = B._validate_reader_layout(source, {"baseline": base, "candidate": cand})
            self.assertTrue(layout["reader_copies_realpath_distinct"])
            self.assertTrue(layout["reader_no_shared_hardlinks"])
            self.assertTrue(layout["reader_copies_independent"])
            # Same path / same reader pair / nested copy rejected.
            with self.assertRaises(B.BenchError) as ctx:
                B._validate_reader_layout(source, {"baseline": source, "candidate": cand})
            self.assertEqual(ctx.exception.code, "reader_not_independent")
            with self.assertRaises(B.BenchError) as ctx:
                B._validate_reader_layout(source, {"baseline": base, "candidate": base})
            self.assertEqual(ctx.exception.code, "reader_not_independent")
            nested = fake_index(source / "nested", "gen-t", mounts=3)
            with self.assertRaises(B.BenchError) as ctx:
                B._validate_reader_layout(source, {"baseline": base, "candidate": nested})
            self.assertEqual(ctx.exception.code, "reader_not_independent")
            # Symlinked reader path rejected when platform permits symlink creation.
            link = root / "link-reader"
            try:
                link.symlink_to(base, target_is_directory=True)
            except (OSError, NotImplementedError):
                link = None
            if link is not None:
                with self.assertRaises(B.BenchError) as ctx:
                    B._validate_reader_layout(source, {"baseline": link, "candidate": cand})
                self.assertEqual(ctx.exception.code, "reader_not_independent")
            # Shared underlying hardlinked immutable file rejected.
            hard = fake_index(root / "hard", "gen-t", mounts=3)
            src_file = next((base / "generations" / "gen-t").glob("content.bin"))
            dst_file = hard / "generations" / "gen-t" / "content.bin"
            if dst_file.exists():
                dst_file.unlink()
            try:
                os.link(src_file, dst_file)
            except OSError:
                pass
            else:
                with self.assertRaises(B.BenchError) as ctx:
                    B._validate_reader_layout(source, {"baseline": base, "candidate": hard})
                self.assertEqual(ctx.exception.code, "reader_shared_hardlink")
            # Existing transient sqlite-shm is still physically checked for
            # symlink/hardlink aliasing even though content digests exclude it.
            shm_base = base / "generations" / "gen-t" / "index.sqlite-shm"
            shm_cand = cand / "generations" / "gen-t" / "index.sqlite-shm"
            shm_base.write_bytes(b"shm-base")
            try:
                os.link(shm_base, shm_cand)
            except OSError:
                pass
            else:
                with self.assertRaises(B.BenchError) as ctx:
                    B._validate_reader_layout(source, {"baseline": base, "candidate": cand})
                self.assertEqual(ctx.exception.code, "reader_shared_hardlink")
            if shm_cand.exists():
                shm_cand.unlink()
            try:
                shm_cand.symlink_to(shm_base)
            except (OSError, NotImplementedError):
                shm_cand = None
            if shm_cand is not None:
                with self.assertRaises(B.BenchError) as ctx:
                    B._validate_reader_layout(source, {"baseline": base, "candidate": cand})
                self.assertEqual(ctx.exception.code, "reader_not_independent")
                shm_cand.unlink()
            # Default tempfile workdir whose temp parent is protected is rejected
            # before mkdtemp creates any directory/file.
            protected_tmp = root / "protected-tmp"
            protected_tmp.mkdir()
            with mock.patch.object(B.tempfile, "gettempdir", return_value=str(protected_tmp)), mock.patch.object(
                B.tempfile, "mkdtemp", side_effect=AssertionError("mkdtemp must not be called")
            ):
                with self.assertRaises(B.BenchError) as ctx:
                    B._ensure_private_work_dir(None, [protected_tmp])
                self.assertEqual(ctx.exception.code, "output_inside_protected_tree")
            self.assertEqual(list(protected_tmp.iterdir()), [])
            # If the created path unexpectedly lands inside a protected root,
            # it is removed before failing (no residual directory).
            def fake_mkdtemp(prefix: str) -> str:
                leaked = protected_tmp / "leaked-work-dir"
                leaked.mkdir()
                return str(leaked)

            with mock.patch.object(B.tempfile, "gettempdir", return_value=str(root)), mock.patch.object(
                B.tempfile, "mkdtemp", side_effect=fake_mkdtemp
            ):
                with self.assertRaises(B.BenchError) as ctx:
                    B._ensure_private_work_dir(None, [protected_tmp])
                self.assertEqual(ctx.exception.code, "output_inside_protected_tree")
            self.assertFalse((protected_tmp / "leaked-work-dir").exists())
            # Manifest mount count is observed, not a constant.
            self.assertEqual(B._manifest_identity(source, "gen-t")["mounts"], 3)
            other = fake_index(root / "othermounts", "gen-t", mounts=2)
            self.assertEqual(B._manifest_identity(other, "gen-t")["mounts"], 2)
            bad_manifest = fake_index(root / "badmounts", "gen-t", mounts=3)
            mp = bad_manifest / "generations" / "gen-t" / "manifest.json"
            data = json.loads(mp.read_text(encoding="utf-8"))
            data["workspace_repositories"]["selection"]["selected_mounts"] = ["m0"]
            mp.write_text(json.dumps(data), encoding="utf-8")
            with self.assertRaises(B.BenchError) as ctx:
                B._manifest_identity(bad_manifest, "gen-t")
            self.assertEqual(ctx.exception.code, "artifact_aggregate_mismatch")
            # Stats must bind pin + exact build identity + fixed scale + manifest counts.
            binfo = {
                "code_commit": B.CANDIDATE_COMMIT,
                "version": "0.1.0",
                "index_format": 22,
                "dirty": "false",
                "binary_sha256": "0" * 64,
            }
            manifest_identity = B._manifest_identity(source, "gen-t")
            stats = {
                "snapshot_id": "gen-t",
                "build": {
                    "commit": B.CANDIDATE_COMMIT,
                    "version": "0.1.0",
                    "index_format": 22,
                    "dirty": "false",
                },
                "files": 103033,
                "symbols": 2866954,
                "refs": 19139032,
            }
            agg = B._stats_identity_aggregate(stats, "gen-t", binfo, "candidate", manifest_identity)
            self.assertEqual(agg, {"files": 103033, "symbols": 2866954, "refs": 19139032, "mounts": 3})
            for mutate, code in (
                (lambda s: s.update({"snapshot_id": "gen-other"}), "stats_identity_mismatch"),
                (lambda s: s["build"].update({"commit": B.BASELINE_COMMIT}), "stats_identity_mismatch"),
                (lambda s: s["build"].update({"dirty": "true"}), "stats_identity_mismatch"),
                (lambda s: s.update({"files": 1}), "artifact_aggregate_mismatch"),
            ):
                bad_stats = copy.deepcopy(stats)
                mutate(bad_stats)
                with self.assertRaises(B.BenchError) as ctx:
                    B._stats_identity_aggregate(bad_stats, "gen-t", binfo, "candidate", manifest_identity)
                self.assertEqual(ctx.exception.code, code)
            # Output/workdir/log path protection + private mode 0600.
            protected = root / "protected-index"
            protected.mkdir()
            with self.assertRaises(B.BenchError) as ctx:
                B.output_guard(str(protected / "report.json"), [protected])
            self.assertEqual(ctx.exception.code, "output_inside_protected_tree")
            with self.assertRaises(B.BenchError) as ctx:
                B._ensure_private_work_dir(str(protected), [protected])
            self.assertEqual(ctx.exception.code, "output_inside_protected_tree")
            source_root = fake_index(root / "source-root", "gen-t", mounts=3)
            with self.assertRaises(B.BenchError) as ctx:
                B.output_guard(str(source_root / "generations" / "gen-t" / "leak.json"), [source_root])
            self.assertEqual(ctx.exception.code, "output_inside_protected_tree")
            # Private evidence uses 0600; public report uses 0644.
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
            log_modes = []
            with mock.patch("os.open", side_effect=lambda path, flags, mode=0o777: (log_modes.append(mode), real_open(path, flags, mode))[1]), mock.patch.object(
                B.B164, "start_server", return_value=(None, 1, {"ready": True})
            ):
                B._start_server_private("bin", root, root, "pin", timeout=1, log_path=out_dir / "serve.log")
            self.assertEqual(log_modes, [0o600])
            self.assertTrue((out_dir / "serve.log").exists())
            if os.name != "nt":
                self.assertEqual(stat.S_IMODE((out_dir / "private.json").stat().st_mode), 0o600)

    def test_musl_identity_provenance_and_static_gnu_rejection(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            musl_bin = root / "musl.elf"
            musl_bin.write_bytes(fake_elf(b"rustc version 1 stats_ab 4musl libc marker"))
            elf = B.inspect_elf_binary(musl_bin)
            self.assertTrue(elf["static_elf"])
            self.assertFalse(elf["glibc_markers"])
            self.assertTrue(elf["musl_marker"])
            self.assertTrue(B.elf_musl_release_ok(elf))
            gnu_bin = root / "gnu-static.elf"
            gnu_bin.write_bytes(fake_elf(b"GNU C Library glibc-2.41 GLIBC_TUNABLES"))
            gnu_elf = B.inspect_elf_binary(gnu_bin)
            self.assertTrue(gnu_elf["static_elf"])
            self.assertTrue(gnu_elf["glibc_markers"])
            self.assertFalse(gnu_elf["musl_marker"])
            self.assertFalse(B.elf_musl_release_ok(gnu_elf))
            interp_bin = root / "dynamic-musl.elf"
            interp_bin.write_bytes(fake_elf(b"musl libc marker", interp=True))
            interp_elf = B.inspect_elf_binary(interp_bin)
            self.assertFalse(interp_elf["static_elf"])
            self.assertFalse(B.elf_musl_release_ok(interp_elf))
            binfo = {
                "code_commit": B.BASELINE_COMMIT,
                "version": "0.1.0",
                "index_format": 22,
                "dirty": "false",
                "binary_sha256": "a" * 64,
            }
            provenance = {
                "schema": B.PROVENANCE_SCHEMA,
                "code_commit": B.BASELINE_COMMIT,
                "version": "0.1.0",
                "index_format": 22,
                "dirty": "false",
                "target": "x86_64-unknown-linux-musl",
                "profile": "release",
                "cargo_locked": True,
                "binary_sha256": "a" * 64,
                "rustc_version": "rustc 1.99.1",
            }
            self.assertEqual(B.validate_provenance_data(provenance, binfo, "baseline"), provenance)
            for key, value in (
                ("target", "x86_64-unknown-linux-gnu"),
                ("profile", "dev"),
                ("cargo_locked", False),
                ("dirty", "true"),
                ("binary_sha256", "b" * 64),
                ("code_commit", B.CANDIDATE_COMMIT),
                ("rustc_version", ""),
            ):
                bad = dict(provenance)
                bad[key] = value
                with self.assertRaises(B.BenchError) as ctx:
                    B.validate_provenance_data(bad, binfo, "baseline")
                self.assertEqual(ctx.exception.code, "build_provenance_invalid", key)
            bad = dict(provenance)
            bad["extra"] = 1
            with self.assertRaises(B.BenchError) as ctx:
                B.validate_provenance_data(bad, binfo, "baseline")
            self.assertEqual(ctx.exception.code, "build_provenance_invalid")
            with self.assertRaises(B.BenchError) as ctx:
                B.load_provenance("", binfo, "baseline")
            self.assertEqual(ctx.exception.code, "build_provenance_missing")
            # Real gcc -static glibc binary (when available) is rejected by the same marker rule.
            gcc_out = root / "real-gnu-static"
            try:
                completed = subprocess.run(
                    ["gcc", "-static", "-x", "c", "-", "-o", str(gcc_out)],
                    input="int main(void){return 0;}\n",
                    capture_output=True,
                    text=True,
                    timeout=30,
                )
            except (OSError, subprocess.TimeoutExpired):
                completed = None
            if completed is not None and completed.returncode == 0 and gcc_out.is_file():
                real_elf = B.inspect_elf_binary(gcc_out)
                self.assertTrue(real_elf["static_elf"])
                self.assertTrue(real_elf["glibc_markers"])
                self.assertFalse(B.elf_musl_release_ok(real_elf))


    def test_identity_failure_writes_no_public_report(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "no-report.json"
            priv = Path(tmp) / "no-private.json"
            stdout = io.StringIO()
            with mock.patch.object(
                B,
                "_validate_artifact_after",
                return_value={"artifact_identity_unchanged": False, "reader_matches_source_artifact": True},
            ), contextlib.redirect_stdout(stdout):
                rc = B.main(
                    [
                        "--fixture",
                        "synthetic",
                        "--baseline-binary",
                        str(self.binary),
                        "--candidate-binary",
                        str(self.binary),
                        "--out",
                        str(out),
                        "--private-out",
                        str(priv),
                    ]
                )
            self.assertEqual(rc, 1)
            payload = json.loads(stdout.getvalue())
            self.assertEqual(payload["error"]["code"], "artifact_identity_changed")
            self.assertFalse(out.exists())
            self.assertFalse(priv.exists())


if __name__ == "__main__":
    unittest.main()
